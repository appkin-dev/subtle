//! Corrections learned from the user: "cloud code" -> "Claude Code" in every final sentence.
//!
//! A rule is {"from": phrase, "to": phrase}. Phrases match whole words in any case
//! ("Cloud Code", "CLOUD  CODE"), never inside a word ("cloudy"), in any script;
//! the longest phrase wins where rules overlap, and the text is written exactly as
//! "to" spells it. One pass: a replacement is never matched again. Rules are
//! phrases with context because a misheard word is usually a real word too:
//! "cloud" is often just "cloud", "cloud code" is always "Claude Code".

use fancy_regex::Regex;
use serde_json::{json, Value};

/// A proposal longer than this is a rewrite, not a recurring mishearing.
const MAX_WORDS: usize = 4;
/// Punctuation around a word, not part of it.
const EDGE: &[char] = &['.', ',', '!', '?', ';', ':', '…', '"', '\'', '«', '»', '“', '”', '„', '(', ')', '[', ']'];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub from: String,
    pub to: String,
}

/// The rules in the settings' shape: [{"from", "to"}, ...]; anything else is skipped.
pub fn from_json(value: &Value) -> Vec<Rule> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|r| {
                    Some(Rule { from: r.get("from")?.as_str()?.to_string(), to: r.get("to")?.as_str()?.to_string() })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn to_json(rules: &[Rule]) -> Value {
    Value::Array(rules.iter().map(|r| json!({"from": r.from, "to": r.to})).collect())
}

/// `text` with every rule applied.
pub fn apply(text: &str, rules: &[Rule]) -> String {
    let mut rules: Vec<&Rule> = rules.iter().filter(|r| r.from.split_whitespace().next().is_some()).collect();
    if rules.is_empty() {
        return text.to_string();
    }
    rules.sort_by_key(|r| std::cmp::Reverse(r.from.chars().count()));
    // One group per rule, longest first: at each position the longest phrase is tried first.
    let phrases: Vec<String> = rules
        .iter()
        .map(|r| {
            let words: Vec<String> = r.from.split_whitespace().map(|w| fancy_regex::escape(w).into_owned()).collect();
            format!("({})", words.join(r"\s+"))
        })
        .collect();
    let Ok(pattern) = Regex::new(&format!(r"(?i)(?<!\w)(?:{})(?!\w)", phrases.join("|"))) else {
        return text.to_string();
    };
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for caps in pattern.captures_iter(text) {
        let Ok(caps) = caps else { break };
        let whole = caps.get(0).expect("group 0");
        let Some(n) = (1..caps.len()).find(|&i| caps.get(i).is_some()) else { continue };
        out.push_str(&text[last..whole.start()]);
        out.push_str(&rules[n - 1].to);
        last = whole.end();
    }
    out.push_str(&text[last..]);
    out
}

/// `rules` with "source" -> "target" added; it replaces a rule for the same phrase.
pub fn add(rules: &[Rule], source: &str, target: &str) -> Result<Vec<Rule>, String> {
    let source = source.split_whitespace().collect::<Vec<_>>().join(" ");
    let target = target.split_whitespace().collect::<Vec<_>>().join(" ");
    if source.is_empty() || target.is_empty() {
        return Err("A correction needs both phrases".into());
    }
    if source == target {
        return Err("The phrases are the same".into());
    }
    let folded = source.to_lowercase();
    let mut out: Vec<Rule> = rules.iter().filter(|r| r.from.to_lowercase() != folded).cloned().collect();
    out.push(Rule { from: source, to: target });
    Ok(out)
}

fn strip_edge(word: &str) -> &str {
    word.trim_matches(EDGE)
}

fn same(x: &str, y: &str) -> bool {
    strip_edge(x) == strip_edge(y) // "Claude." is still "Claude"
}

fn ends_at_edge(word: &str) -> bool {
    word.chars().last().is_some_and(|c| EDGE.contains(&c))
}

/// The rule a correction of `old` to `new` suggests, or None.
///
/// The words that changed, as one span: a single changed word gets one
/// neighbour as context ("MP" -> "MCP" proposes "MP server" -> "MCP server"),
/// so a rule never turns every "cloud" into "Claude". Nothing for a pure
/// deletion or insertion, a punctuation fix, or a rewrite longer than MAX_WORDS.
pub fn propose(old: &str, new: &str) -> Option<Rule> {
    let a: Vec<&str> = old.split_whitespace().collect();
    let b: Vec<&str> = new.split_whitespace().collect();
    let shortest = a.len().min(b.len());
    let mut head = 0;
    while head < shortest && same(a[head], b[head]) {
        head += 1;
    }
    let mut tail = 0;
    while tail < shortest - head && same(a[a.len() - 1 - tail], b[b.len() - 1 - tail]) {
        tail += 1;
    }
    let (mut start, mut end_a, mut end_b) = (head, a.len() - tail, b.len() - tail);
    if start == end_a || start == end_b {
        return None; // nothing changed, or words were only added or only removed
    }
    if end_a - start == 1 {
        if tail > 0 && !ends_at_edge(a[start]) {
            // the next word, unless a sentence ends here
            end_a += 1;
            end_b += 1;
        } else if start > 0 && !ends_at_edge(a[start - 1]) {
            start -= 1;
        } else {
            return None; // a lone word: "cloud" -> "Claude" everywhere is a guess, not a correction
        }
    }
    let source = strip_edge(&a[start..end_a].join(" ")).to_string();
    let target = strip_edge(&b[start..end_b].join(" ")).to_string();
    if source.is_empty() || target.is_empty() || source == target || end_a.max(end_b) - start > MAX_WORDS {
        return None;
    }
    Some(Rule { from: source, to: target })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(from: &str, to: &str) -> Rule {
        Rule { from: from.into(), to: to.into() }
    }

    #[test]
    fn whole_phrases_in_any_case() {
        let rules = [r("cloud code", "Claude Code")];
        assert_eq!(apply("I use Cloud  Code daily", &rules), "I use Claude Code daily");
        assert_eq!(apply("cloudy code", &rules), "cloudy code");
        assert_eq!(apply("the cloud is grey", &rules), "the cloud is grey");
    }

    #[test]
    fn the_longest_phrase_wins() {
        let rules = [r("mp", "MP"), r("mp server", "MCP server")];
        assert_eq!(apply("an mp server and an mp", &rules), "an MCP server and an MP");
    }

    #[test]
    fn proposals() {
        assert_eq!(propose("the MP server is up", "the MCP server is up"), Some(r("MP server", "MCP server")));
        assert_eq!(propose("we use cloud code", "we use Claude Code"), Some(r("cloud code", "Claude Code")));
        assert_eq!(propose("hello world", "hello world."), None);
        assert_eq!(propose("cloud", "Claude"), None);
        assert_eq!(propose("a b", "a x b"), None);
    }

    #[test]
    fn adding_replaces_the_same_phrase() {
        let rules = add(&[r("Cloud code", "X")], "cloud  code", "Claude Code").unwrap();
        assert_eq!(rules, vec![r("cloud code", "Claude Code")]);
        assert!(add(&[], "a", "a").is_err());
    }
}
