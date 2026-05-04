use clap::Parser;

mod audio;
mod recognition;

slint::include_modules!();

/// Number of consecutive `NoMatch` events before we declare the current
/// track ended. ~3 ticks at the recognition cadence, ~15 s.
const MISS_THRESHOLD: u32 = 3;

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

    let user_agent = format!(
        "{}/{}",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    );

    // Stability layer: only print when the identified track actually changes,
    // and don't clear it on stray no-matches — only after a few in a row, so
    // that brief unrecognised segments don't flap the displayed track.
    let mut current: Option<String> = None;
    let mut misses: u32 = 0;

    let recognition_worker = recognition::RecognitionWorker::spawn(
        sample_rate,
        user_agent,
        move |event| match event {
            recognition::RecognitionEvent::Identified(id) => {
                misses = 0;

                if current.as_ref() == Some(&id.track_key) {
                    return;
                }

                let art = id
                    .cover_art
                    .as_ref()
                    .map(|b| format!(" [art {} bytes]", b.len()))
                    .unwrap_or_default();

                println!(
                    "now playing: {} — {}{}{}",
                    id.artist,
                    id.title,
                    id.album
                        .as_deref()
                        .map(|a| format!(" ({a})"))
                        .unwrap_or_default(),
                    art,
                );

                current = Some(id.track_key);
            }
            recognition::RecognitionEvent::NoMatch => {
                misses += 1;

                if misses == MISS_THRESHOLD && current.is_some() {
                    println!("track ended");
                    current = None;
                }
            }
            recognition::RecognitionEvent::Silent => {
                misses = 0;

                if current.is_some() {
                    println!("silence");
                    current = None;
                }
            }
            recognition::RecognitionEvent::Error(e) => eprintln!("recognition error: {e}"),
        },
    )?;

    let _stream = device.stream(
        move |samples| recognition_worker.ingest_f32(samples),
        Some(&config),
    )?;

    let window = MainWindow::new()?;

    window.run()?;

    Ok(())
}
