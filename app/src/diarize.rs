//! Who said each sentence: Nemotron-3-Diarization over the meeting's audio as it comes.
//!
//! The model keeps every voice it has heard in a cache of its own, so a speaker has one
//! number for the whole meeting, and what it has said about a moment it never changes: a
//! sentence is labelled once, as soon as the model is past its end.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use transcribe_cpp::{
    DiarizeExtension, DiarizeOptions, DiarizeSession, DiarizeSessionOptions, DiarizeUpdate, Model, Nemotron3DiarDiarizeOptions,
    Nemotron3DiarPreset,
};

use crate::asr::{threads, Share, SAMPLE_RATE};

const SR: i64 = SAMPLE_RATE as i64;
/// pause between two helpings of audio
const STEP: Duration = Duration::from_millis(500);
/// audio the model gets in one call: a stop does not wait longer than one takes
const PIECE: usize = 10 * SAMPLE_RATE;
/// audio kept for the model until there is a sentence to label
const KEEP: usize = 120 * SAMPLE_RATE;
/// recognition that does not keep up goes first, but no longer than this
const MAX_WAIT: Duration = Duration::from_secs(60);
/// With a sentence waiting and no audio for two STEPs (nothing plays, and no mic keeps time)
/// the model gets silence in pieces of this, or it would not come past the sentence...
const QUIET: usize = 5 * SAMPLE_RATE;
/// ...at most this many: more than it is ever behind the voice.
const QUIETS: usize = 8;
/// a sentence the model hears nobody in ("Mm.") is of who speaks this near it
const NEAR: i64 = SR;
/// this much speech tells whose it is
const CLEAR: i64 = SR / 2;

/// (start, end, speaker) in samples; speakers as the model numbers them
pub type Turn = (i64, i64, i64);
pub type ModelFn = Box<dyn Fn() -> Result<Model, String> + Send + Sync>;

/// Speaker -> number given out, in order of first sentences: blips the model hears as
/// voices say nothing, and must not use numbers up.
#[derive(Default)]
pub struct Numbers(HashMap<i64, i64>);

impl Numbers {
    pub fn of(&mut self, speaker: i64) -> i64 {
        let next = self.0.len() as i64 + 1;
        *self.0.entry(speaker).or_insert(next)
    }
}

#[derive(Default)]
struct Fed {
    /// not given to the model yet
    fresh: Vec<f32>,
    /// samples dropped before the model's first
    skipped: i64,
    /// the model has begun: nothing is dropped from now on
    begun: bool,
    /// it failed: nothing is kept
    ended: bool,
    /// id -> (start, end), until labelled
    sentences: BTreeMap<i64, (i64, i64)>,
    turns: Vec<Turn>,
}

