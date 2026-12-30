//! The app behind the window: settings, models, the running meeting, history.
//!
//! The UI calls `api_*` methods (through server.rs) and listens to `emit`ted events;
//! everything here is safe to call from any thread.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::asr::{Models, Role};
use crate::audio::{self, Device, DeviceCapture, Mixer, Source};
use crate::catalog::{self, Spec};
use crate::cloud;
use crate::dictation::{self, Dictation};
use crate::harness;
use crate::languages;
use crate::light;
use crate::llm::{self, LlmError, Remote};
use crate::mcp;
use crate::notes;
use crate::pipeline::{Event, LiveSession};
use crate::record::{self, Recorder};
use crate::replies;
use crate::rules;
use crate::settings::Settings;
use crate::store;
use crate::system;
use crate::translate;
use crate::writing;

/// the others not heard this long: is the call over?
const QUIET: Duration = Duration::from_secs(300);
/// ...asked again this often: the pill may have gone unseen
const ASK_EVERY_S: f64 = 60.0;
/// nobody says it is not: the recording stops this long after the question
const ANSWER_S: f64 = 300.0;
/// a shorter recording gets notes only when asked: a call started again, a test
const AUTO_NOTES_S: f64 = 60.0;
/// transcript lines the UI can re-read after a reload
const KEEP_LINES: usize = 400;
/// History loads this many sessions at a time ("Show more" the next)
const SESSIONS_PAGE: u64 = 200;

pub const FEEDBACK: &str = "hello@appkin.dev";
pub const SOURCE: &str = "https://github.com/appkin-dev/subtle";

pub type Listener = Box<dyn Fn(&Value) + Send + Sync>;

/// Why an API call gave no answer.
pub enum ApiError {
    /// no such action
    Unknown(String),
    Failed(String),
}

impl From<String> for ApiError {
    fn from(e: String) -> ApiError {
        ApiError::Failed(e)
    }
}

impl From<&str> for ApiError {
    fn from(e: &str) -> ApiError {
        ApiError::Failed(e.to_string())
    }
}

impl From<LlmError> for ApiError {
    fn from(e: LlmError) -> ApiError {
        ApiError::Failed(e.to_string())
    }
}

type ApiResult = Result<Value, ApiError>;

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// What the shell does for the core: show the window, start with the computer, look
/// for updates, pick a file.
#[derive(Default)]
pub struct Hooks {
    pub show_window: Option<Box<dyn Fn() + Send + Sync>>,
    pub check_updates: Option<Box<dyn Fn() + Send + Sync>>,
    pub pick_file: Option<Box<dyn Fn() -> Option<String> + Send + Sync>>,
}

struct State {
    /// The speech models, each loaded when first used and freed after `unload_after_min`.
    models: Arc<Models>,
    /// _fetch runs, waiting or downloading: the speech models come first
    fetching: u32,
    /// "Downloading … 40%" while the speech models download
    downloading: Option<String>,
    /// why they could not be
    download_error: Option<String>,
    /// a final model picked while the models were busy
    switch_pending: bool,
    /// idle | loading | ready | why it is unavailable
    translator: String,
    downloads: BTreeMap<String, f64>,
    session: Option<Arc<LiveSession>>,
    /// the running meeting has a translator
    translating: bool,
    /// its last line came back with an error
    translation_failed: bool,
    starting: bool,
    /// a meeting is saving its last stretches
    stopping: bool,
    session_started: f64,
    /// the call looks over: when its recording stops (unix time)...
    stops_at: Option<f64>,
    /// ...and when to ask again whether it is over
    ask_at: f64,
    lines: Vec<Value>,
    /// the newest line, while the summary or drafts are due for it
    reply_turn: Option<replies::Turn>,
    turns: u64,
    /// invalidates in-flight summaries on clear, stop and settings changes
    reply_epoch: u64,
    /// when the live summary was last updated
    reply_summed: Option<Instant>,
    /// lines the summary has not taken in yet
    reply_unseen: usize,
    reply_job: bool,
    reply: Option<Value>,
    partials: BTreeMap<u64, String>,
    /// their translation so far
    draft: String,
    devices: Vec<Device>,
    device_error: Option<String>,
    default_speakers: Option<String>,
    default_mic: Option<String>,
    /// why hotkeys or typing do not work, as far as known
    keys_problem: Option<String>,
    /// a draft is being rewritten
    writing: bool,
    /// the shell's updater, as it last said (None: no updater)
    update: Option<Value>,
    file_running: bool,
    /// sessions waiting for notes, the first being written
    notes_queue: Vec<String>,
    notes_job: bool,
    /// bumped to cancel the unload timer
    unload_generation: u64,
    unload_pending: bool,
}

pub struct Controller {
    pub backend: String,
    pub settings: Settings,
    listeners: RwLock<Vec<Listener>>,
    state: Mutex<State>,
    /// the reply worker waits here, and the unload timer
    changed: Condvar,
    /// one _fetch downloads at a time
    fetch_lock: Mutex<()>,
    /// quitting: no new notes, the language model goes
    closing: AtomicBool,
    /// the UI is recording a new hotkey
    hotkeys_paused: AtomicBool,
    pub dictation: Mutex<Option<Arc<Dictation>>>,
    pub hooks: RwLock<Hooks>,
    me: Weak<Controller>,
}

impl Controller {
    pub fn new(backend: &str) -> Arc<Controller> {
        let settings = Settings::load();
        let final_model = settings.speech_model();
        let controller = Arc::new_cyclic(|me: &Weak<Controller>| Controller {
            backend: backend.to_string(),
            state: Mutex::new(State {
                models: Arc::new(Models::new(&final_model, backend, Self::on_models_changed(me.clone()))),
                fetching: 0,
                downloading: None,
                download_error: None,
                switch_pending: false,
                translator: "idle".into(),
                downloads: BTreeMap::new(),
                session: None,
                translating: false,
                translation_failed: false,
                starting: false,
                stopping: false,
                session_started: 0.0,
                stops_at: None,
                ask_at: 0.0,
                lines: Vec::new(),
                reply_turn: None,
                turns: 0,
                reply_epoch: 0,
                reply_summed: None,
                reply_unseen: 0,
                reply_job: false,
                reply: None,
                partials: BTreeMap::new(),
                draft: String::new(),
                devices: Vec::new(),
                device_error: None,
                default_speakers: None,
                default_mic: None,
                keys_problem: None,
                writing: false,
                update: None,
                file_running: false,
                notes_queue: Vec::new(),
                notes_job: false,
                unload_generation: 0,
                unload_pending: false,
            }),
            settings,
            listeners: RwLock::new(Vec::new()),
            changed: Condvar::new(),
            fetch_lock: Mutex::new(()),
            closing: AtomicBool::new(false),
            hotkeys_paused: AtomicBool::new(false),
            dictation: Mutex::new(None),
            hooks: RwLock::new(Hooks::default()),
            me: me.clone(),
        });
        controller.use_llm(); // the local model, an API the user holds a key for, or none yet
        controller
    }

    fn on_models_changed(me: Weak<Controller>) -> Box<dyn Fn() + Send + Sync> {
        // A speech model started or finished loading (or was freed).
        Box::new(move || {
            if let Some(c) = me.upgrade() {
                c.emit_status();
            }
        })
    }

