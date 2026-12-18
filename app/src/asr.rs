//! Speech to text in two passes, both through transcribe.cpp.
//!
//! Audio is cut into stretches of speech at pauses (Silero VAD). While a stretch
//! is being spoken, Nemotron 3.5 Streaming shows it live. When it ends, a more
//! accurate offline model listens to the whole stretch again ("final pass"): with
//! the user's vocabulary, the language, and word timestamps. Only final text is
//! translated, diarized and saved.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use transcribe_cpp::{
    Backend, Feature, Model, ModelOptions, ParakeetStreamOptions, RunOptions, Session, StreamExtension, StreamOptions,
    TimestampKind, VadSession,
};

use crate::catalog;
use crate::languages;
use crate::segmenter::{self, Sentence};

pub const SAMPLE_RATE: usize = 16000;
/// Audio is handled in 100 ms blocks.
pub const BLOCK: usize = SAMPLE_RATE / 10;
/// No audio this long -> feed silence...
const SILENCE_AFTER: Duration = Duration::from_millis(300);
/// ...for this long, so the last stretch can end.
const SILENCE_FOR: Duration = Duration::from_secs(3);
/// VAD probability that counts as speech.
const SPEECH_P: f32 = 0.5;
/// A pause this long ends a stretch of speech.
const END_PAUSE_S: f64 = 0.5;
/// A longer stretch is cut at its quietest moment...
const MAX_STRETCH_S: f64 = 8.0;
/// ...within its last 3 s.
const CUT_WITHIN_S: f64 = 3.0;
/// A stretch starts this long before speech is heard.
pub const PREROLL_S: f64 = 0.3;
/// Speech RMS the models get (-26 dBFS)...
pub const SPEECH_LEVEL: f32 = 0.05;
/// ...boosting quiet audio by up to +34 dB.
pub const MAX_GAIN: f32 = 50.0;
const ATT_RIGHT: i32 = 13;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Live,
    Final,
    Vad,
    Diar,
}

/// "Vulkan", "CPU": how the window names where a model runs.
pub fn pretty_backend(name: &str) -> String {
    match name.to_lowercase().as_str() {
        "cpu" | "cpu_accel" | "cpu-accel" => "CPU".into(),
        "vulkan" => "Vulkan".into(),
        "metal" => "Metal".into(),
        "cuda" => "CUDA".into(),
        "rocm" | "hip" => "ROCm".into(),
        _ => name.to_string(),
    }
}

/// The models, each loaded the first time something uses it: a dictation only
/// the final model, a meeting all of them, from its worker threads, so it starts at
/// once and its audio waits in their queues meanwhile. Live preview, final pass and
/// diarization on the GPU when there is one, VAD on the CPU (it is tiny).
///
/// A missing file is downloaded first (catalog::ensure: one download per file, so a
/// load waits for the controller's download with progress). `on_change()` is called
/// when a load starts or ends, outside any lock here.
pub struct Models {
    pub final_id: String,
    device: String,
    on_change: Box<dyn Fn() + Send + Sync>,
    models: Mutex<HashMap<Role, Model>>,
    /// where each runs, asked once: a model may be closing
    backends: Mutex<HashMap<Role, String>>,
    /// one load (or close) at a time
    load_lock: Mutex<()>,
    /// names of the models being loaded
    pending: Mutex<Vec<String>>,
    /// the last load's failure, until one succeeds
    error: Mutex<Option<String>>,
}

impl Models {
    pub fn new(final_id: &str, device: &str, on_change: Box<dyn Fn() + Send + Sync>) -> Models {
        Models {
            final_id: final_id.to_string(),
            device: device.to_string(),
            on_change,
            models: Mutex::default(),
            backends: Mutex::default(),
            load_lock: Mutex::new(()),
            pending: Mutex::default(),
            error: Mutex::default(),
        }
    }

