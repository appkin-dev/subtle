//! The models Subtle can use, where they live on disk, and downloading them.
//!
//! Speech models are the GGUF builds Handy publishes (handy-computer on Hugging Face),
//! the language model is Google's own GGUF; all pinned to a revision and checked by
//! SHA-256. Grades are Handy's RU/EN ratings.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

const HF: &str = "https://huggingface.co";

#[derive(Debug, Clone)]
pub struct Spec {
    pub id: String,
    pub name: String,
    /// "live" | "final" | "vad" | "diar" | "llm" | "runtime"
    pub role: &'static str,
    pub repo: String,
    pub revision: String,
    pub file: String,
    pub sha256: String,
    pub size: u64,
    pub about: &'static str,
    /// Handy's grades; "" = language not covered
    pub ru: &'static str,
    pub en: &'static str,
    /// 1-4, Handy's speed bars on a GPU
    pub speed: u8,
    /// download URL when the file is not on Hugging Face
    pub source: String,
}

impl Spec {
    pub fn url(&self) -> String {
        if self.source.is_empty() {
            format!("{HF}/{}/resolve/{}/{}", self.repo, self.revision, self.file)
        } else {
            self.source.clone()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spec(
    id: &str, name: &str, role: &'static str, repo: &str, revision: &str, file: &str, sha256: &str, size: u64,
    about: &'static str, ru: &'static str, en: &'static str, speed: u8,
) -> Spec {
    Spec {
        id: id.into(), name: name.into(), role, repo: repo.into(), revision: revision.into(), file: file.into(),
        sha256: sha256.into(), size, about, ru, en, speed, source: String::new(),
    }
}

pub const LIVE: &str = "nemotron-3.5-asr-streaming-0.6b";
pub const VAD: &str = "silero-vad-v6.2";
pub const DIAR: &str = "nemotron-3-diarization";
pub const DEFAULT_FINAL: &str = "parakeet-ultra";
pub const LLM: &str = "gemma-4-E4B-it";

pub static CATALOG: LazyLock<Vec<Spec>> = LazyLock::new(|| {
    vec![
        spec(LIVE, "Nemotron Streaming 3.5", "live",
             "handy-computer/nemotron-3.5-asr-streaming-0.6b-gguf", "6d44e540bc31b0de1dbe174a3cea87f53a7f22fb",
             "nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf",
             "b94545b313b3223fda7b2857a52681da813935c2127643d1e9ff0c23d988089c", 751094240,
             "Live preview while people speak", "C", "B", 4),
        spec("parakeet-ultra", "Parakeet Ultra", "final",
             "handy-computer/parakeet-ultra-gguf", "39eeb55181f0d354fd934f06e92fd8d5037fed8e",
             "parakeet-ultra-Q8_0.gguf",
             "007a59761e9258779f189df396b50d12b83bb5b79e66df4b955c230d2f2a0a59", 740363168,
             "Best accuracy across 25 European languages, fast", "B+", "A-", 4),
        spec("Qwen3-ASR-1.7B", "Qwen3-ASR 1.7B", "final",
             "handy-computer/Qwen3-ASR-1.7B-gguf", "92282af1610a2db19d66f2bef1e260f5deca782d",
             "Qwen3-ASR-1.7B-Q8_0.gguf",
             "9a0d81792dfea2d5f278b8a63deb3ea6e02139ce42c2301f32ea19c4f77526b7", 2185030624,
             "Most accurate across 30 languages; wants a GPU", "B+", "A", 2),
        spec("parakeet-tdt-0.6b-v3", "Parakeet TDT 0.6B v3", "final",
             "handy-computer/parakeet-tdt-0.6b-v3-gguf", "85ac09ea12fc4b1112fa76810059364bc6adc9de",
             "parakeet-tdt-0.6b-v3-Q8_0.gguf",
             "5859f77944efcd8eafa23a6350731960b2b55b2203df51f319665c807d802cc7", 739508576,
             "Fast and accurate, great overall multilingual pick", "B", "A-", 4),
        spec("whisper-large-v3-turbo", "Whisper Large v3 Turbo", "final",
             "handy-computer/whisper-large-v3-turbo-gguf", "5eaf945c7978e564bae5b28a5b1639dd93c2bfb1",
             "whisper-large-v3-turbo-Q8_0.gguf",
             "b2e30cc286bc9f3aba4db9099fc7403543497c05ce7100d0d83091ddfd25a183", 886381760,
             "100 languages; slow without a GPU", "B+", "A-", 1),
        spec("canary-1b-v2", "Canary 1B v2", "final",
             "handy-computer/canary-1b-v2-gguf", "58d13c2c0102229aad45f7e19a77ddc42b41dd9a",
             "canary-1b-v2-Q8_0.gguf",
             "224f83d1bc487b3303b495a7d6874912fdece93de19d1a04b550829c30a5d289", 1144290016,
             "Accurate small model for European languages", "B", "A-", 3),
        spec("gigaam-v3-e2e-rnnt", "GigaAM v3", "final",
             "handy-computer/gigaam-v3-e2e-rnnt-gguf", "f719d70812344f4d0fb8c11c0887b190501a7465",
             "gigaam-v3-e2e-rnnt-Q8_0.gguf",
             "78d63b47723b7f8d78c6113a6ef983b5a86e2a86f6c273e1f5cb6967b1c4467a", 273724832,
             "Russian only", "B+", "", 4),
        spec(VAD, "Silero VAD", "vad",
             "handy-computer/silero-vad-v6.2-gguf", "97bbd75179f535e4708bccdf61e9278b8b60dfc7",
             "silero-vad-v6.2-F32.gguf",
             "0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6", 1241056, "", "", "", 0),
        spec(DIAR, "Nemotron 3 Diarization", "diar",
             "handy-computer/Nemotron-3-Diarization-gguf", "dfb4385f5adcd8a108821404b787dbf3835b4590",
             "Nemotron-3-Diarization-Q8_0.gguf",
             "8bb6dbb3de10c94f2b413e83e0219f6a7c4a86e3a9be3074e2b46e17b9770028", 108664384, "", "", "", 0),
        // Google's quantization-aware 4-bit build (Apache 2.0), run by llama.cpp (llm.rs).
        spec(LLM, "Gemma 4 E4B", "llm",
             "google/gemma-4-E4B-it-qat-q4_0-gguf", "4b4a2c1d584be7264f87aac328a1bc739ce81b6c",
             "gemma-4-E4B_q4_0-it.gguf",
             "676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee", 5154941280,
             "Translates meetings, files and dictation; keeps product names", "", "", 0),
    ]
});

pub fn by_id(id: &str) -> Option<&'static Spec> {
    CATALOG.iter().find(|s| s.id == id)
}

/// A model the catalog must have (the ones named by the constants above).
pub fn known(id: &str) -> &'static Spec {
    by_id(id).unwrap_or_else(|| by_id(DEFAULT_FINAL).expect("the default final model"))
}

pub fn path(spec: &Spec) -> PathBuf {
    crate::paths::data_dir().join("models").join(&spec.file)
}

pub fn downloaded(spec: &Spec) -> bool {
    path(spec).exists()
}

fn stem(file: &str) -> &str {
    file.rsplit_once('.').map_or(file, |(stem, _)| stem)
}

/// Where `spec` downloads to, named by its SHA-256: a piece of another version
/// of the same file is never continued.
pub fn part(spec: &Spec) -> PathBuf {
    path(spec).with_file_name(format!("{}.{}.part", stem(&spec.file), &spec.sha256[..16]))
}

static DOWNLOADING: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = LazyLock::new(Default::default);

/// The model's file, downloaded (and checked) first if missing.
pub fn ensure(spec: &Spec, progress: &dyn Fn(u64, u64)) -> Result<PathBuf, String> {
    let target = path(spec);
    let lock = DOWNLOADING.lock().unwrap().entry(spec.id.clone()).or_default().clone();
    let _one = lock.lock().unwrap_or_else(|e| e.into_inner()); // one download per model at a time
    if !target.exists() {
        download(spec, &target, progress)?;
    }
    Ok(target)
}

const ATTEMPTS: u32 = 6; // a dropped connection is resumed this many times before giving up...
const RETRY_S: f64 = 2.0; // ...after a pause that doubles each time (2, 4, ... 32 s)
const STALL: Duration = Duration::from_secs(30);
const PROGRESS_EVERY: Duration = Duration::from_millis(100); // a chunk comes hundreds of times a second

enum Failure {
    /// The server refuses it: no retry brings it back.
    Refused(String),
    /// A timeout, a cut-off read, no connection: tried again.
    Dropped(String),
}

/// Into its part(), then checked and renamed. What a dropped connection (or an
/// earlier run) left there is kept: the download goes on from there.
fn download(spec: &Spec, target: &std::path::Path, progress: &dyn Fn(u64, u64)) -> Result<(), String> {
    let folder = target.parent().expect("models folder");
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let partial = part(spec);
    let prefix = format!("{}.", stem(&spec.file));
    if let Ok(entries) = std::fs::read_dir(folder) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(&prefix) && name.ends_with("part") && entry.path() != partial {
                let _ = std::fs::remove_file(entry.path()); // a piece of another version: it never finishes
            }
        }
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let client = crate::net::client(true, None).map_err(|e| e.to_string())?;
    let mut digest = None;
    for attempt in 0..ATTEMPTS {
        match runtime.block_on(resume(&client, spec, &partial, progress)) {
            Ok(done) => {
                digest = Some(done);
                break;
            }
            Err(Failure::Refused(e)) => return Err(format!("{}: the server refuses it ({e})", spec.file)),
            Err(Failure::Dropped(e)) => {
                if attempt == ATTEMPTS - 1 {
                    return Err(format!(
                        "{}: the download keeps failing ({e}); it goes on from where it stopped next time",
                        spec.file
                    ));
                }
                std::thread::sleep(Duration::from_secs_f64(RETRY_S * 2f64.powi(attempt as i32)));
            }
        }
    }
    let digest = digest.expect("a finished download");
    if digest != spec.sha256 {
        let _ = std::fs::remove_file(&partial);
        return Err(format!("{}: download is corrupt (SHA-256 mismatch)", spec.file));
    }
    std::fs::rename(&partial, target).map_err(|e| format!("{}: {e}", target.display()))
}

