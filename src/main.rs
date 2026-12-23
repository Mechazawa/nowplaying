use clap::Parser;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer, SharedString};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod audio;
mod lastfm;
mod level_meter;
mod listenbrainz;
mod recognition;
mod scrobble;
mod track_length;

slint::include_modules!();

const MISS_THRESHOLD: u32 = 3;
const PAUSE_AFTER: Duration = Duration::from_secs(3);
/// A silent track is over this long after its end, or else after `IDLE_AFTER`: before its end the
/// silence can be a pause.
const END_GRACE: Duration = Duration::from_secs(10);
const IDLE_AFTER: Duration = Duration::from_secs(2 * 60);
/// Shazam's position varies a little between matches; smaller differences would make the bar jitter.
const POSITION_TOLERANCE: Duration = Duration::from_secs(2);
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Parser, Debug)]
#[command(version, about = "now-playing display")]
struct Cli {
    /// Run in a window (winit backend) instead of bare DRM/KMS.
    #[arg(long, conflicts_with = "kiosk")]
    windowed: bool,

    /// Force kiosk mode on bare DRM/KMS (no display server).
    #[arg(long)]
    kiosk: bool,

    /// List available audio input devices and exit.
    #[arg(long)]
    list_devices: bool,

    /// Substring of the input device name to use (case-insensitive).
    /// If omitted, the system default input is used.
    #[arg(long, value_name = "NAME")]
    device: Option<String>,

    /// Input level below which the input counts as silent and recognition is skipped, from 0 to 1:
    /// the RMS amplitude above 150 Hz, without clicks. Lower it if quiet music is not recognised;
    /// raise it if noise is taken for music. `--verbose` prints the current level.
    #[arg(long, value_name = "RMS", default_value_t = recognition::DEFAULT_SILENCE_RMS)]
    silence_threshold: f32,

    /// Print the input level every 5 s plus extra diagnostics.
    #[arg(long, short)]
    verbose: bool,

    /// Play captured input audio back through the default output device.
    #[arg(long)]
    passthru: bool,

    /// UI scale factor. Values < 1.0 shrink the UI (useful on small
    /// kiosk displays like 720x576 composite); > 1.0 enlarges it.
    #[arg(long, value_name = "FACTOR")]
    scale: Option<f32>,

    /// Hide the progress bar with the estimated position in the track.
    #[arg(long)]
    no_progress: bool,

    /// ListenBrainz user token (from https://listenbrainz.org/settings/). Submits what plays to
    /// ListenBrainz.
    #[arg(
        long,
        env = "LISTENBRAINZ_TOKEN",
        hide_env_values = true,
        value_name = "TOKEN"
    )]
    listenbrainz_token: Option<String>,

    #[command(flatten)]
    lastfm: Option<lastfm::Credentials>,
}

struct CurrentTrack {
    key: String,
    position: Duration,
    matched_at: Instant,
    length: Option<Duration>,
}

impl CurrentTrack {
    fn is_over(&self, silent_for: Duration) -> bool {
        let position = self.position + self.matched_at.elapsed();

        silent_for >= IDLE_AFTER
            || self
                .length
                .is_some_and(|length| position >= length + END_GRACE)
    }
}

fn get_backend(cli: &Cli) -> &'static str {
    if cli.windowed {
        return "winit";
    }
    if cli.kiosk {
        return "linuxkms";
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
        return "winit";
    }

    "linuxkms"
}

fn rgba_to_image(img: image::RgbaImage) -> Image {
    let buffer =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), img.width(), img.height());

    Image::from_rgba8(buffer)
}

