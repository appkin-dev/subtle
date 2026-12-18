"""After-call notes by the language model (llm.py): a summary, decisions, promises
(mine and theirs) and open questions, each tied to the time it was said.

The transcript goes to the model as numbered lines ("[12] Speaker 2: text") and
it answers JSON shaped by SCHEMA, citing a line for every item; the line gives
the item's time in audio.wav, so a time is always a real sentence's. A transcript
too long for one request (budget()) is split into parts that overlap a little, each told
what the parts before it noted (the newest of it, if it is a lot); their items are
merged and their summaries combined into one. Every request, the answer included,
stays within REQUEST_TOKENS. What the model returns is checked against the transcript:
malformed items are dropped, "mine" needs a line said by me, "who" a speaker or
a name the transcript has.
"""

from __future__ import annotations

import json
import re
from datetime import datetime
from difflib import SequenceMatcher

from . import languages, llm

VERSION = 1
LISTS = ("decisions", "mine", "theirs", "questions")
# A request all told: the instructions, what the parts before noted, the transcript
# and the answer. 12k of the server's 16k tokens (llm.CONTEXT), so live translation,
# which shares the server, has room. The transcript gets what the rest leaves, about
# half an hour of busy talk: a part misses what the others said, so fewer, longer
# parts note fewer wrong things.
REQUEST_TOKENS = 12_000  # an API's models read far more at once: budget()
ANSWER_TOKENS = 2000
EARLIER_TOKENS = 1500   # the items of the parts before, at most
COMBINE_TOKENS = 400    # the summary of the parts' summaries
# UTF-8 bytes a token, a digit a token of its own ("[1234] Speaker 2:"): 15-20% over
# Gemma's count for English, a little over for CJK, 10% under for lines of one word.
BYTES_PER_TOKEN = 3
OVERLAP = 6             # lines a part repeats from the one before: an answer may follow its request
MAX_ITEMS = 10          # per list and part: bounds the answer
MAX_TEXT = 300          # characters of an item
ACCEPTED_WITHIN = 3     # lines after a request in which my answer accepts it
MIN_CHARS = 100         # less said than this makes no notes
TIMEOUT = 600           # s per request: a cold start's first long prompt, or an API's whole meeting

SYSTEM = """You write the notes after a meeting, from its transcript made by speech recognition (expect misheard words; do not guess what they meant).
Each line is "[number] speaker: text". "Me" is the user the notes are for; "Speaker 1", "Speaker 2" and so on are other people (one person may have got two numbers); "Unknown" can be anyone.

Answer with JSON:
- summary: 2-5 sentences: what the meeting was about and what came out of it.
- decisions: what was agreed or decided. Not ideas, options or suggestions nobody settled.
- mine: what Me promised or agreed to do, including a request to Me that Me accepted. Not what Me asked others to do, not requests Me declined or did not answer.
- theirs: what the other people promised or agreed to do themselves, including things for Me. Not what they asked Me to do. who: their speaker label as in the transcript ("Speaker 2"), or their name if the transcript says it; null if unclear.
- questions: questions that stayed open: not answered, or left for later. Word each as a question.
For every item: line = the number of the line that shows it best; text = one short concrete sentence that keeps what, for whom and by when ("Send the drill report to Anna by Friday"), never vague ("follow up", "look into it"); due = the deadline as said ("Friday", "end of the month") or null.
Use only what the transcript says. Empty lists are fine; never invent items.
Write every text in {lang}. Keep names of people, products and systems as they are."""

NO_ME = "There are no lines by Me (the user's microphone was not recorded), so mine stays empty.\n"
PART = ("This is part {n} of {total} of a long meeting: note what this part says; "
        "the summary is of this part.\n")
# A recap at the end of a meeting repeats what an earlier part noted already.
EARLIER = "Noted in the parts before (do not note these again, even when they are repeated):\n"
TRANSCRIPT = "\nTranscript:\n"
WRITE_IN = "\n\nWrite every text in {lang}."  # said again: after a long English transcript some write English
COMBINE =("These are summaries of consecutive parts of one meeting. Write one summary of the whole "
           "meeting in 2-5 sentences in {lang}: what it was about and what came out of it. "
           "Answer with the summary only.")