/// Feed it the audio to diarize (the meeting's, without your mic) on the recognizer's
/// timeline; `add` sentences by their sample span on that same timeline; it calls
/// `on_speaker(sentence_id, number)` once for each, with speakers numbered 1, 2, ... by
/// first sentence. One nobody is heard in gets no call.
pub struct Diarizer {
    model: ModelFn,
    on_speaker: Box<dyn Fn(i64, i64) + Send + Sync>,
    on_error: Box<dyn Fn(&str) + Send + Sync>,
    /// recognition does not keep up: the audio waits here for it
    behind: Box<dyn Fn() -> bool + Send + Sync>,
    fed: Mutex<Fed>,
    stopping: (Mutex<bool>, Condvar),
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn options(preset: Nemotron3DiarPreset) -> DiarizeOptions {
    let mut options = DiarizeOptions::default();
    options.family = Some(DiarizeExtension::Nemotron3Diar(Nemotron3DiarDiarizeOptions { preset: Some(preset) }));
    options
}

/// On a graphics card a label comes a second after the voice. On the processor that takes
/// two threads all their time (measured: 0.9 s of work a second), and 30 s behind the voice
/// a twentieth of it: so there, and on a graphics card that is as slow.
fn live_preset(session: &mut DiarizeSession, backend: &str) -> Result<Nemotron3DiarPreset, String> {
    if backend.to_lowercase().starts_with("cpu") {
        return Ok(Nemotron3DiarPreset::VeryHighLatency);
    }
    let mut stream = session.stream(&options(Nemotron3DiarPreset::LowLatency)).map_err(|e| e.to_string())?;
    let mut took = Vec::new();
    for _ in 0..5 {
        let begun = Instant::now();
        stream.feed(&[0.0; SAMPLE_RATE]).map_err(|e| e.to_string())?;
        took.push(begun.elapsed());
    }
    Ok(if keeps_up(took) { Nemotron3DiarPreset::LowLatency } else { Nemotron3DiarPreset::VeryHighLatency })
}

/// Seconds of audio that `took` this long each leave time for recognition. By the middle
/// one: the first on a cold graphics card take far longer.
fn keeps_up(mut took: Vec<Duration>) -> bool {
    took.sort();
    took[took.len() / 2] < Duration::from_millis(500)
}

/// Where in the audio the model's `t` is, with the silence `added`: (from, length), in its time.
fn heard_at(t: i64, added: &[(i64, i64)]) -> i64 {
    t - added.iter().map(|(from, length)| (t - from).clamp(0, *length)).sum::<i64>()
}

fn session(model: &Model, share: Share) -> Result<DiarizeSession, String> {
    let mut options = DiarizeSessionOptions::default();
    options.n_threads = threads(model, share);
    model.diarize_session_with(&options).map_err(|e| e.to_string())
}

/// What the model has said so far, by start; `at`: its time on the timeline.
fn turns(update: &DiarizeUpdate, at: &dyn Fn(i64) -> i64) -> Vec<Turn> {
    let mut turns: Vec<Turn> = update.segments.iter().map(|s| (at(s.t0_ms * 16), at(s.t1_ms * 16), s.speaker_id as i64)).collect();
    turns.sort();
    turns
}

/// The turns of a whole recording. `progress`: how much of it is done, 0 to 1.
pub fn recording(model: &Model, pcm: &[f32], progress: &dyn Fn(f64)) -> Result<Vec<Turn>, String> {
    let mut session = session(model, Share::Alone)?;
    let mut stream = session.stream(&options(Nemotron3DiarPreset::VeryHighLatency)).map_err(|e| e.to_string())?;
    let pieces = pcm.len().div_ceil(6 * PIECE);
    for (i, piece) in pcm.chunks(6 * PIECE).enumerate() {
        stream.feed(piece).map_err(|e| e.to_string())?;
        progress((i + 1) as f64 / pieces as f64);
    }
    Ok(turns(&stream.flush().map_err(|e| e.to_string())?, &|t| t))
}

impl Diarizer {
    pub fn new(
        model: ModelFn,
        on_speaker: Box<dyn Fn(i64, i64) + Send + Sync>,
        on_error: Box<dyn Fn(&str) + Send + Sync>,
        behind: Box<dyn Fn() -> bool + Send + Sync>,
    ) -> Arc<Diarizer> {
        Arc::new(Diarizer {
            model,
            on_speaker,
            on_error,
            behind,
            fed: Mutex::default(),
            stopping: (Mutex::new(false), Condvar::new()),
            thread: Mutex::new(None),
        })
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        let thread = std::thread::Builder::new().name("diarizer".into()).spawn(move || me.run()).expect("diarizer thread");
        *self.thread.lock().unwrap() = Some(thread);
    }

    /// Called from the audio thread many times a second: it only appends.
    pub fn feed(&self, pcm: &[f32]) {
        let mut fed = self.fed.lock().unwrap();
        if fed.ended {
            return;
        }
        fed.fresh.extend_from_slice(pcm);
        if !fed.begun && fed.fresh.len() > 2 * KEEP {
            let excess = fed.fresh.len() - KEEP;
            fed.fresh.drain(..excess);
            fed.skipped += excess as i64;
        }
    }

    pub fn add(&self, sentence_id: i64, start: i64, end: i64) {
        let mut fed = self.fed.lock().unwrap();
        if !fed.ended {
            fed.sentences.insert(sentence_id, (start, end));
        }
    }

    /// Whose voice [start, end) is, if the model has heard enough of it to be sure.
    pub fn voice(&self, start: i64, end: i64) -> Option<i64> {
        voice(&self.fed.lock().unwrap().turns, start, end)
    }

