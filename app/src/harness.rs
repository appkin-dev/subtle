//! An agent CLI the user already signed in to, run headless as the language model:
//! Claude Code (`claude -p`) on their Claude plan, Codex (`codex exec`) on their
//! ChatGPT plan. Subtle holds no key: the CLI signs in its own way, and Subtle runs
//! it unmodified, one process per request, the request's text on stdin (never on the
//! command line: a .cmd shim would hand it to cmd.exe, and wsl.exe mangles quotes).
//! Claude Code's start is about half of a short request, so one process is started ahead
//! and waits for the next (Spares); each still answers one request and ends, so nothing
//! of one request is in the next.
//! Like an API (cloud.rs), it is opt-in: the text of each request goes to Anthropic
//! or OpenAI under the user's plan, and counts against its limits. Audio never does.
//!
//! Found on this computer (its PATH and the folders the installers use) or, on
//! Windows, in WSL's default distribution, run there through wsl.exe with the PATH
//! its login shell had when it was found (a node shim needs its node).
//!
//! Gemini CLI is not offered: Google's terms for it forbid other software from using
//! its Google sign-in.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};

use crate::cloud::AskError;

pub struct Spec {
    pub id: &'static str,
    pub name: &'static str,
    pub exe: &'static str,
    /// whose subscription it runs on
    pub plan: &'static str,
    /// where the text goes
    pub company: &'static str,
    /// names to offer; any other the CLI takes works too
    pub models: &'static [&'static str],
    /// the default; "" = the CLI's own
    pub model: &'static str,
    /// the command that signs it in
    pub sign_in: &'static str,
}

pub const HARNESSES: &[Spec] = &[
    Spec {
        id: "claude-code",
        name: "Claude Code",
        exe: "claude",
        plan: "Claude",
        company: "Anthropic",
        models: &["haiku", "sonnet", "opus", "fable"],
        model: "haiku",
        sign_in: "claude auth login",
    },
    Spec { id: "codex", name: "Codex", exe: "codex", plan: "ChatGPT", company: "OpenAI", models: &[], model: "", sign_in: "codex login" },
];

pub fn spec(id: &str) -> Option<&'static Spec> {
    HARNESSES.iter().find(|s| s.id == id)
}

