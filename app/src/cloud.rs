//! Bring your own key: translation, polishing and notes by a language model behind
//! an API the user holds a key for, in place of the local one (llm.rs).
//!
//! Two protocols cover the providers: Anthropic's Messages API, and the OpenAI chat
//! completions API that OpenAI, Google Gemini, OpenRouter and local servers (Ollama,
//! LM Studio) speak. It is opt-in: the text of each request (a sentence, a dictation,
//! a transcript for notes) goes to the provider the user picked. Audio never does.
//!
//! Keys live in api_keys.json in the data folder, apart from settings.json: the
//! settings go to the window and out in every settings event, a key never does.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    /// base URL, without a trailing slash; "" = the user gives it
    pub url: &'static str,
    /// the default model; "" = the user picks one
    pub model: &'static str,
    /// the default for everything but notes, where one line after another waits for its
    /// answer; "" = `model` too
    pub quick: &'static str,
    /// tokens a request for notes may take; None = as much as the local model's
    pub notes_tokens: Option<usize>,
}

pub const PROVIDERS: &[Preset] = &[
    Preset { id: "anthropic", name: "Anthropic", url: "https://api.anthropic.com/v1", model: "claude-opus-5-5", quick: "claude-haiku-5-5", notes_tokens: Some(100_000) },
    Preset { id: "openai", name: "OpenAI", url: "https://api.openai.com/v1", model: "gpt-6.1-terra", quick: "", notes_tokens: Some(100_000) },
    Preset {
        id: "gemini",
        name: "Google Gemini",
        url: "https://generativelanguage.googleapis.com/v1beta/openai",
        model: "gemini-3.8-flash",
        quick: "",
        notes_tokens: Some(100_000),
    },
    // OpenRouter and other servers may route to a small model: its context is not assumed.
    Preset { id: "openrouter", name: "OpenRouter", url: "https://openrouter.ai/api/v1", model: "", quick: "", notes_tokens: None },
    Preset { id: "custom", name: "OpenAI-compatible API", url: "", model: "", quick: "", notes_tokens: None },
];

pub fn preset(id: &str) -> Option<&'static Preset> {
    PROVIDERS.iter().find(|p| p.id == id)
}

const ANTHROPIC_VERSION: &str = "2026-10-21";
/// A request Claude's safety classifiers decline runs again on the model Anthropic picks for that.
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
/// Anthropic needs a cap. It covers thinking too, which Claude's newer models always do,
/// so a cap sized to the answer (as the local model gets) could leave no room for the answer.
const MAX_TOKENS: u64 = 32_000;
/// What Anthropic's structured outputs reject, and OpenAI-compatible servers may.
/// The notes check what comes back themselves (notes::check).
const UNPORTABLE: &[&str] = &["maxItems", "minItems", "minimum", "maximum", "minLength", "maxLength"];
/// Busy or overloaded: worth one more try.
const RETRY: &[u16] = &[429, 500, 502, 503, 504, 529];

/// Why a request got no answer.
#[derive(Debug, Clone)]
pub enum AskError {
    /// The API (or CLI) cannot answer: no key, a key it refuses, no connection, out of
    /// quota. Whatever is asked next fails the same way.
    Unreachable(String),
    /// This request failed.
    Failed(String),
}

impl std::fmt::Display for AskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AskError::Unreachable(m) | AskError::Failed(m) => f.write_str(m),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    /// a PROVIDERS id
    pub id: String,
    pub url: String,
    pub model: String,
    /// what answers in its place when it is not about notes; "" = `model` does
    pub quick: String,
    /// "" for a server that needs none
    pub key: String,
}

impl Provider {
    pub fn name(&self) -> &'static str {
        preset(&self.id).map_or("API", |p| p.name)
    }

    pub fn notes_tokens(&self) -> Option<usize> {
        preset(&self.id).and_then(|p| p.notes_tokens)
    }

    /// The model a request goes to: `notes`, or anything shorter.
    pub fn model_for(&self, notes: bool) -> &str {
        if notes || self.quick.is_empty() {
            &self.model
        } else {
            &self.quick
        }
    }

    /// The provider as one request asks it, with the model for `notes` or for the rest.
    pub fn asked(&self, notes: bool) -> Provider {
        Provider { model: self.model_for(notes).to_string(), ..self.clone() }
    }

    /// What keeps it from answering at all, before anything is sent.
    pub fn problem(&self) -> Option<String> {
        let scheme_ok = url::Url::parse(&self.url).is_ok_and(|u| u.scheme() == "http" || u.scheme() == "https");
        if !scheme_ok {
            return Some("Enter the API's address, http:// or https://…, in Settings › Language model".into());
        }
        if self.key.is_empty() && self.id != "custom" {
            return Some(format!("Add your {} API key in Settings › Language model", self.name()));
        }
        if self.model.is_empty() {
            return Some("Choose a model in Settings › Language model".into());
        }
        None
    }
}

