//! cpal input capture: reads a device and emits f32 chunks to a channel and
//! optionally a [`Pump`] (for monitor re-rendering).

use crate::pump::Pump;
use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream};
use std::sync::Arc;
use std::sync::mpsc::Sender;

/// Start capturing from `device`. Each callback converts samples to f32 and
/// sends them to `tx`; if `pump` is given, samples are also try_pushed there
/// (non-blocking, for monitor re-rendering). Returns the live [`Stream`] (must
/// be kept alive) plus the device's channel count and sample rate.
pub fn spawn_input(
    device: &Device,
    tx: Sender<Vec<f32>>,
    pump: Option<Arc<Pump>>,
) -> Result<(Stream, u16, u32)> {
    let cfg = device
        .default_input_config()
        .context("failed to query input config")?;
    let channels = cfg.channels();
    let sample_rate = cfg.sample_rate();
    let stream_cfg = cfg.config();
    let fmt = cfg.sample_format();
    let err_fn = |e| eprintln!("input stream error: {e}");

    let stream = match fmt {
        SampleFormat::F32 => {
            device
                .build_input_stream::<f32, _, _>(
                    stream_cfg,
                    move |data: &[f32], _| {
                        if let Some(p) = &pump {
                            p.try_push(data);
                        }
                        let _ = tx.send(data.to_vec());
                    },
                    err_fn,
                    None,
                )
                .context("failed to build f32 input stream")?
        }
        SampleFormat::I16 => {
            device
                .build_input_stream::<i16, _, _>(
                    stream_cfg,
                    move |data: &[i16], _| {
                        let f32data: Vec<f32> = data.iter().map(|&s| s as f32 / 32768.0).collect();
                        if let Some(p) = &pump {
                            p.try_push(&f32data);
                        }
                        let _ = tx.send(f32data);
                    },
                    err_fn,
                    None,
                )
                .context("failed to build i16 input stream")?
        }
        other => bail!("unsupported input sample format: {other:?} (supported: F32/I16)"),
    };

    stream.play().context("failed to start input stream")?;
    Ok((stream, channels, sample_rate))
}