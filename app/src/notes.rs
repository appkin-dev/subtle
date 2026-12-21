//! After-call notes by the language model (llm.rs): a summary, decisions, promises
//! (mine and theirs) and open questions, each tied to the time it was said.
//!
//! The transcript goes to the model as numbered lines ("[12] Speaker 2: text") and it
//! answers JSON shaped by SCHEMA, citing a line for every item; the line gives the
//! item's time in audio.wav, so a time is always a real sentence's. A transcript too
//! long for one request (budget()) is split into parts that overlap a little, each told
//! what the parts before it noted (the newest of it, if it is a lot); their items are
//! merged and their summaries combined into one. What the model returns is checked
//! against the transcript: malformed items are dropped, "mine" needs a line said by me,
//! "who" a speaker or a name the transcript has.

use std::ops::Range;
use std::sync::LazyLock;
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::difflib;
use crate::languages;
use crate::llm::{self, Ask, LlmError};
use crate::store::Sentence;

const VERSION: i64 = 1;
pub const LISTS: [&str; 4] = ["decisions", "mine", "theirs", "questions"];
/// A request all told: the instructions, what the parts before noted, the transcript and
/// the answer. 12k of the server's 16k tokens, so live translation and the live summary,
/// which share the server, have room. An API's models read far more at once: budget().
const REQUEST_TOKENS: usize = 12_000;
const ANSWER_TOKENS: usize = 2000;
/// the items of the parts before, at most
const EARLIER_TOKENS: usize = 1500;
/// the summary of the parts' summaries
const COMBINE_TOKENS: usize = 400;
/// UTF-8 bytes a token, a digit a token of its own ("[1234] Speaker 2:").
const BYTES_PER_TOKEN: usize = 3;
/// lines a part repeats from the one before: an answer may follow its request
const OVERLAP: usize = 6;
/// per list and part: bounds the answer
const MAX_ITEMS: usize = 10;
/// characters of an item
const MAX_TEXT: usize = 300;
/// lines after a request in which my answer accepts it
const ACCEPTED_WITHIN: usize = 3;
/// less said than this makes no notes
const MIN_CHARS: usize = 100;
/// per request: a cold start's first long prompt, or an API's whole meeting
const TIMEOUT: Duration = Duration::from_secs(600);

const SYSTEM: &str = r#"You write the notes after a meeting, from its transcript made by speech recognition (expect misheard words; do not guess what they meant).
Each line is "[number] speaker: text". "Me" is the user the notes are for; "Speaker 1", "Speaker 2" and so on are other people (one person may have got two numbers); "Unknown" can be anyone.

Answer with JSON:
- summary: 2-5 sentences: what the meeting was about and what came out of it.
- decisions: what was agreed or decided. Not ideas, options or suggestions nobody settled.
- mine: what Me promised or agreed to do, including a request to Me that Me accepted. Not what Me asked others to do, not requests Me declined or did not answer.
- theirs: what the other people promised or agreed to do themselves, including things for Me. Not what they asked Me to do. who: their speaker label as in the transcript ("Speaker 2"), or their name if the transcript says it; null if unclear.
- questions: questions that stayed open: not answered, or left for later. Word each as a question.
For every item: line = the number of the line that shows it best; text = one short concrete sentence that keeps what, for whom and by when ("Send the drill report to Anna by Friday"), never vague ("follow up", "look into it"); due = the deadline as said ("Friday", "end of the month") or null.
Use only what the transcript says. Empty lists are fine; never invent items.
Write every text in {lang}. Keep names of people, products and systems as they are."#;

const NO_ME: &str = "There are no lines by Me (the user's microphone was not recorded), so mine stays empty.\n";
const PART: &str = "This is part {n} of {total} of a long meeting: note what this part says; the summary is of this part.\n";
/// A recap at the end of a meeting repeats what an earlier part noted already.
const EARLIER: &str = "Noted in the parts before (do not note these again, even when they are repeated):\n";
const TRANSCRIPT: &str = "\nTranscript:\n";
/// said again: after a long English transcript some write English
const WRITE_IN: &str = "\n\nWrite every text in {lang}.";
const COMBINE: &str = "These are summaries of consecutive parts of one meeting. Write one summary of the whole meeting in 2-5 sentences in {lang}: what it was about and what came out of it. Answer with the summary only.";

