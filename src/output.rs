//! cpal output stream fed from a [`Pump`].

use crate::pump::Pump;
use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream};
use std::sync::Arc;

/// Build and start an output stream on `device` that drains `pump` into the
/// device's native sample format. The returned [`Stream`] must be kept alive
/// (dropping it stops playback).
pub fn spawn_output(device: &Device, pump: Arc<Pump>) -> Result<Stream> {
    let cfg = device
        .default_output_config()
        .context("failed to query output config")?;
    let stream_cfg = cfg.config();
    let fmt = cfg.sample_format();
    let err_fn = |e| eprintln!("output stream error: {e}");

    let stream = match fmt {
        SampleFormat::F32 => {
            let p = pump.clone();
            device
                .build_output_stream::<f32, _, _>(
                    stream_cfg,
                    move |data: &mut [f32], _| p.drain_into_f32(data),
                    err_fn,
                    None,
                )
                .context("failed to build f32 output stream")?
        }
        SampleFormat::I16 => {
            let p = pump.clone();
            device
                .build_output_stream::<i16, _, _>(
                    stream_cfg,
                    move |data: &mut [i16], _| p.drain_into_i16(data),
                    err_fn,
                    None,
                )
                .context("failed to build i16 output stream")?
        }
        SampleFormat::U16 => {
            let p = pump.clone();
            device
                .build_output_stream::<u16, _, _>(
                    stream_cfg,
                    move |data: &mut [u16], _| p.drain_into_u16(data),
                    err_fn,
                    None,
                )
                .context("failed to build u16 output stream")?
        }
        SampleFormat::I32 => {
            let p = pump.clone();
            device
                .build_output_stream::<i32, _, _>(
                    stream_cfg,
                    move |data: &mut [i32], _| p.drain_into_i32(data),
                    err_fn,
                    None,
                )
                .context("failed to build i32 output stream")?
        }
        other => bail!("unsupported output sample format: {other:?} (supported: F32/I16/U16/I32)"),
    };

    stream.play().context("failed to start output stream")?;
    Ok(stream)
}