def _items(**fields) -> dict:
    return {"type": "array", "maxItems": MAX_ITEMS, "items": {
        "type": "object", "additionalProperties": False,
        # The line comes first: the model picks its evidence, then words the item.
        "properties": {"line": {"type": "integer"}, "text": {"type": "string"}, **fields},
        "required": ["line", "text", *fields]}}


_TEXT_OR_NULL = {"type": ["string", "null"]}
SCHEMA = {
    "type": "object", "additionalProperties": False,
    "properties": {
        "summary": {"type": "string"},
        "decisions": _items(),
        "mine": _items(due=_TEXT_OR_NULL),
        "theirs": _items(who=_TEXT_OR_NULL, due=_TEXT_OR_NULL),
        "questions": _items(),
    },
    "required": ["summary", *LISTS],
}


def label(speaker) -> str:
    if speaker == "me":
        return "Me"
    return f"Speaker {speaker}" if speaker else "Unknown"


def lines(sentences: list[dict]) -> list[str]:
    """The transcript as the model reads it, numbered from 1."""
    return [f"[{i}] {label(s['speaker'])}: {' '.join(s['text'].split())}" for i, s in enumerate(sentences, 1)]


def enough(sentences: list[dict]) -> bool:
    """Was enough said for notes?"""
    return sum(len(s["text"].strip()) for s in sentences) >= MIN_CHARS


def tokens(text: str) -> int:
    """About how many tokens `text` takes, rather more than fewer."""
    return (len(text.encode()) + 2 * sum(c.isdigit() for c in text)) // BYTES_PER_TOKEN + 1


def budget() -> int:
    """Tokens a request may take, the answer included: REQUEST_TOKENS of the local
    model, or what the API's models read at once (a long meeting in one request)."""
    api = llm.remote()
    return (api.notes_tokens if api else None) or REQUEST_TOKENS


def room(system: str) -> int:
    """Tokens of transcript a request has room for: what the instructions, the
    items of the parts before and the answer leave of the budget()."""
    head = PART.format(n=999, total=999) + NO_ME + EARLIER + TRANSCRIPT + WRITE_IN  # the longest head there is
    return budget() - ANSWER_TOKENS - EARLIER_TOKENS - tokens(system) - tokens(head)


def parts(numbered: list[str], budget: int) -> list[range]:
    """Indices of the lines each request gets: consecutive, within `budget`
    tokens, each repeating the last OVERLAP lines of the one before."""
    sizes = [tokens(line) for line in numbered]
    out, start, done = [], 0, 0  # done: lines in a part so far
    while done < len(numbered):
        end, used = start, 0
        while end < len(numbered) and (end <= done or used + sizes[end] <= budget):  # a new line at least
            used += sizes[end]
            end += 1
        out.append(range(start, end))
        done, start = end, max(end - OVERLAP, start + 1)
    return out


def prompt(numbered: list[str], part: range, n: int, total: int, has_me: bool,
           earlier: dict | None = None) -> str:
    """The request for one part; `earlier`: the items the parts before it gave."""
    head = (PART.format(n=n, total=total) if total > 1 else "") + ("" if has_me else NO_ME)
    if earlier and (noted := recap(earlier)):
        head += EARLIER + noted
    return head + TRANSCRIPT + "\n".join(numbered[i] for i in part)


def recap(earlier: dict) -> str:
    """The items of the parts before as the next request lists them: the newest
    that fit in EARLIER_TOKENS (the ones a part may note again are mostly just
    before it), in the lists' order."""
    items = [(i["at"], f"- {key}: {i['text']}\n") for key in LISTS for i in earlier[key]]
    keep, used = set(), 0
    for n in sorted(range(len(items)), key=lambda n: -1 if items[n][0] is None else items[n][0], reverse=True):
        used += tokens(items[n][1])
        if used > EARLIER_TOKENS:
            break
        keep.add(n)
    return "".join(line for n, (_, line) in enumerate(items) if n in keep)


