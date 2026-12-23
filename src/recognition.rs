use crate::audio::{f32_to_i16, resample_mono_f32};
use crate::track_length::TrackLengths;
use anyhow::{Result, anyhow};
use quick_cache::sync::Cache;
use reqwest::blocking::Client;
use songrec::fingerprinting::algorithm::SignatureGenerator;
use songrec::fingerprinting::communication::recognize_song_from_signature;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Shazam's signature algorithm operates on 16 kHz mono i16 audio.
const SHAZAM_RATE: u32 = 16000;

/// How much audio is fed to Shazam per identification attempt. Shazam's
/// algorithm typically needs 10–12 s of clean audio; we err on the longer
/// side to give live-captured audio a better chance.
const WINDOW_SECS: u32 = 12;

/// How often we re-run recognition on the latest window.
const TICK: Duration = Duration::from_secs(5);

/// Recognition interval while the last attempt matched: a playing track changes rarely, and each
/// attempt is a Shazam request and a signature computation.
const KNOWN_TRACK_TICK: Duration = Duration::from_secs(15);

/// Default RMS amplitude (in normalised f32 units, i.e. samples in
/// [-1.0, 1.0]) below which the window is considered silent and recognition
/// is skipped. ~-45 dB. Music typically sits well above 0.05; loopback /
/// digital silence is around 1e-5. Override at runtime with
/// `--silence-threshold`.
pub const DEFAULT_SILENCE_RMS: f32 = 0.006;

/// How often the verbose logger prints the trailing silence RMS.
const VERBOSE_TICK: Duration = Duration::from_secs(5);

/// Length of the trailing window used for silence detection. Shorter than the
/// recognition window so a real pause is detected quickly even though the
/// rolling 12 s window still has music in its older portion.
const SILENCE_TAIL_SECS: u32 = 3;

#[derive(Clone, Debug)]
pub struct Identification {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub track_key: String,
    /// How far into the track the audio is at the moment of the `Identified` event.
    pub position: Duration,
    pub apple_music_id: Option<String>,
}

#[derive(Debug)]
pub enum RecognitionEvent {
    /// Track identified — text only. Images stream in later via `ImagesReady`.
    Identified(Identification),
    /// Decoded RGBA buffers for a previously-identified track. Decode + blur
    /// run on the fetch worker so the UI thread never blocks on it.
    /// `cover_art_blurred` is a heavily-downsampled + blurred copy of the
    /// cover, used as the background when Shazam doesn't supply a separate
    /// background asset.
    ImagesReady {
        track_key: String,
        cover_art: Option<image::RgbaImage>,
        cover_art_blurred: Option<image::RgbaImage>,
        background: Option<image::RgbaImage>,
    },
    LengthReady {
        track_key: String,
        length: Duration,
    },
    NoMatch,
    /// Trailing silence duration; fires ~once per second while quiet.
    Silent(Duration),
    /// Audio has been continuously above the silence threshold for ≥1 s —
    /// fires once per silent→audible transition so the UI can leave idle
    /// without waiting for the 5 s recognition tick.
    AudioActive,
    Error(String),
}

type EventSink = Arc<Mutex<dyn FnMut(RecognitionEvent) + Send + 'static>>;

pub struct RecognitionWorker {
    tx: Sender<(Vec<f32>, u32)>,
    _audio_handle: JoinHandle<()>,
    _details: DetailFetcher,
}

impl RecognitionWorker {
    /// Without `lengths`, no `LengthReady` events fire.
    pub fn spawn<F>(
        http: Client,
        lengths: Option<Arc<TrackLengths>>,
        silence_threshold: f32,
        verbose: bool,
        on_event: F,
    ) -> Self
    where
        F: FnMut(RecognitionEvent) + Send + 'static,
    {
        let on_event: EventSink = Arc::new(Mutex::new(on_event));

        let (details, detail_request_tx) =
            DetailFetcher::spawn(http, lengths, 16, Arc::clone(&on_event));

        let (audio_tx, audio_rx) = mpsc::channel::<(Vec<f32>, u32)>();

        let audio_handle = thread::spawn(move || {
            run_audio_worker(
                audio_rx,
                silence_threshold,
                verbose,
                detail_request_tx,
                on_event,
            );
        });

        Self {
            tx: audio_tx,
            _audio_handle: audio_handle,
            _details: details,
        }
    }

