//! Transcript cleanup as Handy does it: filler words out, stutters collapsed.
//!
//! Word lists and rules follow Handy's audio_toolkit/text.rs (MIT, © 2025 CJ Pais).

use std::sync::LazyLock;

use fancy_regex::Regex;

use crate::languages;

/// Fillers in no language's vocabulary.
const FILLERS: &[&str] = &["uh", "uhm", "umm", "uhh", "uhhh", "ehh", "ehm", "ahm", "hmm", "hm", "mmm", "хм", "ммм"];
/// Fillers that are real words in some other language ("um" is Portuguese "a").
const BY_LANGUAGE: &[(&str, &[&str])] = &[("en", &["um", "ah", "eh"]), ("de", &["äh", "ähm"]), ("fr", &["euh"])];

fn pattern(words: &[&str]) -> Regex {
    let alternatives: Vec<String> = words.iter().map(|w| fancy_regex::escape(w).into_owned()).collect();
    Regex::new(&format!(r"(?i)(?<!\w)(?:{})(?!\w)[,.]?", alternatives.join("|"))).expect("filler pattern")
}

static FILLER: LazyLock<Regex> = LazyLock::new(|| pattern(FILLERS));
static FILLER_BY_LANGUAGE: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    BY_LANGUAGE
        .iter()
        .map(|(lang, words)| {
            let all: Vec<&str> = FILLERS.iter().chain(words.iter()).copied().collect();
            (*lang, pattern(&all))
        })
        .collect()
});
/// A word 3+ times in a row.
static STUTTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?<!\w)(\w+)(?:\s+\1(?!\w)){2,}").unwrap());
static SPACE_BEFORE_MARK: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\s+([,.!?])").unwrap());
static LEADING: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^[\s,.]+").unwrap());

/// `text` without fillers and stutters; `lang` (e.g. "en-US") unlocks that language's fillers.
pub fn clean(text: &str, lang: Option<&str>) -> String {
    let base = languages::base(lang);
    let filler = base
        .as_deref()
        .and_then(|b| FILLER_BY_LANGUAGE.iter().find(|(l, _)| *l == b).map(|(_, r)| r))
        .unwrap_or(&FILLER);
    let text = filler.replace_all(text, "").into_owned();
    let text = STUTTER.replace_all(&text, "$1").into_owned();
    let text = SPACE_BEFORE_MARK.replace_all(&text, "$1").into_owned();
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    LEADING.replace(&joined, "").into_owned()
}

#[cfg(test)]
mod tests {
    use super::clean;

    #[test]
    fn fillers_and_stutters_go() {
        let text = "because just um uh the the price discovery was hard uh right I I I mean";
        assert_eq!(clean(text, Some("en-US")), "because just the the price discovery was hard right I mean");
    }

    #[test]
    fn language_gated_fillers_stay_without_evidence() {
        assert_eq!(clean("um uh carro", None), "um carro");
        assert_eq!(clean("Хм, ну ладно", Some("ru-RU")), "ну ладно");
    }

    #[test]
    fn a_lone_filler_becomes_empty() {
        assert_eq!(clean("Uh.", Some("en-US")), "");
        assert_eq!(clean("Um, so we decided", Some("en-US")), "so we decided");
    }
}