    fn spec(&self, role: Role) -> &'static catalog::Spec {
        catalog::known(match role {
            Role::Final => &self.final_id,
            Role::Live => catalog::LIVE,
            Role::Vad => catalog::VAD,
            Role::Diar => catalog::DIAR,
        })
    }

    /// The model for `role`, loaded (and downloaded) first if need be.
    pub fn get(&self, role: Role) -> Result<Model, String> {
        if let Some(model) = self.models.lock().unwrap().get(&role) {
            return Ok(model.clone());
        }
        let spec = self.spec(role);
        self.pending.lock().unwrap().push(spec.name.clone());
        (self.on_change)();
        let result = (|| {
            let _one = self.load_lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(model) = self.models.lock().unwrap().get(&role) {
                return Ok(model.clone());
            }
            let file = catalog::ensure(spec, &|_, _| {})?;
            let device = if role == Role::Vad { "cpu" } else { self.device.as_str() };
            let backend = match device {
                "cpu" => Backend::Cpu,
                "vulkan" => Backend::Vulkan,
                _ => Backend::Auto,
            };
            let options = ModelOptions { backend, ..Default::default() };
            let model = Model::load_with(&file, &options).map_err(err)?;
            self.backends.lock().unwrap().insert(role, model.backend());
            self.models.lock().unwrap().insert(role, model.clone());
            *self.error.lock().unwrap() = None;
            Ok(model)
        })();
        if let Err(e) = &result {
            *self.error.lock().unwrap() = Some(format!("{}: {e}", spec.name));
        }
        {
            let mut pending = self.pending.lock().unwrap();
            if let Some(i) = pending.iter().position(|n| *n == spec.name) {
                pending.remove(i);
            }
        }
        (self.on_change)();
        result
    }

    pub fn loading(&self) -> Vec<String> {
        self.pending.lock().unwrap().clone()
    }

    /// This model (any, without a role) is in memory.
    pub fn loaded(&self, role: Option<Role>) -> bool {
        let models = self.models.lock().unwrap();
        match role {
            Some(role) => models.contains_key(&role),
            None => !models.is_empty(),
        }
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }

    /// Where the loaded models run ("Vulkan", "CPU"); None with none loaded.
    pub fn backend(&self) -> Option<String> {
        let backends = self.backends.lock().unwrap();
        [Role::Final, Role::Live, Role::Diar].iter().find_map(|r| backends.get(r)).map(|b| pretty_backend(b))
    }

    pub fn backend_of(&self, role: Role) -> Option<String> {
        self.backends.lock().unwrap().get(&role).cloned()
    }

    /// Free these models' memory (all of them when none is named), unless
    /// `unless()` says they are in use by now: false then. They load again when used.
    pub fn close(&self, roles: &[Role], unless: &dyn Fn() -> bool) -> bool {
        {
            let _one = self.load_lock.lock().unwrap_or_else(|e| e.into_inner());
            if unless() {
                return false;
            }
            let mut models = self.models.lock().unwrap();
            let mut backends = self.backends.lock().unwrap();
            let all: Vec<Role> = models.keys().copied().collect();
            for role in if roles.is_empty() { &all[..] } else { roles } {
                backends.remove(role);
                models.remove(role);
            }
        }
        (self.on_change)();
        true
    }
}

/// What a transcriber reports, from its own threads.
pub struct Callbacks {
    /// live text of the stretch being spoken
    pub on_partial: Box<dyn Fn(u64, &str) + Send + Sync>,
    /// a final sentence: text, lang, start, end on the on_audio timeline
    pub on_sentence: Box<dyn Fn(&str, Option<&str>, i64, i64) + Send + Sync>,
    /// that stretch's sentences are all out
    pub on_final: Box<dyn Fn(u64) + Send + Sync>,
    /// the audio exactly as the recognizer heard it
    pub on_audio: Box<dyn Fn(&[f32]) + Send + Sync>,
    pub on_error: Box<dyn Fn(&str) + Send + Sync>,
}