    pub fn ingest_f32(&self, samples: Vec<f32>, sample_rate: u32) {
        let _ = self.tx.send((samples, sample_rate));
    }
}

fn run_audio_worker(
    rx: Receiver<(Vec<f32>, u32)>,
    silence_threshold: f32,
    verbose: bool,
    detail_request_tx: Sender<DetailRequest>,
    on_event: EventSink,
) {
    // Until the first chunk arrives there is no input device: the empty ring counts as silence.
    let mut sample_rate = 0;
    let mut window_samples = 0;
    let mut silence_tail_samples = 0;
    let mut ring: VecDeque<f32> = VecDeque::new();
    let mut last_tick = Instant::now();
    let mut tick = TICK;
    let mut quiet_since: Option<Instant> = None;
    let mut last_silent_emit: Option<Instant> = None;
    let mut audible_since: Option<Instant> = None;
    let mut audible_announced = false;
    let mut last_verbose_emit = Instant::now();

    loop {
        let timeout = tick.saturating_sub(last_tick.elapsed());

        match rx.recv_timeout(timeout) {
            Ok((chunk, chunk_rate)) => {
                if chunk_rate != sample_rate {
                    sample_rate = chunk_rate;
                    window_samples = (WINDOW_SECS * sample_rate) as usize;
                    silence_tail_samples = (SILENCE_TAIL_SECS * sample_rate) as usize;
                    ring = VecDeque::with_capacity(window_samples);

                    if verbose {
                        eprintln!(
                            "[verbose] input: sample_rate={sample_rate} silence_threshold={silence_threshold:.4} window_secs={WINDOW_SECS}"
                        );
                    }
                }

                let overflow = (ring.len() + chunk.len()).saturating_sub(window_samples);
                if overflow > 0 {
                    ring.drain(..overflow);
                }
                ring.extend(chunk);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }

        let tail_rms = if ring.len() >= silence_tail_samples {
            ring_rms_tail(&ring, silence_tail_samples)
        } else {
            0.0
        };

        // Pause detection runs on every chunk against the trailing 3 s so the
        // UI flips to "paused" within ~3 s of audio actually stopping rather
        // than waiting for the next 5 s recognition tick.
        let is_quiet = ring.len() >= silence_tail_samples && tail_rms < silence_threshold;

        if verbose && last_verbose_emit.elapsed() >= VERBOSE_TICK {
            eprintln!(
                "[verbose] silence_rms={tail_rms:.5} threshold={silence_threshold:.5} quiet={is_quiet} ring_filled={}/{}",
                ring.len(),
                window_samples,
            );
            last_verbose_emit = Instant::now();
        }

        if is_quiet {
            let now = Instant::now();
            let started = *quiet_since.get_or_insert(now);

            let due = last_silent_emit
                .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1));

            if due {
                emit(
                    &on_event,
                    RecognitionEvent::Silent(now.duration_since(started)),
                );
                last_silent_emit = Some(now);
            }

            audible_since = None;
            audible_announced = false;
        } else {
            quiet_since = None;
            last_silent_emit = None;

            let now = Instant::now();
            let started = *audible_since.get_or_insert(now);

            if !audible_announced && now.duration_since(started) >= Duration::from_secs(1) {
                emit(&on_event, RecognitionEvent::AudioActive);
                audible_announced = true;
            }
        }

        if is_quiet {
            tick = TICK;
        }

        if last_tick.elapsed() < tick || ring.len() < window_samples {
            continue;
        }

        last_tick = Instant::now();

        if is_quiet {
            if verbose {
                eprintln!("[verbose] tick: skipped (quiet)");
            }
            continue;
        }

        if verbose {
            eprintln!(
                "[verbose] tick: running recognition on {} samples (rms={tail_rms:.5})",
                ring.len()
            );
        }

        let result = identify(ring.make_contiguous(), sample_rate);
        tick = if matches!(result, Ok(Some(_))) {
            KNOWN_TRACK_TICK
        } else {
            TICK
        };

        match result {
            Ok(Some((id, request))) => {
                emit(&on_event, RecognitionEvent::Identified(id));
                let _ = detail_request_tx.send(request);
            }
            Ok(None) => emit(&on_event, RecognitionEvent::NoMatch),
            Err(e) => emit(&on_event, RecognitionEvent::Error(format!("{e:#}"))),
        }
    }
}

