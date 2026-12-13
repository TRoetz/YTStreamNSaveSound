//! WAV recording sink: consumes f32 chunks over a channel and writes a
//! 16-bit PCM WAV file, finalizing the header when the channel closes.

use crate::wavio::{WavWriter, f32_to_i16};
use anyhow::{Context, Result};
use std::path::Path;
use std::sync::mpsc::Receiver;

/// Spawn a thread that drains `rx` into a PCM-16 WAV at `path`.
/// Returns the join handle; the WAV is finalized when `rx` disconnects.
pub fn spawn_wav_sink(
    rx: Receiver<Vec<f32>>,
    path: impl AsRef<Path>,
    channels: u16,
    sample_rate: u32,
) -> Result<std::thread::JoinHandle<Result<u64>>> {
    let path = path.as_ref().to_path_buf();
    std::thread::Builder::new()
        .name("wav-sink".into())
        .spawn(move || {
            let mut writer = WavWriter::create_pcm16(&path, channels, sample_rate)
                .with_context(|| format!("cannot create {}", path.display()))?;
            let mut bytes = Vec::new();
            let mut written = 0u64;
            for chunk in rx {
                bytes.clear();
                bytes.reserve(chunk.len() * 2);
                for &s in &chunk {
                    bytes.extend_from_slice(&f32_to_i16(s).to_le_bytes());
                }
                writer.write_bytes(&bytes)?;
                written += bytes.len() as u64;
            }
            writer.finish()?;
            Ok(written)
        })
        .context("failed to spawn wav-sink thread")
}