/// Feed it 16 kHz mono f32; it calls back from its own threads.
pub struct Transcriber {
    models: Arc<Models>,
    /// a locale such as "en-US", or None to detect it...
    pub language: Mutex<Option<String>>,
    /// ...among these locales; none: any language
    pub preferred: Mutex<Vec<String>>,
    cb: Arc<Callbacks>,
    /// Stretches (id -> start) whose sentences are not all out yet: being spoken, or
    /// waiting for the final pass. What they say may still continue an earlier sentence.
    pub undone: Arc<Mutex<BTreeMap<u64, i64>>>,
    /// it stopped: the audio goes on being recorded, with no text
    pub failed: AtomicBool,
    pub final_pass: Arc<FinalPass>,
    audio: Mutex<Option<Sender<Vec<f32>>>>,
    queue: Mutex<Option<Receiver<Vec<f32>>>>,
    stopping: AtomicBool,
    /// off for a source that keeps time (a mic: silence added there would shift the timeline)
    pub fill_gaps: AtomicBool,
    /// samples heard so far: the timeline
    pub pos: AtomicI64,
    done: Mutex<Option<Receiver<()>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// What opens a stretch: where it starts, the audio it begins with, its VAD frames so far.
struct Opening {
    start: i64,
    audio: Vec<f32>,
    frames: Vec<(i64, f32)>,
}

/// The live thread's own state.
struct Live {
    recent: Vec<f32>,
    level: f32,
    stretches: u64,
    /// language tags of the stretches so far, in the order first heard
    heard: Vec<(String, usize)>,
    last_tag: Option<String>,
    frame: i64,
    buf: Vec<f32>,
    last_audio: Instant,
}

impl Transcriber {
    pub fn new(models: Arc<Models>, language: Option<String>, vocabulary: Vec<String>, preferred: Vec<String>, cb: Callbacks) -> Arc<Transcriber> {
        let cb = Arc::new(cb);
        let undone: Arc<Mutex<BTreeMap<u64, i64>>> = Arc::default();
        let (outer, pending) = (cb.clone(), undone.clone());
        let final_models = models.clone();
        let final_pass = FinalPass::new(
            Box::new(move || final_models.get(Role::Final)),
            vocabulary,
            Box::new({
                let cb = cb.clone();
                move |text, lang, start, end| (cb.on_sentence)(text, lang, start, end)
            }),
            Box::new(move |id| {
                pending.lock().unwrap().remove(&id);
                (outer.on_final)(id);
            }),
            Box::new({
                let cb = cb.clone();
                move |message| (cb.on_error)(message)
            }),
        );
        let (tx, rx) = channel();
        Arc::new(Transcriber {
            models,
            language: Mutex::new(language),
            preferred: Mutex::new(preferred),
            cb,
            undone,
            failed: AtomicBool::new(false),
            final_pass,
            audio: Mutex::new(Some(tx)),
            queue: Mutex::new(Some(rx)),
            stopping: AtomicBool::new(false),
            fill_gaps: AtomicBool::new(true),
            pos: AtomicI64::new(0),
            done: Mutex::new(None),
            thread: Mutex::new(None),
        })
    }

    pub fn start(self: &Arc<Self>) {
        self.final_pass.start();
        let rx = self.queue.lock().unwrap().take().expect("started once");
        let (done_tx, done_rx) = channel();
        *self.done.lock().unwrap() = Some(done_rx);
        let me = self.clone();
        let thread = std::thread::Builder::new()
            .name("asr".into())
            .spawn(move || {
                me.run(rx);
                let _ = done_tx.send(());
            })
            .expect("asr thread");
        *self.thread.lock().unwrap() = Some(thread);
    }

    pub fn feed(&self, pcm: &[f32]) {
        if let Some(tx) = self.audio.lock().unwrap().as_ref() {
            let _ = tx.send(pcm.to_vec());
        }
    }

    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let done = self.done.lock().unwrap().take();
        if let Some(done) = done {
            if done.recv_timeout(Duration::from_secs(60)) == Err(RecvTimeoutError::Timeout) {
                (self.cb.on_error)("The recognizer did not stop in time; the end of the meeting may be missing");
            } else if let Some(thread) = self.thread.lock().unwrap().take() {
                let _ = thread.join();
            }
        }
        self.final_pass.stop();
    }

    fn spoken(&self) -> Option<String> {
        let language = self.language.lock().unwrap().clone();
        let preferred = self.preferred.lock().unwrap().clone();
        languages::spoken(language.as_deref(), &preferred)
    }

    // ---- the live thread ----------------------------------------------------

