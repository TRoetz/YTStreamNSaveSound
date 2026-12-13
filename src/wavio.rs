//! Minimal streaming WAV writing (16-bit PCM) with periodic header patching,
//! in-place RF64 promotion past 4 GiB, and Drop-finalization.

use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;

/// Clamped, rounded f32 [-1, 1] -> 16-bit PCM.
pub fn f32_to_i16(s: f32) -> i16 {
    (s.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

/// Clamped, rounded f32 [-1, 1] -> unsigned 16-bit PCM (centre 32768).
pub fn f32_to_u16(s: f32) -> u16 {
    ((s.clamp(-1.0, 1.0) + 1.0) * 32767.5).round() as u16
}

/// Clamped, rounded f32 [-1, 1] -> 32-bit PCM.
pub fn f32_to_i32(s: f32) -> i32 {
    (s.clamp(-1.0, 1.0) * 2_147_483_647.0).round() as i32
}

/// Fixed header length: RIFF(12) + JUNK/ds64 slot(36) + fmt (24) + data hdr(8).
/// The 36-byte slot after `WAVE` holds a `JUNK` filler while the file is
/// under 4 GiB and becomes the `ds64` chunk on promotion, so audio never
/// moves — the same reservation trick FFmpeg's wav muxer uses in its
/// `rf64=auto` mode (EBU Tech 3306).
const HEADER_LEN: u64 = 80;

/// Bytes between the end of the RIFF size field and the end of the header:
/// the 32-bit size field counts `data_bytes + RIFF_SIZE_OVERHEAD`.
const RIFF_SIZE_OVERHEAD: u64 = HEADER_LEN - 8;

/// Re-write the header this often (in data bytes written). A hard kill
/// (TerminateProcess) never runs Drop, so periodic patching guarantees the
/// file on disk stays valid, stale by at most one interval.
const PATCH_INTERVAL: u64 = 1 << 20; // 1 MiB

/// The 32-bit RIFF size field cannot count past `u32::MAX`; beyond that the
/// file must be promoted to RF64, whose ds64 chunk carries 64-bit sizes.
fn needs_promotion(data_bytes: u64) -> bool {
    data_bytes > (u32::MAX as u64) - RIFF_SIZE_OVERHEAD
}

/// Canonical PCM WAV header, 80 bytes: `RIFF`+`WAVE`+`JUNK`(28)+`fmt `+`data`,
/// or — with `rf64` — `RF64`+`WAVE`+`ds64`+`fmt `+`data` where the 32-bit size
/// fields read `0xFFFFFFFF` and the true sizes live in `ds64` (little-endian:
/// riffSize, dataSize, sampleCount in frames, tableLength).
fn wav_header(channels: u16, sample_rate: u32, format_tag: u16, bits: u16, data_len: u64, rf64: bool) -> [u8; 80] {
    let mut h = [0u8; 80];
    // fmt chunk (offset 48) — identical in both flavours.
    h[48..52].copy_from_slice(b"fmt ");
    h[52..56].copy_from_slice(&16u32.to_le_bytes());
    h[56..58].copy_from_slice(&format_tag.to_le_bytes());
    h[58..60].copy_from_slice(&channels.to_le_bytes());
    h[60..64].copy_from_slice(&sample_rate.to_le_bytes());
    let byte_rate = sample_rate * channels as u32 * bits as u32 / 8;
    h[64..68].copy_from_slice(&byte_rate.to_le_bytes());
    h[68..70].copy_from_slice(&((channels as u32 * bits as u32 / 8) as u16).to_le_bytes());
    h[70..72].copy_from_slice(&bits.to_le_bytes());
    // data chunk header (offset 72).
    h[72..76].copy_from_slice(b"data");
    if rf64 {
        h[0..4].copy_from_slice(b"RF64");
        h[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        h[8..12].copy_from_slice(b"WAVE");
        h[12..16].copy_from_slice(b"ds64");
        h[16..20].copy_from_slice(&28u32.to_le_bytes());
        h[20..28].copy_from_slice(&(HEADER_LEN - 8 + data_len).to_le_bytes());
        h[28..36].copy_from_slice(&data_len.to_le_bytes());
        h[36..44].copy_from_slice(&(data_len / (channels as u64 * (bits as u64 / 8))).to_le_bytes());
        h[44..48].copy_from_slice(&0u32.to_le_bytes()); // no size-table entries
        h[76..80].copy_from_slice(&u32::MAX.to_le_bytes()); // real size in ds64
    } else {
        h[0..4].copy_from_slice(b"RIFF");
        // Promotion guarantees the cast fits (see patch_header).
        h[4..8].copy_from_slice(&((HEADER_LEN - 8 + data_len) as u32).to_le_bytes());
        h[8..12].copy_from_slice(b"WAVE");
        h[12..16].copy_from_slice(b"JUNK");
        h[16..20].copy_from_slice(&28u32.to_le_bytes());
        // 20..48: JUNK filler stays zero — exactly the ds64 footprint.
        h[76..80].copy_from_slice(&(data_len as u32).to_le_bytes());
    }
    h
}

/// Streaming 16-bit PCM WAV writer. The header carries the real data length
/// at all times: re-written every [`PATCH_INTERVAL`] bytes and again on
/// [`finish`](Self::finish) / Drop — so even an aborted session leaves a
/// playable file. Past 4 GiB the header is promoted in place to RF64
/// (ds64 64-bit sizes), so recordings of any length stay valid.
pub struct WavWriter {
    file: File,
    channels: u16,
    sample_rate: u32,
    data_bytes: u64,
    patched_at: u64,
    finished: bool,
    rf64: bool,
}

impl WavWriter {
    pub fn create_pcm16(path: &Path, channels: u16, sample_rate: u32) -> io::Result<Self> {
        let mut file = File::create(path)?;
        file.write_all(&wav_header(channels, sample_rate, 1, 16, 0, false))?;
        Ok(Self {
            file,
            channels,
            sample_rate,
            data_bytes: 0,
            patched_at: 0,
            finished: false,
            rf64: false,
        })
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)?;
        self.data_bytes += bytes.len() as u64;
        if self.data_bytes - self.patched_at >= PATCH_INTERVAL {
            self.patch_header()?;
            self.patched_at = self.data_bytes;
        }
        Ok(())
    }

    /// Re-write the header with the current data length, promoting to RF64
    /// first if the 32-bit size fields would overflow, and leave the cursor
    /// at the append point.
    fn patch_header(&mut self) -> io::Result<()> {
        if !self.rf64 && needs_promotion(self.data_bytes) {
            self.rf64 = true;
        }
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&wav_header(
            self.channels,
            self.sample_rate,
            1,
            16,
            self.data_bytes,
            self.rf64,
        ))?;
        self.file.seek(SeekFrom::Start(HEADER_LEN + self.data_bytes))?;
        Ok(())
    }

    pub fn finish(&mut self) -> io::Result<()> {
        if self.finished {
            return Ok(());
        }
        self.patch_header()?;
        self.file.flush()?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for WavWriter {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simulate a hard kill (no Drop, no finish): the periodically patched
    /// header must still be valid and near-current.
    #[test]
    fn hard_kill_leaves_valid_header() {
        let path = std::env::temp_dir().join("ytss-wavio-hardkill-test.wav");
        let chunk = vec![0u8; 64 * 1024];
        let written;
        {
            let mut w = WavWriter::create_pcm16(&path, 2, 48000).unwrap();
            for _ in 0..(PATCH_INTERVAL / chunk.len() as u64 + 2) {
                w.write_bytes(&chunk).unwrap();
            }
            written = w.data_bytes;
            std::mem::forget(w);
        }
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[12..16], b"JUNK"); // ds64 slot reserved
        let riff = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as u64;
        let data = u32::from_le_bytes(bytes[76..80].try_into().unwrap()) as u64;
        assert_eq!(riff, HEADER_LEN - 8 + data);
        assert!(data >= PATCH_INTERVAL, "periodic patch never fired");
        assert!(data <= written);
        assert_eq!(bytes.len(), (HEADER_LEN + written) as usize);
        std::fs::remove_file(&path).ok();
    }

    /// The promotion threshold: the 32-bit RIFF size field counts
    /// data_bytes + 72 and must stay <= u32::MAX.
    #[test]
    fn promotion_threshold() {
        assert!(!needs_promotion(u32::MAX as u64 - RIFF_SIZE_OVERHEAD));
        assert!(needs_promotion(u32::MAX as u64 - RIFF_SIZE_OVERHEAD + 1));
        assert!(needs_promotion(u64::MAX));
    }

    /// Byte-exact against the reference RF64 layout for 5,000,000,000 bytes of
    /// 16-bit stereo audio (worked example from fileformats.org, EBU Tech
    /// 3306): ds64 sizes and the 0xFFFFFFFF size markers.
    #[test]
    fn rf64_header_matches_reference() {
        let h = wav_header(2, 48000, 1, 16, 5_000_000_000, true);
        let expected: [u8; 48] = [
            0x52, 0x46, 0x36, 0x34, 0xFF, 0xFF, 0xFF, 0xFF, 0x57, 0x41, 0x56, 0x45, // RF64....WAVE
            0x64, 0x73, 0x36, 0x34, 0x1C, 0x00, 0x00, 0x00, // ds64....
            0x48, 0xF2, 0x05, 0x2A, 0x01, 0x00, 0x00, 0x00, // riffSize 5_000_000_072
            0x00, 0xF2, 0x05, 0x2A, 0x01, 0x00, 0x00, 0x00, // dataSize 5_000_000_000
            0x80, 0x7C, 0x81, 0x4A, 0x00, 0x00, 0x00, 0x00, // sampleCount 1_250_000_000
            0x00, 0x00, 0x00, 0x00, // tableLength 0
        ];
        assert_eq!(h[0..48], expected);
        assert_eq!(&h[72..76], b"data");
        assert_eq!(&h[76..80], &u32::MAX.to_le_bytes());
    }

    /// A promoted writer emits a complete, self-consistent RF64 file. The
    /// file is left in temp (fixed name) so it can be checked with ffprobe.
    #[test]
    fn promoted_writer_emits_rf64() {
        let path = std::env::temp_dir().join("ytss-wavio-rf64-promoted-test.wav");
        let chunk = vec![0x55u8; 1000];
        let written;
        {
            let mut w = WavWriter::create_pcm16(&path, 2, 48000).unwrap();
            w.write_bytes(&chunk).unwrap();
            w.rf64 = true; // stand in for crossing the 4 GiB threshold
            w.patch_header().unwrap();
            written = w.data_bytes;
            w.finish().unwrap();
        }
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..4], b"RF64");
        assert_eq!(&bytes[4..8], &u32::MAX.to_le_bytes());
        assert_eq!(&bytes[12..16], b"ds64");
        let riff = u64::from_le_bytes(bytes[20..28].try_into().unwrap());
        let data = u64::from_le_bytes(bytes[28..36].try_into().unwrap());
        let samples = u64::from_le_bytes(bytes[36..44].try_into().unwrap());
        assert_eq!(riff, HEADER_LEN - 8 + written);
        assert_eq!(data, written);
        assert_eq!(samples, written / 4); // stereo 16-bit frames
        assert_eq!(u32::from_le_bytes(bytes[44..48].try_into().unwrap()), 0);
        assert_eq!(&bytes[76..80], &u32::MAX.to_le_bytes());
        assert_eq!(bytes.len(), (HEADER_LEN + written) as usize);
        // Not removed: run `ffprobe <this path>` to confirm a real demuxer
        // accepts the promoted output.
    }
}