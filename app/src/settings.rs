//! User settings, kept as JSON next to the models (settings.json: only what differs
//! from the defaults, so new defaults reach everyone).

use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use serde_json::{json, Map, Value};

use crate::{catalog, languages};

pub static DEFAULTS: LazyLock<Map<String, Value>> = LazyLock::new(|| {
    let Value::Object(map) = json!({
        "preferred_languages": [],   // the locales Auto-detect picks from, also first in the lists; [] = any
        // Meeting
        "meeting_device": null,      // device label; null = the default speakers
        "mic_device": null,          // device label; null = the default mic, "off" = none
        "speech_language": null,     // locale such as "en-US"; null = detect
        "target_language": null,     // translation target; null = transcribe only. The welcome asks
        "file_target": "meeting",    // follow meetings, a separate language, or null for transcription only
        "live_summary": null,        // automatic locally or when the user opted into live replies
        "draft_translation": null,   // translate what is still being said; null: with the local model only
        "reply_enabled": false,      // opt in to additional model requests during calls and after recording
        "reply_language": "en",      // the two drafts
        "reply_translation": null,   // summary and translations follow the transcript target by default
        // Dictation
        "dictation_language": null,
        "dictation_target": "en",    // shared with the draft editor; null keeps the original language
        "dictation_mode": "hold",    // "hold" the hotkey, or "toggle" it
        "dictation_overlay": true,   // the on-screen pill while listening and working
        "dictation_style": "polish", // the output styles in writing.rs also apply to the hotkey
        "writing_instructions": "",
        "keep_dictations": true,     // the history: what was said and typed, timings, audio (dictation.rs)
        // Language model: translation, polished dictation, notes
        "llm_provider": "none",      // "local": Gemma here (llm.rs); an API (cloud.rs); a CLI (harness.rs); "none" yet
        "llm_models": {},            // provider -> model; none: the provider's default. Keys: cloud.rs, never here
        "llm_url": "",               // the "custom" provider's base URL
        // Models
        "light_mode": false, // use language packs, keeping the full model choice for later
        "final_model": catalog::DEFAULT_FINAL,
        "vocabulary": [],
        "replacements": [],          // [{"from": "cloud code", "to": "Claude Code"}]: corrections (rules.rs)
        "unload_after_min": 5,       // models load when used and are freed after this long unused; 0 = never
        // Hotkeys. Dictation: Ctrl+Space is Handy's, Ctrl+Alt+Space the Claude app's.
        "hotkey_meeting": "<ctrl>+<alt>+m",
        "hotkey_dictation": "<ctrl>+<shift>+<space>",
        "full_screen_hotkeys": false, // in a game or a full-screen video the keys are the app's
        // App
        "tray": true,
        "start_hidden": false,
        "autostart": false,
        "keep_sessions": 0,          // 0 = keep every recording
        "on_top": false,
        // Claude
        "claude_access": false,      // the MCP server (mcp.rs) answers Claude only when on
        // Asked once
        "welcome_done": false,       // the first start: speech mode, translation language, language model
        "consent_reminded": false,   // the first meeting's reminder to tell the others
        "autostart_offered": false,  // after the first dictation typed: start with the computer?
    }) else {
        unreachable!()
    };
    map
});

/// What an install from before the welcome had without choosing it: it keeps them.
fn before_welcome() -> Map<String, Value> {
    let Value::Object(map) = json!({"target_language": "ru", "llm_provider": "local", "welcome_done": true}) else {
        unreachable!()
    };
    map
}

pub struct Settings {
    file: PathBuf,
    values: Mutex<Map<String, Value>>,
}

impl Settings {
    pub fn load() -> Settings {
        Self::load_from(crate::paths::data_dir().join("settings.json"))
    }