def parse(answer: str) -> dict | None:
    """The JSON object in `answer`, also inside a code fence or prose; None if there is none."""
    for text in (answer, answer[answer.find("{"):answer.rfind("}") + 1]):
        try:
            value = json.loads(text)
        except ValueError:
            continue
        if isinstance(value, dict):
            return value
    return None


def generate(sentences: list[dict], target: str | None, *, include_requests: bool = False) -> dict:
    """Notes on `sentences` (store.get_session's), written in the translation
    `target` language, English without one. Raises when the model fails."""
    sentences = [s for s in sentences if s["text"].strip()]
    if not sentences or not (include_requests or enough(sentences)):
        raise ValueError("Too little was said for notes")
    lang = target or "en"
    system = SYSTEM.replace("{lang}", languages.name(lang) or lang)
    if include_requests:
        system += ("\nInclude unanswered requests for the listener's input under questions, even if "
                   "phrased as statements. Cite the line where each request was made.")
    numbered = lines(sentences)
    has_me = any(s["speaker"] == "me" for s in sentences)
    split = parts(numbered, room(system))
    found = []
    for n, part in enumerate(split, 1):
        earlier = {key: _merge(f[key] for f in found) for key in LISTS}
        raw = _ask(system, prompt(numbered, part, n, len(split), has_me, earlier)
                   + WRITE_IN.format(lang=languages.name(lang) or lang))
        found.append(check(raw, sentences, part, has_me))
    if len(found) == 1:
        summary = found[0]["summary"]
    else:
        combine = COMBINE.replace("{lang}", languages.name(lang) or lang)
        # Each summary gets its share of the request ("Part n: " and the blank line
        # after it included): a very long meeting has many.
        share = (budget() - COMBINE_TOKENS - tokens(combine)) // len(found) - tokens(f"Part {len(found)}: \n\n")
        summary = _text(llm.complete(
            combine, "\n\n".join(f"Part {n}: {_cut(f['summary'], share)}" for n, f in enumerate(found, 1)
                                 if f["summary"]),
            max_tokens=COMBINE_TOKENS, timeout=TIMEOUT, effort="medium"), 1500) or ""
    return {"version": VERSION, "lang": lang, "summary": summary,
            **{key: _merge(f[key] for f in found) for key in LISTS},
            "model": llm.name(), "created": datetime.now().isoformat(timespec="seconds")}


def _ask(system: str, user: str) -> dict:
    """The model's JSON answer, asked twice at most: an answer cut at
    ANSWER_TOKENS is invalid, and a warmer second try rarely runs as long."""
    for temperature in (0.2, 0.6):
        raw = parse(llm.complete(system, user, max_tokens=ANSWER_TOKENS, temperature=temperature,
                                 timeout=TIMEOUT, schema=SCHEMA, effort="medium"))
        if raw is not None:
            return raw
    raise RuntimeError("The language model gave no valid notes")


def check(raw: dict, sentences: list[dict], part: range, has_me: bool) -> dict:
    """The answer for one part in the notes' shape: what is malformed or not
    backed by the transcript is dropped, cited lines become times."""
    out = {"summary": _text(raw.get("summary"), 1500) or ""}
    said = " ".join(sentences[i]["text"] for i in part).casefold()
    speakers = {label(sentences[i]["speaker"]).casefold(): label(sentences[i]["speaker"]) for i in part
                if sentences[i]["speaker"] not in ("me", None)}
    for key in LISTS:
        items = raw.get(key)
        out[key] = []
        for item in items if isinstance(items, list) else []:
            if not isinstance(item, dict) or not (text := _text(item.get("text"), MAX_TEXT)):
                continue
            at = _line(item.get("line"), part)
            if key == "mine" and not (has_me and at is not None and _accepted(sentences, at)):
                continue  # attributed to me without anything I said
            entry = {"text": text}
            if key == "theirs":
                who = _text(item.get("who"), 80)
                if who and who.casefold() in ("me", "i", "я"):
                    continue  # mine, misfiled: never a promise of theirs
                entry["who"] = _who(who, speakers, said)
                if entry["who"] and (rest := re.match(rf"{re.escape(entry['who'])}[\s:,]+(\S.*)", text, re.I)):
                    entry["text"] = rest[1][0].upper() + rest[1][1:]  # "Speaker 2 will…": `who` says who
            entry["at"] = None if at is None else round(sentences[at]["start_s"], 1)
            if key in ("mine", "theirs"):
                entry["due"] = _text(item.get("due"), 80)
            out[key].append(entry)
    return out