/// The models of a provider, for notes and for the rest ("" = the same one): the one the
/// user picked does everything.
fn picked(preset: &Preset, models: &Value) -> (String, String) {
    match models.get(preset.id).and_then(Value::as_str).map(str::trim).filter(|m| !m.is_empty()) {
        Some(model) => (model.to_string(), String::new()),
        None => (preset.model.to_string(), preset.quick.to_string()),
    }
}

/// The API the settings choose (its key from api_keys.json), or None for the local model.
pub fn provider(provider_id: &str, models: &Value, url: &str) -> Option<Provider> {
    let preset = preset(provider_id)?;
    let (model, quick) = picked(preset, models);
    let base = if preset.url.is_empty() { url.trim() } else { preset.url };
    Some(Provider {
        id: provider_id.to_string(),
        url: base.trim_end_matches('/').to_string(),
        model,
        quick,
        key: keys().get(provider_id).cloned().unwrap_or_default(),
    })
}

// ---- keys -------------------------------------------------------------------------

fn keys_file() -> std::path::PathBuf {
    crate::paths::data_dir().join("api_keys.json")
}

pub fn keys() -> HashMap<String, String> {
    let Ok(text) = std::fs::read_to_string(keys_file()) else { return HashMap::new() };
    let Ok(Value::Object(saved)) = serde_json::from_str::<Value>(&text) else {
        return HashMap::new(); // edited by hand, say: no keys rather than no start
    };
    saved
        .into_iter()
        .filter(|(k, v)| preset(k).is_some() && v.as_str().is_some_and(|s| !s.is_empty()))
        .map(|(k, v)| (k, v.as_str().unwrap_or_default().to_string()))
        .collect()
}

/// Keep `key` for the provider; empty or None forgets it.
pub fn set_key(provider_id: &str, key: Option<&str>) -> Result<(), String> {
    if preset(provider_id).is_none() {
        return Err(format!("No such provider: {provider_id}"));
    }
    let mut saved: Map<String, Value> = keys().into_iter().map(|(k, v)| (k, Value::String(v))).collect();
    match key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(key) => {
            saved.insert(provider_id.to_string(), Value::String(key.to_string()));
        }
        None => {
            saved.remove(provider_id);
        }
    }
    let file = keys_file();
    let text = serde_json::to_string_pretty(&Value::Object(saved)).unwrap_or_default();
    write_private(&file, &text).map_err(|e| format!("The key could not be saved: {e}"))
}

/// Write then swap; readable by the user alone from the start (POSIX; on Windows the
/// data folder is the user's own).
fn write_private(file: &std::path::Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let part = file.with_extension("part");
    let _ = std::fs::remove_file(&part);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    {
        use std::io::Write;
        let mut f = options.open(&part)?;
        f.write_all(text.as_bytes())?;
    }
    std::fs::rename(&part, file)
}

/// What the window may show of each key: its last four characters, or nothing of a
/// short one (a token for a server of one's own), where four would be most of it.
pub fn hints() -> Value {
    let mut out = Map::new();
    let mut found: Vec<(String, String)> = keys().into_iter().collect();
    found.sort();
    for (k, v) in found {
        let chars: Vec<char> = v.chars().collect();
        let hint = if chars.len() >= 16 { format!("…{}", chars[chars.len() - 4..].iter().collect::<String>()) } else { String::new() };
        out.insert(k, Value::String(hint));
    }
    Value::Object(out)
}

// ---- requests ---------------------------------------------------------------------

/// Features a model or server may turn down (an older Claude has no effort, a server no
/// JSON schema), with the words its error message would name each by. A 400 naming one
/// leaves it out of that request, asked again, and of the model's later requests.
const FEATURES: &[(&str, &[&str])] = &[
    ("effort", &["effort", "reasoning"]),
    ("schema", &["response_format", "output_config.format", "schema", "structured output"]),
    ("fallback", &["fallback"]),
];

/// by provider, address and model
static UNSUPPORTED: LazyLock<Mutex<HashMap<(String, String, String), HashSet<&'static str>>>> = LazyLock::new(Default::default);