    fn run(&self, rx: Receiver<Vec<f32>>) {
        let mut live = Live {
            recent: Vec::new(),
            level: 0.0,
            stretches: 0,
            heard: Vec::new(),
            last_tag: None,
            frame: 512,
            buf: Vec::new(),
            last_audio: Instant::now(),
        };
        if let Err(e) = self.recognize(&rx, &mut live) {
            self.failed.store(true, Ordering::SeqCst);
            (self.cb.on_error)(&format!("Recognizer stopped: {e}"));
            // No transcript, but the meeting is still recorded: transcribe audio.wav later.
            while let Some(pcm) = self.next_audio(&rx, &mut live, false) {
                if !pcm.is_empty() {
                    (self.cb.on_audio)(&pcm);
                }
            }
        }
    }

    fn recognize(&self, rx: &Receiver<Vec<f32>>, live: &mut Live) -> Result<(), String> {
        let live_model = self.models.get(Role::Live)?;
        let vad_model = self.models.get(Role::Vad)?;
        live.frame = vad_model.vad_info().map_err(err)?.frame_samples.max(1) as i64;
        let mut session = live_model.session().map_err(err)?;
        let mut vad = vad_model.vad_session().map_err(err)?;
        let mut carry: Option<Opening> = None;
        'meeting: loop {
            // No stretch: until speech is heard.
            let opening = match carry.take() {
                Some(opening) => opening,
                None => loop {
                    let Some(block) = self.next_block(rx, live) else { break 'meeting };
                    match self.quiet_block(&mut vad, live, &block) {
                        Ok(Some(opening)) => break opening,
                        Ok(None) => {}
                        Err(e) => (self.cb.on_error)(&format!("Recognizer: {e}")),
                    }
                },
            };
            live.stretches += 1;
            let id = live.stretches;
            match self.stretch(&mut session, &mut vad, rx, live, id, opening) {
                Ok(Next::Pause) => {}
                Ok(Next::Cut(rest)) => carry = Some(rest),
                Ok(Next::End) => break 'meeting,
                Err((e, start)) => {
                    // lose this stretch, not the meeting
                    (self.cb.on_error)(&format!("Recognizer: {e}"));
                    self.undone.lock().unwrap().retain(|i, _| *i < id);
                    self.final_pass.submit(id, None, start, None, Vec::new());
                }
            }
        }
        Ok(())
    }

    /// One 100 ms block with no stretch open: the stretch it opens, if speech is heard.
    fn quiet_block(&self, vad: &mut VadSession, live: &mut Live, block: &[f32]) -> Result<Option<Opening>, String> {
        let (frames, speech) = vad_frames(vad, block)?;
        let block = self.leveled(live, block, speech);
        (self.cb.on_audio)(&block);
        let pos = self.pos.load(Ordering::SeqCst);
        let opening = speech.then(|| {
            let mut audio = live.recent.clone();
            audio.extend_from_slice(&block);
            Opening { start: pos - live.recent.len() as i64, audio, frames }
        });
        self.advance(live, &block);
        Ok(opening)
    }

    fn advance(&self, live: &mut Live, block: &[f32]) {
        self.pos.fetch_add(block.len() as i64, Ordering::SeqCst);
        live.recent.extend_from_slice(block);
        let keep = (PREROLL_S * SAMPLE_RATE as f64) as usize;
        let excess = live.recent.len().saturating_sub(keep);
        live.recent.drain(..excess);
    }

