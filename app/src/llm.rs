//! The local language model: Gemma 4 E4B in llama.cpp's llama-server.
//!
//! The server runs hidden on 127.0.0.1 with a random port and API key, all layers on
//! the GPU (Vulkan; Metal on a Mac; the CPU without one, or when the GPU cannot take
//! it). On Windows it sits in a job object, elsewhere a small shell script waits beside
//! it, so it dies with Subtle however Subtle ends, a native crash included. llama.cpp
//! and the model are downloaded on first use, pinned and checked by SHA-256 like the
//! speech models. Anything that needs a general instruct model asks `complete()`.
//!
//! Unless the user chose an API they hold a key for (cloud.rs, `use_provider()`), or an
//! agent CLI they signed in to (harness.rs): then every request goes there, and the
//! local server is neither downloaded nor started. Or neither yet (the first start's
//! "Later"): then nothing is downloaded and every request is Unavailable, saying where
//! to choose.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::catalog::{self, Spec};
use crate::cloud::{self, AskError, Provider};
use crate::harness::{self, Harness};

/// The build llama.cpp's v1.1.0 release points to.
const BUILD: &str = "b12774";
/// (system, processor) -> what its archive is called, its SHA-256 and size
const RUNTIMES: &[(&str, &str, &str, &str, u64)] = &[
    ("windows", "x86_64", "win-vulkan-x64.zip", "d29a16265d26ef7598209caaf1a544cbfa6abe2858c24b0ce4ae6bff87a76f22", 39160850),
    ("linux", "x86_64", "ubuntu-vulkan-x64.tar.gz", "75b7044df1232bd5bc78ffc753f14a5a44d9f3b5c67228b6103705c57084d02d", 37166104),
    ("macos", "aarch64", "macos-arm64.tar.gz", "70311c4751ed3221e63f47769327dd088d7400f76dcfb81c66ec843db165814d", 16889601),
    ("macos", "x86_64", "macos-x64.tar.gz", "0368e3dbdae70065a928c130aa235efc84090bb7817c3267998f00df4e6ed862", 12619002),
];

/// Windows on ARM runs the x64 one, as it runs Subtle; a system with none is told so in runtime().
pub static RUNTIME: LazyLock<Spec> = LazyLock::new(|| {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let (_, _, name, sha256, size) = RUNTIMES.iter().find(|r| r.0 == os && r.1 == arch).copied().unwrap_or(RUNTIMES[0]);
    let file = format!("llama-{BUILD}-bin-{name}");
    Spec {
        id: format!("llama.cpp-{BUILD}"),
        name: format!("llama.cpp {BUILD}"),
        role: "runtime",
        repo: "ggml-org/llama.cpp".into(),
        revision: BUILD.into(),
        source: format!("https://github.com/ggml-org/llama.cpp/releases/download/{BUILD}/{file}"),
        file,
        sha256: sha256.into(),
        size,
        about: "",
        ru: "",
        en: "",
        speed: 0,
    }
});

pub fn model() -> &'static Spec {
    catalog::known(catalog::LLM)
}

/// Tokens, one pool for all the slots (-kvu): a request for notes (notes.rs: 12k, counted
/// high) and two short ones, a line to translate and a round of the live summary, say.
/// Requests that overflow it while they run all fail, not the last one alone.
const CONTEXT: u32 = 16384;
/// Two lines and a draft are translated at once (translate.rs), and none waits behind notes
/// or the live summary. In one pool a slot takes no memory of its own.
const SLOTS: u32 = 4;
/// loading 5 GB from a slow disk
const START_TIMEOUT: Duration = Duration::from_secs(300);

pub const NOT_CHOSEN: &str = "No language model chosen: pick one in Settings › Language model";
/// Why it runs on the CPU from the start: integrated graphics have no memory of their own,
/// and the 5 GB it would take there is shared memory the speech models run in.
pub const INTEGRATED: &str = "this computer has integrated graphics only";
const STOPPED: &str = "The language model was stopped while it started";

/// Why complete() got no answer.
#[derive(Debug, Clone)]
pub enum LlmError {
    /// The language model is not running: not started, stopped, still downloading, or
    /// none chosen; an API that cannot answer at all.
    Unavailable(String),
    /// This request failed.
    Failed(String),
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LlmError::Unavailable(m) | LlmError::Failed(m) => f.write_str(m),
        }
    }
}

impl From<LlmError> for String {
    fn from(e: LlmError) -> String {
        e.to_string()
    }
}

