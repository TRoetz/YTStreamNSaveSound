//! ytss — YouTube stream-and-save: download, play, record, and monitor audio.

mod capture;
mod decode;
mod devutil;
mod loopback;
mod output;
mod pump;
mod sink;
mod stream;
mod util;
mod wavio;
mod ytdlp;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use cpal::traits::{DeviceTrait, HostTrait};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

/// Set on Ctrl-C (first press) so worker threads wind down and the WAV is
/// finalized; a second press forces exit.
pub static STOP: AtomicBool = AtomicBool::new(false);

#[derive(Parser)]
#[command(
    name = "ytss",
    about = "YouTube stream-and-save: download, play, record, and monitor audio",
    version
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List audio output and input devices (* = default).
    Devices,
    /// Download the best audio for a YouTube URL to a file.
    Download {
        /// YouTube URL.
        url: String,
        /// Output path / yt-dlp template (default: "<title> [<id>].<ext>").
        #[arg(short, long)]
        output: Option<String>,
        /// Extract/transcode to this audio format (e.g. mp3, m4a, opus, wav).
        #[arg(long)]
        format: Option<String>,
        /// Fetch cookies from a browser (e.g. chrome, firefox, edge, brave)
        /// to access login-required or age-restricted content.
        #[arg(long, value_name = "BROWSER")]
        cookies_from_browser: Option<String>,
    },
    /// Play one or more audio/video files to an output device.
    Play {
        /// Input files.
        files: Vec<String>,
        /// Output device (substring match; default: system default).
        #[arg(long)]
        device: Option<String>,
    },
    /// Download (or --stream) a YouTube URL, play it, and record it to WAV.
    Watch {
        /// YouTube URL.
        url: String,
        /// Output device for playback (substring match).
        #[arg(long)]
        device: Option<String>,
        /// Recording path (default: "<title>.wav").
        #[arg(short, long)]
        output: Option<String>,
        /// Stream via pipe instead of downloading to a temp file first.
        #[arg(long)]
        stream: bool,
        /// Keep the temporary download (with --stream implies nothing).
        #[arg(long)]
        keep: bool,
        /// Stop after this many seconds.
        #[arg(long)]
        duration: Option<u64>,
        /// Fetch cookies from a browser (e.g. chrome, firefox, edge, brave)
        /// to access login-required or age-restricted content.
        #[arg(long, value_name = "BROWSER")]
        cookies_from_browser: Option<String>,
    },
    /// Record from an input device, or tap a playback device (--loopback).
    Record {
        /// Recording path (default: "record-<timestamp>.wav").
        #[arg(short, long)]
        output: Option<String>,
        /// Input device (substring match; default: system default).
        #[arg(long)]
        device: Option<String>,
        /// Tap a render device's mix instead of an input. Optional value =
        /// device substring; omit the value to tap the default render device.
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        loopback: Option<String>,
        /// Stop after this many seconds.
        #[arg(long)]
        duration: Option<u64>,
    },
    /// Capture audio, re-render it to an output device, and record to WAV —
    /// the "virtual sound device" you can watch through while recording.
    Monitor {
        /// Recording path (default: "monitor-<timestamp>.wav").
        #[arg(short, long)]
        output: Option<String>,
        /// Input device to capture (substring match; default: system default).
        #[arg(long)]
        from: Option<String>,
        /// Tap a render device's mix instead of an input (optional value =
        /// device substring; omit the value for the default render device).
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        loopback: Option<String>,
        /// Output device to re-render to (substring match; default: system default).
        #[arg(long)]
        to: Option<String>,
        /// Stop after this many seconds.
        #[arg(long)]
        duration: Option<u64>,
    },
}

/// Which capture source is running, so it can be stopped on shutdown.
enum Stopper {
    Cpal(cpal::Stream),
    Loopback(std::thread::JoinHandle<()>),
}

