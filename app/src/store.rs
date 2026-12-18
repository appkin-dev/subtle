//! Every session in one SQLite file, written while it runs, searchable.
//!
//! `data_dir()/subtle.db` in WAL mode: other processes (the MCP server) read it
//! while Subtle writes. Each write commits at once, so a crash keeps everything
//! heard so far. Session folders keep audio.wav and transcript.md (an export
//! written at the end); the database is what History, search and Claude read.
//!
//! Schema (PRAGMA user_version = 2):
//!
//!     sessions
//!       id          TEXT PRIMARY KEY  folder name, e.g. 2026-12-02_18-29-19 (files: ..._file)
//!       kind        TEXT NOT NULL     'meeting' | 'file'
//!       started     TEXT NOT NULL     local time, ISO: 2026-12-02T18:29:19
//!       duration_s  REAL              length of audio.wav; NULL while running (or after a crash)
//!       title       TEXT              NULL for now
//!       about       TEXT NOT NULL     header lines, one per line ("Subtle meeting ...", devices, languages)
//!       folder      TEXT NOT NULL     absolute path of the folder with audio.wav and transcript.md
//!       source      TEXT              file mode: the transcribed file's path
//!       hidden      INTEGER NOT NULL DEFAULT 0   1 = keep away from Claude/MCP
//!       notes       TEXT              JSON from the after-call notes, or NULL
//!
//!     sentences
//!       id          INTEGER PRIMARY KEY   rowid of sentences_fts
//!       session     TEXT NOT NULL REFERENCES sessions(id)
//!       sid         INTEGER NOT NULL  the pipeline's sentence id; unique per session
//!       start_s     REAL NOT NULL     position in audio.wav, seconds
//!       end_s       REAL NOT NULL
//!       speaker     TEXT              'me' (own mic), '1', '2'... (meeting voices), NULL = unknown
//!       lang        TEXT              locale such as en-US, NULL = unknown
//!       text        TEXT NOT NULL
//!       translation TEXT              NULL = none (off, skipped, failed, or not yet there)
//!
//!     sentences_fts  FTS5(text, translation), unicode61 remove_diacritics 2,
//!                    rowid = sentences.id, kept in sync by triggers on sentences.
//!                    It holds its own copy with ё folded to е (Russian writes both).
//!
//!     dictations     every dictation, kept unless the user turns it off; never shown to Claude
//!
//! search() snippets wrap matched words in MARK (U+0002 … U+0003): escape the
//! text for HTML first, then turn the markers into <mark> tags.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;
use serde_json::{json, Value};

pub const MARK: (&str, &str) = ("\u{2}", "\u{3}");

const FOLD_NEW_TEXT: &str = "replace(replace(new.text, 'ё', 'е'), 'Ё', 'Е')";
const FOLD_NEW_TRANSLATION: &str = "replace(replace(new.translation, 'ё', 'е'), 'Ё', 'Е')";

