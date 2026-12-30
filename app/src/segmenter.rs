//! A stretch's final text -> sentences, each with the span of audio it was said in.

use std::sync::LazyLock;

use regex::Regex;

/// "<ru-RU>", "<en-US>", "<zh-CN>": Nemotron's language tag for a segment.
pub static LANG_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*<([a-z]{2,3}-[A-Za-z]{2,4})>\s*").unwrap());

const TERMINAL: &[char] = &['.', '!', '?', '…'];
const CLOSING: &[char] = &['"', '\'', '”', '’', ')', ']'];
const CJK_TERMINAL: &[char] = &['。', '？', '！'];

#[derive(Debug, Clone, PartialEq)]
pub struct Sentence {
    pub text: String,
    pub lang: Option<String>,
    /// Audio position (samples) where it was spoken...
    pub start: i64,
    /// ...and where it ended.
    pub end: i64,
}

/// The language tags in `text`, in order.
pub fn tags(text: &str) -> Vec<String> {
    LANG_TAG.captures_iter(text).map(|c| c[1].to_string()).collect()
}

pub fn untagged(text: &str, with: &str) -> String {
    LANG_TAG.replace_all(text, with).into_owned()
}

fn letters(text: &str) -> usize {
    text.chars().filter(|c| !c.is_whitespace()).count()
}

/// Splits where a sentence ends: terminal punctuation (and a closing quote) followed by
/// space, or right after a CJK terminator.
fn split_sentences(text: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < chars.len() {
        let (at, c) = chars[i];
        let prev = i.checked_sub(1).map(|p| chars[p].1);
        let prev2 = i.checked_sub(2).map(|p| chars[p].1);
        if at > start && prev.is_some_and(|p| CJK_TERMINAL.contains(&p)) {
            out.push(&text[start..at]);
            start = at;
        }
        if c.is_whitespace() {
            let ends = prev.is_some_and(|p| TERMINAL.contains(&p))
                || (prev.is_some_and(|p| CLOSING.contains(&p)) && prev2.is_some_and(|p| TERMINAL.contains(&p)));
            if ends {
                out.push(&text[start..at]);
                while i < chars.len() && chars[i].1.is_whitespace() {
                    i += 1;
                }
                start = chars.get(i).map_or(text.len(), |(at, _)| *at);
                continue;
            }
        }
        i += 1;
    }
    out.push(&text[start..]);
    out
}

/// What of `text` was said within [from, to), by the times of its `words`: a word belongs
/// where its middle is.
pub fn within(text: &str, words: &[(String, i64, i64)], from: i64, to: i64) -> (String, Vec<(String, i64, i64)>) {
    let (mut before, mut kept) = (0, 0); // letters
    let mut mine = Vec::new();
    for word in words {
        let n = letters(&untagged(&word.0, ""));
        let middle = (word.1 + word.2) / 2;
        if middle < from {
            before += n;
        } else if middle < to {
            kept += n;
            mine.push(word.clone());
        }
    }
    let mut seen = 0;
    let part = untagged(text, " ")
        .chars()
        .filter(|c| {
            seen += usize::from(!c.is_whitespace());
            seen > before && seen <= before + kept
        })
        .collect::<String>();
    (part.trim().to_string(), mine)
}

/// Split `text` into sentences on the timeline. `words` (text, t0, t1), in samples
/// from the stretch's start, time them: a sentence spans the words its letters fall
/// on. Without words each sentence gets the share of [start, end) its length takes.
pub fn sentences(text: &str, words: &[(String, i64, i64)], start: i64, end: i64, lang: Option<&str>) -> Vec<Sentence> {
    let plain = untagged(text, " ");
    let parts: Vec<String> = split_sentences(&plain)
        .into_iter()
        .filter(|p| !p.trim().is_empty())
        .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    let mut spans = Vec::new(); // each word's letters: [lo, hi), and its times
    let mut at = 0;
    for (word, t0, t1) in words {
        let n = letters(&untagged(word, ""));
        spans.push((at, at + n, *t0, *t1));
        at += n;
    }
    let total = parts.iter().map(|p| letters(p)).sum::<usize>().max(1) as i64;
    let mut out = Vec::new();
    let mut seen = 0usize;
    for part in parts {
        let first = seen;
        seen += letters(&part);
        let (a, b) = if spans.is_empty() {
            (start + (end - start) * first as i64 / total, start + (end - start) * seen as i64 / total)
        } else {
            let mine: Vec<_> = spans.iter().filter(|s| s.0 < seen && s.1 > first).collect();
            let (lo, hi) = match (mine.first(), mine.last()) {
                (Some(lo), Some(hi)) => (lo.2, hi.3),
                _ => {
                    let last = spans.last().expect("spans");
                    (last.2, last.3)
                }
            };
            (start + lo, start + hi)
        };
        out.push(Sentence { text: part, lang: lang.map(str::to_string), start: a, end: b });
    }
    out
}

