//! Speech to text in two passes with transcribe.cpp or TinyASR.
//!
//! Audio is cut into stretches of speech at pauses (Silero VAD). While a stretch
//! is being spoken, Nemotron 3.5 Streaming or TinyASR shows it live. When it ends, a more
//! accurate offline model listens to the whole stretch again ("final pass"): with
//! the user's vocabulary, the language, and word timestamps. Only final text is
//! translated, diarized and saved.
//!
//! People also go on for many sentences without a pause. So the final model looks at a
//! stretch while it is being spoken too, only to find where a sentence in it has ended: the
//! stretch is cut there, and the sentence need not wait for the pause.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use transcribe_cpp::{
    Backend, Capabilities, Feature, Model, ModelOptions, ParakeetStreamOptions, RunOptions, Session, SessionOptions, Stream, StreamExtension,
    StreamOptions, TimestampKind, Transcript, VadSession,
};

use crate::catalog;
use crate::languages;
use crate::light;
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
/// The final model looks for a sentence's end in a stretch that goes on, this often...
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// ...or less: its looks take a tenth of the time...
const LOOK_REST: u32 = 10;
/// ...but one slow look (a new length of audio on a cold graphics card) does not end them:
/// this at most, twice as much after each slow one that follows.
const LOOK_REST_MAX: Duration = Duration::from_secs(4);
/// A sentence has ended there if this much more was said after it: a model closes with a
/// full stop whatever it hears last.
const SAID_AFTER_S: f64 = 0.5;
/// What is cut off is at least this long.
const MIN_CUT_S: f64 = 0.6;
/// The final model hears this much from before a cut with what follows it...
const BEFORE_S: f64 = 4.0;
/// ...and this much from after it with what precedes: it writes words it hears the
/// surroundings of far better, and none is cut in two.
const AFTER_S: f64 = 1.0;
/// A stretch starts this long before speech is heard.
pub const PREROLL_S: f64 = 0.3;
/// Speech RMS the models get (-26 dBFS)...
pub const SPEECH_LEVEL: f32 = 0.05;
/// ...boosting quiet audio by up to +34 dB.
pub const MAX_GAIN: f32 = 50.0;
/// Encoder frames (80 ms) the live text waits to hear after a word: the model offers 13, 6,
/// 3 and 0. Measured on eight sentences: 6 shows a word 0.18 s after it is said, 13 only
/// after 0.34 s, at the same work a second; its words are wrong a little more often (15%
/// to 10%), and the final pass writes them anew anyway. 3 and below miss every fifth.
const ATT_RIGHT: i32 = 6;
/// This much audio waiting to be recognized: recognition is behind, and goes without the
/// live text...
const BEHIND: usize = 5 * SAMPLE_RATE;
/// ...until less than this waits.
const CAUGHT_UP: usize = SAMPLE_RATE;
/// Once stopped, what is still waiting is recognized for this long; the rest is only recorded.
const FINISH_WITHIN: Duration = Duration::from_secs(60);
/// The recognizer hands the rest over within this, unless it is stuck, or its model still loads.
const HAND_OVER_WITHIN: Duration = Duration::from_secs(5);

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

/// What a speech session has beside it: its share of the processor.
#[derive(Debug, Clone, Copy)]
pub enum Share {
    /// a meeting's live text...
    Live,
    /// ...its final pass...
    Final,
    /// ...and its speakers, all three at once
    Diar,
    /// nothing else: a dictation, a file
    Alone,
}

/// Threads for a session of `model`. The library's own choice, 8 for each, has a meeting's
/// sessions waiting for each other's cores.
pub fn threads(model: &Model, share: Share) -> i32 {
    threads_on(&model.backend(), crate::system::cores(), share)
}

fn threads_on(backend: &str, cores: usize, share: Share) -> i32 {
    let cpu = backend.to_lowercase().starts_with("cpu");
    let n = match share {
        Share::Live if cpu => cores / 3,
        Share::Final if cpu => cores / 2,
        Share::Alone if cpu => cores,
        Share::Live | Share::Diar => 2, // on the GPU only the sound's features and the decoder are left to them
        Share::Final | Share::Alone => 4,
    };
    n.min(cores).clamp(1, 8) as i32 // past 8 it only gets slower
}

