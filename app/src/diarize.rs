//! Who said each sentence: Streaming Sortformer over a sliding window of recent audio.
//!
//! transcribe.cpp diarizes a whole buffer per call and numbers speakers in order
//! of appearance within it. Every few seconds (less often where a round takes long) the
//! last two minutes are diarized, so each round costs the same however long the meeting runs. A round's labels
//! become meeting-wide speaker numbers by how they overlap the previous round's
//! (consecutive windows share almost all their audio). Voice samples of known
//! speakers not talking in the window are diarized in front of it, so someone
//! silent for longer than the window gets their number back.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use transcribe_cpp::{
    DiarizeExtension, DiarizeOptions, DiarizeSession, DiarizeSessionOptions, Model, SortformerDiarizeOptions, SortformerPreset,
};

use crate::asr::{threads, Share, SAMPLE_RATE};

const SR: i64 = SAMPLE_RATE as i64;
/// recent audio diarized each round
const WINDOW: usize = 120 * SAMPLE_RATE;
/// pause between rounds...
const STEP: Duration = Duration::from_secs(5);
/// ...at least this many times as long as the last round took: on a slow machine the
/// processor is for recognition...
const REST: u32 = 4;
/// ...but never so long that sentences leave the window unlabelled
const MAX_PAUSE: Duration = Duration::from_secs(60);
/// a sentence is labelled once it ended this long before the audio end
const SETTLE: i64 = SR;
/// later rounds may still correct labels this recent
const RELABEL: i64 = 30 * SR;
/// voice sample kept per speaker...
const VOICE: usize = 6 * SAMPLE_RATE;
/// ...once this much of their speech is heard with nobody over it
const MIN_VOICE: i64 = 2 * SR;
/// a label needs this much speech to become a new speaker
const NEW_SPEAKER: i64 = SR;
/// overlap that ties a round's label to a known speaker
const MATCH: i64 = SR / 2;
/// silence between the clips of one round
const GAP: usize = SAMPLE_RATE / 2;

pub type ModelFn = Box<dyn Fn() -> Result<Model, String> + Send + Sync>;

#[derive(Default)]
struct Fed {
    recent: Vec<f32>,
    /// fed since `recent` was last brought up to date
    fresh: Vec<Vec<f32>>,
    heard: i64,
    /// id -> (start, end, speaker)
    sentences: BTreeMap<i64, (i64, i64, Option<i64>)>,
}

impl Fed {
    /// The last WINDOW of audio fed.
    fn window(&mut self) -> &[f32] {
        if !self.fresh.is_empty() {
            for chunk in self.fresh.drain(..) {
                self.recent.extend_from_slice(&chunk);
            }
            let excess = self.recent.len().saturating_sub(WINDOW);
            self.recent.drain(..excess);
        }
        &self.recent
    }
}

#[derive(Default)]
struct Rounds {
    /// last round's (start, end, speaker)
    turns: Vec<(i64, i64, i64)>,
    voices: HashMap<i64, Vec<f32>>,
    last_heard: HashMap<i64, i64>,
    speakers: i64,
    /// speaker -> number given out, in order of first sentences: blips the model hears
    /// as voices say nothing, and must not use numbers up
    shown: HashMap<i64, i64>,
}

/// Feed it the audio to diarize (the meeting's, without your mic) on the recognizer's
/// timeline; `add` sentences by their sample span on that same timeline; it calls
/// `on_speaker(sentence_id, number)` with speakers numbered 1, 2, ... by first
/// appearance, again if a number changes.
pub struct Diarizer {
    model: ModelFn,
    on_speaker: Box<dyn Fn(i64, i64) + Send + Sync>,
    on_error: Box<dyn Fn(&str) + Send + Sync>,
    /// recognition does not keep up: rounds wait for it
    behind: Box<dyn Fn() -> bool + Send + Sync>,
    fed: Mutex<Fed>,
    rounds: Mutex<Rounds>,
    stopping: (Mutex<bool>, Condvar),
    thread: Mutex<Option<JoinHandle<()>>>,
}

pub fn options() -> DiarizeOptions {
    let mut options = DiarizeOptions::default();
    options.family = Some(DiarizeExtension::Sortformer(SortformerDiarizeOptions { preset: Some(SortformerPreset::VeryHighLatency) }));
    options
}

