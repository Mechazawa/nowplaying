# nowplaying

A small kiosk-style display that listens to an audio input, identifies the
currently playing track via Shazam, and shows the title, artist, and cover
art on screen.

Built with Rust + [Slint](https://slint.dev/), targeting bare DRM/KMS on a
small Linux device (e.g. a Raspberry Pi with an attached display) but also
runs in a window on a desktop.

![nowplaying showing Radiohead, Everything In Its Right Place](docs/screenshot.png)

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

# tune the RMS threshold below which input is treated as silent
cargo run --release -- --silence-threshold 0.01

# print the trailing silence RMS every 5 s plus extra diagnostics
cargo run --release -- --verbose

# play captured input back through the default output device
cargo run --release -- --passthru

# shrink the UI for a small display (e.g. 720x576 composite)
cargo run --release -- --kiosk --scale 0.6
```

If neither `--windowed` nor `--kiosk` is passed, the backend is chosen
automatically based on whether `WAYLAND_DISPLAY` / `DISPLAY` is set.

## Running at boot

A systemd unit is provided in [`nowplaying.service`](./nowplaying.service).
Install the binary to `/usr/local/bin/nowplaying`, then:

```sh
sudo cp nowplaying.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now nowplaying.service
```

## Development helpers

- `fake-mic.sh` — sets up a PipeWire null sink and loops an audio file into
  it, so you can test recognition without a physical microphone.