/// A session of `model` with its share of the threads.
pub fn session(model: &Model, share: Share) -> Result<Session, String> {
    let mut options = SessionOptions::default();
    options.n_threads = threads(model, share);
    model.session_with(&options).map_err(err)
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
    pub light: Option<Arc<light::Engine>>,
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
            light: (final_id == light::ID).then(Arc::default),
            device: device.to_string(),
            on_change,
            models: Mutex::default(),
            backends: Mutex::default(),
            load_lock: Mutex::new(()),
            pending: Mutex::default(),
            error: Mutex::default(),
        }
    }

    pub fn name(&self) -> &str {
        if self.light.is_some() { "TinyASR" } else { &catalog::known(&self.final_id).name }
    }

    pub fn prepare(&self, language: Option<&str>, preferred: &[String]) -> Result<(), String> {
        if let Some(engine) = &self.light {
            if let Some(lang) = languages::spoken(language, preferred) {
                engine.model(&lang)?;
            } else {
                for file in light::required(language, preferred)? {
                    catalog::ensure(file, &|_, _| {})?;
                }
            }
        } else {
            self.get(Role::Final)?;
        }
        Ok(())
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
        if self.light.is_some() && matches!(role, Role::Final | Role::Live) {
            return Err("Light uses TinyASR for speech".into());
        }
        if let Some(model) = self.models.lock().unwrap().get(&role) {
            return Ok(model.clone());
        }
        let spec = self.spec(role);
        self.pending.lock().unwrap().push(spec.name.clone());
        (self.on_change)();
        let result = (|| {
            // before the lock: a download must not hold up the models that are here
            let file = catalog::ensure(spec, &|_, _| {})?;
            let _one = self.load_lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(model) = self.models.lock().unwrap().get(&role) {
                return Ok(model.clone());
            }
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
        if matches!(role, None | Some(Role::Final)) && self.light.as_ref().is_some_and(|e| e.loaded()) {
            return true;
        }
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
        if self.light.as_ref().is_some_and(|e| e.loaded()) { return Some("CPU".into()); }
        let backends = self.backends.lock().unwrap();
        [Role::Final, Role::Live, Role::Diar].iter().find_map(|r| backends.get(r)).map(|b| pretty_backend(b))
    }

    pub fn backend_of(&self, role: Role) -> Option<String> {
        if role == Role::Final && self.light.is_some() { return Some("cpu".into()); }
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
            if roles.is_empty() || roles.contains(&Role::Final) {
                if let Some(engine) = &self.light { engine.clear(); }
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
    audio: Mutex<Sender<Vec<f32>>>,
    /// locked only to take from it: stop() empties it when the live thread cannot
    queue: Mutex<Receiver<Vec<f32>>>,
    /// samples in it
    queued: AtomicUsize,
    /// see behind()
    late: AtomicBool,
    stopping: AtomicBool,
    /// stopped, and out of time: what is left is recorded, not recognized
    hurry: AtomicBool,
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
    /// what was said right before it, when a cut opens it
    before: Vec<f32>,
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
            audio: Mutex::new(tx),
            queue: Mutex::new(rx),
            queued: AtomicUsize::new(0),
            late: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            hurry: AtomicBool::new(false),
            fill_gaps: AtomicBool::new(true),
            pos: AtomicI64::new(0),
            done: Mutex::new(None),
            thread: Mutex::new(None),
        })
    }

    pub fn start(self: &Arc<Self>) {
        self.final_pass.start(self.models.light.clone());
        let (done_tx, done_rx) = channel();
        *self.done.lock().unwrap() = Some(done_rx);
        let me = self.clone();
        let thread = std::thread::Builder::new()
            .name("asr".into())
            .spawn(move || {
                me.run();
                let _ = done_tx.send(());
            })
            .expect("asr thread");
        *self.thread.lock().unwrap() = Some(thread);
    }

    pub fn feed(&self, pcm: &[f32]) {
        self.queued.fetch_add(pcm.len(), Ordering::SeqCst);
        let _ = self.audio.lock().unwrap().send(pcm.to_vec());
    }

    /// Recognition does not keep up: seconds of audio wait for it, here or before the
    /// final pass. True until they are nearly gone.
    pub fn behind(&self) -> bool {
        let waiting = self.queued.load(Ordering::SeqCst) + self.final_pass.behind_by();
        let late = is_behind(waiting, self.late.load(Ordering::SeqCst));
        self.late.store(late, Ordering::SeqCst);
        late
    }

    pub fn stop(&self) {
        self.stop_within(FINISH_WITHIN, HAND_OVER_WITHIN);
    }

    /// All the audio heard has gone to on_audio when this returns, recognized or not.
    fn stop_within(&self, finish: Duration, hand_over: Duration) {
        self.stopping.store(true, Ordering::SeqCst);
        let done = self.done.lock().unwrap().take();
        if let Some(done) = done {
            let mut ended = done.recv_timeout(finish).is_ok();
            if !ended {
                (self.cb.on_error)("The recognizer did not finish in time: the end of the meeting is recorded, but its text may be missing");
                self.hurry.store(true, Ordering::SeqCst); // the live thread records the rest...
                ended = done.recv_timeout(hand_over).is_ok();
            }
            if ended {
                if let Some(thread) = self.thread.lock().unwrap().take() {
                    let _ = thread.join();
                }
            } else {
                self.record_rest(); // ...unless it is stuck, or its model still loads
            }
        }
        self.final_pass.stop();
    }

    /// What is in the queue goes to the recording alone.
    fn record_rest(&self) {
        let queue = self.queue.lock().unwrap();
        while let Ok(pcm) = queue.try_recv() {
            self.queued.fetch_sub(pcm.len(), Ordering::SeqCst);
            (self.cb.on_audio)(&pcm);
        }
    }

    fn spoken(&self) -> Option<String> {
        let language = self.language.lock().unwrap().clone();
        let preferred = self.preferred.lock().unwrap().clone();
        languages::spoken(language.as_deref(), &preferred)
    }

    // ---- the live thread ----------------------------------------------------

    fn run(&self) {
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
        if let Err(e) = self.recognize(&mut live) {
            self.failed.store(true, Ordering::SeqCst);
            (self.cb.on_error)(&format!("Recognizer stopped: {e}"));
            // No transcript, but the meeting is still recorded: transcribe audio.wav later.
            while let Some(pcm) = self.next_audio(&mut live, false) {
                if !pcm.is_empty() {
                    (self.cb.on_audio)(&pcm);
                }
            }
        }
        let rest = std::mem::take(&mut live.buf); // less than a block
        if !rest.is_empty() {
            (self.cb.on_audio)(&rest);
        }
        if self.hurry.load(Ordering::SeqCst) {
            self.record_rest();
        }
    }

    fn recognize(&self, live: &mut Live) -> Result<(), String> {
        let live_model = self.models.light.is_none().then(|| self.models.get(Role::Live)).transpose()?;
        let vad_model = self.models.get(Role::Vad)?;
        live.frame = vad_model.vad_info().map_err(err)?.frame_samples.max(1) as i64;
        let mut session = live_model.as_ref().map(|m| session(m, Share::Live)).transpose()?;
        let mut vad = vad_model.vad_session().map_err(err)?;
        let mut carry: Option<Opening> = None;
        'meeting: loop {
            // No stretch: until speech is heard.
            let opening = match carry.take() {
                Some(opening) => opening,
                None => loop {
                    let Some(block) = self.next_block(live) else { break 'meeting };
                    match self.quiet_block(&mut vad, live, &block) {
                        Ok(Some(opening)) => break opening,
                        Ok(None) => {}
                        Err(e) => (self.cb.on_error)(&format!("Recognizer: {e}")),
                    }
                },
            };
            live.stretches += 1;
            let id = live.stretches;
            match self.stretch(session.as_mut(), &mut vad, live, id, opening) {
                Ok(Next::Pause) => {}
                Ok(Next::Cut(rest)) => carry = Some(rest),
                Ok(Next::End) => break 'meeting,
                Err((e, start)) => {
                    // lose this stretch, not the meeting
                    (self.cb.on_error)(&format!("Recognizer: {e}"));
                    self.undone.lock().unwrap().retain(|i, _| *i < id);
                    self.final_pass.submit(id, Heard::default(), start, None, false, Vec::new());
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
            Opening { start: pos - live.recent.len() as i64, before: Vec::new(), audio, frames }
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
    /// (cut: the rest opens the next), or the meeting ends. Behind, it goes on without the
    /// live text, which costs the most: the final pass writes it anyway.
    fn stretch(
        &self,
        session: Option<&mut Session>,
        vad: &mut VadSession,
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
        let mut stream = match session {
            Some(s) if !self.behind() => Some(s.stream(&run, &options).map_err(|e| fail(err(e)))?),
            _ => None,
        };
        // One pack per preview. Auto waits for enough speech to identify the language.
        // The final pass detects again with the entire stretch, including short replies.
        let preview_model = std::cell::OnceCell::new();
        let mut preview = None;
        let mut skip_preview = self.behind();
        let before = opening.before;
        let mut audio = opening.audio;
        let mut frames = opening.frames;
        self.preview(&mut stream, id, &audio).map_err(fail)?;
        loop {
            let Some(block) = self.next_block(live) else {
                self.close(stream, live, id, start, &before, &audio, &frames, None, Vec::new()).map_err(fail)?;
                return Ok(Next::End);
            };
            let (new, speech) = vad_frames(vad, &block).map_err(fail)?;
            let block = self.leveled(live, &block, speech);
            (self.cb.on_audio)(&block);
            self.advance(live, &block);
            audio.extend_from_slice(&block);
            frames.extend(new);
            if self.behind() {
                stream = None; // for the rest of the stretch: with a gap in it, it would show nonsense
            }
            self.preview(&mut stream, id, &block).map_err(fail)?;
            skip_preview |= self.behind();
            if let Some(engine) = self.models.light.as_ref().filter(|_| !skip_preview) {
                let mut input = block.as_slice();
                if preview.is_none() && (run.language.is_some() || audio.len() >= 2 * SAMPLE_RATE) {
                    let preferred = self.preferred.lock().unwrap().clone();
                    let lang = engine.language(&audio, run.language.as_deref(), &preferred).map_err(fail)?;
                    let model = engine.model(&lang).map_err(fail)?;
                    let model = preview_model.get_or_init(|| model);
                    preview = Some(light::Preview::new(model, &lang, &self.final_pass.vocabulary).map_err(fail)?);
                    input = &audio;
                }
                if let Some(text) = preview.as_mut().and_then(|p| p.feed(input)) {
                    (self.cb.on_partial)(id, &text);
                }
            }
            let quiet = frames.iter().rev().take_while(|(_, p)| *p < SPEECH_P).count() as i64;
            if (quiet * live.frame) as f64 >= END_PAUSE_S * SAMPLE_RATE as f64 {
                self.close(stream, live, id, start, &before, &audio, &frames, None, Vec::new()).map_err(fail)?;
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
                return self.cut(stream, live, id, start, &before, &audio, &frames, at, Vec::new()).map_err(fail);
            }
            if let Some((at, ended)) = self.final_pass.sentence_end(id) {
                return self.cut(stream, live, id, start, &before, &audio, &frames, at, ended).map_err(fail);
            }
            if !self.behind() {
                self.final_pass.look(id, start, &before, &audio, self.spoken());
            }
        }
    }

    /// End the stretch `at` samples into it; the rest opens the next one.
    #[allow(clippy::too_many_arguments)]
    fn cut(
        &self,
        stream: Option<Stream<'_>>,
        live: &mut Live,
        id: u64,
        start: i64,
        before: &[f32],
        audio: &[f32],
        frames: &[(i64, f32)],
        at: i64,
        ended: Vec<Sentence>,
    ) -> Result<Next, String> {
        // Before this one can be done: what it leaves unfinished waits for the rest.
        self.undone.lock().unwrap().insert(id + 1, start + at);
        self.close(stream, live, id, start, before, audio, frames, Some(at as usize), ended)?;
        let mut before = [before, &audio[..at as usize]].concat();
        before.drain(..before.len().saturating_sub((BEFORE_S * SAMPLE_RATE as f64) as usize));
        let rest = frames.iter().filter(|(f, _)| f * live.frame >= start + at).copied().collect();
        Ok(Next::Cut(Opening { start: start + at, before, audio: audio[at as usize..].to_vec(), frames: rest }))
    }

    /// More audio for the live text, if there is one, and what it says now.
    fn preview(&self, stream: &mut Option<Stream<'_>>, id: u64, pcm: &[f32]) -> Result<(), String> {
        let Some(stream) = stream.as_mut().filter(|_| !pcm.is_empty()) else { return Ok(()) };
        let update = stream.feed(pcm).map_err(err)?;
        if update.committed_changed || update.tentative_changed {
            let text = stream.text();
            let preview = segmenter::untagged(&format!("{}{}", text.committed, text.tentative), " ").trim().to_string();
            (self.cb.on_partial)(id, &preview);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn close(
        &self,
        stream: Option<Stream<'_>>,
        live: &mut Live,
        id: u64,
        start: i64,
        before: &[f32],
        audio: &[f32],
        frames: &[(i64, f32)],
        length: Option<usize>,
        ended: Vec<Sentence>,
    ) -> Result<(), String> {
        let tags = match stream {
            Some(mut stream) => {
                stream.finalize().map_err(err)?;
                segmenter::tags(&stream.text().full)
            }
            None => Vec::new(),
        };
        let chosen = self.spoken();
        let lang = match chosen.clone() {
            Some(lang) => Some(lang),
            None if self.models.light.is_some() => None,
            None => self.language_of(live, tags.last().map(String::as_str)),
        };
        let length = length.unwrap_or(audio.len()).min(audio.len());
        let end = start + length as i64;
        let speech = frames.iter().any(|(f, p)| *p >= SPEECH_P && f * live.frame < end);
        // A stretch with no speech left (the silent rest of a cut) only clears its live text.
        let heard = if speech { Heard { ended, ..Heard::new(before, audio, length) } } else { Heard::default() };
        let preferred = self.preferred.lock().unwrap().clone();
        self.final_pass.submit(id, heard, start, lang, chosen.is_some(), preferred);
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
    fn next_block(&self, live: &mut Live) -> Option<Vec<f32>> {
        while live.buf.len() < BLOCK {
            let pcm = self.next_audio(live, true)?;
            live.buf.extend_from_slice(&pcm);
        }
        Some(live.buf.drain(..BLOCK).collect())
    }

    /// Audio as it comes (empty while there is none); None once stopped and drained, or in a hurry.
    fn next_audio(&self, live: &mut Live, fill: bool) -> Option<Vec<f32>> {
        if self.hurry.load(Ordering::SeqCst) {
            return None;
        }
        let next = self.queue.lock().unwrap().recv_timeout(Duration::from_millis(100));
        match next {
            Ok(pcm) => {
                self.queued.fetch_sub(pcm.len(), Ordering::SeqCst);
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

fn is_behind(waiting: usize, was: bool) -> bool {
    waiting >= if was { CAUGHT_UP } else { BEHIND }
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

/// A stretch as the final model hears it: with what was said around it.
#[derive(Default)]
struct Heard {
    pcm: Vec<f32>,
    /// the stretch itself in `pcm`; none: there is nothing to transcribe
    own: std::ops::Range<usize>,
    /// what a look has made of it already
    ended: Vec<Sentence>,
}

/// Where what was said last ended, and its last word: what follows a cut goes on from there,
/// with no word lost or said twice.
struct Said {
    to: i64,
    word: String,
}

impl Said {
    fn new(last: &Sentence) -> Said {
        Said { to: last.end, word: bare(last.text.split_whitespace().last().unwrap_or_default()) }
    }

    /// Where the rest begins in `words`, times from `base`, for a stretch that begins at `own`.
    fn rest(&self, words: &[(String, i64, i64)], base: i64, own: i64) -> i64 {
        let to = (self.to - base).clamp(0, own + SAMPLE_RATE as i64);
        let first = words.iter().find(|(_, a, b)| (a + b) / 2 >= to);
        // the model times a word a little differently each time
        let same = first.filter(|(word, a, _)| *a < to && bare(word) == self.word);
        // "Yeah. Yeah, let's": heard twice, the second one is new
        let twice = words.iter().rfind(|(_, a, b)| (a + b) / 2 < to).is_some_and(|(word, ..)| bare(word) == self.word);
        match same.filter(|_| !twice) {
            Some((_, a, b)) => (a + b) / 2 + 1,
            None => to,
        }
    }
}

fn bare(word: &str) -> String {
    word.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()
}

impl Heard {
    /// `length` of `audio`, the rest of which came after it, and `before` before it.
    fn new(before: &[f32], audio: &[f32], length: usize) -> Heard {
        let after = (length + (AFTER_S * SAMPLE_RATE as f64) as usize).min(audio.len());
        Heard { pcm: [before, &audio[..after]].concat(), own: before.len()..before.len() + length, ended: Vec::new() }
    }
}

struct Job {
    /// only to find where a sentence in it ends (FinalPass::look)
    look: bool,
    /// the user chose `lang`
    chosen: bool,
    id: u64,
    heard: Heard,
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
    /// samples waiting for it, those it is at not counted
    waiting: AtomicUsize,
    /// it is at a stretch
    busy: AtomicBool,
    looks: Mutex<Looks>,
    /// its last stretch came back with an error, or it has no model
    pub failing: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// The final model's looks at the stretch being spoken.
#[derive(Default)]
struct Looks {
    /// the model is loaded and times its words; and no look is under way before this
    from: Option<Instant>,
    /// one is under way
    running: bool,
    /// slow ones in a row
    slow: u32,
    /// a sentence's end it found: the stretch, how far into it, and what was said by then
    found: Option<(u64, i64, Vec<Sentence>)>,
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
            waiting: AtomicUsize::new(0),
            busy: AtomicBool::new(false),
            looks: Mutex::default(),
            failing: AtomicBool::new(false),
            thread: Mutex::new(None),
        })
    }

    fn start(self: &Arc<Self>, light: Option<Arc<light::Engine>>) {
        let rx = self.queue.lock().unwrap().take().expect("started once");
        let me = self.clone();
        let thread = std::thread::Builder::new().name("final-pass".into()).spawn(move || me.run(rx, light)).expect("final pass thread");
        *self.thread.lock().unwrap() = Some(thread);
    }

    /// With nothing `heard`, the stretch is just reported as done.
    fn submit(&self, id: u64, heard: Heard, start: i64, lang: Option<String>, chosen: bool, preferred: Vec<String>) {
        if let Some(tx) = self.jobs.lock().unwrap().as_ref() {
            self.waiting.fetch_add(heard.own.len(), Ordering::SeqCst);
            let _ = tx.send(Some(Job { look: false, chosen, id, heard, start, lang, preferred }));
        }
    }

    /// Look for a sentence's end in the stretch `id`, `audio` so far, if there is time for it
    /// now: with nothing waiting, and not again too soon. Asked for every block.
    fn look(&self, id: u64, start: i64, before: &[f32], audio: &[f32], lang: Option<String>) {
        if (audio.len() as f64) < (MIN_CUT_S + SAID_AFTER_S) * SAMPLE_RATE as f64
            || self.busy.load(Ordering::SeqCst)
            || self.waiting.load(Ordering::SeqCst) > 0
        {
            return;
        }
        let mut looks = self.looks.lock().unwrap();
        if looks.running || looks.from.is_none_or(|from| Instant::now() < from) {
            return;
        }
        if let Some(tx) = self.jobs.lock().unwrap().as_ref() {
            // not counted as waiting, nor the pass as busy: a look is no sign that it is behind
            looks.running = tx.send(Some(Job { look: true, chosen: lang.is_some(), id, heard: Heard::new(before, audio, audio.len()), start, lang, preferred: Vec::new() })).is_ok();
        }
    }

    /// How far into the stretch `id` a look found a sentence's end, and what was said by
    /// then; told once.
    fn sentence_end(&self, id: u64) -> Option<(i64, Vec<Sentence>)> {
        self.looks.lock().unwrap().found.take().filter(|found| found.0 == id).map(|found| (found.1, found.2))
    }

    /// One look, with the model a stretch has loaded by now.
    fn looked(&self, job: &Job, ready: Option<&mut (Model, Session)>, said: Option<&Said>) {
        let begun = Instant::now();
        // its failure costs nothing: the stretch itself will tell
        let found = ready.and_then(|(model, session)| hear(session, model, &job.heard, job.lang.as_deref(), &self.vocabulary, job.start, &[], said).ok());
        let mut looks = self.looks.lock().unwrap();
        looks.running = false;
        let (rest, slow) = look_rest(begun.elapsed(), looks.slow);
        looks.slow = slow;
        looks.from = Some(Instant::now() + rest);
        looks.found = found.and_then(|mut found| {
            let (at, n) = ended(&found, job.start, &job.heard.pcm[job.heard.own.clone()])?;
            found.truncate(n);
            Some((job.id, at, found))
        });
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

    /// Samples that wait for an earlier stretch. One given to an idle pass does not wait: it
    /// is taken a moment later, and is itself longer than BEHIND when cut from a monologue.
    fn behind_by(&self) -> usize {
        let waiting = self.waiting.load(Ordering::SeqCst);
        if self.busy.load(Ordering::SeqCst) { waiting } else { 0 }
    }

    fn run(&self, rx: Receiver<Option<Job>>, light: Option<Arc<light::Engine>>) {
        let load = self.model.lock().unwrap().take().expect("a model");
        let mut ready: Option<Option<(Model, Session)>> = None;
        let mut said: Option<Said> = None;
        while let Ok(Some(mut job)) = rx.recv() {
            if job.look {
                self.looked(&job, ready.as_mut().and_then(Option::as_mut), said.as_ref());
                continue;
            }
            self.busy.store(true, Ordering::SeqCst); // before it leaves the count: see behind_by()
            self.waiting.fetch_sub(job.heard.own.len(), Ordering::SeqCst);
            if !job.heard.own.is_empty() {
                let found = if let Some(engine) = &light {
                    Some(engine.transcribe(&job.heard.pcm, job.heard.own.clone(), job.start, job.lang.as_deref(), &job.preferred, &self.vocabulary))
                } else {
                    // loaded for the first stretch: what shows the live text goes before it
                    let ready = ready.get_or_insert_with(|| match load().and_then(|model| Ok((session(&model, Share::Final)?, model))) {
                        Ok((session, model)) => {
                            let timed = model.capabilities().is_ok_and(|c| times_words(&c));
                            self.looks.lock().unwrap().from = timed.then(Instant::now);
                            Some((model, session))
                        }
                        Err(e) => {
                            (self.on_error)(&format!("Final pass unavailable: {e}"));
                            self.failing.store(true, Ordering::SeqCst);
                            None
                        }
                    });
                    ready.as_mut().map(|(model, session)| {
                        let ended = std::mem::take(&mut job.heard.ended);
                        if job.chosen && !ended.is_empty() {
                            Ok(ended)
                        } else {
                            hear(session, model, &job.heard, job.lang.as_deref(), &self.vocabulary, job.start, &job.preferred, said.as_ref())
                                .map(|found| if found.is_empty() { ended } else { found })
                        }
                    })
                };
                if let Some(found) = found {
                    match found {
                        Ok(found) => {
                            said = found.last().map(Said::new).or(said);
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
            }
            (self.on_final)(job.id);
            // Only with nothing left: between two stretches of a backlog it is still behind.
            if self.waiting.load(Ordering::SeqCst) == 0 {
                self.busy.store(false, Ordering::SeqCst);
            }
        }
    }
}

/// How long to rest after a look that `took` this long, `slow` ones having come right
/// before it, and how many have now.
fn look_rest(took: Duration, slow: u32) -> (Duration, u32) {
    let (rest, most) = (took * LOOK_REST, LOOK_REST_MAX * (1 << slow.min(8)));
    (rest.clamp(LOOK_EVERY, most), if rest > LOOK_REST_MAX { slow + 1 } else { 0 })
}

/// The last sentence that enough was said after, if there is one: how far into `pcm`, which
/// starts at `start`, it ended, and how many of those `found` had by then.
fn ended(found: &[Sentence], start: i64, pcm: &[f32]) -> Option<(i64, usize)> {
    let sr = SAMPLE_RATE as f64;
    let latest = start + pcm.len() as i64 - (SAID_AFTER_S * sr) as i64;
    let (i, pair) = found.windows(2).enumerate().filter(|(_, w)| segmenter::finished(&w[0].text) && w[0].end <= latest).last()?;
    let (a, b) = (pair[0].end - start, pair[1].start - start);
    let at = quietest(pcm, a.min(b), a.max(b));
    (at as f64 >= MIN_CUT_S * sr).then_some((at, i + 1))
}

/// The middle of the quietest 20 ms from 80 ms (a frame of the model's) before `a` to 80 ms after `b`.
fn quietest(pcm: &[f32], a: i64, b: i64) -> i64 {
    const FRAME: i64 = SAMPLE_RATE as i64 * 8 / 100;
    const WINDOW: usize = SAMPLE_RATE / 50;
    let from = (a - FRAME).clamp(0, pcm.len() as i64) as usize;
    let to = (b + FRAME).clamp(from as i64, pcm.len() as i64) as usize;
    pcm[from..to]
        .chunks_exact(WINDOW)
        .map(crate::audio::rms)
        .enumerate()
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or((from + to) / 2, |(i, _)| from + i * WINDOW + WINDOW / 2) as i64
}

/// The model tells when each word was said.
fn times_words(caps: &Capabilities) -> bool {
    matches!(caps.max_timestamp_kind, TimestampKind::Word | TimestampKind::Token)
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
    let offline = Offline::new(model, lang, vocabulary, preferred)?;
    let mut out = Vec::new();
    for (at, piece) in offline.pieces(pcm) {
        let result = session.run(piece, &offline.options).map_err(err)?;
        out.extend(offline.sentences(session, piece, start + at as i64, result, 0..piece.len(), None)?);
    }
    Ok(out)
}

/// As `transcribe`, for the stretch in `heard`, which starts at `start`: what was said around
/// it helps the model, and is left out. After a cut it goes on from what was `said` last.
#[allow(clippy::too_many_arguments)]
fn hear(
    session: &mut Session,
    model: &Model,
    heard: &Heard,
    lang: Option<&str>,
    vocabulary: &[String],
    start: i64,
    preferred: &[String],
    said: Option<&Said>,
) -> Result<Vec<Sentence>, String> {
    let offline = Offline::new(model, lang, vocabulary, preferred)?;
    let own = heard.own.clone();
    if offline.options.timestamps == TimestampKind::None || heard.pcm.len() > offline.limit {
        return transcribe(session, model, &heard.pcm[own], lang, vocabulary, start, preferred);
    }
    let result = session.run(&heard.pcm, &offline.options).map_err(err)?;
    offline.sentences(session, &heard.pcm, start - own.start as i64, result, own.clone(), said.filter(|_| own.start > 0))
}

/// Several stretches at once, `(audio, start)`: on a graphics card one pass for all of
/// them. One that fails is an error of its own; the others are not lost with it.
pub fn transcribe_batch(
    session: &mut Session,
    model: &Model,
    stretches: &[(&[f32], i64)],
    lang: Option<&str>,
    vocabulary: &[String],
    preferred: &[String],
) -> Vec<Result<Vec<Sentence>, String>> {
    let offline = match Offline::new(model, lang, vocabulary, preferred) {
        Ok(offline) => offline,
        Err(e) => return stretches.iter().map(|_| Err(e.clone())).collect(),
    };
    // (stretch, start, audio) of each piece the model takes
    let pieces: Vec<(usize, i64, &[f32])> = stretches
        .iter()
        .enumerate()
        .flat_map(|(i, (pcm, start))| offline.pieces(pcm).map(move |(at, piece)| (i, start + at as i64, piece)))
        .collect();
    let audio: Vec<&[f32]> = pieces.iter().map(|p| p.2).collect();
    let results = match session.run_batch(&audio, &offline.options) {
        Ok(results) => results,
        Err(e) => return stretches.iter().map(|_| Err(err(&e))).collect(),
    };
    let mut out: Vec<Result<Vec<Sentence>, String>> = stretches.iter().map(|_| Ok(Vec::new())).collect();
    for ((i, start, piece), result) in pieces.into_iter().zip(results) {
        let found = result.map_err(err).and_then(|result| offline.sentences(session, piece, start, result, 0..piece.len(), None));
        match (&mut out[i], found) {
            (Ok(all), Ok(found)) => all.extend(found),
            (slot @ Ok(_), Err(e)) => *slot = Err(e),
            (Err(_), _) => {}
        }
    }
    out
}

/// How an offline model is asked, the same for each piece of a stretch.
struct Offline<'a> {
    options: RunOptions,
    languages: Vec<String>,
    /// Whisper: 30 s at most
    limit: usize,
    lang: Option<&'a str>,
    preferred: &'a [String],
    /// the preferred languages the model knows
    known: Vec<String>,
}

impl<'a> Offline<'a> {
    fn new(model: &Model, lang: Option<&'a str>, vocabulary: &[String], preferred: &'a [String]) -> Result<Self, String> {
        let caps = model.capabilities().map_err(err)?;
        let mut options = RunOptions { language: supported(lang, &caps.languages), ..Default::default() };
        if !vocabulary.is_empty() && model.supports(Feature::Vocabulary) {
            options.vocabulary = vocabulary.to_vec();
        }
        options.timestamps = if times_words(&caps) { TimestampKind::Word } else { TimestampKind::None };
        let limit = if caps.max_audio_ms > 0 { (caps.max_audio_ms as usize * 16).saturating_sub(SAMPLE_RATE) } else { usize::MAX };
        let known = preferred.iter().filter(|p| supported(Some(p), &caps.languages).is_some()).cloned().collect();
        Ok(Offline { options, languages: caps.languages, limit, lang, preferred, known })
    }

    /// `pcm` in pieces the model can take, each with where it starts in it.
    fn pieces<'p>(&self, pcm: &'p [f32]) -> impl Iterator<Item = (usize, &'p [f32])> + 'p {
        let (limit, step) = (self.limit, self.limit.max(SAMPLE_RATE));
        (0..pcm.len()).step_by(step).map(move |at| (at, &pcm[at..at.saturating_add(limit).min(pcm.len())]))
    }

    /// What the model heard in `piece`, which starts at `base`, as sentences: heard again
    /// in the nearest preferred language when it detected another. Only those `within` it.
    fn sentences(
        &self,
        session: &mut Session,
        piece: &[f32],
        base: i64,
        mut result: Transcript,
        within: std::ops::Range<usize>,
        said: Option<&Said>,
    ) -> Result<Vec<Sentence>, String> {
        let mut spoken = result.language.clone().filter(|l| !l.is_empty()).or_else(|| self.lang.map(str::to_string));
        if self.lang.is_none() && !self.known.is_empty() {
            if let Some(heard) = spoken.clone().filter(|s| !languages::allowed(Some(s), self.preferred)) {
                let near = languages::nearest(&heard, &self.known);
                let again = RunOptions { language: supported(Some(&near), &self.languages), ..self.options.clone() };
                result = session.run(piece, &again).map_err(err)?;
                spoken = Some(near);
            }
        }
        let words: Vec<(String, i64, i64)> = result.words.iter().map(|w| (w.text.clone(), w.t0_ms * 16, w.t1_ms * 16)).collect();
        if within.len() < piece.len() {
            let own = within.start as i64;
            let from = said.map_or(own, |said| said.rest(&words, base, own));
            let (text, words) = segmenter::within(&result.text, &words, from, within.end as i64);
            return Ok(segmenter::sentences(&text, &words, base, base + within.end as i64, spoken.as_deref()));
        }
        Ok(segmenter::sentences(&result.text, &words, base, base + piece.len() as i64, spoken.as_deref()))
    }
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
    fn each_session_has_its_share_of_the_processor() {
        let all = |backend, cores| [Share::Live, Share::Final, Share::Diar, Share::Alone].map(|s| threads_on(backend, cores, s));
        assert_eq!(all("cpu", 2), [1, 1, 2, 2]);
        assert_eq!(all("CPU", 4), [1, 2, 2, 4]);
        assert_eq!(all("cpu", 12), [4, 6, 2, 8]);
        assert_eq!(all("vulkan", 12), [2, 4, 2, 4]);
        assert_eq!(all("metal", 1), [1, 1, 1, 1]);
    }

    #[test]
    fn a_sentence_has_ended_once_more_was_said() {
        let sr = SAMPLE_RATE as i64;
        let said = |items: &[(&str, i64, i64)]| -> Vec<Sentence> {
            items.iter().map(|(t, a, b)| Sentence { text: t.to_string(), lang: None, start: a * sr / 10, end: b * sr / 10 }).collect()
        };
        let mut pcm = vec![0.1; 6 * SAMPLE_RATE];
        pcm[2 * SAMPLE_RATE..2 * SAMPLE_RATE + 800].fill(0.0); // the breath between the first two
        let cut = |items: &[(&str, i64, i64)]| ended(&said(items), 0, &pcm).map(|(at, _)| at * 100 / sr);
        let first = cut(&[("One.", 0, 20), ("Two", 20, 60)]).unwrap();
        assert!((200..=205).contains(&first), "in the breath: {first}");
        let last = cut(&[("One.", 0, 20), ("Two.", 20, 45), ("And", 52, 60)]).unwrap();
        assert!((442..=528).contains(&last), "after the second: {last}");
        assert_eq!(ended(&said(&[("One.", 0, 20), ("Two.", 20, 45), ("And", 52, 60)]), 0, &pcm).unwrap().1, 2);
        assert_eq!(cut(&[("One two", 0, 20), ("three.", 20, 60)]), None, "not finished");
        assert_eq!(cut(&[("One.", 0, 56), ("Two", 57, 60)]), None, "too little said after it");
        assert_eq!(cut(&[("One.", 0, 60)]), None, "the last one may go on");
        assert_eq!(cut(&[("One.", 0, 4), ("Two", 4, 60)]), None, "too short alone");
    }

    #[test]
    fn after_a_cut_no_word_is_lost_or_said_twice() {
        let words: Vec<(String, i64, i64)> =
            [("as", 100, 200), ("well,", 260, 500), ("apart", 500, 700)].map(|(w, a, b)| (w.to_string(), a, b)).to_vec();
        let said = |to, word: &str| Said::new(&Sentence { text: format!("setup {word}"), lang: None, start: 0, end: to });
        let left = |said: Said| segmenter::within("as well, apart", &words, said.rest(&words, 0, 300), 1000).0;
        assert_eq!(left(said(320, "well.")), "apart", "the same word, timed later");
        assert_eq!(left(said(320, "fine.")), "well, apart");
        assert_eq!(left(said(200, "as")), "well, apart", "missed before the cut");
        let words: Vec<(String, i64, i64)> =
            [("Yeah.", 100, 300), ("Yeah,", 310, 500), ("ship", 500, 700)].map(|(w, a, b)| (w.to_string(), a, b)).to_vec();
        let rest = said(320, "yeah.").rest(&words, 0, 300);
        assert_eq!(segmenter::within("Yeah. Yeah, ship", &words, rest, 1000).0, "Yeah, ship", "said twice indeed");
    }

    #[test]
    fn a_slow_computer_rests_from_looking() {
        let s = Duration::from_secs;
        assert_eq!(look_rest(Duration::from_millis(20), 3), (LOOK_EVERY, 0));
        assert_eq!(look_rest(s(3), 0), (s(4), 1), "it may be the cold start");
        assert_eq!(look_rest(s(3), 1), (s(8), 2));
        assert_eq!(look_rest(s(3), 5), (s(30), 6));
    }

    #[test]
    fn behind_until_it_has_caught_up() {
        assert!(!is_behind(BEHIND - 1, false));
        assert!(is_behind(BEHIND, false));
        assert!(is_behind(CAUGHT_UP, true));
        assert!(!is_behind(CAUGHT_UP - 1, true));
    }

    #[test]
    fn a_stretch_goes_to_the_model_in_pieces_it_can_take() {
        let offline = |limit| Offline { options: RunOptions::default(), languages: vec![], limit, lang: None, preferred: &[], known: vec![] };
        let pcm = vec![0.0; 70 * SAMPLE_RATE];
        let cut: Vec<(usize, usize)> = offline(30 * SAMPLE_RATE).pieces(&pcm).map(|(at, p)| (at / SAMPLE_RATE, p.len() / SAMPLE_RATE)).collect();
        assert_eq!(cut, [(0, 30), (30, 30), (60, 10)]);
        assert_eq!(offline(usize::MAX).pieces(&pcm).map(|(_, p)| p.len()).collect::<Vec<_>>(), [pcm.len()]);
        assert_eq!(offline(usize::MAX).pieces(&[]).count(), 0);
    }

    #[test]
    fn only_what_waits_behind_another_stretch_is_behind() {
        let (done_tx, done) = channel();
        let (go, wait) = channel::<()>();
        let wait = Mutex::new(wait);
        let pass = FinalPass::new(
            Box::new(|| Err("none".into())), // so that a stretch takes as long as on_final below
            vec![],
            Box::new(|_, _, _, _| {}),
            Box::new(move |id| {
                let _ = done_tx.send(id);
                let _ = wait.lock().unwrap().recv();
            }),
            Box::new(|_| {}),
        );
        let submit = |id| pass.submit(id, Heard::new(&[], &vec![0.0; 2 * BEHIND], 2 * BEHIND), 0, None, false, vec![]);
        let idle = || (0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            !pass.busy.load(Ordering::SeqCst)
        });
        submit(1);
        assert_eq!(pass.behind_by(), 0, "about to be taken");
        pass.start(None);
        assert_eq!(done.recv().unwrap(), 1);
        submit(2); // while it is at the first
        assert_eq!(pass.behind_by(), 2 * BEHIND);
        go.send(()).unwrap();
        assert_eq!(done.recv().unwrap(), 2);
        go.send(()).unwrap();
        assert!(idle(), "after its last stretch");
        pass.waiting.fetch_add(2 * BEHIND, Ordering::SeqCst); // the next one, not taken yet
        assert_eq!(pass.behind_by(), 0);
        pass.waiting.fetch_sub(2 * BEHIND, Ordering::SeqCst);
        pass.stop();
    }

    #[test]
    fn a_recognizer_that_never_ends_loses_no_audio() {
        let models = Arc::new(Models::new(catalog::DEFAULT_FINAL, "cpu", Box::new(|| {})));
        let (recorded, errors): (Arc<Mutex<Vec<f32>>>, Arc<Mutex<usize>>) = Default::default();
        let (r, e) = (recorded.clone(), errors.clone());
        let t = Transcriber::new(models, None, vec![], vec![], Callbacks {
            on_partial: Box::new(|_, _| {}),
            on_sentence: Box::new(|_, _, _, _| {}),
            on_final: Box::new(|_| {}),
            on_audio: Box::new(move |pcm| r.lock().unwrap().extend_from_slice(pcm)),
            on_error: Box::new(move |_| *e.lock().unwrap() += 1),
        });
        let (_stuck, done) = channel(); // a live thread whose model still loads
        *t.done.lock().unwrap() = Some(done);
        let pcm: Vec<f32> = (0..BEHIND + 100).map(|i| i as f32).collect();
        for chunk in pcm.chunks(800) {
            t.feed(chunk);
        }
        assert!(t.behind());
        t.stop_within(Duration::from_millis(10), Duration::from_millis(10));
        assert_eq!(*recorded.lock().unwrap(), pcm);
        assert_eq!(*errors.lock().unwrap(), 1);
        assert!(!t.behind());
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