fn schema() -> String {
    format!(
        "
CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    started TEXT NOT NULL,
    duration_s REAL,
    title TEXT,
    about TEXT NOT NULL,
    folder TEXT NOT NULL,
    source TEXT,
    hidden INTEGER NOT NULL DEFAULT 0,
    notes TEXT
);
CREATE TABLE IF NOT EXISTS sentences (
    id INTEGER PRIMARY KEY,
    session TEXT NOT NULL REFERENCES sessions(id),
    sid INTEGER NOT NULL,
    start_s REAL NOT NULL,
    end_s REAL NOT NULL,
    speaker TEXT,
    lang TEXT,
    text TEXT NOT NULL,
    translation TEXT,
    UNIQUE (session, sid)
);
CREATE INDEX IF NOT EXISTS sentences_by_time ON sentences(session, start_s);
CREATE VIRTUAL TABLE IF NOT EXISTS sentences_fts USING fts5(
    text, translation, tokenize = 'unicode61 remove_diacritics 2'
);
CREATE TRIGGER IF NOT EXISTS sentences_insert AFTER INSERT ON sentences BEGIN
    INSERT INTO sentences_fts(rowid, text, translation) VALUES (new.id, {FOLD_NEW_TEXT}, {FOLD_NEW_TRANSLATION});
END;
-- not on speaker: relabels arrive every few seconds and change nothing searchable
CREATE TRIGGER IF NOT EXISTS sentences_update AFTER UPDATE OF text, translation ON sentences BEGIN
    UPDATE sentences_fts SET text = {FOLD_NEW_TEXT}, translation = {FOLD_NEW_TRANSLATION} WHERE rowid = new.id;
END;
CREATE TRIGGER IF NOT EXISTS sentences_delete AFTER DELETE ON sentences BEGIN
    DELETE FROM sentences_fts WHERE rowid = old.id;
END;
CREATE TABLE IF NOT EXISTS dictations (
    id INTEGER PRIMARY KEY,
    at TEXT NOT NULL,
    lang TEXT,
    heard TEXT NOT NULL,
    text TEXT NOT NULL,
    typed TEXT NOT NULL,
    style TEXT NOT NULL,
    target TEXT,
    audio TEXT,
    timings TEXT NOT NULL
);
PRAGMA user_version = 2;
"
    )
}

/// One connection per process, shared by the pipeline's threads.
static DB: Mutex<Option<(PathBuf, Connection)>> = Mutex::new(None);

pub type Result<T> = std::result::Result<T, String>;

fn err(e: rusqlite::Error) -> String {
    format!("Subtle's database: {e}")
}

/// Run `f` on the connection, opened on first use (and again if the data folder moved).
fn with<T>(f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> Result<T> {
    let path = crate::paths::data_dir().join("subtle.db");
    let mut db = DB.lock().unwrap_or_else(|e| e.into_inner());
    if db.as_ref().is_none_or(|(p, _)| *p != path) {
        *db = None;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let conn = Connection::open(&path).map_err(err)?;
        conn.pragma_update(None, "journal_mode", "WAL").map_err(err)?;
        conn.pragma_update(None, "synchronous", "NORMAL").map_err(err)?; // an app crash loses no commit
        conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(err)?;
        conn.pragma_update(None, "foreign_keys", "ON").map_err(err)?;
        conn.execute_batch(&schema()).map_err(err)?;
        *db = Some((path, conn));
    }
    f(&mut db.as_mut().expect("open").1).map_err(err)
}

/// A speaker as the database keeps it: "me", "1", "2"..., or NULL.
pub fn speaker_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// A speaker as the window shows it: 1, 2... as numbers, "me", or null.
pub fn speaker_value(text: Option<&str>) -> Value {
    match text {
        None => Value::Null,
        Some(t) if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) => t.parse::<i64>().map(Value::from).unwrap_or(Value::Null),
        Some(t) => Value::String(t.to_string()),
    }
}

// ---- writing a session -----------------------------------------------------

pub fn create_session(id: &str, kind: &str, started: &str, about: &str, folder: &str, source: Option<&str>) -> Result<()> {
    with(|db| {
        db.execute(
            "INSERT INTO sessions (id, kind, started, about, folder, source) VALUES (?, ?, ?, ?, ?, ?)",
            params![id, kind, started, about, folder, source],
        )
        .map(|_| ())
    })
}

#[allow(clippy::too_many_arguments)]
pub fn add_sentence(
    session: &str, sid: i64, start_s: f64, end_s: f64, text: &str, lang: Option<&str>, speaker: Option<&str>,
    translation: Option<&str>,
) -> Result<()> {
    with(|db| {
        db.execute(
            "INSERT INTO sentences (session, sid, start_s, end_s, speaker, lang, text, translation) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![session, sid, start_s, end_s, speaker, lang, text, translation],
        )
        .map(|_| ())
    })
}

/// A corrected sentence (the user's edit); the search index follows.
pub fn set_text(session: &str, sid: i64, text: &str) -> Result<()> {
    with(|db| db.execute("UPDATE sentences SET text = ? WHERE session = ? AND sid = ?", params![text, session, sid]).map(|_| ()))
}