def _text(value, limit: int) -> str | None:
    if not isinstance(value, str) or not (value := " ".join(value.split())) or value.casefold() in ("null", "none"):
        return None  # the model writes null as a string now and then
    return value if len(value) <= limit else value[:limit - 1].rstrip() + "…"


def _cut(text: str, limit: int) -> str:
    """`text` cut to `limit` tokens (as tokens() counts them)."""
    while text and tokens(text) > limit:
        text = text[:len(text) * limit // tokens(text)]
    return text


def _who(who: str | None, speakers: dict, said: str) -> str | None:
    """A speaker label of the part, or a name said in it; None for anything else."""
    if not who or who.casefold() == "unknown":
        return None
    if who.casefold() in speakers:
        return speakers[who.casefold()]
    return who if re.search(rf"\b{re.escape(who.casefold())}\b", said) else None


def _line(value, part: range) -> int | None:
    """The sentence index a cited line number stands for; None unless it is in `part`."""
    if isinstance(value, str) and value.strip().isdigit():
        value = int(value)
    if not isinstance(value, int) or isinstance(value, bool):
        return None
    return value - 1 if value - 1 in part else None


def _accepted(sentences: list[dict], at: int) -> bool:
    """I said this line, or answered within a few lines (a request I took on)."""
    return any(s["speaker"] == "me" for s in sentences[at:at + 1 + ACCEPTED_WITHIN])


def _merge(lists) -> list[dict]:
    """Items of all parts in time order, each once: overlapping parts note the
    same thing twice, worded differently."""
    merged: list[tuple[dict, int]] = []
    for item, n in sorted(((i, n) for n, items in enumerate(lists) for i in items),
                          key=lambda t: (t[0]["at"] is None, t[0]["at"] or 0)):
        if not any(_same(item, n, kept, m) for kept, m in merged):
            merged.append((item, n))
    return [item for item, _ in merged]


def _same(a: dict, n: int, b: dict, m: int) -> bool:
    """Items `a` of part `n` and `b` of part `m` say the same. One line can hold two
    items (a recap); from two parts it is the overlap, said again."""
    similar = SequenceMatcher(None, a["text"].casefold(), b["text"].casefold()).ratio()
    return similar >= 0.8 or (a["at"] is not None and a["at"] == b["at"] and (n != m or similar >= 0.5))


# ---- notes.md -------------------------------------------------------------------

HEADINGS = {"decisions": "Decisions", "mine": "My promises", "theirs": "Their promises",
            "questions": "Open questions"}


def markdown(notes: dict, title: str) -> str:
    """notes.md, next to the session's transcript.md."""
    out = [f"# Notes: {title}", ""]
    if notes["summary"]:
        out += [notes["summary"], ""]
    for key, heading in HEADINGS.items():
        if notes[key]:
            out += [f"## {heading}", ""]
            for item in notes[key]:
                when = f"[{_clock(item['at'])}] " if item["at"] is not None else ""
                who = f"{item['who']}: " if item.get("who") else ""
                due = f" (due: {item['due']})" if item.get("due") else ""
                out.append(f"- {when}{who}{item['text']}{due}")
            out.append("")
    model = llm.MODEL.name if notes["model"] == llm.MODEL.id else notes["model"]  # notes made before the name was kept
    out.append(f"_{model}, {notes['created'].replace('T', ' ')}_")
    return "\n".join(out) + "\n"


def _clock(seconds: float) -> str:
    whole = int(seconds)
    return f"{whole // 60:02d}:{whole % 60:02d}"