fn items(fields: &[(&str, Value)]) -> Value {
    let mut properties = Map::new();
    // The line comes first: the model picks its evidence, then words the item.
    properties.insert("line".into(), json!({"type": "integer"}));
    properties.insert("text".into(), json!({"type": "string"}));
    let mut required = vec![json!("line"), json!("text")];
    for (name, schema) in fields {
        properties.insert((*name).into(), schema.clone());
        required.push(json!(name));
    }
    json!({"type": "array", "maxItems": MAX_ITEMS, "items": {
        "type": "object", "additionalProperties": false, "properties": properties, "required": required}})
}

pub static SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    let text_or_null = json!({"type": ["string", "null"]});
    json!({
        "type": "object", "additionalProperties": false,
        "properties": {
            "summary": {"type": "string"},
            "decisions": items(&[]),
            "mine": items(&[("due", text_or_null.clone())]),
            "theirs": items(&[("who", text_or_null.clone()), ("due", text_or_null)]),
            "questions": items(&[]),
        },
        "required": ["summary", "decisions", "mine", "theirs", "questions"],
    })
});

pub fn label(speaker: Option<&str>) -> String {
    match speaker {
        Some("me") => "Me".into(),
        Some(s) if !s.is_empty() => format!("Speaker {s}"),
        _ => "Unknown".into(),
    }
}

/// The transcript as the model reads it, numbered from 1.
pub fn lines(sentences: &[Sentence]) -> Vec<String> {
    sentences
        .iter()
        .enumerate()
        .map(|(i, s)| format!("[{}] {}: {}", i + 1, label(s.speaker.as_deref()), s.text.split_whitespace().collect::<Vec<_>>().join(" ")))
        .collect()
}

/// Was enough said for notes?
pub fn enough(sentences: &[Sentence]) -> bool {
    sentences.iter().map(|s| s.text.trim().chars().count()).sum::<usize>() >= MIN_CHARS
}

/// About how many tokens `text` takes, rather more than fewer.
pub fn tokens(text: &str) -> usize {
    (text.len() + 2 * text.chars().filter(|c| c.is_ascii_digit()).count()) / BYTES_PER_TOKEN + 1
}

/// Tokens a request may take, the answer included: REQUEST_TOKENS of the local model,
/// or what the API's models read at once (a long meeting in one request).
fn budget() -> usize {
    llm::remote().and_then(|r| r.notes_tokens()).unwrap_or(REQUEST_TOKENS)
}

/// Tokens of transcript a request has room for: what the instructions, the items of the
/// parts before and the answer leave of the budget().
fn room(system: &str) -> usize {
    let head = format!("{}{NO_ME}{EARLIER}{TRANSCRIPT}{WRITE_IN}", PART.replace("{n}", "999").replace("{total}", "999")); // the longest head there is
    budget().saturating_sub(ANSWER_TOKENS + EARLIER_TOKENS + tokens(system) + tokens(&head))
}

/// Indices of the lines each request gets: consecutive, within `budget` tokens, each
/// repeating the last OVERLAP lines of the one before.
pub fn parts(numbered: &[String], budget: usize) -> Vec<Range<usize>> {
    let sizes: Vec<usize> = numbered.iter().map(|l| tokens(l)).collect();
    let (mut out, mut start, mut done) = (Vec::new(), 0usize, 0usize);
    while done < numbered.len() {
        let (mut end, mut used) = (start, 0usize);
        while end < numbered.len() && (end <= done || used + sizes[end] <= budget) {
            // a new line at least
            used += sizes[end];
            end += 1;
        }
        out.push(start..end);
        done = end;
        start = end.saturating_sub(OVERLAP).max(start + 1);
    }
    out
}

/// The request for one part; `earlier`: the items the parts before it gave.
fn prompt(numbered: &[String], part: &Range<usize>, n: usize, total: usize, has_me: bool, earlier: Option<&Map<String, Value>>) -> String {
    let mut head = String::new();
    if total > 1 {
        head.push_str(&PART.replace("{n}", &n.to_string()).replace("{total}", &total.to_string()));
    }
    if !has_me {
        head.push_str(NO_ME);
    }
    if let Some(noted) = earlier.map(recap).filter(|r| !r.is_empty()) {
        head.push_str(EARLIER);
        head.push_str(&noted);
    }
    format!("{head}{TRANSCRIPT}{}", numbered[part.clone()].join("\n"))
}

