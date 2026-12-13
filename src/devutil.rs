//! Audio device discovery and name-substring resolution.

use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{Device, Host};

pub fn find_output(host: &Host, name: Option<&str>) -> Result<Device> {
    match name {
        None => host
            .default_output_device()
            .context("no default output device found"),
        Some(n) => {
            let devices: Vec<Device> = host
                .output_devices()
                .context("failed to enumerate output devices")?
                .collect();
            match_device(&devices, n, "output")
        }
    }
}

pub fn find_input(host: &Host, name: Option<&str>) -> Result<Device> {
    match name {
        None => host.default_input_device().context(
            "no default input device found (use --loopback to tap a playback device instead)",
        ),
        Some(n) => {
            let devices: Vec<Device> = host
                .input_devices()
                .context("failed to enumerate input devices")?
                .collect();
            match_device(&devices, n, "input")
        }
    }
}

fn match_device(devices: &[Device], needle: &str, kind: &str) -> Result<Device> {
    let needle = needle.to_lowercase();
    let matches: Vec<&Device> = devices
        .iter()
        .filter(|d| d.to_string().to_lowercase().contains(&needle))
        .collect();
    match matches.len() {
        0 => {
            let names: Vec<String> = devices.iter().map(|d| d.to_string()).collect();
            bail!("no {kind} device matching '{needle}'. Available:\n  {}", names.join("\n  "));
        }
        1 => Ok(matches[0].clone()),
        _ => {
            let names: Vec<String> = matches.iter().map(|d| d.to_string()).collect();
            bail!(
                "ambiguous {kind} device '{needle}' — matches:\n  {}\nBe more specific.",
                names.join("\n  ")
            );
        }
    }
}

/// The raw WASAPI endpoint ID of a cpal device (usable with
/// `IMMDeviceEnumerator::GetDevice`).
pub fn endpoint_id(device: &Device) -> Result<String> {
    Ok(device
        .id()
        .context("failed to read device id")?
        .id()
        .to_string())
}