/// A session of the speaker model with its share of the threads, and how many speakers it tells apart.
pub fn session(model: &Model, share: Share) -> Result<(DiarizeSession, i64), String> {
    let mut options = DiarizeSessionOptions::default();
    options.n_threads = threads(model, share);
    let session = model.diarize_session_with(&options).map_err(|e| e.to_string())?;
    Ok((session, model.diarize_info().map(|i| i.max_speakers as i64).unwrap_or(4)))
}

fn pause_after(round: Duration) -> Duration {
    (round * REST).clamp(STEP, MAX_PAUSE)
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
            rounds: Mutex::default(),
            stopping: (Mutex::new(false), Condvar::new()),
            thread: Mutex::new(None),
        })
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        let thread = std::thread::Builder::new().name("diarizer".into()).spawn(move || me.run()).expect("diarizer thread");
        *self.thread.lock().unwrap() = Some(thread);
    }

    /// Called from the audio thread many times a second: it only appends, the window
    /// is joined once per round (or when a stalled round lets chunks pile up).
    pub fn feed(&self, pcm: &[f32]) {
        let mut fed = self.fed.lock().unwrap();
        fed.fresh.push(pcm.to_vec());
        fed.heard += pcm.len() as i64;
        if fed.fresh.len() >= 200 {
            fed.window();
        }
    }

    pub fn heard(&self) -> i64 {
        self.fed.lock().unwrap().heard
    }

    pub fn add(&self, sentence_id: i64, start: i64, end: i64) {
        self.fed.lock().unwrap().sentences.insert(sentence_id, (start, end, None));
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
        let result = (|| -> Result<(), String> {
            let mut loaded: Option<(DiarizeSession, i64)> = None;
            let mut pause = STEP;
            let mut last = Instant::now();
            loop {
                let stop = {
                    let guard = self.stopping.0.lock().unwrap();
                    let (guard, _) = self.stopping.1.wait_timeout_while(guard, pause, |s| !*s).unwrap();
                    *guard
                };
                let waits = !stop && (self.behind)() && last.elapsed() < MAX_PAUSE;
                if waits || self.fed.lock().unwrap().sentences.is_empty() {
                    if stop {
                        return Ok(());
                    }
                    pause = STEP;
                    continue;
                }
                if loaded.is_none() {
                    // only now that there is something to label: the recognizer's models load first
                    loaded = Some(session(&(self.model)()?, Share::Diar)?);
                }
                let (session, max) = loaded.as_mut().expect("just loaded");
                last = Instant::now();
                self.step(session, *max, stop)?;
                if stop {
                    return Ok(());
                }
                pause = pause_after(last.elapsed());
            }
        })();
        if let Err(e) = result {
            (self.on_error)(&format!("diarization: {e}"));
        }
    }

    /// One round over the audio fed so far (the meeting's thread runs it every STEP;
    /// file transcription drives it directly). `max_speakers`: the model's slots.
    pub fn step(&self, session: &mut DiarizeSession, max_speakers: i64, last: bool) -> Result<(), String> {
        let (window, w1, ready) = {
            let mut fed = self.fed.lock().unwrap();
            let window = fed.window().to_vec();
            let w1 = fed.heard;
            // The last token's timestamp can round past the audio's end: a last round takes all.
            let ready: BTreeMap<i64, (i64, i64, Option<i64>)> =
                fed.sentences.iter().filter(|(_, s)| last || s.1 <= w1 - SETTLE).map(|(k, v)| (*k, *v)).collect();
            (window, w1, ready)
        };
        if ready.is_empty() || window.is_empty() {
            return Ok(());
        }
        let w0 = w1 - window.len() as i64;
        let mut rounds = self.rounds.lock().unwrap();

        // [voice] gap [voice] gap ... [window]
        let mut pcm: Vec<f32> = Vec::new();
        let mut spans: Vec<(i64, (i64, i64))> = Vec::new();
        for n in voices_for(&rounds, w0, max_speakers) {
            let voice = &rounds.voices[&n];
            spans.push((n, (pcm.len() as i64, (pcm.len() + voice.len()) as i64)));
            pcm.extend_from_slice(voice);
            pcm.extend(std::iter::repeat_n(0.0, GAP));
        }
        let at = pcm.len() as i64;
        pcm.extend_from_slice(&window);
        let segments: Vec<(i64, i64, i64)> = session
            .run(&pcm, &options())
            .map_err(|e| e.to_string())?
            .iter()
            .map(|s| (s.t0_ms * 16, s.t1_ms * 16, s.speaker_id as i64))
            .collect();
        let local: Vec<(i64, i64, i64)> =
            segments.iter().filter(|(_, t1, _)| *t1 > at).map(|(t0, t1, label)| ((*t0).max(at) - at + w0, t1 - at + w0, *label)).collect();

        let mut number = matched(&rounds.turns, &local, &segments, &spans);
        let mut talk: BTreeMap<i64, i64> = BTreeMap::new();
        for (t0, t1, label) in &local {
            *talk.entry(*label).or_default() += t1 - t0;
        }
        for (label, spoken) in &talk {
            if !number.contains_key(label) && *spoken >= NEW_SPEAKER {
                rounds.speakers += 1;
                number.insert(*label, rounds.speakers);
            }
        }
        rounds.turns = local.iter().filter_map(|(t0, t1, label)| number.get(label).map(|n| (*t0, *t1, *n))).collect();
        let numbers: std::collections::HashSet<i64> = number.values().copied().collect();
        for n in numbers {
            if let Some(last) = rounds.turns.iter().filter(|t| t.2 == n).map(|t| t.1).max() {
                rounds.last_heard.insert(n, last);
            }
            if !rounds.voices.contains_key(&n) {
                let voice = solo_speech(&rounds.turns, n, &window, w0);
                if voice.len() as i64 >= MIN_VOICE {
                    rounds.voices.insert(n, voice[..voice.len().min(VOICE)].to_vec());
                }
            }
        }

        let mut settled = Vec::new();
        for (id, (start, end, speaker)) in ready {
            let n = dominant(&rounds.turns, start, end);
            if let Some(n) = n.filter(|n| Some(*n) != speaker) {
                if let Some(s) = self.fed.lock().unwrap().sentences.get_mut(&id) {
                    s.2 = Some(n);
                }
                let next = rounds.shown.len() as i64 + 1;
                let shown = *rounds.shown.entry(n).or_insert(next);
                (self.on_speaker)(id, shown);
            }
            if last || end < w1 - RELABEL {
                settled.push(id);
            }
        }
        let mut fed = self.fed.lock().unwrap();
        for id in settled {
            fed.sentences.remove(&id);
        }
        Ok(())
    }
}