/// Ends like a sentence: a full stop, question or exclamation mark (closing quotes allowed).
pub fn finished(text: &str) -> bool {
    let trimmed = text.trim().trim_end_matches(CLOSING);
    trimmed.chars().last().is_some_and(|c| TERMINAL.contains(&c) || CJK_TERMINAL.contains(&c))
}

/// A sentence as the joiner hands it on: (text, lang, start, end).
pub type Done = (String, Option<String>, i64, i64);

/// Glues a sentence cut at a pause back to its rest. Speakers pause mid-sentence
/// ("so we need to ... see if there are false positives"); every pause ends a stretch,
/// and each piece on its own was translated (and shown) as a broken line. An
/// unfinished sentence waits for what follows within `gap` samples on the same side
/// of the call (your mic or theirs) and takes it on, unless another voice says it;
/// a finished one, or a run-on past `chars`, goes out as it is. On a real 11-minute call this turned 163 lines
/// into 100, unfinished ones from 72 to 9, without joining two people.
pub struct Joiner {
    gap: i64,
    chars: usize,
    /// an unfinished sentence and its side
    held: Option<(Done, Option<bool>)>,
}

impl Joiner {
    pub fn new(gap: i64) -> Self {
        Self::with_limit(gap, 400)
    }

    pub fn with_limit(gap: i64, chars: usize) -> Self {
        Joiner { gap, chars, held: None }
    }

    /// The sentences that are done now: 0 to 2 of them. `voice` tells who speaks in a span
    /// of audio, if that is known by now; what is not joins.
    pub fn add(
        &mut self,
        text: &str,
        lang: Option<&str>,
        start: i64,
        end: i64,
        side: Option<bool>,
        voice: &dyn Fn(i64, i64) -> Option<i64>,
    ) -> Vec<Done> {
        let mut out = Vec::new();
        let (mut text, mut lang, mut start) = (text.to_string(), lang.map(str::to_string), start);
        if let Some((held, held_side)) = self.held.take() {
            let another = || matches!((voice(held.2, held.3), voice(start, end)), (Some(a), Some(b)) if a != b);
            if start - held.3 <= self.gap && held_side == side && !another() {
                text = format!("{} {}", held.0, text);
                lang = held.1.or(lang);
                start = held.2;
            } else {
                out.push(held);
            }
        }
        if finished(&text) || text.chars().count() >= self.chars {
            out.push((text, lang, start, end));
        } else {
            self.held = Some(((text, lang, start, end), side));
        }
        out
    }

    pub fn flush(&mut self) -> Vec<Done> {
        self.held.take().map(|h| vec![h.0]).unwrap_or_default()
    }

    /// Where the sentence waiting for its rest ended, if there is one.
    pub fn held_end(&self) -> Option<i64> {
        self.held.as_ref().map(|h| h.0 .3)
    }

