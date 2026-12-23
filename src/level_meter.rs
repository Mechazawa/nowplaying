use biquad::{
    Biquad, Coefficients, DirectForm2Transposed, Errors, Q_BUTTERWORTH_F32, ToHertz, Type,
};
use std::collections::VecDeque;

/// Mains hum, turntable rumble and the DC offset of cheap audio interfaces are below this.
const HIGH_PASS_HZ: f32 = 150.0;
const FRAMES_PER_SEC: u32 = 20;

/// Short enough to detect a pause while the recognition window still holds music.
const TAIL_SECS: u32 = 3;
const TAIL_FRAMES: usize = (TAIL_SECS * FRAMES_PER_SEC) as usize;

/// Measures how loud the input is, without what a silent record player adds: the high-pass removes
/// hum and offset, and the median over short frames ignores clicks.
pub struct LevelMeter {
    high_pass: DirectForm2Transposed<f32>,
    frame_samples: usize,
    frame_energy: f32,
    frame_filled: usize,
    frame_levels: VecDeque<f32>,
    silence_threshold: f32,
}

impl LevelMeter {
    pub fn new(sample_rate: u32, silence_threshold: f32) -> Result<Self, Errors> {
        let coefficients = Coefficients::<f32>::from_params(
            Type::HighPass,
            sample_rate.hz(),
            HIGH_PASS_HZ.hz(),
            Q_BUTTERWORTH_F32,
        )?;

        Ok(Self {
            high_pass: DirectForm2Transposed::<f32>::new(coefficients),
            frame_samples: (sample_rate / FRAMES_PER_SEC) as usize,
            frame_energy: 0.0,
            frame_filled: 0,
            frame_levels: VecDeque::with_capacity(TAIL_FRAMES),
            silence_threshold,
        })
    }

    pub fn push(&mut self, samples: &[f32]) {
        for &sample in samples {
            self.frame_energy += self.high_pass.run(sample).powi(2);
            self.frame_filled += 1;

            if self.frame_filled == self.frame_samples {
                if self.frame_levels.len() == TAIL_FRAMES {
                    self.frame_levels.pop_front();
                }

                self.frame_levels
                    .push_back((self.frame_energy / self.frame_samples as f32).sqrt());
                self.frame_energy = 0.0;
                self.frame_filled = 0;
            }
        }
    }

    /// Median frame RMS of the last 3 seconds; `None` until that much audio has arrived.
    pub fn level(&self) -> Option<f32> {
        if self.frame_levels.len() < TAIL_FRAMES {
            return None;
        }

        let mut levels: Vec<f32> = self.frame_levels.iter().copied().collect();
        let (_, median, _) = levels.select_nth_unstable_by(TAIL_FRAMES / 2, f32::total_cmp);

        Some(*median)
    }

    pub fn is_silent(&self) -> bool {
        self.level()
            .is_some_and(|level| level < self.silence_threshold)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const RATE: u32 = 44_100;

    fn meter_after(secs: u32, signal: impl Fn(u32) -> f32) -> LevelMeter {
        let mut meter = LevelMeter::new(RATE, 0.006).unwrap();
        let samples: Vec<f32> = (0..secs * RATE).map(signal).collect();
        meter.push(&samples);

        meter
    }

    fn sine(hz: f32, amplitude: f32) -> impl Fn(u32) -> f32 {
        move |i| amplitude * (TAU * hz * i as f32 / RATE as f32).sin()
    }

    #[test]
    fn hum_offset_and_clicks_are_silent() {
        let hum = sine(50.0, 0.02);
        let click = |i| if i % (RATE / 2) < 40 { 0.8 } else { 0.0 };

        assert!(meter_after(5, |i| 0.01 + hum(i) + click(i)).is_silent());
    }

    #[test]
    fn quiet_music_is_not_silent() {
        assert!(!meter_after(5, sine(440.0, 0.03)).is_silent());
    }

    #[test]
    fn a_pause_is_silent_within_the_tail() {
        let tone = sine(440.0, 0.2);
        let paused_after_5_secs = |i| if i < 5 * RATE { tone(i) } else { 0.0 };

        assert!(!meter_after(6, paused_after_5_secs).is_silent());
        assert!(meter_after(8, paused_after_5_secs).is_silent());
    }

    #[test]
    fn nothing_is_silent_before_the_tail_is_full() {
        assert!(!meter_after(2, |_| 0.0).is_silent());
    }
}