/// Fetches what Shazam's response only refers to: the images and the track length. Owns an HTTP
/// client, an image cache, and a worker thread that fetches everything for a request concurrently,
/// emitting `ImagesReady` and `LengthReady` through the shared sink.
struct DetailFetcher {
    _handle: JoinHandle<()>,
}

struct DetailRequest {
    track_key: String,
    cover_url: Option<String>,
    background_url: Option<String>,
    apple_music_id: Option<String>,
}

impl DetailFetcher {
    fn spawn(
        http: Client,
        lengths: Option<Arc<TrackLengths>>,
        capacity: usize,
        on_event: EventSink,
    ) -> (Self, Sender<DetailRequest>) {
        let (request_tx, request_rx) = mpsc::channel::<DetailRequest>();
        let request_tx_handle = request_tx.clone();

        let handle = thread::spawn(move || {
            let cache: Cache<String, Option<image::RgbaImage>> = Cache::new(capacity);

            while let Ok(req) = request_rx.recv() {
                let (cover_art, background) = thread::scope(|s| {
                    let c = s.spawn(|| fetch_or_cached(&http, &cache, req.cover_url.as_deref()));
                    s.spawn(|| {
                        let length = lengths.as_ref()?.get(req.apple_music_id.as_deref()?)?;
                        emit(
                            &on_event,
                            RecognitionEvent::LengthReady {
                                track_key: req.track_key.clone(),
                                length,
                            },
                        );

                        Some(())
                    });
                    let b =
                        s.spawn(|| fetch_or_cached(&http, &cache, req.background_url.as_deref()));

                    (c.join().unwrap_or(None), b.join().unwrap_or(None))
                });

                // Only build the blurred fallback when no real background is
                // available — otherwise the UI never reads it.
                let cover_art_blurred = if background.is_none() {
                    cover_art.as_ref().map(blur_for_background)
                } else {
                    None
                };

                emit(
                    &on_event,
                    RecognitionEvent::ImagesReady {
                        track_key: req.track_key,
                        cover_art,
                        cover_art_blurred,
                        background,
                    },
                );
            }
        });

        (Self { _handle: handle }, request_tx_handle)
    }
}

fn fetch_or_cached(
    http: &Client,
    cache: &Cache<String, Option<image::RgbaImage>>,
    url: Option<&str>,
) -> Option<image::RgbaImage> {
    let url = url?;

    if let Some(cached) = cache.get(url) {
        return cached;
    }

    let decoded = fetch_image_bytes(http, url).and_then(|bytes| decode_rgba(&bytes));
    cache.insert(url.to_string(), decoded.clone());

    decoded
}

fn decode_rgba(bytes: &[u8]) -> Option<image::RgbaImage> {
    image::load_from_memory(bytes)
        .ok()
        .map(image::DynamicImage::into_rgba8)
}

/// Heavy downsample + light Gaussian to produce a blurred backdrop variant
/// of cover art for the case where Shazam doesn't expose a separate
/// background asset. Slint's `image-fit: cover` then upscales it,
/// reinforcing the soft look.
fn blur_for_background(cover: &image::RgbaImage) -> image::RgbaImage {
    let small = image::imageops::resize(cover, 128, 128, image::imageops::FilterType::Triangle);

    image::imageops::fast_blur(&small, 4.0)
}

fn emit(sink: &EventSink, event: RecognitionEvent) {
    if let Ok(mut cb) = sink.lock() {
        cb(event);
    }
}