/// The items of the parts before as the next request lists them: the newest that fit in
/// EARLIER_TOKENS (the ones a part may note again are mostly just before it), in the
/// lists' order.
fn recap(earlier: &Map<String, Value>) -> String {
    let mut found: Vec<(Option<f64>, String)> = Vec::new();
    for key in LISTS {
        for item in earlier.get(key).and_then(Value::as_array).into_iter().flatten() {
            found.push((item.get("at").and_then(Value::as_f64), format!("- {key}: {}\n", item["text"].as_str().unwrap_or(""))));
        }
    }
    let mut order: Vec<usize> = (0..found.len()).collect();
    // newest first; the sort is stable: equal times keep their order
    order.sort_by(|a, b| {
        let ka = found[*a].0.unwrap_or(-1.0);
        let kb = found[*b].0.unwrap_or(-1.0);
        kb.total_cmp(&ka)
    });
    let (mut keep, mut used) = (std::collections::HashSet::new(), 0);
    for n in order {
        used += tokens(&found[n].1);
        if used > EARLIER_TOKENS {
            break;
        }
        keep.insert(n);
    }
    found.iter().enumerate().filter(|(n, _)| keep.contains(n)).map(|(_, (_, line))| line.as_str()).collect()
}

/// The JSON object in `answer`, also inside a code fence or prose; None if there is none.
pub fn parse(answer: &str) -> Option<Map<String, Value>> {
    let mut candidates = vec![answer.to_string()];
    if let (Some(a), Some(b)) = (answer.find('{'), answer.rfind('}')) {
        if a <= b {
            candidates.push(answer[a..=b].to_string());
        }
    }
    candidates.into_iter().find_map(|text| match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    })
}

/// Notes on `sentences` (store::get_session's), written in the translation `target`
/// language, English without one.
pub fn generate(sentences: &[Sentence], target: Option<&str>, include_requests: bool) -> Result<Value, String> {
    let sentences: Vec<Sentence> = sentences.iter().filter(|s| !s.text.trim().is_empty()).cloned().collect();
    if sentences.is_empty() || !(include_requests || enough(&sentences)) {
        return Err("Too little was said for notes".into());
    }
    let lang = target.unwrap_or("en").to_string();
    let lang_name = languages::name(Some(&lang)).unwrap_or_else(|| lang.clone());
    let mut system = SYSTEM.replace("{lang}", &lang_name);
    if include_requests {
        system.push_str(
            "\nInclude unanswered requests for the listener's input under questions, even if phrased as statements. Cite the line where each request was made.",
        );
    }
    let numbered = lines(&sentences);
    let has_me = sentences.iter().any(|s| s.speaker.as_deref() == Some("me"));
    let split = parts(&numbered, room(&system));
    let mut found: Vec<Map<String, Value>> = Vec::new();
    for (n, part) in split.iter().enumerate() {
        let mut earlier = Map::new();
        for key in LISTS {
            earlier.insert(key.into(), Value::Array(merge(found.iter().map(|f| f[key].as_array().cloned().unwrap_or_default()).collect())));
        }
        let request = prompt(&numbered, part, n + 1, split.len(), has_me, Some(&earlier)) + &WRITE_IN.replace("{lang}", &lang_name);
        let raw = ask(&system, &request)?;
        found.push(check(&raw, &sentences, part, has_me));
    }
    let summary = if found.len() == 1 {
        found[0]["summary"].as_str().unwrap_or("").to_string()
    } else {
        let combine = COMBINE.replace("{lang}", &lang_name);
        // Each summary gets its share of the request ("Part n: " and the blank line after it included).
        let share = (budget().saturating_sub(COMBINE_TOKENS + tokens(&combine)) / found.len()).saturating_sub(tokens(&format!("Part {}: \n\n", found.len())));
        let user: Vec<String> = found
            .iter()
            .enumerate()
            .filter(|(_, f)| f["summary"].as_str().is_some_and(|s| !s.is_empty()))
            .map(|(n, f)| format!("Part {}: {}", n + 1, cut(f["summary"].as_str().unwrap_or(""), share)))
            .collect();
        let options = Ask { max_tokens: COMBINE_TOKENS as u32, timeout: TIMEOUT, effort: Some("medium"), notes: true, ..Default::default() };
        let answer = llm::complete(&combine, &user.join("\n\n"), &options).map_err(String::from)?;
        text(&Value::String(answer), 1500).unwrap_or_default()
    };
    let mut notes = Map::new();
    notes.insert("version".into(), json!(VERSION));
    notes.insert("lang".into(), json!(lang));
    notes.insert("summary".into(), json!(summary));
    for key in LISTS {
        notes.insert(key.into(), Value::Array(merge(found.iter().map(|f| f[key].as_array().cloned().unwrap_or_default()).collect())));
    }
    notes.insert("model".into(), json!(llm::name(true)));
    notes.insert("created".into(), json!(chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()));
    Ok(Value::Object(notes))
}