    /// A stretch of speech, streamed live, until a pause ends it, it grows too long
    /// (cut: the rest opens the next), or the meeting ends.
    fn stretch(
        &self,
        session: &mut Session,
        vad: &mut VadSession,
        rx: &Receiver<Vec<f32>>,
        live: &mut Live,
        id: u64,
        opening: Opening,
    ) -> Result<Next, (String, i64)> {
        let start = opening.start;
        self.undone.lock().unwrap().insert(id, start);
        let fail = |e: String| (e, start);
        let run = RunOptions { language: self.spoken(), keep_special_tags: true, ..Default::default() };
        let options = StreamOptions {
            family: Some(StreamExtension::ParakeetStream(ParakeetStreamOptions { att_context_right: Some(ATT_RIGHT) })),
            ..Default::default()
        };
        let mut stream = session.stream(&run, &options).map_err(|e| fail(err(e)))?;
        let mut audio = opening.audio;
        let mut frames = opening.frames;
        if !audio.is_empty() {
            let update = stream.feed(&audio).map_err(|e| fail(err(e)))?;
            if update.committed_changed || update.tentative_changed {
                self.partial(id, &stream.text());
            }
        }
        loop {
            let Some(block) = self.next_block(rx, live) else {
                self.close(&mut stream, live, id, start, &audio, &frames, None).map_err(fail)?;
                return Ok(Next::End);
            };
            let (new, speech) = vad_frames(vad, &block).map_err(fail)?;
            let block = self.leveled(live, &block, speech);
            (self.cb.on_audio)(&block);
            self.advance(live, &block);
            audio.extend_from_slice(&block);
            frames.extend(new);
            let update = stream.feed(&block).map_err(|e| fail(err(e)))?;
            if update.committed_changed || update.tentative_changed {
                self.partial(id, &stream.text());
            }
            let quiet = frames.iter().rev().take_while(|(_, p)| *p < SPEECH_P).count() as i64;
            if (quiet * live.frame) as f64 >= END_PAUSE_S * SAMPLE_RATE as f64 {
                self.close(&mut stream, live, id, start, &audio, &frames, None).map_err(fail)?;
                return Ok(Next::Pause);
            }
            let pos = self.pos.load(Ordering::SeqCst);
            if (pos - start) as f64 >= MAX_STRETCH_S * SAMPLE_RATE as f64 {
                // End an overlong stretch at its quietest frame near the end; the rest begins the next one.
                let since = pos - (CUT_WITHIN_S * SAMPLE_RATE as f64) as i64;
                let frame = live.frame;
                let quietest = frames
                    .iter()
                    .filter(|(f, _)| f * frame >= since)
                    .map(|(f, p)| (*p, *f))
                    .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
                    .unwrap_or((0.0, pos / frame));
                let at = (quietest.1 * frame + frame / 2 - start).max(BLOCK as i64).min(pos - start);
                // Before this one can be done: what it leaves unfinished waits for the rest.
                self.undone.lock().unwrap().insert(id + 1, start + at);
                self.close(&mut stream, live, id, start, &audio, &frames, Some(at as usize)).map_err(fail)?;
                let rest_frames = frames.iter().filter(|(g, _)| g * frame >= start + at).copied().collect();
                return Ok(Next::Cut(Opening { start: start + at, audio: audio[at as usize..].to_vec(), frames: rest_frames }));
            }
        }
    }

    fn partial(&self, id: u64, text: &transcribe_cpp::StreamText) {
        let preview = segmenter::untagged(&format!("{}{}", text.committed, text.tentative), " ").trim().to_string();
        (self.cb.on_partial)(id, &preview);
    }

    #[allow(clippy::too_many_arguments)]
    fn close(
        &self,
        stream: &mut transcribe_cpp::Stream<'_>,
        live: &mut Live,
        id: u64,
        start: i64,
        audio: &[f32],
        frames: &[(i64, f32)],
        length: Option<usize>,
    ) -> Result<(), String> {
        stream.finalize().map_err(err)?;
        let tags = segmenter::tags(&stream.text().full);
        stream.reset();
        let lang = match self.spoken() {
            Some(lang) => Some(lang),
            None => self.language_of(live, tags.last().map(String::as_str)),
        };
        let length = length.unwrap_or(audio.len()).min(audio.len());
        let end = start + length as i64;
        let speech = frames.iter().any(|(f, p)| *p >= SPEECH_P && f * live.frame < end);
        // A stretch with no speech left (the silent rest of a cut) only clears its live text.
        let pcm = speech.then(|| audio[..length].to_vec());
        let preferred = self.preferred.lock().unwrap().clone();
        self.final_pass.submit(id, pcm, start, lang, preferred);
        Ok(())
    }

    /// A stretch's language when the user chose none. Its own tag counts only if
    /// the meeting is in that language or the last stretch had it too: one stretch
    /// tagged German in an English call is a misheard phrase, and handing "de" on
    /// made the final model write German ("very good" came out "Wäre gut"). A tag
    /// outside the preferred languages is misheard always.
    fn language_of(&self, live: &mut Live, tag: Option<&str>) -> Option<String> {
        let preferred = self.preferred.lock().unwrap().clone();
        pick_language(live, tag, &preferred)
    }

