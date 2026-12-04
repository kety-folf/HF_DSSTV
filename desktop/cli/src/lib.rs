//! `hf_dsstv_tool`: the command-line tool of the desktop port, replacing
//! `python -m hf_dsstv.tools` (same subcommands, flags, defaults, output lines and exit codes).
//!
//! Exit codes: 0 success; 1 bad input, arguments, config, rig or sound-card error (one line
//! `error: ...` on stderr); 2 from `rx` when no picture completed and from `loopback`/`send`
//! when the transfer failed; 3 from `send` when a guard (band segment) blocked the transmission;
//! 130 when `send` was stopped with Ctrl+C. In `rx` an undecodable received picture prints a
//! warning and decoding continues.
//!
//! `connect` sends one picture to one station over a connected (ARQ) transfer.
pub mod cmd_audio;
pub mod cmd_station;
pub mod live;

use std::fmt;
use std::sync::atomic::AtomicUsize;

use clap::builder::PossibleValuesParser;
use clap::error::ErrorKind;
use clap::{Args, Parser, Subcommand};
use hfcore::session::profile_select::Family;
use hfstation::picture::SizePreset;

use live::{Command, Env, Io};

pub const EXIT_NOTHING_DECODED: i32 = 2;
pub const EXIT_FAILED: i32 = 2;

/// A one-line problem: printed as `error: <text>`, exit code 1.
#[derive(Debug)]
pub struct CliError(pub String);

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for CliError {
    fn from(s: String) -> Self {
        CliError(s)
    }
}

/// Python `repr()` of a str, for message parity.
pub(crate) fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

const PROFILES: [&str; 6] = ["ROBUST", "STANDARD", "FAST", "HYPER", "PSK8", "QAM32"];
const PRESETS: [&str; 4] = ["SMALL", "QVGA", "VGA", "ORIGINAL"];
const CHANNELS: [&str; 6] = ["awgn", "good", "moderate", "poor", "nvis", "lowlat_moderate"];

fn preset(name: &str) -> SizePreset {
    match name {
        "SMALL" => SizePreset::Small,
        "VGA" => SizePreset::Vga,
        "ORIGINAL" => SizePreset::Original,
        _ => SizePreset::Qvga,
    }
}

const DEFAULT_CENTER: &str = "1500";

#[derive(Parser)]
#[command(name = "hf_dsstv_tool", about = "HF DSSTV command-line tools", disable_help_subcommand = true)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// encode a picture to an audio file
    Tx(TxArgs),
    /// decode pictures from an audio file
    Rx(RxArgs),
    /// pass an audio file through the HF channel simulator
    Sim(SimArgs),
    /// run two stations offline over the channel simulator
    Loopback(LoopbackArgs),
    /// list sound cards (for audio_in / audio_out)
    Devices,
    /// show or edit the station config file
    Config(ConfigArgs),
    /// receive with the live station
    Listen(ListenArgs),
    /// broadcast a picture with the live station
    Send(SendArgs),
    /// send a picture to one station (connected mode)
    Connect(ConnectArgs),
}

#[derive(Args)]
struct TxArgs {
    image: String,
    out: String,
    #[arg(long)]
    call: String,
    #[arg(long, default_value = "STANDARD", ignore_case = true, value_parser = PossibleValuesParser::new(PROFILES))]
    profile: String,
    #[arg(long, default_value = "QVGA", ignore_case = true, value_parser = PossibleValuesParser::new(PRESETS))]
    preset: String,
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u8).range(0..=100))]
    quality: u8,
    /// send as horizontal bands of ROWS rows, each its own transfer, so received bands show even
    /// if the rest fail (0 = whole picture; 16 suggested)
    #[arg(long, default_value_t = 0, value_name = "ROWS")]
    strips: u32,
    /// percent, 0-100
    #[arg(long, default_value_t = 25.0, allow_negative_numbers = true)]
    redundancy: f64,
    #[arg(long, default_value = DEFAULT_CENTER)]
    center: f64,
}

#[derive(Args)]
struct RxArgs {
    input: String,
    outdir: String,
    #[arg(long, default_value = DEFAULT_CENTER)]
    center: f64,
}

#[derive(Args)]
struct SimArgs {
    input: String,
    out: String,
    /// dB in 2500 Hz
    #[arg(long, required = true, allow_negative_numbers = true)]
    snr: f64,
    #[arg(long, default_value = "awgn", value_parser = PossibleValuesParser::new(CHANNELS))]
    channel: String,
    /// frequency offset, Hz
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    offset: f64,
    /// clock offset, ppm
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    ppm: f64,
    #[arg(long, default_value_t = 0)]
    seed: u64,
}

#[derive(Args)]
struct LoopbackArgs {
    image: String,
    /// connect: a connected transfer (the default, as Python); broadcast: a striped one-way send
    #[arg(long, default_value = "connect", value_parser = PossibleValuesParser::new(["connect", "broadcast"]))]
    mode: String,
    /// dB in 2500 Hz
    #[arg(long, default_value_t = 15.0, allow_negative_numbers = true)]
    snr: f64,
    #[arg(long, default_value = "good", value_parser = PossibleValuesParser::new(CHANNELS))]
    channel: String,
    /// frequency offset, Hz
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    offset: f64,
    /// clock offset, ppm
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    ppm: f64,
    #[arg(long, default_value_t = 0)]
    seed: u64,
    #[arg(long, default_value = "QVGA", ignore_case = true, value_parser = PossibleValuesParser::new(PRESETS))]
    preset: String,
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u8).range(0..=100))]
    quality: u8,
    #[arg(long, default_value = "ZL1AAA")]
    caller: String,
    #[arg(long, default_value = "ZL2BBB")]
    callee: String,
    /// write each over as over_<NN>_<CALL>.wav
    #[arg(long)]
    save_dir: Option<String>,
    /// the callee's operator accepts (ask mode; connected mode only)
    #[arg(long)]
    ask: bool,
    /// drop every over the callee sends (no-answer test; connected mode only)
    #[arg(long)]
    deaf_callee: bool,
    /// virtual time limit, s
    #[arg(long, default_value_t = 900.0)]
    max_s: f64,
}

