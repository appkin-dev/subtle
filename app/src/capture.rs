//! Sound on a Mac, for the core (subtle/audio_mac.py): `subtle-app capture list` names the
//! devices, `capture speakers NAME` and `capture mic NAME` write what one gives to stdout: a
//! line of JSON with its format, then its samples (32-bit floats, interleaved), until stdin
//! closes. What the Mac plays is a Core Audio tap on the output (macOS 14.6 and later).
//! It is done here and not in the core because the permissions, and what macOS says when
//! it asks for them, are this program's.

use std::io::{Read, Write};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, SupportedStreamConfig};
use serde_json::json;

type Failure = Box<dyn std::error::Error>;

/// Run `subtle-app capture ...`: the exit code.
pub fn run(args: &[String]) -> i32 {
    // Only for the core: started by launchd (`open --args capture ...`), another program's
    // recording would pass for Subtle's, with the permissions Subtle was given.
    if std::os::unix::process::parent_id() == 1 {
        eprintln!("only Subtle's core records with this");
        return 1;
    }
    let done = match args {
        [list] if list == "list" => list_devices(),
        [kind, name] if kind == "speakers" || kind == "mic" => record(kind == "speakers", name),
        _ => Err("usage: capture list | capture speakers NAME | capture mic NAME".into()),
    };
    match done {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn name(device: &Device) -> Result<String, Failure> {
    Ok(device.description()?.name().to_string())
}

/// The speakers are recorded as they play: an input stream on an output device is a tap.
fn format(device: &Device, speakers: bool) -> Result<SupportedStreamConfig, Failure> {
    Ok(if speakers { device.default_output_config()? } else { device.default_input_config()? })
}

fn list_devices() -> Result<(), Failure> {
    let host = cpal::default_host();
    let mut found = Vec::new();
    for speakers in [true, false] {
        let default = if speakers { host.default_output_device() } else { host.default_input_device() };
        let default = default.and_then(|d| name(&d).ok());
        let devices: Vec<Device> = if speakers { host.output_devices()?.collect() } else { host.input_devices()?.collect() };
        for device in devices {
            let (Ok(name), Ok(format)) = (name(&device), format(&device, speakers)) else { continue };
            found.push(json!({"name": name, "loopback": speakers, "channels": format.channels(),
                "rate": format.sample_rate(), "default": default.as_deref() == Some(name.as_str())}));
        }
    }
    println!("{}", json!(found));
    Ok(())
}

fn record(speakers: bool, wanted: &str) -> Result<(), Failure> {
    let host = cpal::default_host();
    let mut devices: Box<dyn Iterator<Item = Device>> =
        if speakers { Box::new(host.output_devices()?) } else { Box::new(host.input_devices()?) };
    let device = devices.find(|d| name(d).is_ok_and(|n| n == wanted)).ok_or("the device is not connected")?;
    let format = format(&device, speakers)?;
    if format.sample_format() != SampleFormat::F32 {
        return Err(format!("the device gives {}, not 32-bit floats", format.sample_format()).into());
    }
    let (chunks, coming) = std::sync::mpsc::sync_channel::<Vec<f32>>(256);
    let stream = device.build_input_stream(
        format.config(),
        // A reader that has stopped loses sound; Core Audio's thread never waits.
        move |data: &[f32], _: &cpal::InputCallbackInfo| drop(chunks.try_send(data.to_vec())),
        |e| {
            eprintln!("{e}");
            if !matches!(e.kind(), cpal::ErrorKind::Xrun) {
                std::process::exit(1); // the device is gone: the core sees the sound end
            }
        },
        None,
    )?;
    stream.play()?;
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}", json!({"channels": format.channels(), "rate": format.sample_rate()}))?;
    out.flush()?;
    std::thread::spawn(|| {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        std::process::exit(0);
    });
    for chunk in coming {
        let bytes: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
        out.write_all(&bytes)?;
        out.flush()?;
    }
    Ok(())
}
