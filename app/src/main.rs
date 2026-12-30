//! Subtle: live captions, translation, dictation and meeting notes, on your computer.
//! One program: the window and the tray (shell.rs) around the core (controller.rs),
//! with the speech engines (transcribe.cpp and TinyASR) linked in.
//!
//!     subtle                 the app (in the tray with --hidden)
//!     subtle --browser       the same UI in your browser: prints its address (--port N)
//!     subtle --file a.wav    run a recording through the same pipeline, print to the console
//!                            (--lang de-DE, --to ru|off, --final MODEL, --vocab "A,B", --fast)
//!                            Light: --final tinyasr --lang en-US
//!     subtle --devices       the audio devices (* marks the defaults)
//!     subtle --probe 5       5 s from the speakers and the microphone: how much sound came in
//!     subtle mcp             Claude's read-only view of the meetings (an MCP server on stdio)
//!     subtle --dictate       toggle dictation in the Subtle that runs (a desktop shortcut)
//!     subtle --meeting       start or stop a meeting in the Subtle that runs
//!     subtle --quit          the Subtle that runs saves a running meeting and quits (installers)

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod asr;
mod audio;
mod borrowed;
mod catalog;
mod cleanup;
mod cloud;
mod controller;
mod diarize;
mod draft;
mod dictation;
mod difflib;
mod files;
mod harness;
mod hotkeys;
mod languages;
mod light;
mod llm;
#[macro_use]
mod log;
mod mcp;
mod net;
mod notes;
mod overlay;
mod paths;
mod pipeline;
mod record;
mod replies;
mod resample;
mod rules;
mod segmenter;
mod server;
mod settings;
mod shell;
mod store;
mod system;
mod translate;
mod update;
mod writing;

#[cfg(target_os = "macos")]
mod capture;
#[cfg(not(windows))]
mod keys_other;
#[cfg(windows)]
mod keys_windows;
#[cfg(not(windows))]
mod pill;
#[cfg(windows)]
mod pill_windows;
#[cfg(target_os = "linux")]
mod pulse;

