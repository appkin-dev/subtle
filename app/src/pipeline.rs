//! One live session: audio source -> streaming ASR -> translation, speakers, recording.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::asr::{Callbacks, Models, Role, Transcriber, PREROLL_S, SAMPLE_RATE, SPEECH_LEVEL};
use crate::audio::{OnPcm, Source};
use crate::cleanup::clean;
use crate::diarize::Diarizer;
use crate::draft::{other_script, Drafts};
use crate::languages;
use crate::record::Recorder;
use crate::rules::{self, Rule};
use crate::segmenter::{Done, Joiner};
use crate::translate::Translator;

/// Sentence ids stay unique across sessions: the window keeps earlier sessions'
/// lines, and a translation or speaker label must land on its own sentence.
static IDS: AtomicI64 = AtomicI64::new(1);

pub fn next_id() -> i64 {
    IDS.fetch_add(1, Ordering::SeqCst)
}

/// An unfinished sentence takes on what follows this soon.
pub const JOIN_PAUSE: i64 = 3 * SAMPLE_RATE as i64 / 2;
/// The others said this many: it is a call, not a notification or a video's ad.
const CALL_SENTENCES: usize = 10;
/// Its live text's key in "partial" events (stretches start at 1).
const HELD: u64 = 0;

/// Track energy is kept per 100 ms.
const BIN: usize = SAMPLE_RATE / 10;
/// A sentence is yours when your mic carried 10x (+10 dB) the meeting's energy over
/// it, and more than hiss. Both tracks are levelled to the same speech level, so the
/// call's echo in your mic (speakers, no headset) comes out about as loud as the call
/// itself; your voice over a quiet call is 20 dB and more above it.
const ME_OVER_THEM: f64 = 10.0;
/// mean square: -46 dBFS
const ME_FLOOR: f64 = (SPEECH_LEVEL as f64 / 10.0) * (SPEECH_LEVEL as f64 / 10.0);

/// What a session reports, from worker threads.
#[derive(Debug, Clone)]
pub enum Event {
    /// live text of the stretch being spoken
    Partial(u64, String),
    /// its final sentences are out; drop the live text
    Final(u64),
    /// the translation so far of what is being said; "" when there is none any more
    Draft(String),
    /// `draft`: its translation so far, until the real one comes
    Sentence { id: i64, text: String, lang: Option<String>, draft: Option<String> },
    /// text None when skipped or failed
    Translation { id: i64, text: Option<String>, error: Option<String> },
    /// "me" for your mic, else 1, 2, ... in order of appearance in the meeting's audio
    Speaker { id: i64, who: Value },
    /// recognition fell behind (LiveSession.asr.behind()), or has caught up
    Behind(bool),
    Error(String),
}

/// Energy of the meeting's audio and of your mic per 100 ms since the session
/// began, at the recognizer's positions: tells your sentences from theirs.
#[derive(Default)]
pub struct Tracks {
    inner: Mutex<(Vec<f64>, Vec<f64>, usize)>,
}

impl Tracks {
    pub fn add(&self, meeting: &[f32], mic: &[f32]) {
        let mut inner = self.inner.lock().unwrap();
        let (bins_meeting, bins_mic, pos) = &mut *inner;
        let mut at = 0;
        while at < mic.len() {
            if *pos % BIN == 0 {
                bins_meeting.push(0.0);
                bins_mic.push(0.0);
            }
            let n = (BIN - *pos % BIN).min(mic.len() - at);
            let energy = |pcm: &[f32]| pcm.iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>();
            *bins_meeting.last_mut().expect("bin") += energy(meeting.get(at..at + n).unwrap_or(&[]));
            *bins_mic.last_mut().expect("bin") += energy(&mic[at..at + n]);
            at += n;
            *pos += n;
        }
    }