/// An API or a CLI that answers in place of the local model.
#[derive(Debug, Clone, PartialEq)]
pub enum Remote {
    Api(Provider),
    Cli(Harness),
}

impl Remote {
    pub fn name(&self) -> String {
        match self {
            Remote::Api(p) => p.name().to_string(),
            Remote::Cli(h) => h.name().to_string(),
        }
    }

    /// The model that writes notes, or answers anything shorter.
    pub fn model(&self, notes: bool) -> String {
        match self {
            Remote::Api(p) => p.model_for(notes).to_string(),
            Remote::Cli(h) => h.model.clone(),
        }
    }

    pub fn notes_tokens(&self) -> Option<usize> {
        match self {
            Remote::Api(p) => p.notes_tokens(),
            Remote::Cli(_) => Some(harness::NOTES_TOKENS),
        }
    }

    pub fn problem(&self) -> Option<String> {
        match self {
            Remote::Api(p) => p.problem(),
            Remote::Cli(h) => h.problem(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Stopped,
    Downloading,
    Starting,
    Ready,
}

struct State {
    phase: Phase,
    server: Option<Arc<Server>>,
    /// stop() calls so far: a start that sees it change gives up
    stops: u64,
    /// while downloading: which file, how far ("Gemma 4 E4B, 40%")
    fetched: String,
    /// the API or CLI that answers instead, if chosen
    remote: Option<Remote>,
    /// without one: the local model may be used (not "none chosen")
    local: bool,
    /// why that API could not answer last time; None once it does
    failure: Option<String>,
}

static STATE: LazyLock<(Mutex<State>, Condvar)> = LazyLock::new(|| {
    (
        Mutex::new(State { phase: Phase::Stopped, server: None, stops: 0, fetched: String::new(), remote: None, local: true, failure: None }),
        Condvar::new(),
    )
});
/// one start at a time
static STARTING: Mutex<()> = Mutex::new(());
/// a download at start-up and a start may both get here
static UNPACKING: Mutex<()> = Mutex::new(());

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.0.lock().unwrap_or_else(|e| e.into_inner())
}

fn changed() {
    STATE.1.notify_all();
}

/// Send every request to `remote`, an API the user holds a key for or a CLI, or to the
/// local model (None), unless `local` is off: then to none. An API taking over stops
/// the local server: its memory is free for the speech models.
pub fn use_provider(remote: Option<Remote>, local: bool) {
    let stop_local = remote.is_some() || !local;
    {
        let mut s = state();
        s.local = local || remote.is_some();
        s.remote = remote;
        s.failure = None;
    }
    changed();
    harness::rest(); // one started ahead was the last choice's
    if stop_local {
        stop();
    }
}

/// A language model is chosen: an API, or the local one.
pub fn chosen() -> bool {
    state().local
}

/// The local model is the one chosen.
pub fn local() -> bool {
    let s = state();
    s.remote.is_none() && s.local
}

pub fn remote() -> Option<Remote> {
    state().remote.clone()
}

/// Why the API in use could not answer its last request; None while it answers.
pub fn failure() -> Option<String> {
    state().failure.clone()
}

fn answered(remote: &Remote, failure: Option<String>) {
    let mut s = state();
    if s.remote.as_ref() == Some(remote) {
        // not one chosen since
        s.failure = failure;
    }
}

/// The model that writes `notes`, or answers anything shorter, as the user knows it:
/// "Gemma 4 E4B", "claude-haiku-5-5 · Anthropic", "haiku · Claude Code".
pub fn name(notes: bool) -> String {
    match remote() {
        None if chosen() => model().name.clone(),
        None => "no language model".into(),
        Some(r) => match r.model(notes) {
            model if model.is_empty() => r.name(),
            model => format!("{model} · {}", r.name()),
        },
    }
}

fn exe() -> PathBuf {
    let folder = crate::paths::data_dir().join("llama.cpp").join(BUILD);
    if cfg!(windows) {
        folder.join("llama-server.exe")
    } else {
        folder.join(format!("llama-{BUILD}")).join("llama-server")
    }
}

/// Everything start() needs is here: it starts in seconds, not after a download.
pub fn downloaded() -> bool {
    exe().exists() && catalog::downloaded(model())
}

pub type Progress<'a> = &'a dyn Fn(&Spec, u64, u64);

/// Fetch what start() needs without starting it.
pub fn download(progress: Progress) -> Result<(), String> {
    if !chosen() {
        return Err(NOT_CHOSEN.into());
    }
    runtime(&|done, total| progress(&RUNTIME, done, total))?;
    catalog::ensure(model(), &|done, total| progress(model(), done, total))?;
    Ok(())
}

/// llama-server of the pinned build, downloaded and unpacked on first use.
pub fn runtime(progress: &dyn Fn(u64, u64)) -> Result<PathBuf, String> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    if os != "windows" && !RUNTIMES.iter().any(|r| r.0 == os && r.1 == arch) {
        return Err(format!("The language model does not run on this computer ({arch})"));
    }
    let exe = exe();
    let _one = UNPACKING.lock().unwrap_or_else(|e| e.into_inner());
    if !exe.exists() {
        unpack(&crate::paths::data_dir().join("llama.cpp").join(BUILD), progress)?;
    }
    Ok(exe)
}

fn unpack(folder: &Path, progress: &dyn Fn(u64, u64)) -> Result<(), String> {
    let archive = catalog::ensure(&RUNTIME, progress)?;
    let part = folder.with_file_name(format!("{BUILD}.part"));
    let _ = std::fs::remove_dir_all(&part);
    std::fs::create_dir_all(&part).map_err(|e| e.to_string())?;
    let file = std::fs::File::open(&archive).map_err(|e| e.to_string())?;
    if archive.extension().is_some_and(|e| e == "zip") {
        let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("{}: {e}", archive.display()))?;
        zip.extract(&part).map_err(|e| format!("{}: {e}", archive.display()))?;
    } else {
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
        tar.set_preserve_permissions(true);
        tar.unpack(&part).map_err(|e| format!("{}: {e}", archive.display()))?;
    }
    let _ = std::fs::remove_dir_all(folder);
    std::fs::rename(&part, folder).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&archive);
    Ok(())
}

