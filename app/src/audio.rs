//! Audio sources: what the computer plays (the meeting), microphones, both mixed,
//! files. Every source hands 16 kHz mono f32 chunks to its `on_pcm`.
//!
//! Devices are cpal's: WASAPI on Windows (what the speakers play is their loopback),
//! Core Audio on a Mac (what it plays: a process tap, capture.rs), and on Linux
//! PulseAudio's sources, the outputs' monitors among them (pulse.rs).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::asr::{MAX_GAIN, SAMPLE_RATE, SPEECH_LEVEL};
use crate::resample::Resampler;

/// Meeting audio held back waiting for mic audio, at most.
const MAX_LAG: usize = SAMPLE_RATE / 5;
/// Exact zeros this long from a mic (a live one always hisses): muted.
const MUTED_AFTER: usize = 3 * SAMPLE_RATE;

pub type OnPcm = Arc<dyn Fn(&[f32]) + Send + Sync>;

#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    /// What the system calls it.
    pub index: String,
    pub name: String,
    pub loopback: bool,
    pub channels: u16,
    pub rate: u32,
}

impl Device {
    pub fn label(&self) -> String {
        format!("{}: {}", if self.loopback { "Speakers" } else { "Mic" }, self.name.replace(" [Loopback]", ""))
    }
}

/// The devices (the outputs to record what they play, then the microphones), the default
/// output's index and the default microphone's.
pub fn list_devices() -> Result<(Vec<Device>, Option<String>, Option<String>), String> {
    #[cfg(target_os = "linux")]
    {
        crate::pulse::list_devices()
    }
    #[cfg(not(target_os = "linux"))]
    {
        cpal_devices::list()
    }
}

/// The default microphone's index now. Quick, where listing every device is not: dictation
/// asks at each press.
pub fn default_mic() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        crate::pulse::default_mic()
    }
    #[cfg(not(target_os = "linux"))]
    {
        cpal_devices::default_mic()
    }
}

/// Interleaved f32 at any rate/channels -> 16 kHz mono, chunk by chunk.
pub struct Downmixer {
    channels: usize,
    resampler: Resampler,
}

impl Downmixer {
    pub fn new(channels: u16, rate: u32) -> Downmixer {
        Downmixer { channels: channels.max(1) as usize, resampler: Resampler::new(rate, SAMPLE_RATE as u32) }
    }

    pub fn process(&mut self, frames: &[f32], last: bool) -> Vec<f32> {
        let n = self.channels;
        let count = frames.len() / n;
        if n == 1 {
            return self.resampler.process(&frames[..count], last);
        }
        // Average only the channels that carry sound: on a 7.1 headset the meeting's
        // stereo sits in 2 of 8 channels, and a plain mean makes it 12 dB quieter.
        let mut energy = vec![0f64; n];
        for frame in frames[..count * n].chunks_exact(n) {
            for (e, s) in energy.iter_mut().zip(frame) {
                *e += (*s as f64) * (*s as f64);
            }
        }
        let max = energy.iter().cloned().fold(0.0, f64::max);
        // rms > 0.1 * max rms  <=>  energy > 0.01 * max energy
        let live: Vec<bool> = energy.iter().map(|e| max <= 0.0 || *e > 0.01 * max).collect();
        let used = live.iter().filter(|l| **l).count().max(1) as f32;
        let mono: Vec<f32> = frames[..count * n]
            .chunks_exact(n)
            .map(|frame| frame.iter().zip(&live).filter(|(_, l)| **l).map(|(s, _)| *s).sum::<f32>() / used)
            .collect();
        self.resampler.process(&mono, last)
    }
}

/// Gain that brings one source's speech to the level the models get. Speech
/// is told from background by its energy over a slowly rising noise floor.
#[derive(Default)]
pub struct SpeechLevel {
    level: f32,
    floor: f32,
}

impl SpeechLevel {
    pub fn apply(&mut self, pcm: &[f32]) -> Vec<f32> {
        let rms = rms(pcm);
        if rms > 0.0 {
            self.floor = if self.floor == 0.0 { rms } else { rms.min(self.floor * 1.002) };
        }
        if rms > (4.0 * self.floor).max(1e-4) {
            self.level = if self.level == 0.0 { rms } else { 0.95 * self.level + 0.05 * rms };
        }
        if self.level == 0.0 {
            return pcm.to_vec();
        }
        let gain = (SPEECH_LEVEL / self.level).clamp(1.0, MAX_GAIN);
        pcm.iter().map(|s| s * gain).collect()
    }
}

pub fn rms(pcm: &[f32]) -> f32 {
    if pcm.is_empty() {
        return 0.0;
    }
    ((pcm.iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>()) / pcm.len() as f64).sqrt() as f32
}

