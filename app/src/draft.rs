//! Translating what is still being said: a draft under the live text, until its lines are out
//! and translated for good. A sentence of 15 s is then read while it is spoken.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::difflib;

/// Shorter live text is not worth a translation: its line is about to come.
const MIN_WORDS: usize = 5;
/// Nor is one with fewer new words than this.
const NEW_WORDS: usize = 3;
/// A draft of this many words more than its line is of the next lines too.
const MORE_WORDS: usize = 3;
/// Two texts begin alike when this many of their first words are.
const BEGINNING: usize = 6;

/// The live text of a meeting and the draft of its translation.
#[derive(Default)]
pub struct Drafts {
    /// stretch -> its live text, in the order said
    said: BTreeMap<u64, String>,
    /// the text last sent to be translated, and when
    asked: String,
    at: Option<Instant>,
    /// what is shown: the text translated, and its translation
    shown: Option<(String, String)>,
    /// the last line out: a draft of it is late
    line: String,
}

impl Drafts {
    /// The live text of a stretch changed; empty when it is gone.
    pub fn say(&mut self, stretch: u64, text: &str) {
        if text.is_empty() {
            self.said.remove(&stretch);
        } else {
            self.said.insert(stretch, text.to_string());
        }
    }

    fn text(&self) -> String {
        self.said.values().map(String::as_str).collect::<Vec<_>>().join(" ")
    }

    /// The live text, if it is time to translate it: enough of it is new, and `pace()` (None:
    /// drafts are off) has passed since the last time.
    pub fn due(&mut self, now: Instant, pace: &dyn Fn() -> Option<Duration>) -> Option<String> {
        let text = self.text();
        let words = text.split_whitespace().count();
        let known = if begins_alike(&self.asked, &text) { self.asked.split_whitespace().count() } else { 0 };
        if words < MIN_WORDS || words < known + NEW_WORDS {
            return None;
        }
        let pace = pace()?;
        if self.at.is_some_and(|at| now.saturating_duration_since(at) < pace) {
            return None;
        }
        self.asked = text.clone();
        self.at = Some(now);
        Some(text)
    }

    /// The translation of `source` came: whether it is to be shown, which it is not once
    /// that text has become a line (the live text may still show it for a moment).
    pub fn came(&mut self, source: &str, translation: &str) -> bool {
        let current = begins_alike(source, &self.text()) && !begins_alike(source, &self.line);
        if current {
            self.shown = Some((source.to_string(), translation.to_string()));
        }
        current
    }

    /// `line` is out: the draft shown, if it is of this line. It is shown no more under the
    /// live text, which goes on with what comes after.
    pub fn take(&mut self, line: &str) -> Option<String> {
        self.asked.clear();
        self.line = line.to_string();
        let words = |text: &str| text.split_whitespace().count();
        let of_it = |source: &str| begins_alike(source, line) && words(source) < words(line) + MORE_WORDS;
        self.shown.take().filter(|(source, _)| of_it(source)).map(|(_, translation)| translation)
    }

    /// Nothing is being said any more: whether a draft was shown.
    pub fn clear_if_silent(&mut self) -> bool {
        self.said.is_empty() && self.shown.take().is_some()
    }
}

/// The live model and the final one write the same speech a little differently.
fn begins_alike(a: &str, b: &str) -> bool {
    let beginning = |text: &str, n: usize| {
        let letters = |w: &str| w.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
        text.split_whitespace().map(letters).filter(|w| !w.is_empty()).take(n).collect::<Vec<_>>()
    };
    let n = beginning(a, BEGINNING).len().min(beginning(b, BEGINNING).len());
    n > 0 && difflib::ratio(&beginning(a, n).join(" "), &beginning(b, n).join(" ")) >= 0.6
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_waits_for_enough_that_is_new() {
        let (mut d, start) = (Drafts::default(), Instant::now());
        let at = |s: u64| start + Duration::from_secs(s);
        let pace = || Some(Duration::from_secs(2));
        d.say(1, "so I think we");
        assert_eq!(d.due(at(0), &pace), None, "too short");
        d.say(1, "so I think we should");
        assert_eq!(d.due(at(0), &|| None), None, "off");
        assert_eq!(d.due(at(0), &pace).as_deref(), Some("so I think we should"));
        d.say(1, "So, I think we should wait for");
        assert_eq!(d.due(at(9), &pace), None, "two words more");
        d.say(1, "So, I think we should wait for the");
        assert_eq!(d.due(at(1), &pace), None, "too soon");
        assert!(d.due(at(2), &pace).is_some());
        // the unfinished text is held, and a new stretch goes on with it
        d.say(1, "");
        d.say(0, "So I think we should wait for the");
        d.say(2, "release on Friday");
        assert_eq!(d.due(at(4), &pace).as_deref(), Some("So I think we should wait for the release on Friday"));
    }

    #[test]
    fn a_draft_goes_with_its_line() {
        let mut d = Drafts::default();
        d.say(1, "uh so I think we should wait");
        assert!(d.came("uh so I think we should", "думаю, нам стоит"));
        assert_eq!(d.take("So I think we should wait for the release.").as_deref(), Some("думаю, нам стоит"));
        assert_eq!(d.take("So I think we should wait for the release."), None, "once");
        // a late draft of it is not shown, neither at once nor when the next one is being said
        assert!(!d.came("uh so I think we should wait", "думаю, нам стоит подождать"));
        d.say(1, "");
        d.say(2, "Great, who takes the next ticket then");
        assert!(!d.came("uh so I think we should wait", "думаю, нам стоит подождать"));
        assert!(d.came("Great, who takes the next", "Отлично, кто берёт"));
        assert_eq!(d.take("Yes."), None, "another line's");
        assert!(d.came("Great, who takes the next ticket then", "Отлично, кто берёт следующий тикет"));
        assert_eq!(d.take("Great, who takes?"), None, "of more than the line");
        assert!(!d.clear_if_silent());
        // cut off without a line
        d.say(2, "So who is going to do it");
        assert!(d.came("So who is going to", "Так кто будет"));
        d.say(2, "");
        assert!(d.clear_if_silent());
    }
}