    /// The text waiting for its rest, if any.
    pub fn waiting(&self) -> Option<String> {
        self.held.as_ref().map(|h| h.0 .0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nobody(_: i64, _: i64) -> Option<i64> {
        None
    }

    fn w(items: &[(&str, i64, i64)]) -> Vec<(String, i64, i64)> {
        items.iter().map(|(t, a, b)| (t.to_string(), *a, *b)).collect()
    }

    fn spans(out: &[Sentence]) -> Vec<(String, i64, i64)> {
        out.iter().map(|s| (s.text.clone(), s.start, s.end)).collect()
    }

    #[test]
    fn words_time_the_sentences_of_the_text() {
        let words = w(&[("Hello", 0, 100), ("there.", 100, 300), ("How", 500, 600), ("are", 600, 700),
            ("you?", 700, 900), ("And", 1000, 1100), ("then", 1100, 1200)]);
        let out = sentences("Hello there. How are you? And then", &words, 16000, 20000, Some("en-US"));
        assert_eq!(spans(&out), w(&[("Hello there.", 16000, 16300), ("How are you?", 16500, 16900), ("And then", 17000, 17200)]));
        assert!(out.iter().all(|s| s.lang.as_deref() == Some("en-US")));
    }

    #[test]
    fn only_what_was_said_within_it() {
        let words = w(&[("Hello", 0, 100), ("there.", 100, 300), ("How", 500, 600), ("are", 600, 700), ("you?", 700, 900)]);
        let text = "Hello there. How are you?";
        assert_eq!(within(text, &words, 0, 1000), (text.to_string(), words.clone()));
        assert_eq!(within(text, &words, 210, 660), ("How are".to_string(), words[2..4].to_vec()));
        assert_eq!(within(text, &words, 190, 400).0, "there.");
        assert_eq!(within(text, &words, 900, 1000), (String::new(), vec![]));
        let words = w(&[("你", 0, 10), ("好", 10, 20), ("。", 20, 30), ("今", 40, 50), ("天", 50, 60)]);
        assert_eq!(within("你好。今天", &words, 35, 60).0, "今天");
    }

    #[test]
    fn cjk_words_without_spaces_keep_the_text_as_written() {
        let words = w(&[("你", 0, 10), ("好", 10, 20), ("。", 20, 30), ("今", 40, 50), ("天", 50, 60)]);
        let out = sentences("你好。今天", &words, 0, 60, Some("zh"));
        assert_eq!(spans(&out), w(&[("你好。", 0, 30), ("今天", 40, 60)]));
    }

    #[test]
    fn without_words_spans_follow_text_length() {
        let out = sentences("One two. Three four five six.", &[], 0, 3000, Some("en"));
        assert_eq!(out.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["One two.", "Three four five six."]);
        assert_eq!((out[0].start, out[0].end, out[1].end), (0, 3000 * 7 / 24, 3000));
    }

    #[test]
    fn language_tags_and_cjk_terminators() {
        let out = sentences("你好。今天 <zh-CN>", &[], 0, 100, None);
        assert_eq!(out.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["你好。", "今天"]);
    }

    #[test]
    fn quoted_end_closes_a_sentence() {
        let words = w(&[("\"Stop.\"", 0, 10), ("Then", 20, 30)]);
        let out = sentences("\"Stop.\" Then", &words, 0, 30, None);
        assert_eq!(out.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["\"Stop.\"", "Then"]);
    }

    #[test]
    fn a_sentence_ends_at_its_stop_mark() {
        assert!(finished("We ship on Friday.") && finished("Really?") && finished("He said \"go.\""));
        assert!(finished("好的。") && !finished("so we need to") && !finished("alerts, etc,"));
    }

    #[test]
    fn a_sentence_cut_at_a_pause_is_glued_back() {
        let mut j = Joiner::new(16000);
        assert!(j.add("all the possible things from my side are already", Some("en-US"), 0, 32000, None, &nobody).is_empty());
        assert_eq!(j.waiting().as_deref(), Some("all the possible things from my side are already"));
        assert_eq!(
            j.add("committed and deployed.", Some("en-US"), 40000, 56000, None, &nobody),
            vec![("all the possible things from my side are already committed and deployed.".to_string(), Some("en-US".to_string()), 0, 56000)]
        );
        assert!(j.waiting().is_none());
    }

    #[test]
    fn another_voice_does_not_go_on_with_it() {
        // 1 speaks to 20000, then 2; what is said after 40000 is not known yet
        let voice = |a: i64, _: i64| (a < 40000).then_some(if a < 20000 { 1 } else { 2 });
        let apart = |start: i64, end: i64| {
            let mut j = Joiner::new(16000);
            j.add("so I think we", None, 0, 16000, None, &voice);
            j.add("should wait.", None, start, end, None, &voice).len()
        };
        assert_eq!(apart(18000, 30000), 1);
        assert_eq!(apart(24000, 36000), 2);
        let mut j = Joiner::new(32000);
        j.add("so I think we", None, 0, 16000, None, &voice);
        assert_eq!(j.add("should wait.", None, 41000, 50000, None, &voice).len(), 1, "joined while nobody knows");
    }

    #[test]
    fn what_is_not_the_rest_of_it_stays_apart() {
        let en = Some("en-US".to_string());
        let mut j = Joiner::new(16000);
        j.add("so I think we", Some("en-US"), 0, 16000, Some(true), &nobody);
        assert_eq!(j.add("Yes.", Some("en-US"), 20000, 24000, Some(false), &nobody),
            vec![("so I think we".to_string(), en.clone(), 0, 16000), ("Yes.".to_string(), en.clone(), 20000, 24000)]);
        j.add("and then", Some("en-US"), 30000, 32000, None, &nobody);
        assert_eq!(j.add("Later.", Some("en-US"), 32000 + 16001, 60000, None, &nobody),
            vec![("and then".to_string(), en.clone(), 30000, 32000), ("Later.".to_string(), en, 48001, 60000)]);
        assert_eq!(Joiner::with_limit(16000, 10).add("a run-on with no end", None, 0, 1, None, &nobody),
            vec![("a run-on with no end".to_string(), None, 0, 1)]);
        j.add("left open", None, 0, 1, None, &nobody);
        assert_eq!(j.flush(), vec![("left open".to_string(), None, 0, 1)]);
        assert!(j.flush().is_empty());
    }
}