/// A source of sound: a device, the meeting's audio mixed with a mic, or a file.
pub trait Source: Send + Sync {
    fn start(&self) -> Result<(), String>;
    fn stop(&self);
    /// For a mixer: who gets both levelled tracks of every chunk, just before the mix.
    fn set_on_tracks(&self, _on_tracks: Box<dyn Fn(&[f32], &[f32]) + Send + Sync>) -> bool {
        false
    }
}

/// One device, read from the system's audio thread.
pub struct DeviceCapture {
    inner: Mutex<Option<Box<dyn Running>>>,
}

/// A device stream that runs until dropped.
pub trait Running: Send {
    fn play(&self) -> Result<(), String>;
}

impl DeviceCapture {
    pub fn new(device: &Device, on_pcm: OnPcm) -> Result<DeviceCapture, String> {
        let running = open(device, on_pcm)?;
        Ok(DeviceCapture { inner: Mutex::new(Some(running)) })
    }
}

impl Source for DeviceCapture {
    fn start(&self) -> Result<(), String> {
        match self.inner.lock().unwrap().as_ref() {
            Some(running) => running.play(),
            None => Err("the device is closed".into()),
        }
    }

    fn stop(&self) {
        self.inner.lock().unwrap().take(); // dropping the stream closes the device
    }
}

fn open(device: &Device, on_pcm: OnPcm) -> Result<Box<dyn Running>, String> {
    #[cfg(target_os = "linux")]
    {
        crate::pulse::open(device, on_pcm)
    }
    #[cfg(target_os = "macos")]
    {
        if device.loopback {
            return crate::capture::open_speakers(device, on_pcm);
        }
        cpal_devices::open(device, on_pcm)
    }
    #[cfg(windows)]
    {
        cpal_devices::open(device, on_pcm)
    }
}

/// The meeting's audio plus your mic as one stream. The mic never stops
/// delivering, so it keeps time: meeting audio waits for it and is silence
/// while nothing plays. Each source is levelled on its own first, so a quiet
/// mic isn't drowned by a loud call or the other way round. `on_tracks` gets
/// the two levelled parts of every mixed chunk, sample for sample, just before
/// the mix itself: who spoke is told from them.
pub struct Mixer {
    meeting: DeviceCapture,
    mic: DeviceCapture,
    shared: Arc<MixerShared>,
}

struct MixerShared {
    on_pcm: OnPcm,
    on_tracks: Mutex<Option<Box<dyn Fn(&[f32], &[f32]) + Send + Sync>>>,
    on_muted: Box<dyn Fn() + Send + Sync>,
    state: Mutex<MixerState>,
}

struct MixerState {
    /// exact-zero samples from the mic so far; None once it had sound
    zeros: Option<usize>,
    waiting: Vec<f32>,
    levels: (SpeechLevel, SpeechLevel),
}

impl Mixer {
    pub fn new(meeting: &Device, mic: &Device, on_pcm: OnPcm, on_muted: Box<dyn Fn() + Send + Sync>) -> Result<Mixer, String> {
        let shared = Arc::new(MixerShared {
            on_pcm,
            on_tracks: Mutex::new(None),
            on_muted,
            state: Mutex::new(MixerState { zeros: Some(0), waiting: Vec::new(), levels: Default::default() }),
        });
        let s = shared.clone();
        let meeting = DeviceCapture::new(meeting, Arc::new(move |pcm: &[f32]| {
            let mut state = s.state.lock().unwrap();
            state.waiting.extend_from_slice(pcm);
            let excess = state.waiting.len().saturating_sub(MAX_LAG);
            state.waiting.drain(..excess);
        }))?;
        let s = shared.clone();
        let mic = DeviceCapture::new(mic, Arc::new(move |pcm: &[f32]| s.mic(pcm)))?;
        Ok(Mixer { meeting, mic, shared })
    }
}

impl MixerShared {
    fn mic(&self, pcm: &[f32]) {
        let (meeting, mic, muted) = {
            let mut state = self.state.lock().unwrap();
            let mut muted = false;
            if let Some(zeros) = state.zeros {
                let zeros = if pcm.iter().any(|s| *s != 0.0) { None } else { Some(zeros + pcm.len()) };
                state.zeros = zeros;
                if zeros.is_some_and(|z| z >= MUTED_AFTER) {
                    state.zeros = None;
                    muted = true;
                }
            }
            let take = state.waiting.len().min(pcm.len());
            let mut meeting: Vec<f32> = state.waiting.drain(..take).collect();
            meeting.resize(pcm.len(), 0.0);
            let meeting = state.levels.0.apply(&meeting);
            let mic = state.levels.1.apply(pcm);
            (meeting, mic, muted)
        };
        if muted {
            (self.on_muted)();
        }
        if let Some(on_tracks) = self.on_tracks.lock().unwrap().as_ref() {
            on_tracks(&meeting, &mic);
        }
        let mixed: Vec<f32> = meeting.iter().zip(&mic).map(|(a, b)| (a + b).clamp(-1.0, 1.0)).collect();
        (self.on_pcm)(&mixed);
    }
}

