use crate::recognition::Identification;
use anyhow::Result;
use quick_cache::unsync::Cache;
use reqwest::blocking::Client;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// ListenBrainz and Last.fm count a listen after half the track or 4 minutes, whichever comes
/// first, and never count a track of 30 seconds or less. Without a track length a track counts
/// after 4 minutes of play, or when it ends after more than 30 seconds: a track that played to its
/// end played more than half of it.
const LISTEN_AFTER: Duration = Duration::from_secs(4 * 60);
const MIN_TRACK_LENGTH: Duration = Duration::from_secs(30);

const ITUNES_LOOKUP: &str = "https://itunes.apple.com/lookup";

pub trait Service: Send {
    fn name(&self) -> &'static str;
    fn now_playing(&mut self, track: &Identification) -> Result<()>;
    fn listened(&mut self, track: &Identification, started_at: u64) -> Result<()>;
}

enum Playback {
    Started(Identification),
    Paused,
    Resumed,
    Ended,
}

/// Tells the scrobble services what plays. The services run on a thread of their own, so a slow
/// request never holds up recognition or the UI.
pub struct Scrobbler {
    tx: Sender<Playback>,
}

impl Scrobbler {
    pub fn spawn(http: Client, services: Vec<Box<dyn Service>>) -> Option<Self> {
        if services.is_empty() {
            return None;
        }

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || run(&rx, TrackLengths::new(http), services));

        Some(Self { tx })
    }

    pub fn started(&self, track: Identification) {
        let _ = self.tx.send(Playback::Started(track));
    }

    pub fn paused(&self) {
        let _ = self.tx.send(Playback::Paused);
    }

    pub fn resumed(&self) {
        let _ = self.tx.send(Playback::Resumed);
    }

    pub fn ended(&self) {
        let _ = self.tx.send(Playback::Ended);
    }
}

