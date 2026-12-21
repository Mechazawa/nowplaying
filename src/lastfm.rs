use crate::recognition::Identification;
use crate::scrobble::Service;
use anyhow::{Context, Result};
use reqwest::blocking::Client;
use serde_json::Value;
use std::fmt::{Display, Formatter};

const API: &str = "https://ws.audioscrobbler.com/2.0/";
const INVALID_SESSION_KEY: u64 = 9;

// Last.fm gives API accounts only to Pro subscribers, so these come from the user's own account.
// clap marks every argument of a flattened `Option<Credentials>` as required unless it says
// `required = false`; parsing the group still demands all four once any one is given.
#[derive(clap::Args, Debug)]
#[command(next_help_heading = "Last.fm (your own API account)")]
pub struct Credentials {
    /// API key of your Last.fm API account.
    #[arg(
        required = false,
        long,
        env,
        hide_env_values = true,
        value_name = "KEY"
    )]
    lastfm_api_key: String,

    /// Shared secret of your Last.fm API account.
    #[arg(
        required = false,
        long,
        env,
        hide_env_values = true,
        value_name = "SECRET"
    )]
    lastfm_api_secret: String,

    /// Last.fm user to scrobble to.
    #[arg(required = false, long, env, value_name = "USER")]
    lastfm_username: String,

    /// Password of the Last.fm user.
    #[arg(
        required = false,
        long,
        env,
        hide_env_values = true,
        value_name = "PASSWORD"
    )]
    lastfm_password: String,
}

pub struct LastFm {
    http: Client,
    credentials: Credentials,
    session_key: Option<String>,
}

#[derive(Debug)]
struct ApiError {
    code: u64,
    message: String,
}

impl Display for ApiError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for ApiError {}

impl LastFm {
    pub fn new(http: Client, credentials: Credentials) -> Self {
        Self {
            http,
            credentials,
            session_key: None,
        }
    }

    fn call(&self, method: &str, mut params: Vec<(&'static str, String)>) -> Result<Value> {
        params.push(("method", method.to_string()));
        params.push(("api_key", self.credentials.lastfm_api_key.clone()));
        params.push((
            "api_sig",
            signature(&params, &self.credentials.lastfm_api_secret),
        ));
        params.push(("format", "json".to_string()));

        let response: Value = self
            .http
            .post(API)
            .form(&params)
            .send()
            .and_then(reqwest::blocking::Response::json)
            .with_context(|| format!("calling Last.fm {method}"))?;

        match response.get("error").and_then(Value::as_u64) {
            Some(code) => Err(ApiError {
                code,
                message: response["message"].as_str().unwrap_or_default().to_string(),
            }
            .into()),
            None => Ok(response),
        }
    }

    /// Calls `method` with the session key, logging in first when there is none. When Last.fm
    /// reports the session key as invalid, the next call logs in again.
    fn call_in_session(
        &mut self,
        method: &str,
        mut params: Vec<(&'static str, String)>,
    ) -> Result<Value> {
        let session_key = match &self.session_key {
            Some(key) => key.clone(),
            None => {
                let session = self.call(
                    "auth.getMobileSession",
                    vec![
                        ("username", self.credentials.lastfm_username.clone()),
                        ("password", self.credentials.lastfm_password.clone()),
                    ],
                )?;
                let key = session["session"]["key"]
                    .as_str()
                    .context("Last.fm login gave no session key")?
                    .to_string();
                self.session_key.insert(key).clone()
            }
        };

        params.push(("sk", session_key));
        let result = self.call(method, params);

        if let Err(error) = &result
            && error
                .downcast_ref::<ApiError>()
                .is_some_and(|error| error.code == INVALID_SESSION_KEY)
        {
            self.session_key = None;
        }

        result
    }
}

impl Service for LastFm {
    fn name(&self) -> &'static str {
        "Last.fm"
    }

    fn now_playing(&mut self, track: &Identification) -> Result<()> {
        self.call_in_session("track.updateNowPlaying", track_params(track))
            .map(drop)
    }

    fn listened(&mut self, track: &Identification, started_at: u64) -> Result<()> {
        let mut params = track_params(track);
        params.push(("timestamp", started_at.to_string()));

        self.call_in_session("track.scrobble", params).map(drop)
    }
}

fn track_params(track: &Identification) -> Vec<(&'static str, String)> {
    let mut params = vec![
        ("artist", track.artist.clone()),
        ("track", track.title.clone()),
    ];
    params.extend(track.album.clone().map(|album| ("album", album)));

    params
}

/// MD5 of the parameters sorted by name, each written as name then value, followed by the shared
/// secret.
fn signature(params: &[(&str, String)], secret: &str) -> String {
    let mut sorted: Vec<_> = params.iter().collect();
    sorted.sort_by_key(|(name, _)| *name);

    let text: String = sorted
        .iter()
        .flat_map(|(name, value)| [*name, value.as_str()])
        .chain([secret])
        .collect();

    format!("{:x}", md5::compute(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_sorts_parameters_by_name_and_appends_the_secret() {
        // The example from Last.fm's authentication spec, section 8.
        let params = [
            ("token", "yyyyyy".to_string()),
            ("method", "auth.getSession".to_string()),
            ("api_key", "xxxxxxxxxx".to_string()),
        ];

        assert_eq!(
            signature(&params, "ilovecher"),
            format!(
                "{:x}",
                md5::compute("api_keyxxxxxxxxxxmethodauth.getSessiontokenyyyyyyilovecher")
            ),
        );
    }
}
