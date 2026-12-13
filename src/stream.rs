//! ffmpeg playback engine: decodes to f32le on stdout and fans out to an
//! output device (via a backpressured [`Pump`]) and an optional WAV recorder.
//!
//! Decoding is paced to realtime by the pump's backpressure, so the WAV
//! recording tracks what is actually being listened to and memory stays bounded.

use crate::output::spawn_output;
use crate::pump::Pump;
use crate::sink::spawn_wav_sink;
use anyhow::{Context, Result};
use cpal::traits::DeviceTrait;
use cpal::Device;
use std::io::Read;
use std::path::Path;
use std::process::Child;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

/// Run `ffmpeg` (stdout = f32le PCM) to `device`, recording to `record_path`
/// if given. Returns when ffmpeg reaches EOF and the pump drains, when
/// `duration` elapses, or on Ctrl-C (crate::STOP).
pub fn run(
    mut ffmpeg: Child,
    device: &Device,
    record_path: Option<&Path>,
    duration: Option<Duration>,
) -> Result<u64> {
    let stdout = ffmpeg.stdout.take().context("ffmpeg stdout was not piped")?;

    let cfg = device
        .default_output_config()
        .context("failed to query output config")?;
    let channels = cfg.channels();
    let sample_rate = cfg.sample_rate();

    let pump = Arc::new(Pump::new());
    let out_stream = spawn_output(device, pump.clone()).context("failed to start output")?;

    let (tx, rx) = channel::<Vec<f32>>();
    let record = record_path.is_some();
    let sink = if let Some(p) = record_path {
        Some(spawn_wav_sink(rx, p, channels, sample_rate)?)
    } else {
        drop(rx);
        None
    };

    let eof = Arc::new(AtomicBool::new(false));
    let eof_r = eof.clone();
    let pump_r = pump.clone();
    let reader = std::thread::Builder::new()
        .name("ffmpeg-reader".into())
        .spawn(move || {
            let mut stdout = stdout;
            let mut buf = vec![0u8; 16384];
            loop {
                if crate::STOP.load(Ordering::SeqCst) {
                    break;
                }
                match stdout.read(&mut buf) {
                    Ok(0) => break, // EOF
                    Ok(n) => {
                        let samples: Vec<f32> = buf[..n]
                            .chunks_exact(4)
                            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                            .collect();
                        if samples.is_empty() {
                            continue;
                        }
                        if record {
                            let _ = tx.send(samples.clone());
                        }
                        if !pump_r.push(&samples) {
                            break; // stop requested
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            eof_r.store(true, Ordering::SeqCst);
            // tx drops here -> wav-sink finalizes
        })
        .context("failed to spawn ffmpeg reader thread")?;

    let start = Instant::now();
    loop {
        if crate::STOP.load(Ordering::SeqCst) {
            break;
        }
        if let Some(dur) = duration {
            if start.elapsed() >= dur {
                break;
            }
        }
        if eof.load(Ordering::SeqCst) && pump.is_empty() {
            // Let the device's own buffer play out before tearing down.
            std::thread::sleep(Duration::from_millis(120));
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // Wind down: kill ffmpeg first so it can never write to the PCM pipe
    // after the reader tears the read end down; that race made ffmpeg log
    // "Error muxing a packet" on every stop. Then wake the reader, stop the
    // audio output, and join the worker threads.
    let _ = ffmpeg.kill();
    let _ = ffmpeg.wait();
    pump.request_stop();
    drop(out_stream);
    let _ = reader.join();
    let recorded_bytes = match sink {
        Some(h) => h.join().expect("wav-sink thread panicked")?,
        None => 0,
    };
    Ok(recorded_bytes)
}