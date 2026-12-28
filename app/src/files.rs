//! Transcribing a recorded file at the best quality the models give.
//!
//! The file is cut into stretches of speech at pauses, each goes through the final
//! model, speakers are found over the whole file first, with the model meetings use,
//! sentences are translated, and everything is saved like a meeting (audio.wav +
//! transcript.md) under History.
//!
//! Files are read in-process (WAV, MP3, AAC/M4A/MP4, FLAC, Ogg Vorbis, MKV/WebM with
//! those, AIFF, CAF); what that cannot read (Opus, say) goes through an ffmpeg beside
//! Subtle or on the PATH, if there is one.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use crate::asr::{self, Models, Role, Share, SAMPLE_RATE, SPEECH_LEVEL};
use crate::audio::Downmixer;
use crate::cleanup::clean;
use crate::diarize::{self, Numbers, Turn};
use crate::pipeline::{next_id, JOIN_PAUSE};
use crate::record::Recorder;
use crate::rules::{self, Rule};
use crate::segmenter::Joiner;
use crate::translate::Translator;
use crate::languages;

/// stretches are at most this long...
const MAX_STRETCH: i64 = 20 * SAMPLE_RATE as i64;
/// ...joining speech segments less than this apart
const JOIN_GAP: i64 = SAMPLE_RATE as i64 / 2;
/// each stretch starts and ends 0.2 s outside its speech
const PAD: i64 = SAMPLE_RATE as i64 / 5;
/// Stretches recognized at once: a graphics card takes them in one pass.
const BATCH: usize = 4;
/// The rest of the translations are given up when the language model neither answers nor
/// refuses for this long: each request gives up well before.
const STALL: Duration = Duration::from_secs(300);

pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Any audio or video file -> 16 kHz mono f32: its first audio stream.
pub fn decode(path: &Path, progress: &dyn Fn(f64)) -> Result<Vec<f32>, String> {
    match decode_here(path, progress) {
        Ok(pcm) => Ok(pcm),
        Err(here) => match ffmpeg() {
            Some(ffmpeg) => decode_with(&ffmpeg, path, progress),
            None => Err(here),
        },
    }
}

fn decode_here(path: &Path, progress: &dyn Fn(f64)) -> Result<Vec<f32>, String> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
    use symphonia::core::errors::Error;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let file = std::fs::File::open(path).map_err(|e| format!("Could not read the file: {e}"))?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, stream, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| format!("Could not read the file: {e}"))?;
    let mut format = probed.format;
    let codecs = symphonia::default::get_codecs();
    let (track, mut decoder) = format
        .tracks()
        .iter()
        .filter(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .find_map(|t| codecs.make(&t.codec_params, &DecoderOptions::default()).ok().map(|d| (t.clone(), d)))
        .ok_or("This file has no audio Subtle can read")?;
    let frames = track.codec_params.n_frames.unwrap_or(0) as f64;
    let mut mix: Option<(Downmixer, u32, usize)> = None;
    let mut out = Vec::new();
    let mut seen = 0f64;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(Error::ResetRequired) => break,
            Err(e) => return Err(format!("Could not read the file: {e}")),
        };
        if packet.track_id() != track.id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(Error::DecodeError(_)) => continue, // one bad packet: the rest is still good
            Err(e) => return Err(format!("Could not read the file: {e}")),
        };
        let spec = *decoded.spec();
        let channels = spec.channels.count().max(1);
        if mix.as_ref().is_none_or(|(_, rate, n)| *rate != spec.rate || *n != channels) {
            if let Some((mut old, _, _)) = mix.take() {
                out.extend(old.process(&[], true));
            }
            mix = Some((Downmixer::new(channels as u16, spec.rate), spec.rate, channels));
        }
        let mut buffer = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        buffer.copy_interleaved_ref(decoded);
        let (downmixer, _, _) = mix.as_mut().expect("a mixer");
        out.extend(downmixer.process(buffer.samples(), false));
        seen += (buffer.samples().len() / channels) as f64;
        if frames > 0.0 {
            progress((seen / frames).min(1.0));
        }
    }
    if let Some((mut last, _, _)) = mix {
        out.extend(last.process(&[], true));
    }
    Ok(out)
}

/// The ffmpeg program to read what Subtle cannot itself: one beside Subtle, or on the PATH.
fn ffmpeg() -> Option<String> {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        let beside = dir.join(name);
        if beside.is_file() {
            return Some(beside.to_string_lossy().to_string());
        }
    }
    crate::harness::which("ffmpeg")
}