    pub fn load_from(file: PathBuf) -> Settings {
        let settings = Settings { file, values: Mutex::new(DEFAULTS.clone()) };
        let saved = std::fs::read_to_string(&settings.file).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
        let Some(Value::Object(mut saved)) = saved else { return settings };
        // Older versions kept the editor's choices apart. Keep an explicit hotkey
        // preference, otherwise carry over the user's choice from the editor.
        if let Some(target) = saved.get("writing_target").cloned() {
            saved.entry("dictation_target").or_insert(target);
        }
        if let Some(style) = saved.get("writing_style").cloned() {
            let style = if style == "translate" { json!("exact") } else { style };
            saved.entry("dictation_style").or_insert(style);
        }
        {
            let mut values = settings.values.lock().unwrap();
            for (key, value) in &saved {
                if DEFAULTS.contains_key(key) {
                    values.insert(key.clone(), value.clone());
                }
            }
        }
        if !saved.contains_key("welcome_done") {
            // saved before the welcome: once, what it had is written down
            let mut changes = Map::new();
            for (key, value) in before_welcome() {
                changes.insert(key.clone(), saved.get(&key).cloned().unwrap_or(value));
            }
            let _ = settings.update(&changes); // held by another program: kept in memory, written with the next change
        }
        settings
    }

    pub fn get(&self, key: &str) -> Value {
        let values = self.values.lock().unwrap();
        Self::value(&values, key)
    }

    fn value(values: &Map<String, Value>, key: &str) -> Value {
        if key == "live_summary" && values.get(key).is_none_or(Value::is_null) {
            let local = values.get("llm_provider").and_then(Value::as_str) == Some("local");
            let replies = values.get("reply_enabled").and_then(Value::as_bool).unwrap_or(false);
            return Value::Bool(local || replies);
        }
        if key == "draft_translation" && values.get(key).is_none_or(Value::is_null) {
            return Value::Bool(values.get("llm_provider").and_then(Value::as_str) == Some("local"));
        }
        values.get(key).cloned().unwrap_or(Value::Null)
    }

    pub fn bool(&self, key: &str) -> bool {
        self.get(key).as_bool().unwrap_or(false)
    }

    /// The user set it: not a default, nor one worked out from other settings.
    pub fn picked(&self, key: &str) -> bool {
        !self.values.lock().unwrap().get(key).is_none_or(Value::is_null)
    }

    /// A string setting; None for null (or anything else).
    pub fn str(&self, key: &str) -> Option<String> {
        self.get(key).as_str().map(str::to_string)
    }

    pub fn strings(&self, key: &str) -> Vec<String> {
        strings(&self.get(key))
    }

    pub fn speech_model(&self) -> String {
        if self.bool("light_mode") { crate::light::ID.into() }
        else { self.str("final_model").unwrap_or_else(|| catalog::DEFAULT_FINAL.into()) }
    }

    pub fn snapshot(&self) -> Map<String, Value> {
        let values = self.values.lock().unwrap();
        let mut out = values.clone();
        for key in ["live_summary", "draft_translation"] {
            out.insert(key.into(), Self::value(&values, key));
        }
        out
    }

    /// Apply the known keys of `changes`, save, and return what changed.
    pub fn update(&self, changes: &Map<String, Value>) -> Result<Map<String, Value>, String> {
        for key in ["reply_language", "reply_translation", "file_target"] {
            let Some(value) = changes.get(key) else { continue };
            if key != "reply_language" && value.is_null() {
                continue;
            }
            let ok = value.as_str().is_some_and(|code| {
                languages::is_target(code) || (key == "file_target" && code == "meeting")
            });
            if !ok {
                return Err("Choose a supported language".into());
            }
        }
        if let Some(value) = changes.get("final_model") {
            if !value.as_str().and_then(catalog::by_id).is_some_and(|s| s.role == "final") {
                return Err("Choose a final speech model".into());
            }
        }
        for key in ["reply_enabled", "live_summary", "draft_translation", "light_mode"] {
            if changes.get(key).is_some_and(|v| !v.is_boolean()) {
                return Err("Choose whether to enable the meeting feature".into());
            }
        }
        let mut values = self.values.lock().unwrap();
        let mut changed = Map::new();
        for (key, value) in changes {
            if DEFAULTS.contains_key(key) && !same(&values[key.as_str()], value) {
                changed.insert(key.clone(), value.clone());
            }
        }
        if changed.get("light_mode").unwrap_or(&values["light_mode"]) == true
            && ["light_mode", "speech_language", "dictation_language", "preferred_languages"].iter().any(|key| changed.contains_key(*key))
        {
            let mut next = values.clone();
            next.extend(changed.clone());
            crate::light::plan(&next)?;
        }
        for (key, value) in &changed {
            values.insert(key.clone(), value.clone());
        }
        let mut chosen = Map::new();
        for (key, value) in values.iter() {
            if !same(value, &DEFAULTS[key.as_str()]) {
                chosen.insert(key.clone(), value.clone());
            }
        }
        chosen.insert("welcome_done".into(), values["welcome_done"].clone()); // always: it tells a file from before the welcome
        write_swapped(&self.file, &serde_json::to_string_pretty(&Value::Object(chosen)).unwrap_or_default())
            .map_err(|e| format!("Settings not saved: {e}"))?;
        Ok(changed)
    }
}