/// Threads of a server on the processor, to write and to read the prompt, of its physical
/// `cores`. Writing waits on memory, not arithmetic: past ~8 threads it only gets slower.
/// Reading is arithmetic: every core but one or two, which are the speech models'.
fn cpu_threads(cores: usize) -> (usize, usize) {
    let read = cores.saturating_sub(if cores < 8 { 1 } else { 2 }).max(1);
    (read.min(8), read)
}

/// One llama-server process: `exe` serving the GGUF `model`, its output in `log`.
/// On the GPU, or on the CPU if `cpu` says why not (the log then keeps the GPU's try).
pub struct Server {
    url: String,
    key: String,
    log: PathBuf,
    pub cpu: Option<String>,
    process: Mutex<Child>,
    #[cfg(unix)]
    leash: Mutex<Option<Child>>,
}

impl Server {
    fn new(exe: &Path, model: &Path, log: &Path, cpu: Option<String>) -> Result<Server, String> {
        // a free port; llama-server binds it right after
        let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
        // in the environment: other programs can read command lines
        let key: String = (0..32).map(|_| char::from(b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"[rand::random::<u8>() as usize % 62])).collect();
        let mut args: Vec<String> = vec!["-m".into(), model.to_string_lossy().into(), "--host".into(), "127.0.0.1".into(), "--port".into(), port.to_string()];
        if cpu.is_some() {
            args.extend(["--device".into(), "none".into()]); // no GPU at all (-ngl 0 would still offload big batches)
        } else {
            // Every layer in VRAM. llama.cpp cannot fit them to what is free: on Windows,
            // Vulkan reports the same free memory whatever other apps hold.
            args.extend(["-ngl".into(), "all".into()]);
        }
        let (write, read) = if cpu.is_some() {
            // Threads that wait must not spin: speech recognition runs on this processor too.
            args.extend(["--poll".into(), "0".into()]);
            cpu_threads(crate::system::cores())
        } else {
            let all = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(8);
            (all.min(8), all)
        };
        args.extend(["-t".into(), write.to_string(), "-tb".into(), read.to_string()]);
        // A polished dictation is mostly the dictation again: guess the next tokens from
        // what the prompt already has and check a few at once. 20-30% faster.
        args.extend(["--spec-type", "ngram-simple", "--spec-ngram-simple-size-n", "3", "--spec-ngram-simple-size-m", "16"].map(String::from));
        args.extend(["-c".into(), CONTEXT.to_string(), "-np".into(), SLOTS.to_string(), "-kvu".into(), "--reasoning".into(), "off".into(), "--no-ui".into()]);
        // No copies of old prompts in memory: up to 8 GB of them by default, and none of
        // Subtle's requests starts like the one before it. When the pool is full, the slots
        // at rest are emptied without them just the same.
        args.extend(["--cache-ram".into(), "0".into()]);
        let out = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(cpu.is_some())
            .truncate(cpu.is_none())
            .open(log)
            .map_err(|e| format!("{}: {e}", log.display()))?;
        let err = out.try_clone().map_err(|e| e.to_string())?;
        let mut command = Command::new(exe);
        command.args(&args).env("LLAMA_API_KEY", &key).stdin(Stdio::null()).stdout(out).stderr(err);
        if let Some(dir) = exe.parent() {
            command.current_dir(dir);
        }
        crate::system::no_window(&mut command);
        let child = command.spawn().map_err(|e| format!("llama-server: {e}"))?;
        #[cfg(windows)]
        let child = crate::system::tie_to_us(child)?;
        #[cfg(unix)]
        let leash = {
            // ends it when its stdin closes: when stop() does that, or Subtle ends, however it does
            use std::os::unix::process::CommandExt;
            Command::new("/bin/sh")
                .args(["-c", &format!("read _; kill -9 {}", child.id())])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
                .ok()
        };
        Ok(Server {
            url: format!("http://127.0.0.1:{port}"),
            key,
            log: log.to_path_buf(),
            cpu,
            process: Mutex::new(child),
            #[cfg(unix)]
            leash: Mutex::new(leash),
        })
    }

    fn exited(&self) -> Option<String> {
        match self.process.lock().unwrap().try_wait() {
            Ok(Some(status)) => Some(status.code().map_or("killed".into(), |c| c.to_string())),
            _ => None,
        }
    }

    pub fn running(&self) -> bool {
        self.exited().is_none()
    }

    fn wait_ready(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(code) = self.exited() {
                return Err(format!("llama-server exited ({code}): {}", self.last_words()));
            }
            let health = crate::net::send(true, Duration::from_secs(2), |client| client.get(format!("{}/health", self.url)));
            if health.is_ok_and(|r| r.status().is_success()) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(250)); // not listening yet, or 503 while the model loads
        }
        Err(format!("llama-server did not start in {} s", timeout.as_secs()))
    }

