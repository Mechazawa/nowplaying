use anyhow::{bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, Stream, SupportedStreamConfig};
use std::fmt::{Debug, Formatter};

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
                d.name()
                    .is_ok_and(|n| n.to_lowercase().contains(&needle_lc))
            })?;

        Some(Self::new(device))
    }

    pub fn stream<F: FnMut(Vec<f32>) + Send + 'static>(
        &self,
        mut on_samples: F,
        config: Option<&SupportedStreamConfig>,
    ) -> Result<Stream> {
        let config_default = self.default_config()?;
        let config = config.map_or(config_default, std::clone::Clone::clone);

        let channels = config.channels() as usize;
        let stream_config = config.config();

        let err_fn = |e| eprintln!("audio stream error: {e}");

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
        let name = self.0.name().unwrap_or_else(|_| "<unknown>".into());

        write!(f, "{name} ")?;

        match self.default_config() {
            Ok(cfg) => write!(
                f,
                "[default: ch={} rate={} fmt={:?}]",
                cfg.channels(),
                cfg.sample_rate().0,
                cfg.sample_format(),
            ),
            Err(_) => write!(f, "[no default config]"),
        }
    }
}

impl Default for AudioInputSource {
    fn default() -> Self {
        cpal::default_host()
            .default_input_device()
            .map(Self::new)
            .expect("no default input device")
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