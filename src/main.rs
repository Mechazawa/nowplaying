use clap::Parser;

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
}

fn get_backend(cli: &Cli) -> &'static str {
    if cli.windowed {
        "winit"
    } else if cli.kiosk {
        "linuxkms"
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var_os("DISPLAY").is_some()
    {
        "winit"
    } else {
        "linuxkms"
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    if std::env::var_os("SLINT_BACKEND").is_none() {
        let backend = get_backend(&cli);

        // SAFETY: set before any Slint API touches the backend selector.
        unsafe { std::env::set_var("SLINT_BACKEND", backend) };
    }

    let window = MainWindow::new()?;
    window.run()?;
    Ok(())
}
