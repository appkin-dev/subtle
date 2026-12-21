//! Linux's audio devices, through PulseAudio (or PipeWire in its place): what the
//! speakers play is the "monitor" of their output. Listed by `pactl`, read by `parec`
//! (pulseaudio-utils, on every desktop that has PulseAudio or PipeWire's pulse server).

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use crate::audio::{Device, Downmixer, OnPcm, Running};

fn pactl(args: &[&str]) -> Result<String, String> {
    let out = Command::new("pactl")
        .args(args)
        .env("LC_ALL", "C") // its words, not the user's language
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Recording needs PulseAudio's pactl (pulseaudio-utils): {e}"))?;
    if !out.status.success() {
        return Err(format!("pactl: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// "float32le 2ch 48000Hz" -> (2, 48000)
fn spec(text: &str) -> (u16, u32) {
    let mut channels = 2;
    let mut rate = 48000;
    for part in text.split_whitespace() {
        if let Some(n) = part.strip_suffix("ch") {
            channels = n.parse().unwrap_or(channels);
        } else if let Some(n) = part.strip_suffix("Hz") {
            rate = n.parse().unwrap_or(rate);
        }
    }
    (channels, rate)
}

/// Blocks of `pactl list sinks|sources`: their `Key: value` lines.
fn blocks(text: &str) -> Vec<Vec<(String, String)>> {
    let mut out: Vec<Vec<(String, String)>> = Vec::new();
    for line in text.lines() {
        if line.starts_with("Sink #") || line.starts_with("Source #") {
            out.push(Vec::new());
        } else if let (Some(block), Some((key, value))) = (out.last_mut(), line.trim().split_once(':')) {
            block.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    out
}

fn field<'a>(block: &'a [(String, String)], key: &str) -> Option<&'a str> {
    block.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// The default input now.
pub fn default_mic() -> Option<String> {
    default(&pactl(&["info"]).ok()?, "Source")
}

/// "Default Sink: name" or "Default Source: name" of `pactl info`.
fn default(info: &str, kind: &str) -> Option<String> {
    info.lines().find_map(|l| l.strip_prefix(&format!("Default {kind}: "))).map(|name| name.trim().to_string())
}

/// The outputs' monitors and the inputs, the default output's monitor and the default input.
pub fn list_devices() -> Result<(Vec<Device>, Option<String>, Option<String>), String> {
    let info = pactl(&["info"])?;
    let (default_sink, default_source) = (default(&info, "Sink"), default(&info, "Source"));
    let sinks = blocks(&pactl(&["list", "sinks"])?);
    let mut devices = Vec::new();
    let mut speakers = None;
    for source in blocks(&pactl(&["list", "sources"])?) {
        let Some(name) = field(&source, "Name") else { continue };
        let (channels, rate) = spec(field(&source, "Sample Specification").unwrap_or(""));
        let sink = sinks.iter().find(|s| field(s, "Monitor Source") == Some(name));
        if sink.is_none() && name.ends_with(".monitor") {
            continue; // of no output that is here
        }
        let description = sink.and_then(|s| field(s, "Description")).or_else(|| field(&source, "Description")).unwrap_or(name);
        if sink.is_some_and(|s| field(s, "Name").map(str::to_string) == default_sink) {
            speakers = Some(name.to_string());
        }
        devices.push(Device { index: name.to_string(), name: description.to_string(), loopback: sink.is_some(), channels, rate });
    }
    devices.sort_by_key(|d| (!d.loopback, Some(&d.index) != speakers.as_ref()));
    let mic = devices.iter().find(|d| !d.loopback && Some(&d.index) == default_source.as_ref()).map(|d| d.index.clone());
    Ok((devices, speakers, mic))
}

struct Recording {
    child: Mutex<Option<Child>>,
    device: Device,
    on_pcm: OnPcm,
}

pub fn open(device: &Device, on_pcm: OnPcm) -> Result<Box<dyn Running>, String> {
    // parec starts whether the device is there or not, and then hears nothing
    let there = pactl(&["list", "short", "sources"])?.lines().any(|l| l.split('\t').nth(1) == Some(device.index.as_str()));
    if !there {
        return Err(format!("{} is not connected", device.label()));
    }
    Ok(Box::new(Recording { child: Mutex::new(None), device: device.clone(), on_pcm }))
}

impl Running for Recording {
    fn play(&self) -> Result<(), String> {
        let d = &self.device;
        let mut child = Command::new("parec")
            .args([
                format!("--device={}", d.index),
                "--format=float32le".into(),
                format!("--rate={}", d.rate),
                format!("--channels={}", d.channels),
                "--latency-msec=50".into(),
                "--raw".into(),
                "--client-name=Subtle".into(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Recording needs PulseAudio's parec (pulseaudio-utils): {e}"))?;
        let mut out = child.stdout.take().expect("stdout");
        let (channels, rate, on_pcm) = (d.channels, d.rate, self.on_pcm.clone());
        std::thread::spawn(move || {
            let mut mix = Downmixer::new(channels, rate);
            let mut bytes = vec![0u8; 4 * channels as usize * (rate as usize / 20)]; // 50 ms
            let mut carry: Vec<u8> = Vec::new();
            loop {
                let n = match out.read(&mut bytes) {
                    Ok(0) | Err(_) => break, // the device is gone, or it was stopped
                    Ok(n) => n,
                };
                carry.extend_from_slice(&bytes[..n]);
                let whole = carry.len() / 4 * 4;
                let frames: Vec<f32> = carry[..whole].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
                carry.drain(..whole);
                let pcm = mix.process(&frames, false);
                if !pcm.is_empty() {
                    on_pcm(&pcm);
                }
            }
        });
        *self.child.lock().unwrap() = Some(child);
        Ok(())
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::default;

    #[test]
    fn defaults_are_read_from_pactl() {
        let info = "Server Name: pulseaudio\nDefault Sink: alsa_output.pci\nDefault Source: alsa_input.usb \nCookie: 1\n";
        assert_eq!(default(info, "Sink").as_deref(), Some("alsa_output.pci"));
        assert_eq!(default(info, "Source").as_deref(), Some("alsa_input.usb"));
        assert_eq!(default("Server Name: pulseaudio\n", "Source"), None);
    }
}
