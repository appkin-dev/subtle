//! Keeps each session: the audio the recognizer heard, and every sentence in the store.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use crate::asr::SAMPLE_RATE;
use crate::store;

/// Ids of the sessions being recorded: not to be deleted.
pub static RUNNING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

/// A 16-bit mono WAV whose header is brought up to date after every write, so the
/// file stays playable if the app dies mid-meeting.
pub struct Wav {
    file: File,
    frames: u64,
}

impl Wav {
    pub fn create(path: &Path) -> std::io::Result<Wav> {
        let mut file = File::create(path)?;
        file.write_all(&header(0))?;
        Ok(Wav { file, frames: 0 })
    }

    pub fn write(&mut self, pcm: &[f32]) -> std::io::Result<()> {
        let mut bytes = Vec::with_capacity(pcm.len() * 2);
        for s in pcm {
            bytes.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
        }
        self.file.seek(SeekFrom::End(0))?;
        self.file.write_all(&bytes)?;
        self.frames += pcm.len() as u64;
        let data = (self.frames * 2) as u32;
        self.file.seek(SeekFrom::Start(4))?;
        self.file.write_all(&(36 + data).to_le_bytes())?;
        self.file.seek(SeekFrom::Start(40))?;
        self.file.write_all(&data.to_le_bytes())
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }
}

fn header(data: u32) -> Vec<u8> {
    let rate = SAMPLE_RATE as u32;
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(36 + data).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes()); // PCM
    h.extend_from_slice(&1u16.to_le_bytes()); // mono
    h.extend_from_slice(&rate.to_le_bytes());
    h.extend_from_slice(&(rate * 2).to_le_bytes());
    h.extend_from_slice(&2u16.to_le_bytes());
    h.extend_from_slice(&16u16.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&data.to_le_bytes());
    h
}

/// A whole 16 kHz mono 16-bit WAV, written at once (a dictation's audio).
pub fn write_wav(path: &Path, pcm: &[f32]) -> std::io::Result<()> {
    let mut wav = Wav::create(path)?;
    wav.write(pcm)
}

/// How long a WAV file plays, from its header; None if it is not one.
pub fn wav_seconds(path: &Path) -> Option<f64> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let (mut at, mut rate, mut block) = (12usize, 0u32, 0u16);
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().ok()?) as usize;
        let body = at + 8;
        if id == b"fmt " && body + 16 <= bytes.len() {
            rate = u32::from_le_bytes(bytes[body + 4..body + 8].try_into().ok()?);
            block = u16::from_le_bytes(bytes[body + 12..body + 14].try_into().ok()?);
        } else if id == b"data" {
            let size = size.min(bytes.len() - body);
            return (rate > 0 && block > 0).then(|| (size / block as usize) as f64 / rate as f64);
        }
        at = body + size + (size & 1);
    }
    None
}

/// Every sentence, translation and speaker label goes to the store as it happens, so
/// a crash keeps everything heard so far. `folder/audio.wav` (16 kHz mono) grows as
/// audio is heard; `close()` exports `folder/transcript.md`. Times are positions in
/// audio.wav. The session's id is the folder's name.
pub struct Recorder {
    pub folder: PathBuf,
    pub id: String,
    about: Vec<String>,
    wav: Mutex<Option<Wav>>,
    frames: Mutex<u64>,
    /// each sentence as recorded, which is what gets translated
    said: Mutex<HashMap<i64, String>>,
}

impl Recorder {
    pub fn new(folder: &Path, about: Vec<String>, kind: &str, source: Option<&str>) -> Result<Recorder, String> {
        std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        let id = folder.file_name().unwrap_or_default().to_string_lossy().to_string();
        // First: a taken id fails here, before another session's audio.wav is overwritten.
        store::create_session(
            &id,
            kind,
            &chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
            &about.join("\n"),
            &folder.to_string_lossy(),
            source,
        )?;
        let wav = Wav::create(&folder.join("audio.wav")).map_err(|e| format!("audio.wav: {e}"))?;
        RUNNING.lock().unwrap().insert(id.clone());
        Ok(Recorder {
            folder: folder.to_path_buf(),
            id,
            about,
            wav: Mutex::new(Some(wav)),
            frames: Mutex::new(0),
            said: Mutex::default(),
        })
    }