/// Speakers whose voice sample goes in front of the window: those not already
/// talking in it (the previous round's view), most recent first, as many as the
/// model has speaker slots left.
fn voices_for(rounds: &Rounds, w0: i64, max_speakers: i64) -> Vec<i64> {
    let mut talk: HashMap<i64, i64> = HashMap::new();
    for (t0, t1, n) in &rounds.turns {
        *talk.entry(*n).or_default() += (t1 - (*t0).max(w0)).max(0);
    }
    let present: std::collections::HashSet<i64> = talk.iter().filter(|(_, s)| **s >= MIN_VOICE).map(|(n, _)| *n).collect();
    let mut absent: Vec<i64> = rounds.voices.keys().copied().filter(|n| !present.contains(n)).collect();
    absent.sort_by_key(|n| std::cmp::Reverse(rounds.last_heard.get(n).copied().unwrap_or(0)));
    absent.truncate((max_speakers - present.len() as i64).max(0) as usize);
    absent
}

/// This round's label -> speaker number, one to one, strongest evidence first: how
/// long the label overlaps the speaker in the previous round (on the audio both saw)
/// plus how much of the speaker's voice sample it covers.
fn matched(
    turns: &[(i64, i64, i64)],
    local: &[(i64, i64, i64)],
    segments: &[(i64, i64, i64)],
    spans: &[(i64, (i64, i64))],
) -> HashMap<i64, i64> {
    let mut evidence: Vec<((i64, i64), i64)> = Vec::new();
    let mut add = |label: i64, n: i64, o: i64| match evidence.iter_mut().find(|(k, _)| *k == (label, n)) {
        Some(entry) => entry.1 += o,
        None => evidence.push(((label, n), o)),
    };
    let mut pairs: Vec<(&[(i64, i64, i64)], Vec<(i64, i64, i64)>)> = vec![(local, turns.to_vec())];
    for (n, (a, b)) in spans {
        pairs.push((segments, vec![(*a, *b, *n)]));
    }
    for (ours, theirs) in &pairs {
        for (t0, t1, label) in ours.iter() {
            for (p0, p1, n) in theirs {
                let o = (*t1).min(*p1) - (*t0).max(*p0);
                if o > 0 {
                    add(*label, *n, o);
                }
            }
        }
    }
    evidence.sort_by_key(|(_, o)| std::cmp::Reverse(*o)); // stable: ties keep their order
    let mut number: HashMap<i64, i64> = HashMap::new();
    for ((label, n), o) in evidence {
        if o >= MATCH && !number.contains_key(&label) && !number.values().any(|v| *v == n) {
            number.insert(label, n);
        }
    }
    number
}