impl Source for Mixer {
    fn start(&self) -> Result<(), String> {
        let started = self.meeting.start().and_then(|_| self.mic.start());
        if started.is_err() {
            self.stop();
        }
        started
    }

    fn stop(&self) {
        self.mic.stop();
        self.meeting.stop();
    }

    fn set_on_tracks(&self, on_tracks: Box<dyn Fn(&[f32], &[f32]) + Send + Sync>) -> bool {
        *self.shared.on_tracks.lock().unwrap() = Some(on_tracks);
        true
    }
}

/// Plays decoded audio (16 kHz mono) into the pipeline, at real-time pace unless `fast`.
pub struct FileCapture {
    pcm: Arc<Vec<f32>>,
    on_pcm: OnPcm,
    fast: bool,
    pub done: Arc<(Mutex<bool>, std::sync::Condvar)>,
    stopping: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl FileCapture {
    pub fn new(pcm: Vec<f32>, on_pcm: OnPcm, fast: bool) -> FileCapture {
        FileCapture {
            pcm: Arc::new(pcm),
            on_pcm,
            fast,
            done: Arc::new((Mutex::new(false), std::sync::Condvar::new())),
            stopping: Arc::new(AtomicBool::new(false)),
            thread: Mutex::new(None),
        }
    }

    pub fn wait_done(&self) {
        let (lock, cv) = &*self.done;
        let mut done = lock.lock().unwrap();
        while !*done {
            done = cv.wait(done).unwrap();
        }
    }
}

impl Source for FileCapture {
    fn start(&self) -> Result<(), String> {
        let (pcm, on_pcm, fast, done, stopping) =
            (self.pcm.clone(), self.on_pcm.clone(), self.fast, self.done.clone(), self.stopping.clone());
        let thread = std::thread::Builder::new()
            .name("file".into())
            .spawn(move || {
                let step = SAMPLE_RATE / 20;
                let start = Instant::now();
                for (i, chunk) in pcm.chunks(step).enumerate() {
                    if stopping.load(Ordering::SeqCst) {
                        break;
                    }
                    on_pcm(chunk);
                    if !fast {
                        let due = start + Duration::from_secs_f64(((i + 1) * step) as f64 / SAMPLE_RATE as f64);
                        if let Some(wait) = due.checked_duration_since(Instant::now()) {
                            std::thread::sleep(wait);
                        }
                    }
                }
                let (lock, cv) = &*done;
                *lock.lock().unwrap() = true;
                cv.notify_all();
            })
            .map_err(|e| e.to_string())?;
        *self.thread.lock().unwrap() = Some(thread);
        Ok(())
    }

    fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.lock().unwrap().take() {
            let _ = thread.join();
        }
    }
}

/// Devices through cpal: every system's microphones; on Windows what each output plays too
/// (WASAPI loopback: an input stream on an output device).
#[cfg(not(target_os = "linux"))]
pub mod cpal_devices {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    use super::{Device, Downmixer, OnPcm, Running};

    fn host() -> cpal::Host {
        cpal::default_host()
    }

    fn id(device: &cpal::Device) -> Option<String> {
        device.id().ok().map(|id| id.to_string())
    }

    pub fn default_mic() -> Option<String> {
        host().default_input_device().and_then(|d| id(&d)).map(|id| format!("in:{id}"))
    }

    pub fn list() -> Result<(Vec<Device>, Option<String>, Option<String>), String> {
        let host = host();
        let mut devices = Vec::new();
        let mut default_out = None;
        // What the outputs play: recorded on Windows only (a Mac's is a tap, made in capture.rs).
        if cfg!(windows) || cfg!(target_os = "macos") {
            let wanted = host.default_output_device().and_then(|d| id(&d));
            for device in host.output_devices().map_err(|e| e.to_string())? {
                let (Some(index), Ok(config)) = (id(&device), device.default_output_config()) else { continue };
                if wanted.as_deref() == Some(index.as_str()) {
                    default_out = Some(format!("out:{index}"));
                }
                devices.push(Device {
                    index: format!("out:{index}"),
                    name: device.to_string(),
                    loopback: true,
                    channels: config.channels(),
                    rate: config.sample_rate(),
                });
            }
        }
        let wanted = default_mic();
        let mut default_mic = None;
        for device in host.input_devices().map_err(|e| e.to_string())? {
            let (Some(index), Ok(config)) = (id(&device), device.default_input_config()) else { continue };
            let index = format!("in:{index}");
            if wanted.as_ref() == Some(&index) {
                default_mic = Some(index.clone());
            }
            devices.push(Device {
                index,
                name: device.to_string(),
                loopback: false,
                channels: config.channels(),
                rate: config.sample_rate(),
            });
        }
        // The default output first, the outputs before the mics.
        devices.sort_by_key(|d| (!d.loopback, Some(&d.index) != default_out.as_ref()));
        Ok((devices, default_out, default_mic))
    }

