use clap::Parser;

mod audio;

slint::include_modules!();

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
        "winit"
    } else if cli.kiosk {
        "linuxkms"
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        "winit"
    } else if std::env::var_os("DISPLAY").is_some() {
        "winit"
    } else {
        "linuxkms"
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    if cli.list_devices {
        println!("Available audio input devices:");

        audio::AudioInputSource::list()
            .iter()
            .for_each(|d| println!("- {:?}", d));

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
    }.unwrap_or_default();

    eprintln!("Device: {:?}", device);

    let _stream = device.stream(
        |_samples| {
            // TODO: feed into chromaprint, then resolve via AcoustID/MusicBrainz.
        },
        None,
    )?;

    let window = MainWindow::new()?;

    window.run()?;

    Ok(())
}