fn on_ui<F>(weak: &slint::Weak<MainWindow>, f: F)
where
    F: FnOnce(MainWindow) + Send + 'static,
{
    let weak = weak.clone();

    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = weak.upgrade() {
            f(w);
        }
    });
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    if cli.list_devices {
        println!("Available audio input devices:");

        for d in audio::AudioInputSource::list() {
            println!("- {d:?}");
        }

        return Ok(());
    }

    if std::env::var_os("SLINT_BACKEND").is_none() {
        let backend = get_backend(&cli);

        // SAFETY: set before any Slint API touches the backend selector.
        unsafe { std::env::set_var("SLINT_BACKEND", backend) };
    }

    if let Some(scale) = cli.scale {
        // SAFETY: set before any Slint API reads SLINT_SCALE_FACTOR.
        unsafe { std::env::set_var("SLINT_SCALE_FACTOR", scale.to_string()) };
    }

    let http = reqwest::blocking::Client::builder()
        .user_agent(format!(
            "{}/{}",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION")
        ))
        .timeout(HTTP_TIMEOUT)
        .build()?;

    let services: Vec<Box<dyn scrobble::Service>> = [
        cli.listenbrainz_token.map(|token| {
            Box::new(listenbrainz::ListenBrainz::new(http.clone(), token))
                as Box<dyn scrobble::Service>
        }),
        cli.lastfm
            .map(|credentials| Box::new(lastfm::LastFm::new(http.clone(), credentials)) as _),
    ]
    .into_iter()
    .flatten()
    .collect();
    let lengths = Arc::new(track_length::TrackLengths::new(http.clone()));
    let scrobbler = scrobble::Scrobbler::spawn(Arc::clone(&lengths), services);

    let window = MainWindow::new()?;
    let weak = window.as_weak();

    let mut current: Option<CurrentTrack> = None;
    let mut misses: u32 = 0;
    let mut paused = false;
    let mut audio_detected = false;

    let recognition_worker = recognition::RecognitionWorker::spawn(
        http,
        lengths,
        cli.silence_threshold,
        cli.verbose,
        move |event| match event {
            recognition::RecognitionEvent::Identified(id) => {
                misses = 0;
                if mark_audible(&mut paused, &mut audio_detected, &weak) {
                    scrobbler.iter().for_each(scrobble::Scrobbler::resumed);
                }

                let position = id.position.as_millis() as i64;

                if let Some(track) = current.as_mut().filter(|track| track.key == id.track_key) {
                    track.position = id.position;
                    track.matched_at = Instant::now();
                    on_ui(&weak, move |w| {
                        let drift = (w.get_track_position() - position).unsigned_abs();

                        if u128::from(drift) > POSITION_TOLERANCE.as_millis() {
                            w.set_track_position(position);
                        }
                    });
                    return;
                }
                current = Some(CurrentTrack {
                    key: id.track_key.clone(),
                    position: id.position,
                    matched_at: Instant::now(),
                    length: None,
                });
                scrobbler
                    .iter()
                    .for_each(|scrobbler| scrobbler.started(id.clone()));

                println!(
                    "now playing: {} — {}{}",
                    id.artist,
                    id.title,
                    id.album
                        .as_deref()
                        .map(|a| format!(" ({a})"))
                        .unwrap_or_default(),
                );

                on_ui(&weak, move |w| {
                    w.set_track_title(id.title.into());
                    w.set_track_artist(id.artist.into());
                    w.set_track_album(id.album.unwrap_or_default().into());
                    w.set_track_position(position);
                    w.set_track_length(0);
                    w.set_cover_art(Image::default());
                    w.set_cover_art_blurred(Image::default());
                    w.set_background_image(Image::default());
                    w.set_track_shown(true);
                });
            }
            recognition::RecognitionEvent::ImagesReady {
                track_key,
                cover_art,
                cover_art_blurred,
                background,
            } => {
                if current.as_ref().is_none_or(|track| track.key != track_key) {
                    return;
                }

                on_ui(&weak, move |w| {
                    if let Some(img) = cover_art.map(rgba_to_image) {
                        w.set_cover_art(img);
                    }
                    if let Some(img) = cover_art_blurred.map(rgba_to_image) {
                        w.set_cover_art_blurred(img);
                    }
                    if let Some(img) = background.map(rgba_to_image) {
                        w.set_background_image(img);
                    }
                });
            }
            recognition::RecognitionEvent::LengthReady { track_key, length } => {
                let Some(track) = current.as_mut().filter(|track| track.key == track_key) else {
                    return;
                };
                track.length = Some(length);

                if !cli.no_progress {
                    on_ui(&weak, move |w| {
                        w.set_track_length(length.as_millis() as i64);
                    });
                }
            }
            recognition::RecognitionEvent::NoMatch => {
                if mark_audible(&mut paused, &mut audio_detected, &weak) {
                    scrobbler.iter().for_each(scrobble::Scrobbler::resumed);
                }
                misses += 1;

                if misses == MISS_THRESHOLD && current.is_some() {
                    println!("track ended");
                    current = None;
                    scrobbler.iter().for_each(scrobble::Scrobbler::ended);
                    invoke_clear(&weak);
                }
            }
            recognition::RecognitionEvent::Silent(elapsed) => {
                if elapsed < PAUSE_AFTER {
                    return;
                }

                if current
                    .as_ref()
                    .is_some_and(|track| !track.is_over(elapsed))
                {
                    if !paused {
                        paused = true;
                        println!("paused (silent for {:.0}s)", elapsed.as_secs_f32());
                        scrobbler.iter().for_each(scrobble::Scrobbler::paused);
                        set_paused_in_ui(&weak, true);
                    }
                    return;
                }

                if current.take().is_some() {
                    println!("track ended (silent for {:.0}s)", elapsed.as_secs_f32());
                    paused = false;
                    scrobbler.iter().for_each(scrobble::Scrobbler::ended);
                    invoke_clear(&weak);
                }
                set_audio_detected(&mut audio_detected, &weak, false);
            }
            recognition::RecognitionEvent::AudioActive => {
                if mark_audible(&mut paused, &mut audio_detected, &weak) {
                    scrobbler.iter().for_each(scrobble::Scrobbler::resumed);
                }
            }
            recognition::RecognitionEvent::Error(e) => eprintln!("recognition error: {e}"),
        },
    );

    let passthru = cli.passthru.then(audio::Passthru::start).transpose()?;
    let passthru_writer = passthru.as_ref().map(audio::Passthru::writer);

    audio::capture(
        cli.device.filter(|device| !device.is_empty()),
        move |samples, sample_rate| {
            if let Some(w) = &passthru_writer {
                w.push(&samples, sample_rate);
            }
            recognition_worker.ingest_f32(samples, sample_rate);
        },
    );

    window.run()?;

    Ok(())
}