/// The label speaking most within [a, b), or None.
fn dominant(segments: &[(i64, i64, i64)], a: i64, b: i64) -> Option<i64> {
    let mut talk: Vec<(i64, i64)> = Vec::new();
    for (t0, t1, label) in segments {
        let overlap = b.min(*t1) - a.max(*t0);
        if overlap > 0 {
            match talk.iter_mut().find(|(l, _)| l == label) {
                Some(entry) => entry.1 += overlap,
                None => talk.push((*label, overlap)),
            }
        }
    }
    // max() keeps the first of equals, as Python's max does
    let mut best: Option<(i64, i64)> = None;
    for (label, spoken) in talk {
        if best.is_none_or(|(_, s)| spoken > s) {
            best = Some((label, spoken));
        }
    }
    best.map(|(label, _)| label)
}

/// `speaker`'s speech in the window with nobody over it, longest stretch first.
fn solo_speech(turns: &[(i64, i64, i64)], speaker: i64, window: &[f32], w0: i64) -> Vec<f32> {
    let others: Vec<(i64, i64)> = turns.iter().filter(|t| t.2 != speaker).map(|t| (t.0, t.1)).collect();
    let mut pieces: Vec<&[f32]> = turns
        .iter()
        .filter(|(t0, t1, n)| *n == speaker && !others.iter().any(|(o0, o1)| o0 < t1 && t0 < o1))
        .map(|(t0, t1, _)| {
            let a = ((t0 - w0).max(0) as usize).min(window.len());
            let b = ((t1 - w0).max(0) as usize).min(window.len());
            &window[a..b.max(a)]
        })
        .collect();
    pieces.sort_by_key(|p| std::cmp::Reverse(p.len()));
    pieces.concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strongest_overlap_wins_one_to_one() {
        let turns = vec![(0, 32000, 1), (32000, 64000, 2)];
        let local = vec![(0, 30000, 0), (33000, 64000, 1)];
        let number = matched(&turns, &local, &[], &[]);
        assert_eq!(number.get(&0), Some(&1));
        assert_eq!(number.get(&1), Some(&2));
    }

    #[test]
    fn a_slow_round_is_followed_by_a_longer_pause() {
        assert_eq!(pause_after(Duration::from_millis(300)), STEP);
        assert_eq!(pause_after(Duration::from_secs(3)), Duration::from_secs(12));
        assert_eq!(pause_after(Duration::from_secs(40)), MAX_PAUSE);
    }

    #[test]
    fn who_spoke_most_of_a_sentence() {
        let turns = vec![(0, 100, 1), (100, 300, 2)];
        assert_eq!(dominant(&turns, 50, 250), Some(2));
        assert_eq!(dominant(&turns, 400, 500), None);
    }

    #[test]
    fn a_voice_sample_is_speech_nobody_talks_over() {
        let window: Vec<f32> = (0..1000).map(|i| i as f32).collect();
        let turns = vec![(0, 100, 1), (90, 200, 2), (300, 600, 1)];
        let voice = solo_speech(&turns, 1, &window, 0);
        assert_eq!(voice.len(), 300);
        assert_eq!(voice[0], 300.0);
    }
}
