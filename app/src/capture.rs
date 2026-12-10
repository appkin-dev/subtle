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
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream, SupportedStreamConfig};
use objc2::runtime::AnyObject;
use objc2::AnyThread;
use objc2_core_audio::{
    kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceNameKey, kAudioAggregateDeviceTapAutoStartKey,
    kAudioAggregateDeviceTapListKey, kAudioAggregateDeviceUIDKey, kAudioSubTapDriftCompensationKey,
    kAudioSubTapUIDKey, AudioHardwareCreateAggregateDevice, AudioHardwareCreateProcessTap,
    AudioHardwareDestroyAggregateDevice, AudioHardwareDestroyProcessTap, AudioObjectID, CATapDescription,
    CATapMuteBehavior,
};
use objc2_core_foundation::CFDictionary;
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
use serde_json::{json, Value};

type Failure = Box<dyn std::error::Error>;
/// Sound as it comes; None: there will be no more.
type Chunk = Option<Vec<f32>>;

/// What our taps are called, to the system alone.
const TAP: &str = "io.github.muspelheim.subtle.tap";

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
            Some("speakers") => Recording::start(true, name).and_then(|r| r.pass_on(&mut out)),
            Some("mic") => Recording::start(false, name).and_then(|r| r.pass_on(&mut out)),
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

fn format(device: &Device, speakers: bool) -> Result<SupportedStreamConfig, Failure> {
    Ok(if speakers { device.default_output_config()? } else { device.default_input_config()? })
}

