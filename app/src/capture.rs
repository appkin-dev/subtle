//! Sound on a Mac, for the core (subtle/audio_mac.py). The core asks for it on its stdout,
//! {"type": "sound", "what", "to"}, and is answered on the socket `to`, which it listens on:
//! - "list": a line of JSON, its devices;
//! - "speakers" or "mic", with the device's "name": a line of JSON with the format, then the
//!   samples (32-bit floats, interleaved), until either side closes the socket.
//!
//! Or {"error"}. What the Mac plays is a Core Audio tap on the output (macOS 14.6 and later).
//! It is done here and not in the core because the permissions, and what macOS says when it
//! asks for them, are this program's; and by the Subtle that runs, not by a command of this
//! program, which any other could start to record with those permissions.

use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{sync_channel, Receiver};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream, SupportedStreamConfig};
use serde_json::{json, Value};

type Failure = Box<dyn std::error::Error>;
/// Sound as it comes; None: there will be no more.
type Chunks = Receiver<Option<Vec<f32>>>;

/// `core`: its process.
pub fn answer(core: u32, message: Value) {
    std::thread::spawn(move || {
        let Ok(mut out) = UnixStream::connect(message["to"].as_str().unwrap_or("")) else { return };
        if listener(&out) != Some(core) {
            return eprintln!("sound: another program is in the core's place");
        }
        let name = message["name"].as_str().unwrap_or("");
        let done = match message["what"].as_str() {
            Some("list") => list_devices().and_then(|found| Ok(writeln!(out, "{found}")?)),
            Some("speakers") => open(true, name).and_then(|opened| pass_on(opened, &mut out)),
            Some("mic") => open(false, name).and_then(|opened| pass_on(opened, &mut out)),
            _ => Err("no such sound".into()),
        };
        if let Err(e) = done {
            let _ = writeln!(out, "{}", json!({"error": e.to_string()}));
        }
        let _ = out.shutdown(Shutdown::Both); // pass_on's thread holds it too
    });
}

/// The process that listens on this socket, as the system knows it.
fn listener(socket: &UnixStream) -> Option<u32> {
    extern "C" {
        fn getsockopt(socket: i32, level: i32, option: i32, value: *mut i32, length: *mut u32) -> i32;
    }
    const SOL_LOCAL: i32 = 0; // <sys/un.h>
    const LOCAL_PEERPID: i32 = 2;
    let (mut pid, mut length) = (0i32, size_of::<i32>() as u32);
    // SAFETY: the descriptor is open, and an i32 is what this option fills.
    let failed = unsafe { getsockopt(socket.as_raw_fd(), SOL_LOCAL, LOCAL_PEERPID, &mut pid, &mut length) };
    (failed == 0).then_some(pid as u32)
}

fn name(device: &Device) -> Result<String, Failure> {
    Ok(device.description()?.name().to_string())
}

/// The speakers are recorded as they play: an input stream on an output device is a tap.
fn format(device: &Device, speakers: bool) -> Result<SupportedStreamConfig, Failure> {
    Ok(if speakers { device.default_output_config()? } else { device.default_input_config()? })
}

fn devices(speakers: bool) -> Result<Vec<Device>, Failure> {
    let host = cpal::default_host();
    Ok(if speakers { host.output_devices()?.collect() } else { host.input_devices()?.collect() })
}

fn list_devices() -> Result<Value, Failure> {
    let host = cpal::default_host();
    let mut found = Vec::new();
    for speakers in [true, false] {
        let default = if speakers { host.default_output_device() } else { host.default_input_device() };
        let default = default.and_then(|d| name(&d).ok());
        for device in devices(speakers)? {
            let (Ok(name), Ok(format)) = (name(&device), format(&device, speakers)) else { continue };
            found.push(json!({"name": name, "loopback": speakers, "channels": format.channels(),
                "rate": format.sample_rate(), "default": default.as_deref() == Some(name.as_str())}));
        }
    }
    Ok(json!(found))
}

/// Start recording: what records (until it is dropped), its format, and its sound.
fn open(speakers: bool, wanted: &str) -> Result<(Stream, Value, Chunks, impl Fn() + Send + 'static), Failure> {
    let found = devices(speakers)?;
    let device = found.iter().find(|d| name(d).is_ok_and(|n| n == wanted)).ok_or("the device is not connected")?;
    let format = format(device, speakers)?;
    if format.sample_format() != SampleFormat::F32 {
        return Err(format!("the device gives {}, not 32-bit floats", format.sample_format()).into());
    }
    let (chunks, coming) = sync_channel(256);
    let (lost, closed) = (chunks.clone(), chunks.clone());
    let stream = device.build_input_stream(
        format.config(),
        // A reader that has stopped loses sound; Core Audio's thread never waits.
        move |data: &[f32], _: &cpal::InputCallbackInfo| drop(chunks.try_send(Some(data.to_vec()))),
        move |e| {
            eprintln!("sound: {e}");
            if !matches!(e.kind(), cpal::ErrorKind::Xrun) {
                let _ = lost.try_send(None); // the device is gone
            }
        },
        None,
    )?;
    stream.play()?;
    let head = json!({"channels": format.channels(), "rate": format.sample_rate()});
    Ok((stream, head, coming, move || drop(closed.try_send(None))))
}

/// The sound, to the core. Fails only before its first line is written.
fn pass_on<F: Fn() + Send + 'static>(
    (_recording, head, coming, close): (Stream, Value, Chunks, F),
    out: &mut UnixStream,
) -> Result<(), Failure> {
    let mut core = out.try_clone()?;
    writeln!(out, "{head}")?;
    std::thread::spawn(move || {
        let _ = core.read(&mut [0]); // it says nothing: it has closed
        close();
    });
    while let Ok(Some(chunk)) = coming.recv() {
        let bytes: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
        if out.write_all(&bytes).is_err() {
            break; // the core has all it wanted
        }
    }
    Ok(())
}