fn run(rx: &Receiver<Playback>, mut lengths: TrackLengths, mut services: Vec<Box<dyn Service>>) {
    let mut current: Option<Play> = None;

    loop {
        let timeout = current
            .as_ref()
            .and_then(|play| play.until_listened(Instant::now()))
            .unwrap_or(Duration::from_secs(3600));

        match rx.recv_timeout(timeout) {
            Ok(Playback::Started(track)) => {
                if let Some(play) = current.take() {
                    play.end(Instant::now(), &mut services);
                }

                for service in &mut services {
                    report(service.name(), service.now_playing(&track));
                }

                let length = track
                    .apple_music_id
                    .as_deref()
                    .and_then(|id| lengths.get(id));
                current = Some(Play::new(track, length, Instant::now()));
            }
            Ok(Playback::Paused) => current
                .iter_mut()
                .for_each(|play| play.pause(Instant::now())),
            Ok(Playback::Resumed) => current
                .iter_mut()
                .for_each(|play| play.resume(Instant::now())),
            Ok(Playback::Ended) => {
                if let Some(play) = current.take() {
                    play.end(Instant::now(), &mut services);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some(play) = current.as_mut() {
                    play.submit_when_due(Instant::now(), &mut services);
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Track lengths from Apple's public lookup API, by the Apple Music id Shazam gives. Only found
/// lengths are cached, so a failed lookup is tried again the next time the track plays.
struct TrackLengths {
    http: Client,
    cache: Cache<String, Duration>,
}

impl TrackLengths {
    fn new(http: Client) -> Self {
        Self {
            http,
            cache: Cache::new(64),
        }
    }

    fn get(&mut self, apple_music_id: &str) -> Option<Duration> {
        if let Some(length) = self.cache.get(apple_music_id) {
            return Some(*length);
        }

        let response: serde_json::Value = self
            .http
            .get(ITUNES_LOOKUP)
            .query(&[("id", apple_music_id)])
            .send()
            .and_then(reqwest::blocking::Response::json)
            .inspect_err(|error| eprintln!("track length lookup failed: {error}"))
            .ok()?;
        let length = response
            .pointer("/results/0/trackTimeMillis")
            .and_then(serde_json::Value::as_u64)
            .map(Duration::from_millis)?;

        self.cache.insert(apple_music_id.to_string(), length);

        Some(length)
    }
}

fn report(service: &str, result: Result<()>) {
    if let Err(error) = result {
        eprintln!("{service}: {error:#}");
    }
}

struct Play {
    track: Identification,
    started_at: u64,
    length_known: bool,
    /// Play time after which the track counts as listened; `None` for a track too short to count.
    listen_after: Option<Duration>,
    played: Duration,
    playing_since: Option<Instant>,
    submitted: bool,
}

impl Play {
    /// The track has already played up to the position where Shazam matched it.
    fn new(track: Identification, length: Option<Duration>, now: Instant) -> Self {
        let started_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.saturating_sub(track.position).as_secs());
        let listen_after = match length {
            Some(length) if length <= MIN_TRACK_LENGTH => None,
            Some(length) => Some((length / 2).min(LISTEN_AFTER)),
            None => Some(LISTEN_AFTER),
        };

        Self {
            played: track.position,
            track,
            started_at,
            length_known: length.is_some(),
            listen_after,
            playing_since: Some(now),
            submitted: false,
        }
    }

    fn played(&self, now: Instant) -> Duration {
        self.played
            + self
                .playing_since
                .map_or(Duration::ZERO, |since| now - since)
    }

    fn pause(&mut self, now: Instant) {
        if let Some(since) = self.playing_since.take() {
            self.played += now - since;
        }
    }

    fn resume(&mut self, now: Instant) {
        self.playing_since.get_or_insert(now);
    }

    /// Play time left until the track counts as listened, while it plays and is not submitted.
    fn until_listened(&self, now: Instant) -> Option<Duration> {
        let listen_after = self.listen_after?;

        (!self.submitted && self.playing_since.is_some())
            .then(|| listen_after.saturating_sub(self.played(now)))
    }

    fn submit_when_due(&mut self, now: Instant, services: &mut [Box<dyn Service>]) {
        if self.until_listened(now) == Some(Duration::ZERO) {
            self.submit(services);
        }
    }

    /// A track counts once it has played long enough, or, with its length unknown, when it ends
    /// after more than 30 seconds.
    fn end(mut self, now: Instant, services: &mut [Box<dyn Service>]) {
        let played = self.played(now);
        let listened = self.listen_after.is_some_and(|after| played >= after)
            || (!self.length_known && played > MIN_TRACK_LENGTH);

        if !self.submitted && listened {
            self.submit(services);
        }
    }

    fn submit(&mut self, services: &mut [Box<dyn Service>]) {
        self.submitted = true;

        for service in services {
            report(
                service.name(),
                service.listened(&self.track, self.started_at),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<String>>>);

    impl Service for Recorder {
        fn name(&self) -> &'static str {
            "recorder"
        }

        fn now_playing(&mut self, track: &Identification) -> Result<()> {
            self.0
                .lock()
                .unwrap()
                .push(format!("now playing {}", track.title));
            Ok(())
        }

        fn listened(&mut self, track: &Identification, _started_at: u64) -> Result<()> {
            self.0
                .lock()
                .unwrap()
                .push(format!("listened {}", track.title));
            Ok(())
        }
    }

    const MINUTE: Duration = Duration::from_secs(60);

    fn track(title: &str, position: Duration) -> Identification {
        Identification {
            title: title.into(),
            artist: "Artist".into(),
            album: None,
            track_key: title.into(),
            position,
            apple_music_id: None,
        }
    }

    fn services() -> (Recorder, Vec<Box<dyn Service>>) {
        let recorder = Recorder::default();
        let services: Vec<Box<dyn Service>> = vec![Box::new(recorder.clone())];

        (recorder, services)
    }

    fn submitted_on_end(play: Play, end_at: Instant) -> bool {
        let (recorder, mut services) = services();
        play.end(end_at, &mut services);

        !recorder.0.lock().unwrap().is_empty()
    }

    #[test]
    fn without_a_length_a_track_counts_when_it_ends_after_30_seconds() {
        let start = Instant::now();
        let play = |title| Play::new(track(title, Duration::ZERO), None, start);

        assert!(submitted_on_end(
            play("long enough"),
            start + MIN_TRACK_LENGTH + Duration::from_secs(1)
        ));
        assert!(!submitted_on_end(
            play("too short"),
            start + MIN_TRACK_LENGTH
        ));
    }

    #[test]
    fn with_a_length_a_track_counts_after_half_of_it() {
        let start = Instant::now();
        let play = |title| Play::new(track(title, Duration::ZERO), Some(5 * MINUTE), start);

        assert!(!submitted_on_end(play("stopped early"), start + 2 * MINUTE));
        assert!(submitted_on_end(
            play("half played"),
            start + 5 * MINUTE / 2
        ));
    }

    #[test]
    fn a_long_track_counts_after_four_minutes() {
        let start = Instant::now();
        let play = Play::new(track("long", Duration::ZERO), Some(20 * MINUTE), start);

        assert_eq!(play.until_listened(start), Some(LISTEN_AFTER));
    }

    #[test]
    fn a_track_of_30_seconds_or_less_never_counts() {
        let start = Instant::now();
        let play = Play::new(
            track("jingle", Duration::ZERO),
            Some(MIN_TRACK_LENGTH),
            start,
        );

        assert_eq!(play.until_listened(start), None);
        assert!(!submitted_on_end(play, start + 10 * MINUTE));
    }

    #[test]
    fn play_counts_from_the_position_shazam_matched() {
        let start = Instant::now();
        let play = Play::new(track("joined late", 2 * MINUTE), Some(5 * MINUTE), start);

        assert_eq!(play.until_listened(start), Some(Duration::from_secs(30)));
    }

    #[test]
    fn paused_time_does_not_count_as_play() {
        let start = Instant::now();
        let mut play = Play::new(track("paused", Duration::ZERO), None, start);
        play.pause(start + Duration::from_secs(10));
        play.resume(start + 10 * MINUTE);

        assert_eq!(
            play.played(start + 10 * MINUTE + Duration::from_secs(10)),
            Duration::from_secs(20)
        );
    }

    #[test]
    fn a_track_is_submitted_once() {
        let start = Instant::now();
        let (recorder, mut services) = services();
        let mut play = Play::new(track("long", Duration::ZERO), None, start);

        play.submit_when_due(start + LISTEN_AFTER - Duration::from_secs(1), &mut services);
        play.submit_when_due(start + LISTEN_AFTER, &mut services);
        play.end(start + 2 * LISTEN_AFTER, &mut services);

        assert_eq!(*recorder.0.lock().unwrap(), ["listened long"]);
    }
}