    /// The last line the server wrote: why it stopped.
    pub fn last_words(&self) -> String {
        match std::fs::read(&self.log) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                text.trim().lines().last().map(str::to_string).unwrap_or_else(|| "no output".into())
            }
            Err(_) => "no log".into(),
        }
    }

    fn stop(&self) {
        #[cfg(unix)]
        if let Some(mut leash) = self.leash.lock().unwrap().take() {
            // first: the server's process id may become another's
            let _ = leash.kill();
            let _ = leash.wait();
        }
        let mut process = self.process.lock().unwrap();
        let _ = process.kill(); // nothing to save: the model is read-only
        let _ = process.wait();
    }
}

/// Download what is missing, start the server and wait until it answers. Returns at
/// once if it runs already, or an API answers instead. Unavailable if stop() came
/// meanwhile, Failed if it could not start (NOT_CHOSEN when none is chosen).
pub fn start(progress: Progress) -> Result<(), LlmError> {
    if remote().is_some() {
        return Ok(());
    }
    if !chosen() {
        return Err(LlmError::Failed(NOT_CHOSEN.into()));
    }
    let _one = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    let (crashed, stops) = {
        let mut s = state();
        if s.phase == Phase::Ready && s.server.as_ref().is_some_and(|srv| srv.running()) {
            return Ok(());
        }
        let here = downloaded();
        let crashed = s.server.take();
        s.phase = if here { Phase::Starting } else { Phase::Downloading };
        s.fetched.clear();
        (crashed, s.stops)
    };
    changed();
    if let Some(crashed) = crashed {
        crashed.stop();
    }
    if let Err(e) = launch(stops, progress) {
        let server = {
            let mut s = state();
            if s.stops != stops {
                // stop() came meanwhile and set the state
                return Err(LlmError::Unavailable(STOPPED.into()));
            }
            s.phase = Phase::Stopped;
            s.server.take()
        };
        changed();
        if let Some(server) = server {
            server.stop();
        }
        // it crashed on its first prompt: a failed start, not a stop
        return Err(LlmError::Failed(e.to_string()));
    }
    Ok(())
}