/// Equal as the settings compare them: 5 and 5.0 are the same number.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

pub fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Write then swap: a crash keeps the old file.
pub fn write_swapped(file: &std::path::Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let part = file.with_extension("part");
    std::fs::write(&part, text)?;
    std::fs::rename(&part, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A settings file of the test's own; its folder is deleted at the end.
    struct Temp(PathBuf);

    impl std::ops::Deref for Temp {
        type Target = PathBuf;

        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    fn temp(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("subtle-settings-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir.join("settings.json"))
    }

    #[test]
    fn light_requires_a_choice_and_keeps_the_high_quality_model() {
        let file = temp("light");
        let s = Settings::load_from(file.clone());
        let set = |changes: Value| s.update(changes.as_object().unwrap());
        assert!(set(json!({"light_mode": true})).is_err());
        assert_eq!(s.speech_model(), catalog::DEFAULT_FINAL);
        set(json!({"final_model": "Qwen3-ASR-1.7B", "light_mode": true, "preferred_languages": ["ru-RU"]})).unwrap();
        assert_eq!(Settings::load_from(file.clone()).speech_model(), crate::light::ID);
        assert!(set(json!({"preferred_languages": []})).is_err());
        assert_eq!(s.strings("preferred_languages"), ["ru-RU"]);
        set(json!({"light_mode": false})).unwrap();
        assert_eq!(s.speech_model(), "Qwen3-ASR-1.7B");
    }

    #[test]
    fn only_what_differs_is_written() {
        let file = temp("differs");
        let s = Settings::load_from(file.clone());
        let mut changes = Map::new();
        changes.insert("tray".into(), json!(false));
        changes.insert("unknown".into(), json!(1));
        let changed = s.update(&changes).unwrap();
        assert_eq!(changed.len(), 1);
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&*file).unwrap()).unwrap();
        assert_eq!(saved, json!({"tray": false, "welcome_done": false}));
        assert!(!Settings::load_from(file.clone()).bool("tray"));
    }

    #[test]
    fn a_file_from_before_the_welcome_keeps_what_it_had() {
        let file = temp("before");
        std::fs::write(&*file, r#"{"target_language": "de"}"#).unwrap();
        let s = Settings::load_from(file.clone());
        assert_eq!(s.str("target_language").as_deref(), Some("de"));
        assert_eq!(s.str("llm_provider").as_deref(), Some("local"));
        assert!(s.bool("welcome_done"));
        assert!(s.bool("live_summary"), "on with the local model");
        assert!(!s.picked("live_summary"), "by itself");
        assert!(s.bool("draft_translation"));
        s.update(&json!({"llm_provider": "claude-code"}).as_object().unwrap().clone()).unwrap();
        assert!(!s.bool("draft_translation"), "requests that count against a plan are asked for");
        s.update(&json!({"live_summary": true}).as_object().unwrap().clone()).unwrap();
        assert!(s.picked("live_summary"));
    }

    #[test]
    fn editor_choices_carry_over() {
        let file = temp("editor");
        std::fs::write(&*file, r#"{"welcome_done": true, "writing_style": "translate", "writing_target": "de"}"#).unwrap();
        let s = Settings::load_from(file.clone());
        assert_eq!(s.str("dictation_style").as_deref(), Some("exact"));
        assert_eq!(s.str("dictation_target").as_deref(), Some("de"));
    }

    #[test]
    fn languages_are_checked() {
        let file = temp("checked");
        let s = Settings::load_from(file.clone());
        let mut changes = Map::new();
        changes.insert("reply_language".into(), json!("xx"));
        assert!(s.update(&changes).is_err());
        let mut changes = Map::new();
        changes.insert("file_target".into(), json!("meeting"));
        assert!(s.update(&changes).is_ok());
        let mut changes = Map::new();
        changes.insert("reply_enabled".into(), json!(1));
        assert!(s.update(&changes).is_err());
    }
}
