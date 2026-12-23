# nowplaying

A small kiosk-style display that listens to an audio input, identifies the
currently playing track via Shazam, and shows the title, artist, and cover
art on screen.

Built with Rust + [Slint](https://slint.dev/), targeting bare DRM/KMS on a
small Linux device (e.g. a Raspberry Pi with an attached display) but also
runs in a window on a desktop.

![nowplaying showing Madvillain, Meat Grinder](docs/screenshot.png)

## Usage

```sh
# desktop (windowed)
cargo run --release -- --windowed

# device (bare DRM/KMS, no display server)
cargo run --release -- --kiosk

# list available audio input devices
cargo run --release -- --list-devices

# pick a specific input device by name substring
cargo run --release -- --device "USB"

# tune the input level below which input is treated as silent (hum and clicks do not count)
cargo run --release -- --silence-threshold 0.01

# print the input level every 5 s plus extra diagnostics
cargo run --release -- --verbose

# play captured input back through the default output device
cargo run --release -- --passthru

# hide the progress bar
cargo run --release -- --no-progress

# shrink the UI for a small display (e.g. 720x576 composite)
cargo run --release -- --kiosk --scale 0.6
```

If neither `--windowed` nor `--kiosk` is passed, the backend is chosen
automatically based on whether `WAYLAND_DISPLAY` / `DISPLAY` is set.

## Progress bar

Under the album, a bar shows the estimated position in the track. Shazam gives the
position with every match, so it corrects itself about every 15 seconds. The track
length comes from Apple's public lookup API; the bar stays hidden for a track that
has no length there. `--no-progress` turns the bar off.

## Scrobbling

nowplaying can submit what plays to [ListenBrainz](https://listenbrainz.org),
[Last.fm](https://www.last.fm), or both. Each one is off until its settings are
given, as options or as environment variables:

| Service | Options | Environment variables |
|---|---|---|
| ListenBrainz | `--listenbrainz-token` (from your [settings](https://listenbrainz.org/settings/)) | `LISTENBRAINZ_TOKEN` |
| Last.fm | `--lastfm-api-key`, `--lastfm-api-secret`, `--lastfm-username`, `--lastfm-password` | `LASTFM_API_KEY`, `LASTFM_API_SECRET`, `LASTFM_USERNAME`, `LASTFM_PASSWORD` |

Last.fm gives API accounts only to Pro subscribers, so it needs your own
[API account](https://www.last.fm/api/account/create).

A track shows as playing now when Shazam identifies it. It counts as a listen
after half of it has played or after 4 minutes, whichever comes first; a track
of 30 seconds or less never counts. The track length comes from Apple's public
lookup API. Without a length, a track counts after 4 minutes, or when it ends
after more than 30 seconds. A pause (silence) does not count as play time.

## Running at boot

[`deploy/`](./deploy) has two systemd units for a Raspberry Pi (aarch64):

- `nowplaying.service` runs `/usr/local/bin/nowplaying --kiosk` full screen on tty1.
- `nowplaying-update.service` runs before it. It installs the binary of the latest
  [release](https://github.com/Mechazawa/nowplaying/releases) when its tag differs
  from the installed version. It needs `curl`.

```sh
sudo install -m 0755 deploy/nowplaying-update /usr/local/bin/
sudo cp deploy/*.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now nowplaying.service
```

`nowplaying.service` reads the scrobbling environment variables from
`/etc/nowplaying/nowplaying.env` when that file exists. Keep it readable by root
only (`chmod 600`).

## Releases

A `v*` tag builds the aarch64 binary and publishes it as a GitHub release, with
the tag's section of [`CHANGELOG.md`](./CHANGELOG.md) as the release notes. The
tag must match the version in `Cargo.toml`, and the changelog must have a
section for it.

## Development helpers

- `fake-mic.sh` — sets up a PipeWire null sink and loops an audio file into
  it, so you can test recognition without a physical microphone.