/// The model's JSON answer, asked twice at most: an answer cut at ANSWER_TOKENS is
/// invalid, and a warmer second try rarely runs as long.
fn ask(system: &str, user: &str) -> Result<Map<String, Value>, String> {
    for temperature in [0.2, 0.6] {
        let options = Ask { max_tokens: ANSWER_TOKENS as u32, temperature, timeout: TIMEOUT, schema: Some(&SCHEMA), effort: Some("medium"), notes: true };
        let answer = llm::complete(system, user, &options).map_err(|e: LlmError| e.to_string())?;
        if let Some(raw) = parse(&answer) {
            return Ok(raw);
        }
    }
    Err("The language model gave no valid notes".into())
}

/// The answer for one part in the notes' shape: what is malformed or not backed by the
/// transcript is dropped, cited lines become times.
pub fn check(raw: &Map<String, Value>, sentences: &[Sentence], part: &Range<usize>, has_me: bool) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("summary".into(), json!(text(raw.get("summary").unwrap_or(&Value::Null), 1500).unwrap_or_default()));
    let said: String = sentences[part.clone()].iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" ").to_lowercase();
    let mut speakers: Vec<(String, String)> = Vec::new();
    for s in &sentences[part.clone()] {
        if s.speaker.as_deref().is_some_and(|sp| sp != "me") {
            let l = label(s.speaker.as_deref());
            speakers.push((l.to_lowercase(), l));
        }
    }
    for key in LISTS {
        let mut entries = Vec::new();
        for item in raw.get(key).and_then(Value::as_array).into_iter().flatten() {
            let Some(item) = item.as_object() else { continue };
            let Some(mut item_text) = text(item.get("text").unwrap_or(&Value::Null), MAX_TEXT) else { continue };
            let at = line(item.get("line"), part);
            if key == "mine" && !(has_me && at.is_some_and(|at| accepted(sentences, at))) {
                continue; // attributed to me without anything I said
            }
            let mut entry = Map::new();
            if key == "theirs" {
                let who = text(item.get("who").unwrap_or(&Value::Null), 80);
                if who.as_deref().is_some_and(|w| ["me", "i", "я"].contains(&w.to_lowercase().as_str())) {
                    continue; // mine, misfiled: never a promise of theirs
                }
                let who = whom(who.as_deref(), &speakers, &said);
                if let Some(who) = &who {
                    // "Speaker 2 will…": `who` says who
                    if let Ok(re) = regex::Regex::new(&format!(r"(?i)^{}[\s:,]+(\S.*)", regex::escape(who))) {
                        if let Some(rest) = re.captures(&item_text).map(|c| c[1].to_string()) {
                            let mut chars = rest.chars();
                            item_text = chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default();
                        }
                    }
                }
                entry.insert("text".into(), json!(item_text));
                entry.insert("who".into(), json!(who));
            } else {
                entry.insert("text".into(), json!(item_text));
            }
            entry.insert("at".into(), match at {
                Some(at) => json!((sentences[at].start_s * 10.0).round() / 10.0),
                None => Value::Null,
            });
            if key == "mine" || key == "theirs" {
                entry.insert("due".into(), json!(text(item.get("due").unwrap_or(&Value::Null), 80)));
            }
            entries.push(Value::Object(entry));
        }
        out.insert(key.into(), Value::Array(entries));
    }
    out
}

fn text(value: &Value, limit: usize) -> Option<String> {
    let value = value.as_str()?.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.is_empty() || ["null", "none"].contains(&value.to_lowercase().as_str()) {
        return None; // the model writes null as a string now and then
    }
    if value.chars().count() <= limit {
        Some(value)
    } else {
        Some(value.chars().take(limit - 1).collect::<String>().trim_end().to_string() + "…")
    }
}

