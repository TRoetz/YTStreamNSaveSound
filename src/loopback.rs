//! WASAPI loopback capture via COM: taps the mix of a render endpoint so we
//! can record (and optionally re-render) whatever is being played — including
//! a browser or another app — without a virtual-audio driver.
//!
//! Runs entirely on one STA thread (COM apartment); the sample rate / channel
//! count of the mix format is reported back over `fmt_tx` before capture starts.

use crate::pump::Pump;
use anyhow::{Context, Result};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::time::Duration;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, EDataFlow, ERole, IAudioCaptureClient,
    IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::core::PCWSTR;

const WAVE_FORMAT_EXTENSIBLE: u16 = 0xfffe;
const SUBFORMAT_IEEE_FLOAT: u32 = 3;
const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 2;

/// Sample rate / channel count of the tapped mix, reported to the caller.
#[derive(Clone, Copy, Debug)]
pub struct LoopbackFmt {
    pub channels: u16,
    pub sample_rate: u32,
}

/// How to interpret raw mix-buffer bytes.
#[derive(Clone, Copy)]
struct ConvInfo {
    channels: u16,
    block_align: u16,
    is_float: bool,
    bits: u16,
}

/// Spawn the loopback capture thread. `endpoint_id` is a cpal device id (the
/// render device to tap); `None` uses the system default render endpoint.
/// `fmt_tx` receives exactly one message: `Ok(fmt)` once capture is running,
/// or `Err` if setup failed. Audio chunks go to `tx` (and `pump`, if given).
pub fn spawn_loopback(
    endpoint_id: Option<String>,
    tx: Sender<Vec<f32>>,
    pump: Option<Arc<Pump>>,
    fmt_tx: Sender<Result<LoopbackFmt>>,
) -> Result<std::thread::JoinHandle<()>> {
    let handle = std::thread::spawn(move || {
        // S_OK / S_FALSE / RPC_E_CHANGED_MODE all leave COM usable on this
        // thread; a hard failure surfaces later from CoCreateInstance.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let result = run_loopback(endpoint_id, tx, pump, fmt_tx);
        unsafe { CoUninitialize() };
        if let Err(e) = result {
            eprintln!("loopback capture error: {e:#}");
        }
    });
    Ok(handle)
}

fn run_loopback(
    endpoint_id: Option<String>,
    tx: Sender<Vec<f32>>,
    pump: Option<Arc<Pump>>,
    fmt_tx: Sender<Result<LoopbackFmt>>,
) -> Result<()> {
    match unsafe { setup_loopback(endpoint_id) } {
        Ok((client, capture, fmt, conv)) => {
            let _ = fmt_tx.send(Ok(fmt));
            let result = unsafe { capture_loop(&client, &capture, tx, pump, conv) };
            unsafe {
                let _ = client.Stop();
            }
            result
        }
        Err(e) => {
            let _ = fmt_tx.send(Err(anyhow::anyhow!("{e:#}")));
            Err(e)
        }
    }
}

unsafe fn setup_loopback(
    endpoint_id: Option<String>,
) -> Result<(IAudioClient, IAudioCaptureClient, LoopbackFmt, ConvInfo)> {
    // SAFETY: the COM/FFI calls below are safe to invoke here; `endpoint_id`
    // is either None (default render endpoint) or a valid endpoint id string.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("CoCreateInstance(MMDeviceEnumerator) failed")?;
        let device = resolve_device(&enumerator, endpoint_id.as_deref())?;
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .context("Activate(IAudioClient) failed")?;
        let mix_ptr = client.GetMixFormat().context("GetMixFormat failed")?;
        let (fmt, conv) = parse_mix_format(mix_ptr)?;
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                0,
                0,
                mix_ptr,
                None,
            )
            .context("Initialize(loopback) failed")?;
        CoTaskMemFree(Some(mix_ptr as *const std::ffi::c_void));
        let capture: IAudioCaptureClient = client
            .GetService()
            .context("GetService(IAudioCaptureClient) failed")?;
        client.Start().context("IAudioClient::Start failed")?;
        Ok((client, capture, fmt, conv))
    }
}