/// The model's answer to `user` under the instructions in `system` (may be empty).
/// With a JSON `schema` the answer is JSON shaped by it, where the model supports
/// that. `effort` ("low"): how hard a reasoning model thinks; None = its default.
pub fn ask(p: &Provider, system: &str, user: &str, schema: Option<&Value>, effort: Option<&str>, timeout: Duration) -> Result<String, AskError> {
    if let Some(why) = p.problem() {
        return Err(AskError::Unreachable(why));
    }
    let key = (p.id.clone(), p.url.clone(), p.model.clone());
    loop {
        let off = UNSUPPORTED.lock().unwrap().get(&key).cloned().unwrap_or_default();
        let wanted = [("effort", effort.is_some()), ("schema", schema.is_some()), ("fallback", p.id == "anthropic")];
        let on: Vec<&'static str> = wanted.iter().filter(|(k, yes)| *yes && !off.contains(k)).map(|(k, _)| *k).collect();
        let schema_on = schema.filter(|_| on.contains(&"schema"));
        let effort_on = effort.filter(|_| on.contains(&"effort"));
        let (url, headers, body) = if p.id == "anthropic" {
            anthropic(p, system, user, schema_on, effort_on, on.contains(&"fallback"))
        } else {
            openai(p, system, user, schema_on, effort_on)
        };
        match send(p, &url, &headers, Some(&body), timeout) {
            Ok(answer) => return if p.id == "anthropic" { anthropic_text(p, &answer) } else { openai_text(p, &answer) },
            Err(Sent::Rejected(message)) => {
                let lower = message.to_lowercase();
                let named: Vec<&'static str> = on
                    .iter()
                    .copied()
                    .filter(|k| FEATURES.iter().any(|(f, words)| f == k && words.iter().any(|w| lower.contains(w))))
                    .collect();
                if named.is_empty() {
                    return Err(AskError::Failed(format!("{}: {message}", p.name())));
                }
                // subtle.log: why notes came back without a schema, say
                crate::logln!("{} {}: asked without {} from now on: {message}", p.name(), p.model, named.join(", "));
                UNSUPPORTED.lock().unwrap().entry(key.clone()).or_default().extend(named);
            }
            Err(Sent::Other(e)) => return Err(e),
        }
    }
}

/// The models the key can use, as the API lists them.
pub fn models(p: &Provider, timeout: Duration) -> Result<Vec<String>, AskError> {
    if p.url.is_empty() {
        return Err(AskError::Unreachable(p.problem().unwrap_or_default()));
    }
    let (_, headers, _) = if p.id == "anthropic" { anthropic(p, "", "", None, None, false) } else { openai(p, "", "", None, None) };
    let url = format!("{}/models{}", p.url, if p.id == "anthropic" { "?limit=1000" } else { "" });
    let answer = send(p, &url, &headers, None, timeout).map_err(|e| match e {
        Sent::Rejected(m) => AskError::Failed(format!("{}: {m}", p.name())),
        Sent::Other(e) => e,
    })?;
    let mut found: Vec<String> = answer
        .get("data")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str))
                .filter(|m| !m.is_empty())
                .map(|m| m.strip_prefix("models/").unwrap_or(m).to_string())
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found.dedup();
    Ok(found)
}

/// `schema` as every API takes it: without UNPORTABLE constraints, and a list of
/// types ({"type": ["string", "null"]}, which llama.cpp reads) as anyOf.
pub fn portable(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if !UNPORTABLE.contains(&k.as_str()) {
                    out.insert(k.clone(), portable(v));
                }
            }
            if let Some(Value::Array(types)) = out.get("type").cloned() {
                out.remove("type");
                out.insert("anyOf".into(), Value::Array(types.into_iter().map(|t| json!({"type": t})).collect()));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(portable).collect()),
        other => other.clone(),
    }
}

type Request = (String, Vec<(String, String)>, Value);

