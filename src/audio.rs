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
                d.description()
                    .is_ok_and(|d| d.name().to_lowercase().contains(&needle_lc))
            })?;

        Some(Self::new(device))
    }

    pub fn stream<F: FnMut(&[f32]) + Send + 'static>(
        self: &Self,
        mut on_samples: F,
        config: Option<&SupportedStreamConfig>,
    ) -> Result<Stream> {
        let config_default = self.default_config()?;
        let config = config.map_or(config_default, |c| c.clone());

        let channels = config.channels() as usize;
        let stream_config = config.config();

        let err_fn = |e| eprintln!("audio stream error: {e}");

        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => self.0.build_input_stream(
                &stream_config,
                move |data: &[f32], _| Self::forward_stream(data, channels, &mut on_samples, |s| s),
                err_fn,
                None,
            )?,
            cpal::SampleFormat::I16 => self.0.build_input_stream(
                &stream_config,
                move |data: &[i16], _| {
                    Self::forward_stream(data, channels, &mut on_samples, |s| {
                        s as f32 / i16::MAX as f32
                    })
                },
                err_fn,
                None,
            )?,
            cpal::SampleFormat::U16 => self.0.build_input_stream(
                &stream_config,
                move |data: &[u16], _| {
                    Self::forward_stream(data, channels, &mut on_samples, |s| {
                        (s as f32 - i16::MAX as f32) / i16::MAX as f32
                    })
                },
                err_fn,
                None,
            )?,
            fmt => bail!("unsupported sample format: {fmt:?}"),
        };

        stream.play()?;
        Ok(stream)
    }

    fn forward_stream<S, F, M>(data: &[S], channels: usize, on_samples: &mut F, to_f32: M)
    where
        S: Copy,
        F: FnMut(&[f32]),
        M: Fn(S) -> f32,
    {
        if channels <= 1 {
            let mono: Vec<f32> = data.iter().copied().map(&to_f32).collect();
            on_samples(&mono);
            return;
        }
        let mut mono = Vec::with_capacity(data.len() / channels);
        for frame in data.chunks_exact(channels) {
            let sum: f32 = frame.iter().copied().map(&to_f32).sum();
            mono.push(sum / channels as f32);
        }
        on_samples(&mono);
    }
}

impl Debug for AudioInputSource {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let name = self
            .0
            .description()
            .map_or("<unknown>".into(), |d| d.name().to_string());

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

impl Default for AudioInputSource {
    fn default() -> Self {
        // todo proper error handling, maybe also figure out the default device in a better way
        AudioInputSource::list().pop().unwrap()
    }
}
