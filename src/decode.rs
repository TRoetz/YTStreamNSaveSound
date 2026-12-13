//! ffmpeg decoder: spawn ffmpeg to decode any input into raw f32le PCM on
//! stdout at a target sample rate / channel count.

use crate::util::find_on_path;
use anyhow::{Context, Result};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};

pub fn ffmpeg_path() -> Result<std::path::PathBuf> {
    find_on_path("ffmpeg").context(
        "ffmpeg not found on PATH. Install it (e.g. `winget install Gyan.FFmpeg`, 'choco install ffmpeg', \
         or https://www.gyan.dev/ffmpeg/builds/)",
    )
}

fn base_args(sample_rate: u32, channels: u16) -> Vec<String> {
    vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-f".into(),
        "f32le".into(),
        "-acodec".into(),
        "pcm_f32le".into(),
        "-ar".into(),
        sample_rate.to_string(),
        "-ac".into(),
        channels.to_string(),
        "-vn".into(),
        "pipe:1".into(),
    ]
}

/// Decode a local file to f32le PCM on stdout.
pub fn spawn_decode_file(input: &Path, sample_rate: u32, channels: u16) -> Result<Child> {
    let ffmpeg = ffmpeg_path()?;
    let mut c = Command::new(ffmpeg);
    c.args(["-hide_banner", "-loglevel", "error", "-i"]);
    c.arg(input);
    c.args(base_args(sample_rate, channels));
    c.stdout(Stdio::piped()).stderr(Stdio::inherit());
    c.spawn().context("failed to spawn ffmpeg")
}

/// Decode from a pipe (e.g. yt-dlp's stdout) to f32le PCM on stdout.
pub fn spawn_decode_pipe(stdin_from: ChildStdout, sample_rate: u32, channels: u16) -> Result<Child> {
    let ffmpeg = ffmpeg_path()?;
    let mut c = Command::new(ffmpeg);
    c.args(["-hide_banner", "-loglevel", "error", "-i", "pipe:0"]);
    c.args(base_args(sample_rate, channels));
    c.stdin(Stdio::from(stdin_from));
    c.stdout(Stdio::piped()).stderr(Stdio::inherit());
    c.spawn().context("failed to spawn ffmpeg")
}