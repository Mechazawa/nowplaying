use anyhow::{anyhow, Result};
use rusty_chromaprint::{Configuration, Fingerprinter};
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How much audio is fingerprinted at a time. AcoustID matches on as little as
/// ~7s; longer windows are more robust at the cost of latency.
const WINDOW_SECS: f32 = 12.0;

/// How often we re-run the fingerprinter on the latest window.
const TICK: Duration = Duration::from_secs(5);

pub struct FingerprintReport {
    pub fingerprint: Vec<u32>,
    pub duration: Duration,
}

pub struct FingerprintWorker {
    tx: Sender<Vec<i16>>,
    _handle: JoinHandle<()>,
}

impl FingerprintWorker {
    pub fn spawn<F>(sample_rate: u32, mut on_report: F) -> Self
    where
        F: FnMut(FingerprintReport) + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<Vec<i16>>();
        let window_samples = (WINDOW_SECS * sample_rate as f32) as usize;

        Self {
            tx,
            _handle: thread::spawn(move || {
                run_worker(rx, sample_rate, window_samples, &mut on_report);
            }),
        }
    }

    pub fn ingest(&self, samples: Vec<i16>) {
        let _ = self.tx.send(samples);
    }

    pub fn ingest_f32(&self, samples: &[f32]) {
        self.ingest(
            samples
                .iter()
                .map(|&s| (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
                .collect(),
        );
    }
}

fn run_worker<F>(rx: Receiver<Vec<i16>>, sample_rate: u32, window_samples: usize, on_report: &mut F)
where
    F: FnMut(FingerprintReport),
{
    let mut ring: VecDeque<i16> = VecDeque::with_capacity(window_samples);
    let mut last_tick = Instant::now();
    let cfg = Configuration::preset_test1();

    loop {
        loop {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
                Ok(chunk) => {
                    for s in chunk {
                        if ring.len() == window_samples {
                            ring.pop_front();
                        }

                        ring.push_back(s);
                    }
                }
            }
        }

        if last_tick.elapsed() >= TICK && ring.len() >= window_samples {
            last_tick = Instant::now();

            match fingerprint_window(&cfg, sample_rate, &ring) {
                Ok(report) => on_report(report),
                Err(e) => eprintln!("fingerprint error: {e}"),
            }
        }
    }
}

fn fingerprint_window(
    cfg: &Configuration,
    sample_rate: u32,
    ring: &VecDeque<i16>,
) -> Result<FingerprintReport> {
    let samples: Vec<i16> = ring.iter().copied().collect();
    let duration = Duration::from_secs_f32(samples.len() as f32 / sample_rate as f32);
    let mut fp = Fingerprinter::new(cfg);

    // todo: stereo support
    fp.start(sample_rate, 1)
        .map_err(|e| anyhow!("fingerprinter reset failed: {e}"))?;
    fp.consume(&samples);
    fp.finish();

    Ok(FingerprintReport {
        fingerprint: fp.fingerprint().to_vec(),
        duration,
    })
}