fn identify(samples: &[f32], sample_rate: u32) -> Result<Option<(Identification, DetailRequest)>> {
    let heard_at = Instant::now();
    let resampled = resample_to_shazam(samples, sample_rate);

    if resampled.len() < 128 {
        return Ok(None);
    }

    let signature = SignatureGenerator::make_signature_from_buffer(&resampled);

    let response = recognize_song_from_signature(&signature)
        .map_err(|e| anyhow!("Shazam request failed: {e}"))?;

    let track = match response.get("matches").and_then(|m| m.as_array()) {
        Some(matches) if !matches.is_empty() => response.get("track"),
        _ => None,
    };

    let Some(track) = track else {
        return Ok(None);
    };

    let title = track
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown")
        .to_string();
    let artist = track
        .get("subtitle")
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown")
        .to_string();
    let album = track
        .pointer("/sections/0/metadata/0/text")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let track_key = track
        .get("key")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    // Shazam's offset is the position at the start of the sample.
    let position = response
        .pointer("/matches/0/offset")
        .and_then(serde_json::Value::as_f64)
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .unwrap_or_default()
        + Duration::from_secs_f64(samples.len() as f64 / f64::from(sample_rate))
        + heard_at.elapsed();
    let apple_music_id = track
        .pointer("/hub/actions")
        .and_then(|actions| actions.as_array())
        .and_then(|actions| {
            actions
                .iter()
                .find(|action| action["type"] == "applemusicplay")
        })
        .and_then(|action| action["id"].as_str())
        .map(str::to_string);

    let request = DetailRequest {
        track_key: track_key.clone(),
        cover_url: image_url(&response, &["coverarthq", "coverart"]),
        background_url: image_url(&response, &["background"]),
        apple_music_id: apple_music_id.clone(),
    };

    Ok(Some((
        Identification {
            title,
            artist,
            album,
            track_key,
            position,
            apple_music_id,
        },
        request,
    )))
}

/// Resample arbitrary-rate mono f32 audio to 16 kHz mono i16 — the format
/// Shazam's algorithm requires. Skips the resample copy when the input is
/// already at the target rate.
fn resample_to_shazam(samples: &[f32], sample_rate: u32) -> Vec<i16> {
    if sample_rate == SHAZAM_RATE {
        return samples.iter().copied().map(f32_to_i16).collect();
    }

    resample_mono_f32(samples, sample_rate, SHAZAM_RATE)
        .into_iter()
        .map(f32_to_i16)
        .collect()
}

fn fetch_image_bytes(http: &Client, url: &str) -> Option<Vec<u8>> {
    http.get(url)
        .send()
        .ok()
        .and_then(|r| r.error_for_status().ok())
        .and_then(|r| r.bytes().ok())
        .map(|b| b.to_vec())
}

/// First non-empty string at any of `keys` under `track.images`. Returns
/// `None` if Shazam didn't include any of the requested image variants.
fn image_url(raw: &serde_json::Value, keys: &[&str]) -> Option<String> {
    let images = raw.pointer("/track/images")?;

    keys.iter()
        .find_map(|k| images.get(k).and_then(|v| v.as_str()))
        .map(str::to_string)
}

/// RMS amplitude of the trailing `n` samples of `ring`.
fn ring_rms_tail(ring: &VecDeque<f32>, n: usize) -> f32 {
    let take = n.min(ring.len());
    if take == 0 {
        return 0.0;
    }

    let start = ring.len() - take;

    let mean_sq: f32 = ring.range(start..).map(|&s| s * s).sum::<f32>() / take as f32;

    mean_sq.sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_rms_tail_only_looks_at_most_recent_samples() {
        let mut ring: VecDeque<f32> = VecDeque::new();
        ring.extend(std::iter::repeat_n(0.5f32, 1000));
        ring.extend(std::iter::repeat_n(0.0f32, 1000));

        assert!(ring_rms_tail(&ring, 1000) < f32::EPSILON);
        assert!(ring_rms_tail(&ring, 2000) > 0.3);
    }

    #[test]
    fn image_url_prefers_first_match_in_order() {
        let raw = serde_json::json!({
            "track": {
                "images": {
                    "coverart": "http://example.com/lo.jpg",
                    "coverarthq": "http://example.com/hi.jpg"
                }
            }
        });

        assert_eq!(
            image_url(&raw, &["coverarthq", "coverart"]).as_deref(),
            Some("http://example.com/hi.jpg")
        );
    }

    #[test]
    fn image_url_none_when_no_keys_match() {
        let raw = serde_json::json!({
            "track": { "images": { "background": "http://example.com/bg.jpg" } }
        });

        assert_eq!(image_url(&raw, &["coverarthq", "coverart"]), None);
    }
}