    /// Bring speech to SPEECH_LEVEL: meeting audio is often far quieter than what
    /// the models were trained on, and accuracy drops sharply with level. The level
    /// is measured on speech only, so pauses don't pump the noise up.
    fn leveled(&self, live: &mut Live, block: &[f32], speech: bool) -> Vec<f32> {
        if speech {
            let rms = crate::audio::rms(block);
            live.level = if live.level == 0.0 { rms } else { 0.95 * live.level + 0.05 * rms };
        }
        if live.level == 0.0 {
            return block.to_vec();
        }
        let gain = (SPEECH_LEVEL / live.level).clamp(1.0, MAX_GAIN);
        block.iter().map(|s| (s * gain).clamp(-1.0, 1.0)).collect()
    }

    /// The next 100 ms block; None once stopped with nothing left.
    fn next_block(&self, rx: &Receiver<Vec<f32>>, live: &mut Live) -> Option<Vec<f32>> {
        while live.buf.len() < BLOCK {
            let pcm = self.next_audio(rx, live, true)?;
            live.buf.extend_from_slice(&pcm);
        }
        Some(live.buf.drain(..BLOCK).collect())
    }

    /// Audio as it comes (empty while there is none); None once stopped and drained.
    fn next_audio(&self, rx: &Receiver<Vec<f32>>, live: &mut Live, fill: bool) -> Option<Vec<f32>> {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(pcm) => {
                live.last_audio = Instant::now();
                Some(pcm)
            }
            Err(_) => {
                if self.stopping.load(Ordering::SeqCst) {
                    return None;
                }
                let idle = live.last_audio.elapsed();
                // Loopback capture delivers nothing while nothing plays; feed
                // silence for a moment so the last stretch of speech can end. A mic
                // never goes quiet: silence added there would only shift the timeline.
                if fill && self.fill_gaps.load(Ordering::SeqCst) && idle >= SILENCE_AFTER && idle < SILENCE_AFTER + SILENCE_FOR {
                    return Some(vec![0.0; BLOCK]);
                }
                Some(Vec::new())
            }
        }
    }
}

enum Next {
    /// a pause ended it
    Pause,
    /// too long: the rest opens the next
    Cut(Opening),
    /// the meeting ended
    End,
}

fn vad_frames(vad: &mut VadSession, block: &[f32]) -> Result<(Vec<(i64, f32)>, bool), String> {
    let result = vad.stream_feed(block).map_err(err)?;
    let frames: Vec<(i64, f32)> = result.probs.iter().enumerate().map(|(i, p)| (result.first_frame + i as i64, *p)).collect();
    let speech = frames.iter().any(|(_, p)| *p >= SPEECH_P);
    Ok((frames, speech))
}

fn pick_language(live: &mut Live, tag: Option<&str>, preferred: &[String]) -> Option<String> {
    let tag = tag.filter(|t| languages::allowed(Some(t), preferred)).map(str::to_string);
    let mut ranked: Vec<(usize, &(String, usize))> = live.heard.iter().enumerate().collect();
    ranked.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then(a.0.cmp(&b.0)));
    let common = ranked.iter().map(|(_, (t, _))| t).find(|t| languages::allowed(Some(t), preferred)).cloned();
    let previous = std::mem::replace(&mut live.last_tag, tag.clone());
    if let Some(t) = &tag {
        match live.heard.iter_mut().find(|(h, _)| h == t) {
            Some(entry) => entry.1 += 1,
            None => live.heard.push((t.clone(), 1)),
        }
    }
    let total: usize = live.heard.iter().map(|(_, n)| n).sum();
    if let Some(t) = &tag {
        if Some(t) == common.as_ref() || Some(t) == previous.as_ref() || total <= 3 {
            return tag;
        }
    }
    common
}

type ModelFn = Box<dyn Fn() -> Result<Model, String> + Send + Sync>;

struct Job {
    id: u64,
    pcm: Option<Vec<f32>>,
    start: i64,
    lang: Option<String>,
    preferred: Vec<String>,
}