fn invoke_clear(weak: &slint::Weak<MainWindow>) {
    on_ui(weak, |w| {
        w.set_track_album(SharedString::default());
        w.set_cover_art(Image::default());
        w.set_cover_art_blurred(Image::default());
        w.set_background_image(Image::default());
        w.set_paused(false);
        w.set_track_shown(false);
    });
}

fn set_audio_detected(state: &mut bool, weak: &slint::Weak<MainWindow>, value: bool) {
    if *state == value {
        return;
    }
    *state = value;
    on_ui(weak, move |w| w.set_audio_detected(value));
}

/// Combined "audio came back" transition: drops the paused indicator and
/// flips `audio-detected` on. Called on `Identified`, `NoMatch`, and `AudioActive`.
/// Returns whether playback was paused.
fn mark_audible(
    paused: &mut bool,
    audio_detected: &mut bool,
    weak: &slint::Weak<MainWindow>,
) -> bool {
    let resumed = clear_paused(paused, weak);
    set_audio_detected(audio_detected, weak, true);

    resumed
}

fn set_paused_in_ui(weak: &slint::Weak<MainWindow>, paused: bool) {
    on_ui(weak, move |w| w.set_paused(paused));
}

fn clear_paused(paused: &mut bool, weak: &slint::Weak<MainWindow>) -> bool {
    let was_paused = std::mem::replace(paused, false);
    if was_paused {
        set_paused_in_ui(weak, false);
    }

    was_paused
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAUSE: Duration = Duration::from_secs(5);

    fn track(position_secs: u64, length_secs: Option<u64>) -> CurrentTrack {
        CurrentTrack {
            key: String::new(),
            position: Duration::from_secs(position_secs),
            matched_at: Instant::now(),
            length: length_secs.map(Duration::from_secs),
        }
    }

    #[test]
    fn silence_past_the_end_of_a_track_ends_it() {
        assert!(track(190, Some(180)).is_over(PAUSE));
        assert!(!track(185, Some(180)).is_over(PAUSE));
    }

    #[test]
    fn a_pause_ends_a_track_only_after_two_minutes() {
        assert!(!track(60, Some(180)).is_over(PAUSE));
        assert!(!track(60, None).is_over(PAUSE));
        assert!(track(60, None).is_over(IDLE_AFTER));
    }
}
