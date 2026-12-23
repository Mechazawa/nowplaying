use anyhow::{Context, Result};
use quick_cache::sync::Cache;
use reqwest::blocking::Client;
use std::time::Duration;

const ITUNES_LOOKUP: &str = "https://itunes.apple.com/lookup";

/// Track lengths from Apple's public lookup API, by the Apple Music id Shazam gives. Only found
/// lengths are cached, so a failed lookup is tried again on the next call.
pub struct TrackLengths {
    http: Client,
    cache: Cache<String, Duration>,
}

impl TrackLengths {
    pub fn new(http: Client) -> Self {
        Self {
            http,
            cache: Cache::new(64),
        }
    }

    pub fn get(&self, apple_music_id: &str) -> Option<Duration> {
        self.cache
            .get_or_insert_with(apple_music_id, || self.look_up(apple_music_id))
            .inspect_err(|error| eprintln!("track length lookup failed: {error:#}"))
            .ok()
    }

    fn look_up(&self, apple_music_id: &str) -> Result<Duration> {
        self.http
            .get(ITUNES_LOOKUP)
            .query(&[("id", apple_music_id)])
            .send()?
            .error_for_status()?
            .json::<serde_json::Value>()?
            .pointer("/results/0/trackTimeMillis")
            .and_then(serde_json::Value::as_u64)
            .map(Duration::from_millis)
            .with_context(|| format!("Apple has no length for track {apple_music_id}"))
    }
}
