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

fn rgba_to_image(img: recognition::RgbaImage) -> Image {
    let buffer =
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&img.bytes, img.width, img.height);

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

    let device = match cli.device {
        None => None,
        Some(ref device) if device.is_empty() => None,
        Some(device) => audio::AudioInputSource::find(&device),
    }
    .unwrap_or_default();

    eprintln!("Device: {device:?}");

    let config = device.default_config()?;
    let sample_rate = config.sample_rate().0;

    let user_agent = format!("{}/{}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"),);

    let window = MainWindow::new()?;
    let weak = window.as_weak();

    let mut current: Option<String> = None;
    let mut misses: u32 = 0;
    let mut paused = false;

    let recognition_worker = recognition::RecognitionWorker::spawn(
        sample_rate,
        user_agent,
        move |event| match event {
            recognition::RecognitionEvent::Identified(id) => {
                misses = 0;
                clear_paused(&mut paused, &weak);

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
                    w.set_background_image(Image::default());
                });
            }
            recognition::RecognitionEvent::ImagesReady {
                track_key,
                cover_art,
                background,
            } => {
                if current.as_ref() != Some(&track_key) {
                    return;
                }

                on_ui(&weak, move |w| {
                    let cover_img = cover_art.map(rgba_to_image);
                    // No background asset → reuse the cover as a full-bleed
                    // backdrop. `image-fit: cover` stretches it; without a
                    // blur shader it's unblurred but better than empty.
                    let bg_img = background
                        .map(rgba_to_image)
                        .or_else(|| cover_img.clone());

                    if let Some(img) = cover_img {
                        w.set_cover_art(img);
                    }
                    if let Some(img) = bg_img {
                        w.set_background_image(img);
                    }
                });
            }
            recognition::RecognitionEvent::NoMatch => {
                clear_paused(&mut paused, &weak);
                misses += 1;

                if misses == MISS_THRESHOLD && current.is_some() {
                    println!("track ended");
                    current = None;
                    invoke_clear(&weak, "—", "Listening…");
                }
            }
            recognition::RecognitionEvent::Silent(elapsed) => {
                let should_pause = elapsed >= PAUSE_AFTER && current.is_some();

                if should_pause && !paused {
                    paused = true;
                    println!("paused (silent for {:.0}s)", elapsed.as_secs_f32());
                    set_paused_in_ui(&weak, true);
                }
            }
            recognition::RecognitionEvent::Error(e) => eprintln!("recognition error: {e}"),
        },
    )?;

    let _stream = device.stream(
        move |samples| recognition_worker.ingest_f32(samples),
        Some(&config),
    )?;

    window.run()?;

    Ok(())
}

fn invoke_clear(weak: &slint::Weak<MainWindow>, title: &'static str, artist: &'static str) {
    let title = SharedString::from(title);
    let artist = SharedString::from(artist);

    on_ui(weak, move |w| {
        w.set_track_title(title);
        w.set_track_artist(artist);
        w.set_track_album(SharedString::default());
        w.set_cover_art(Image::default());
        w.set_background_image(Image::default());
        w.set_paused(false);
    });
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
