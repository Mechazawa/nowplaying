use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, Stream, SupportedStreamConfig};
use rodio::buffer::SamplesBuffer;
use rodio::source::UniformSourceIterator;
use rodio::{ChannelCount, SampleRate};
use std::collections::VecDeque;
use std::fmt::{Debug, Formatter};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const REOPEN_DELAY: Duration = Duration::from_secs(2);

pub struct AudioInputSource(Device);

impl AudioInputSource {
    pub fn new(device: Device) -> Self {
        Self(device)
    }

    pub fn list() -> Vec<Self> {
        let host = cpal::default_host();

        host.input_devices()
            .map(|devices| devices.map(Self::new).collect())
            .unwrap_or_default()
    }

    pub fn default_config(&self) -> Result<SupportedStreamConfig> {
        Ok(self.0.default_input_config()?)
    }

    pub fn find(needle: &str) -> Option<Self> {
        let host = cpal::default_host();
        let needle_lc = needle.to_lowercase();

        let device = host
            .input_devices()
            .context("host has no input devices")
            .ok()?
            .find(|d| {
                d.description()
                    .is_ok_and(|desc| desc.name().to_lowercase().contains(&needle_lc))
            })?;

        Some(Self::new(device))
    }

    pub fn system_default() -> Option<Self> {
        cpal::default_host().default_input_device().map(Self::new)
    }

    pub fn stream<F, E>(
        &self,
        config: &SupportedStreamConfig,
        mut on_samples: F,
        err_fn: E,
    ) -> Result<Stream>
    where
        F: FnMut(Vec<f32>) + Send + 'static,
        E: FnMut(cpal::StreamError) + Send + 'static,
    {
        let channels = config.channels() as usize;
        let stream_config = config.config();

        // u16 PCM is centred at 32768 (2^15), not at i16::MAX (32767). Using
        // `unsigned_abs(i16::MIN)` keeps the centre derived from std rather
        // than a magic literal.
        let u16_centre = f32::from(i16::MIN.unsigned_abs());

        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => self.0.build_input_stream(
                &stream_config,
                move |data: &[f32], _| forward_stream(data, channels, &mut on_samples, |s| s),
                err_fn,
                None,
            )?,
            cpal::SampleFormat::I16 => self.0.build_input_stream(
                &stream_config,
                move |data: &[i16], _| {
                    forward_stream(data, channels, &mut on_samples, |s| {
                        f32::from(s) / f32::from(i16::MAX)
                    });
                },
                err_fn,
                None,
            )?,
            cpal::SampleFormat::U16 => self.0.build_input_stream(
                &stream_config,
                move |data: &[u16], _| {
                    forward_stream(data, channels, &mut on_samples, |s| {
                        (f32::from(s) - u16_centre) / u16_centre
                    });
                },
                err_fn,
                None,
            )?,
            fmt => bail!("unsupported sample format: {fmt:?}"),
        };

        stream.play()?;
        Ok(stream)
    }
}

impl Debug for AudioInputSource {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let name = self
            .0
            .description()
            .map_or_else(|_| "<unknown>".into(), |desc| desc.name().to_owned());

        write!(f, "{name} ")?;

        match self.default_config() {
            Ok(cfg) => write!(
                f,
                "[default: ch={} rate={} fmt={:?}]",
                cfg.channels(),
                cfg.sample_rate(),
                cfg.sample_format(),
            ),
            Err(_) => write!(f, "[no default config]"),
        }
    }
}

/// Captures mono audio from the input device whose name contains `device` (or the system default)
/// on a thread of its own. A missing device or a failed stream is opened again every
/// [`REOPEN_DELAY`], so a device that is plugged in later is picked up and a broken stream logs
/// one line per attempt. `on_samples` gets each chunk with its sample rate.
pub fn capture<F>(device: Option<String>, on_samples: F)
where
    F: Fn(Vec<f32>, u32) + Send + Sync + 'static,
{
    let on_samples = Arc::new(on_samples);

    thread::spawn(move || {
        let mut waiting = false;

        loop {
            match open_input(device.as_deref(), &on_samples) {
                Ok((stream, errors)) => {
                    waiting = false;

                    if let Ok(error) = errors.recv() {
                        eprintln!("audio input failed, opening it again: {error}");
                    }

                    drop(stream);
                }
                Err(error) if !waiting => {
                    eprintln!("waiting for audio input: {error:#}");
                    waiting = true;
                }
                Err(_) => {}
            }

            thread::sleep(REOPEN_DELAY);
        }
    });
}

fn open_input<F>(
    device: Option<&str>,
    on_samples: &Arc<F>,
) -> Result<(Stream, Receiver<cpal::StreamError>)>
where
    F: Fn(Vec<f32>, u32) + Send + Sync + 'static,
{
    let source = match device {
        Some(name) => AudioInputSource::find(name)
            .with_context(|| format!("no input device matches {name:?}"))?,
        None => AudioInputSource::system_default().context("no default input device")?,
    };

    let config = source.default_config()?;
    let sample_rate = config.sample_rate();
    let on_samples = Arc::clone(on_samples);
    let (error_tx, errors) = mpsc::channel();

    let stream = source.stream(
        &config,
        move |samples| on_samples(samples, sample_rate),
        move |error| {
            let _ = error_tx.send(error);
        },
    )?;

    eprintln!("Device: {source:?}");

    Ok((stream, errors))
}