/// Bring `partial` to the whole file, asking only for what it lacks; its SHA-256.
async fn resume(
    client: &reqwest::Client,
    spec: &Spec,
    partial: &std::path::Path,
    progress: &dyn Fn(u64, u64),
) -> Result<String, Failure> {
    let dropped = |e: &dyn std::fmt::Display| Failure::Dropped(e.to_string());
    let mut digest = Sha256::new();
    let mut have = std::fs::metadata(partial).map(|m| m.len()).unwrap_or(0);
    if have > spec.size {
        // not a piece of this file
        let _ = std::fs::remove_file(partial);
        have = 0;
    }
    if have > 0 {
        let mut file = std::fs::File::open(partial).map_err(|e| dropped(&e))?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = file.read(&mut buf).map_err(|e| dropped(&e))?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
        }
    }
    if have == spec.size {
        // whole already: an earlier run stopped before checking it
        return Ok(hex::encode(digest.finalize()));
    }
    let mut request = client.get(spec.url());
    if have > 0 {
        request = request.header("Range", format!("bytes={have}-"));
    }
    let mut response = tokio::time::timeout(STALL, request.send())
        .await
        .map_err(|_| Failure::Dropped("timed out".into()))?
        .map_err(|e| dropped(&e))?;
    let status = response.status();
    if status.is_client_error() && status.as_u16() != 408 && status.as_u16() != 429 {
        return Err(Failure::Refused(format!("HTTP {}", status.as_u16())));
    }
    if !status.is_success() {
        return Err(Failure::Dropped(format!("HTTP {}", status.as_u16())));
    }
    if have > 0 && status.as_u16() != 206 {
        // the server sends the whole file instead
        have = 0;
        digest = Sha256::new();
    }
    let length = response.content_length().unwrap_or(0);
    let total = if length > 0 { have + length } else { spec.size };
    let mut done = have;
    progress(done, total);
    let mut told = Instant::now();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(have > 0)
        .truncate(have == 0)
        .open(partial)
        .map_err(|e| dropped(&e))?;
    loop {
        let chunk = tokio::time::timeout(STALL, response.chunk())
            .await
            .map_err(|_| Failure::Dropped("the connection stalled".into()))?
            .map_err(|e| dropped(&e))?;
        let Some(chunk) = chunk else { break };
        file.write_all(&chunk).map_err(|e| dropped(&e))?;
        digest.update(&chunk);
        done += chunk.len() as u64;
        if done == total || told.elapsed() >= PROGRESS_EVERY {
            told = Instant::now();
            progress(done, total);
        }
    }
    file.flush().map_err(|e| dropped(&e))?;
    if done != spec.size {
        return Err(Failure::Dropped(format!("the connection closed at {done} of {} bytes", spec.size)));
    }
    Ok(hex::encode(digest.finalize()))
}

/// Models earlier versions downloaded and nothing uses any more.
const RETIRED: [&str; 1] = ["diar_streaming_sortformer_4spk-v2.1-Q8_0.gguf"];

/// Delete them: call once what replaced them is here.
pub fn delete_retired() {
    for file in RETIRED {
        let _ = std::fs::remove_file(crate::paths::data_dir().join("models").join(file));
    }
}

pub fn delete(spec: &Spec) {
    let _ = std::fs::remove_file(path(spec));
}