/// `text` cut to `limit` tokens (as tokens() counts them).
fn cut(text: &str, limit: usize) -> String {
    let mut text: String = text.to_string();
    while !text.is_empty() && tokens(&text) > limit {
        let keep = text.chars().count() * limit / tokens(&text);
        text = text.chars().take(keep).collect();
    }
    text
}

/// A speaker label of the part, or a name said in it; None for anything else.
fn whom(who: Option<&str>, speakers: &[(String, String)], said: &str) -> Option<String> {
    let who = who?;
    let folded = who.to_lowercase();
    if folded == "unknown" {
        return None;
    }
    if let Some((_, l)) = speakers.iter().find(|(k, _)| *k == folded) {
        return Some(l.clone());
    }
    let pattern = fancy_regex::Regex::new(&format!(r"\b{}\b", fancy_regex::escape(&folded))).ok()?;
    pattern.is_match(said).unwrap_or(false).then(|| who.to_string())
}

/// The sentence index a cited line number stands for; None unless it is in `part`.
fn line(value: Option<&Value>, part: &Range<usize>) -> Option<usize> {
    let n = match value? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))?,
        Value::String(s) if !s.trim().is_empty() && s.trim().chars().all(|c| c.is_ascii_digit()) => s.trim().parse().ok()?,
        _ => return None,
    };
    let index = usize::try_from(n - 1).ok()?;
    part.contains(&index).then_some(index)
}

/// I said this line, or answered within a few lines (a request I took on).
fn accepted(sentences: &[Sentence], at: usize) -> bool {
    sentences[at..(at + 1 + ACCEPTED_WITHIN).min(sentences.len())].iter().any(|s| s.speaker.as_deref() == Some("me"))
}

/// Items of all parts in time order, each once: overlapping parts note the same thing
/// twice, worded differently.
fn merge(lists: Vec<Vec<Value>>) -> Vec<Value> {
    let mut all: Vec<(Value, usize)> = lists.into_iter().enumerate().flat_map(|(n, items)| items.into_iter().map(move |i| (i, n))).collect();
    all.sort_by(|a, b| {
        let key = |v: &Value| (v["at"].is_null(), v["at"].as_f64().unwrap_or(0.0));
        let (ka, kb) = (key(&a.0), key(&b.0));
        ka.0.cmp(&kb.0).then(ka.1.total_cmp(&kb.1))
    });
    let mut merged: Vec<(Value, usize)> = Vec::new();
    for (item, n) in all {
        if !merged.iter().any(|(kept, m)| same(&item, n, kept, *m)) {
            merged.push((item, n));
        }
    }
    merged.into_iter().map(|(i, _)| i).collect()
}

/// Items `a` of part `n` and `b` of part `m` say the same. One line can hold two items
/// (a recap); from two parts it is the overlap, said again.
fn same(a: &Value, n: usize, b: &Value, m: usize) -> bool {
    let similar = difflib::ratio(&a["text"].as_str().unwrap_or("").to_lowercase(), &b["text"].as_str().unwrap_or("").to_lowercase());
    similar >= 0.8 || (!a["at"].is_null() && a["at"] == b["at"] && (n != m || similar >= 0.5))
}

// ---- notes.md -------------------------------------------------------------------

const HEADINGS: [(&str, &str); 4] = [("decisions", "Decisions"), ("mine", "My promises"), ("theirs", "Their promises"), ("questions", "Open questions")];

/// notes.md, next to the session's transcript.md.
pub fn markdown(notes: &Value, title: &str) -> String {
    let mut out = vec![format!("# Notes: {title}"), String::new()];
    if let Some(summary) = notes["summary"].as_str().filter(|s| !s.is_empty()) {
        out.push(summary.to_string());
        out.push(String::new());
    }
    for (key, heading) in HEADINGS {
        let items = notes[key].as_array().cloned().unwrap_or_default();
        if items.is_empty() {
            continue;
        }
        out.push(format!("## {heading}"));
        out.push(String::new());
        for item in items {
            let when = item["at"].as_f64().map(|at| format!("[{}] ", clock(at))).unwrap_or_default();
            let who = item["who"].as_str().filter(|w| !w.is_empty()).map(|w| format!("{w}: ")).unwrap_or_default();
            let due = item["due"].as_str().filter(|d| !d.is_empty()).map(|d| format!(" (due: {d})")).unwrap_or_default();
            out.push(format!("- {when}{who}{}{due}", item["text"].as_str().unwrap_or("")));
        }
        out.push(String::new());
    }
    // notes made before the name was kept
    let model = match notes["model"].as_str().unwrap_or("") {
        m if m == llm::model().id => llm::model().name.clone(),
        m => m.to_string(),
    };
    out.push(format!("_{model}, {}_", notes["created"].as_str().unwrap_or("").replace('T', " ")));
    out.join("\n") + "\n"
}