    pub fn stop(&self) {
        *self.stopping.0.lock().unwrap() = true;
        self.stopping.1.notify_all();
        let thread = self.thread.lock().unwrap().take();
        if let Some(thread) = thread {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !thread.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }

    fn run(&self) {
        if let Err(e) = self.follow() {
            {
                let mut fed = self.fed.lock().unwrap();
                *fed = Fed { ended: true, turns: std::mem::take(&mut fed.turns), ..Default::default() };
            }
            (self.on_error)(&format!("diarization: {e}"));
        }
    }

    /// Wait for STEP, or the stop: whether it came.
    fn rest(&self) -> bool {
        let guard = self.stopping.0.lock().unwrap();
        *self.stopping.1.wait_timeout_while(guard, STEP, |s| !*s).unwrap().0
    }

    fn follow(&self) -> Result<(), String> {
        // The model loads once there is something to label: the recognizer's go first.
        while self.fed.lock().unwrap().sentences.is_empty() {
            if self.rest() && self.fed.lock().unwrap().sentences.is_empty() {
                return Ok(());
            }
        }
        let model = (self.model)()?;
        let mut session = session(&model, Share::Diar)?;
        let preset = live_preset(&mut session, &model.backend())?;
        let mut stream = session.stream(&options(preset)).map_err(|e| e.to_string())?;
        let skipped = {
            let mut fed = self.fed.lock().unwrap();
            fed.begun = true;
            fed.skipped
        };
        let mut numbers = Numbers::default();
        let mut last = Instant::now();
        // what the model got, where the audio in it ends, and the silence of ours in it
        let (mut given, mut real, mut added) = (0, 0, Vec::new());
        // rounds without audio, and the pieces of silence given in them
        let (mut empty, mut quiets) = (0, 0);
        // how far the model is
        let mut heard = 0;
        loop {
            let stop = self.rest();
            if !stop && (self.behind)() && last.elapsed() < MAX_WAIT {
                continue;
            }
            last = Instant::now();
            let fresh = std::mem::take(&mut self.fed.lock().unwrap().fresh);
            for piece in fresh.chunks(PIECE) {
                let update = stream.feed(piece).map_err(|e| e.to_string())?;
                given += piece.len() as i64;
                let at = |t| skipped + heard_at(t, &added);
                heard = at(update.processed_ms * 16);
                self.label(turns(&update, &at), heard, &mut numbers);
            }
            if stop {
                let update = stream.flush().map_err(|e| e.to_string())?;
                // the last word's time can round past the audio's end: all that is left is labelled
                self.label(turns(&update, &|t| skipped + heard_at(t, &added)), i64::MAX, &mut numbers);
                return Ok(());
            }
            if !fresh.is_empty() {
                (real, empty, quiets) = (given, 0, 0);
                continue;
            }
            empty += 1;
            if empty < 2 {
                continue;
            }
            // a sentence can also come once the model is past it: the final pass was slow
            let known = self.fed.lock().unwrap().turns.clone();
            self.label(known, heard, &mut numbers);
            while quiets < QUIETS && !self.fed.lock().unwrap().sentences.is_empty() {
                quiets += 1;
                let update = stream.feed(&[0.0; QUIET]).map_err(|e| e.to_string())?;
                added.push((given, QUIET as i64));
                given += QUIET as i64;
                let (at, done) = (|t| skipped + heard_at(t, &added), update.processed_ms * 16);
                // past all there is: nothing more comes near the last sentence
                heard = if done >= real + NEAR { i64::MAX } else { at(done) };
                self.label(turns(&update, &at), heard, &mut numbers);
            }
        }
    }

    /// Label the sentences that ended by `heard`: one nobody is heard in once who speaks
    /// right after it is known too.
    fn label(&self, turns: Vec<Turn>, heard: i64, numbers: &mut Numbers) {
        let mut fed = self.fed.lock().unwrap();
        fed.turns = turns;
        let known = |a: i64, b: i64| b <= heard && (b + NEAR <= heard || !talk(&fed.turns, a, b).is_empty());
        let ready: Vec<(i64, (i64, i64))> = fed.sentences.iter().filter(|(_, s)| known(s.0, s.1)).map(|(id, s)| (*id, *s)).collect();
        let mut said = Vec::new();
        for (id, (start, end)) in ready {
            fed.sentences.remove(&id);
            if let Some(speaker) = speaker(&fed.turns, start, end) {
                said.push((id, numbers.of(speaker)));
            }
        }
        drop(fed);
        for (id, number) in said {
            (self.on_speaker)(id, number);
        }
    }
}

/// How long each speaks within [a, b), in order of appearance.
fn talk(turns: &[Turn], a: i64, b: i64) -> Vec<(i64, i64)> {
    let mut talk: Vec<(i64, i64)> = Vec::new();
    for (t0, t1, speaker) in turns {
        let overlap = b.min(*t1) - a.max(*t0);
        if overlap > 0 {
            match talk.iter_mut().find(|(s, _)| s == speaker) {
                Some(entry) => entry.1 += overlap,
                None => talk.push((*speaker, overlap)),
            }
        }
    }
    talk
}

/// The one speaking most within [a, b), the first of equals.
fn most(talk: &[(i64, i64)]) -> Option<(i64, i64)> {
    talk.iter().copied().reduce(|best, one| if one.1 > best.1 { one } else { best })
}

/// Who said the sentence at [a, b): the one speaking most in it, or else nearest to it.
pub fn speaker(turns: &[Turn], a: i64, b: i64) -> Option<i64> {
    most(&talk(turns, a, b)).map(|(speaker, _)| speaker).or_else(|| {
        let away = |t: &Turn| (t.0 - b).max(a - t.1);
        turns.iter().filter(|t| away(t) <= NEAR).min_by_key(|t| away(t)).map(|t| t.2)
    })
}

/// The speaker of [a, b) where there is no doubt: enough speech, and two thirds of it theirs.
pub fn voice(turns: &[Turn], a: i64, b: i64) -> Option<i64> {
    let talk = talk(turns, a, b);
    let all: i64 = talk.iter().map(|t| t.1).sum();
    most(&talk).filter(|(_, spoken)| *spoken >= CLEAR && 3 * spoken >= 2 * all).map(|(speaker, _)| speaker)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Said = Arc<Mutex<Vec<(i64, i64)>>>;

    fn diarizer() -> (Arc<Diarizer>, Said) {
        let said: Said = Arc::default();
        let to = said.clone();
        let d = Diarizer::new(
            Box::new(|| Err("none".into())),
            Box::new(move |id, n| to.lock().unwrap().push((id, n))),
            Box::new(|_| {}),
            Box::new(|| false),
        );
        (d, said)
    }

    #[test]
    fn who_spoke_most_of_a_sentence() {
        let turns = vec![(0, 100, 1), (100, 300, 2)];
        assert_eq!(speaker(&turns, 50, 250), Some(2));
        assert_eq!(speaker(&turns, 50, 150), Some(1), "the first of equals");
        assert_eq!(speaker(&turns, 300 + NEAR, 400 + NEAR), Some(2), "nobody in it: the nearest");
        assert_eq!(speaker(&turns, 301 + NEAR, 400 + NEAR), None);
    }

    #[test]
    fn a_voice_is_known_only_without_doubt() {
        let turns = vec![(0, 2 * SR, 1), (2 * SR, 3 * SR, 2)];
        assert_eq!(voice(&turns, 0, 3 * SR), Some(1));
        assert_eq!(voice(&turns, SR, 3 * SR), None, "as much of one as of the other");
        assert_eq!(voice(&turns, 0, CLEAR - 1), None, "too little to tell");
    }

    #[test]
    fn a_sentence_is_labelled_once_the_model_is_past_it() {
        let (d, said) = diarizer();
        let mut numbers = Numbers::default();
        d.add(7, 0, SR);
        d.add(8, SR, 3 * SR);
        d.label(vec![(0, SR, 5)], SR, &mut numbers);
        assert_eq!(*said.lock().unwrap(), [(7, 1)]);
        d.label(vec![(0, SR, 5), (SR, 3 * SR, 0)], i64::MAX, &mut numbers);
        assert_eq!(*said.lock().unwrap(), [(7, 1), (8, 2)], "numbered by first sentence");
        assert_eq!(d.voice(SR, 3 * SR), Some(0));
    }

    #[test]
    fn a_sentence_nobody_is_heard_in_waits_for_who_speaks_next() {
        let (d, said) = diarizer();
        let mut numbers = Numbers::default();
        let (a, b) = (2 * SR, 2 * SR + SR / 4);
        d.add(1, a, b);
        let before = (0, a - SR * 9 / 10, 1);
        d.label(vec![before], b, &mut numbers);
        assert!(said.lock().unwrap().is_empty());
        d.label(vec![before, (b + SR / 5, 4 * SR, 2)], 4 * SR, &mut numbers);
        assert_eq!(*said.lock().unwrap(), [(1, 1)]);
        assert_eq!(numbers.of(2), 1, "the one who went on");
    }

    #[test]
    fn silence_of_ours_does_not_move_the_audio() {
        let added = [(100, 50), (150, 50), (300, 10)];
        assert_eq!([99, 100, 120, 200, 299, 305, 320].map(|t| heard_at(t, &added)), [99, 100, 100, 100, 199, 200, 210]);
    }

    #[test]
    fn audio_nobody_needs_yet_is_not_kept_for_ever() {
        let (d, _) = diarizer();
        for _ in 0..2 * KEEP / SAMPLE_RATE + 1 {
            d.feed(&vec![0.0; SAMPLE_RATE]);
        }
        let fed = d.fed.lock().unwrap();
        assert_eq!((fed.fresh.len(), fed.skipped), (KEEP, (KEEP + SAMPLE_RATE) as i64));
    }

    #[test]
    fn a_model_that_fails_leaves_nothing_behind() {
        let (d, _) = diarizer();
        d.feed(&[0.0; 100]);
        d.add(1, 0, 100);
        d.start();
        d.stop();
        d.feed(&[0.0; 100]);
        d.add(2, 0, 100);
        let fed = d.fed.lock().unwrap();
        assert!(fed.ended && fed.fresh.is_empty() && fed.sentences.is_empty());
    }

    #[test]
    fn a_cold_graphics_card_is_not_a_slow_one() {
        let ms = |all: [u64; 5]| keeps_up(all.map(Duration::from_millis).to_vec());
        assert!(ms([3000, 900, 20, 21, 20]));
        assert!(!ms([3000, 900, 800, 700, 900]));
    }
}