fn anthropic(p: &Provider, system: &str, user: &str, schema: Option<&Value>, effort: Option<&str>, fallback: bool) -> Request {
    let mut body = json!({"model": p.model, "max_tokens": MAX_TOKENS, "messages": [{"role": "user", "content": user}]});
    if !system.is_empty() {
        body["system"] = json!(system);
    }
    let mut config = Map::new();
    if let Some(effort) = effort {
        config.insert("effort".into(), json!(effort));
    }
    if let Some(schema) = schema {
        config.insert("format".into(), json!({"type": "json_schema", "schema": portable(schema)}));
    }
    if !config.is_empty() {
        body["output_config"] = Value::Object(config);
    }
    let mut headers = vec![
        ("x-api-key".to_string(), p.key.clone()),
        ("anthropic-version".to_string(), ANTHROPIC_VERSION.to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
    ];
    if fallback {
        // billed at the fallback model's rates when it runs
        body["fallbacks"] = json!("default");
        headers.push(("anthropic-beta".to_string(), FALLBACK_BETA.to_string()));
    }
    (format!("{}/messages", p.url), headers, body)
}

fn anthropic_text(p: &Provider, answer: &Value) -> Result<String, AskError> {
    match answer.get("stop_reason").and_then(Value::as_str) {
        Some("refusal") => {
            let why = answer.get("stop_details").and_then(|d| d.get("explanation")).and_then(Value::as_str);
            return Err(AskError::Failed(format!("{} declined to answer{}", p.model, why.map(|w| format!(": {w}")).unwrap_or_default())));
        }
        Some("max_tokens") => return Err(AskError::Failed(format!("{}'s answer was cut short", p.model))),
        _ => {}
    }
    let text: String = answer
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let text = text.trim();
    if text.is_empty() {
        return Err(AskError::Failed(format!("{} returned no text", p.model)));
    }
    Ok(text.to_string())
}

fn openai(p: &Provider, system: &str, user: &str, schema: Option<&Value>, effort: Option<&str>) -> Request {
    let mut messages = Vec::new();
    if !system.is_empty() {
        messages.push(json!({"role": "system", "content": system}));
    }
    messages.push(json!({"role": "user", "content": user}));
    // No temperature and no token cap: reasoning models reject a temperature, and
    // their cap counts the reasoning, which no caller here can size.
    let mut body = json!({"model": p.model, "messages": messages});
    if let Some(effort) = effort {
        body["reasoning_effort"] = json!(effort);
    }
    if let Some(schema) = schema {
        body["response_format"] = json!({"type": "json_schema", "json_schema": {"name": "answer", "strict": true, "schema": portable(schema)}});
    }
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    if !p.key.is_empty() {
        headers.push(("Authorization".to_string(), format!("Bearer {}", p.key)));
    }
    (format!("{}/chat/completions", p.url), headers, body)
}

fn openai_text(p: &Provider, answer: &Value) -> Result<String, AskError> {
    let Some(choice) = answer.get("choices").and_then(|c| c.get(0)) else {
        return Err(AskError::Failed(format!("{} returned no answer", p.name())));
    };
    let Some(message) = choice.get("message") else {
        return Err(AskError::Failed(format!("{} returned no answer", p.name())));
    };
    if let Some(refusal) = message.get("refusal").filter(|r| !r.is_null() && *r != &json!("")) {
        let refusal = refusal.as_str().map(str::to_string).unwrap_or_else(|| refusal.to_string());
        return Err(AskError::Failed(format!("{} declined to answer: {refusal}", p.model)));
    }
    if choice.get("finish_reason").and_then(Value::as_str) == Some("length") {
        return Err(AskError::Failed(format!("{}'s answer was cut short", p.model)));
    }
    match message.get("content").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()) {
        Some(text) => Ok(text.to_string()),
        None => Err(AskError::Failed(format!("{} returned no text", p.model))),
    }
}

enum Sent {
    /// A 400: the request itself, not the API, is at fault.
    Rejected(String),
    Other(AskError),
}

/// The JSON answer. Busy or overloaded, it is asked once more. Beyond this machine
/// it goes through the system's proxy, which an office network may require to go out.
fn send(p: &Provider, url: &str, headers: &[(String, String)], body: Option<&Value>, timeout: Duration) -> Result<Value, Sent> {
    let deadline = Instant::now() + timeout;
    let mut retried = false;
    let local = crate::net::is_local(url);
    loop {
        let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(1));
        let sent = crate::net::send(local, left, |client| {
            let request = match body {
                Some(body) => client.post(url).body(body.to_string()),
                None => client.get(url),
            };
            headers.iter().fold(request, |request, (k, v)| request.header(k, v))
        });
        let response = match sent {
            Ok(r) => r,
            Err(e) => {
                // no connection, a wrong address, a timeout
                return Err(Sent::Other(AskError::Unreachable(format!("{} does not answer: {}", p.name(), describe(&e)))));
            }
        };
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<f64>().ok())
            .map(|s| s.clamp(0.5, 5.0))
            .unwrap_or(1.0);
        let text = response.text().unwrap_or_default();
        if (200..300).contains(&status) {
            return serde_json::from_str(&text).map_err(|_| Sent::Other(AskError::Failed(format!("{} answered something other than JSON", p.name()))));
        }
        let message = reason(&text, status);
        if !retried && RETRY.contains(&status) && Instant::now() + Duration::from_secs_f64(retry_after) < deadline - Duration::from_secs(1) {
            retried = true;
            std::thread::sleep(Duration::from_secs_f64(retry_after));
            continue;
        }
        return Err(match status {
            400 | 422 => Sent::Rejected(message),
            401 | 403 => Sent::Other(AskError::Unreachable(format!(
                "{} refused the API key ({message}): check it in Settings › Language model",
                p.name()
            ))),
            _ => Sent::Other(AskError::Unreachable(format!("{}: {message}", p.name()))),
        });
    }
}