    fn arc(&self) -> Arc<Controller> {
        self.me.upgrade().expect("the controller")
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn spawn(&self, name: &str, job: impl FnOnce(Arc<Controller>) + Send + 'static) {
        let me = self.arc();
        let _ = std::thread::Builder::new().name(name.into()).spawn(move || job(me));
    }

    // ---- plumbing ----------------------------------------------------------

    pub fn listen(&self, listener: Listener) {
        self.listeners.write().unwrap().push(listener);
    }

    /// Tell every listener: {"type": kind, ...data}.
    pub fn emit(&self, kind: &str, data: Value) {
        let mut event = Map::new();
        event.insert("type".into(), json!(kind));
        if let Value::Object(fields) = data {
            event.extend(fields);
        }
        let event = Value::Object(event);
        for listener in self.listeners.read().unwrap().iter() {
            listener(&event);
        }
    }

    pub fn emit_error(&self, message: &str) {
        self.emit("error", json!({"message": message}));
    }

    pub fn emit_status(&self) {
        let status = self.status();
        self.emit("status", status);
    }

    pub fn set_keys_problem(&self, problem: Option<String>) {
        let changed = {
            let mut s = self.lock();
            let changed = s.keys_problem != problem;
            s.keys_problem = problem;
            changed
        };
        if changed {
            self.emit_status();
        }
    }

    pub fn hotkeys_paused(&self) -> bool {
        self.hotkeys_paused.load(Ordering::SeqCst)
    }

    pub fn closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    #[allow(dead_code)]
    pub fn show_window(&self) {
        if let Some(show) = self.hooks.read().unwrap().show_window.as_ref() {
            show();
        }
    }

    /// Background start-up: devices, models, then the translator.
    pub fn boot(&self) {
        // folders recorded before the store; quick when none. The page may have asked already.
        if !store::import_folders(&crate::paths::sessions_dir()).is_empty() {
            self.emit("sessions", json!({}));
        }
        self.refresh_devices();
        self.spawn("prune", |_| dictation::prune_history()); // the first time it can be years of them
        if self.settings.bool("welcome_done") { self.spawn("fetch", |c| c.fetch()); }
    }

    /// Something runs that an update must not cut short (a download, which would go on
    /// from where it stopped, but only once the updated app is started again).
    pub fn busy(&self) -> bool {
        let downloading = !self.lock().downloads.is_empty();
        downloading || self.using_models()
    }

    /// Something is using the models right now.
    fn using_models(&self) -> bool {
        let busy = {
            let s = self.lock();
            s.session.is_some() || s.starting || s.stopping || !s.notes_queue.is_empty() || s.reply_job || s.file_running || s.writing
        };
        busy || self.dictation.lock().unwrap().as_ref().is_some_and(|d| d.busy() || d.listening())
    }

    /// A meeting, file or dictation finished: apply what waited for that.
    pub fn after_use(&self) {
        let switch = self.lock().switch_pending && !self.using_models();
        if switch {
            self.switch_final();
        }
        self.schedule_unload();
    }

    // ---- models --------------------------------------------------------------

    /// Download what is missing (the first run, a new final model), with progress: the
    /// final model first, which is all a dictation needs, then the meeting's. Nothing is
    /// loaded: each model loads when first used. One run at a time; after the last, the
    /// language model's files, if it is the local one, again without starting it.
    fn fetch(&self) {
        self.lock().fetching += 1;
        {
            let _one = self.fetch_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.fetch_speech();
        }
        let last = {
            let mut s = self.lock();
            s.fetching -= 1;
            s.fetching == 0
        };
        if last && llm::local() && !llm::downloaded() {
            // an API needs none of it, and none chosen nothing
            self.fetch_llm();
        }
    }

    fn fetch_speech(&self) {
        let fetched: Mutex<Vec<String>> = Mutex::default();
        let progress = |spec: &Spec, done: u64, total: u64| {
            let share = done as f64 / total.max(1) as f64;
            {
                let mut s = self.lock();
                let label = format!("Downloading {}… {}%", spec.name, (share * 100.0) as u64);
                if Some(&label) == s.downloading.as_ref() && done != total {
                    return;
                }
                s.downloading = Some(label);
                s.downloads.insert(spec.id.clone(), share);
                let mut f = fetched.lock().unwrap();
                if !f.contains(&spec.id) {
                    f.push(spec.id.clone());
                }
            }
            self.emit("download", json!({"id": spec.id, "progress": share}));
            self.emit_status();
        };
        let settings = self.settings.snapshot();
        let compact = settings["light_mode"] == true;
        self.emit("models", json!({"models": self.model_list()}));
        let error = (|| {
            let files = if compact {
                light::plan(&settings)?
            } else {
                let id = settings["final_model"].as_str().unwrap_or(catalog::DEFAULT_FINAL);
                [id, catalog::VAD, catalog::LIVE, catalog::DIAR].into_iter().map(catalog::known).collect()
            };
            for spec in files {
                if compact != self.settings.bool("light_mode") { break; }
                catalog::ensure(spec, &|done, total| progress(spec, done, total))?;
            }
            Ok::<_, String>(())
        })().err();
        if error.is_none() {
            catalog::delete_retired();
        }
        let fetched = fetched.into_inner().unwrap();
        {
            let mut s = self.lock();
            s.downloading = None;
            s.download_error = error;
            for id in &fetched {
                s.downloads.remove(id); // other downloads (Models page, translator) go on
            }
        }
        for id in &fetched {
            self.emit("download", json!({"id": id, "progress": null}));
        }
        self.emit("models", json!({"models": self.model_list()}));
        self.emit_status();
    }

    /// Why a dictation cannot start yet: its speech model is still downloading (how far).
    /// A download that failed is tried again now. None once the model is here.
    pub fn speech_wait(&self) -> Option<String> {
        let models = self.lock().models.clone();
        if !self.settings.bool("welcome_done") { return Some("Finish setting up Subtle first".into()); }
        let files = if models.light.is_some() {
            match light::required(self.settings.str("dictation_language").as_deref(), &self.settings.strings("preferred_languages")) {
                Ok(files) => files,
                Err(error) => return Some(error),
            }
        } else { vec![catalog::known(&models.final_id)] };
        let spec = files.into_iter().find(|spec| !catalog::downloaded(spec))?;
        let (share, error, retry) = {
            let s = self.lock();
            (s.downloads.get(&spec.id).copied(), s.download_error.clone(), s.fetching == 0)
        };
        if retry {
            // the first start's download failed (offline): the press tries again
            self.spawn("fetch", |c| c.fetch());
            return Some(match error {
                Some(e) => format!("{} could not be downloaded ({e}): trying again", spec.name),
                None => format!("Downloading {}…: dictation works once it is here", spec.name),
            });
        }
        let far = share.map(|s| format!(" {}%", (s * 100.0) as u64)).unwrap_or_default();
        Some(format!("Downloading {}…{far}: dictation works once it is here", spec.name))
    }

    /// The language model's files; its state stays as it is (a start may come meanwhile).
    fn fetch_llm(&self) {
        let fetched: Mutex<Vec<String>> = Mutex::new(vec![llm::model().id.clone()]);
        let progress = |spec: &Spec, done: u64, total: u64| {
            let share = done as f64 / total.max(1) as f64;
            {
                self.lock().downloads.insert(spec.id.clone(), share);
                let mut f = fetched.lock().unwrap();
                if !f.contains(&spec.id) {
                    f.push(spec.id.clone()); // the runtime too
                }
            }
            self.emit("download", json!({"id": spec.id, "progress": share}));
        };
        if let Err(e) = llm::download(&progress) {
            let mut s = self.lock();
            if s.translator == "idle" {
                s.translator = e;
            }
        }
        let fetched = fetched.into_inner().unwrap();
        {
            let mut s = self.lock();
            for id in &fetched {
                s.downloads.remove(id);
            }
        }
        for id in &fetched {
            self.emit("download", json!({"id": id, "progress": null}));
        }
        self.emit("models", json!({"models": self.model_list()}));
        self.emit_status();
    }

    /// Use the final model the settings name, once nothing is using the models.
    fn switch_final(&self) {
        let wanted = self.settings.speech_model();
        let busy = self.using_models();
        let old = {
            let mut s = self.lock();
            if s.models.final_id == wanted {
                s.switch_pending = false;
                return;
            }
            if busy {
                s.switch_pending = true;
                return;
            }
            s.switch_pending = false;
            let new = Arc::new(Models::new(&wanted, &self.backend, Self::on_models_changed(self.me.clone())));
            std::mem::replace(&mut s.models, new)
        };
        old.close(&[], &|| false);
        self.spawn("fetch", |c| c.fetch()); // if it is not downloaded yet
    }

    /// Free the memory after `unload_after_min` with nothing running.
    fn schedule_unload(&self) {
        let minutes = self.settings.get("unload_after_min").as_f64().unwrap_or(5.0);
        let generation = {
            let mut s = self.lock();
            s.unload_generation += 1;
            s.unload_pending = false;
            if minutes <= 0.0 || !(s.models.loaded(None) || llm::running()) {
                self.changed.notify_all();
                return;
            }
            s.unload_pending = true;
            s.unload_generation
        };
        self.changed.notify_all();
        let wait = Duration::from_secs_f64(minutes * 60.0);
        self.spawn("unload", move |c| {
            let deadline = Instant::now() + wait;
            {
                let mut s = c.lock();
                while s.unload_generation == generation {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    s = c.changed.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
                }
                if s.unload_generation != generation {
                    return; // cancelled, or scheduled again
                }
                s.unload_pending = false;
            }
            c.unload();
        });
    }

    fn cancel_unload(&self) {
        let mut s = self.lock();
        s.unload_generation += 1;
        s.unload_pending = false;
        self.changed.notify_all();
    }

    fn unload(&self) {
        let models = self.lock().models.clone();
        if self.using_models() || !models.close(&[], &|| self.using_models()) {
            self.schedule_unload(); // in use: try again later
            return;
        }
        self.lock().translator = "idle".into();
        llm::stop(); // the language model goes with them
        self.emit_status();
    }

    /// Start the language model, downloading it on first use.
    pub fn prepare_translator(&self) {
        if llm::running() {
            // a meeting's lines, and its drafts
            llm::warm(crate::translate::at_once() + usize::from(self.drafts()));
            return;
        }
        self.lock().translator = "loading".into();
        self.emit_status();
        let fetched: Mutex<Vec<String>> = Mutex::default();
        let progress = |spec: &Spec, done: u64, total: u64| {
            let share = done as f64 / total.max(1) as f64;
            self.lock().downloads.insert(spec.id.clone(), share);
            {
                let mut f = fetched.lock().unwrap();
                if !f.contains(&spec.id) {
                    f.push(spec.id.clone());
                }
            }
            self.emit("download", json!({"id": spec.id, "progress": share}));
        };
        let state = match llm::start(&progress) {
            Ok(()) => Some("ready".to_string()),
            Err(LlmError::Unavailable(_)) => None, // stopped meanwhile by an unload or a retry, which set the state
            Err(LlmError::Failed(e)) => Some(e),
        };
        let fetched = fetched.into_inner().unwrap();
        let dropped = {
            let mut s = self.lock();
            for id in &fetched {
                s.downloads.remove(id);
            }
            if let Some(state) = &state {
                s.translator = state.clone();
            }
            let failed = state.as_deref().is_some_and(|st| st != "ready");
            match (&s.session, failed) {
                (Some(session), true) => {
                    // carry on without translation
                    let dropped = session.translator.lock().unwrap().take();
                    if dropped.is_some() {
                        s.translating = false;
                    }
                    dropped
                }
                _ => None,
            }
        };
        if let Some(dropped) = dropped {
            dropped.close();
        }
        for id in &fetched {
            self.emit("download", json!({"id": id, "progress": null}));
        }
        if !fetched.is_empty() {
            self.emit("models", json!({"models": self.model_list()}));
        }
        self.emit_status();
        if state.as_deref() == Some("ready") {
            if let Some(why) = llm::on_cpu().filter(|w| w != llm::INTEGRATED) {
                self.emit_error(&format!("The translator runs on the CPU, slower: the GPU could not load it ({why})"));
                self.emit("settings", self.public_settings()); // the live summary is off there by itself
            }
        }
    }

    pub fn status(&self) -> Value {
        let mut translator = self.lock().translator.clone();
        let api = llm::remote();
        if !llm::chosen() {
            translator = "none".into();
        } else if let (Some(Remote::Cli(h)), None) = (&api, harness::looked()) {
            if h.problem().is_none() {
                translator = "loading".into(); // looking for it
            } else {
                translator = h.problem().unwrap_or_default();
            }
        } else if let Some(api) = &api {
            // nothing to load: it answers, or says why not
            translator = api.problem().or_else(llm::failure).unwrap_or_else(|| "ready".into());
        } else if translator == "ready" && !llm::running() {
            translator = "error: the language model stopped, press Retry".into(); // the server died under us
        }
        let cpu = llm::on_cpu();
        let s = self.lock();
        let loading = s.models.loading();
        let models = if s.downloading.is_some() || !loading.is_empty() {
            "loading".to_string()
        } else if let Some(error) = s.download_error.clone().or_else(|| s.models.error()) {
            format!("error: {error}")
        } else if s.models.loaded(None) {
            "ready".into()
        } else {
            "idle".into()
        };
        json!({
            "models": models,
            "backend": s.models.backend(),
            "loading": s.downloading.clone().or_else(|| (!loading.is_empty()).then(|| format!("Loading {}…", loading.join(", ")))),
            "translator": translator,
            // running, but on the CPU, and why: slower
            "translator_cpu": match cpu.as_deref() { None => Value::Null, Some(c) if c == llm::INTEGRATED => json!(c), Some(_) => json!("the GPU could not load it") },
            "llm": llm::name(false),
            "llm_api": api.map(|a| a.name()),  // the provider, when an API answers
            "recording": s.session.is_some() || s.stopping,
            "stopping": s.stopping,
            "started": if s.session.is_some() { json!(s.session_started) } else { Value::Null },
            "stops_at": s.stops_at,
            // recognition does not keep up with the meeting: no live text until it does
            "behind": s.session.as_ref().is_some_and(|m| m.asr.behind()),
            "keys_problem": s.keys_problem,
        })
    }

    // ---- devices -------------------------------------------------------------

    pub fn refresh_devices(&self) {
        let (found, speakers, mic, error) = match audio::list_devices() {
            Ok((found, speakers, mic)) => (found, speakers, mic, None),
            Err(e) => (Vec::new(), None, None, Some(e)),
        };
        {
            let mut s = self.lock();
            s.device_error = error;
            s.default_speakers = found.iter().find(|d| Some(&d.index) == speakers.as_ref()).map(Device::label);
            s.default_mic = found.iter().find(|d| Some(&d.index) == mic.as_ref()).map(Device::label);
            s.devices = found;
        }
        self.emit("devices", self.device_state());
    }

    pub fn device_state(&self) -> Value {
        let s = self.lock();
        json!({
            "meeting": s.devices.iter().map(Device::label).collect::<Vec<_>>(),
            "mics": s.devices.iter().filter(|d| !d.loopback).map(Device::label).collect::<Vec<_>>(),
            "default_meeting": s.default_speakers,
            "default_mic": s.default_mic,
        })
    }

    /// The device by its saved label, else the default (saying so). Devices are listed
    /// afresh first: a headset may have connected since.
    fn resolve(&self, label: Option<&str>, default: Option<&str>, what: &str) -> Option<Device> {
        let (found, fallback) = {
            let s = self.lock();
            let found = label.and_then(|l| s.devices.iter().find(|d| d.label() == l).cloned());
            let fallback = default.and_then(|l| s.devices.iter().find(|d| d.label() == l).cloned());
            (found, fallback)
        };
        if let (Some(label), None, Some(fallback)) = (label, &found, &fallback) {
            self.emit_error(&format!("{what} “{label}” is not connected; using {}", fallback.label()));
        }
        found.or(fallback)
    }

    /// The mic to dictate with, listing the devices afresh: it takes a while.
    pub fn dictation_mic(&self) -> Option<Device> {
        self.refresh_devices();
        let default = self.lock().default_mic.clone();
        self.resolve(self.chosen_mic().as_deref(), default.as_deref(), "Microphone")
    }

    /// The same mic from the devices as last listed, so that listening starts at once. None
    /// when they have to be listed again: the chosen mic was not there (it may be now), or
    /// the system's default is one they do not have.
    pub fn listed_mic(&self) -> Option<Device> {
        let chosen = self.chosen_mic();
        // The default is asked for each time: it changes with every headset put on or off,
        // and a dictation into the one before would be lost.
        let default = if chosen.is_none() { Some(audio::default_mic()?) } else { None };
        listed_mic(&self.lock().devices, chosen.as_deref(), default.as_deref())
    }

    fn chosen_mic(&self) -> Option<String> {
        self.settings.str("mic_device").filter(|l| l != "off" && !l.is_empty())
    }

    /// The dictation hotkey went down: load what it will need while the user speaks.
    pub fn prepare_dictation(&self) {
        let models = self.lock().models.clone();
        if models.prepare(self.settings.str("dictation_language").as_deref(), &self.settings.strings("preferred_languages")).is_err() {
            return; // the release tries again and reports it
        }
        if self.dictation.lock().unwrap().as_ref().is_some_and(|d| d.to_draft()) {
            return; // the editor only needs speech recognition until Rewrite
        }
        if self.settings.str("dictation_style").as_deref() != Some("exact") || self.settings.str("dictation_target").is_some_and(|t| !t.is_empty()) {
            self.prepare_llm();
        }
    }

    /// Start the language model and wait until it runs (or failed), unless it must be
    /// downloaded first (that goes on in the background) or its last start failed: Retry
    /// in Settings tries again, not every dictation.
    pub fn prepare_llm(&self) {
        if llm::remote().is_some() {
            return llm::warm(1);
        }
        {
            let s = self.lock();
            if !["idle", "loading", "ready"].contains(&s.translator.as_str()) || !llm::chosen() {
                return;
            }
        }
        if llm::downloaded() {
            self.prepare_translator();
        } else {
            self.spawn("translator", |c| c.prepare_translator());
        }
    }

    /// The models, which load as they are used; `after_use` when done.
    pub fn models_for_use(&self) -> Arc<Models> {
        self.cancel_unload();
        self.lock().models.clone()
    }

    // ---- meeting -------------------------------------------------------------

    pub fn toggle_meeting(&self) {
        let recording = self.status()["recording"].as_bool().unwrap_or(false);
        let done = if recording { self.api_stop() } else { self.api_start() };
        if let Err(ApiError::Failed(e) | ApiError::Unknown(e)) = done {
            self.emit_error(&e);
        }
    }

    pub fn api_start(&self) -> ApiResult {
        if !self.settings.bool("welcome_done") { return Err("Finish setting up Subtle first".into()); }
        {
            let mut s = self.lock();
            if self.closing() {
                return Err("Subtle is quitting".into()); // shutdown() checked for a starting meeting already
            }
            if s.session.is_some() || s.starting {
                drop(s);
                return Ok(self.status());
            }
            if s.stopping {
                return Err("Still saving the previous meeting — try again in a moment".into());
            }
            s.starting = true;
        }
        self.cancel_unload();
        let result = self.start_meeting();
        self.lock().starting = false;
        result
    }

    fn start_meeting(&self) -> ApiResult {
        let models = self.models_for_use(); // loaded by the session's threads: its audio waits for them
        self.refresh_devices();
        let s = self.settings.snapshot();
        let text = |key: &str| s.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string);
        let target = self.target(text("target_language"), "This meeting");
        let (default_speakers, default_mic, device_error) = {
            let st = self.lock();
            (st.default_speakers.clone(), st.default_mic.clone(), st.device_error.clone())
        };
        let speakers = self
            .resolve(text("meeting_device").as_deref(), default_speakers.as_deref(), "Meeting audio")
            .ok_or_else(|| device_error.unwrap_or_else(|| "No meeting audio device".into()))?;
        let mic = match text("mic_device").as_deref() {
            Some("off") => None,
            label => self.resolve(label, default_mic.as_deref(), "Microphone"),
        }
        .filter(|m| *m != speakers);
        let preferred = crate::settings::strings(s.get("preferred_languages").unwrap_or(&Value::Null));
        let speech = text("speech_language");
        let spoken_name = languages::name(languages::spoken(speech.as_deref(), &preferred).as_deref()).unwrap_or_else(|| "auto".into());
        let started = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let recorder = Arc::new(Recorder::new(
            &self.new_folder(""),
            vec![
                format!("Subtle meeting {started}"),
                format!("Meeting audio: {} · My mic: {}", speakers.label(), mic.as_ref().map_or("off".to_string(), Device::label)),
                format!(
                    "Speech: {spoken_name} · Translate to: {} · Final pass: {}",
                    languages::name(target.as_deref()).unwrap_or_else(|| "off".into()),
                    models.name()
                ),
                "audio.wav: 16 kHz mono, as the recognizer heard it; times are positions in it".into(),
            ],
            "meeting",
            None,
        )?);
        let loaded: Arc<(Mutex<bool>, Condvar)> = Arc::default();
        let ready = loaded.clone();
        let translator_ready: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let (lock, cv) = &*ready;
            let mut done = lock.lock().unwrap();
            while !*done {
                done = cv.wait(done).unwrap();
            }
        });
        let me = self.me.clone();
        let mic_for_source = mic.clone();
        let make_source: crate::pipeline::MakeSource = Box::new(move |feed| {
            Ok(match mic_for_source {
                None => Box::new(DeviceCapture::new(&speakers, feed)?) as Box<dyn Source>,
                Some(mic) => {
                    let label = mic.label();
                    Box::new(Mixer::new(
                        &speakers,
                        &mic,
                        feed,
                        Box::new(move || {
                            if let Some(c) = me.upgrade() {
                                c.emit_error(&format!(
                                    "No sound from {label}: it is muted, so your voice is not transcribed. Unmute it or pick another mic."
                                ));
                            }
                        }),
                    )?)
                }
            })
        });
        let session_id = recorder.id.clone();
        let me = self.me.clone();
        let on_event: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(move |event| {
            if let Some(c) = me.upgrade() {
                c.on_session_event(&session_id, event);
            }
        });
        let me = self.me.clone();
        let for_drafts = self.me.clone();
        let session = LiveSession::new(
            models.clone(),
            make_source,
            speech,
            target.clone(),
            on_event,
            Some(recorder.clone()),
            crate::settings::strings(s.get("vocabulary").unwrap_or(&Value::Null)),
            Box::new(move || me.upgrade().map(|c| rules::from_json(&c.settings.get("replacements"))).unwrap_or_default()),
            translator_ready,
            preferred,
            Box::new(move || for_drafts.upgrade().filter(|c| c.drafts()).and_then(|_| llm::draft_pace())),
        )
        .and_then(|session| session.start().map(|_| session));
        let session = match session {
            Ok(session) => session,
            Err(e) => {
                recorder.discard();
                return Err(e.into());
            }
        };
        {
            let mut st = self.lock();
            st.session = Some(session.clone());
            st.session_started = now();
            st.stops_at = None;
            st.translating = session.translator.lock().unwrap().is_some();
            st.partials.clear();
            st.draft.clear();
        }
        let wants_llm = target.is_some()
            || ((self.summarizes() || s.get("reply_enabled").and_then(Value::as_bool).unwrap_or(false)) && llm::chosen());
        let warm = models.clone();
        self.spawn("load", move |c| {
            // the speech models first, so they get the GPU's memory before the language model
            let roles: &[Role] = if warm.light.is_some() { &[Role::Vad, Role::Diar] }
                else { &[Role::Live, Role::Vad, Role::Final, Role::Diar] };
            for &role in roles {
                if warm.get(role).is_err() {
                    break; // the session's threads say so
                }
            }
            if wants_llm {
                c.prepare_translator();
            }
            let (lock, cv) = &*loaded;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        });
        let watched = session.clone();
        self.spawn("call", move |c| c.watch_call(watched));
        self.emit("session", json!({"started": true, "id": recorder.id, "folder": recorder.folder.to_string_lossy()}));
        self.emit_status();
        Ok(self.status())
    }

    pub fn api_stop(&self) -> ApiResult {
        let (session, recap) = {
            let mut s = self.lock();
            let Some(session) = s.session.take() else {
                drop(s);
                return Ok(self.status());
            };
            s.stopping = true;
            s.stops_at = None;
            let recap = s.reply.as_ref().and_then(|r| r.get("summary").cloned());
            self.cancel_reply(&mut s);
            (session, recap)
        };
        self.emit_status();
        session.stop();
        {
            let mut s = self.lock();
            s.stopping = false;
            s.partials.clear();
            s.draft.clear();
        }
        let recorder = session.recorder.clone().expect("a meeting has a recorder");
        self.emit("session", json!({"started": false, "id": recorder.id, "folder": recorder.folder.to_string_lossy(), "recap": recap}));
        // The speaker model serves meetings and files alone: freed now. The rest after
        // `unload_after_min`: the live text's too, or the next meeting reads it again.
        let models = self.lock().models.clone();
        models.close(&[Role::Diar], &|| {
            let s = self.lock();
            s.session.is_some() || s.starting || s.file_running
        });
        self.apply_retention();
        self.auto_notes(&recorder.id);
        self.after_use();
        self.emit_status();
        Ok(self.status())
    }

    // A call that ends leaves the mic recording the room until someone thinks of Stop.

    fn watch_call(&self, session: Arc<LiveSession>) {
        while !self.closing() {
            std::thread::sleep(Duration::from_secs(5));
            let current = self.lock().session.as_ref().is_some_and(|s| Arc::ptr_eq(s, &session));
            if !current {
                return;
            }
            self.check_call(&session);
        }
    }

    /// Asks whether the call is over once the others have been silent for QUIET, every
    /// ASK_EVERY_S from then on, and stops the recording ANSWER_S later, unless they speak
    /// or the user keeps it.
    fn check_call(&self, session: &Arc<LiveSession>) {
        let now = now();
        let (over, ask, changed) = {
            let mut s = self.lock();
            if !s.session.as_ref().is_some_and(|c| Arc::ptr_eq(c, session)) {
                return;
            }
            let was = s.stops_at;
            let last = session.others_last();
            if last.is_none_or(|l| l.elapsed() < QUIET) {
                s.stops_at = None;
            } else if was.is_none() {
                s.stops_at = Some(now + ANSWER_S);
                s.ask_at = now;
            }
            let changed = s.stops_at != was;
            let over = s.stops_at.is_some_and(|at| now >= at);
            let ask = s.stops_at.is_some() && !over && now >= s.ask_at;
            if ask {
                s.ask_at = now + ASK_EVERY_S;
            }
            (over, ask, changed)
        };
        if over {
            let _ = self.api_stop();
        }
        if over || ask {
            self.emit("call_over", json!({"stopped": over}));
        }
        if changed {
            self.emit_status();
        }
    }

    /// The call is not over.
    pub fn api_keep_recording(&self) -> ApiResult {
        {
            let mut s = self.lock();
            if let Some(session) = &s.session {
                session.others_here();
            }
            s.stops_at = None;
        }
        self.emit_status();
        Ok(json!({}))
    }

    fn on_session_event(&self, session_id: &str, event: Event) {
        if let Event::Behind(_) = event {
            self.emit_status();
            return;
        }
        let (kind, data, reply_for) = {
            let mut s = self.lock();
            match &event {
                Event::Partial(stretch, text) => {
                    s.partials.insert(*stretch, text.clone());
                    ("partial", json!({"stretch": stretch, "text": text}), false)
                }
                Event::Final(stretch) => {
                    s.partials.remove(stretch);
                    ("final", json!({"stretch": stretch}), false)
                }
                Event::Draft(text) => {
                    s.draft = text.clone();
                    ("draft", json!({"text": text}), false)
                }
                Event::Sentence { id, text, lang, draft } => {
                    let line = json!({"id": id, "session": session_id, "text": text, "lang": lang, "speaker": null,
                        "translation": if s.translating { json!("") } else { Value::Null }, "draft": draft, "at": now() - s.session_started});
                    s.lines.push(line.clone());
                    let excess = s.lines.len().saturating_sub(KEEP_LINES);
                    s.lines.drain(..excess);
                    ("sentence", line, true)
                }
                Event::Translation { id, text, error } => {
                    patch(&mut s.lines, *id, "translation", json!(text));
                    ("translation", json!({"id": id, "text": text, "error": error}), false)
                }
                Event::Speaker { id, who } => {
                    patch(&mut s.lines, *id, "speaker", who.clone());
                    ("speaker", json!({"id": id, "speaker": who}), who == "me")
                }
                Event::Error(message) => ("error", json!({"message": message}), false),
                Event::Behind(_) => unreachable!("the status says it"),
            }
        };
        self.emit(kind, data);
        if reply_for {
            let mut s = self.lock();
            self.reply_changed(&mut s, session_id);
        }
        if let Event::Translation { error, .. } = &event {
            let changed = {
                let mut s = self.lock();
                let failed = error.is_some();
                let changed = failed || s.translation_failed;
                if changed {
                    s.translation_failed = failed;
                }
                changed
            };
            if changed {
                self.emit_status(); // show that translation is down (or back), not just this line
            }
        }
    }

    pub fn api_clear(&self) -> ApiResult {
        let mut s = self.lock();
        s.lines.clear();
        self.cancel_reply(&mut s);
        Ok(json!({}))
    }

    // ---- suggestions during a call ---------------------------------------------

    /// Also invalidate a request that has already reached the model.
    fn cancel_reply(&self, s: &mut State) {
        s.reply_epoch += 1;
        s.reply_summed = None;
        s.reply_unseen = 0;
        s.reply_turn = None;
        self.changed.notify_all();
        if s.reply.take().is_some() {
            self.emit("reply", json!({"result": null}));
        }
    }

    /// What is still being said is translated too: as the summary, by itself only where it
    /// is quick and free.
    fn drafts(&self) -> bool {
        self.settings.bool("draft_translation") && (self.settings.picked("draft_translation") || !llm::slow())
    }

    /// The live summary runs. On by itself (settings.rs), it does not where the model is on
    /// the processor: an update there takes longer than the wait for it, and the processor
    /// from everything else. Turned on by the user, it runs all the same.
    fn summarizes(&self) -> bool {
        self.settings.bool("live_summary") && (self.settings.picked("live_summary") || !llm::slow())
    }

    /// One worker at most. A burst of sentences replaces the pending turn.
    fn reply_changed(&self, s: &mut State, session_id: &str) {
        let current = s.session.as_ref().and_then(|x| x.recorder.as_ref()).is_some_and(|r| r.id == session_id);
        if !current || self.closing() {
            return;
        }
        if !(self.summarizes() || self.settings.bool("reply_enabled")) || !llm::chosen() {
            return;
        }
        if s.lines.last().is_none_or(|l| l["session"] != session_id) {
            return;
        }
        let stale = s.reply.as_ref().is_some_and(|r| r["requests"].as_array().is_some_and(|a| !a.is_empty()) || !r["error"].is_null());
        if stale {
            // Retire stale drafts, keeping the last good recap until its replacement arrives.
            let summary = s.reply.as_ref().and_then(|r| r["summary"].as_str().filter(|x| !x.is_empty()).map(str::to_string));
            s.reply = summary.map(|summary| json!({"summary": summary, "requests": []}));
            self.emit("reply", json!({"result": s.reply}));
        }
        let now = Instant::now();
        let unsummed = s.reply_turn.as_ref().and_then(|t| t.unsummed).or(Some(now));
        s.turns += 1;
        s.reply_unseen += 1;
        s.reply_turn = Some(replies::Turn { session: session_id.to_string(), id: s.turns, said: now, unsummed, undrafted: true });
        self.changed.notify_all();
        if !s.reply_job {
            s.reply_job = true;
            self.spawn("replies", |c| c.reply_worker());
        }
    }

    fn reply_worker(&self) {
        loop {
            let mut s = self.lock();
            let due = loop {
                if self.closing() || s.session.is_none() {
                    break None;
                }
                let Some(turn) = s.reply_turn.clone() else { break None };
                let now = Instant::now();
                let suggest = self.settings.bool("reply_enabled");
                let Some((at, round)) = replies::next(&turn, self.summarizes(), suggest, s.reply_summed, now) else {
                    break None; // all is made of this line; the next one starts a new worker
                };
                if at <= now {
                    break Some((turn, round));
                }
                s = self.changed.wait_timeout(s, at - now).unwrap_or_else(|e| e.into_inner()).0;
            };
            let Some((turn, round)) = due else {
                s.reply_job = false;
                break;
            };
            if !llm::running() && s.translator == "idle" {
                // first: more is said meanwhile, and only now is it known where the model runs
                drop(s);
                self.prepare_translator();
                continue;
            }
            if let Some(turn) = &mut s.reply_turn {
                if round.summary {
                    turn.unsummed = None;
                }
                if round.drafts {
                    turn.undrafted = false;
                }
            }
            let unseen = s.reply_unseen;
            let start = s.lines.len().saturating_sub(replies::lines_for(round, unseen));
            let lines: Vec<replies::Line> = s.lines[start..]
                .iter()
                .filter(|l| l["session"] == turn.session.as_str())
                .map(|l| replies::Line {
                    speaker: crate::store::speaker_text(&l["speaker"]),
                    text: l["text"].as_str().unwrap_or("").to_string(),
                    at: l["at"].clone(),
                })
                .collect();
            let target = s.session.as_ref().and_then(|x| x.target.clone());
            let read = self.settings.str("reply_translation").filter(|r| !r.is_empty()).or(target).unwrap_or_else(|| "ru".into());
            let write = self.settings.str("reply_language").unwrap_or_else(|| "en".into());
            let previous = s.reply.as_ref().and_then(|r| r["summary"].as_str().map(str::to_string)).unwrap_or_default();
            let epoch = s.reply_epoch;
            let unavailable = (!llm::running() && !["loading", "ready"].contains(&s.translator.as_str()))
                .then(|| format!("The language model is not available: {}", s.translator));
            drop(s);
            let made = match unavailable {
                Some(why) => Err(why),
                None => replies::live(&lines, &read, &write, &previous, round.drafts, round.summary),
            };
            self.reply_made(turn.id, epoch, round, unseen, previous, made);
        }
        if self.lock().session.is_none() {
            self.after_use();
        }
    }

    /// Show what a round made for the line `turn`, unless a setting or the end of the call
    /// came meanwhile (`epoch`). `seen`: the lines a summary took in.
    fn reply_made(&self, turn: u64, epoch: u64, round: replies::Round, seen: usize, previous: String, made: Result<Option<Value>, String>) {
        let mut s = self.lock();
        if epoch != s.reply_epoch || self.closing() {
            return;
        }
        if round.summary {
            s.reply_summed = Some(Instant::now()); // failed too: the next try waits as long
        }
        let mut result = match made {
            Ok(made) => made.unwrap_or_else(|| json!({"requests": []})),
            Err(e) => json!({"error": e, "requests": []}),
        };
        let summary = result["summary"].as_str().filter(|x| !x.is_empty()).map(str::to_string);
        if round.summary && summary.is_some() {
            s.reply_unseen = s.reply_unseen.saturating_sub(seen); // else the next one takes them in
        }
        if s.turns != turn {
            // A newer line came. The completed recap is still useful during long turns.
            let Some(summary) = summary else { return };
            result = json!({"summary": summary, "requests": []});
        } else {
            if !round.drafts {
                // The drafts on show are for this very line: they stay, also when the
                // summary failed.
                let drafts = |r: &Value| r["requests"].as_array().is_some_and(|a| !a.is_empty());
                if let Some(shown) = s.reply.clone().filter(|r| r["error"].is_null() && (result["error"].is_null() || drafts(r))) {
                    result = shown;
                }
            }
            result["summary"] = json!(summary.unwrap_or(previous));
        }
        let useful = result["summary"].as_str().is_some_and(|x| !x.is_empty())
            || result["requests"].as_array().is_some_and(|a| !a.is_empty())
            || !result["error"].is_null();
        s.reply = useful.then_some(result);
        self.emit("reply", json!({"result": s.reply}));
    }

    /// The user closed the drafts: a later update of the summary must not bring them back.
    fn api_dismiss_reply(&self) -> ApiResult {
        let mut s = self.lock();
        s.reply = s.reply.take().filter(|r| r["summary"].as_str().is_some_and(|x| !x.is_empty())).map(|r| json!({"summary": r["summary"], "requests": []}));
        Ok(json!({}))
    }

    // ---- state, settings ------------------------------------------------------

    pub fn api_state(&self) -> ApiResult {
        let (lines, partials, draft, reply, update) = {
            let s = self.lock();
            let partials: Map<String, Value> = s.partials.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
            (s.lines.clone(), partials, s.draft.clone(), s.reply.clone(), s.update.clone())
        };
        let gpu = system::gpu().map(|(name, memory)| json!({"name": name, "memory": memory}));
        Ok(json!({
            "settings": self.public_settings(),
            "status": self.status(),
            "devices": self.device_state(),
            "models": self.model_list(),
            "languages": {"speech": languages::as_json(languages::SPEECH), "target": languages::as_json(languages::TARGET)},
            "llm_providers": cloud::PROVIDERS.iter().map(|p| json!({"id": p.id, "name": p.name, "url": p.url, "model": p.model, "quick": p.quick})).collect::<Vec<_>>(),
            "harnesses": harness::HARNESSES.iter().map(|h| json!({"id": h.id, "name": h.name, "plan": h.plan, "company": h.company,
                "models": h.models, "model": h.model, "sign_in": h.sign_in})).collect::<Vec<_>>(),
            "lines": lines,
            "reply": reply,
            "partials": partials,
            "draft": draft,
            "sessions": self.sessions(None, None)?,
            "dictations": self.dictations()?,
            "update": update,
            "platform": platform(),
            "shortcuts": if system::wayland() { json!(system::program()) } else { Value::Null }, // whose --dictate a shortcut runs (Wayland)
            "claude": mcp::setup(),  // Settings › Claude
            // The welcome: what to suggest translating into, and whether Gemma would have a GPU.
            "suggested_target": languages::suggest_target(&system::preferred_languages()),
            "gpu": gpu,
            "legal": legal_dir().is_some(),  // Settings › About can open the licences
        }))
    }

    /// The settings as the window sees them: with what it may show of the API keys, and the
    /// live summary and the drafts off where they do not run by themselves.
    pub fn public_settings(&self) -> Value {
        let mut settings = self.settings.snapshot();
        settings.insert("llm_keys".into(), cloud::hints());
        settings.insert("live_summary".into(), json!(self.summarizes()));
        settings.insert("draft_translation".into(), json!(self.drafts()));
        Value::Object(settings)
    }

    pub fn api_settings(&self, changes: &Map<String, Value>) -> ApiResult {
        writing::validate(changes)?;
        if changes.get("light_mode").is_some_and(|v| v != &self.settings.get("light_mode")) && self.using_models() {
            return Err("Finish the current task before changing speech mode.".into());
        }
        let changed = self.settings.update(changes)?;
        let has = |keys: &[&str]| keys.iter().any(|k| changed.contains_key(*k));
        let reset_live = has(&["live_summary", "reply_enabled", "reply_language", "reply_translation", "llm_provider", "llm_models", "llm_url"]);
        if reset_live {
            let mut s = self.lock();
            self.cancel_reply(&mut s);
        }
        if has(&["llm_provider", "llm_models", "llm_url"]) {
            self.switch_llm();
        }
        if reset_live {
            // Only recheck actual speech. A meeting can still be waiting for its first line.
            let mut s = self.lock();
            if s.session.is_some() {
                if let Some(session) = s.lines.last().and_then(|l| l["session"].as_str()).map(str::to_string) {
                    self.reply_changed(&mut s, &session);
                }
            }
        }
        let session = self.lock().session.clone();
        if let Some(session) = &session {
            if let Some(preferred) = changed.get("preferred_languages") {
                *session.asr.preferred.lock().unwrap() = crate::settings::strings(preferred); // from the next stretch of speech on
            }
            if let Some(language) = changed.get("speech_language") {
                *session.asr.language.lock().unwrap() = language.as_str().filter(|l| !l.is_empty()).map(str::to_string);
            }
        }
        if has(&["light_mode", "final_model"]) {
            self.switch_final();
        } else if self.settings.bool("welcome_done") && (changed.contains_key("welcome_done")
            || (self.settings.bool("light_mode") && has(&["speech_language", "dictation_language", "preferred_languages"]))) {
            self.spawn("fetch", |c| c.fetch());
        }
        if changed.contains_key("unload_after_min") {
            self.schedule_unload();
        }
        // on_top, tray and autostart: the shell follows the settings event
        let public = self.public_settings();
        self.emit("settings", public.clone());
        Ok(public)
    }

    // ---- the language model: on this computer, an API, or an agent CLI --------------

    /// Tell llm what the settings choose: an API, a CLI, the local model, or none ("none").
    fn use_llm(&self) -> Option<Remote> {
        let provider = self.settings.str("llm_provider").unwrap_or_else(|| "none".into());
        let models = self.settings.get("llm_models");
        let url = self.settings.str("llm_url").unwrap_or_default();
        let chosen = cloud::provider(&provider, &models, &url).map(Remote::Api).or_else(|| harness::provider(&provider, &models).map(Remote::Cli));
        llm::use_provider(chosen.clone(), provider == "local");
        if matches!(chosen, Some(Remote::Cli(_))) && harness::looked().is_none() {
            // found before the first request
            self.spawn("harnesses", |c| {
                let _ = c.api_harnesses(false);
            });
        }
        chosen
    }

    /// The agent CLIs installed and where (this computer, WSL), signed in or not: looked
    /// for once (WSL may need to start), again on asking.
    pub fn api_harnesses(&self, again: bool) -> ApiResult {
        let found = harness::detect(again, None).unwrap_or_default();
        self.emit_status(); // a chosen one found, or not, says so
        let mut out = Map::new();
        for (id, f) in found {
            out.insert(id, json!({"where": f.place(), "path": f.path, "version": f.version, "signed_in": f.signed_in}));
        }
        Ok(Value::Object(out))
    }

    /// Use what the settings choose now. On the local model again (or at last), it is
    /// fetched (if missing; after the speech models if they are still coming) and started
    /// for a meeting that translates; until it runs, that meeting's lines say why.
    fn switch_llm(&self) {
        let was_local = llm::local();
        let chosen = self.use_llm();
        if chosen.is_some() {
            // a meeting whose translation the local model dropped is translated again
            let mut s = self.lock();
            if s.session.as_ref().is_some_and(|x| x.translate()) {
                s.translating = true;
            }
        } else if llm::local() && !was_local {
            let (translating, fetching) = {
                let mut s = self.lock();
                s.translator = "idle".into();
                (s.translating, s.fetching)
            };
            if translating {
                self.spawn("translator", |c| c.prepare_translator());
            } else if !llm::downloaded() && fetching == 0 {
                // else fetch() gets it once the speech models are here
                self.spawn("fetch-llm", |c| c.fetch_llm());
            }
        } else if !llm::chosen() {
            self.lock().translator = "idle".into();
        }
        self.emit_status();
    }

    /// The language a meeting or file is translated into: none without a language model, saying so.
    fn target(&self, target: Option<String>, what: &str) -> Option<String> {
        if target.is_some() && !llm::chosen() {
            self.emit_error(&format!("{what} is not translated: {}", llm::NOT_CHOSEN));
            return None;
        }
        target
    }

    /// Keep (or, empty, forget) the API key for `provider`. It is never sent back.
    pub fn api_llm_key(&self, provider: &str, key: Option<&str>) -> ApiResult {
        cloud::set_key(provider, key)?;
        self.switch_llm();
        let public = self.public_settings();
        self.emit("settings", public.clone());
        Ok(public)
    }

    /// Try the chosen API: the models its key can use (to pick one from), and one short
    /// translation, timed. A CLI: looked for again, then the translation.
    pub fn api_llm_test(&self) -> ApiResult {
        let api = llm::remote().ok_or("Choose an API first")?;
        let mut result = json!({"models": [], "reply": null, "seconds": null, "error": null});
        match &api {
            Remote::Cli(h) => {
                harness::detect(true, None); // installed or signed in since
                result["models"] = json!(h.spec().models);
                if let Some(why) = h.problem() {
                    self.emit_status();
                    result["error"] = json!(why);
                    return Ok(result);
                }
            }
            Remote::Api(p) => {
                if p.url.is_empty() || (p.key.is_empty() && p.id != "custom") {
                    result["error"] = json!(p.problem()); // nothing to try with
                    return Ok(result);
                }
                match cloud::models(p, Duration::from_secs(15)) {
                    Ok(models) => result["models"] = json!(models),
                    Err(e) => result["error"] = json!(e.to_string()), // a server may list none: the translation tells
                }
                if p.model.is_empty() {
                    if result["error"].is_null() {
                        result["error"] = json!(p.problem());
                    }
                    return Ok(result);
                }
            }
        }
        let start = Instant::now();
        match translate::translate("Good morning, everyone. Shall we start?", Some("en-US"), "de", &[], Duration::from_secs(60), &[]) {
            Ok(reply) => {
                result["reply"] = json!(reply);
                result["seconds"] = json!((start.elapsed().as_secs_f64() * 100.0).round() / 100.0);
                result["error"] = Value::Null;
            }
            Err(e) => result["error"] = json!(e.to_string()),
        }
        self.emit_status(); // it answers now, or why not
        Ok(result)
    }

    pub fn api_retry_translator(&self) -> ApiResult {
        self.spawn("retry", |c| {
            llm::stop();
            c.cancel_unload();
            c.prepare_translator();
            c.after_use(); // freed again after `unload_after_min` unused
        });
        Ok(json!({}))
    }

    pub fn api_devices(&self) -> ApiResult {
        self.refresh_devices();
        Ok(self.device_state())
    }

    pub fn api_hotkeys_pause(&self, paused: bool) -> ApiResult {
        self.hotkeys_paused.store(paused, Ordering::SeqCst);
        Ok(json!({}))
    }

    // ---- models list, downloads ----------------------------------------------

    pub fn model_list(&self) -> Value {
        let downloads = self.lock().downloads.clone();
        let packs = if self.settings.bool("light_mode") {
            light::plan(&self.settings.snapshot()).unwrap_or_default()
        } else { Vec::new() };
        Value::Array(
            catalog::CATALOG
                .iter()
                .filter(|s| ["live", "final", "llm"].contains(&s.role))
                .chain(packs)
                .map(|s| {
                    json!({"id": s.id, "name": s.name, "role": s.role, "about": s.about, "ru": s.ru, "en": s.en, "speed": s.speed,
                        "size": s.size, "downloaded": catalog::downloaded(s), "progress": downloads.get(&s.id)})
                })
                .collect(),
        )
    }

    pub fn api_download(&self, model_id: &str) -> ApiResult {
        let spec = catalog::by_id(model_id).ok_or_else(|| format!("No such model: {model_id}"))?;
        self.spawn("download", move |c| {
            let progress = |done: u64, total: u64| {
                let share = done as f64 / total.max(1) as f64;
                c.lock().downloads.insert(spec.id.clone(), share);
                c.emit("download", json!({"id": spec.id, "progress": share}));
            };
            let error = catalog::ensure(spec, &progress).err();
            c.lock().downloads.remove(&spec.id);
            c.emit("download", json!({"id": spec.id, "progress": null, "error": error}));
            c.emit("models", json!({"models": c.model_list()}));
        });
        Ok(json!({}))
    }

    pub fn api_delete_model(&self, model_id: &str) -> ApiResult {
        let spec = catalog::by_id(model_id).ok_or_else(|| format!("No such model: {model_id}"))?;
        let loaded = self.lock().models.final_id.clone();
        if spec.role != "final" || Some(model_id.to_string()) == self.settings.str("final_model") || model_id == loaded {
            return Err("This model is in use".into());
        }
        catalog::delete(spec);
        self.emit("models", json!({"models": self.model_list()}));
        Ok(json!({}))
    }

    // ---- history -------------------------------------------------------------

    fn new_folder(&self, suffix: &str) -> PathBuf {
        let base = format!("{}{suffix}", chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"));
        let root = crate::paths::sessions_dir();
        let mut folder = root.join(&base);
        let mut n = 2;
        while folder.exists() {
            folder = root.join(format!("{base}-{n}"));
            n += 1;
        }
        folder
    }

    /// A page of History, newest first: `limit` sessions, those before `before` (the start and
    /// the name of the last one the window has), and whether there are more after them.
    fn sessions(&self, limit: Option<u64>, before: Option<(&str, &str)>) -> ApiResult {
        let limit = limit.unwrap_or(SESSIONS_PAGE).clamp(1, 1_000_000) as usize;
        let mut sessions = store::list_sessions(limit as i64 + 1, before)?; // one more tells whether there are more
        let more = sessions.len() > limit;
        sessions.truncate(limit);
        let rows: Vec<Value> = sessions
            .iter()
            .map(|s| {
                json!({"name": s["id"], "started": s["started"], "path": s["folder"], "minutes": s["minutes"], "preview": s["preview"],
                    "kind": s["kind"], "title": s["title"], "hidden": s["hidden"]})
            })
            .collect();
        Ok(json!({"sessions": rows, "more": more}))
    }

    pub fn set_update(&self, state: Value) {
        self.lock().update = Some(state.clone());
        self.emit("update", state);
    }

    pub fn api_check_updates(&self) -> ApiResult {
        let hooks = self.hooks.read().unwrap();
        let check = hooks.check_updates.as_ref().ok_or("Updates come with the installed app")?;
        check();
        Ok(json!({}))
    }

    pub fn api_dictate_to_draft(&self, capture_id: u64) -> ApiResult {
        let dictation = self.dictation.lock().unwrap().clone();
        Ok(json!(dictation.is_some_and(|d| d.route_to_draft(capture_id))))
    }

    /// One draft, returned only to the requesting window.
    pub fn api_rewrite(&self, text: &str) -> ApiResult {
        if text.trim().is_empty() {
            return Err("Enter some text first".into());
        }
        if text.chars().count() > writing::MAX_TEXT {
            return Err(format!("Work with up to {} characters at a time", group(writing::MAX_TEXT)).into());
        }
        let settings = self.settings.snapshot();
        let exact = settings.get("dictation_style").and_then(Value::as_str) == Some("exact");
        let target = settings.get("dictation_target").and_then(Value::as_str).filter(|t| !t.is_empty());
        if exact && target.is_none() {
            return Ok(json!({"text": text}));
        }
        if !llm::chosen() {
            return Err(llm::NOT_CHOSEN.into());
        }
        {
            let mut s = self.lock();
            if s.writing || self.closing() {
                return Err("The editor is busy".into());
            }
            s.writing = true;
        }
        let result = (|| {
            self.models_for_use();
            if !llm::running() {
                self.prepare_translator();
                if !llm::running() {
                    let translator = self.lock().translator.clone();
                    return Err(ApiError::Failed(format!("The language model is not available: {translator}")));
                }
            }
            Ok(json!({"text": writing::rewrite(text, &settings, false)?}))
        })();
        self.lock().writing = false;
        self.after_use();
        result
    }

    fn dictations(&self) -> Result<Value, ApiError> {
        let rows = store::list_dictations(50)?;
        Ok(Value::Array(
            rows.into_iter()
                .map(|mut d| {
                    d["summary"] = json!(dictation::summary(&d["timings"], None));
                    d
                })
                .collect(),
        ))
    }

    pub fn api_clear_dictations(&self) -> ApiResult {
        dictation::clear_history()?;
        Ok(json!([]))
    }

    pub fn api_search(&self, query: &str) -> ApiResult {
        Ok(json!(store::search(query, 100)?))
    }

    /// One session for its own view: the row with its notes, and its sentences as Feed lines.
    pub fn api_session(&self, session: &str) -> ApiResult {
        let s = store::get_session(session)?.ok_or("This recording is gone")?;
        let mut out = s.to_json();
        if s.duration_s.is_none() {
            // still running, or cut short by a crash
            out["duration_s"] = json!(s.sentences.iter().map(|x| x.end_s).fold(0.0, f64::max));
        }
        out["lines"] = Value::Array(
            s.sentences
                .iter()
                .map(|x| {
                    json!({"id": x.sid, "at": x.start_s, "lang": x.lang, "text": x.text,
                        "translation": x.translation, // None: shown alone, as in a live meeting without one
                        "speaker": store::speaker_value(x.speaker.as_deref())})
                })
                .collect(),
        );
        Ok(out)
    }

    /// Hidden sessions stay out of Claude's reach (mcp.rs).
    pub fn api_set_hidden(&self, session: &str, hidden: bool) -> ApiResult {
        store::set_hidden(session, hidden)?;
        self.emit("sessions", json!({}));
        Ok(json!({"hidden": hidden}))
    }

    pub fn api_open_sessions(&self) -> ApiResult {
        let folder = crate::paths::sessions_dir();
        let _ = std::fs::create_dir_all(&folder);
        system::open_path(&folder.to_string_lossy())?;
        Ok(json!({"path": folder.to_string_lossy()}))
    }

    pub fn api_open(&self, path: &str) -> ApiResult {
        let target = normalize(Path::new(path));
        let root = normalize(&crate::paths::sessions_dir());
        if !target.starts_with(&root) {
            return Err("Only recordings can be opened".into());
        }
        system::open_path(&target.to_string_lossy())?;
        Ok(json!({}))
    }

    pub fn api_delete_session(&self, path: &str) -> ApiResult {
        let target = normalize(Path::new(path));
        if target.parent() != Some(normalize(&crate::paths::sessions_dir()).as_path()) {
            return Err("Only recordings can be deleted".into());
        }
        self.remove(&target.file_name().unwrap_or_default().to_string_lossy())?;
        self.emit("sessions", json!({}));
        Ok(json!({}))
    }

    /// After each session: the ones beyond keep_sessions go. "sessions" says that History
    /// changed; the window asks for as much of it as it shows.
    fn apply_retention(&self) {
        let keep = self.settings.get("keep_sessions").as_u64().unwrap_or(0) as usize;
        if keep > 0 {
            for old in store::sessions_beyond(keep).unwrap_or_default() {
                let _ = self.remove(&old); // a file in it is open: the next session retries
            }
        }
        self.emit("sessions", json!({}));
    }

    /// The folder first: if Windows keeps a file in it open, the session stays listed
    /// whole instead of coming back half-deleted with the next start's import. A session
    /// still being recorded is refused the same way, on any system.
    fn remove(&self, session: &str) -> Result<(), String> {
        if record::RUNNING.lock().unwrap().contains(session) {
            return Err("This recording is still running: delete it once it has ended".into());
        }
        let folder = crate::paths::sessions_dir().join(session);
        if folder.exists() {
            std::fs::remove_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        }
        store::delete_session(session)
    }

    // ---- after-call notes ---------------------------------------------------------

    /// The session's notes if it has them and `regenerate` is off; otherwise they are
    /// written in the background: {"state": "working"} now, a "notes" event when done.
    pub fn api_notes(&self, session: &str, regenerate: bool) -> ApiResult {
        let (meeting, file) = {
            let s = self.lock();
            if s.notes_queue.iter().any(|q| q == session) {
                return Ok(json!({"state": "working"}));
            }
            (s.session.is_some() || s.starting || s.stopping, s.file_running)
        };
        let s = store::get_session(session)?.ok_or("This recording is gone")?;
        // Unfinished while one of its kind records: that one, most likely. Its notes come when it ends.
        let recording = if s.kind == "file" { file } else { meeting };
        if s.duration_s.is_none() && recording {
            return Err("Notes come when the recording ends".into());
        }
        if let (Some(notes), false) = (&s.notes, regenerate) {
            return Ok(notes.clone());
        }
        if !llm::chosen() {
            return Err(llm::NOT_CHOSEN.into());
        }
        if !notes::enough(&s.sentences) && !(self.settings.bool("reply_enabled") && !s.sentences.is_empty()) {
            return Err("Too little was said for notes".into());
        }
        self.write_notes(session);
        Ok(json!({"state": "working"}))
    }

    /// Notes on a meeting or file that just ended, unless it was short or next to nothing was said.
    fn auto_notes(&self, session: &str) {
        let Ok(Some(s)) = store::get_session(session) else { return };
        let long = s.duration_s.unwrap_or(0.0) >= AUTO_NOTES_S && notes::enough(&s.sentences);
        if !self.closing() && llm::chosen() && !s.sentences.is_empty() && (self.settings.bool("reply_enabled") || long) {
            self.write_notes(session);
        }
    }

    /// Queue the session for notes. One is written at a time, so live translation always
    /// keeps two of the language model's three slots.
    fn write_notes(&self, session: &str) {
        {
            let mut s = self.lock();
            if s.notes_queue.iter().any(|q| q == session) {
                return;
            }
            s.notes_queue.push(session.to_string());
        }
        self.cancel_unload(); // the language model must stay up until the queue is done
        self.emit("notes", json!({"session": session, "state": "working", "notes": null, "error": null}));
        let mut s = self.lock();
        if !s.notes_job {
            s.notes_job = true;
            self.spawn("notes", |c| c.notes_worker());
        }
    }

    fn notes_worker(&self) {
        loop {
            let session = {
                let mut s = self.lock();
                if self.closing() {
                    s.notes_queue.clear(); // the language model goes: no relaunching it; api_notes catches up later
                }
                match s.notes_queue.first() {
                    Some(first) => first.clone(),
                    None => {
                        s.notes_job = false; // under the lock: the next write_notes starts a new worker
                        break;
                    }
                }
            };
            self.notes_for(&session);
            let mut s = self.lock();
            if !s.notes_queue.is_empty() {
                s.notes_queue.remove(0);
            }
        }
        self.after_use();
    }

    fn notes_for(&self, session: &str) {
        let made = (|| -> Result<(Value, store::Session), String> {
            let s = store::get_session(session)?.ok_or("This recording is gone")?;
            self.models_for_use(); // no unload while the notes are written
            if !llm::running() {
                // unloaded while idle, or it failed to start before
                self.prepare_translator();
                if !llm::running() {
                    return Err(format!("The language model is not available: {}", self.lock().translator));
                }
            }
            let suggest = self.settings.bool("reply_enabled");
            let mut target = self.settings.str("target_language").filter(|t| !t.is_empty());
            if suggest {
                // The recording may have a separate file target or explicitly say "off".
                let recorded = if s.about.contains("Translate to:") { translated_to(&s.about) } else { target.clone() };
                target = Some(self.settings.str("reply_translation").filter(|t| !t.is_empty()).or(recorded).unwrap_or_else(|| "ru".into()));
            } else if s.kind == "file" {
                target = translated_to(&s.about).or(target);
            }
            let mut made = notes::generate(&s.sentences, target.as_deref(), suggest)?;
            if suggest && !self.closing() && self.settings.bool("reply_enabled") {
                let language = self.settings.str("reply_language").unwrap_or_else(|| "en".into());
                match replies::review(&made, &s.sentences, &language) {
                    Ok(review) => made["replies"] = review,
                    // losing a suggestion must never lose the actual notes
                    Err(e) => self.emit_error(&format!("Reply suggestions unavailable: {e}")),
                }
            }
            store::set_notes(session, &made)?;
            Ok((made, s))
        })();
        let (made, s) = match made {
            Ok(done) => done,
            Err(e) => {
                self.emit("notes", json!({"session": session, "state": "error", "notes": null, "error": e}));
                return;
            }
        };
        self.emit("notes", json!({"session": session, "state": "ready", "notes": made, "error": null}));
        let folder = PathBuf::from(&s.folder);
        if folder.is_dir() {
            // not recreated if it was deleted meanwhile: the next start would import it
            let title = s.about.split('\n').next().filter(|t| !t.is_empty()).unwrap_or(session);
            if let Err(e) = std::fs::write(folder.join("notes.md"), notes::markdown(&made, title)) {
                // the notes are saved all the same; only their copy beside the audio is missing
                self.emit_error(&format!("notes.md not written: {e}"));
            }
        }
    }

    // ---- corrections --------------------------------------------------------------

    /// The user corrected a line: save it, translate it (again) if its session is
    /// translated, and propose the rule that would have made the correction. Saved
    /// unchanged, a line without its translation is translated now.
    pub fn api_edit_sentence(&self, session: &str, sid: i64, text: &str) -> ApiResult {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return Err("A line can't be empty".into());
        }
        let s = store::get_session(session)?;
        let old = s.as_ref().and_then(|s| s.sentences.iter().find(|x| x.sid == sid).cloned()).ok_or("This line is gone")?;
        let s = s.expect("a session");
        let changed = text != old.text;
        if changed {
            store::set_text(session, sid, &text)?; // from now on a translation of the old text is not kept
        }
        let (mut translation, mut error) = (old.translation.clone(), None::<String>);
        let mut target = translated_to(&s.about); // None: translation was off, or an older header doesn't say
        if translation.is_some() {
            target = target.or_else(|| self.settings.str("target_language").filter(|t| !t.is_empty()));
        } else if target.is_some() && languages::base(old.lang.as_deref()) == languages::base(target.as_deref()) {
            target = None; // said in that language: nothing to translate, as in the meeting
        }
        if let Some(target) = target.filter(|_| changed || translation.is_none()) {
            match self.translate_line(&text, old.lang.as_deref(), &target) {
                Ok(t) => translation = t,
                Err(e) => {
                    // the old translation is of the old text: none is better
                    translation = None;
                    error = Some(format!("Not translated: {e}. To try again, click the line and press Enter"));
                }
            }
            store::set_translation(session, sid, translation.as_deref(), Some(&text))?;
        }
        if changed || translation != old.translation {
            {
                let mut st = self.lock();
                let mut touched = false;
                for line in st.lines.iter_mut() {
                    if line["session"] == session && line["id"] == sid {
                        line["text"] = json!(text);
                        line["translation"] = json!(translation);
                        touched = true;
                    }
                }
                if touched && changed {
                    self.reply_changed(&mut st, session);
                }
            }
            self.emit("edited", json!({"session": session, "id": sid, "text": text, "translation": translation}));
            self.export(session);
        }
        let replacements = rules::from_json(&self.settings.get("replacements"));
        let rule = rules::propose(&old.text, &text).filter(|r| rules::apply(&r.from, &replacements) != r.to); // a correction does this already
        Ok(json!({"text": text, "translation": translation, "rule": rule.map(|r| json!({"from": r.from, "to": r.to})), "error": error}))
    }

    /// Add a correction {"from", "to"}; it replaces one for the same phrase.
    pub fn api_add_rule(&self, rule: &Value) -> ApiResult {
        let current = rules::from_json(&self.settings.get("replacements"));
        let from = rule["from"].as_str().unwrap_or("");
        let to = rule["to"].as_str().unwrap_or("");
        let updated = rules::add(&current, from, to)?;
        let mut changes = Map::new();
        changes.insert("replacements".into(), rules::to_json(&updated));
        self.api_settings(&changes)
    }

    /// One sentence as the meeting's translator would put it (None: it is in `target`
    /// already), starting the language model if it was unloaded meanwhile.
    fn translate_line(&self, text: &str, lang: Option<&str>, target: &str) -> Result<Option<String>, String> {
        if !llm::running() {
            // unloaded while idle, as for notes
            self.models_for_use();
            self.prepare_translator();
            self.after_use();
        }
        let result = translate::translate(text, lang, target, &[], Duration::from_secs(20), &self.settings.strings("vocabulary")).map_err(|e| e.to_string())?;
        Ok((!translate::same(text, &result)).then_some(result))
    }

    /// Write a finished session's transcript.md again (a running one writes it when it ends).
    fn export(&self, session: &str) {
        if let Ok(Some(s)) = store::get_session(session) {
            let folder = PathBuf::from(&s.folder);
            if s.duration_s.is_some() && folder.is_dir() {
                let about: Vec<String> = s.about.split('\n').map(str::to_string).collect();
                let _ = std::fs::write(folder.join("transcript.md"), record::markdown(&about, &s.sentences));
            }
        }
    }

    // ---- files ----------------------------------------------------------------

    pub fn api_pick_file(&self) -> ApiResult {
        let hooks = self.hooks.read().unwrap();
        let pick = hooks.pick_file.as_ref().ok_or("Choosing a file needs the Subtle window")?;
        Ok(json!(pick()))
    }

    pub fn api_transcribe_file(&self, path: &str) -> ApiResult {
        if !self.settings.bool("welcome_done") { return Err("Finish setting up Subtle first".into()); }
        let source = PathBuf::from(path);
        if !source.is_file() {
            return Err(format!("No such file: {path}").into());
        }
        let s = self.settings.snapshot();
        let text = |key: &str| s.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string);
        {
            let mut st = self.lock();
            if st.file_running {
                return Err("A file is already being transcribed".into());
            }
            st.file_running = true;
        }
        let target = match text("file_target").as_deref() {
            Some("meeting") => text("target_language"),
            other => other.map(str::to_string),
        };
        let target = self.target(target, "This file");
        let folder = self.new_folder("_file");
        let name = source.file_name().unwrap_or_default().to_string_lossy().to_string();
        let job = (source, target, folder, s);
        self.spawn("file", move |c| {
            let (source, target, folder, s) = job;
            c.emit("file", json!({"started": true, "name": name}));
            let me = Arc::downgrade(&c);
            let emit: crate::files::Emit = Arc::new(move |kind: &str, data: Value| {
                if let Some(c) = me.upgrade() {
                    c.emit(kind, data);
                }
            });
            let ready_for = Arc::downgrade(&c);
            let job = crate::files::Job {
                path: source,
                models: c.models_for_use(),
                language: s.get("speech_language").and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string),
                target,
                vocabulary: crate::settings::strings(s.get("vocabulary").unwrap_or(&Value::Null)),
                folder: folder.clone(),
                replacements: rules::from_json(s.get("replacements").unwrap_or(&Value::Null)),
                preferred: crate::settings::strings(s.get("preferred_languages").unwrap_or(&Value::Null)),
                translator_ready: Arc::new(move || {
                    if let Some(c) = ready_for.upgrade() {
                        c.prepare_translator();
                    }
                }),
            };
            match crate::files::transcribe_file(job, emit) {
                Ok(()) => {
                    c.emit("file", json!({"done": true, "progress": 1.0}));
                    c.auto_notes(&folder.file_name().unwrap_or_default().to_string_lossy());
                }
                Err(e) => c.emit("file", json!({"done": true, "error": e})),
            }
            c.apply_retention();
            c.lock().file_running = false;
            c.after_use(); // once this job has ended
        });
        Ok(json!({}))
    }

    // ---- Settings › About --------------------------------------------------------

    fn version(&self) -> Option<String> {
        self.lock().update.as_ref().and_then(|u| u["current"].as_str().map(str::to_string))
    }

    /// A new email to the developer in the user's mail app, with what helps answer it.
    pub fn api_feedback(&self) -> ApiResult {
        let models = self.lock().models.clone();
        let url = feedback_url(
            self.version().as_deref(),
            &[
                format!("Started from: {}", if cfg!(debug_assertions) { "a development build" } else { "the app" }),
                format!("System: {}", os_version()),
                match system::gpu() {
                    Some((name, _)) => format!("Graphics: {name}"),
                    None => "Graphics: integrated or none".into(),
                },
                format!(
                    "Speech: {} on {}",
                    models.name(),
                    models.backend().unwrap_or_else(|| "not loaded yet".into())
                ),
                format!("Language model: {}", llm::name(false)),
            ],
        );
        system::open_path(&url)?;
        Ok(json!({"url": url}))
    }

    /// This version's source code on GitHub, in the user's browser: the one URL this opens.
    pub fn api_source(&self) -> ApiResult {
        let url = source_url(self.version().as_deref());
        system::open_path(&url)?; // never the window itself: that would replace Subtle's page
        Ok(json!({"url": url}))
    }

    /// Subtle's licence or the third-party notices, from the installed app's legal folder.
    pub fn api_open_legal(&self, name: &str) -> ApiResult {
        let folder = legal_dir().filter(|_| name == "LICENSE.txt" || name == "THIRD-PARTY-NOTICES.txt").ok_or("The licences come with the installed app")?;
        system::open_path(&folder.join(name).to_string_lossy())?;
        Ok(json!({}))
    }

    pub fn shutdown(&self) {
        self.closing.store(true, Ordering::SeqCst); // notes need the language model, which stops below
        self.changed.notify_all();
        loop {
            // a meeting starting or saving (Stop, then Quit at once) finishes first
            let busy = {
                let s = self.lock();
                s.starting || s.stopping
            };
            if !busy {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if self.lock().session.is_some() {
            let _ = self.api_stop();
        }
        self.cancel_unload();
        llm::stop();
        #[cfg(target_os = "macos")]
        system::end_with(0); // the shell exits by itself
    }

    // ---- the API, by name --------------------------------------------------------

    pub fn call(&self, name: &str, args: &Value) -> ApiResult {
        let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("").to_string();
        let flag = |key: &str| args.get(key).and_then(Value::as_bool).unwrap_or(false);
        match name {
            "state" => self.api_state(),
            "start" => self.api_start(),
            "stop" => self.api_stop(),
            "keep_recording" => self.api_keep_recording(),
            "dismiss_reply" => self.api_dismiss_reply(),
            "clear" => self.api_clear(),
            "settings" => match args.get("changes") {
                Some(Value::Object(changes)) => self.api_settings(changes),
                _ => Err("changes: give the settings to change".into()),
            },
            "harnesses" => self.api_harnesses(flag("again")),
            "llm_key" => self.api_llm_key(&text("provider"), args.get("key").and_then(Value::as_str)),
            "llm_test" => self.api_llm_test(),
            "retry_translator" => self.api_retry_translator(),
            "retry_packs" if self.settings.bool("light_mode") => {
                self.spawn("fetch", |c| c.fetch());
                Ok(Value::Null)
            }
            "devices" => self.api_devices(),
            "hotkeys_pause" => self.api_hotkeys_pause(flag("paused")),
            "download" => self.api_download(&text("model_id")),
            "delete_model" => self.api_delete_model(&text("model_id")),
            "check_updates" => self.api_check_updates(),
            "dictate_to_draft" => self.api_dictate_to_draft(args.get("capture_id").and_then(Value::as_u64).unwrap_or(0)),
            "rewrite" => self.api_rewrite(&text("text")),
            "dictations" => self.dictations(),
            "clear_dictations" => self.api_clear_dictations(),
            "sessions" => {
                let before = args.get("before").and_then(|b| Some((b.get(0)?.as_str()?, b.get(1)?.as_str()?)));
                self.sessions(args.get("limit").and_then(Value::as_u64), before)
            }
            "search" => self.api_search(&text("query")),
            "session" => self.api_session(&text("session")),
            "set_hidden" => self.api_set_hidden(&text("session"), flag("hidden")),
            "add_to_claude_desktop" => Ok(mcp::add_to_desktop()?),
            "open_sessions" => self.api_open_sessions(),
            "open" => self.api_open(&text("path")),
            "delete_session" => self.api_delete_session(&text("path")),
            "notes" => self.api_notes(&text("session"), flag("regenerate")),
            "edit_sentence" => self.api_edit_sentence(&text("session"), args.get("sid").and_then(Value::as_i64).unwrap_or(-1), &text("text")),
            "add_rule" => self.api_add_rule(args.get("rule").unwrap_or(&Value::Null)),
            "pick_file" => self.api_pick_file(),
            "transcribe_file" => self.api_transcribe_file(&text("path")),
            "feedback" => self.api_feedback(),
            "source" => self.api_source(),
            "open_legal" => self.api_open_legal(&text("name")),
            other => Err(ApiError::Unknown(other.to_string())),
        }
    }
}

fn patch(lines: &mut [Value], id: i64, field: &str, value: Value) {
    if let Some(line) = lines.iter_mut().rev().find(|l| l["id"] == id) {
        line[field] = value;
    }
}

/// 4,000: as Python's format(n, ",") writes it.
fn group(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// As Python's sys.platform says it, which the window checks.
pub fn platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

fn os_version() -> String {
    #[cfg(windows)]
    {
        let mut command = std::process::Command::new("cmd");
        command.args(["/c", "ver"]);
        system::no_window(&mut command);
        if let Ok(out) = command.output() {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !text.is_empty() {
                return text;
            }
        }
    }
    format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
}

/// A path made absolute, `.` and `..` resolved without asking the disk.
fn normalize(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The language a session was translated into, from its header ("… · Translate to: Russian · …").
pub fn translated_to(about: &str) -> Option<String> {
    let start = about.find("Translate to: ")? + "Translate to: ".len();
    let named = about[start..].split(['·', '\n']).next()?.trim();
    languages::TARGET.iter().find(|(code, name)| *code == named || *name == named).map(|(code, _)| code.to_string())
}

/// mailto: the developer, the subject naming the version, the body ready for the user's words.
pub fn feedback_url(version: Option<&str>, details: &[String]) -> String {
    use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
    const QUOTE: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
    let subject = version.map_or("Subtle".to_string(), |v| format!("Subtle {v}"));
    let mut body = vec![String::new(), String::new(), "---".into(), "Sent from Subtle. What helps to answer:".into()];
    body.extend(details.iter().cloned());
    format!(
        "mailto:{FEEDBACK}?subject={}&body={}",
        utf8_percent_encode(&subject, QUOTE),
        utf8_percent_encode(&body.join("\n"), QUOTE)
    )
}

/// The source of this version, tagged v<version>; the repository when the version is unknown.
pub fn source_url(version: Option<&str>) -> String {
    use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
    const QUOTE: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~').remove(b'/');
    match version {
        Some(v) => format!("{SOURCE}/tree/v{}", utf8_percent_encode(v, QUOTE)),
        None => SOURCE.to_string(),
    }
}

/// The installed app's legal folder (LICENSE.txt, THIRD-PARTY-NOTICES.txt), beside it.
pub fn legal_dir() -> Option<PathBuf> {
    let folder = std::env::current_exe().ok()?.parent()?.join("legal");
    folder.is_dir().then_some(folder)
}

/// The mic with the label `chosen`, or the index `default` when none is chosen.
fn listed_mic(devices: &[Device], chosen: Option<&str>, default: Option<&str>) -> Option<Device> {
    let wanted = |d: &&Device| match chosen {
        Some(label) => d.label() == label,
        None => Some(d.index.as_str()) == default,
    };
    devices.iter().filter(|d| !d.loopback).find(wanted).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_translation_language_from_the_header() {
        assert_eq!(translated_to("Subtle meeting\nSpeech: auto · Translate to: Russian · Final pass: X").as_deref(), Some("ru"));
        assert_eq!(translated_to("File: a\nSpeech: auto · Translate to: de · Final pass: x").as_deref(), Some("de"));
        assert_eq!(translated_to("Speech: auto · Translate to: off · Final pass: x"), None);
        assert_eq!(translated_to("old header"), None);
    }

    #[test]
    fn feedback_and_source_links() {
        let url = feedback_url(Some("0.5.0"), &["System: Windows".into()]);
        assert!(url.starts_with("mailto:hello@appkin.dev?subject=Subtle%200.5.0&body=%0A%0A---%0ASent%20from%20Subtle."));
        assert_eq!(source_url(Some("0.5.0")), "https://github.com/appkin-dev/subtle/tree/v0.5.0");
        assert_eq!(source_url(None), SOURCE);
    }

    #[test]
    fn the_listed_mic_is_the_one_asked_for() {
        let device = |index: &str, name: &str, loopback| Device { index: index.into(), name: name.into(), loopback, channels: 1, rate: 48000 };
        let devices = [device("out:1", "Headset", true), device("in:1", "Headset", false), device("in:2", "Webcam", false)];
        let index = |chosen, default| listed_mic(&devices, chosen, default).map(|d| d.index);
        assert_eq!(index(Some("Mic: Webcam"), None).as_deref(), Some("in:2"));
        assert_eq!(index(None, Some("in:1")).as_deref(), Some("in:1"));
        // connected since the devices were listed: they must be listed again
        assert_eq!(index(Some("Mic: AirPods"), None), None);
        assert_eq!(index(None, Some("in:3")), None);
    }

    #[test]
    fn numbers_grouped() {
        assert_eq!(group(4000), "4,000");
        assert_eq!(group(400), "400");
        assert_eq!(group(1234567), "1,234,567");
    }

    #[test]
    fn paths_normalized() {
        let root = std::env::temp_dir().join("x");
        assert_eq!(normalize(&root.join("a").join("..").join("b")), normalize(&root.join("b")));
    }
}