fn main() {
    install_ctrl_handler();
    let cli = Cli::parse();
    if let Err(e) = run(cli) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Devices => cmd_devices(),
        Cmd::Download { url, output, format, cookies_from_browser } => {
            cmd_download(&url, output.as_deref(), format.as_deref(), cookies_from_browser)
        }
        Cmd::Play { files, device } => cmd_play(&files, device.as_deref()),
        Cmd::Watch {
            url,
            device,
            output,
            stream,
            keep,
            duration,
            cookies_from_browser,
        } => cmd_watch(
            &url,
            device.as_deref(),
            output.as_deref(),
            stream,
            keep,
            duration,
            cookies_from_browser,
        ),
        Cmd::Record {
            output,
            device,
            loopback,
            duration,
        } => cmd_record(output.as_deref(), device.as_deref(), loopback.as_deref(), duration),
        Cmd::Monitor {
            output,
            from,
            loopback,
            to,
            duration,
        } => cmd_monitor(
            output.as_deref(),
            from.as_deref(),
            loopback.as_deref(),
            to.as_deref(),
            duration,
        ),
    }
}

fn cmd_devices() -> Result<()> {
    let host = cpal::default_host();
    // cpal's default_device() handle never compares equal to an enumerated
    // Specific device, so match on the resolved endpoint-id string instead.
    let default_id = |d: Option<cpal::Device>| d.and_then(|x| x.id().ok()).map(|x| x.id().to_string());
    let def_out = default_id(host.default_output_device());
    let def_in = default_id(host.default_input_device());
    println!("Output devices:");
    for d in host.output_devices().context("failed to enumerate output devices")? {
        let id = d.id().ok().map(|x| x.id().to_string());
        let mark = if id.is_some() && id == def_out { "*" } else { " " };
        println!("  {mark} {}", d);
    }
    println!("\nInput devices:");
    for d in host.input_devices().context("failed to enumerate input devices")? {
        let id = d.id().ok().map(|x| x.id().to_string());
        let mark = if id.is_some() && id == def_in { "*" } else { " " };
        println!("  {mark} {}", d);
    }
    Ok(())
}

fn cmd_download(url: &str, output: Option<&str>, format: Option<&str>, cookies: Option<String>) -> Result<()> {
    let ytdlp = ytdlp::YtDlp::resolve(cookies)?;
    let template = output.unwrap_or("%(title)s [%(id)s].%(ext)s").to_string();
    let mut c = ytdlp.download_cmd(url, &template, format);
    c.stdout(std::process::Stdio::inherit());
    let status = c.status().context("failed to run yt-dlp")?;
    if !status.success() {
        bail!("yt-dlp exited with {status}");
    }
    Ok(())
}

fn cmd_play(files: &[String], device_name: Option<&str>) -> Result<()> {
    if files.is_empty() {
        bail!("no input files given");
    }
    let host = cpal::default_host();
    let device = devutil::find_output(&host, device_name)?;
    let cfg = device
        .default_output_config()
        .context("failed to query output config")?;
    let rate = cfg.sample_rate();
    let channels = cfg.channels();
    for f in files {
        let path = PathBuf::from(f);
        let ffmpeg = decode::spawn_decode_file(&path, rate, channels)
            .with_context(|| format!("cannot decode {f}"))?;
        stream::run(ffmpeg, &device, None, None)
            .with_context(|| format!("failed to play {f}"))?;
        if STOP.load(Ordering::SeqCst) {
            break;
        }
    }
    Ok(())
}

