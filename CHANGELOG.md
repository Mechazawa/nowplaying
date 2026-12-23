# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/). The release workflow publishes the section of a tag as its release notes.

## [Unreleased]

## [1.3.0] - 2026-12-23

### Changed

- The display returns to IDLE when the input is silent and the track is 10 seconds past its end, or after 2 minutes of silence.

## [1.2.0] - 2026-12-23

### Added

- A progress bar with the estimated position in the track and its length. Shazam gives the position with every match, and Apple's public lookup API gives the length; without a length the bar stays hidden. `--no-progress` turns it off.

### Changed

- Silence detection ignores mains hum, a DC offset of the audio interface, and clicks: it uses the median level above 150 Hz over the last 3 seconds. `--silence-threshold` applies to that level, so a threshold tuned for an older version can need a new value.

### Fixed

- The start time of a scrobble was about 12 seconds late, because Shazam gives the position at the start of the audio sample.

## [1.1.0] - 2026-12-21

### Added

- Scrobbling to ListenBrainz (`--listenbrainz-token`) and to Last.fm with your own API account (`--lastfm-api-key`, `--lastfm-api-secret`, `--lastfm-username`, `--lastfm-password`), each optional and also settable through environment variables. A track shows as playing now when it is identified, and counts as a listen after half of it or 4 minutes has played. The track length comes from Apple's public lookup API.
- `nowplaying.service` reads `/etc/nowplaying/nowplaying.env` when it exists.

### Changed

- A missing input device no longer stops the app: it shows IDLE and opens the device as soon as it appears. A failed audio stream is opened again every 2 seconds, so it logs one line per attempt.
- After a match, recognition runs every 15 seconds instead of every 5, which cuts the Shazam requests to a third while a known track plays. A miss or silence returns to every 5 seconds.

### Fixed

- `--passthru` logs only the first output stream error.
- `nowplaying-update.service` runs once per boot. A crash loop of `nowplaying.service` started it again on every restart, which used up the GitHub API rate limit. It now reads the release from the github.com download links, which have no API rate limit, and no longer needs `jq`.

## [1.0.0] - 2026-12-21

### Added

- Identifies the track on an audio input with Shazam every 5 seconds and shows the title, artist, album and cover art full screen, over the artist background or a blurred copy of the cover.
- Shows "IDLE" while the input is silent, "LISTENING" while there is audio but no match, and a pause sign when a known track goes silent. The track clears after 3 recognitions in a row without a match.
- Runs on bare DRM/KMS (`--kiosk`) or in a window (`--windowed`), and picks one from the session when neither flag is given.
- `--list-devices` and `--device <NAME>` to list and choose the audio input.
- `--silence-threshold <RMS>` sets the level below which the input counts as silent.
- `--passthru` plays the input back through the default output device.
- `--scale <FACTOR>` scales the UI for small or large displays.
- `--verbose` prints the input level and recognition steps.
- systemd units for a Raspberry Pi: `nowplaying.service` runs the display on tty1, and `nowplaying-update.service` installs the latest release at boot.
- Release builds for aarch64 Linux, published on a `v*` tag.

[Unreleased]: https://github.com/Mechazawa/nowplaying/compare/v1.3.0...HEAD
[1.3.0]: https://github.com/Mechazawa/nowplaying/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/Mechazawa/nowplaying/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/Mechazawa/nowplaying/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/Mechazawa/nowplaying/releases/tag/v1.0.0