fn launch(stops: u64, progress: Progress) -> Result<(), LlmError> {
    let exe = runtime(&|done, total| fetching(&RUNTIME, done, total, progress)).map_err(LlmError::Failed)?;
    let file = catalog::ensure(model(), &|done, total| fetching(model(), done, total, progress)).map_err(LlmError::Failed)?;
    let cpu = crate::system::integrated_graphics().then(|| INTEGRATED.to_string());
    if let Err(e) = serve(stops, &exe, &file, cpu.clone()) {
        let failed = state().server.clone();
        let Some(failed) = failed.filter(|f| cpu.is_none() && !f.running()) else {
            return Err(e); // on the CPU already, stopped meanwhile, or it hangs
        };
        // It exited on the GPU: mostly no room left there after the speech models.
        // The CPU is slower, but it has the memory.
        serve(stops, &exe, &file, Some(failed.last_words()))?;
    }
    {
        let mut s = state();
        if s.stops != stops {
            return Err(LlmError::Unavailable(STOPPED.into()));
        }
        s.phase = Phase::Ready;
    }
    changed();
    Ok(())
}

fn fetching(spec: &Spec, done: u64, total: u64, progress: Progress) {
    state().fetched = format!("{}, {}%", spec.name, done * 100 / total.max(1));
    progress(spec, done, total);
}

/// Launch a server on the GPU (or the CPU, `cpu` saying why) and wait until it answers.
fn serve(stops: u64, exe: &Path, file: &Path, cpu: Option<String>) -> Result<(), LlmError> {
    let server = {
        let mut s = state();
        if s.stops != stops {
            return Err(LlmError::Unavailable(STOPPED.into()));
        }
        s.phase = Phase::Starting;
        let server = Arc::new(Server::new(exe, file, &crate::paths::data_dir().join("llama-server.log"), cpu).map_err(LlmError::Failed)?);
        s.server = Some(server.clone());
        server
    };
    changed();
    server.wait_ready(START_TIMEOUT).map_err(LlmError::Failed)?;
    // A prompt as long as a real one: the first one compiles the GPU kernels for it, which takes seconds.
    ask(&server, "Reply with the last word.", &"The quick brown fox jumps over the lazy dog. ".repeat(15), 4, 0.0, Duration::from_secs(120), None)?;
    Ok(())
}

/// How often what is still being said may be translated: a graphics card here is free, a
/// request elsewhere counts against a plan or costs money. None: not at all, where a line
/// would wait for the draft.
const DRAFTS_LOCAL: Duration = Duration::from_secs(1);
const DRAFTS_REMOTE: Duration = Duration::from_secs(3);

pub fn draft_pace() -> Option<Duration> {
    (chosen() && crate::translate::at_once() > 1).then(|| if local() { DRAFTS_LOCAL } else { DRAFTS_REMOTE })
}

/// A CLI that answers may be asked soon, `at_once` requests together: have it started.
/// Nothing for the others.
pub fn warm(at_once: usize) {
    if let Some(Remote::Cli(h)) = remote() {
        harness::prepare(&h, at_once);
        if remote() != Some(Remote::Cli(h)) {
            harness::rest(); // another was chosen meanwhile
        }
    }
}

/// Stop the local server, or the start under way (an API in use stays), and the CLI
/// process that waits for a request. Safe to call any time.
pub fn stop() {
    harness::rest();
    let server = {
        let mut s = state();
        s.phase = Phase::Stopped;
        s.stops += 1;
        s.server.take()
    };
    changed();
    if let Some(server) = server {
        server.stop();
    }
}

/// complete() answers now: an API is chosen, or the local server is up.
pub fn running() -> bool {
    let s = state();
    s.remote.is_some() || (s.phase == Phase::Ready && s.server.as_ref().is_some_and(|srv| srv.running()))
}

/// Why the running server is on the CPU: INTEGRATED, or the GPU's last words. None on the GPU.
pub fn on_cpu() -> Option<String> {
    let s = state();
    if s.phase == Phase::Ready {
        s.server.as_ref().and_then(|srv| srv.cpu.clone())
    } else {
        None
    }
}

/// The local model answers, but on the processor, too slowly to follow a meeting line by
/// line: it runs there, or will.
pub fn slow() -> bool {
    local() && (on_cpu().is_some() || crate::system::integrated_graphics())
}

/// Options of one request: the local model takes `max_tokens` and `temperature`, an API
/// takes `effort` instead (its models may think first, which no cap sized to the answer
/// leaves room for, and reasoning models reject a temperature).
pub struct Ask<'a> {
    pub max_tokens: u32,
    pub temperature: f32,
    pub timeout: Duration,
    pub schema: Option<&'a Value>,
    /// how hard a reasoning model thinks ("low" for a sentence, "medium" for notes; None: its default)
    pub effort: Option<&'a str>,
    /// Notes on a meeting, which are worth an API's larger model (cloud::Preset::quick)
    pub notes: bool,
}