fn cmd_watch(
    url: &str,
    device_name: Option<&str>,
    output: Option<&str>,
    stream_mode: bool,
    keep: bool,
    duration: Option<u64>,
    cookies: Option<String>,
) -> Result<()> {
    let ytdlp = ytdlp::YtDlp::resolve(cookies)?;
    let host = cpal::default_host();
    let device = devutil::find_output(&host, device_name)?;
    let cfg = device
        .default_output_config()
        .context("failed to query output config")?;
    let rate = cfg.sample_rate();
    let channels = cfg.channels();
    let dur = duration.map(Duration::from_secs);

    let title = ytdlp.title(url);
    let out_path = match output {
        Some(o) => with_wav_ext(PathBuf::from(o)),
        None => {
            let base = title
                .as_deref()
                .map(util::sanitize_filename)
                .unwrap_or_else(|| format!("ytss-{}", util::utc_timestamp()));
            PathBuf::from(format!("{base}.wav"))
        }
    };

    let recorded = if stream_mode {
        let mut ytdlp_proc = ytdlp::spawn_inherit(ytdlp.stream_cmd(url), "yt-dlp")?;
        let ytdlp_stdout = ytdlp_proc.stdout.take().context("yt-dlp stdout not piped")?;
        let ffmpeg = decode::spawn_decode_pipe(ytdlp_stdout, rate, channels)?;
        let res = stream::run(ffmpeg, &device, Some(&out_path), dur);
        let _ = ytdlp_proc.kill();
        let _ = ytdlp_proc.wait();
        res?
    } else {
        let tmpdir = std::env::temp_dir().join(format!(
            "ytss-{}-{}",
            std::process::id(),
            util::utc_timestamp()
        ));
        std::fs::create_dir_all(&tmpdir).context("failed to create temp dir")?;
        let template = tmpdir.join("source.%(ext)s");
        let mut c = ytdlp.download_cmd(url, &template.to_string_lossy(), None);
        c.stdout(std::process::Stdio::null());
        let status = c.status().context("failed to run yt-dlp")?;
        if !status.success() {
            let _ = std::fs::remove_dir_all(&tmpdir);
            bail!("yt-dlp exited with {status}");
        }
        let downloaded = std::fs::read_dir(&tmpdir)
            .context("failed to read temp dir")?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.is_file());
        let Some(downloaded) = downloaded else {
            let _ = std::fs::remove_dir_all(&tmpdir);
            bail!("yt-dlp produced no file in {}", tmpdir.display());
        };
        let ffmpeg = decode::spawn_decode_file(&downloaded, rate, channels)
            .context("cannot decode downloaded audio")?;
        let res = stream::run(ffmpeg, &device, Some(&out_path), dur);
        if !keep {
            let _ = std::fs::remove_dir_all(&tmpdir);
        }
        res?
    };

    println!("Recorded {} bytes to {}", recorded, out_path.display());
    Ok(())
}

fn cmd_record(
    output: Option<&str>,
    device_name: Option<&str>,
    loopback: Option<&str>,
    duration: Option<u64>,
) -> Result<()> {
    let host = cpal::default_host();
    let out_path = match output {
        Some(o) => with_wav_ext(PathBuf::from(o)),
        None => PathBuf::from(format!("record-{}.wav", util::utc_timestamp())),
    };
    let dur = duration.map(Duration::from_secs);

    let (tx, rx) = channel::<Vec<f32>>();
    let (channels, sample_rate, stopper) = if let Some(lp) = loopback {
        let endpoint_id = resolve_tap_endpoint(&host, lp)?;
        let (fmt_tx, fmt_rx) = channel();
        let handle = loopback::spawn_loopback(endpoint_id, tx, None, fmt_tx)?;
        let fmt = fmt_rx
            .recv()
            .context("loopback thread exited before reporting format")??;
        (fmt.channels, fmt.sample_rate, Stopper::Loopback(handle))
    } else {
        let dev = devutil::find_input(&host, device_name)?;
        let (in_stream, ch, rate) = capture::spawn_input(&dev, tx, None)?;
        (ch, rate, Stopper::Cpal(in_stream))
    };

    let sink = sink::spawn_wav_sink(rx, &out_path, channels, sample_rate)?;
    let source = if loopback.is_some() { "loopback" } else { "input" };
    println!(
        "Recording from {source} to {} ({channels} ch, {sample_rate} Hz) — Ctrl-C to stop",
        out_path.display()
    );

    wait_until_stop(dur);
    STOP.store(true, Ordering::SeqCst);

    match stopper {
        Stopper::Cpal(s) => drop(s),
        Stopper::Loopback(h) => {
            let _ = h.join();
        }
    }
    let written = sink.join().expect("wav-sink thread panicked")?;
    println!("Wrote {written} bytes to {}", out_path.display());
    Ok(())
}