/// `translation` of the text `source`, kept only while the sentence still says
/// `source`: a translation of a line corrected since is out of date. True if kept.
pub fn set_translation(session: &str, sid: i64, translation: Option<&str>, source: Option<&str>) -> Result<bool> {
    with(|db| {
        db.execute(
            "UPDATE sentences SET translation = ? WHERE session = ? AND sid = ? AND text = ?",
            params![translation, session, sid, source],
        )
        .map(|n| n > 0)
    })
}

/// `speaker`: "1", "2", ... for meeting voices, "me" for the user's mic.
pub fn set_speaker(session: &str, sid: i64, speaker: Option<&str>) -> Result<()> {
    with(|db| db.execute("UPDATE sentences SET speaker = ? WHERE session = ? AND sid = ?", params![speaker, session, sid]).map(|_| ()))
}

pub fn finish_session(session: &str, duration_s: f64) -> Result<()> {
    with(|db| db.execute("UPDATE sessions SET duration_s = ? WHERE id = ?", params![duration_s, session]).map(|_| ()))
}

pub fn set_hidden(session: &str, hidden: bool) -> Result<()> {
    with(|db| db.execute("UPDATE sessions SET hidden = ? WHERE id = ?", params![hidden as i64, session]).map(|_| ()))
}

/// `notes`: anything JSON can hold; null clears them.
pub fn set_notes(session: &str, notes: &Value) -> Result<()> {
    let text = if notes.is_null() { None } else { Some(notes.to_string()) };
    with(|db| db.execute("UPDATE sessions SET notes = ? WHERE id = ?", params![text, session]).map(|_| ()))
}

pub fn delete_session(session: &str) -> Result<()> {
    with(|db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM sentences WHERE session = ?", params![session])?;
        tx.execute("DELETE FROM sessions WHERE id = ?", params![session])?;
        tx.commit()
    })
}

// ---- dictations ---------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub fn add_dictation(
    at: &str, lang: Option<&str>, heard: &str, text: &str, typed: &str, style: &str, target: Option<&str>,
    audio: Option<&str>, timings: &Value,
) -> Result<()> {
    with(|db| {
        db.execute(
            "INSERT INTO dictations (at, lang, heard, text, typed, style, target, audio, timings) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![at, lang, heard, text, typed, style, target, audio, timings.to_string()],
        )
        .map(|_| ())
    })
}

/// The newest dictations first.
pub fn list_dictations(limit: i64) -> Result<Vec<Value>> {
    with(|db| {
        let mut statement = db.prepare("SELECT id, at, lang, heard, text, typed, style, target, audio, timings FROM dictations ORDER BY id DESC LIMIT ?")?;
        let rows = statement.query_map(params![limit], |row| {
            let timings: String = row.get(9)?;
            Ok(json!({
                "id": row.get::<_, i64>(0)?, "at": row.get::<_, String>(1)?, "lang": row.get::<_, Option<String>>(2)?,
                "heard": row.get::<_, String>(3)?, "text": row.get::<_, String>(4)?, "typed": row.get::<_, String>(5)?,
                "style": row.get::<_, String>(6)?, "target": row.get::<_, Option<String>>(7)?,
                "audio": row.get::<_, Option<String>>(8)?,
                "timings": serde_json::from_str::<Value>(&timings).unwrap_or(json!({})),
            }))
        })?;
        rows.collect()
    })
}

pub fn clear_dictations() -> Result<()> {
    with(|db| db.execute("DELETE FROM dictations", []).map(|_| ()))
}

// ---- reading -------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct Sentence {
    pub sid: i64,
    pub start_s: f64,
    pub end_s: f64,
    pub speaker: Option<String>,
    pub lang: Option<String>,
    pub text: String,
    pub translation: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub kind: String,
    pub started: String,
    pub duration_s: Option<f64>,
    pub title: Option<String>,
    pub about: String,
    pub folder: String,
    pub source: Option<String>,
    pub hidden: bool,
    pub notes: Option<Value>,
    pub sentences: Vec<Sentence>,
}