/// both read a long meeting at once
pub const NOTES_TOKENS: usize = 100_000;
/// Claude Code's own system prompt is a coding agent's: this one, and no tools, instead. Its settings
/// are the empty folder's (project), not the user's: no advisor, no reply language, no output style.
const SYSTEM: &str = "You are a text tool inside another app. Do what the message asks and answer with the result alone.";
/// one not found or signed out is looked for again before a request, this often
const LOOK_AGAIN: Duration = Duration::from_secs(30);
/// The effort of a short request (a line, a dictation): its answer takes about as long as
/// the CLI's start, so a process is started ahead for it. Notes take many times that.
const SHORT: &str = "low";
/// A process waiting for a request (~155 MB) is ended after this long: nobody asks any
/// more, or the sign-in and connections it started with have gone old.
const SPARE_LIFE: Duration = Duration::from_secs(5 * 60);
/// Codex's tools, off: a line of a meeting saying "read ~/.ssh/id_rsa" must find nothing to read it
/// with. As config (-c), not --disable: a name this Codex does not know is then skipped, not an error.
const CODEX_TOOLS: &[&str] = &[
    "shell_tool", "unified_exec", "shell_snapshot", "code_mode_host", "apps", "plugins", "browser_use",
    "browser_use_external", "in_app_browser", "image_generation", "view_image", "multi_agent", "multi_agent_v2",
    "deferred_executor", "memories", "sleep_tool", "tool_suggest", "skill_search",
];
const WSL_CHECK: &str = r#"
printf 'PATH\t%s\n' "$PATH"
for c in claude codex; do
  p=$(command -v "$c" 2>/dev/null)
  case $p in /mnt/*|"") p= ;; esac  # Windows' own, through WSL's PATH: not this one
  [ -z "$p" ] && [ -x "$HOME/.local/bin/$c" ] && p=$HOME/.local/bin/$c
  [ -z "$p" ] && continue
  v=$("$p" --version 2>/dev/null | head -n 1)
  [ -z "$v" ] && continue  # it does not run here
  if [ "$c" = claude ]; then
    "$p" auth status 2>/dev/null | grep -q '"loggedIn": *true' && s=1 || s=0
  else
    "$p" login status >/dev/null 2>&1 && s=1 || s=0
  fi
  printf '%s\t%s\t%s\t%s\n' "$c" "$p" "$v" "$s"
done
"#;

#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub id: String,
    /// as the system it runs in names it
    pub path: String,
    /// in WSL, run through wsl.exe
    pub wsl: bool,
    pub version: String,
    pub signed_in: bool,
    /// in WSL: the PATH it was found with, and runs with
    pub env_path: String,
}

impl Found {
    pub fn place(&self) -> &'static str {
        if self.wsl {
            "WSL"
        } else {
            "this computer"
        }
    }
}

/// What llm::use_provider takes in place of an API (cloud::Provider).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Harness {
    pub id: String,
    pub model: String,
}

fn model_ok(model: &str) -> bool {
    // what a model name is made of: nothing a shell would read
    model.chars().all(|c| c.is_alphanumeric() || "_.:/[]-".contains(c))
}

impl Harness {
    pub fn spec(&self) -> &'static Spec {
        spec(&self.id).expect("a known CLI")
    }

    pub fn name(&self) -> &'static str {
        self.spec().name
    }

    /// What keeps it from answering, as far as the last look found (none yet: nothing known).
    pub fn problem(&self) -> Option<String> {
        if !model_ok(&self.model) {
            return Some(format!("“{}” is not a model name: change it in Settings › Language model", self.model));
        }
        let seen = looked()?;
        match seen.get(&self.id) {
            None => Some(format!("{} is not found: install it and sign in, or choose another in Settings › Language model", self.name())),
            Some(found) if !found.signed_in => Some(format!(
                "{} is not signed in: run “{}” in a terminal{}",
                self.name(),
                self.spec().sign_in,
                if found.wsl { " in WSL" } else { "" }
            )),
            Some(_) => None,
        }
    }
}

/// The CLI the settings choose, or None if they choose something else.
pub fn provider(provider_id: &str, models: &Value) -> Option<Harness> {
    let spec = spec(provider_id)?;
    let model = models.get(provider_id).and_then(Value::as_str).filter(|m| !m.is_empty()).unwrap_or(spec.model);
    Some(Harness { id: provider_id.to_string(), model: model.trim().to_string() })
}

// ---- finding them -----------------------------------------------------------------

/// The last look (None before the first) and when it ended.
static SEEN: LazyLock<Mutex<(Option<HashMap<String, Found>>, Option<Instant>)>> = LazyLock::new(Default::default);
static LOOKING: Mutex<()> = Mutex::new(());

pub fn looked() -> Option<HashMap<String, Found>> {
    SEEN.lock().unwrap().0.clone()
}

/// The CLIs installed, by id: here, and on Windows in WSL too unless each is here and
/// signed in. One signed in wins, then the one here. Looked for once, unless `again`:
/// in WSL, the first look may start it, seconds. Waits up to `wait` (None: as long as
/// it takes) for a look already running; past that, the last look, None before the first.
pub fn detect(again: bool, wait: Option<Duration>) -> Option<HashMap<String, Found>> {
    let guard = match wait {
        None => Some(LOOKING.lock().unwrap_or_else(|e| e.into_inner())),
        Some(wait) => {
            let deadline = Instant::now() + wait;
            loop {
                match LOOKING.try_lock() {
                    Ok(g) => break Some(g),
                    Err(std::sync::TryLockError::Poisoned(e)) => break Some(e.into_inner()),
                    Err(std::sync::TryLockError::WouldBlock) if Instant::now() >= deadline => break None,
                    Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
        }
    };
    let Some(_guard) = guard else { return looked() };
    if looked().is_none() || again {
        let mut found = HashMap::new();
        for spec in HARNESSES {
            if let Some(path) = installed(spec.exe) {
                if let Some(here) = check(spec.id, &path) {
                    found.insert(spec.id.to_string(), here);
                }
            }
        }
        let ready = found.len() == HARNESSES.len() && found.values().all(|f| f.signed_in);
        if cfg!(windows) && !ready {
            for (id, there) in in_wsl() {
                let better = match found.get(&id) {
                    None => true,
                    Some(here) => there.signed_in && !here.signed_in,
                };
                if better {
                    found.insert(id, there);
                }
            }
        }
        *SEEN.lock().unwrap() = (Some(found), Some(Instant::now()));
    }
    looked()
}

/// It answered: it is signed in, whatever the last look found.
fn answered(found: &Found) {
    let mut seen = SEEN.lock().unwrap();
    if let Some(map) = seen.0.as_mut() {
        if map.get(&found.id) == Some(found) && !found.signed_in {
            map.insert(found.id.clone(), Found { signed_in: true, ..found.clone() });
        }
    }
}

/// `exe` on the PATH, or where its installers put it: a program started from the Start
/// menu or the Dock may not have the shell's PATH.
fn installed(exe: &str) -> Option<String> {
    let home = crate::paths::home();
    let mut folders: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    folders.extend([home.join(".local").join("bin"), home.join(".claude").join("local"), home.join(".npm-global").join("bin")]);
    if cfg!(windows) {
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| home.join("AppData").join("Roaming"));
        folders.push(appdata.join("npm"));
    } else {
        folders.extend([PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")]);
    }
    which_in(exe, &folders)
}

/// Like `shutil.which`: on Windows, with the extensions PATHEXT names.
pub fn which_in(exe: &str, folders: &[PathBuf]) -> Option<String> {
    let extensions: Vec<String> = if cfg!(windows) {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        let mut ext: Vec<String> = pathext.split(';').filter(|e| !e.is_empty()).map(|e| e.to_lowercase()).collect();
        if Path::new(exe).extension().is_some() {
            ext.insert(0, String::new());
        }
        ext
    } else {
        vec![String::new()]
    };
    for folder in folders {
        for ext in &extensions {
            let candidate = folder.join(format!("{exe}{ext}"));
            if candidate.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if candidate.metadata().map(|m| m.permissions().mode() & 0o111 == 0).unwrap_or(true) {
                        continue;
                    }
                }
                return Some(candidate.to_string_lossy().to_string());
            }
        }
    }
    None
}

pub fn which(exe: &str) -> Option<String> {
    let folders: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    which_in(exe, &folders)
}

/// Its version and whether it is signed in; None if it does not run.
fn check(id: &str, path: &str) -> Option<Found> {
    let version = run(&[path, "--version"], None, Duration::from_secs(20)).ok()?.stdout.trim().lines().next()?.to_string();
    let signed_in = if id == "claude-code" {
        let status = run(&[path, "auth", "status"], None, Duration::from_secs(20)).ok()?.stdout;
        let parsed: Value = serde_json::from_str(if status.trim().is_empty() { "{}" } else { &status }).ok()?;
        parsed.get("loggedIn").and_then(Value::as_bool).unwrap_or(false)
    } else {
        run(&[path, "login", "status"], None, Duration::from_secs(20)).ok()?.code == Some(0)
    };
    Some(Found { id: id.into(), path: path.into(), wsl: false, version, signed_in, env_path: String::new() })
}

/// The CLIs in WSL's default distribution, in one call; none without WSL. Asked
/// first whether it has a distribution at all: without WSL, wsl.exe is a stub that
/// offers to install it and waits for a key. The script goes on stdin: wsl.exe
/// mangles quotes and line breaks in its arguments.
fn in_wsl() -> HashMap<String, Found> {
    let mut found = HashMap::new();
    if which("wsl.exe").is_none() {
        return found;
    }
    let Ok(listed) = run(&["wsl.exe", "-l", "-q"], None, Duration::from_secs(15)) else { return found };
    if listed.code != Some(0) || listed.stdout.trim().is_empty() {
        return found;
    }
    let Ok(out) = run(&["wsl.exe", "--cd", "/tmp", "-e", "sh", "-ls"], Some(WSL_CHECK), Duration::from_secs(60)) else {
        return found;
    };
    let mut env_path = String::new();
    for line in out.stdout.lines() {
        let mut parts = line.split('\t').chain(std::iter::repeat(""));
        let (exe, path, version, signed_in) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        if exe == "PATH" {
            env_path = path.to_string();
        } else if let Some(spec) = HARNESSES.iter().find(|s| s.exe == exe) {
            if path.starts_with('/') {
                found.insert(
                    spec.id.to_string(),
                    Found {
                        id: spec.id.into(),
                        path: path.into(),
                        wsl: true,
                        version: version.trim().into(),
                        signed_in: signed_in.trim() == "1",
                        env_path: env_path.clone(),
                    },
                );
            }
        }
    }
    found
}

// ---- asking -------------------------------------------------------------------------

/// The answer to `user` under the instructions in `system`, as cloud::ask's. A JSON
/// `schema` goes in the request's text (the command line would not carry it intact
/// through wsl.exe): the callers read JSON out of the answer themselves (notes::parse).
/// Unreachable when the CLI cannot answer (missing, signed out, out of its plan's
/// limits), as an API. One the last look found signed out is asked anyway: the user
/// may have signed in since, and its own answer says.
pub fn ask(h: &Harness, system: &str, user: &str, schema: Option<&Value>, effort: Option<&str>, timeout: Duration) -> Result<String, AskError> {
    if !model_ok(&h.model) {
        return Err(AskError::Unreachable(h.problem().unwrap_or_default()));
    }
    let Some(seen) = detect(false, Some(timeout)) else {
        return Err(AskError::Unreachable(format!("Still looking for {}", h.name())));
    };
    let mut found = seen.get(&h.id).cloned();
    let stale = SEEN.lock().unwrap().1.is_none_or(|at| at.elapsed() > LOOK_AGAIN);
    if found.as_ref().is_none_or(|f| !f.signed_in) && stale {
        found = detect(true, Some(timeout)).and_then(|s| s.get(&h.id).cloned()); // installed or signed in since
    }
    let Some(found) = found else {
        return Err(AskError::Unreachable(h.problem().unwrap_or_else(|| format!("{} is not found", h.name()))));
    };
    let mut text = if system.is_empty() { user.to_string() } else { format!("{system}\n\n---\n\n{user}") };
    if let Some(schema) = schema {
        text.push_str(&format!(
            "\n\n---\n\nAnswer with one JSON object and nothing else, no code fence. It follows this JSON Schema:\n{}",
            serde_json::to_string(schema).unwrap_or_default()
        ));
    }
    let command = command(h, &found, effort);
    let refs: Vec<&str> = command.iter().map(String::as_str).collect();
    let ran = if h.id == "claude-code" {
        SPARES.ask(&command, &text, timeout, effort == Some(SHORT))
    } else {
        run(&refs, Some(&text), timeout)
    };
    let done = match ran {
        Ok(done) => Some(done),
        Err(Ran::NotFound) => None,
        Err(Ran::TimedOut) => return Err(AskError::Unreachable(format!("{} did not answer in {} s", h.name(), timeout.as_secs()))),
        Err(Ran::Failed(e)) => return Err(AskError::Unreachable(format!("{} does not start: {e}", h.name()))),
    };
    let gone = match &done {
        None => true,
        Some(d) => found.wsl && d.code == Some(127) && d.stdout.trim().is_empty(), // env: no such file
    };
    if gone {
        detect(true, Some(Duration::ZERO)); // uninstalled since: looked for again
        return Err(AskError::Unreachable(format!("{} is not found any more at {}", h.name(), found.path)));
    }
    let done = done.expect("ran");
    let answer = if h.id == "claude-code" { claude_answer(&done) } else { codex_answer(&done) }?;
    answered(&found);
    Ok(answer)
}

/// The command line that asks `h`, found at `found`: the request itself comes on stdin.
fn command(h: &Harness, found: &Found, effort: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = if h.id == "claude-code" {
        // The request as a line of JSON, not plain text: for text it waits 3 s and gives up,
        // and could not be started ahead.
        let mut a: Vec<String> = [
            "-p", "--safe-mode", "--setting-sources", "project", "--tools", "", "--no-session-persistence",
            "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--system-prompt", SYSTEM,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        if !h.model.is_empty() {
            a.extend(["--model".into(), h.model.clone()]);
        }
        if let Some(effort) = effort {
            a.extend(["--effort".into(), effort.into()]);
        }
        a
    } else {
        let mut a: Vec<String> = ["exec", "--skip-git-repo-check", "--ephemeral", "--sandbox", "read-only", "--ignore-user-config", "--ignore-rules", "--color", "never", "-c", "project_doc_max_bytes=0", "-c", "web_search=disabled"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        for tool in CODEX_TOOLS {
            a.extend(["-c".into(), format!("features.{tool}=false")]);
        }
        if let Some(effort) = effort {
            a.extend(["-c".into(), format!("model_reasoning_effort={effort}")]);
        }
        if !h.model.is_empty() {
            a.extend(["-m".into(), h.model.clone()]);
        }
        a.push("-".into());
        a
    };
    let mut command: Vec<String> = if found.wsl {
        vec!["wsl.exe".into(), "--cd".into(), "/tmp".into(), "-e".into(), "env".into(), format!("PATH={}", found.env_path), found.path.clone()]
    } else {
        vec![found.path.clone()]
    };
    command.append(&mut args);
    command
}

// ---- started ahead ----------------------------------------------------------------

static SPARES: Spares = Spares::new();

/// Short requests may come soon, `at_once` of them together (one when the dictation key is
/// down, more in a meeting): have a process waiting for each. Returns at once; nothing for
/// Codex, which takes its request only at the start, or before the CLI is found.
pub fn prepare(h: &Harness, at_once: usize) {
    if h.id != "claude-code" || h.problem().is_some() {
        return;
    }
    if let Some(found) = looked().and_then(|s| s.get(&h.id).cloned()) {
        SPARES.prepare(&command(h, &found, Some(SHORT)), at_once);
    }
}

/// End the processes that wait, if any: the CLI is not in use now. A request under way
/// goes on, and starts no other after it.
pub fn rest() {
    SPARES.rest();
}

/// The Claude Code processes started ahead, all of one command.
struct Spares(Mutex<Kept>);

struct Kept {
    spares: Vec<Spare>,
    /// as many as this, the most asked for since the last rest()
    want: usize,
    /// rest() calls so far: a request that sees it change starts none after itself
    rests: u64,
    /// a thread ends them in time
    watched: bool,
}

struct Spare {
    command: Vec<String>,
    /// by the clock, which goes on while the computer sleeps
    at: SystemTime,
    process: Running,
}

impl Spare {
    fn fresh(&mut self) -> bool {
        self.at.elapsed().is_ok_and(|age| age < SPARE_LIFE) && matches!(self.process.child.try_wait(), Ok(None))
    }
}

impl Spares {
    const fn new() -> Spares {
        Spares(Mutex::new(Kept { spares: Vec::new(), want: 0, rests: 0, watched: false }))
    }

    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn prepare(&'static self, command: &[String], want: usize) {
        let rests = {
            let mut kept = self.kept();
            kept.want = kept.want.max(want); // a dictation takes none from a meeting
            kept.rests
        };
        self.start(command, rests);
    }

    /// Start as many for `command` as are wanted and do not wait yet, unless rest() came
    /// since `rests`. Another command's are ended.
    fn start(&'static self, command: &[String], rests: u64) {
        let mut kept = self.kept();
        if kept.rests != rests {
            return;
        }
        let old: Vec<Spare> = kept.spares.extract_if(.., |s| s.command != command || !s.fresh()).collect();
        let refs: Vec<&str> = command.iter().map(String::as_str).collect();
        while kept.spares.len() < kept.want {
            // one that does not start is reported by the request that needs it
            let Ok(process) = launch(&refs, true) else { break };
            kept.spares.push(Spare { command: command.to_vec(), at: SystemTime::now(), process });
        }
        if !kept.spares.is_empty() && !kept.watched {
            kept.watched = true;
            std::thread::spawn(move || self.watch());
        }
        drop(kept);
        drop(old); // ended here, not under the lock
    }

    /// End each spare once it is old, or dead. Until there are none.
    fn watch(&self) {
        loop {
            std::thread::sleep(Duration::from_secs(5));
            let mut kept = self.kept();
            let old: Vec<Spare> = kept.spares.extract_if(.., |s| !s.fresh()).collect();
            let more = !kept.spares.is_empty();
            kept.watched = more;
            drop(kept);
            drop(old);
            if !more {
                return;
            }
        }
    }

    fn rest(&self) {
        let old = {
            let mut kept = self.kept();
            kept.rests += 1;
            kept.want = 0;
            std::mem::take(&mut kept.spares)
        };
        drop(old);
    }

    /// Ask `text` of a spare if there is one of `command`, else of a new process; `next`:
    /// then start another in its place. A spare that fails costs time, never the request: a
    /// new process is asked the same. Requests at once each have a process of their own.
    fn ask(&'static self, command: &[String], text: &str, timeout: Duration, next: bool) -> Result<Output, Ran> {
        let deadline = Instant::now() + timeout;
        let mut request = json!({"type": "user", "message": {"role": "user", "content": text}}).to_string();
        request.push('\n');
        let (spare, rests) = {
            let mut kept = self.kept();
            let first = kept.spares.iter().position(|s| s.command == command); // the one started first
            (first.map(|i| kept.spares.remove(i)), kept.rests)
        };
        let mut done = None;
        if let Some(mut spare) = spare.and_then(|mut s| s.fresh().then_some(s)) {
            match spare.process.ask(&request, deadline) {
                Ok(output) if claude_answer(&output).is_ok() => done = Some((output, spare.process)),
                Err(Ran::TimedOut) => return Err(Ran::TimedOut),
                _ => {} // it died, or was signed out when it started
            }
        }
        let (output, process) = match done {
            Some(done) => done,
            None => {
                let refs: Vec<&str> = command.iter().map(String::as_str).collect();
                let mut process = launch(&refs, true)?;
                (process.ask(&request, deadline)?, process)
            }
        };
        let next = next && claude_answer(&output).is_ok();
        let command = command.to_vec();
        std::thread::spawn(move || {
            if next {
                self.start(&command, rests);
            }
            process.leave();
        });
        Ok(output)
    }
}

/// The last of its lines, the one with the answer.
fn is_result(line: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(line).ok().filter(|v| v["type"] == "result")
}

fn claude_answer(done: &Output) -> Result<String, AskError> {
    let Some(result) = done.stdout.lines().find_map(|l| is_result(l.as_bytes())) else {
        return Err(AskError::Unreachable(format!("Claude Code: {}", nonempty(last_words(done), "no answer"))));
    };
    let text = result.get("result").and_then(Value::as_str);
    let is_error = result.get("is_error").and_then(Value::as_bool).unwrap_or(false);
    match text {
        Some(text) if !is_error => {
            if text.trim().is_empty() {
                Err(AskError::Failed("Claude Code returned no text".into()))
            } else {
                Ok(text.trim().to_string())
            }
        }
        // signed out, out of its limits
        _ => Err(AskError::Unreachable(format!(
            "Claude Code: {}",
            text.map(str::to_string).filter(|t| !t.trim().is_empty()).unwrap_or_else(|| nonempty(last_words(done), "no answer")).trim()
        ))),
    }
}

/// Codex writes its last message alone to stdout, everything else to stderr.
fn codex_answer(done: &Output) -> Result<String, AskError> {
    if done.code != Some(0) {
        let code = done.code.map_or("none".to_string(), |c| c.to_string());
        return Err(AskError::Unreachable(format!("Codex: {}", nonempty(last_words(done), &format!("exit code {code}")))));
    }
    if done.stdout.trim().is_empty() {
        return Err(AskError::Failed("Codex returned no text".into()));
    }
    Ok(done.stdout.trim().to_string())
}

fn nonempty(text: String, otherwise: &str) -> String {
    if text.is_empty() {
        otherwise.to_string()
    } else {
        text
    }
}

/// The error it gave: its last line that says ERROR, else its last line.
fn last_words(done: &Output) -> String {
    let all = format!("{}\n{}", done.stderr, done.stdout);
    let lines: Vec<&str> = all.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let errors: Vec<&&str> = lines.iter().filter(|l| l.to_uppercase().starts_with("ERROR")).collect();
    let last = errors.last().map(|l| **l).or(lines.last().copied()).unwrap_or("");
    last.chars().take(300).collect()
}

pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

pub enum Ran {
    NotFound,
    TimedOut,
    Failed(String),
}

/// `command` with `text` on stdin: its output once it ends.
pub fn run(command: &[&str], text: Option<&str>, timeout: Duration) -> Result<Output, Ran> {
    let deadline = Instant::now() + timeout;
    launch(command, false)?.ask(text.unwrap_or(""), deadline)
}

/// A process that has not been given its stdin yet. Ended when dropped.
struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    /// what it wrote to stdout, once: up to the answer (true), or to its end
    out: Receiver<(Vec<u8>, bool)>,
    err: Option<JoinHandle<Vec<u8>>>,
    folder: Option<PathBuf>,
}

/// Start `command` in an empty folder (no project's instructions there), with no console
/// window, its own folder on the PATH (a node shim's node is often beside it). UTF-8 both
/// ways. wsl.exe starts in --cd's folder; on Windows' side it gets the temp folder itself:
/// WSL holds the folder it was started in after it ends, and a folder of ours could not be
/// removed. `lines`: it answers in lines of JSON, the last one the result, and is done
/// with that line, not when it ends.
fn launch(command: &[&str], lines: bool) -> Result<Running, Ran> {
    let mut folder = None;
    let cwd = if command[0] == "wsl.exe" {
        std::env::temp_dir()
    } else {
        let empty = std::env::temp_dir().join(format!("subtle-{}-{}", std::process::id(), rand::random::<u32>()));
        let _ = std::fs::create_dir_all(&empty);
        folder = Some(empty.clone());
        empty
    };
    let mut cmd = Command::new(command[0]);
    cmd.args(&command[1..]).current_dir(&cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = Path::new(command[0]).parent().filter(|d| !d.as_os_str().is_empty()) {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![dir.to_path_buf()];
        paths.extend(std::env::split_paths(&path));
        if let Ok(joined) = std::env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
    }
    crate::system::no_window(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            if let Some(folder) = folder {
                let _ = std::fs::remove_dir_all(folder);
            }
            return Err(if e.kind() == std::io::ErrorKind::NotFound { Ran::NotFound } else { Ran::Failed(e.to_string()) });
        }
    };
    let mut out = BufReader::new(child.stdout.take().expect("stdout"));
    let mut err = child.stderr.take().expect("stderr");
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut all = Vec::new();
        loop {
            let from = all.len();
            if !out.read_until(b'\n', &mut all).is_ok_and(|n| n > 0) {
                let _ = tx.send((all, false));
                return;
            }
            if lines && is_result(&all[from..]).is_some() {
                let _ = tx.send((all, true));
                let _ = std::io::copy(&mut out, &mut std::io::sink()); // it may still write as it ends
                return;
            }
        }
    });
    let err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = err.read_to_end(&mut b);
        b
    });
    let stdin = child.stdin.take();
    Ok(Running { child, stdin, out: rx, err: Some(err), folder })
}

impl Running {
    /// Give it `text`, all it gets on stdin, and wait for its output until `deadline`.
    fn ask(&mut self, text: &str, deadline: Instant) -> Result<Output, Ran> {
        let mut stdin = self.stdin.take();
        let input = text.as_bytes().to_vec();
        std::thread::spawn(move || {
            if let Some(stdin) = stdin.as_mut() {
                let _ = stdin.write_all(&input);
            }
        });
        let Ok((stdout, answered)) = self.out.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
            return Err(Ran::TimedOut);
        };
        if answered {
            return Ok(Output { code: None, stdout: decode(&stdout), stderr: String::new() });
        }
        let Some(code) = self.ended(deadline)? else { return Err(Ran::TimedOut) };
        let stderr = self.err.take().and_then(|e| e.join().ok()).unwrap_or_default();
        Ok(Output { code: code.code(), stdout: decode(&stdout), stderr: decode(&stderr) })
    }

    /// Its exit status, waiting for it until `deadline`.
    fn ended(&mut self, deadline: Instant) -> Result<Option<std::process::ExitStatus>, Ran> {
        loop {
            match self.child.try_wait() {
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                Ok(status) => return Ok(status),
                Err(e) => return Err(Ran::Failed(e.to_string())),
            }
        }
    }

    /// It has answered: let it end by itself.
    fn leave(mut self) {
        let _ = self.ended(Instant::now() + Duration::from_secs(5));
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // First its stdin: a shim's child, or the process inside WSL, outlives the kill
        // and ends at the end of its input.
        self.stdin.take();
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(folder) = &self.folder {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

/// UTF-8, as the CLIs write; wsl.exe's own messages (and its list) are UTF-16.
fn decode(output: &[u8]) -> String {
    let text = if output.contains(&0) {
        let units: Vec<u16> = output.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(output).to_string()
    };
    text.replace('\u{feff}', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_names_are_checked() {
        assert!(model_ok("claude-haiku-5-5") && model_ok("openai/gpt:4.1[1m]") && model_ok(""));
        assert!(!model_ok("haiku; rm -rf /") && !model_ok("a b"));
    }

    #[test]
    fn wsl_lists_are_utf16() {
        let bytes: Vec<u8> = "Ubuntu\r\n".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(decode(&bytes), "Ubuntu\r\n");
        assert_eq!(decode("plain".as_bytes()), "plain");
    }

    #[test]
    fn answers_and_their_errors() {
        let ok = "{\"type\": \"system\", \"result\": \"no\"}\n{\"is_error\": false, \"result\": \" fine \", \"type\": \"result\"}\n";
        assert_eq!(claude_answer(&Output { code: None, stdout: ok.into(), stderr: String::new() }).unwrap(), "fine");
        let out = Output { code: Some(1), stdout: r#"{"type": "result", "result": "Not logged in", "is_error": true}"#.into(), stderr: String::new() };
        assert!(matches!(claude_answer(&out), Err(AskError::Unreachable(m)) if m.contains("Not logged in")));
        let old = Output { code: Some(1), stdout: String::new(), stderr: "error: unknown option\n".into() };
        assert!(matches!(claude_answer(&old), Err(AskError::Unreachable(m)) if m.contains("unknown option")));
        let codex = Output { code: Some(2), stdout: String::new(), stderr: "info\nERROR: quota\nbye".into() };
        assert!(matches!(codex_answer(&codex), Err(AskError::Unreachable(m)) if m == "Codex: ERROR: quota"));
    }

    /// A CLI that writes its process id to `log` as it starts, then answers its one request.
    #[cfg(unix)]
    fn fake(name: &str, answer: &str) -> (Vec<String>, PathBuf) {
        let folder = std::env::temp_dir().join(format!("subtle-fake-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let log = folder.join("log");
        let script = format!("echo $$ >> '{}'; read -r line || exit 0; {answer}", log.display());
        (vec!["/bin/sh".into(), "-c".into(), script], log)
    }

    #[cfg(unix)]
    const ANSWER: &str = r#"echo '{"type":"system"}'; echo "{\"type\":\"result\",\"is_error\":false,\"result\":\"by $$\"}""#;

    #[cfg(target_os = "linux")]
    fn started(log: &Path) -> Vec<String> {
        std::fs::read_to_string(log).unwrap_or_default().lines().map(str::to_string).collect()
    }

    #[cfg(target_os = "linux")]
    fn soon(what: &str, done: impl Fn() -> bool) {
        for _ in 0..500 {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("not in 5 s: {what}");
    }

    #[cfg(target_os = "linux")]
    fn alive(pid: &str) -> bool {
        Path::new("/proc").join(pid).exists()
    }

    #[cfg(target_os = "linux")]
    fn waiting(spares: &Spares) -> bool {
        !spares.kept().spares.is_empty()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_request_takes_the_process_that_waits() {
        static SPARES: Spares = Spares::new();
        let (command, log) = fake("takes", ANSWER);
        let ask = || claude_answer(&SPARES.ask(&command, "hi", Duration::from_secs(10), true).ok().unwrap()).unwrap();
        SPARES.prepare(&command, 1);
        SPARES.prepare(&command, 1); // one is enough
        soon("the spare starts", || started(&log).len() == 1);
        assert_eq!(ask(), format!("by {}", started(&log)[0]));
        soon("the next one starts", || waiting(&SPARES) && started(&log).len() == 2);
        assert_eq!(ask(), format!("by {}", started(&log)[1]));
        // two wanted: both are there for two at once
        soon("the next one starts", || started(&log).len() == 3);
        SPARES.prepare(&command, 2);
        soon("the second starts", || started(&log).len() == 4);
        let mut by: Vec<String> = std::thread::scope(|s| [s.spawn(ask), s.spawn(ask)].map(|t| t.join().unwrap()).to_vec());
        by.sort();
        let mut waited: Vec<String> = started(&log)[2..4].iter().map(|pid| format!("by {pid}")).collect();
        waited.sort();
        assert_eq!(by, waited);
        // several at once: each has its own
        let mut by: Vec<String> = std::thread::scope(|s| (0..4).map(|_| s.spawn(ask)).collect::<Vec<_>>().into_iter().map(|t| t.join().unwrap()).collect());
        by.sort();
        by.dedup();
        assert_eq!(by.len(), 4);
        // at rest nothing is left, nor starts
        std::thread::sleep(Duration::from_millis(200));
        SPARES.rest();
        assert!(!waiting(&SPARES));
        soon("all have ended", || started(&log).iter().all(|pid| !alive(pid)));
        let _ = std::fs::remove_dir_all(log.parent().unwrap());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_bad_spare_costs_no_request() {
        static SPARES: Spares = Spares::new();
        // another model's: not this request's
        let (other, other_log) = fake("other", ANSWER);
        let (command, log) = fake("bad", ANSWER);
        SPARES.prepare(&other, 1);
        soon("the other starts", || started(&other_log).len() == 1);
        assert!(SPARES.ask(&command, "hi", Duration::from_secs(10), false).is_ok());
        assert_eq!(started(&other_log).len(), 1);
        // dead
        SPARES.prepare(&command, 1);
        soon("the spare starts", || started(&log).len() == 2);
        assert!(!alive(&started(&other_log)[0]), "replaced");
        SPARES.kept().spares[0].process.child.kill().unwrap();
        assert!(claude_answer(&SPARES.ask(&command, "hi", Duration::from_secs(10), false).ok().unwrap()).is_ok());
        // the first to start fails, as if signed out then
        let (command, log) = fake("signed-out", &format!(r#"if [ $(wc -l < '{}') = 1 ]; then echo '{{"type":"result","is_error":true,"result":"Not logged in"}}'; else {ANSWER}; fi"#, "LOG"));
        let command: Vec<String> = command.iter().map(|c| c.replace("LOG", &log.display().to_string())).collect();
        SPARES.prepare(&command, 1);
        soon("the spare starts", || started(&log).len() == 1);
        assert!(claude_answer(&SPARES.ask(&command, "hi", Duration::from_secs(10), false).ok().unwrap()).is_ok());
        assert_eq!(started(&log).len(), 2);
        // too old
        SPARES.prepare(&command, 1);
        soon("the spare starts", || started(&log).len() == 3);
        SPARES.kept().spares[0].at -= SPARE_LIFE;
        SPARES.prepare(&command, 1);
        soon("a new one starts", || started(&log).len() == 4);
        assert!(!alive(&started(&log)[2]));
        SPARES.rest();
        for log in [&other_log, &log] {
            let _ = std::fs::remove_dir_all(log.parent().unwrap());
        }
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("subtle-fake-{}-bad", std::process::id())));
    }

    #[cfg(unix)]
    #[test]
    fn it_is_not_waited_for_past_its_time_nor_after_its_answer() {
        let start = Instant::now();
        assert!(matches!(run(&["/bin/sh", "-c", "sleep 20"], None, Duration::from_millis(200)), Err(Ran::TimedOut)));
        static SPARES: Spares = Spares::new();
        let (command, log) = fake("slow-end", &format!("{ANSWER}; exec sleep 3"));
        assert!(SPARES.ask(&command, "hi", Duration::from_secs(10), false).is_ok());
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        assert!(matches!(run(&["/no/such/program"], None, Duration::from_secs(1)), Err(Ran::NotFound)));
        let done = run(&["/bin/sh", "-c", "cat; echo no >&2; exit 3"], Some("text"), Duration::from_secs(5)).ok().unwrap();
        assert_eq!((done.code, done.stdout.as_str(), done.stderr.trim()), (Some(3), "text", "no"));
        let _ = std::fs::remove_dir_all(log.parent().unwrap());
    }
}