fn cmd_monitor(
    output: Option<&str>,
    from_device: Option<&str>,
    loopback: Option<&str>,
    to_device: Option<&str>,
    duration: Option<u64>,
) -> Result<()> {
    let host = cpal::default_host();
    let out_path = match output {
        Some(o) => with_wav_ext(PathBuf::from(o)),
        None => PathBuf::from(format!("monitor-{}.wav", util::utc_timestamp())),
    };
    let dur = duration.map(Duration::from_secs);

    let pump = std::sync::Arc::new(pump::Pump::new());
    let (tx, rx) = channel::<Vec<f32>>();

    let out_dev = devutil::find_output(&host, to_device)?;
    let out_stream = output::spawn_output(&out_dev, pump.clone())?;

    let (channels, sample_rate, stopper) = if let Some(lp) = loopback {
        let endpoint_id = resolve_tap_endpoint(&host, lp)?;
        let (fmt_tx, fmt_rx) = channel();
        let handle = loopback::spawn_loopback(endpoint_id, tx, Some(pump.clone()), fmt_tx)?;
        let fmt = fmt_rx
            .recv()
            .context("loopback thread exited before reporting format")??;
        (fmt.channels, fmt.sample_rate, Stopper::Loopback(handle))
    } else {
        let dev = devutil::find_input(&host, from_device)?;
        let (in_stream, ch, rate) = capture::spawn_input(&dev, tx, Some(pump.clone()))?;
        (ch, rate, Stopper::Cpal(in_stream))
    };

    let sink = sink::spawn_wav_sink(rx, &out_path, channels, sample_rate)?;
    let source = if loopback.is_some() { "loopback" } else { "input" };
    println!(
        "Monitoring {source} -> {} and recording to {} — Ctrl-C to stop",
        out_dev,
        out_path.display()
    );

    wait_until_stop(dur);
    STOP.store(true, Ordering::SeqCst);

    match stopper {
        Stopper::Cpal(s) => drop(s),
        Stopper::Loopback(h) => {
            let _ = h.join();
        }
    }
    drop(out_stream);
    pump.request_stop();
    let written = sink.join().expect("wav-sink thread panicked")?;
    println!("Wrote {written} bytes to {}", out_path.display());
    Ok(())
}

/// Resolve a `--loopback` value to a WASAPI endpoint id. `Some("")` (flag with
/// no value) taps the default render device; a non-empty value is matched
/// against output device names.
fn resolve_tap_endpoint(host: &cpal::Host, lp: &str) -> Result<Option<String>> {
    if lp.is_empty() {
        return Ok(None);
    }
    let dev = devutil::find_output(host, Some(lp))?;
    Ok(Some(devutil::endpoint_id(&dev)?))
}

fn wait_until_stop(dur: Option<Duration>) {
    let start = Instant::now();
    loop {
        if STOP.load(Ordering::SeqCst) {
            break;
        }
        if let Some(d) = dur {
            if start.elapsed() >= d {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn with_wav_ext(p: PathBuf) -> PathBuf {
    if p.extension()
        .map(|e| e.eq_ignore_ascii_case("wav"))
        .unwrap_or(false)
    {
        p
    } else {
        p.with_extension("wav")
    }
}

fn install_ctrl_handler() {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    unsafe {
        // Best-effort: if there is no console, this just fails and we keep the
        // default Ctrl-C behaviour.
        let _ = SetConsoleCtrlHandler(Some(ctrl_handler), true);
    }
}

unsafe extern "system" fn ctrl_handler(ctrl_type: u32) -> windows::core::BOOL {
    use windows::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT};
    match ctrl_type {
        CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT => {
            if !STOP.load(Ordering::SeqCst) {
                STOP.store(true, Ordering::SeqCst);
                windows::core::BOOL(1) // handled: wind down gracefully
            } else {
                windows::core::BOOL(0) // second press: default (terminate)
            }
        }
        _ => windows::core::BOOL(0),
    }
}