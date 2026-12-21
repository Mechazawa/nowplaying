use crate::recognition::Identification;
use crate::scrobble::Service;
use anyhow::{Context, Result};
use reqwest::blocking::Client;
use serde_json::{Value, json};

const SUBMIT_LISTENS: &str = "https://api.listenbrainz.org/1/submit-listens";

pub struct ListenBrainz {
    http: Client,
    token: String,
}

impl ListenBrainz {
    pub fn new(http: Client, token: String) -> Self {
        Self { http, token }
    }

    fn submit(&self, listen_type: &str, listen: Value) -> Result<()> {
        let response = self
            .http
            .post(SUBMIT_LISTENS)
            .header("Authorization", format!("Token {}", self.token))
            .json(&json!({ "listen_type": listen_type, "payload": [listen] }))
            .send()
            .context("submitting to ListenBrainz")?;

        let status = response.status();
        if status.is_success() {
            return Ok(());
        }

        let body = response.text().unwrap_or_default();
        anyhow::bail!("answered {status}: {}", body.trim())
    }
}

impl Service for ListenBrainz {
    fn name(&self) -> &'static str {
        "ListenBrainz"
    }

    fn now_playing(&mut self, track: &Identification) -> Result<()> {
        self.submit(
            "playing_now",
            json!({ "track_metadata": track_metadata(track) }),
        )
    }

    fn listened(&mut self, track: &Identification, started_at: u64) -> Result<()> {
        self.submit(
            "single",
            json!({ "listened_at": started_at, "track_metadata": track_metadata(track) }),
        )
    }
}

fn track_metadata(track: &Identification) -> Value {
    let mut metadata = json!({
        "artist_name": track.artist,
        "track_name": track.title,
        "additional_info": {
            "submission_client": env!("CARGO_PKG_NAME"),
            "submission_client_version": env!("CARGO_PKG_VERSION"),
        },
    });

    if let Some(album) = &track.album {
        metadata["release_name"] = json!(album);
    }

    metadata
}