unsafe fn resolve_device(
    enumerator: &IMMDeviceEnumerator,
    endpoint_id: Option<&str>,
) -> Result<IMMDevice> {
    unsafe {
        if let Some(id) = endpoint_id {
            let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
            enumerator
                .GetDevice(PCWSTR(wide.as_ptr()))
                .context("GetDevice(endpoint id) failed")
        } else {
            // eRender = 0, eMultimedia = 1
            enumerator
                .GetDefaultAudioEndpoint(EDataFlow(0), ERole(1))
                .context("GetDefaultAudioEndpoint(eRender) failed")
        }
    }
}

/// Read the mix format pointed to by `ptr` and decide how to convert it.
///
/// # Safety
/// `ptr` must point to a valid `WAVEFORMATEX` (possibly `WAVEFORMATEXTENSIBLE`)
/// returned by `IAudioClient::GetMixFormat`.
unsafe fn parse_mix_format(ptr: *const WAVEFORMATEX) -> Result<(LoopbackFmt, ConvInfo)> {
    unsafe {
        let w_format_tag = (*ptr).wFormatTag;
        let channels = (*ptr).nChannels;
        let sample_rate = (*ptr).nSamplesPerSec;
        let block_align = (*ptr).nBlockAlign;
        let bits = (*ptr).wBitsPerSample;

        let mut is_float = w_format_tag == 3; // WAVE_FORMAT_IEEE_FLOAT
        if w_format_tag == WAVE_FORMAT_EXTENSIBLE {
            let ext = ptr as *const WAVEFORMATEXTENSIBLE;
            is_float = (*ext).SubFormat.data1 == SUBFORMAT_IEEE_FLOAT;
        }

        let fmt = LoopbackFmt {
            channels,
            sample_rate,
        };
        let conv = ConvInfo {
            channels,
            block_align,
            is_float,
            bits,
        };
        Ok((fmt, conv))
    }
}

unsafe fn capture_loop(
    client: &IAudioClient,
    capture: &IAudioCaptureClient,
    tx: Sender<Vec<f32>>,
    pump: Option<Arc<Pump>>,
    conv: ConvInfo,
) -> Result<()> {
    // SAFETY: `client`/`capture` are live COM interfaces owned by the caller;
    // the buffer pointer from GetBuffer is only read before ReleaseBuffer.
    unsafe {
        loop {
            if crate::STOP.load(Ordering::SeqCst) {
                break;
            }
            let padding = client.GetCurrentPadding().context("GetCurrentPadding")?;
            if padding == 0 {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut frames: u32 = 0;
            let mut flags: u32 = 0;
            capture
                .GetBuffer(&mut ptr, &mut frames, &mut flags, None, None)
                .context("IAudioCaptureClient::GetBuffer")?;
            if frames > 0 {
                let n_samples = (frames as usize) * (conv.channels as usize);
                let f32data = if (flags & AUDCLNT_BUFFERFLAGS_SILENT) != 0 {
                    vec![0.0; n_samples]
                } else {
                    let bytes = std::slice::from_raw_parts(
                        ptr,
                        (frames as usize) * (conv.block_align as usize),
                    );
                    convert_to_f32(bytes, conv.is_float, conv.bits)
                };
                if let Some(p) = &pump {
                    p.try_push(&f32data);
                }
                let _ = tx.send(f32data);
            } else {
                std::thread::sleep(Duration::from_millis(2));
            }
            capture.ReleaseBuffer(frames).context("ReleaseBuffer")?;
        }
        Ok(())
    }
}

/// Convert interleaved raw mix bytes to interleaved f32 [-1, 1].
fn convert_to_f32(bytes: &[u8], is_float: bool, bits: u16) -> Vec<f32> {
    let mut out = Vec::with_capacity(bytes.len() / 2);
    if is_float {
        for c in bytes.chunks_exact(4) {
            out.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        }
    } else {
        match bits {
            16 => {
                for c in bytes.chunks_exact(2) {
                    out.push(i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0);
                }
            }
            32 => {
                for c in bytes.chunks_exact(4) {
                    out.push(i32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f32 / 2_147_483_648.0);
                }
            }
            24 => {
                for c in bytes.chunks_exact(3) {
                    let v =
                        ((c[0] as i32) | ((c[1] as i32) << 8) | ((c[2] as i32) << 16)) << 8 >> 8;
                    out.push(v as f32 / 8_388_608.0);
                }
            }
            _ => {}
        }
    }
    out
}