use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Args {
    file: Option<String>,
    fast: bool,
    lang: Option<String>,
    to: Option<String>,
    backend: Option<String>,
    final_model: Option<String>,
    vocab: String,
    devices: bool,
    browser: bool,
    port: u16,
    hidden: bool,
    quit: bool,
    probe: Option<f64>,
    help: bool,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut out = Args { to: Some("ru".into()), ..Default::default() };
    let mut i = 0;
    let value = |i: &mut usize, name: &str| -> Result<String, String> {
        *i += 1;
        args.get(*i).cloned().ok_or_else(|| format!("{name} needs a value"))
    };
    while i < args.len() {
        match args[i].as_str() {
            "--file" => out.file = Some(value(&mut i, "--file")?),
            "--fast" => out.fast = true,
            "--lang" => out.lang = Some(value(&mut i, "--lang")?),
            "--to" => out.to = Some(value(&mut i, "--to")?),
            "--backend" => out.backend = Some(value(&mut i, "--backend")?),
            "--final" => out.final_model = Some(value(&mut i, "--final")?),
            "--vocab" => out.vocab = value(&mut i, "--vocab")?,
            "--devices" => out.devices = true,
            "--browser" => out.browser = true,
            "--port" => out.port = value(&mut i, "--port")?.parse().map_err(|_| "--port takes a number")?,
            "--hidden" => out.hidden = true,
            "--quit" => out.quit = true,
            "--probe" => out.probe = Some(value(&mut i, "--probe")?.parse().map_err(|_| "--probe takes seconds")?),
            "--dictate" | "--meeting" | "--core" => {} // for the Subtle that runs (single instance), or obsolete
            "-h" | "--help" => out.help = true,
            other => return Err(format!("unknown argument: {other} (subtle --help lists them)")),
        }
        i += 1;
    }
    Ok(out)
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.first().map(String::as_str) == Some("mcp") {
        log::catch_panics();
        std::process::exit(mcp::main());
    }
    let args = match parse(&raw) {
        Ok(args) => args,
        Err(e) => {
            system::attach_console();
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let console = args.help || args.devices || args.probe.is_some() || args.file.is_some() || args.browser;
    if console {
        system::attach_console();
    }
    // before anything writes to the data folder (the log does)
    if let Err(e) = paths::migrate_data() {
        if console {
            eprintln!("{e}");
        } else {
            system::alert(&e);
        }
        std::process::exit(1);
    }
    log::catch_panics();
    log::route_native();
    let code = if args.help {
        let usage: Vec<&str> = include_str!("main.rs")
            .lines()
            .take_while(|l| l.starts_with("//!"))
            .map(|l| l.trim_start_matches("//!").strip_prefix(' ').unwrap_or(""))
            .collect();
        println!("{}", usage.join("\n"));
        0
    } else if args.devices {
        list_devices()
    } else if let Some(seconds) = args.probe {
        probe(seconds)
    } else if args.file.is_some() {
        run_file(&args)
    } else if args.browser {
        browser(&args)
    } else {
        log::to_file();
        shell::run(args.hidden, args.quit)
    };
    #[cfg(target_os = "macos")]
    system::end_with(code);
    std::process::exit(code);
}

fn list_devices() -> i32 {
    match audio::list_devices() {
        Ok((found, speakers, mic)) => {
            for d in found {
                let mark = if Some(&d.index) == speakers.as_ref() || Some(&d.index) == mic.as_ref() { "*" } else { " " };
                println!("{mark} {}  ({} ch, {} Hz)", d.label(), d.channels, d.rate);
            }
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// Capture from the default speakers and the mic, as a session would; keep nothing.
fn probe(seconds: f64) -> i32 {
    use audio::Source;
    let (found, speakers, mic) = match audio::list_devices() {
        Ok(listed) => listed,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let speakers = found.iter().find(|d| Some(&d.index) == speakers.as_ref()).cloned();
    let mic = found.iter().find(|d| Some(&d.index) == mic.as_ref()).cloned();
    let Some(speakers) = speakers else {
        println!("No default speakers found; see --devices");
        return 1;
    };
    let mut captures = Vec::new();
    let mut heard = Vec::new();
    for (name, device) in [("meeting", Some(speakers)), ("mic", mic)] {
        let Some(device) = device else { continue };
        let pcm: Arc<std::sync::Mutex<Vec<f32>>> = Arc::default();
        let sink = pcm.clone();
        match audio::DeviceCapture::new(&device, Arc::new(move |chunk: &[f32]| sink.lock().unwrap().extend_from_slice(chunk))) {
            Ok(capture) => {
                if let Err(e) = capture.start() {
                    eprintln!("{}: {e}", device.label());
                    continue;
                }
                captures.push(capture);
                heard.push((name, device.label(), pcm));
            }
            Err(e) => eprintln!("{}: {e}", device.label()),
        }
    }
    std::thread::sleep(Duration::from_secs_f64(seconds));
    for capture in &captures {
        capture.stop();
    }
    for (name, label, pcm) in heard {
        let pcm = pcm.lock().unwrap();
        println!("{name:7} {:5.1}s  RMS {:.4}  {label}", pcm.len() as f64 / asr::SAMPLE_RATE as f64, audio::rms(&pcm));
        if name == "meeting" && pcm.is_empty() {
            println!("No meeting audio: there is none while nothing is playing.");
        }
    }
    0
}

/// A recording through the meeting's pipeline, printed as it goes.
fn run_file(args: &Args) -> i32 {
    use audio::Source;
    let path = std::path::PathBuf::from(args.file.as_deref().unwrap_or_default());
    let mut target = args.to.clone().filter(|t| t != "off");
    if target.is_some() {
        if let Err(e) = llm::start(&|_, _, _| {}) {
            println!("translation off: {e}");
            target = None;
        }
    }
    let pcm = match files::decode(&path, &|_| {}) {
        Ok(pcm) => pcm,
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            return 1;
        }
    };
    let start = Instant::now();
    let settings = settings::Settings::load();
    let final_model = args.final_model.clone().unwrap_or_else(|| settings.speech_model());
    let (language, preferred) = if final_model == light::ID {
        (args.lang.clone().or_else(|| settings.str("speech_language")), settings.strings("preferred_languages"))
    } else {
        (args.lang.clone(), Vec::new())
    };
    let models = Arc::new(asr::Models::new(&final_model, args.backend.as_deref().unwrap_or("auto"), Box::new(|| {})));
    if let Err(e) = models.prepare(language.as_deref(), &preferred) {
        eprintln!("{e}");
        return 1;
    }
    println!("models on {}, final pass: {final_model}, loaded in {:.1}s", models.backend().unwrap_or_default(), start.elapsed().as_secs_f64());
    let start = Instant::now();
    type Said = Vec<(i64, Option<serde_json::Value>, String)>;
    let said: Arc<std::sync::Mutex<Said>> = Arc::default();
    let pending: Arc<std::sync::Mutex<std::collections::HashMap<i64, Instant>>> = Arc::default();
    let (s, p, translating) = (said.clone(), pending.clone(), target.is_some());
    let on_event = Arc::new(move |event: pipeline::Event| {
        let stamp = format!("{:6.2}s", start.elapsed().as_secs_f64());
        match event {
            pipeline::Event::Sentence { id, text, lang, .. } => {
                println!("{stamp}  [{}] {text}", lang.as_deref().unwrap_or("?"));
                s.lock().unwrap().push((id, None, text));
                if translating {
                    p.lock().unwrap().insert(id, Instant::now());
                }
            }
            pipeline::Event::Translation { id, text, error } => {
                let took = p.lock().unwrap().remove(&id).map_or(0.0, |t| t.elapsed().as_secs_f64());
                println!("{stamp}   -> {}  (+{took:.2}s)", text.or(error).unwrap_or_else(|| "(same language)".into()));
            }
            pipeline::Event::Draft(text) if !text.is_empty() => println!("{stamp}   ~> {text}"),
            pipeline::Event::Speaker { id, who } => {
                if let Some(line) = s.lock().unwrap().iter_mut().find(|l| l.0 == id) {
                    line.1 = Some(who.clone());
                }
                println!("{stamp}   #{id} was said by speaker {who}");
            }
            pipeline::Event::Behind(behind) => println!("{stamp}   recognition {}", if behind { "is behind" } else { "has caught up" }),
            pipeline::Event::Error(message) => println!("{stamp}  ERROR {message}"),
            _ => {}
        }
    });
    let capture: Arc<std::sync::Mutex<Option<Arc<audio::FileCapture>>>> = Arc::default();
    let kept = capture.clone();
    let fast = args.fast;
    struct Shared(Arc<audio::FileCapture>);
    impl audio::Source for Shared {
        fn start(&self) -> Result<(), String> {
            self.0.start()
        }
        fn stop(&self) {
            self.0.stop()
        }
    }
    let make: pipeline::MakeSource = Box::new(move |feed| {
        let file = Arc::new(audio::FileCapture::new(pcm, feed, fast));
        *kept.lock().unwrap() = Some(file.clone());
        Ok(Box::new(Shared(file)))
    });
    let vocabulary: Vec<String> = args.vocab.split(',').map(str::trim).filter(|t| !t.is_empty()).map(str::to_string).collect();
    let session = pipeline::LiveSession::new(models, make, language, target, on_event, None, vocabulary, Box::new(Vec::new), Arc::new(|| {}), preferred, Box::new(llm::draft_pace))
        .and_then(|session| session.start().map(|_| session));
    let session = match session {
        Ok(session) => session,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let file = capture.lock().unwrap().clone();
    if let Some(file) = file {
        file.wait_done();
    }
    session.stop();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !pending.lock().unwrap().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    println!("done in {:.1}s\n", start.elapsed().as_secs_f64());
    for (_, speaker, text) in said.lock().unwrap().iter() {
        let who = speaker.as_ref().map_or("?".to_string(), |s| s.as_str().map_or(s.to_string(), str::to_string));
        println!("Speaker {who}: {text}");
    }
    let _ = Shared::stop; // keeps the trait in use on every system
    0
}

/// The UI in a browser: the address is printed; Ctrl+C quits (saving a running meeting).
fn browser(args: &Args) -> i32 {
    let controller = controller::Controller::new(args.backend.as_deref().unwrap_or("auto"));
    let server = match server::Server::start(controller.clone(), args.port) {
        Ok(server) => server,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    controller.boot();
    println!("{}", server.url);
    if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
        let _ = runtime.block_on(tokio::signal::ctrl_c());
    }
    controller.shutdown();
    0
}