/// Listens to each finished stretch again with the final model, in order.
/// `model()` gives the model, loading it if need be (on this pass's thread).
pub struct FinalPass {
    model: Mutex<Option<ModelFn>>,
    vocabulary: Vec<String>,
    on_sentence: Box<dyn Fn(&str, Option<&str>, i64, i64) + Send + Sync>,
    on_final: Box<dyn Fn(u64) + Send + Sync>,
    on_error: Box<dyn Fn(&str) + Send + Sync>,
    jobs: Mutex<Option<Sender<Option<Job>>>>,
    queue: Mutex<Option<Receiver<Option<Job>>>>,
    /// its last stretch came back with an error, or it has no model
    pub failing: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl FinalPass {
    fn new(
        model: ModelFn,
        vocabulary: Vec<String>,
        on_sentence: Box<dyn Fn(&str, Option<&str>, i64, i64) + Send + Sync>,
        on_final: Box<dyn Fn(u64) + Send + Sync>,
        on_error: Box<dyn Fn(&str) + Send + Sync>,
    ) -> Arc<FinalPass> {
        let (tx, rx) = channel();
        Arc::new(FinalPass {
            model: Mutex::new(Some(model)),
            vocabulary,
            on_sentence,
            on_final,
            on_error,
            jobs: Mutex::new(Some(tx)),
            queue: Mutex::new(Some(rx)),
            failing: AtomicBool::new(false),
            thread: Mutex::new(None),
        })
    }

    fn start(self: &Arc<Self>) {
        let rx = self.queue.lock().unwrap().take().expect("started once");
        let me = self.clone();
        let thread = std::thread::Builder::new().name("final-pass".into()).spawn(move || me.run(rx)).expect("final pass thread");
        *self.thread.lock().unwrap() = Some(thread);
    }

    /// pcm None: nothing to transcribe, just report the stretch as done.
    fn submit(&self, id: u64, pcm: Option<Vec<f32>>, start: i64, lang: Option<String>, preferred: Vec<String>) {
        if let Some(tx) = self.jobs.lock().unwrap().as_ref() {
            let _ = tx.send(Some(Job { id, pcm, start, lang, preferred }));
        }
    }

    fn stop(&self) {
        if let Some(tx) = self.jobs.lock().unwrap().take() {
            let _ = tx.send(None);
        }
        let thread = self.thread.lock().unwrap().take();
        if let Some(thread) = thread {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !thread.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }

    fn run(&self, rx: Receiver<Option<Job>>) {
        let load = self.model.lock().unwrap().take().expect("a model");
        let loaded = load().and_then(|model| model.session().map(|s| (model, s)).map_err(err));
        let mut ready = match loaded {
            Ok(ready) => Some(ready),
            Err(e) => {
                (self.on_error)(&format!("Final pass unavailable: {e}"));
                self.failing.store(true, Ordering::SeqCst);
                None
            }
        };
        while let Ok(Some(job)) = rx.recv() {
            if let (Some((model, session)), Some(pcm)) = (ready.as_mut(), job.pcm.as_ref()) {
                match transcribe(session, model, pcm, job.lang.as_deref(), &self.vocabulary, job.start, &job.preferred) {
                    Ok(found) => {
                        for s in found {
                            (self.on_sentence)(&s.text, s.lang.as_deref(), s.start, s.end);
                        }
                        self.failing.store(false, Ordering::SeqCst);
                    }
                    Err(e) => {
                        self.failing.store(true, Ordering::SeqCst);
                        (self.on_error)(&format!("Final pass: {e}"));
                    }
                }
            }
            (self.on_final)(job.id);
        }
    }
}

/// One stretch through an offline model -> sentences with timeline spans.
/// `lang` is a locale ("en-US"), a code ("en") or None to let the model detect it:
/// one of the `preferred` locales, if any. A model that detects another listens again.
pub fn transcribe(
    session: &mut Session,
    model: &Model,
    pcm: &[f32],
    lang: Option<&str>,
    vocabulary: &[String],
    start: i64,
    preferred: &[String],
) -> Result<Vec<Sentence>, String> {
    let caps = model.capabilities().map_err(err)?;
    let mut options = RunOptions { language: supported(lang, &caps.languages), ..Default::default() };
    if !vocabulary.is_empty() && model.supports(Feature::Vocabulary) {
        options.vocabulary = vocabulary.to_vec();
    }
    let timed = matches!(caps.max_timestamp_kind, TimestampKind::Word | TimestampKind::Token);
    options.timestamps = if timed { TimestampKind::Word } else { TimestampKind::None };
    // Whisper: 30 s at most
    let limit = if caps.max_audio_ms > 0 { (caps.max_audio_ms as usize * 16).saturating_sub(SAMPLE_RATE) } else { pcm.len() };
    let known: Vec<String> = preferred.iter().filter(|p| supported(Some(p), &caps.languages).is_some()).cloned().collect();
    let mut out = Vec::new();
    let step = limit.max(SAMPLE_RATE);
    let mut at = 0;
    while at < pcm.len() {
        let piece = &pcm[at..(at + limit).min(pcm.len())];
        let mut result = session.run(piece, &options).map_err(err)?;
        let mut spoken = result.language.clone().filter(|l| !l.is_empty()).or_else(|| lang.map(str::to_string));
        if lang.is_none() && !known.is_empty() {
            if let Some(heard) = spoken.clone().filter(|s| !languages::allowed(Some(s), preferred)) {
                let near = languages::nearest(&heard, &known);
                let again = RunOptions { language: supported(Some(&near), &caps.languages), ..options.clone() };
                result = session.run(piece, &again).map_err(err)?;
                spoken = Some(near);
            }
        }
        let words: Vec<(String, i64, i64)> = result.words.iter().map(|w| (w.text.clone(), w.t0_ms * 16, w.t1_ms * 16)).collect();
        let base = start + at as i64;
        out.extend(segmenter::sentences(&result.text, &words, base, base + piece.len() as i64, spoken.as_deref()));
        at += step;
    }
    Ok(out)
}

/// The model's own name for `lang`: the locale itself or its base code.
fn supported(lang: Option<&str>, available: &[String]) -> Option<String> {
    let lang = lang.filter(|l| !l.is_empty())?;
    let base = lang.split('-').next().unwrap_or(lang).to_lowercase();
    [lang.to_string(), base].into_iter().find(|name| available.iter().any(|a| a == name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live() -> Live {
        Live { recent: vec![], level: 0.0, stretches: 0, heard: vec![], last_tag: None, frame: 512, buf: vec![], last_audio: Instant::now() }
    }

    #[test]
    fn one_odd_language_tag_does_not_switch_the_meeting() {
        let mut t = live();
        let mut preferred: Vec<String> = vec![];
        let pick = |t: &mut Live, tag: Option<&str>, preferred: &[String]| pick_language(t, tag, preferred);
        for _ in 0..4 {
            assert_eq!(pick(&mut t, Some("en-US"), &preferred).as_deref(), Some("en-US"));
        }
        assert_eq!(pick(&mut t, Some("de-DE"), &preferred).as_deref(), Some("en-US")); // "very good" heard as German
        assert_eq!(pick(&mut t, None, &preferred).as_deref(), Some("en-US")); // untagged: the meeting's language
        assert_eq!(pick(&mut t, Some("ru-RU"), &preferred).as_deref(), Some("en-US"));
        assert_eq!(pick(&mut t, Some("ru-RU"), &preferred).as_deref(), Some("ru-RU")); // twice running: a real switch
        preferred = vec!["ru-RU".into(), "en-GB".into()];
        assert_eq!(pick(&mut t, Some("uk-UA"), &preferred).as_deref(), Some("en-US"));
        assert_eq!(pick(&mut t, Some("uk-UA"), &preferred).as_deref(), Some("en-US")); // not one of the preferred
        preferred = vec!["pl-PL".into()]; // changed mid-meeting: what was heard before does not count
        assert_eq!(pick(&mut t, None, &preferred), None);
        assert_eq!(pick(&mut t, Some("pl-PL"), &preferred), None);
        assert_eq!(pick(&mut t, Some("pl-PL"), &preferred).as_deref(), Some("pl-PL"));
    }

    #[test]
    fn the_models_own_names_for_a_language() {
        let available = vec!["en".to_string(), "de".to_string(), "pt-BR".to_string()];
        assert_eq!(supported(Some("en-US"), &available).as_deref(), Some("en"));
        assert_eq!(supported(Some("pt-BR"), &available).as_deref(), Some("pt-BR"));
        assert_eq!(supported(Some("ru-RU"), &available), None);
        assert_eq!(supported(None, &available), None);
    }
}