    pub fn audio(&self, pcm: &[f32]) -> Result<(), String> {
        let mut wav = self.wav.lock().unwrap();
        if let Some(wav) = wav.as_mut() {
            wav.write(pcm).map_err(|e| e.to_string())?;
            *self.frames.lock().unwrap() = wav.frames();
        }
        Ok(())
    }

    pub fn sentence(&self, id: i64, text: &str, lang: Option<&str>, start: i64, end: i64) -> Result<(), String> {
        self.said.lock().unwrap().insert(id, text.to_string());
        let sr = SAMPLE_RATE as f64;
        store::add_sentence(&self.id, id, start as f64 / sr, end as f64 / sr, text, lang, None, None)
    }

    /// Saves a translation (text None: skipped or failed). False for the translation
    /// of a line the user has corrected since: it is out of date, neither saved nor shown.
    pub fn translation(&self, id: i64, text: Option<&str>) -> Result<bool, String> {
        let said = self.said.lock().unwrap().get(&id).cloned();
        store::set_translation(&self.id, id, text, said.as_deref())
    }

    pub fn speaker(&self, id: i64, speaker: &str) -> Result<(), String> {
        store::set_speaker(&self.id, id, Some(speaker))
    }

    pub fn close(&self) {
        let frames = {
            self.wav.lock().unwrap().take();
            *self.frames.lock().unwrap()
        };
        let result = (|| -> Result<(), String> {
            store::finish_session(&self.id, frames as f64 / SAMPLE_RATE as f64)?;
            if let Some(session) = store::get_session(&self.id)? {
                // None: deleted meanwhile
                std::fs::write(self.folder.join("transcript.md"), markdown(&self.about, &session.sentences)).map_err(|e| e.to_string())?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::logln!("{}: not finished: {e}", self.id);
        }
        RUNNING.lock().unwrap().remove(&self.id);
    }

    /// The session never started: remove its folder and rows.
    pub fn discard(&self) {
        self.wav.lock().unwrap().take();
        RUNNING.lock().unwrap().remove(&self.id);
        let _ = std::fs::remove_dir_all(&self.folder);
        let _ = store::delete_session(&self.id);
    }
}

/// transcript.md: the header lines, then each sentence with its time, speaker,
/// language and translation (store::import_folders reads it back).
pub fn markdown(about: &[String], sentences: &[store::Sentence]) -> String {
    let mut out = vec![format!("# {}", about.first().map(String::as_str).unwrap_or("")), String::new()];
    out.extend(about.iter().skip(1).map(|a| format!("- {a}")));
    out.push(String::new());
    for s in sentences {
        let who = match s.speaker.as_deref() {
            Some("me") => "Me".to_string(),
            Some(n) => format!("Speaker {n}"),
            None => "Speaker ?".to_string(),
        };
        out.push(format!("**[{}–{}] {who}** · {}  ", clock(s.start_s), clock(s.end_s), s.lang.as_deref().unwrap_or("?")));
        let translated = s.translation.as_deref().is_some_and(|t| !t.is_empty());
        out.push(format!("{}{}", s.text, if translated { "  " } else { "" }));
        if let Some(t) = s.translation.as_deref().filter(|t| !t.is_empty()) {
            out.push(format!("→ {t}"));
        }
        out.push(String::new());
    }
    out.join("\n")
}

fn clock(seconds: f64) -> String {
    let tenths = (seconds.max(0.0) * 10.0).round() as i64; // round once, so 59.96 s is 01:00.0
    format!("{:02}:{:02}.{}", tenths / 600, tenths % 600 / 10, tenths % 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_rounds_once() {
        assert_eq!(clock(59.96), "01:00.0");
        assert_eq!(clock(1.53), "00:01.5");
        assert_eq!(clock(-1.0), "00:00.0");
    }

    #[test]
    fn a_wav_stays_playable_while_it_grows() {
        let path = std::env::temp_dir().join(format!("subtle-wav-{}.wav", std::process::id()));
        let mut wav = Wav::create(&path).unwrap();
        wav.write(&vec![0.1; 8000]).unwrap();
        assert_eq!(wav_seconds(&path), Some(0.5));
        wav.write(&vec![0.1; 8000]).unwrap();
        assert_eq!(wav_seconds(&path), Some(1.0));
        let _ = std::fs::remove_file(path);
    }
}