pub fn describe(e: &reqwest::Error) -> String {
    use std::error::Error;
    let mut text = if e.is_timeout() { "timed out".to_string() } else { e.to_string() };
    let mut source = e.source();
    while let Some(s) = source {
        let s_text = s.to_string();
        if !text.contains(&s_text) {
            text = format!("{text}: {s_text}");
        }
        source = s.source();
    }
    text
}

/// The error message the API gave (both protocols put it in error.message).
fn reason(text: &str, status: u16) -> String {
    let parsed: Option<Value> = serde_json::from_str(text).ok();
    let error = match parsed {
        Some(Value::Array(items)) => items.into_iter().next(), // Gemini wraps it in a list
        other => other,
    };
    error
        .as_ref()
        .and_then(|e| e.get("error"))
        .and_then(|e| e.get("message"))
        .map(|m| m.as_str().map(str::to_string).unwrap_or_else(|| m.to_string()))
        .unwrap_or_else(|| format!("HTTP {status}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemas_are_made_portable() {
        let schema = json!({"type": "object", "properties": {"a": {"type": ["string", "null"], "maxLength": 3}},
            "items": [{"minItems": 1, "type": "integer"}]});
        assert_eq!(portable(&schema), json!({"type": "object", "properties": {"a": {"anyOf": [{"type": "string"}, {"type": "null"}]}},
            "items": [{"type": "integer"}]}));
    }

    #[test]
    fn problems_before_anything_is_sent() {
        let p = Provider { id: "anthropic".into(), url: "https://api.anthropic.com/v1".into(), model: "m".into(), quick: String::new(), key: String::new() };
        assert!(p.problem().unwrap().contains("API key"));
        let p = Provider { id: "custom".into(), url: "ftp://x".into(), model: "m".into(), quick: String::new(), key: String::new() };
        assert!(p.problem().unwrap().contains("address"));
        let p = Provider { id: "custom".into(), url: "http://localhost:11434/v1".into(), model: "".into(), quick: String::new(), key: String::new() };
        assert!(p.problem().unwrap().contains("model"));
    }

    #[test]
    fn a_picked_model_does_everything() {
        let of = |id: &str, models: Value| {
            let (model, quick) = picked(preset(id).unwrap(), &models);
            let p = Provider { id: id.into(), url: String::new(), model, quick, key: String::new() };
            (p.model_for(true).to_string(), p.model_for(false).to_string())
        };
        let both = |m: &str| (m.to_string(), m.to_string());
        assert_eq!(of("anthropic", json!({})), ("claude-opus-5-5".into(), "claude-haiku-5-5".into()));
        assert_eq!(of("anthropic", json!({"anthropic": " claude-sonnet-5-5 "})), both("claude-sonnet-5-5"));
        assert_eq!(of("anthropic", json!({"anthropic": "claude-opus-5-5"})), both("claude-opus-5-5"));
        assert_eq!(of("openai", json!({"openai": ""})), both("gpt-6.1-terra"));
    }

    #[test]
    fn reasons_from_either_protocol() {
        assert_eq!(reason(r#"{"error": {"message": "bad"}}"#, 400), "bad");
        assert_eq!(reason(r#"[{"error": {"message": "gemini"}}]"#, 400), "gemini");
        assert_eq!(reason("oops", 502), "HTTP 502");
    }

    #[test]
    fn texts_from_answers() {
        let p = Provider { id: "openai".into(), url: "u".into(), model: "m".into(), quick: String::new(), key: "k".into() };
        assert_eq!(openai_text(&p, &json!({"choices": [{"message": {"content": " hi "}}]})).unwrap(), "hi");
        assert!(openai_text(&p, &json!({"choices": [{"message": {"content": "x"}, "finish_reason": "length"}]})).is_err());
        let a = Provider { id: "anthropic".into(), ..p };
        assert_eq!(anthropic_text(&a, &json!({"content": [{"type": "text", "text": "ok"}]})).unwrap(), "ok");
        assert!(anthropic_text(&a, &json!({"stop_reason": "refusal"})).is_err());
    }
}