impl Session {
    /// As the window takes it (without the sentences).
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "kind": self.kind, "started": self.started, "duration_s": self.duration_s,
            "title": self.title, "about": self.about, "folder": self.folder, "source": self.source,
            "hidden": self.hidden, "notes": self.notes,
        })
    }
}

/// Newest first, with `minutes` and a `preview` (the first two sentences).
pub fn list_sessions(limit: Option<i64>) -> Result<Vec<Value>> {
    with(|db| {
        let mut statement = db.prepare(
            "SELECT id, kind, started, title, folder, source, hidden, \
             COALESCE(duration_s, (SELECT MAX(end_s) FROM sentences WHERE session = sessions.id), 0) AS seconds \
             FROM sessions ORDER BY started DESC, id DESC LIMIT ?",
        )?;
        let rows: Vec<(String, String, String, Option<String>, String, Option<String>, i64, f64)> = statement
            .query_map(params![limit.unwrap_or(-1)], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut first = db.prepare("SELECT text FROM sentences WHERE session = ? ORDER BY start_s, sid LIMIT 2")?;
        let mut out = Vec::new();
        for (id, kind, started, title, folder, source, hidden, seconds) in rows {
            let texts: Vec<String> = first.query_map(params![id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            let preview: String = texts.join(" ").chars().take(160).collect();
            out.push(json!({
                "id": id, "kind": kind, "started": started, "title": title, "folder": folder, "source": source,
                "hidden": hidden != 0, "minutes": (seconds / 60.0 * 10.0).round() / 10.0, "preview": preview,
            }));
        }
        Ok(out)
    })
}

fn sentence(row: &Row) -> rusqlite::Result<Sentence> {
    Ok(Sentence {
        sid: row.get(0)?,
        start_s: row.get(1)?,
        end_s: row.get(2)?,
        speaker: row.get(3)?,
        lang: row.get(4)?,
        text: row.get(5)?,
        translation: row.get(6)?,
    })
}

/// The session's row with `sentences` in time order, or None.
pub fn get_session(session: &str) -> Result<Option<Session>> {
    with(|db| {
        let found = db
            .query_row(
                "SELECT id, kind, started, duration_s, title, about, folder, source, hidden, notes FROM sessions WHERE id = ?",
                params![session],
                |row| {
                    let notes: Option<String> = row.get(9)?;
                    Ok(Session {
                        id: row.get(0)?,
                        kind: row.get(1)?,
                        started: row.get(2)?,
                        duration_s: row.get(3)?,
                        title: row.get(4)?,
                        about: row.get(5)?,
                        folder: row.get(6)?,
                        source: row.get(7)?,
                        hidden: row.get::<_, i64>(8)? != 0,
                        notes: notes.and_then(|n| serde_json::from_str(&n).ok()).filter(|n: &Value| !n.is_null()),
                        sentences: Vec::new(),
                    })
                },
            )
            .optional()?;
        let Some(mut found) = found else { return Ok(None) };
        let mut statement = db.prepare(
            "SELECT sid, start_s, end_s, speaker, lang, text, translation FROM sentences WHERE session = ? ORDER BY start_s, sid",
        )?;
        found.sentences = statement.query_map(params![session], sentence)?.collect::<rusqlite::Result<_>>()?;
        Ok(Some(found))
    })
}

/// Sentences matching every word of `query` (as a prefix, in the text or its
/// translation), best first. `snippet` wraps matched words in MARK.
pub fn search(query: &str, limit: i64) -> Result<Vec<Value>> {
    let matched = match_query(query);
    if matched.is_empty() {
        return Ok(Vec::new());
    }
    with(|db| {
        let mut statement = db.prepare(
            "SELECT s.session, s.sid, s.start_s, s.speaker, snippet(sentences_fts, -1, ?, ?, '…', 16) AS snippet \
             FROM sentences_fts JOIN sentences s ON s.id = sentences_fts.rowid \
             WHERE sentences_fts MATCH ? ORDER BY rank LIMIT ?",
        )?;
        let rows = statement.query_map(params![MARK.0, MARK.1, matched, limit], |row| {
            Ok(json!({
                "session": row.get::<_, String>(0)?, "sid": row.get::<_, i64>(1)?, "start_s": row.get::<_, f64>(2)?,
                "speaker": row.get::<_, Option<String>>(3)?, "snippet": row.get::<_, String>(4)?,
            }))
        })?;
        rows.collect()
    })
}

/// Each word as a quoted prefix term, so nothing the user types is FTS syntax.
pub fn match_query(query: &str) -> String {
    query
        .replace('ё', "е")
        .replace('Ё', "Е")
        .split_whitespace()
        .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

// ---- sessions recorded before the database ------------------------------------

/// Add session folders the database doesn't have yet (recorded before it), from
/// their transcript.md and audio.wav. The folders are only read.
pub fn import_folders(root: &Path) -> Vec<String> {
    if !root.is_dir() {
        return Vec::new();
    }
    let known: std::collections::HashSet<String> = with(|db| {
        let mut statement = db.prepare("SELECT id FROM sessions")?;
        let ids = statement.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>();
        ids
    })
    .unwrap_or_default();
    let mut folders: Vec<PathBuf> = std::fs::read_dir(root)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir() && !known.contains(&p.file_name().unwrap_or_default().to_string_lossy().to_string()))
                .collect()
        })
        .unwrap_or_default();
    folders.sort();
    let mut added = Vec::new();
    for folder in folders {
        let name = folder.file_name().unwrap_or_default().to_string_lossy().to_string();
        let imported = read_folder(&folder).and_then(|(session, sentences)| {
            with(|db| {
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                tx.execute(
                    "INSERT INTO sessions (id, kind, started, duration_s, about, folder, source) VALUES (?, ?, ?, ?, ?, ?, ?)",
                    params![session.id, session.kind, session.started, session.duration_s, session.about, session.folder, session.source],
                )?;
                for (sid, s) in sentences.iter().enumerate() {
                    tx.execute(
                        "INSERT INTO sentences (session, sid, start_s, end_s, speaker, lang, text, translation) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                        params![session.id, sid as i64 + 1, s.start_s, s.end_s, s.speaker, s.lang, s.text, s.translation],
                    )?;
                }
                tx.commit()
            })
        });
        match imported {
            Ok(()) => added.push(name),
            Err(e) => crate::logln!("Not imported: {}: {e}", folder.display()), // one odd folder must not stop the app
        }
    }
    added
}

fn read_folder(folder: &Path) -> Result<(Session, Vec<Sentence>)> {
    let transcript = folder.join("transcript.md");
    let (about, sentences) = if transcript.exists() {
        read_transcript(&std::fs::read_to_string(&transcript).map_err(|e| e.to_string())?)
    } else {
        (Vec::new(), Vec::new())
    };
    let source_file = folder.join("source.txt"); // file sessions saved their source here before the database
    let kind = if source_file.exists() || about.first().is_some_and(|a| a.starts_with("Subtle file")) { "file" } else { "meeting" };
    let source = if source_file.exists() {
        std::fs::read_to_string(&source_file).ok().map(|s| s.trim().to_string())
    } else {
        about.iter().find_map(|a| a.strip_prefix("File: ").map(str::to_string))
    };
    let duration_s = crate::record::wav_seconds(&folder.join("audio.wav"));
    let name = folder.file_name().unwrap_or_default().to_string_lossy().to_string();
    // the folder's name is when it started; a suffix (_file, -2) may follow
    let started = name
        .get(..19)
        .and_then(|s| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d_%H-%M-%S").ok())
        .or_else(|| {
            let modified = std::fs::metadata(folder).and_then(|m| m.modified()).ok()?;
            Some(chrono::DateTime::<chrono::Local>::from(modified).naive_local())
        })
        .map(|t| t.format("%Y-%m-%dT%H:%M:%S").to_string())
        .unwrap_or_default();
    Ok((
        Session {
            id: name,
            kind: kind.into(),
            started,
            duration_s,
            title: None,
            about: about.join("\n"),
            folder: folder.to_string_lossy().to_string(),
            source,
            hidden: false,
            notes: None,
            sentences: Vec::new(),
        },
        sentences,
    ))
}

/// transcript.md as record.rs writes it -> header lines, and its sentences.
pub fn read_transcript(md: &str) -> (Vec<String>, Vec<Sentence>) {
    static ENTRY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^\*\*\[(\d+):(\d+(?:\.\d+)?)–(\d+):(\d+(?:\.\d+)?)\] (.+?)\*\* · (\S+)$").unwrap()
    });
    let mut about = Vec::new();
    let mut sentences: Vec<(Sentence, Vec<String>)> = Vec::new();
    let mut open = false;
    for line in md.lines() {
        let line = line.trim_end(); // two trailing spaces are a Markdown line break
        if let Some(m) = ENTRY.captures(line) {
            let who = &m[5];
            let lang = &m[6];
            let speaker = if who == "Me" {
                Some("me".to_string())
            } else {
                let n = who.strip_prefix("Speaker ").unwrap_or(who).replace('?', "");
                (!n.is_empty()).then_some(n)
            };
            let time = |min: &str, sec: &str| min.parse::<f64>().unwrap_or(0.0) * 60.0 + sec.parse::<f64>().unwrap_or(0.0);
            sentences.push((
                Sentence {
                    sid: 0,
                    start_s: time(&m[1], &m[2]),
                    end_s: time(&m[3], &m[4]),
                    speaker,
                    lang: (lang != "?").then(|| lang.to_string()),
                    text: String::new(),
                    translation: None,
                },
                Vec::new(),
            ));
            open = true;
        } else if sentences.is_empty() {
            if let Some(rest) = line.strip_prefix("# ").or_else(|| line.strip_prefix("- ")) {
                about.push(rest.to_string());
            }
        } else if !open || line.is_empty() {
            open = false; // a blank line ends the entry
        } else if let Some(rest) = line.strip_prefix("→ ") {
            sentences.last_mut().expect("entry").0.translation = Some(rest.to_string());
        } else {
            let (entry, text) = sentences.last_mut().expect("entry");
            match entry.translation.as_mut() {
                Some(t) => {
                    t.push('\n');
                    t.push_str(line);
                }
                None => text.push(line.to_string()),
            }
        }
    }
    let rows = sentences
        .into_iter()
        .map(|(mut s, text)| {
            s.text = text.join("\n");
            s
        })
        .collect();
    (about, rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_are_quoted_prefixes() {
        assert_eq!(match_query("ёлка  \"decid"), "\"елка\"* \"\"\"decid\"*");
        assert_eq!(match_query("   "), "");
    }

    #[test]
    fn transcripts_read_back() {
        let md = "# Subtle meeting 2026-12-02 18:29:19\n\n- Meeting audio: x\n\n**[00:01.5–00:03.0] Speaker 2** · en-US  \nHello there.  \n→ Привет.\n\n**[00:04.0–00:05.0] Me** · ?  \nYes\n\n";
        let (about, rows) = read_transcript(md);
        assert_eq!(about, ["Subtle meeting 2026-12-02 18:29:19", "Meeting audio: x"]);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].start_s, rows[0].end_s), (1.5, 3.0));
        assert_eq!(rows[0].speaker.as_deref(), Some("2"));
        assert_eq!(rows[0].text, "Hello there.");
        assert_eq!(rows[0].translation.as_deref(), Some("Привет."));
        assert_eq!(rows[1].speaker.as_deref(), Some("me"));
        assert_eq!(rows[1].lang, None);
    }
}