fn clock(seconds: f64) -> String {
    let whole = seconds as i64;
    format!("{:02}:{:02}", whole / 60, whole % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(speaker: Option<&str>, text: &str, start: f64) -> Sentence {
        Sentence { sid: 0, start_s: start, end_s: start + 1.0, speaker: speaker.map(str::to_string), lang: None, text: text.into(), translation: None }
    }

    #[test]
    fn parts_overlap_and_fit() {
        let numbered: Vec<String> = (0..40).map(|i| format!("[{i}] Speaker 1: {}", "word ".repeat(20))).collect();
        let split = parts(&numbered, 200);
        assert!(split.len() > 1);
        for pair in split.windows(2) {
            assert!(pair[1].start < pair[0].end, "they overlap");
            assert!(pair[1].start > pair[0].start, "they move on");
        }
        assert_eq!(split.last().unwrap().end, 40);
        assert_eq!(parts(&numbered[..3], 10_000), vec![0..3]);
    }

    #[test]
    fn json_in_prose_or_fences() {
        assert!(parse("```json\n{\"a\": 1}\n```").is_some());
        assert!(parse("Here: {\"a\": {\"b\": 2}} done").is_some());
        assert!(parse("no json").is_none());
        assert!(parse("[1, 2]").is_none());
    }

    #[test]
    fn checked_against_the_transcript() {
        let sentences = vec![
            s(Some("2"), "Anna, can you send the report by Friday?", 1.0),
            s(Some("me"), "Yes, I will send it.", 3.04),
            s(Some("2"), "I will book the room.", 5.0),
        ];
        let raw = parse(r#"{"summary": "A  short\nmeeting.", "decisions": [{"line": 9, "text": "x"}, "bad", {"line": 1}],
            "mine": [{"line": 1, "text": "Send the report to Speaker 2 by Friday", "due": "Friday"}, {"line": 3, "text": "Nope", "due": null}],
            "theirs": [{"line": 3, "text": "Speaker 2 will book the room", "who": "speaker 2", "due": "null"}, {"line": 3, "text": "x", "who": "Me"}],
            "questions": [{"line": "1", "text": "Is the report ready?"}]}"#).unwrap();
        let out = check(&raw, &sentences, &(0..3), true);
        assert_eq!(out["summary"], "A short meeting.");
        assert_eq!(out["decisions"], json!([{"text": "x", "at": null}]));
        assert_eq!(out["mine"], json!([{"text": "Send the report to Speaker 2 by Friday", "at": 1.0, "due": "Friday"}]));
        assert_eq!(out["theirs"], json!([{"text": "Will book the room", "who": "Speaker 2", "at": 5.0, "due": null}]));
        assert_eq!(out["questions"], json!([{"text": "Is the report ready?", "at": 1.0}]));
        let without_me = check(&raw, &sentences, &(0..3), false);
        assert_eq!(without_me["mine"], json!([]));
    }

    #[test]
    fn overlapping_parts_note_things_once() {
        let a = vec![json!({"text": "Send the report by Friday", "at": 10.0})];
        let b = vec![json!({"text": "Send the report by Friday.", "at": 10.0}), json!({"text": "Book a room", "at": 5.0})];
        let merged = merge(vec![a, b]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0]["text"], "Book a room");
    }

    #[test]
    fn notes_as_markdown() {
        let notes = json!({"summary": "S.", "decisions": [{"text": "D", "at": 61.0}], "mine": [], "theirs": [{"text": "T", "at": null, "who": "Speaker 2", "due": "Friday"}],
            "questions": [], "model": "gemma-4-E4B-it", "created": "2026-12-02T18:00:00"});
        let md = markdown(&notes, "Call");
        assert!(md.starts_with("# Notes: Call\n\nS.\n\n## Decisions\n\n- [01:01] D\n\n## Their promises\n\n- Speaker 2: T (due: Friday)\n"));
        assert!(md.ends_with("_Gemma 4 E4B, 2026-12-02 18:00:00_\n"));
    }
}