    /// Was [start, end) said into your mic?
    pub fn mine(&self, start: i64, end: i64) -> bool {
        let inner = self.inner.lock().unwrap();
        let (meeting, mic, _) = &*inner;
        let a = (start.max(0) as usize / BIN).min(mic.len());
        let b = ((end.max(0) as usize).div_ceil(BIN)).min(mic.len()).max(a);
        let them: f64 = meeting[a..b].iter().sum();
        let me: f64 = mic[a..b].iter().sum();
        me > (ME_OVER_THEM * them).max(ME_FLOOR * (b - a) as f64 * BIN as f64)
    }
}

pub type MakeSource = Box<dyn FnOnce(OnPcm) -> Result<Box<dyn Source>, String> + Send>;

pub struct LiveSession {
    translator_ready: Arc<dyn Fn() + Send + Sync>,
    pub recorder: Option<Arc<Recorder>>,
    replacements: Box<dyn Fn() -> Vec<Rule> + Send + Sync>,
    vocabulary: Vec<String>,
    on_event: Arc<dyn Fn(Event) + Send + Sync>,
    pub target: Option<String>,
    pub translator: Mutex<Option<Arc<Translator>>>,
    joiner: Mutex<Joiner>,
    drafts: Arc<Mutex<Drafts>>,
    /// how often they may be made; None: not at all
    draft_pace: Box<dyn Fn() -> Option<Duration> + Send + Sync>,
    /// the last line's text and language
    last: Mutex<(String, Option<String>)>,
    closed: (Mutex<bool>, Condvar),
    /// when the others last spoke
    others_at: Mutex<Instant>,
    /// sentences the others said
    others_said: AtomicUsize,
    diarizer: Arc<Diarizer>,
    pub asr: Arc<Transcriber>,
    source: OnceLock<Box<dyn Source>>,
    tracks: OnceLock<Option<Arc<Tracks>>>,
    saving_failed: AtomicBool,
}

