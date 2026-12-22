use clap::{Parser, Subcommand};
use hidpp::device::Device;
use hidpp::features::smartshift::WheelMode;
use hidpp::trace::TraceWriter;
use hidpp::{Channel, Error, Result, discover};
use hidra_cli::commands;
use std::fs::File;
use std::io::{stderr, stdout};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

/// Configure Logitech mice from the command line.
#[derive(Parser)]
#[command(name = "hidractl", version)]
struct Cli {
    /// hidraw node to use (default: the first Bolt receiver, else the first HID++ node)
    #[arg(long)]
    node: Option<PathBuf>,
    /// Device index on the receiver, decimal or 0x-hex (default: the first online
    /// slot of a Bolt receiver, else 0xFF)
    #[arg(long, value_parser = parse_u8)]
    index: Option<u8>,
    /// Record every frame sent and received to this file (overwritten; may contain
    /// host names)
    #[arg(long)]
    trace: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List every HID++ node and the devices on it
    List,
    /// List the device's HID++ 2.0 features
    Features,
    /// Show DPI, SmartShift, wheel, hosts and battery
    Get,
    /// List the buttons (CID, task, flags) and the thumb wheel state
    Controls,
    /// Change a setting
    Set {
        #[command(subcommand)]
        setting: Setting,
    },
    /// Call a feature function: `raw <feature_id_hex> <function> [param_hex...]`.
    /// Writes to the device without any validation (the host switch is refused)
    Raw {
        #[arg(value_parser = parse_u16_hex)]
        feature: u16,
        function: u8,
        #[arg(value_parser = parse_u8_hex)]
        params: Vec<u8>,
    },
    /// Ping receiver slots 1 to 6
    PingSlots,
    /// Print notifications (reconnects, battery changes) as they arrive
    Listen {
        /// Stop after this many seconds (or when the device disconnects)
        #[arg(long, default_value_t = 30)]
        seconds: u64,
    },
}

#[derive(Subcommand)]
enum Setting {
    /// Pointer resolution, validated against what the device supports
    Dpi { value: u16 },
    /// Wheel mode and/or ratchet threshold
    Smartshift {
        #[arg(long, value_enum)]
        mode: Option<Mode>,
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..))]
        threshold: Option<u8>,
    },
    /// Wheel high-resolution and inversion flags
    Wheel {
        #[arg(long)]
        hires: Option<bool>,
        #[arg(long)]
        invert: Option<bool>,
    },
    /// Switch the mouse to another Easy-Switch host (1-based)
    Host {
        #[arg(value_parser = clap::value_parser!(u8).range(1..))]
        number: u8,
        /// Really switch: the mouse leaves this computer
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Mode {
    Freespin,
    Ratchet,
}

fn parse_u8(s: &str) -> std::result::Result<u8, String> {
    match s.strip_prefix("0x") {
        Some(hex) => u8::from_str_radix(hex, 16),
        None => s.parse(),
    }
    .map_err(|e| e.to_string())
}

fn parse_u8_hex(s: &str) -> std::result::Result<u8, String> {
    u8::from_str_radix(s.trim_start_matches("0x"), 16).map_err(|e| e.to_string())
}

fn parse_u16_hex(s: &str) -> std::result::Result<u16, String> {
    u16::from_str_radix(s.trim_start_matches("0x"), 16).map_err(|e| e.to_string())
}

/// The channel, its node path and the product id of the node, if it is a known one.
fn open_channel(cli: &Cli) -> Result<(Arc<Channel>, PathBuf, Option<u16>)> {
    let nodes = commands::sorted_nodes()?;
    let (path, product) = match &cli.node {
        Some(p) => (
            p.clone(),
            nodes.iter().find(|n| &n.path == p).map(|n| n.product),
        ),
        None => nodes
            .first()
            .map(|n| (n.path.clone(), Some(n.product)))
            .ok_or_else(|| Error::Invalid("no HID++ hidraw node found".into()))?,
    };
    let trace = cli
        .trace
        .as_ref()
        .map(|p| File::create(p).map(TraceWriter::new))
        .transpose()?;
    let channel = Arc::new(discover::open_path(&path, trace)?);
    Ok((channel, path, product))
}

/// Run the command; the number of lines that failed on the way (exit code 1 if any).
fn run(cli: &Cli) -> Result<usize> {
    let out = &mut stdout();
    if let Cmd::List = cli.command {
        if cli.trace.is_some() {
            return Err(Error::Invalid("--trace is not supported by list".into()));
        }
        return commands::list(out);
    }
    let (channel, node, product) = open_channel(cli)?;
    if let Cmd::PingSlots = cli.command {
        commands::ping_slots(&channel, out)?;
        return Ok(0);
    }
    // Before the device is opened, so no early notification is lost.
    let events = channel.subscribe();
    let index = match cli.index {
        Some(i) => i,
        None => commands::default_index(&channel, product)?,
    };
    let dev = Device::open(channel, index)?;
    match &cli.command {
        Cmd::Get => return commands::get(&dev, out),
        Cmd::Features => commands::print_features(&dev, out)?,
        Cmd::Controls => commands::controls(&dev, out)?,
        Cmd::Raw {
            feature,
            function,
            params,
        } => commands::raw(&dev, *feature, *function, params, out)?,
        Cmd::Set { setting } => run_set(&dev, &node, setting, out)?,
        Cmd::Listen { seconds } => {
            commands::listen(&events, &dev, Duration::from_secs(*seconds), out)?
        }
        Cmd::List | Cmd::PingSlots => unreachable!("handled before opening the device"),
    }
    Ok(0)
}

fn run_set(
    dev: &Device,
    node: &Path,
    setting: &Setting,
    out: &mut impl std::io::Write,
) -> Result<()> {
    match *setting {
        Setting::Dpi { value } => commands::set_dpi(dev, value, out),
        Setting::Smartshift { mode, threshold } => {
            let mode = mode.map(|m| match m {
                Mode::Freespin => WheelMode::Freespin,
                Mode::Ratchet => WheelMode::Ratchet,
            });
            commands::set_smartshift(dev, mode, threshold, out)
        }
        Setting::Wheel { hires, invert } => commands::set_wheel(dev, hires, invert, out),
        Setting::Host { number, yes } => commands::set_host(dev, node, number, yes, &mut stderr()),
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(0) => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("hidractl: {e}");
            ExitCode::FAILURE
        }
    }
}