impl Default for Ask<'_> {
    fn default() -> Self {
        Ask { max_tokens: 512, temperature: 0.2, timeout: Duration::from_secs(60), schema: None, effort: Some("low"), notes: false }
    }
}

/// The model's answer to `user` under the instructions in `system` (which may be
/// empty). With a JSON `schema` the answer is JSON shaped by it (llama.cpp turns it into
/// a grammar). Waits up to `timeout` for a server that is still starting; Unavailable
/// when none is running, or while it downloads: that takes minutes on a slow link.
pub fn complete(system: &str, user: &str, options: &Ask) -> Result<String, LlmError> {
    let (remote, local_ok) = {
        let s = state();
        (s.remote.clone(), s.local)
    };
    if !local_ok {
        return Err(LlmError::Unavailable(NOT_CHOSEN.into()));
    }
    if let Some(remote) = remote {
        let answer = match &remote {
            Remote::Api(p) => cloud::ask(&p.asked(options.notes), system, user, options.schema, options.effort, options.timeout),
            Remote::Cli(h) => harness::ask(h, system, user, options.schema, options.effort, options.timeout),
        };
        return match answer {
            Ok(text) => {
                answered(&remote, None);
                Ok(text)
            }
            Err(AskError::Unreachable(e)) => {
                answered(&remote, Some(e.clone()));
                Err(LlmError::Unavailable(e))
            }
            Err(AskError::Failed(e)) => Err(LlmError::Failed(e)),
        };
    }
    let server = {
        let s = state();
        if s.phase == Phase::Downloading {
            return Err(LlmError::Unavailable(if s.fetched.is_empty() {
                "Downloading the language model".into()
            } else {
                format!("Downloading the language model ({})", s.fetched)
            }));
        }
        let (s, wait) = STATE.1.wait_timeout_while(s, options.timeout, |s| s.phase == Phase::Starting).unwrap_or_else(|e| e.into_inner());
        if wait.timed_out() && s.phase == Phase::Starting {
            return Err(LlmError::Unavailable("The language model is still loading".into()));
        }
        if s.phase == Phase::Ready { s.server.clone() } else { None }
    };
    let Some(server) = server else {
        return Err(LlmError::Unavailable("The language model is not running".into()));
    };
    ask(&server, system, user, options.max_tokens, options.temperature, options.timeout, options.schema)
}

fn ask(server: &Server, system: &str, user: &str, max_tokens: u32, temperature: f32, timeout: Duration, schema: Option<&Value>) -> Result<String, LlmError> {
    let mut body = json!({
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
        "max_tokens": max_tokens,
        "temperature": temperature,
        "stream": false,
    });
    if let Some(schema) = schema {
        body["response_format"] = json!({"type": "json_schema", "json_schema": {"name": "answer", "schema": schema}});
    }
    let response = crate::net::send(true, timeout, |client| {
        client
            .post(format!("{}/v1/chat/completions", server.url))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", server.key))
            .body(body.to_string())
    });
    let response = match response {
        Ok(r) => r,
        Err(e) => {
            // It was stopped, or it crashed: a crash drops the connection a moment before the
            // process ends. One that ran out of time tells by itself: it is slow, not gone.
            for _ in 0..if e.is_timeout() { 1 } else { 40 } {
                if !server.running() {
                    return Err(LlmError::Unavailable(format!("The language model stopped: {}", server.last_words())));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            return Err(LlmError::Unavailable(format!("The language model does not answer: {}", cloud::describe(&e))));
        }
    };
    let status = response.status();
    let text = response.text().unwrap_or_default();
    let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        let reason = parsed["error"]["message"].as_str().map(str::to_string).unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return Err(LlmError::Failed(format!("Language model: {reason}")));
    }
    match parsed["choices"][0]["message"]["content"].as_str() {
        Some(content) => Ok(content.trim().to_string()),
        None => Err(LlmError::Failed("The language model returned no text".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_processor_keeps_cores_for_speech() {
        assert_eq!(cpu_threads(1), (1, 1));
        assert_eq!(cpu_threads(4), (3, 3));
        assert_eq!(cpu_threads(8), (6, 6));
        assert_eq!(cpu_threads(14), (8, 12));
    }
}