fn devices(speakers: bool) -> Result<Vec<Device>, Failure> {
    let host = cpal::default_host();
    let ours = |d: &Device| d.id().is_ok_and(|id| id.id().starts_with(TAP)); // a tap is a device too
    Ok(if speakers { host.output_devices()?.collect() } else { host.input_devices()?.filter(|d| !ours(d)).collect() })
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

struct Recording {
    stream: Stream, // it ends before its tap does: fields are dropped in order
    _tap: Option<Tap>,
    device: Device,
    speakers: bool,
    format: SupportedStreamConfig, // the device's own
    head: Value,                   // the sound's
    sound: Receiver<Chunk>,
    end: SyncSender<Chunk>,
}

impl Recording {
    fn start(speakers: bool, wanted: &str) -> Result<Self, Failure> {
        let mut found = devices(speakers)?.into_iter();
        let device = found.find(|d| name(d).is_ok_and(|n| n == wanted)).ok_or("the device is not connected")?;
        let own = format(&device, speakers)?;
        let tap = if speakers { Some(Tap::on(&device)?) } else { None };
        let source = tap.as_ref().map_or(&device, |tap| &tap.device);
        let given = format(source, false)?;
        if given.sample_format() != SampleFormat::F32 {
            return Err(format!("the device gives {}, not 32-bit floats", given.sample_format()).into());
        }
        let (chunks, sound) = sync_channel(256);
        let (lost, end) = (chunks.clone(), chunks.clone());
        let stream = source.build_input_stream(
            given.config(),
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
        let head = json!({"channels": given.channels(), "rate": given.sample_rate()});
        Ok(Self { stream, _tap: tap, device, speakers, format: own, head, sound, end })
    }

    /// The sound, to the core, which starts again when it ends. Fails only before its first
    /// line is written.
    fn pass_on(self, out: &mut UnixStream) -> Result<(), Failure> {
        let mut core = out.try_clone()?;
        writeln!(out, "{}", self.head)?;
        let end = self.end.clone();
        std::thread::spawn(move || {
            let _ = core.read(&mut [0]); // it says nothing: it has closed
            let _ = end.try_send(None);
        });
        let second = Duration::from_secs(1);
        let mut looked = Instant::now();
        loop {
            match self.sound.recv_timeout(second) {
                Ok(Some(chunk)) => {
                    let bytes: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
                    if out.write_all(&bytes).is_err() {
                        break; // the core has all it wanted
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                _ => break,
            }
            // AirPods change their output's format as their microphone opens: nothing tells of that a tap.
            if looked.elapsed() >= second {
                looked = Instant::now();
                let same = |now: SupportedStreamConfig| now.config() == self.format.config();
                if !format(&self.device, self.speakers).is_ok_and(same) {
                    break;
                }
            }
        }
        let _ = self.stream.pause();
        Ok(())
    }
}

/// What a device plays, as a device to record: a Core Audio tap, in a device that this
/// program alone sees. cpal makes the same one, but not for a device that has a microphone
/// too (a headset): there it would record that.
struct Tap {
    device: Device,
    _made: Made,
}

/// What to undo, whatever comes of the rest.
#[derive(Default)]
struct Made {
    tap: Option<AudioObjectID>,
    aggregate: Option<AudioObjectID>,
}

impl Drop for Made {
    fn drop(&mut self) {
        // SAFETY: both are ours, and nothing records from them any more.
        unsafe {
            if let Some(aggregate) = self.aggregate {
                AudioHardwareDestroyAggregateDevice(aggregate);
            }
            if let Some(tap) = self.tap {
                AudioHardwareDestroyProcessTap(tap);
            }
        }
    }
}

impl Tap {
    fn on(output: &Device) -> Result<Self, Failure> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let uid = format!("{TAP}.{}.{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let checked = |status: i32| if status == 0 { Ok(()) } else { Err(format!("Core Audio says {status}")) };
        let mut made = Made::default();
        let mut id: AudioObjectID = 0;
        // SAFETY: the tap takes every program (none is excluded) of the output's first stream.
        let description = unsafe {
            let description = CATapDescription::initWithProcesses_andDeviceUID_withStream(
                CATapDescription::alloc(),
                &NSArray::new(),
                &NSString::from_str(output.id()?.id()),
                0,
            );
            description.setMuteBehavior(CATapMuteBehavior::Unmuted);
            description.setName(&NSString::from_str(&uid));
            description.setPrivate(true);
            description.setExclusive(true); // the programs named are those left out
            checked(AudioHardwareCreateProcessTap(Some(&description), &mut id))?;
            description
        };
        made.tap = Some(id);

        let key = |name: &std::ffi::CStr| NSString::from_str(&name.to_string_lossy());
        let yes = NSNumber::numberWithBool(true);
        // SAFETY: a description's UUID only reads it.
        let tap_uid = unsafe { description.UUID() }.UUIDString();
        let tap: &[(_, &AnyObject)] = &[(kAudioSubTapUIDKey, &tap_uid), (kAudioSubTapDriftCompensationKey, &yes)];
        let dictionary = |items: &[(&std::ffi::CStr, &AnyObject)]| {
            let keys: Vec<_> = items.iter().map(|(name, _)| key(name)).collect();
            let keys: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
            let values: Vec<&AnyObject> = items.iter().map(|(_, value)| *value).collect();
            NSDictionary::<NSString, AnyObject>::from_slices(&keys, &values)
        };
        let taps = NSArray::from_retained_slice(&[dictionary(tap)]);
        let uid_string = NSString::from_str(&uid);
        let aggregate = dictionary(&[
            (kAudioAggregateDeviceNameKey, &uid_string),
            (kAudioAggregateDeviceUIDKey, &uid_string),
            (kAudioAggregateDeviceTapListKey, &taps),
            (kAudioAggregateDeviceTapAutoStartKey, &yes),
            (kAudioAggregateDeviceIsPrivateKey, &yes),
        ]);
        // SAFETY: an NSDictionary is a CFDictionary too, and this one is what Core Audio asks for.
        checked(unsafe {
            let aggregate: *const NSDictionary<NSString, AnyObject> = &*aggregate;
            AudioHardwareCreateAggregateDevice(&*aggregate.cast::<CFDictionary>(), NonNull::from(&mut id))
        })?;
        made.aggregate = Some(id);

        let host = cpal::default_host();
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            if let Some(device) = host.device_by_id(&cpal::DeviceId::new(host.id(), &uid)) {
                return Ok(Self { device, _made: made });
            }
            std::thread::sleep(Duration::from_millis(50)); // the system lists it in a moment
        }
        Err("the sound did not start".into())
    }
}