    fn find(device: &Device) -> Result<(cpal::Device, cpal::SupportedStreamConfig), String> {
        let (kind, wanted) = device.index.split_once(':').unwrap_or(("in", &device.index));
        let found = wanted
            .parse::<cpal::DeviceId>()
            .ok()
            .and_then(|id| host().device_by_id(&id))
            .ok_or_else(|| format!("{} is not connected", device.label()))?;
        let config = if kind == "out" { found.default_output_config() } else { found.default_input_config() };
        Ok((found, config.map_err(|e| format!("{}: {e}", device.label()))?))
    }

    struct Stream(cpal::Stream);

    impl Running for Stream {
        fn play(&self) -> Result<(), String> {
            self.0.play().map_err(|e| e.to_string())
        }
    }

    pub fn open(device: &Device, on_pcm: OnPcm) -> Result<Box<dyn Running>, String> {
        let (found, config) = find(device)?;
        let channels = config.channels();
        let format = config.sample_format();
        let mut mix = Downmixer::new(channels, config.sample_rate());
        let label = device.label();
        let mut buf: Vec<f32> = Vec::new();
        let stream = found
            .build_input_stream_raw(
                config.config(),
                format,
                move |data: &cpal::Data, _: &cpal::InputCallbackInfo| {
                    buf.clear();
                    to_f32(data, &mut buf);
                    let pcm = mix.process(&buf, false);
                    if !pcm.is_empty() {
                        on_pcm(&pcm);
                    }
                },
                move |e| crate::logln!("{label}: {e}"),
                Some(std::time::Duration::from_secs(10)),
            )
            .map_err(|e| format!("{}: {e}", device.label()))?;
        Ok(Box::new(Stream(stream)))
    }

    fn to_f32(data: &cpal::Data, out: &mut Vec<f32>) {
        use cpal::SampleFormat as F;
        match data.sample_format() {
            F::F32 => out.extend_from_slice(data.as_slice::<f32>().unwrap_or(&[])),
            F::F64 => out.extend(data.as_slice::<f64>().unwrap_or(&[]).iter().map(|s| *s as f32)),
            F::I16 => out.extend(data.as_slice::<i16>().unwrap_or(&[]).iter().map(|s| *s as f32 / 32768.0)),
            F::I32 => out.extend(data.as_slice::<i32>().unwrap_or(&[]).iter().map(|s| *s as f32 / 2147483648.0)),
            F::U16 => out.extend(data.as_slice::<u16>().unwrap_or(&[]).iter().map(|s| (*s as f32 - 32768.0) / 32768.0)),
            F::U8 => out.extend(data.as_slice::<u8>().unwrap_or(&[]).iter().map(|s| (*s as f32 - 128.0) / 128.0)),
            F::I8 => out.extend(data.as_slice::<i8>().unwrap_or(&[]).iter().map(|s| *s as f32 / 128.0)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_channels_with_sound_are_averaged() {
        let mut mix = Downmixer::new(4, 16000);
        // stereo in channels 0 and 1 of 4: the mean is theirs, not a quarter of it
        let frames: Vec<f32> = (0..1600).flat_map(|_| [0.5, 0.5, 0.0, 0.0]).collect();
        let out = mix.process(&frames, true);
        assert!(out[100..1500].iter().all(|s| (s - 0.5).abs() < 0.01));
    }

    #[test]
    fn quiet_speech_is_raised_and_loud_left_alone() {
        let mut level = SpeechLevel::default();
        level.apply(&vec![0.0005f32; 1600]); // the room's noise floor first
        let quiet = vec![0.005f32; 1600]; // then speech, 10x over it
        let out = level.apply(&quiet);
        assert!((rms(&out) - SPEECH_LEVEL).abs() < 0.001);
        assert_eq!(SpeechLevel::default().apply(&quiet), quiet, "nothing over the floor: no speech yet");
        let mut level = SpeechLevel::default();
        let loud = vec![0.2f32; 1600];
        assert_eq!(level.apply(&loud), loud);
    }
}