/// Plays captured input audio back through the default output device. The
/// `Stream` lives on the audio thread (and is `!Send` on macOS), so the
/// struct is constructed and held by the main thread; producers receive a
/// cheap [`PassthruWriter`] via [`Passthru::writer`] which is `Send + Sync`
/// and can be moved into the input callback.
pub struct Passthru {
    writer: PassthruWriter,
    _stream: Stream,
}

#[derive(Clone)]
pub struct PassthruWriter {
    queue: Arc<Mutex<VecDeque<f32>>>,
    output_channels: usize,
    output_rate: u32,
}

impl Passthru {
    pub fn start() -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .context("no default output device available for passthru")?;

        let supported = device.default_output_config()?;
        let output_rate = supported.sample_rate();
        let output_channels = supported.channels() as usize;
        let sample_format = supported.sample_format();
        let stream_config: cpal::StreamConfig = supported.into();

        // ~1 s of buffered interleaved samples; the producer drops oldest on
        // overflow so latency stays bounded if input outpaces output.
        let buffer_cap = output_rate as usize * output_channels;
        let queue: Arc<Mutex<VecDeque<f32>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(buffer_cap)));
        let queue_for_cb = Arc::clone(&queue);

        let mut reported = false;
        let err_fn = move |e| {
            if !std::mem::replace(&mut reported, true) {
                eprintln!("passthru output stream error (later ones are not shown): {e}");
            }
        };

        let stream = match sample_format {
            cpal::SampleFormat::F32 => device.build_output_stream(
                &stream_config,
                move |data: &mut [f32], _| fill_output(data, &queue_for_cb, |s| s),
                err_fn,
                None,
            )?,
            cpal::SampleFormat::I16 => device.build_output_stream(
                &stream_config,
                move |data: &mut [i16], _| fill_output(data, &queue_for_cb, f32_to_i16),
                err_fn,
                None,
            )?,
            cpal::SampleFormat::U16 => device.build_output_stream(
                &stream_config,
                move |data: &mut [u16], _| fill_output(data, &queue_for_cb, f32_to_u16),
                err_fn,
                None,
            )?,
            fmt => bail!("unsupported passthru output sample format: {fmt:?}"),
        };

        stream.play()?;

        eprintln!("passthru: output {output_rate} Hz, {output_channels} channels");

        Ok(Self {
            writer: PassthruWriter {
                queue,
                output_channels,
                output_rate,
            },
            _stream: stream,
        })
    }

    pub fn writer(&self) -> PassthruWriter {
        self.writer.clone()
    }
}

impl PassthruWriter {
    /// Push mono input samples (in [-1.0, 1.0]) into the output queue,
    /// resampling to the output device's rate and replicating across all
    /// output channels. Drops the oldest samples on overflow to bound
    /// latency.
    pub fn push(&self, mono_samples: &[f32], input_rate: u32) {
        if mono_samples.is_empty() {
            return;
        }

        let cap = self.output_rate as usize * self.output_channels;
        let Ok(mut q) = self.queue.lock() else {
            return;
        };

        if input_rate == self.output_rate {
            for &s in mono_samples {
                for _ in 0..self.output_channels {
                    q.push_back(s);
                }
            }
        } else {
            for s in resample_mono_f32(mono_samples, input_rate, self.output_rate) {
                for _ in 0..self.output_channels {
                    q.push_back(s);
                }
            }
        }

        let len = q.len();
        if len > cap {
            q.drain(..len - cap);
        }
    }
}

fn fill_output<S>(data: &mut [S], queue: &Arc<Mutex<VecDeque<f32>>>, to_sample: fn(f32) -> S) {
    if let Ok(mut q) = queue.lock() {
        for slot in data.iter_mut() {
            *slot = to_sample(q.pop_front().unwrap_or(0.0));
        }
    }
}

fn forward_stream<S, F, M>(data: &[S], channels: usize, on_samples: &mut F, to_f32: M)
where
    S: Copy,
    F: FnMut(Vec<f32>),
    M: Fn(S) -> f32,
{
    let mono: Vec<f32> = if channels <= 1 {
        data.iter().copied().map(to_f32).collect()
    } else {
        let inv_channels = 1.0 / channels as f32;

        data.chunks_exact(channels)
            .map(|frame| frame.iter().copied().map(&to_f32).sum::<f32>() * inv_channels)
            .collect()
    };

    on_samples(mono);
}

pub(crate) fn f32_to_i16(s: f32) -> i16 {
    (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16
}

/// `i16::MIN.unsigned_abs()` (=32768) — the symmetric centre used by the
/// input pipeline's u16 → f32 conversion. The output side mirrors it so
/// `f32(0.0)` round-trips to the same idle code as the capture side
/// produced.
const U16_CENTRE: f32 = i16::MIN.unsigned_abs() as f32;

pub(crate) fn f32_to_u16(s: f32) -> u16 {
    (s.clamp(-1.0, 1.0) * U16_CENTRE + U16_CENTRE) as u16
}

/// Resample arbitrary-rate mono f32 audio (samples in [-1.0, 1.0]) to a
/// target rate. When `from_rate == to_rate` the rodio detour is skipped.
pub(crate) fn resample_mono_f32(samples: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if from_rate == to_rate {
        return samples.to_vec();
    }

    let rate = |hz| SampleRate::new(hz).expect("audio devices report a non-zero sample rate");
    let source = SamplesBuffer::new(ChannelCount::MIN, rate(from_rate), samples.to_vec());

    UniformSourceIterator::new(source, ChannelCount::MIN, rate(to_rate)).collect()
}