impl LiveSession {
    /// `on_event` gets everything a meeting reports. With a `recorder`, the session's audio
    /// and transcript are saved too. `replacements()` gives the corrections (rules.rs) for each
    /// final sentence: asked every time, so one added mid-meeting applies at once. The models
    /// load on the session's threads as they need them; `translator_ready()` returns once the
    /// language model is up, and translations wait for it.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        models: Arc<Models>,
        make_source: MakeSource,
        language: Option<String>,
        target: Option<String>,
        on_event: Arc<dyn Fn(Event) + Send + Sync>,
        recorder: Option<Arc<Recorder>>,
        vocabulary: Vec<String>,
        replacements: Box<dyn Fn() -> Vec<Rule> + Send + Sync>,
        translator_ready: Arc<dyn Fn() + Send + Sync>,
        preferred: Vec<String>,
        draft_pace: Box<dyn Fn() -> Option<Duration> + Send + Sync>,
    ) -> Result<Arc<LiveSession>, String> {
        // With a recorder, every event is saved first: a translation of a line corrected
        // since is out of date, and neither saved nor shown.
        let on_event: Arc<dyn Fn(Event) + Send + Sync> = match recorder.clone() {
            None => on_event,
            Some(recorder) => Arc::new(move |event: Event| {
                let saved = match &event {
                    Event::Translation { id, text, .. } => recorder.translation(*id, text.as_deref()),
                    Event::Speaker { id, who } => {
                        recorder.speaker(*id, &crate::store::speaker_text(who).unwrap_or_default()).map(|_| true)
                    }
                    _ => Ok(true),
                };
                match saved {
                    Ok(true) => on_event(event),
                    Ok(false) => {}
                    Err(e) => {
                        on_event(Event::Error(format!("Not saved to History: {e}")));
                        on_event(event);
                    }
                }
            }),
        };
        let session = Arc::new_cyclic(|weak: &Weak<LiveSession>| {
            let models_for_diar = models.clone();
            let speaker_event = on_event.clone();
            let error_event = on_event.clone();
            let (w1, w2, w3, w4, w5) = (weak.clone(), weak.clone(), weak.clone(), weak.clone(), weak.clone());
            let diarizer = Diarizer::new(
                Box::new(move || models_for_diar.get(Role::Diar)),
                Box::new(move |id, n| speaker_event(Event::Speaker { id, who: json!(n) })),
                Box::new(move |message| error_event(Event::Error(message.to_string()))),
                Box::new(move || w4.upgrade().is_some_and(|s| s.asr.behind())),
            );
            let error_event = on_event.clone();
            let asr = Transcriber::new(
                models,
                language,
                vocabulary.clone(),
                preferred,
                Callbacks {
                    on_partial: Box::new(move |stretch, text| {
                        if let Some(s) = w1.upgrade() {
                            s.partial(stretch, text);
                        }
                    }),
                    on_sentence: Box::new(move |text, lang, start, end| {
                        if let Some(s) = w2.upgrade() {
                            s.sentence(text, lang, start, end);
                        }
                    }),
                    on_final: Box::new(move |stretch| {
                        if let Some(s) = w5.upgrade() {
                            s.live(stretch, None);
                        }
                    }),
                    on_audio: Box::new(move |pcm| {
                        if let Some(s) = w3.upgrade() {
                            s.audio(pcm);
                        }
                    }),
                    on_error: Box::new(move |message| error_event(Event::Error(message.to_string()))),
                },
            );
            LiveSession {
                translator_ready,
                recorder,
                replacements,
                vocabulary,
                on_event,
                target,
                translator: Mutex::new(None),
                joiner: Mutex::new(Joiner::new(JOIN_PAUSE)),
                drafts: Arc::default(),
                draft_pace,
                last: Mutex::default(),
                closed: (Mutex::new(false), Condvar::new()),
                others_at: Mutex::new(Instant::now()),
                others_said: AtomicUsize::new(0),
                diarizer,
                asr,
                source: OnceLock::new(),
                tracks: OnceLock::new(),
                saving_failed: AtomicBool::new(false),
            }
        });
        let asr = session.asr.clone();
        let source = make_source(Arc::new(move |pcm: &[f32]| asr.feed(pcm)))?;
        // With your mic the mixer hands over both tracks: the diarizer hears only the
        // meeting, and each sentence is first checked for being yours.
        let weak = Arc::downgrade(&session);
        let tracks = if source.set_on_tracks(Box::new(move |meeting, mic| {
            if let Some(s) = weak.upgrade() {
                s.on_tracks(meeting, mic);
            }
        })) {
            session.asr.fill_gaps.store(false, Ordering::SeqCst); // the mic keeps time; the tracks are on its positions
            Some(Arc::new(Tracks::default()))
        } else {
            None
        };
        let _ = session.tracks.set(tracks);
        let _ = session.source.set(source);
        Ok(session)
    }

    fn tracks(&self) -> Option<&Arc<Tracks>> {
        self.tracks.get().and_then(Option::as_ref)
    }

    fn on_tracks(&self, meeting: &[f32], mic: &[f32]) {
        if let Some(tracks) = self.tracks() {
            tracks.add(meeting, mic);
        }
        self.diarizer.feed(meeting);
    }

    fn audio(&self, pcm: &[f32]) {
        if self.tracks().is_none() {
            self.diarizer.feed(pcm); // no mic: all of it is the meeting
        }
        if let Some(recorder) = &self.recorder {
            if let Err(e) = recorder.audio(pcm) {
                if !self.saving_failed.swap(true, Ordering::SeqCst) {
                    (self.on_event)(Event::Error(format!("Not saved to History: audio.wav: {e}")));
                }
            }
        }
    }

    fn partial(&self, stretch: u64, text: &str) {
        let language = self.asr.language.lock().unwrap().clone();
        let preferred = self.asr.preferred.lock().unwrap().clone();
        let spoken = languages::spoken(language.as_deref(), &preferred);
        self.live(stretch, Some(clean(text, spoken.as_deref())));
        self.draft();
    }

    /// Translate what is being said as it grows. Not as it becomes a line: the live text
    /// has it twice for a moment then.
    fn draft(&self) {
        let translator = self.translator.lock().unwrap().clone();
        let Some(translator) = translator else { return };
        let target = languages::base(self.target.as_deref());
        let chosen = self.asr.language.lock().unwrap().clone();
        let mut drafts = self.drafts.lock().unwrap();
        let lang = if chosen.is_some() {
            chosen
        } else {
            // the last line's, unless this is plainly another
            let (line, lang) = self.last.lock().unwrap().clone();
            lang.filter(|_| !other_script(&line, &drafts.text()))
        };
        if lang.is_some() && languages::base(lang.as_deref()) == target {
            return; // it needs none
        }
        if let Some(text) = drafts.due(Instant::now(), &self.draft_pace) {
            translator.draft(&text, lang.as_deref());
        }
    }

    /// The live text of a stretch changed, or (None) is gone.
    fn live(&self, stretch: u64, text: Option<String>) {
        let mut drafts = self.drafts.lock().unwrap();
        drafts.say(stretch, text.as_deref().unwrap_or_default());
        let silent = drafts.clear_if_silent();
        (self.on_event)(text.map_or(Event::Final(stretch), |text| Event::Partial(stretch, text)));
        if silent {
            (self.on_event)(Event::Draft(String::new()));
        }
    }

    fn sentence(&self, text: &str, lang: Option<&str>, start: i64, end: i64) {
        let text = clean(text, lang);
        if text.is_empty() {
            return; // it was only "uh"
        }
        let text = rules::apply(&text, &(self.replacements)());
        let side = self.tracks().map(|t| t.mine(start, end)); // never join you to them...
        let voice = |a, b| if side == Some(true) { None } else { self.diarizer.voice(a, b) }; // ...nor them to each other
        let (done, waiting) = {
            let mut joiner = self.joiner.lock().unwrap();
            let done = joiner.add(&text, lang, start, end, side, &voice);
            (done, joiner.waiting())
        };
        self.out(done, waiting);
    }

    fn out(&self, done: Vec<Done>, waiting: Option<String>) {
        let any = !done.is_empty();
        for (text, lang, start, end) in done {
            self.emit(&text, lang.as_deref(), start, end);
        }
        if let Some(waiting) = waiting {
            self.live(HELD, Some(waiting)); // shown as live text until the rest of it comes
        } else if any {
            self.live(HELD, None);
        }
    }

    /// A sentence left open goes out alone once nothing can follow it any more: the
    /// audio heard is past the pause, and no stretch that began within it is still
    /// being spoken or recognized. By the audio's clock: live text comes a second and
    /// more after the voice, so waiting for it by the wall's cut sentences in two.
    /// And, as it looks four times a second anyway, whether recognition keeps up.
    fn settle(&self) {
        let mut behind = false;
        loop {
            {
                let closed = self.closed.0.lock().unwrap();
                let (closed, _) = self.closed.1.wait_timeout_while(closed, Duration::from_millis(250), |c| !*c).unwrap();
                if *closed {
                    return;
                }
            }
            if self.asr.behind() != behind {
                behind = !behind;
                (self.on_event)(Event::Behind(behind));
            }
            let done = {
                let mut joiner = self.joiner.lock().unwrap();
                match joiner.held_end() {
                    Some(end) if !self.may_go_on(end) => joiner.flush(),
                    _ => continue,
                }
            };
            self.out(done, None);
        }
    }

    /// Can what is said next still join a sentence that ended at `end`?
    fn may_go_on(&self, end: i64) -> bool {
        let by = end + JOIN_PAUSE;
        self.asr.pos.load(Ordering::SeqCst) < by + (PREROLL_S * SAMPLE_RATE as f64) as i64
            || self.asr.undone.lock().unwrap().values().any(|start| *start <= by)
    }

    fn emit(&self, text: &str, lang: Option<&str>, start: i64, end: i64) {
        let id = next_id();
        if let Some(recorder) = &self.recorder {
            if let Err(e) = recorder.sentence(id, text, lang, start, end) {
                (self.on_event)(Event::Error(format!("Not saved to History: {e}")));
            }
        }
        *self.last.lock().unwrap() = (text.to_string(), lang.map(str::to_string));
        {
            let mut drafts = self.drafts.lock().unwrap(); // held: a draft that comes now is of what follows
            let draft = drafts.take(text);
            (self.on_event)(Event::Sentence { id, text: text.to_string(), lang: lang.map(str::to_string), draft });
            (self.on_event)(Event::Draft(String::new()));
        }
        if self.tracks().is_some_and(|t| t.mine(start, end)) {
            (self.on_event)(Event::Speaker { id, who: json!("me") });
        } else {
            self.others_said.fetch_add(1, Ordering::SeqCst);
            *self.others_at.lock().unwrap() = Instant::now();
            self.diarizer.add(id, start, end);
        }
        let translator = self.translator.lock().unwrap().clone();
        if let Some(translator) = translator {
            // the UI may switch translation off meanwhile
            translator.submit(id, text, lang);
        }
    }

    /// When the others were last heard to speak. None if this is no call (you alone,
    /// or a room your mic hears), or no text comes to tell by.
    pub fn others_last(&self) -> Option<Instant> {
        if self.others_said.load(Ordering::SeqCst) < CALL_SENTENCES
            || self.asr.failed.load(Ordering::SeqCst)
            || self.asr.final_pass.failing.load(Ordering::SeqCst)
        {
            return None;
        }
        Some(*self.others_at.lock().unwrap())
    }

    /// The user says the call goes on: as if the others had just spoken.
    pub fn others_here(&self) {
        *self.others_at.lock().unwrap() = Instant::now();
    }

    pub fn start(self: &Arc<Self>) -> Result<(), String> {
        let source = self.source.get().expect("a source");
        if let Err(e) = source.start() {
            source.stop(); // first: if the device fails, no thread is left running
            return Err(e);
        }
        self.translate();
        self.diarizer.start();
        self.asr.start();
        let me = self.clone();
        std::thread::Builder::new().name("joiner".into()).spawn(move || me.settle()).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Translate the sentences from now on, if there is a target and no translator: at
    /// the start, or after one was dropped (its language model failed) when another can
    /// answer. Whether it does now.
    pub fn translate(&self) -> bool {
        let mut translator = self.translator.lock().unwrap();
        if let (Some(target), None) = (&self.target, translator.as_ref()) {
            let (on_event, on_draft, drafts) = (self.on_event.clone(), self.on_event.clone(), self.drafts.clone());
            *translator = Some(Translator::new(
                target,
                Box::new(move |id, text, error| on_event(Event::Translation { id, text, error })),
                Some(Box::new(move |source, text| {
                    let mut drafts = drafts.lock().unwrap();
                    if drafts.came(source, text) {
                        on_draft(Event::Draft(text.to_string()));
                    }
                })),
                self.vocabulary.clone(),
                self.translator_ready.clone(),
                false,
            ));
        }
        translator.is_some()
    }

    pub fn stop(&self) {
        if let Some(source) = self.source.get() {
            source.stop();
        }
        self.asr.stop(); // the last stretch goes through the final pass; its sentences still get translated
        *self.closed.0.lock().unwrap() = true;
        self.closed.1.notify_all();
        let done = self.joiner.lock().unwrap().flush();
        self.out(done, None);
        self.diarizer.stop(); // the rest of them are labelled
        let translator = self.translator.lock().unwrap().clone();
        if let Some(translator) = translator {
            translator.close();
            translator.join(Duration::from_secs(30));
        }
        if let Some(recorder) = &self.recorder {
            recorder.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn your_mic_tells_your_sentences() {
        let tracks = Tracks::default();
        let quiet = vec![0.001f32; SAMPLE_RATE];
        let loud = vec![0.05f32; SAMPLE_RATE];
        tracks.add(&quiet, &loud); // second 0: you
        tracks.add(&loud, &loud); // second 1: them, echoed in your mic
        assert!(tracks.mine(0, SAMPLE_RATE as i64));
        assert!(!tracks.mine(SAMPLE_RATE as i64, 2 * SAMPLE_RATE as i64));
        let silent = Tracks::default();
        silent.add(&vec![0.0; SAMPLE_RATE], &vec![0.0001; SAMPLE_RATE]); // hiss is not speech
        assert!(!silent.mine(0, SAMPLE_RATE as i64));
    }
}
