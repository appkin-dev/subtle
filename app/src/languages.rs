//! Languages the speech models hear and the translator writes.

/// Nemotron 3.5 ASR Streaming locales (the 32 its card lists as supported).
pub const SPEECH: &[(&str, &str)] = &[
    ("ar-AR", "Arabic"), ("bg-BG", "Bulgarian"), ("cs-CZ", "Czech"), ("da-DK", "Danish"),
    ("de-DE", "German"), ("en-GB", "English (UK)"), ("en-US", "English (US)"),
    ("es-ES", "Spanish (Spain)"), ("es-US", "Spanish (US)"), ("et-EE", "Estonian"),
    ("fi-FI", "Finnish"), ("fr-CA", "French (Canada)"), ("fr-FR", "French"),
    ("hi-IN", "Hindi"), ("hr-HR", "Croatian"), ("hu-HU", "Hungarian"), ("it-IT", "Italian"),
    ("ja-JP", "Japanese"), ("ko-KR", "Korean"), ("nb-NO", "Norwegian"), ("nl-NL", "Dutch"),
    ("pl-PL", "Polish"), ("pt-BR", "Portuguese (Brazil)"), ("pt-PT", "Portuguese"),
    ("ro-RO", "Romanian"), ("ru-RU", "Russian"), ("sk-SK", "Slovak"), ("sv-SE", "Swedish"),
    ("tr-TR", "Turkish"), ("uk-UA", "Ukrainian"), ("vi-VN", "Vietnamese"), ("zh-CN", "Chinese"),
];

/// Translation targets, by ISO 639-1 code (Gemma 4 was trained on 140+ languages).
pub const TARGET: &[(&str, &str)] = &[
    ("ar", "Arabic"), ("bg", "Bulgarian"), ("cs", "Czech"), ("da", "Danish"), ("de", "German"),
    ("el", "Greek"), ("en", "English"), ("es", "Spanish"), ("et", "Estonian"), ("fi", "Finnish"),
    ("fr", "French"), ("he", "Hebrew"), ("hi", "Hindi"), ("hr", "Croatian"), ("hu", "Hungarian"),
    ("id", "Indonesian"), ("it", "Italian"), ("ja", "Japanese"), ("ko", "Korean"),
    ("lt", "Lithuanian"), ("lv", "Latvian"), ("nb", "Norwegian"), ("nl", "Dutch"),
    ("pl", "Polish"), ("pt", "Portuguese"), ("ro", "Romanian"), ("ru", "Russian"),
    ("sk", "Slovak"), ("sl", "Slovenian"), ("sr", "Serbian"), ("sv", "Swedish"), ("th", "Thai"),
    ("tr", "Turkish"), ("uk", "Ukrainian"), ("vi", "Vietnamese"), ("zh-Hans", "Chinese"),
];