#[derive(Args)]
struct ConfigArgs {
    /// e.g. callsign=ZL1ABC, audio_in=USB, rig.backend=flrig (repeatable)
    #[arg(long = "set", value_name = "KEY=VALUE")]
    sets: Vec<String>,
    /// print the settings (the default)
    #[arg(long)]
    show: bool,
}

#[derive(Args)]
struct ListenArgs {
    /// stop after N s (default: Ctrl+C)
    #[arg(long)]
    seconds: Option<f64>,
}

#[derive(Args)]
struct SendArgs {
    image: String,
    #[arg(long, default_value = "QVGA", ignore_case = true, value_parser = PossibleValuesParser::new(PRESETS))]
    preset: String,
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u8).range(0..=100))]
    quality: u8,
}

#[derive(Args)]
struct ConnectArgs {
    call: String,
    image: String,
    #[arg(long, default_value = "QVGA", ignore_case = true, value_parser = PossibleValuesParser::new(PRESETS))]
    preset: String,
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u8).range(0..=100))]
    quality: u8,
    /// the family offered in the CONNECT: A (robust) or B (fast, the default)
    #[arg(long, default_value = "B", ignore_case = true, value_parser = PossibleValuesParser::new(["A", "B"]))]
    family: String,
}

/// An argument error as one line (no usage block): exit 1, since 2 is reserved for "nothing decoded".
fn arg_error(e: &clap::Error) -> String {
    if e.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand {
        return "a command is required (tx, rx, sim, loopback, devices, config, listen, send, connect)".into();
    }
    let text = e.to_string();
    let first = text.lines().next().unwrap_or("").trim();
    first.strip_prefix("error: ").unwrap_or(first).to_string()
}

/// Run the tool with `args` (argv[0] first). `stop` counts Ctrl+C presses (only `send` and
/// `listen` look at it). Returns the exit code.
pub fn run(args: &[String], env: &dyn Env, io: &dyn Io, stop: &AtomicUsize) -> i32 {
    let cli = match Cli::try_parse_from(args) {
        Ok(c) => c,
        Err(e) => {
            if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
                print!("{e}");
                return 0;
            }
            io.err(&format!("error: {}", arg_error(&e)));
            return 1;
        }
    };
    match dispatch(cli.cmd, env, io, stop) {
        Ok(code) => code,
        Err(CliError(m)) => {
            io.err(&format!("error: {}", m.split_whitespace().collect::<Vec<_>>().join(" ")));
            1
        }
    }
}

fn dispatch(cmd: Cmd, env: &dyn Env, io: &dyn Io, stop: &AtomicUsize) -> Result<i32, CliError> {
    match cmd {
        Cmd::Tx(a) => cmd_audio::cmd_tx(
            &cmd_audio::TxOpts {
                image: a.image,
                out: a.out,
                call: a.call,
                profile: a.profile.to_uppercase(),
                preset: preset(&a.preset.to_uppercase()),
                quality: a.quality,
                strips: a.strips,
                redundancy: a.redundancy,
                center: a.center,
            },
            io,
        ),
        Cmd::Rx(a) => cmd_audio::cmd_rx(&a.input, &a.outdir, a.center, io),
        Cmd::Sim(a) => cmd_audio::cmd_sim(&cmd_audio::SimOpts {
            input: a.input,
            out: a.out,
            snr: a.snr,
            channel: a.channel,
            offset: a.offset,
            ppm: a.ppm,
            seed: a.seed,
        }),
        Cmd::Loopback(a) => cmd_station::cmd_loopback(&cmd_station::LoopbackArgs {
            image: a.image,
            mode: a.mode,
            snr: a.snr,
            channel: a.channel,
            offset: a.offset,
            ppm: a.ppm,
            seed: a.seed,
            preset: preset(&a.preset.to_uppercase()),
            quality: a.quality,
            caller: a.caller,
            callee: a.callee,
            save_dir: a.save_dir,
            max_s: a.max_s,
            ask: a.ask,
            deaf_callee: a.deaf_callee,
        }),
        Cmd::Devices => cmd_station::cmd_devices(),
        Cmd::Config(a) => cmd_station::cmd_config(&a.sets, a.show),
        Cmd::Listen(a) => cmd_station::cmd_live(
            &cmd_station::LiveArgs {
                command: Command::Listen,
                image: None,
                preset: SizePreset::Qvga,
                quality: 60,
                seconds: a.seconds,
                callsign: None,
                family: Family::B,
            },
            env,
            io,
            stop,
        ),
        Cmd::Send(a) => cmd_station::cmd_live(
            &cmd_station::LiveArgs {
                command: Command::Send,
                image: Some(a.image),
                preset: preset(&a.preset.to_uppercase()),
                quality: a.quality,
                seconds: None,
                callsign: None,
                family: Family::B,
            },
            env,
            io,
            stop,
        ),
        Cmd::Connect(a) => cmd_station::cmd_live(
            &cmd_station::LiveArgs {
                command: Command::Connect,
                image: Some(a.image),
                preset: preset(&a.preset.to_uppercase()),
                quality: a.quality,
                seconds: None,
                callsign: Some(a.call),
                family: if a.family.eq_ignore_ascii_case("A") { Family::A } else { Family::B },
            },
            env,
            io,
            stop,
        ),
    }
}