/// Decoded and resampled by ffmpeg in a process of its own.
fn decode_with(ffmpeg: &str, path: &Path, progress: &dyn Fn(f64)) -> Result<Vec<f32>, String> {
    let mut command = Command::new(ffmpeg);
    command
        .args(["-nostdin", "-hide_banner", "-nostats", "-loglevel", "info", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-ac", "1", "-ar", &SAMPLE_RATE.to_string(), "-f", "f32le", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::system::no_window(&mut command);
    let mut child = command.spawn().map_err(|e| format!("ffmpeg: {e}"))?;
    let said: Arc<Mutex<Vec<String>>> = Arc::default(); // what ffmpeg wrote: the reason, if it fails
    let duration: Arc<Mutex<f64>> = Arc::default(); // seconds, from "Duration: 00:01:02.50"
    let mut stderr = child.stderr.take().expect("stderr");
    let (s, d) = (said.clone(), duration.clone());
    let listener = std::thread::spawn(move || {
        let found = regex::Regex::new(r"Duration: (\d+):(\d\d):(\d\d(?:\.\d+)?)").expect("pattern");
        let mut text = Vec::new();
        let _ = stderr.read_to_end(&mut text);
        for line in String::from_utf8_lossy(&text).lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Some(m) = found.captures(line) {
                *d.lock().unwrap() = m[1].parse::<f64>().unwrap_or(0.0) * 3600.0 + m[2].parse::<f64>().unwrap_or(0.0) * 60.0 + m[3].parse::<f64>().unwrap_or(0.0);
            }
            let mut s = s.lock().unwrap();
            s.push(line.to_string());
            let excess = s.len().saturating_sub(8);
            s.drain(..excess);
        }
    });
    let mut stdout = child.stdout.take().expect("stdout");
    let mut data = Vec::new();
    let mut block = vec![0u8; 1 << 20];
    loop {
        let n = stdout.read(&mut block).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&block[..n]);
        let seconds = *duration.lock().unwrap();
        if seconds > 0.0 {
            progress((data.len() as f64 / (4.0 * SAMPLE_RATE as f64) / seconds).min(1.0));
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let _ = listener.join();
    if !status.success() {
        let said = said.lock().unwrap();
        if said.iter().any(|l| l.contains("matches no streams")) {
            return Err("This file has no audio".into());
        }
        return Err(format!("Could not read the file: {}", said.last().cloned().unwrap_or_else(|| status.to_string())));
    }
    Ok(data.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
}

/// Speech segments joined across short pauses, at most MAX_STRETCH long.
fn stretches(models: &Models, pcm: &[f32]) -> Result<Vec<(i64, i64)>, String> {
    let model = models.get(Role::Vad)?;
    let mut vad = model.vad_session().map_err(|e| e.to_string())?;
    let segments: Vec<(i64, i64)> =
        vad.run(pcm, &transcribe_cpp::VadOptions::default()).map_err(|e| e.to_string())?.segments.iter().map(|s| (s.start_sample, s.end_sample)).collect();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for (mut a, b) in segments {
        while b - a > MAX_STRETCH {
            // one long segment: split it evenly
            out.push((a, a + MAX_STRETCH));
            a += MAX_STRETCH;
        }
        match out.last_mut() {
            Some(last) if a - last.1 < JOIN_GAP && b - last.0 <= MAX_STRETCH => last.1 = b,
            _ => out.push((a, b)),
        }
    }
    // Pad into the pauses, never into the neighbouring stretch (a forced split has no pause).
    let ends: Vec<i64> = std::iter::once(0).chain(out.iter().map(|s| s.1)).collect();
    let starts: Vec<i64> = out.iter().map(|s| s.0).chain(std::iter::once(pcm.len() as i64)).collect();
    Ok(out.iter().enumerate().map(|(i, (a, b))| ((a - PAD).max(ends[i]), (b + PAD).min(starts[i + 1]))).collect())
}

/// Scale the file so its speech sits at the level the models want.
fn level(pcm: Vec<f32>, speech: &[(i64, i64)]) -> Vec<f32> {
    if speech.is_empty() {
        return pcm;
    }
    let (mut sum, mut n) = (0f64, 0usize);
    for (a, b) in speech {
        for s in &pcm[*a as usize..(*b as usize).min(pcm.len())] {
            sum += (*s as f64) * (*s as f64);
            n += 1;
        }
    }
    let rms = if n > 0 { (sum / n as f64).sqrt() as f32 } else { 0.0 };
    let rms = if rms > 0.0 { rms } else { 1.0 };
    let gain = (SPEECH_LEVEL / rms).clamp(1.0, 50.0);
    pcm.into_iter().map(|s| (s * gain).clamp(-1.0, 1.0)).collect()
}

pub struct Job {
    pub path: PathBuf,
    pub models: Arc<Models>,
    pub language: Option<String>,
    pub target: Option<String>,
    pub vocabulary: Vec<String>,
    pub folder: PathBuf,
    pub replacements: Vec<Rule>,
    pub preferred: Vec<String>,
    pub translator_ready: Arc<dyn Fn() + Send + Sync>,
}

/// Run the whole file; `emit(kind, data)` reports progress, lines, translations, speakers.
pub fn transcribe_file(job: Job, emit: Emit) -> Result<(), String> {
    emit("file", json!({"stage": "Reading the file", "progress": 0.0}));
    let pcm = decode(&job.path, &|share| emit("file", json!({"progress": 0.1 * share})))?;
    if pcm.is_empty() {
        return Err("No audio in this file".into());
    }
    emit("file", json!({"stage": "Finding speech", "progress": 0.1}));
    let spans = stretches(&job.models, &pcm)?;
    let pcm = level(pcm, &spans);

    // the speech model first, as in a meeting: the language model may take the rest of the graphics card's memory
    job.models.prepare(job.language.as_deref(), &job.preferred)?;

    let language = languages::spoken(job.language.as_deref(), &job.preferred);
    let final_name = job.models.name();
    let path_text = job.path.to_string_lossy().to_string();
    let recorder = Arc::new(Recorder::new(
        &job.folder,
        vec![
            format!("Subtle file transcription {}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S")),
            format!("File: {path_text}"),
            format!(
                "Speech: {} · Translate to: {} · Final pass: {final_name}",
                language.as_deref().unwrap_or("auto"),
                job.target.as_deref().unwrap_or("off")
            ),
            "audio.wav: the file as 16 kHz mono; times are positions in it".into(),
        ],
        "file",
        Some(&path_text),
    )?);
    recorder.audio(&pcm)?;

    let translator = job.target.as_deref().map(|target| {
        let (recorder, emit) = (recorder.clone(), emit.clone());
        Translator::new(
            target,
            Box::new(move |id, text, error| {
                // as the meeting's events are saved: not for a line corrected since; a failed write is reported
                let current = recorder.translation(id, text.as_deref()).unwrap_or_else(|e| {
                    emit("error", json!({"message": format!("Not saved to History: {e}")}));
                    true
                });
                if current {
                    emit("translation", json!({"id": id, "text": text, "error": error}));
                }
            }),
            None, // nobody is speaking
            job.vocabulary.clone(),
            job.translator_ready.clone(),
            true,
        )
    });
    let result = (|| {
        // before the text: a sentence is never joined to another voice's
        let turns = find_speakers(&pcm, &job.models, &emit).unwrap_or_else(|e| {
            emit("error", json!({"message": format!("The lines have no speakers: {e}")}));
            Vec::new()
        });
        transcribe_spans(&pcm, &spans, &turns, &job, language.as_deref(), translator.as_ref(), &recorder, &emit)
    })();
    // whatever happened, save what was done
    if let Some(translator) = &translator {
        translator.close();
        let left = translator.finish(STALL, &|done, of| {
            if done < of {
                emit("file", json!({"stage": format!("Translating {} of {of}", done + 1), "progress": 0.95 + 0.05 * done as f64 / of as f64}));
            }
        });
        if left > 0 {
            emit("error", json!({"message": format!("{left} lines are not translated: the language model stopped answering")}));
        }
    }
    recorder.close();
    result
}

#[allow(clippy::too_many_arguments)]
fn transcribe_spans(
    pcm: &[f32],
    spans: &[(i64, i64)],
    turns: &[Turn],
    job: &Job,
    language: Option<&str>,
    translator: Option<&Arc<Translator>>,
    recorder: &Arc<Recorder>,
    emit: &Emit,
) -> Result<(), String> {
    let mut heard = false;
    let mut numbers = Numbers::default();
    let mut joiner = Joiner::new(JOIN_PAUSE); // a sentence cut at a pause, glued back to its rest
    let mut put = |text: String, lang: Option<String>, start: i64, end: i64| {
        heard = true;
        let id = next_id();
        let speaker = diarize::speaker(turns, start, end).map(|s| numbers.of(s));
        let line = json!({"id": id, "session": recorder.id, "text": text, "lang": lang, "speaker": speaker,
            "translation": if translator.is_some() { json!("") } else { Value::Null }, "at": start as f64 / SAMPLE_RATE as f64});
        let saved = recorder.sentence(id, &text, lang.as_deref(), start, end);
        if let Err(e) = saved.and_then(|_| speaker.map_or(Ok(()), |n| recorder.speaker(id, &n.to_string()))) {
            emit("error", json!({"message": format!("Not saved to History: {e}")}));
        }
        emit("file", json!({"line": line}));
        if let Some(t) = translator {
            t.submit(id, &text, lang.as_deref());
        }
    };
    let mut full = if job.models.light.is_none() {
        let model = job.models.get(Role::Final)?;
        Some((asr::session(&model, Share::Alone)?, model))
    } else { None };
    for (n, batch) in spans.chunks(BATCH).enumerate() {
        let i = n * BATCH;
        emit("file", json!({"stage": format!("Transcribing {} of {}", i + 1, spans.len()), "progress": 0.15 + 0.8 * i as f64 / spans.len() as f64}));
        let stretches: Vec<(&[f32], i64)> = batch.iter().map(|(a, b)| (&pcm[*a as usize..(*b as usize).min(pcm.len())], *a)).collect();
        let results = if let Some(engine) = &job.models.light {
            stretches.iter().map(|(piece, start)| {
                // Very short replies confuse language detection. Let it hear the neighbouring
                // speech too, but transcribe only this span.
                let a = *start as usize;
                let b = a + piece.len();
                let margin = (16 * SAMPLE_RATE).saturating_sub(piece.len()) / 2;
                let context = &pcm[a.saturating_sub(margin)..(b + margin).min(pcm.len())];
                let lang = engine.language(context, language, &job.preferred)?;
                engine.transcribe(piece, 0..piece.len(), *start, Some(&lang), &job.preferred, &job.vocabulary)
            }).collect()
        } else {
            let (session, model) = full.as_mut().expect("full model");
            asr::transcribe_batch(session, model, &stretches, language, &job.vocabulary, &job.preferred)
        };
        for ((_, a), found) in stretches.iter().zip(results) {
            let found = match found {
                Ok(found) => found,
                Err(e) => {
                    // one bad stretch, not the whole file
                    emit("error", json!({"message": format!("{:.0}s: {e}", *a as f64 / SAMPLE_RATE as f64)}));
                    continue;
                }
            };
            for s in found {
                let text = clean(&s.text, s.lang.as_deref());
                if !text.is_empty() {
                    for (text, lang, start, end) in joiner.add(&rules::apply(&text, &job.replacements), s.lang.as_deref(), s.start, s.end, None, &|a, b| diarize::voice(turns, a, b)) {
                        put(text, lang, start, end);
                    }
                }
            }
        }
    }
    for (text, lang, start, end) in joiner.flush() {
        put(text, lang, start, end);
    }
    if !heard && job.models.light.is_some() && !spans.is_empty() {
        return Err("Light found speech but could not transcribe it. Check the spoken language or try High Quality.".into());
    }
    Ok(())
}

fn find_speakers(pcm: &[f32], models: &Models, emit: &Emit) -> Result<Vec<Turn>, String> {
    emit("file", json!({"stage": "Finding speakers", "progress": 0.1}));
    diarize::recording(&models.get(Role::Diar)?, pcm, &|share| emit("file", json!({"progress": 0.1 + 0.05 * share})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wav_is_read_without_ffmpeg() {
        let path = std::env::temp_dir().join(format!("subtle-decode-{}.wav", std::process::id()));
        let tone: Vec<f32> = (0..16000).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        crate::record::write_wav(&path, &tone).unwrap();
        let pcm = decode_here(&path, &|_| {}).unwrap();
        assert!((pcm.len() as i64 - 16000).abs() < 10);
        assert!((pcm[1000] - tone[1000]).abs() < 0.01);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn speech_is_levelled() {
        let pcm = vec![0.005f32; 1000];
        let out = level(pcm, &[(0, 1000)]);
        assert!((out[0] - SPEECH_LEVEL).abs() < 1e-4);
    }
}
