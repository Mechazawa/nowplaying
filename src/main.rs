use clap::Parser;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer, SharedString};
use std::time::Duration;

mod audio;
mod recognition;

slint::include_modules!();

const MISS_THRESHOLD: u32 = 3;
const PAUSE_AFTER: Duration = Duration::from_secs(3);

#[derive(Parser, Debug)]
#[command(version, about = "now-playing display")]
struct Cli {
    /// Run in a window (winit backend) instead of bare DRM/KMS.
    #[arg(long, conflicts_with = "kiosk")]
    windowed: bool,

    /// Force kiosk mode on bare DRM/KMS (no display server).
    #[arg(long)]
    kiosk: bool,

    /// List available audio input devices and exit.
    #[arg(long)]
    list_devices: bool,

    /// Substring of the input device name to use (case-insensitive).
    /// If omitted, the system default input is used.
    #[arg(long, value_name = "NAME")]
    device: Option<String>,

    /// RMS amplitude (in normalised f32 units, samples in [-1.0, 1.0]) below
    /// which the input is treated as silent and recognition is skipped.
    /// Music typically sits well above 0.05; loopback / digital silence is
    /// around 1e-5. Lower this if quiet audio isn't being recognised; raise
    /// it if background hiss is keeping the worker busy.
    #[arg(long, value_name = "RMS", default_value_t = recognition::DEFAULT_SILENCE_RMS)]
    silence_threshold: f32,

    /// Print the trailing silence RMS every 5 s plus extra diagnostics.
    #[arg(long, short)]
    verbose: bool,

    /// Play captured input audio back through the default output device.
    #[arg(long)]
    passthru: bool,

    /// UI scale factor. Values < 1.0 shrink the UI (useful on small
    /// kiosk displays like 720x576 composite); > 1.0 enlarges it.
    #[arg(long, value_name = "FACTOR")]
    scale: Option<f32>,
}

fn get_backend(cli: &Cli) -> &'static str {
    if cli.windowed {
        return "winit";
    }
    if cli.kiosk {
        return "linuxkms";
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
        return "winit";
    }

    "linuxkms"
}

fn rgba_to_image(img: image::RgbaImage) -> Image {
    let buffer =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), img.width(), img.height());

    Image::from_rgba8(buffer)
}