fn lookup(table: &[(&str, &'static str)], code: &str) -> Option<&'static str> {
    table.iter().find(|(c, _)| *c == code).map(|(_, n)| *n)
}

pub fn is_target(code: &str) -> bool {
    lookup(TARGET, code).is_some()
}

pub fn target_name(code: &str) -> Option<&'static str> {
    lookup(TARGET, code)
}

/// The tables as the window takes them: {code: name}.
pub fn as_json(table: &[(&str, &str)]) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for (code, name) in table {
        map.insert((*code).to_string(), serde_json::Value::String((*name).to_string()));
    }
    serde_json::Value::Object(map)
}

/// 'ru-RU' -> 'ru', 'zh-CN' / 'zh-Hans' -> 'zh'.
pub fn base(code: Option<&str>) -> Option<String> {
    code.filter(|c| !c.is_empty()).map(|c| c.split('-').next().unwrap_or("").to_lowercase())
}

/// English name of a speech locale or a target code.
pub fn name(code: Option<&str>) -> Option<String> {
    let code = code.filter(|c| !c.is_empty())?;
    if let Some(n) = lookup(SPEECH, code) {
        return Some(n.split(" (").next().unwrap_or(n).to_string());
    }
    if let Some(n) = lookup(TARGET, code) {
        return Some(n.to_string());
    }
    let b = base(Some(code))?;
    lookup(TARGET, &b).map(str::to_string)
}

/// The language speech is in: the one chosen, or the only one preferred. None: to be detected.
pub fn spoken(chosen: Option<&str>, preferred: &[String]) -> Option<String> {
    if let Some(c) = chosen.filter(|c| !c.is_empty()) {
        return Some(c.to_string());
    }
    let bases: std::collections::HashSet<_> = preferred.iter().map(|p| base(Some(p))).collect();
    if bases.len() == 1 {
        preferred.first().cloned()
    } else {
        None
    }
}

/// Speech may be in `code`: it is one of the preferred languages, or any will do.
pub fn allowed(code: Option<&str>, preferred: &[String]) -> bool {
    if preferred.is_empty() {
        return true;
    }
    let b = base(code);
    preferred.iter().any(|p| base(Some(p)) == b)
}

/// Written in Cyrillic: of the speech and target languages, and of the models' own.
const CYRILLIC: &[&str] = &["be", "bg", "kk", "mk", "ru", "sr", "uk"];

fn cyrillic(code: Option<&str>) -> bool {
    base(code).is_some_and(|b| CYRILLIC.contains(&b.as_str()))
}

/// Which of the preferred languages speech is in that a model took for `code`, none of
/// them: the first in the same alphabet (Russian is taken for Ukrainian), else the first.
pub fn nearest(code: &str, preferred: &[String]) -> String {
    let c = cyrillic(Some(code));
    preferred
        .iter()
        .find(|p| cyrillic(Some(p)) == c)
        .or_else(|| preferred.first())
        .cloned()
        .unwrap_or_default()
}

/// What meetings are best translated into for someone whose system speaks
/// `locales` (most wanted first): the first that is not English and can be a
/// target. None when English is all there is: their calls need no translation.
pub fn suggest_target(locales: &[String]) -> Option<String> {
    for locale in locales {
        let b = base(Some(locale));
        if let Some((code, _)) = TARGET.iter().find(|(code, _)| base(Some(code)) == b) {
            if *code != "en" {
                return Some((*code).to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn names_and_bases() {
        assert_eq!(base(Some("zh-Hans")).as_deref(), Some("zh"));
        assert_eq!(name(Some("en-GB")).as_deref(), Some("English"));
        assert_eq!(name(Some("ru")).as_deref(), Some("Russian"));
        assert_eq!(name(Some("de-AT")).as_deref(), Some("German"));
        assert_eq!(name(None), None);
    }

    #[test]
    fn spoken_and_allowed() {
        assert_eq!(spoken(None, &v(&["ru-RU"])).as_deref(), Some("ru-RU"));
        assert_eq!(spoken(None, &v(&["ru-RU", "en-US"])), None);
        assert_eq!(spoken(None, &v(&["en-US", "en-GB"])).as_deref(), Some("en-US"));
        assert!(allowed(Some("en-GB"), &v(&["en-US"])));
        assert!(!allowed(Some("de-DE"), &v(&["en-US"])));
        assert!(allowed(Some("de-DE"), &[]));
    }

    #[test]
    fn nearest_keeps_the_alphabet() {
        assert_eq!(nearest("uk", &v(&["en-US", "ru-RU"])), "ru-RU");
        assert_eq!(nearest("de", &v(&["ru-RU", "en-US"])), "en-US");
    }

    #[test]
    fn suggested_target() {
        assert_eq!(suggest_target(&v(&["en-US", "ru-RU"])).as_deref(), Some("ru"));
        assert_eq!(suggest_target(&v(&["en-US"])), None);
        assert_eq!(suggest_target(&v(&["zh-CN"])).as_deref(), Some("zh-Hans"));
    }
}