fn on_ui<F>(weak: &slint::Weak<MainWindow>, f: F)
where
    F: FnOnce(MainWindow) + Send + 'static,
{
    let weak = weak.clone();

    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = weak.upgrade() {
            f(w);
        }
    });
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    if cli.list_devices {
        println!("Available audio input devices:");

        for d in audio::AudioInputSource::list() {
            println!("- {d:?}");
        }

        return Ok(());
    }

    if std::env::var_os("SLINT_BACKEND").is_none() {
        let backend = get_backend(&cli);

        // SAFETY: set before any Slint API touches the backend selector.
        unsafe { std::env::set_var("SLINT_BACKEND", backend) };
    }

    if let Some(scale) = cli.scale {
        // SAFETY: set before any Slint API reads SLINT_SCALE_FACTOR.
        unsafe { std::env::set_var("SLINT_SCALE_FACTOR", scale.to_string()) };
    }

    let device = match cli.device {
        None => None,
        Some(ref device) if device.is_empty() => None,
        Some(device) => audio::AudioInputSource::find(&device),
    }
    .unwrap_or_default();

    eprintln!("Device: {device:?}");

    let config = device.default_config()?;
    let sample_rate = config.sample_rate().0;

    let user_agent = format!("{}/{}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));

    let window = MainWindow::new()?;
    let weak = window.as_weak();

    let mut current: Option<String> = None;
    let mut misses: u32 = 0;
    let mut paused = false;
    let mut audio_detected = false;

    let recognition_worker = recognition::RecognitionWorker::spawn(
        sample_rate,
        user_agent,
        cli.silence_threshold,
        cli.verbose,
        move |event| match event {
            recognition::RecognitionEvent::Identified(id) => {
                misses = 0;
                mark_audible(&mut paused, &mut audio_detected, &weak);

                if current.as_ref() == Some(&id.track_key) {
                    return;
                }
                current = Some(id.track_key.clone());

                println!(
                    "now playing: {} — {}{}",
                    id.artist,
                    id.title,
                    id.album
                        .as_deref()
                        .map(|a| format!(" ({a})"))
                        .unwrap_or_default(),
                );

                on_ui(&weak, move |w| {
                    w.set_track_title(id.title.into());
                    w.set_track_artist(id.artist.into());
                    w.set_track_album(id.album.unwrap_or_default().into());
                    w.set_cover_art(Image::default());
                    w.set_cover_art_blurred(Image::default());
                    w.set_background_image(Image::default());
                    w.set_track_shown(true);
                });
            }
            recognition::RecognitionEvent::ImagesReady {
                track_key,
                cover_art,
                cover_art_blurred,
                background,
            } => {
                if current.as_ref() != Some(&track_key) {
                    return;
                }

                on_ui(&weak, move |w| {
                    if let Some(img) = cover_art.map(rgba_to_image) {
                        w.set_cover_art(img);
                    }
                    if let Some(img) = cover_art_blurred.map(rgba_to_image) {
                        w.set_cover_art_blurred(img);
                    }
                    if let Some(img) = background.map(rgba_to_image) {
                        w.set_background_image(img);
                    }
                });
            }
            recognition::RecognitionEvent::NoMatch => {
                mark_audible(&mut paused, &mut audio_detected, &weak);
                misses += 1;

                if misses == MISS_THRESHOLD && current.is_some() {
                    println!("track ended");
                    current = None;
                    invoke_clear(&weak);
                }
            }
            recognition::RecognitionEvent::Silent(elapsed) => {
                if elapsed < PAUSE_AFTER {
                    return;
                }

                if current.is_some() {
                    if !paused {
                        paused = true;
                        println!("paused (silent for {:.0}s)", elapsed.as_secs_f32());
                        set_paused_in_ui(&weak, true);
                    }
                } else {
                    set_audio_detected(&mut audio_detected, &weak, false);
                }
            }
            recognition::RecognitionEvent::AudioActive => {
                mark_audible(&mut paused, &mut audio_detected, &weak);
            }
            recognition::RecognitionEvent::Error(e) => eprintln!("recognition error: {e}"),
        },
    )?;

    let passthru = cli
        .passthru
        .then(|| audio::Passthru::start(sample_rate))
        .transpose()?;
    let passthru_writer = passthru.as_ref().map(audio::Passthru::writer);

    let _stream = device.stream(
        move |samples| {
            if let Some(w) = &passthru_writer {
                w.push(&samples);
            }
            recognition_worker.ingest_f32(samples);
        },
        Some(&config),
    )?;

    window.run()?;

    Ok(())
}

fn invoke_clear(weak: &slint::Weak<MainWindow>) {
    on_ui(weak, |w| {
        w.set_track_album(SharedString::default());
        w.set_cover_art(Image::default());
        w.set_cover_art_blurred(Image::default());
        w.set_background_image(Image::default());
        w.set_paused(false);
        w.set_track_shown(false);
    });
}

fn set_audio_detected(state: &mut bool, weak: &slint::Weak<MainWindow>, value: bool) {
    if *state == value {
        return;
    }
    *state = value;
    on_ui(weak, move |w| w.set_audio_detected(value));
}

/// Combined "audio came back" transition: drops the paused indicator and
/// flips `audio-detected` on. Called on `Identified`, `NoMatch`, and `AudioActive`.
fn mark_audible(paused: &mut bool, audio_detected: &mut bool, weak: &slint::Weak<MainWindow>) {
    clear_paused(paused, weak);
    set_audio_detected(audio_detected, weak, true);
}

fn set_paused_in_ui(weak: &slint::Weak<MainWindow>, paused: bool) {
    on_ui(weak, move |w| w.set_paused(paused));
}

fn clear_paused(paused: &mut bool, weak: &slint::Weak<MainWindow>) {
    if *paused {
        *paused = false;
        set_paused_in_ui(weak, false);
    }
}
