"use strict";

const TOKEN = new URLSearchParams(location.search).get("t") || "";
const $ = (sel) => document.querySelector(sel);
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));

const S = {
  view: "meeting",
  settings: {}, status: {}, devices: {}, models: [], languages: { speech: {}, target: {} },
  lines: [], partials: {}, draft: "", sessions: [], moreSessions: false, dictation: [], downloads: {},
  file: { lines: [], name: "", stage: "", progress: 0, running: false },
  providers: [], llmTest: null, platform: "", error: "", folder: "",
  harnesses: [], found: null, looking: false,  // agent CLIs (subtle/harness.py); which are installed, once looked
  suggestedTarget: null, gpu: null, legal: false,  // the welcome's suggestions; Settings › About
  welcome: { light: false, language: "", target: undefined, llm: "local", provider: "anthropic" },  // its answers until Start
};

async function api(name, args = {}) {
  const res = await fetch(`/api/${name}`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-Subtle-Token": TOKEN },
    body: JSON.stringify(args),
  });
  const body = await res.json();
  if (body.error) throw new Error(body.error);
  return body.ok;
}

function toast(text, bad = false) {
  const el = $("#toast");
  el.textContent = text;
  el.className = "toast" + (bad ? " bad" : "");
  el.hidden = false;
  clearTimeout(toast.t);
  toast.t = setTimeout(() => (el.hidden = true), bad ? 6000 : 2600);
}
const attempt = (fn) => async (...args) => { try { await fn(...args); } catch (e) { toast(e.message, true); } };

/* ---------------- rendering, batched per frame ---------------- */

const dirty = new Set();
function mark(...parts) {
  parts.forEach((p) => dirty.add(p));
  if (!mark.queued && !document.hidden) { mark.queued = true; requestAnimationFrame(flush); }
}
function flush() {
  mark.queued = false;
  if (document.hidden) return;
  const parts = [...dirty]; dirty.clear();
  for (const p of parts) RENDER[p]?.();
}
document.addEventListener("visibilitychange", () => {
  if (!document.hidden && dirty.size) mark();
});

const langName = (code) => S.languages.target[code] || S.languages.speech[code] || code;
const short = (code) => (code || "").split("-")[0].toUpperCase();
const when = (iso) => {  // a local ISO time: the time today, the day and time before
  const d = new Date(iso);
  return d.toLocaleString([], d.toDateString() === new Date().toDateString()
    ? { hour: "2-digit", minute: "2-digit" } : { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
};
const clock = (s) => { s = Math.max(0, Math.floor(s)); const h = Math.floor(s / 3600), m = Math.floor(s / 60) % 60;
  return (h ? h + ":" + String(m).padStart(2, "0") : m) + ":" + String(s % 60).padStart(2, "0"); };
const spk = (n) => (n === "me" ? "sme" : n ? `s${((n - 1) % 8) + 1}` : "s0");

function options(select, items, value) {
  select.innerHTML = items.map(([v, label]) => `<option value="${esc(v)}">${esc(label)}</option>`).join("");
  select.value = value ?? "";
}
const byName = (obj) => Object.entries(obj).sort((a, b) => a[1].localeCompare(b[1]));
// The languages speech can be in, the preferred ones first (Settings › Languages).
const speechLanguages = () => {
  const first = S.settings.preferred_languages;
  return [...first.map((c) => [c, S.languages.speech[c] || c]), ...byName(S.languages.speech).filter(([c]) => !first.includes(c))];
};
function speechModes(light, name) {
  const option = (id, label, about, active) => `<label class="choice ${active ? "selected" : ""}">
    <input type="radio" name="${name}" value="${id}" ${active ? "checked" : ""}>
    <div><b>${label}</b><div class="about">${about}</div></div></label>`;
  return `<div class="speech-modes" role="radiogroup" aria-label="Speech recognition">
    ${option("full", "High Quality", "Multilingual recognition · about 1.6 GB. Best with a GPU.", !light)}
    ${option("light", "Light", "TinyASR on CPU · 31–39 MB per language pack. May miss short phrases.", light)}</div>`;
}

function lightLanguage(id, value) {
  const langs = speechLanguages();
  const local = navigator.language.toLowerCase();
  const selected = value || langs.find(([v]) => v.toLowerCase() === local)?.[0]
    || langs.find(([v]) => v.split("-")[0] === local.split("-")[0])?.[0] || "en-US";
  return `<label class="field"><span>Spoken language</span><select id="${id}">${langs.map(([v, l]) =>
    `<option value="${esc(v)}" ${selected === v ? "selected" : ""}>${esc(l)}</option>`).join("")}</select></label>`;
}

const fileTargets = () => [["meeting", `Same as meetings (${langName(S.settings.target_language) || "off"})`],
  ["", "Off (transcribe only)"], ...byName(S.languages.target)];

/* A transcript kept in the DOM line by line: an update touches only what changed, so new
   words don't re-create (and re-animate) the whole list. Used by the meeting and file views.
   Clicking a line's text corrects it in place: Enter or clicking away saves, Esc cancels.
   Enter on an unchanged line without a translation asks for one again (api_edit_sentence). */
class Feed {
  constructor(el, emptyHTML = "") {  // emptyHTML: what an empty feed shows, inside .empty-state
    this.el = el; this.emptyHTML = emptyHTML; this.entries = new Map();
    this.live = Object.assign(document.createElement("div"), { className: "live", hidden: true });
    this.live.innerHTML = `<span></span><div class="tr draft" hidden></div>`;  // what is being said, its translation so far
    this.empty = null;
    this.session = null;  // where the lines are stored, for corrections; meeting and file lines carry their own
    this.lines = []; this.liveText = this.draftText = "";
    el.replaceChildren(this.live);
    el.onclick = (e) => this.click(e);  // not addEventListener: a Feed made anew on this element takes over
  }

  setEmpty(html) {  // what an empty feed shows, redrawn if it shows it now
    if (html === this.emptyHTML) return;
    this.emptyHTML = html;
    if (this.empty) this.empty.innerHTML = html;
  }

  sync(lines, live = "", draft = "") {
    this.lines = lines; this.liveText = live; this.draftText = draft;
    const ids = new Set(lines.map((l) => l.id));
    for (const [id, entry] of this.entries) if (!ids.has(id)) { entry.el.remove(); this.entries.delete(id); }
    let at = this.el.firstChild, group;  // `group`: the speaker of the block being built
    lines.forEach((ln, i) => {
      // A line with no speaker (yet) stays in the current block, marked as such: a header appears
      // only when the speaker changes.
      const head = i === 0 || (ln.speaker != null && ln.speaker !== group);
      if (ln.speaker != null || i === 0) group = ln.speaker ?? group;
      let entry = this.entries.get(ln.id);
      if (!entry) this.entries.set(ln.id, (entry = { el: document.createElement("div"), key: "" }));
      if (entry.el === at) at = at.nextSibling; else this.el.insertBefore(entry.el, at);
      this.draw(entry, ln, head, ln.speaker, ln.speaker == null && group != null);
    });
    const [said, translated] = this.live.children;
    if (said.textContent !== live) said.textContent = live;
    if (translated.textContent !== draft) translated.textContent = draft;
    translated.hidden = !draft;
    this.live.hidden = !live;
    const empty = !lines.length && !live && this.emptyHTML;
    if (empty && !this.empty) {
      this.empty = Object.assign(document.createElement("div"), { className: "empty-state", innerHTML: this.emptyHTML });
      this.el.append(this.empty);
    } else if (!empty && this.empty) { this.empty.remove(); this.empty = null; }
  }

  draw(entry, ln, head, speaker, unsure) {
    entry.line = ln;
    if (entry.editing) return;  // redrawing would drop the correction being typed; it catches up after
    const key = JSON.stringify([ln.text, ln.lang, ln.translation, ln.draft, ln.at, head, speaker, unsure, ln.proposal]);
    if (entry.key === key) return;
    entry.key = key;
    const cls = spk(speaker);
    entry.el.className = "entry";
    const who = head ? `<div class="who ${cls}"><i></i>${speaker === "me" ? "Me" : speaker ? "Speaker " + speaker : "Speaker ?"}<span class="t">${clock(ln.at || 0)}</span></div>` : "";
    const lang = ln.lang ? `<span class="lang">${esc(short(ln.lang))}</span>` : "";
    const text = `<span class="txt">${esc(ln.text)}</span>${unsure ? `<span class="unsure">Speaker ?</span>` : ""}`;
    const body = ln.translation === null ? `<div class="solo">${text}</div>`
      : `<div class="orig">${lang}${text}</div>` + (ln.translation
        ? `<div class="tr">${esc(ln.translation)}</div>` : ln.draft ? `<div class="tr draft">${esc(ln.draft)}</div>` : `<div class="tr pending">translating</div>`);
    const rule = ln.proposal;  // the correction rule the last edit suggests (api_edit_sentence)
    const propose = rule ? `<div class="propose"><span>Always replace <b>«${esc(rule.from)}»</b> → <b>«${esc(rule.to)}»</b></span>
      <button class="btn small" data-rule="add">Add</button><button class="x" data-rule="skip" title="Not now">×</button></div>` : "";
    entry.el.innerHTML = `${who}<div class="line ${cls}">${body}</div>${propose}`;
  }

  click(e) {
    const el = e.target.closest(".txt, [data-rule]");
    const entry = el && [...this.entries.values()].find((en) => en.el.contains(el));
    if (!entry || el.isContentEditable) return;
    const ln = entry.line, rule = ln.proposal;
    if (!el.dataset.rule) return this.edit(entry, el, e);
    delete ln.proposal;
    this.sync(this.lines, this.liveText, this.draftText);
    if (el.dataset.rule === "add") attempt(async () => {
      await api("add_rule", { rule });
      toast(`Added to Corrections: «${rule.from}» → «${rule.to}»`);
    })();
  }

  edit(entry, el, e) {
    const ln = entry.line, session = ln.session ?? this.session;
    if (!session) return;
    entry.editing = true;
    el.contentEditable = "plaintext-only";
    el.focus();
    const caret = document.caretRangeFromPoint?.(e.clientX, e.clientY);  // where it was clicked
    if (caret) getSelection().collapse(caret.startContainer, caret.startOffset);
    let cancel = false, enter = false;
    el.onkeydown = (k) => {
      if (k.key !== "Enter" && k.key !== "Escape") return;
      k.preventDefault();
      cancel = k.key === "Escape"; enter = k.key === "Enter";
      el.blur();
    };
    el.onblur = () => {
      el.onblur = el.onkeydown = null;
      entry.editing = false; entry.key = "";
      const text = el.textContent.replace(/\s+/g, " ").trim();
      if (!cancel && text && (text !== ln.text || (enter && ln.translation === null))) this.save(ln, session, text);
      else this.sync(this.lines, this.liveText, this.draftText);
    };
  }

  async save(ln, session, text) {
    const before = { text: ln.text, translation: ln.translation };
    Object.assign(ln, { text, translation: ln.translation === null ? null : "", draft: null });  // translated again
    this.sync(this.lines, this.liveText, this.draftText);
    try {
      const r = await api("edit_sentence", { session, sid: ln.id, text });
      Object.assign(ln, { text: r.text, translation: r.translation });
      if (text !== before.text) ln.proposal = r.rule || undefined;  // a retry keeps the rule its edit proposed
      if (r.error) toast(r.error, true);
    } catch (err) {
      Object.assign(ln, before);
      toast(err.message, true);
    }
    this.sync(this.lines, this.liveText, this.draftText);
  }
}

const meetingFeed = new Feed($("#feed"));
// The empty meeting: what Start does, what to try without a call, and the first download.
function meetingEmpty() {
  const st = S.status, s = S.settings;
  return `<div><svg class="big"><use href="#i-meeting"/></svg>
  <h2>Press Start when the call begins</h2>
  <p>Subtle listens to what plays in your headset and to your mic, shows live text, then a cleaner final version with speakers${s.target_language && st.translator !== "none" ? " and translation" : ""}.</p>
  <p class="try">No call right now? Play any video with speech, a talk or a podcast, and press Start.</p>
  ${s.hotkey_dictation && !S.shortcuts ? `<p class="try">Dictation: in any text field, hold <span class="kbd">${esc(prettyKey(s.hotkey_dictation))}</span> and speak.</p>` : ""}
  ${st.models === "loading" && st.loading ? `<p class="try dim">${esc(st.loading)}</p>` : ""}</div>`;
}
const fileFeed = new Feed($("#file-feed"));

const RENDER = {
  nav() {
    const shown = S.settings.welcome_done === false ? "welcome" : S.view;  // the first start's questions come first
    const view = shown === "session" ? "history" : shown;  // a session is opened from History
    document.querySelectorAll("#nav button").forEach((b) => b.classList.toggle("active", b.dataset.view === view));
    document.querySelectorAll(".view").forEach((v) => (v.hidden = v.id !== `view-${shown}`));
    $("#nav .rec-dot").hidden = !S.status.recording;
    if (shown === "settings" && S.found === null) lookForHarnesses();  // Settings › Language model lists them
  },

  status() {
    const st = S.status;
    updateTimer();
    const models = st.models === "ready" ? ["ok", `Models · ${st.backend || "CPU"}`]
      : st.models === "loading" ? ["busy", st.loading || "Loading models…"]
      : st.models === "idle" ? ["", "Models unloaded"] : ["bad", "Models: " + String(st.models).replace(/^error: /, "")];
    const llm = S.models.find((m) => m.role === "llm"), fetching = llm && S.downloads[llm.id];
    const tr = st.translator === "none" ? ["", "No language model"]
      : st.llm_api ? (st.translator === "ready" ? ["ok", `Translator · ${st.llm_api}`] : ["bad", "Translator offline"])
      : fetching != null ? ["busy", `Downloading ${llm.name}… ${Math.round(fetching * 100)}%`]
      : S.status.translator === "ready" ? (S.status.translator_cpu ? ["busy", "Translator on CPU, slower"] : ["ok", "Translator ready"])
      : S.status.translator === "loading" ? ["busy", "Translator loading…"]
      : S.status.translator === "idle" ? ["", "Translator unloaded"] : ["bad", "Translator offline"];
    const behind = st.behind && ["bad", "Recognition is behind"];
    $("#side-status").innerHTML = [models, behind, tr].filter(Boolean).map(([c, t]) => `<span class="chip ${c}">${esc(t)}</span>`).join("");
    const rec = $("#record");
    rec.classList.toggle("on", !!st.recording);
    rec.querySelector(".label").textContent = st.stopping ? "Stopping…" : st.recording ? "Stop" : "Start";
    rec.disabled = !!st.stopping || (!st.recording && st.models === "loading");
    // The speech language may change: it applies from the next phrase.
    ["#meeting-device", "#mic-device", "#target-language"].forEach((s) => ($(s).disabled = !!st.recording));
    const final = S.models.find((m) => m.id === S.settings.final_model);
    const features = [S.settings.live_summary && "Summary", S.settings.reply_enabled && "Replies"].filter(Boolean);
    const bits = st.behind ? [`<span class="err">Recognition is behind: live text returns once it catches up</span>`] : [];
    bits.push(`<button id="reply-settings" title="Meeting settings">${features.join(" + ") || "Summary and replies off"}</button>`);
    if (final) bits.push(`<span>Final pass: ${S.settings.light_mode ? "TinyASR" : esc(final.name)}</span>`);
    if (st.llm && S.settings.target_language) bits.push(`<span>Translator: ${esc(st.llm)}</span>`);
    if (S.folder) bits.push(`<span>Saved to ${esc(S.folder)}</span>`);
    if (S.error) bits.push(`<span class="err">${esc(S.error)}</span>`);
    $("#statusbar").innerHTML = bits.join("");
    mark("nav");
  },

  toolbar() {
    const d = S.devices, s = S.settings;
    const device = (l) => (l || "none").replace(/^(Speakers|Mic): /, "");
    options($("#meeting-device"), [["", `${device(d.default_meeting)} · default`], ...(d.meeting || []).map((l) => [l, device(l)])], s.meeting_device);
    options($("#mic-device"), [["", `${device(d.default_mic)} · default`], ["off", "Off"], ...(d.mics || []).map((l) => [l, device(l)])], s.mic_device);
    for (const id of ["#meeting-device", "#mic-device"]) $(id).title = $(id).selectedOptions[0]?.textContent || "";
    options($("#speech-language"), [["", "Auto-detect"], ...speechLanguages()], s.speech_language);
    options($("#target-language"), [["", "Off (transcribe only)"], ...byName(S.languages.target)], s.target_language);
    $("#pin").classList.toggle("on", !!s.on_top);
  },

  feed() {
    const el = $("#feed");
    const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
    meetingFeed.setEmpty(meetingEmpty());
    meetingFeed.sync(S.lines, Object.values(S.partials).filter(Boolean).join(" "), S.draft);
    if (atBottom) el.scrollTop = el.scrollHeight;  // stay pinned to the newest line
    $("#jump").hidden = atBottom;
  },

  models() {
    const final = S.settings.final_model;
    const light = S.settings.light_mode;
    const needsLanguage = !S.settings.preferred_languages.length && (!S.settings.speech_language || !S.settings.dictation_language);
    const mode = $("#speech-mode");
    if (!mode.contains(document.activeElement) || mode.dataset.active !== String(light)) {
      mode.dataset.active = String(light);
      mode.innerHTML = speechModes(light, "speech-mode") + (light
        ? `<div class="light-info"><span>Preferred languages · ${S.settings.preferred_languages.map((c) => esc(langName(c))).join(", ") || "none"}</span>
          <button class="btn small" id="light-languages">Manage languages</button></div>`
        : needsLanguage ? `<div id="light-setup" hidden>${lightLanguage("light-language")}
          <button class="btn primary" id="enable-light">Use Light</button></div>` : "");
    }
    $("#model-help").textContent = light
      ? "Packs download when you select a speech language. Calls and files also download speaker labels and voice detection on first use (110 MB)."
      : "Nemotron shows live text. The final model listens again before translation and saving. Grades are Handy’s for Russian and English.";
    const grade = (g) => `<span class="grade ${!g ? "none" : g.startsWith("A") ? "a" : g.startsWith("B") ? "b" : ""}">${g || "—"}</span>`;
    const speed = (n) => `<span class="speed">${[1, 2, 3, 4].map((i) => `<i class="${i <= n ? "on" : ""}"></i>`).join("")}</span>`;
    const size = (b) => (b >= 1e9 ? (b / 1e9).toFixed(1) + " GB" : Math.round(b / 1e6) + " MB");
    const tags = { "parakeet-ultra": "Recommended", "Qwen3-ASR-1.7B": "Most accurate" };
    const row = (m) => {
      const progress = S.downloads[m.id] ?? m.progress;
      let act;
      if (progress != null) act = `<span class="mini-bar"><i style="width:${Math.round(progress * 100)}%"></i></span>`;
      else if (!m.downloaded) act = `<button class="btn small" data-download="${esc(m.id)}"><svg><use href="#i-download"/></svg>Download</button>`;
      else if (m.role !== "final" || m.id === final) act = `<span class="dim">In use</span>`;
      else act = `<button class="btn small danger" data-delete="${esc(m.id)}"><svg><use href="#i-trash"/></svg>Delete</button>`;
      const pick = m.role === "final";
      return `<div class="model ${pick ? "pickable" : ""} ${m.id === final ? "selected" : ""}" data-model="${esc(m.id)}" ${pick ? `data-pick="${esc(m.id)}"` : ""}>
        <span class="${pick ? "radio" : ""}"></span>
        <div class="name"><b>${esc(m.name)}</b>${tags[m.id] ? `<span class="tag">${tags[m.id]}</span>` : ""}<div>${esc(m.about)}</div></div>
        ${grade(m.ru)}${grade(m.en)}${speed(m.speed)}<span class="size">${size(m.size)}</span><span class="act">${act}</span></div>`;
    };
    const head = `<div class="model head"><span></span><span></span><span style="justify-self:center">RU</span><span style="justify-self:center">EN</span><span style="justify-self:center">Speed</span><span class="size">Size</span><span></span></div>`;
    const speech = light ? `<div class="section">Light · speech packs</div>` + S.models.filter((m) => m.role === "light").map((m) => {
      const progress = S.downloads[m.id] ?? m.progress;
      const state = progress != null ? `<span class="mini-bar"><i style="width:${Math.round(progress * 100)}%"></i></span>`
        : m.downloaded ? "Ready" : '<button class="btn small" data-retry-packs>Retry</button>';
      return `<div class="row" data-model="${esc(m.id)}"><div class="what"><b>${esc(m.name)}</b></div><span class="size">${size(m.size)}</span><span class="dim">${state}</span></div>`;
    }).join("") :
      `${head}<div class="section">Live preview</div>${S.models.filter((m) => m.role === "live").map(row).join("")}` +
      `<div class="section">Final pass</div>${S.models.filter((m) => m.role === "final").map(row).join("")}`;
    $("#model-list").innerHTML = speech +
      `<div class="section">Language model${S.settings.llm_provider === "none" ? " · optional" : S.settings.llm_provider !== "local" ? " · running elsewhere" : ""}</div>` +
      S.models.filter((m) => m.role === "llm").map(row).join("");
  },

  history() {
    const list = $("#history-list");
    if (!S.sessions.length) { list.innerHTML = `<div class="empty">No recordings yet.</div>`; return; }
    list.innerHTML = S.sessions.map((s) => {
      const about = [s.title && started(s.name), s.kind === "file" ? "File" : "Meeting", `${s.minutes} min`].filter(Boolean).join(" · ");
      return `<div class="item link" data-session="${esc(s.name)}"><div class="when"><b>${esc(s.title || started(s.name))}</b><span>${esc(about)}</span>
        ${s.hidden ? `<span class="tag hidden-tag" title="Claude cannot see this recording">Hidden from Claude</span>` : ""}</div>
        <div class="text">${esc(s.preview || "—")}</div>
        <div class="acts"><button class="btn small" data-open="${esc(s.path)}" title="Open folder"><svg><use href="#i-folder"/></svg></button>
        <button class="btn small danger" data-remove="${esc(s.path)}" title="Delete"><svg><use href="#i-trash"/></svg></button></div></div>`;
    }).join("") + (S.moreSessions ? `<button class="btn" data-more>Show more</button>` : "");
  },

  dictation() {
    const s = S.settings, state = S.dictationState || "ready";
    const el = $("#dictation-state");
    el.className = "dictation-state" + (state === "listening" ? " listening" : state === "working" ? " working" : "");
    el.textContent = { ready: "Ready", listening: "Listening…", working: `${S.dictationStep || "Transcribing"}…` }[state] || state;
    $("#dictation-hotkey").textContent = S.shortcuts ? "Your shortcut" : prettyKey(s.hotkey_dictation);
    $("#dictation-mode-label").textContent = S.shortcuts ? "see Settings › Hotkeys; press to start, press again to finish" : s.dictation_mode === "toggle" ? "press to start, press again to type" : "hold while you speak";
    options($("#dictation-language"), [["", "Auto-detect"], ...speechLanguages()], s.dictation_language);
    $("#dictation-clear").hidden = !S.dictation.length;
    $("#dictation-list").innerHTML = S.dictation.length ? S.dictation.map((d, i) =>
      `<div class="item dictation-item"><div class="when"><b>${esc(when(d.at))}</b><span>${esc(short(d.lang) || "")}</span></div>
       <div class="text">${d.typed ? `<span style="color:var(--text)">${esc(d.typed)}</span>${d.typed !== d.heard ? `<br>${esc(d.heard)}` : ""}`
         : `<span class="untyped">Not typed</span> <span style="color:var(--text)">${esc(d.text)}</span>`}
       <div class="timings">${esc(d.summary)}</div></div>
       <button class="btn small" data-insert="${i}" title="Insert original words into the draft">Insert</button></div>`).join("")
      : `<div class="empty">Nothing dictated yet.</div>`;
  },

  fileOptions() {  // apart from files(): progress events must not rebuild (and close) an open dropdown
    const s = S.settings;
    options($("#file-language"), [["", "Auto-detect"], ...speechLanguages()], s.speech_language);
    options($("#file-target"), fileTargets(), s.file_target);
  },

  files() {
    const f = S.file;
    $("#file-job").hidden = !f.name;
    $("#file-name").textContent = f.name;
    $("#file-stage").textContent = f.stage;
    $("#file-bar").style.width = Math.round((f.progress || 0) * 100) + "%";
    $("#pick-file").disabled = f.running;
    $("#file-review").hidden = f.running || !f.lines.length;
  },

  fileLines() {  // apart from files(): a progress event must not go through every line again
    fileFeed.sync(S.file.lines);
  },

  settings() {
    const s = S.settings;
    const toggle = (key) => `<button class="toggle ${s[key] ? "on" : ""}" data-toggle="${key}"></button>`;
    const select = (key, items, label = "") => `<select data-set="${key}"${label ? ` aria-label="${label}"` : ""}>${items.map(([v, l]) => `<option value="${esc(v)}" ${String(s[key] ?? "") === String(v) ? "selected" : ""}>${esc(l)}</option>`).join("")}</select>`;
    const row = (title, about, control) => `<div class="row"><div class="what"><b>${title}</b><div>${about}</div></div>${control}</div>`;
    const terms = `<div class="terms">${(s.vocabulary || []).map((t, i) => `<span class="term">${esc(t)}<button data-unterm="${i}" title="Remove">×</button></span>`).join("")}
      <input type="text" id="term-input" placeholder="Add a term, Enter"></div>`;
    const corrections = `<div class="terms">${(s.replacements || []).map((r, i) => `<span class="term">${esc(r.from)}<span class="dim">→</span>${esc(r.to)}<button data-unrule="${i}" title="Remove">×</button></span>`).join("")}
      <span class="rule-add"><input type="text" id="rule-from" placeholder="Heard as"><span class="dim">→</span><input type="text" id="rule-to" placeholder="Write as">
      <button class="btn small" data-action="add-rule">Add</button></span></div>`;
    const spoken = s.preferred_languages;
    const preferred = `<div class="terms">${spoken.map((c) => `<span class="term">${esc(S.languages.speech[c] || c)}<button data-unspoken="${esc(c)}" title="Remove" aria-label="Remove ${esc(S.languages.speech[c] || c)}">×</button></span>`).join("")}
      <span class="term-add" title="Add a language"><svg><use href="#i-plus"/></svg><select id="add-spoken" aria-label="Add a language"><option value="" hidden></option>${
        speechLanguages().slice(spoken.length).map(([c, l]) => `<option value="${esc(c)}">${esc(l)}</option>`).join("")}</select></span></div>`;
    const info = (text) => `<span class="info" tabindex="0" role="note" aria-label="${esc(text)}" title="${esc(text)}"><svg><use href="#i-info"/></svg></span>`;
    const key = (k) => `<button class="btn hotkey" data-hotkey="${k}">${esc(prettyKey(s[k]))}</button>`;
    const translator = S.status.translator === "ready" ? `${esc(S.status.llm)} · ready${S.status.translator_cpu ? ` on the CPU (${esc(S.status.translator_cpu)}), slower` : ""}` : S.status.translator === "loading" ? "loading…"
      : S.status.translator === "idle" ? `${esc(S.status.llm)} · unloaded, starts when a meeting translates, a dictation is polished or notes are written` : esc(S.status.translator);
    $("#settings-page").innerHTML = `
      <h1>Settings</h1>
      <h2>Languages</h2><div class="group">
        <div class="row"><div class="what"><b>Preferred languages</b>${info(s.light_mode ? "Light downloads packs for Auto-detect. Keep at least one language selected when using Auto-detect." : "The languages you speak and hear. Auto-detect picks only among them, and they come first in the lists. None: any language.")}</div>${preferred}</div>
      </div>
      <h2>Translation</h2><div class="group">
        ${row("Meetings", "Show the translation under each line.", select("target_language", [["", "Off"], ...byName(S.languages.target)], "Meeting translation"))}
        ${row("While people speak", `Show a draft translation under the live text, before the line is finished. On by itself with Gemma on a graphics card.${s.llm_provider !== "local" && s.llm_provider !== "none" ? " With your provider it takes more requests: one every 3 seconds of speech at most." : ""}`,
          `<button class="toggle ${s.draft_translation ? "on" : ""}" data-toggle="draft_translation" role="switch" aria-label="Translate while people speak" aria-checked="${s.draft_translation}"></button>`)}
        ${row("Files", "Choose a separate translation language for recordings.", select("file_target", fileTargets(), "File translation"))}
        ${row("Write &amp; dictate", "Set the language, style and instructions for drafts and voice input.", '<button class="btn small" data-goto="dictation">Open editor</button>')}
      </div>
      <h2 id="replies-title">Meeting summary and replies</h2><div class="group">
        ${row("Live summary", "Keep a short recap in Meeting as the conversation changes, even when nobody asks a question. On by itself with Gemma on a graphics card; on the processor it slows everything else down.",
          `<button class="toggle ${s.live_summary ? "on" : ""}" data-toggle="live_summary" role="switch" aria-label="Live summary" aria-checked="${s.live_summary}"></button>`)}
        ${row("Suggest replies", "Get two answers or ways to continue after you speak. Review open questions in saved notes. Nothing is sent to participants.",
          `<button class="toggle ${s.reply_enabled ? "on" : ""}" data-toggle="reply_enabled" role="switch" aria-label="Suggest replies" aria-checked="${s.reply_enabled}"></button>`)}
        ${s.reply_enabled ? row("Reply in", "Choose the language you want to speak.", select("reply_language", byName(S.languages.target), "Reply in")) : ""}
        ${s.live_summary || s.reply_enabled ? row("Summary and translations", "Match the transcript language or choose another. When translation is off, matching uses Russian.",
            select("reply_translation", [["", "Match transcript"], ...byName(S.languages.target)], "Summary and translations")) : ""}
        ${s.llm_provider === "none" ? '<div class="row">Choose a language model below to use these features.</div>' : s.llm_provider !== "local" ? '<div class="row dim">These features send recent text to your provider. Extra charges may apply.</div>' : ""}
      </div>
      <h2>Language model</h2><div class="group">${llmRows(row, select, translator)}</div>
      <h2>Final pass</h2><div class="group">
        ${row("Vocabulary", "Names and terms the final model should prefer: products, services, people.", terms)}
        ${row("Corrections", "Phrases fixed in every final line and dictation, in any case. Click a line of a transcript to correct it and Subtle offers one.", corrections)}
        ${row("Final model", `${s.light_mode ? "TinyASR · Light" : esc(S.models.find((m) => m.id === s.final_model)?.name || "")} — change it under Models.`, `<button class="btn small" data-goto="models">Models</button>`)}
      </div>
      <h2>Hotkeys</h2><div class="group">
        ${S.shortcuts ? row("Dictation", "Your desktop (Wayland) lets no app hear keys meant for another: add a keyboard shortcut with this command in the system’s settings. Press it to start and again to finish.", `<code>${esc(`"${S.shortcuts}" --dictate`)}</code>`)
          + row("Start / stop a meeting", "The same, with this command.", `<code>${esc(`"${S.shortcuts}" --meeting`)}</code>`)
        : row("Start / stop a meeting", "Works while Subtle is in the background.", key("hotkey_meeting"))
          + row("Dictation", "Hold or toggle, see below.", key("hotkey_dictation"))
          + row("Dictation hotkey", "Hold it while you speak, or press once to start and once to finish.", select("dictation_mode", [["hold", "Hold"], ["toggle", "Toggle"]]))}
        ${row("Dictation indicator", "A small pill at the bottom of the screen while Subtle listens and types: you see it in any app.", toggle("dictation_overlay"))}
        ${S.platform !== "win32" ? "" : row("In full-screen apps", "Off: in a game, a full-screen video or a presentation the keys go to it, and Subtle does not react (Shift + Space stays walk and jump).", toggle("full_screen_hotkeys"))}
      </div>
      <h2>GPU memory</h2><div class="group">
        ${row("Unload models", "Models load when a meeting, a dictation or a file needs them (a dictation while you speak, a meeting while its audio is already recorded) and free the memory after this long unused.", select("unload_after_min", [[0, "Never"], [5, "After 5 minutes"], [15, "After 15 minutes"], [60, "After an hour"]]))}
      </div>
      <h2>App</h2><div class="group">
        ${row("Tray icon", "Closing the window keeps Subtle running in the tray.", toggle("tray"))}
        ${row("Start hidden", "Open straight to the tray.", toggle("start_hidden"))}
        ${row(startWith(), "Launch when you sign in.", toggle("autostart"))}
        ${row("Keep window on top", "Stay above the call window.", toggle("on_top"))}
      </div>
      ${S.update ? `<h2>Updates</h2><div class="group">
        ${row(`Version ${esc(S.update.current || "")}`, esc(updateText(S.update)),
          `<button class="btn small" data-action="check-updates" ${["checking", "downloading", "installing"].includes(S.update.state) ? "disabled" : ""}>Check now</button>`)}
      </div>` : ""}
      <h2>About</h2><div class="group">
        ${row("Feedback", "Opens an email to the developer in your mail app, with your version, system and graphics card filled in. Nothing is sent until you send it.", `<button class="btn small" data-action="feedback">Send feedback</button>`)}
        ${row("Source code", S.update?.current
            ? `The source of this version is on GitHub: github.com/appkin-dev/subtle, tag v${esc(S.update.current)}.`
            : "The source is on GitHub: github.com/appkin-dev/subtle.",
          `<button class="btn small" data-action="source">View source</button>`)}
        ${row("Licence", "Subtle is free software: you may use, share and change it under the GNU General Public License, version 3 or later (its text: gnu.org/licenses/gpl-3.0.html). It comes with no warranty. © 2026 Yauheni Padniuk. The open-source software and models it is built on have licences of their own.",
          S.legal ? `<span class="llm-field"><button class="btn small" data-legal="LICENSE.txt">GPL 3.0</button><button class="btn small" data-legal="THIRD-PARTY-NOTICES.txt">Third-party notices</button></span>` : "")}
      </div>
      <h2>History</h2><div class="group">
        ${row("Keep recordings", "Older recordings (meetings and files) beyond this are deleted after each new one.", select("keep_sessions", [[0, "All"], [5, "Last 5"], [10, "Last 10"], [20, "Last 20"], [50, "Last 50"]]))}
        ${row("Keep dictations", "The last 1,000 dictations, word for word and as typed, with their audio and timings, are kept on this computer; older ones are deleted. Claude’s access to meetings does not include them.", toggle("keep_dictations"))}
      </div>
      <h2>Claude</h2><div class="group">
        ${row("Let Claude read meetings", "Claude Desktop and Claude Code can list, search and read your meetings and their notes, read-only, through Subtle’s MCP server. Recordings hidden from Claude stay out.", toggle("claude_access"))}
        ${row("Claude Desktop", `Adds Subtle to ${S.claude?.desktop ? `<code>${esc(S.claude.desktop)}</code>` : "Claude Desktop’s config"}, keeping a backup of the old file. Restart Claude Desktop afterwards.`, `<button class="btn small" data-action="claude-desktop">Add to Claude Desktop</button>`)}
        ${(S.claude?.code || []).map(([where, cmd]) => row(`Claude Code${esc(where)}`, `Run once in a terminal:<code class="cmd">${esc(cmd)}</code>`, `<button class="btn small" data-copy="${esc(cmd)}"><svg><use href="#i-copy"/></svg>Copy</button>`)).join("")}
      </div>`;
  },
};

// Settings › Language model: Gemma on this computer, an API with the user's own key (subtle/cloud.py),
// or an agent CLI the user is signed in to (subtle/harness.py).
function llmRows(row, select, translator) {
  const s = S.settings, id = s.llm_provider || "local";
  const gemma = S.models.find((m) => m.role === "llm")?.name || "Gemma";
  const missing = (h) => S.found && !S.found[h.id] ? ", not found" : "";
  const runsOn = row("Runs on", "Translation, writing, polished dictation and meeting notes. Local processing keeps text on your computer. An API or signed-in command-line agent receives the text of each request and may charge for it or count it against your plan. Audio stays on your computer.",
    select("llm_provider", [["none", "Not chosen yet"], ["local", `This computer (${gemma}, ${GEMMA_SIZE})`],
      ...S.harnesses.map((h) => [h.id, `${h.name} · ${h.plan} plan${missing(h)}`]),
      ...S.providers.map((p) => [p.id, p.name.endsWith(" API") ? p.name : `${p.name} API`])]));
  if (id === "none") return runsOn + row("Status", "Off: meetings and files are not translated, dictation is typed as said and only when it needs no translating, and there are no notes.", "");
  if (id === "local") return runsOn + row("Status", translator, `<button class="btn small" data-action="retry-translator"><svg><use href="#i-refresh"/></svg>Retry</button>`);
  const t = S.llmTest;
  const tested = (what) => t === "testing" ? "Testing…"
    : t?.error ? `<span class="err">${esc(t.error)}</span>`
    : t ? `It works: “${esc(t.reply)}” in ${t.seconds} s.${t.models.length && !h ? ` ${t.models.length} models to choose from.` : ""}`
    : S.status.translator !== "ready" ? `<span class="err">${esc(S.status.translator)}</span>`
    : what;
  const test = (what) => row("Test", tested(what), `<button class="btn small" data-action="llm-test" ${t === "testing" ? "disabled" : ""}>Test</button>`);
  const h = S.harnesses.find((x) => x.id === id);
  if (h) {
    const f = S.found?.[id], model = s.llm_models?.[id] || h.model;
    const there = S.looking ? `Looking for ${esc(h.name)}…`
      : !S.found ? ""
      : !f ? `Not found on this computer${S.platform === "win32" ? " or in WSL" : ""}. Install ${esc(h.name)}, sign in, then Look again.`
      : `${f.where === "WSL" ? "In WSL" : "On this computer"}: <code>${esc(f.path)}</code>, ${esc(f.version)}. `
        + (f.signed_in ? `Signed in. ` : `<span class="err">Not signed in: run <code>${esc(h.sign_in)}</code> in a terminal${f.where === "WSL" ? " in WSL" : ""}.</span> `)
        + `Subtle runs it as installed, headless, a new process for each request, in an empty folder; ${h.id === "claude-code" ? "the next one is started ahead, to answer sooner; " : ""}the text goes to ${esc(h.company)} and counts against your ${esc(h.plan)} plan’s limits.`;
    return runsOn
      + row("Found", there, `<button class="btn small" data-action="harness-look" ${S.looking ? "disabled" : ""}><svg><use href="#i-refresh"/></svg>Look again</button>`)
      + row("Model", h.model ? `<code>${esc(h.model)}</code> by default: the quickest, and the lightest on your plan. ${h.models.filter((m) => m !== h.model).map((m) => `<code>${esc(m)}</code>`).join(", ")} write better notes, slower.` : `Empty: ${esc(h.name)}’s own default. Any model your plan has.`,
        `<span class="llm-field"><input type="text" id="llm-model" list="llm-models" value="${esc(model)}" placeholder="${esc(h.name)}’s default" spellcheck="false"></span>
         <datalist id="llm-models">${h.models.map((m) => `<option value="${esc(m)}">`).join("")}</datalist>`)
      + test("Translates one sentence through it, timed: a line of a meeting takes about as long.");
  }
  const p = S.providers.find((x) => x.id === id) || { name: id, url: "", model: "" };
  const saved = id in (s.llm_keys || {}), hint = s.llm_keys?.[id], model = s.llm_models?.[id] || (p.quick ? "" : p.model);
  const where = `It is kept in <code>api_keys.json</code> in Subtle’s data folder and sent only to ${p.url ? esc(p.name) : "that server"}.`;
  return runsOn
    + (p.url ? "" : row("Address", "The API’s base URL, the part before <code>/chat/completions</code>: <code>http://localhost:11434/v1</code> for Ollama.",
      `<span class="llm-field"><input type="text" id="llm-url" value="${esc(s.llm_url)}" placeholder="https://…/v1" spellcheck="false"></span>`))
    + row("API key", saved ? `Saved${hint ? `, ends in ${esc(hint)}` : ""}. ${where}` : `${p.url ? `Paste your ${esc(p.name)} key.` : "Paste the server’s key, if it needs one."} ${where}`,
      `<span class="llm-field"><input type="password" id="llm-key" placeholder="${saved ? "Replace the key" : "Paste the key"}" autocomplete="off" spellcheck="false">${saved ? `<button class="btn small danger" data-action="llm-forget">Remove</button>` : ""}</span>`)
    + row("Model", p.quick ? `By default <code>${esc(p.quick)}</code> for sentences and dictations, so that they come soon, and <code>${esc(p.model)}</code> for notes. A model you choose here does both.`
      : p.model ? `${esc(p.name)}’s default is <code>${esc(p.model)}</code>. A smaller model translates sooner.` : "Test lists the models your key can use.",
      `<span class="llm-field"><input type="text" id="llm-model" list="llm-models" value="${esc(model)}" placeholder="${p.quick ? "Both by default" : "Model name"}" spellcheck="false"></span>
       <datalist id="llm-models">${(t?.models || []).map((m) => `<option value="${esc(m)}">`).join("")}</datalist>`)
    + test("Lists the models your key can use and translates one sentence, timed.");
}

// The installed app's updater (app/src/update.rs), as its shell reports it.
function updateText(u) {
  return {
    off: `Updates are off: ${u.message}`,
    checking: "Checking for a new version…",
    current: "Up to date",
    downloading: `Downloading ${u.version}… ${u.progress || 0}%`,
    ready: `${u.version} is downloaded: it installs when no meeting, dictation or file is running`,
    installing: `Installing ${u.version}…`,
    error: `Could not update: ${u.message}`,
  }[u.state] || "";
}

/* ---------------- hotkeys ---------------- */

const startWith = () => S.platform === "win32" ? "Start with Windows" : "Start with the computer";
function prettyKey(k) {
  return (k || "").split("+").map((p) => p.replace(/[<>]/g, "")).filter(Boolean)
    .map((p) => p.length === 1 ? p.toUpperCase() : p[0].toUpperCase() + p.slice(1)).join(" + ");
}
let capturing = null;  // the hotkey button listening for keys
function recordHotkey(button) {
  if (capturing) capturing(null);
  const setting = button.dataset.hotkey;
  button.classList.add("listening");
  button.textContent = "Press keys…";
  api("hotkeys_pause", { paused: true }).catch(() => {});
  const onKey = (e) => {
    e.preventDefault();
    if (e.key === "Escape") return done(null);
    if (["Control", "Alt", "Shift", "Meta"].includes(e.key)) return;
    const mods = [e.ctrlKey && "<ctrl>", e.altKey && "<alt>", e.shiftKey && "<shift>", e.metaKey && "<cmd>"].filter(Boolean);
    const code = e.code;
    let key = code.startsWith("Key") ? code.slice(3).toLowerCase() : code.startsWith("Digit") ? code.slice(5)
      : /^F\d+$/.test(code) ? `<${code.toLowerCase()}>` : code === "Space" ? "<space>" : null;
    if (!key || !mods.length) { toast("Use a modifier (Ctrl, Alt, Shift) plus a key"); return; }
    done([...mods, key].join("+"));
  };
  const onAway = (e) => { if (e.target !== button) done(null); };
  const done = attempt(async (value) => {
    if (capturing !== done) return;
    capturing = null;
    window.removeEventListener("keydown", onKey, true);
    window.removeEventListener("mousedown", onAway, true);
    window.removeEventListener("blur", onBlur);
    button.classList.remove("listening");
    try {
      if (value) await api("settings", { changes: { [setting]: value } });
      else mark("settings");
    } finally {
      await api("hotkeys_pause", { paused: false });
    }
  });
  const onBlur = () => done(null);
  capturing = done;
  window.addEventListener("keydown", onKey, true);
  window.addEventListener("mousedown", onAway, true);
  window.addEventListener("blur", onBlur);
}

/* ---------------- events from the app ---------------- */

const ON = {
  status(e) {
    S.status = { ...e }; delete S.status.type; mark("status", "feed", "notice", "welcomeProgress");
    // The page shows the language model's state too: redrawn unless a field on it is in use.
    if (S.view === "settings" && !capturing && !document.activeElement?.matches("#settings-page input, #settings-page select")) mark("settings");
  },
  devices(e) { S.devices = e; mark("toolbar"); },
  settings(e) { delete e.type; S.settings = e; mark("toolbar", "settings", "models", "dictation", "writing", "fileOptions", "status", "feed", "notice", "nav", "welcome"); },
  models(e) { S.models = e.models; mark("models", "status"); },
  download(e) {
    if (e.progress == null) delete S.downloads[e.id]; else S.downloads[e.id] = e.progress;
    if (e.error) toast(`Download failed: ${e.error}`, true);
    const bar = e.progress != null && $(`#model-list [data-model="${CSS.escape(e.id)}"] .mini-bar i`);
    if (bar) bar.style.width = `${Math.round(e.progress * 100)}%`; else mark("models");
    mark("status");
  },
  session(e) {
    if (e.started) { S.folder = ""; S.error = ""; } else S.folder = e.folder;
    S.lastMeeting = e.started ? null : e.id;  // its notes card
    S.lastRecap = e.started ? "" : e.recap;
    S.partials = {}; S.draft = "";
    mark("status", "feed", "meetingNotes");
  },
  sessions() { listSessions(); },
  partial(e) { S.partials[e.stretch] = e.text; mark("feed"); },
  final(e) { delete S.partials[e.stretch]; mark("feed"); },
  draft(e) { S.draft = e.text; mark("feed"); },
  sentence(e) {
    delete e.type;
    if (S.lines.some((l) => l.id === e.id)) return;  // already in the state snapshot
    S.lines.push(e); if (S.lines.length > 400) S.lines.shift(); mark("feed");
  },
  translation(e) {
    const [ln, part] = lineOf(e.id);
    if (ln) ln.translation = e.text;
    if (e.error) S.error = "Translation failed: " + e.error;
    mark(part, "status");
  },
  speaker(e) {
    const [ln, part] = lineOf(e.id);
    if (ln) ln.speaker = e.speaker;
    mark(part);
  },
  edited(e) {  // a corrected line (Feed.save), wherever else it is shown
    for (const ln of [...S.lines, ...S.file.lines]) {
      if (ln.session === e.session && ln.id === e.id) Object.assign(ln, { text: e.text, translation: e.translation });
    }
    const open = S.session?.id === e.session && S.session.lines.find((l) => l.id === e.id);  // the session view's
    if (open) Object.assign(open, { text: e.text, translation: e.translation });
    mark("feed", "fileLines", "session");
  },
  error(e) { S.error = e.message; toast(e.message, true); mark("status"); },
  call_over(e) { if (e.stopped) toast("Recording stopped: nobody else was heard for a while"); },
  update(e) { S.update = e; mark("settings"); },
  dictation(e) {
    if (e.state === "listening" && S.view === "dictation"
        && document.hasFocus() && document.activeElement === $("#dictation-try")) {
      api("dictate_to_draft", { capture_id: e.capture_id }).catch(err => toast(err.message, true));
    }
    S.dictationState = e.state;
    if (e.state !== "working") S.dictationStep = null; else if (e.step) S.dictationStep = e.step;
    if (e.draft) insertDraft(e.draft.text);
    if (e.result || e.draft) { S.dictation.unshift(e.result || e.draft); S.dictation.length = Math.min(S.dictation.length, 50); }
    if (e.error) toast(e.error, true);
    if (e.wait) toast(e.wait);
    mark("dictation", "notice");
  },
  file(e) {
    if (e.started) { S.file = { lines: [], name: e.name, stage: "Starting…", progress: 0, running: true }; mark("fileLines"); }
    if (e.stage) S.file.stage = e.stage;
    if (e.progress != null) S.file.progress = e.progress;
    if (e.line) { S.file.lines.push(e.line); mark("fileLines"); }
    if (e.done) { S.file.running = false; S.file.stage = e.error ? "Failed: " + e.error : "Done — saved to History"; }
    mark("files");
  },
};

/** A line on show, of the meeting or of the file, and the part that draws it. */
function lineOf(id) {
  const meeting = S.lines.find((l) => l.id === id);
  if (meeting) return [meeting, "feed"];
  const file = S.file.lines.find((l) => l.id === id);
  return file ? [file, "fileLines"] : [null, null];
}

// Events that arrive while the state snapshot loads are held, then replayed on top of it.
let held = null;
function connect() {
  const es = new EventSource(`/events?t=${encodeURIComponent(TOKEN)}`);
  es.onmessage = (m) => { const e = JSON.parse(m.data); if (held) held.push(e); else ON[e.type]?.(e); };
  es.onopen = () => { held = []; load().catch((err) => toast(err.message, true)).finally(() => {
    const replay = held; held = null; replay.forEach((e) => ON[e.type]?.(e)); }); };
  es.onerror = () => { es.close(); setTimeout(connect, 1500); };
}

async function load() {
  const st = await api("state");
  S.reply = st.reply;
  mark("replies");
  Object.assign(S, {
    settings: st.settings, status: st.status, devices: st.devices, models: st.models, languages: st.languages,
    lines: st.lines, partials: st.partials, draft: st.draft, dictation: st.dictations, update: st.update, providers: st.llm_providers, harnesses: st.harnesses, platform: st.platform, shortcuts: st.shortcuts, claude: st.claude,
    suggestedTarget: st.suggested_target, gpu: st.gpu, legal: st.legal,
  });
  mark("nav", "status", "toolbar", "feed", "models", "dictation", "writing", "fileOptions", "files", "fileLines", "settings", "notice", "welcome");
  if (S.sessions.length > st.sessions.sessions.length) listSessions();  // connected again: more were shown
  else gotSessions(st.sessions);
  if (S.settings.welcome_done === false) lookForHarnesses();  // the welcome offers those it finds
}

// History comes in pages. After a change it is asked for again as far down as it was shown,
// so that hiding or deleting a recording leaves you where you were. One request at a time:
// each starts from what the one before it brought.
const SESSIONS_PAGE = 200;  // as the state's (controller.rs)
let listing = Promise.resolve();
function listSessions(more = false) {
  listing = listing.then(attempt(async () => {
    const last = more && S.sessions.at(-1);
    if (last) gotSessions(await api("sessions", { before: [last.started, last.name] }), S.sessions);
    else gotSessions(await api("sessions", { limit: Math.max(S.sessions.length, SESSIONS_PAGE) }));
  }));
}
function gotSessions(page, above = []) {
  S.sessions = [...above, ...page.sessions]; S.moreSessions = page.more;
  mark("history");
}

// Which agent CLIs are installed: asked once (in WSL it may start WSL, seconds), again on "Look again".
async function lookForHarnesses(again = false) {
  if (S.looking) return;
  S.looking = true; mark("settings");
  try { S.found = await api("harnesses", { again }); } catch (err) { toast(err.message, true); S.found = S.found || {}; }
  S.looking = false; mark("settings", "welcomeFound");
}

/* ---------------- user actions ---------------- */

const set = attempt(async (key, value) => {
  try { return await api("settings", { changes: { [key]: value } }); }
  catch (error) {
    mark("toolbar", "dictation", "fileOptions", "settings");
    throw error;
  }
});
const nullable = (v) => (v === "" ? null : v);

$("#nav").addEventListener("click", (e) => {
  const b = e.target.closest("button[data-view]");
  if (!b) return;
  S.view = b.dataset.view; mark("nav");
  if (S.view === "dictation") requestAnimationFrame(() => $("#dictation-try").focus());
  if (S.view === "history") listSessions();
  if (S.view === "meeting") refreshDevices();
});
$("#record").addEventListener("click", attempt(async () => {
  if (S.status.recording) { S.status.stopping = true; mark("status"); await api("stop"); }
  else { S.error = ""; await api("start"); }
}));
// A headset may connect while Subtle runs: list devices again when you come back to it.
const refreshDevices = attempt(async () => {
  if (S.status.recording || document.activeElement?.tagName === "SELECT") return;
  S.devices = await api("devices"); mark("toolbar");
});
window.addEventListener("focus", refreshDevices);
$("#meeting-device").addEventListener("change", (e) => set("meeting_device", nullable(e.target.value)));
$("#mic-device").addEventListener("change", (e) => set("mic_device", nullable(e.target.value)));
$("#speech-language").addEventListener("change", (e) => {
  set("speech_language", nullable(e.target.value));
  if (S.status.recording) toast("Applies from the next phrase");
});
$("#target-language").addEventListener("change", (e) => set("target_language", nullable(e.target.value)));
$("#pin").addEventListener("click", () => set("on_top", !S.settings.on_top));
$("#feed").addEventListener("scroll", () => {
  const f = $("#feed");
  $("#jump").hidden = f.scrollHeight - f.scrollTop - f.clientHeight < 80;
});
$("#jump").addEventListener("click", () => { const f = $("#feed"); f.scrollTo({ top: f.scrollHeight, behavior: "smooth" }); });

$("#dictation-language").addEventListener("change", (e) => set("dictation_language", nullable(e.target.value)));

$("#file-language").addEventListener("change", (e) => set("speech_language", nullable(e.target.value)));
$("#file-target").addEventListener("change", (e) => set("file_target", nullable(e.target.value)));
$("#file-review").addEventListener("click", () => openSession(S.file.lines[0].session));
// In the installed app the shell's file picker; with run.cmd pywebview's, through the core.
const FILE_TYPES = ["mp4", "m4a", "mp3", "wav", "webm", "mkv", "mov", "ogg", "opus", "flac", "aac"];
$("#pick-file").addEventListener("click", attempt(async () => {
  const dialog = window.__TAURI__?.dialog;
  const path = dialog ? await dialog.open({ filters: [{ name: "Audio and video", extensions: FILE_TYPES }] })
    : await api("pick_file");
  if (path) await api("transcribe_file", { path });
}));

$("#open-sessions").addEventListener("click", attempt(() => api("open_sessions")));
$("#dictation-clear").addEventListener("click", attempt(async (e) => {
  const b = e.currentTarget;
  if (!b.dataset.sure) { b.dataset.sure = "1"; b.textContent = "Clear all?"; setTimeout(() => { delete b.dataset.sure; b.textContent = "Clear history"; }, 3000); return; }
  S.dictation = await api("clear_dictations"); mark("dictation");
}));
$("#history-list").addEventListener("click", attempt(async (e) => {
  const open = e.target.closest("[data-open]"), remove = e.target.closest("[data-remove]");
  const item = e.target.closest("[data-session]");
  if (item && !open && !remove) openSession(item.dataset.session);
  if (e.target.closest("[data-more]")) listSessions(true);
  if (open) await api("open", { path: open.dataset.open });
  if (remove) {
    if (remove.dataset.sure) await api("delete_session", { path: remove.dataset.remove });
    else { remove.dataset.sure = "1"; remove.innerHTML = "Delete?"; setTimeout(() => mark("history"), 3000); }
  }
}));

const changeMode = attempt(async (light, locale) => {
  const changes = { light_mode: light };
  if (locale) changes.preferred_languages = [locale];
  try {
    await api("settings", { changes });
  } finally {
    delete $("#speech-mode").dataset.active;
    mark("models");
  }
});
$("#speech-mode").addEventListener("change", (e) => {
  if (e.target.name !== "speech-mode") return;
  const light = e.target.value === "light", setup = $("#light-setup");
  if (setup) {
    setup.hidden = !light;
    for (const input of document.querySelectorAll('[name="speech-mode"]')) input.closest("label").classList.toggle("selected", input.checked);
    if (light) return;
  }
  if (light !== S.settings.light_mode) changeMode(light);
});
$("#speech-mode").addEventListener("click", (e) => {
  if (e.target.closest("#enable-light")) changeMode(true, $("#light-language").value);
  if (e.target.closest("#light-languages")) {
    $('#nav [data-view="settings"]').click();
    requestAnimationFrame(() => { $("#add-spoken")?.scrollIntoView({block: "center"}); $("#add-spoken")?.focus(); });
  }
});

$("#model-list").addEventListener("click", attempt(async (e) => {
  if (e.target.closest("[data-retry-packs]")) return api("retry_packs");
  const dl = e.target.closest("[data-download]"), del = e.target.closest("[data-delete]"), pick = e.target.closest("[data-pick]");
  if (dl) { S.downloads[dl.dataset.download] = 0; mark("models"); return api("download", { model_id: dl.dataset.download }); }
  if (del) return api("delete_model", { model_id: del.dataset.delete });
  if (pick) {
    const m = S.models.find((x) => x.id === pick.dataset.pick);
    if (!m.downloaded) { toast(`Download ${m.name} first`); return; }
    if (S.status.recording) { toast("Applies to the next meeting"); }
    await api("settings", { changes: { final_model: m.id } });
  }
}));

$("#settings-page").addEventListener("click", attempt(async (e) => {
  const t = e.target.closest("[data-toggle]"), un = e.target.closest("[data-unterm]"), hk = e.target.closest("[data-hotkey]");
  const go = e.target.closest("[data-goto]"), act = e.target.closest("[data-action]");
  if (t) await api("settings", { changes: { [t.dataset.toggle]: !S.settings[t.dataset.toggle] } });
  if (un) { const v = [...S.settings.vocabulary]; v.splice(+un.dataset.unterm, 1); await api("settings", { changes: { vocabulary: v } }); }
  if (hk) recordHotkey(hk);
  if (go) $(`#nav [data-view="${go.dataset.goto}"]`).click();
  if (act?.dataset.action === "retry-translator") await api("retry_translator");
  if (act?.dataset.action === "llm-forget") await api("llm_key", { provider: S.settings.llm_provider, key: null });
  if (act?.dataset.action === "harness-look") { S.llmTest = null; await lookForHarnesses(true); }
  if (act?.dataset.action === "llm-test") {
    S.llmTest = "testing"; mark("settings");
    try {
      await llmSaving;  // a key pasted just before: clicking Test saved it on the way
      S.llmTest = await api("llm_test");
    } catch (err) { S.llmTest = { error: err.message, models: [] }; }
    mark("settings");
  }
  if (act?.dataset.action === "check-updates") await api("check_updates");
  if (act?.dataset.action === "feedback") {
    await api("feedback");  // the core opens the mail app
  }
  if (act?.dataset.action === "source") await api("source");  // the core opens the browser
  const legal = e.target.closest("[data-legal]");
  if (legal) await api("open_legal", { name: legal.dataset.legal });
}));
// Settings › Language model. A field saves when it loses focus, which a click on Test does
// first: Test waits for that save (llmSaving) instead of trying the old key.
let llmSaving = Promise.resolve();
$("#settings-page").addEventListener("change", (e) => {
  const id = S.settings.llm_provider, value = e.target.value.trim(), field = e.target.id;
  if (!["llm-key", "llm-model", "llm-url"].includes(field) && e.target.dataset.set !== "llm_provider") return;
  S.llmTest = null;  // a result for what was there before
  const save = field === "llm-key" ? (value ? api("llm_key", { provider: id, key: value }) : null)
    : field === "llm-model" ? api("settings", { changes: { llm_models: { ...S.settings.llm_models, [id]: value } } })
    : field === "llm-url" ? api("settings", { changes: { llm_url: value } }) : null;
  if (save) llmSaving = Promise.all([llmSaving, save.catch((err) => toast(err.message, true))]);
});
$("#settings-page").addEventListener("change", (e) => {
  const key = e.target.dataset.set;
  if (!key) return;
  const raw = e.target.value;
  set(key, ["unload_after_min", "keep_sessions"].includes(key) ? Number(raw) : nullable(raw));
});
$("#settings-page").addEventListener("keydown", attempt(async (e) => {
  if (e.target.id !== "term-input" || e.key !== "Enter") return;
  const term = e.target.value.trim();
  if (term && !S.settings.vocabulary.includes(term)) await api("settings", { changes: { vocabulary: [...S.settings.vocabulary, term] } });
}));

/* Settings › Languages */
$("#settings-page").addEventListener("change", (e) => {
  if (e.target.id === "add-spoken") set("preferred_languages", [...S.settings.preferred_languages, e.target.value]);
});
$("#settings-page").addEventListener("click", (e) => {
  const un = e.target.closest("[data-unspoken]");
  if (un) set("preferred_languages", S.settings.preferred_languages.filter((c) => c !== un.dataset.unspoken));
});

/* Settings › Corrections */
const addRule = attempt(async () => {
  const from = $("#rule-from").value.trim(), to = $("#rule-to").value.trim();
  if (!from) return $("#rule-from").focus();
  if (!to) return $("#rule-to").focus();
  await api("add_rule", { rule: { from, to } });
});
$("#settings-page").addEventListener("click", attempt(async (e) => {
  const un = e.target.closest("[data-unrule]");
  if (un) await api("settings", { changes: { replacements: S.settings.replacements.filter((_, i) => i !== +un.dataset.unrule) } });
  if (e.target.closest('[data-action="add-rule"]')) await addRule();
}));
$("#settings-page").addEventListener("keydown", (e) => {
  if ((e.target.id === "rule-from" || e.target.id === "rule-to") && e.key === "Enter") addRule();
});

let timerTick;
function updateTimer() {
  clearTimeout(timerTick);
  if (document.hidden) return;
  const active = S.status.recording && S.status.started;
  $("#timer").textContent = active ? clock(Date.now() / 1000 - S.status.started) : "";
  if (active) timerTick = setTimeout(updateTimer, 1000);
}
document.addEventListener("visibilitychange", updateTimer);

/* ---------------- history search, the session view, after-call notes, Claude ---------------- */

Object.assign(S, {
  search: { query: "", hits: null },
  session: null,      // the session view's session: its row, notes and Feed lines (api_session)
  notes: {},          // session id -> { state: working | ready | error, notes, error }, from notes events
  lastMeeting: null,  // the meeting that just ended, for the Meeting view's notes card
});
const SESSION_EMPTY = `<p>Nothing was transcribed.</p>`;
let sessionFeed = null;  // made per session: sentence ids repeat across sessions

function started(id, long = false) {  // a session id is when it started: 2026-12-02_18-29-19[_file]
  const [date, time] = id.split("_");
  const when = new Date(`${date}T${(time || "").replace(/-/g, ":")}`);
  return isNaN(when) ? id : when.toLocaleString(undefined, long
    ? { weekday: "short", day: "numeric", month: "long", year: "numeric", hour: "2-digit", minute: "2-digit" }
    : { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
}
const speakerName = (n) => n == null || n === "" ? "" : n === "me" ? "Me" : /^\d+$/.test(n) ? `Speaker ${n}` : String(n);
const duration = (s) => (s < 60 ? `${Math.round(s)} s` : `${Math.round(s / 60)} min`);
const marked = (snippet) => esc(snippet).replace(/\x02/g, "<mark>").replace(/\x03/g, "</mark>");

RENDER.search = () => {
  const { query, hits } = S.search, box = $("#search-results");
  box.hidden = !query;
  $("#history-list").hidden = !!query;
  if (!query || !hits) return;
  box.innerHTML = hits.length ? hits.map((h) => `<button class="item link hit" data-session="${esc(h.session)}" data-sid="${h.sid}">
      <div class="when"><b>${esc(h.title || started(h.session))}</b><span>${clock(h.start_s)}${h.speaker ? " · " + esc(speakerName(h.speaker)) : ""}</span></div>
      <div class="text">${marked(h.snippet)}</div></button>`).join("")
    : `<div class="empty">Nothing found for “${esc(query)}”.</div>`;
};

const runSearch = attempt(async () => {
  const query = $("#history-search").value.trim();
  if (!query) { S.search = { query: "", hits: null }; mark("search"); return; }
  const hits = await api("search", { query });
  if ($("#history-search").value.trim() === query) { S.search = { query, hits }; mark("search"); }  // not overtaken
});
$("#history-search").addEventListener("input", () => { clearTimeout(runSearch.t); runSearch.t = setTimeout(runSearch, 150); });
$("#search-results").addEventListener("click", (e) => {
  const hit = e.target.closest("[data-session]");
  if (hit) openSession(hit.dataset.session, Number(hit.dataset.sid));
});

/* The session view: header, notes on top, then the transcript in a Feed of its own. */
const openSession = attempt(async (id, sid = null) => {
  const s = await api("session", { session: id });
  if (sessionFeed?.session !== id) {
    sessionFeed = new Feed($("#session-feed"), SESSION_EMPTY);
    sessionFeed.session = id;
    $("#session-page").scrollTop = 0;
  }
  S.session = s; S.view = "session";
  mark("nav", "session");
  if (sid != null) requestAnimationFrame(() => focusLine(sid));  // after the frame that draws it
});

function focusLine(id) {
  const entry = sessionFeed.entries.get(id);
  if (!entry) return;
  land(entry.el);
  entry.el.classList.remove("flash");
  void entry.el.offsetWidth;  // restart the highlight
  entry.el.classList.add("flash");
}
// Lines not shown yet count with a guessed height (style.css), and those around `el` get their own
// only once they are on the screen, in WebKit a frame or two later: go there again for a few frames.
// A smooth scroll would stop beside the line.
function land(el, frames = 12) {
  el.scrollIntoView({ block: "center" });
  if (frames) requestAnimationFrame(() => land(el, frames - 1));
}
function seek(at) {  // the last sentence that started by `at`
  const lines = S.session?.lines || [];
  const line = lines.findLast((l) => l.at <= at + 0.5) || lines[0];
  if (line) focusLine(line.id);
}

RENDER.session = () => {
  const s = S.session;
  if (!s) return;
  $("#session-title").textContent = s.title || started(s.id, true);
  const source = s.source ? " · " + s.source.split(/[\\/]/).pop() : "";
  $("#session-meta").textContent = [s.title && started(s.id, true), (s.kind === "file" ? "File" + source : "Meeting"),
    duration(s.duration_s || 0)].filter(Boolean).join(" · ");
  $("#session-hidden").classList.toggle("on", !!s.hidden);
  sessionFeed.sync(s.lines);
  RENDER.sessionNotes();
};

RENDER.sessionNotes = () => {
  if (S.session) $("#session-notes").innerHTML = notesCard(S.session.id, S.session.notes);
};

function notesState(id, saved) {
  const st = S.notes[id] || {};
  const notes = st.notes || saved || null;
  return { state: st.state || (notes ? "ready" : "none"), notes, error: st.error };
}

function notesCard(id, saved) {
  const { state, notes, error } = notesState(id, saved);
  const at = (t) => (typeof t === "number" ? `<button class="at" data-at="${t}" title="Show in the transcript">${clock(t)}</button>` : `<span class="at none"></span>`);
  const section = (title, items, who = false) => (items?.length ? `<div class="notes-sec"><h3>${title}</h3><ul>${items.map((n) =>
    `<li>${at(n.at)}<span>${who && n.who ? `<b class="${/^\d+$/.test(n.who) ? spk(Number(n.who)) : "s0"}">${esc(speakerName(n.who))}</b> ` : ""}${esc(n.text)}${n.due ? ` <span class="due">due ${esc(n.due)}</span>` : ""}</span></li>`).join("")}</ul></div>` : "");
  const made = notes ? [notes.model, notes.created && new Date(notes.created).toLocaleString(undefined, { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" })].filter(Boolean).join(" · ") : "";
  const action = S.settings.reply_enabled ? (notes ? "Redo review" : "Review recording") : (notes ? "Redo notes" : "Make notes");
  const button = `<button class="btn small ${notes ? "" : "primary"}" data-notes="${esc(id)}" ${notes ? "data-redo" : ""} ${state === "working" ? "disabled" : ""}>${action}</button>`;
  return `<div class="notes-card">
    <div class="notes-head"><svg><use href="#i-notes"/></svg><b>Notes</b><span class="made">${esc(made)}</span>${button}</div>
    ${state === "working" ? `<div class="notes-working">Writing notes…</div>` : ""}
    ${state === "error" ? `<div class="notes-error">Notes failed: ${esc(error || "unknown error")}</div>` : ""}
    ${notes ? `${notes.summary ? `<p class="summary">${esc(notes.summary)}</p>` : ""}<div class="notes-grid">
      ${section("Decisions", notes.decisions)}${section("My promises", notes.mine)}${section("Their promises", notes.theirs, true)}${section("Open questions", notes.questions)}</div>`
      : state === "working" ? "" : `<p class="dim notes-none">No notes yet. The language model reads the transcript and writes a summary, decisions, who promised what, and open questions.</p>`}
    ${notes?.replies ? replyCard(notes.replies, true) : ""}
  </div>`;
}

const makeNotes = attempt(async (id, regenerate) => {
  S.notes[id] = { ...S.notes[id], state: "working", error: null };
  mark("sessionNotes", "meetingNotes");
  try {
    const r = await api("notes", { session: id, regenerate });
    if (!r?.state) S.notes[id] = { state: "ready", notes: r, error: null };  // they were made already
    else if (r.state !== "working") S.notes[id] = { state: r.state, notes: r.notes ?? null, error: r.error ?? null };
  } catch (e) {
    S.notes[id] = { ...S.notes[id], state: "error", error: e.message };
  }
  mark("sessionNotes", "meetingNotes");
});

ON.notes = (e) => {
  S.notes[e.session] = { state: e.state, notes: e.notes || S.notes[e.session]?.notes || null, error: e.error || null };
  if (e.state === "ready" && e.notes && S.session?.id === e.session) S.session.notes = e.notes;
  mark("sessionNotes", "meetingNotes");
};

/* Reply suggestions are drafts. Only the text of the chosen reply goes to the clipboard. */
function replyCard(result, saved = false) {
  const recap = !saved && result.summary ? `<div class="live-summary"><b>Meeting summary</b><p dir="auto">${esc(result.summary)}</p></div>` : "";
  if (result.error) return `${recap}<div class="notes-error">${esc(result.error)}</div>`;
  if (!result.requests.length) return saved ? '<p class="dim">No open requests for your input were found.</p>' : recap;
  const close = saved ? "" : '<button class="icon-btn small" data-dismiss title="Dismiss suggestions" aria-label="Dismiss suggestions">×</button>';
  const head = `<div class="page-head"><b>${result.follow_up ? "Ways to continue" : "Suggested replies"}</b>${close}</div>`;
  const option = (o, i) => `<div class="reply-option">
    <div><div class="reply-text" dir="auto">${esc(o.text)}</div>${o.translation ? `<div class="dim" dir="auto">${esc(o.translation)}</div>` : ""}</div>
    <button class="icon-btn small" data-copy-reply aria-label="Copy reply ${i + 1}" title="Copy reply ${i + 1}"><svg><use href="#i-copy"/></svg></button>
  </div>`;
  return `${recap}<div class="reply-card">${head}
    ${result.requests.map((r) => `
      <div class="reply-question">
        ${saved ? `<button class="at" data-at="${esc(r.at)}" title="Show in the transcript">${clock(r.at)}</button>` : ""}
        <div>${saved && r.source !== r.translation ? `<div class="dim" dir="auto">${esc(r.source)}</div>` : ""}<b dir="auto">${esc(r.translation)}</b></div>
      </div>
      <div class="reply-pair">${r.options.map(option).join("")}</div>`).join("")}
  </div>`;
}

ON.reply = (e) => { S.reply = e.result; mark("replies"); };
RENDER.replies = () => {
  const el = $("#live-reply"), feed = $("#feed");
  const follow = feed.scrollHeight - feed.scrollTop - feed.clientHeight < 80;
  el.hidden = !S.reply;
  el.innerHTML = S.reply ? replyCard(S.reply) : "";
  el.scrollTop = 0;
  if (follow) feed.scrollTop = feed.scrollHeight;
};
for (const el of [$("#live-reply"), $("#session-notes")]) {
  el.addEventListener("click", attempt(async (e) => {
    if (e.target.closest("[data-dismiss]")) {
      S.reply = S.reply?.summary ? { summary: S.reply.summary, requests: [] } : null;
      mark("replies");
      await api("dismiss_reply");
    }
    if (e.target.closest("[data-copy-reply]")) await copyText(e.target.closest(".reply-option").querySelector(".reply-text").textContent);
  }));
}
$("#statusbar").addEventListener("click", (e) => {
  if (!e.target.closest("#reply-settings")) return;
  S.view = "settings"; mark("nav");
  requestAnimationFrame(() => {
    $("#replies-title").scrollIntoView({ block: "center" });
    $('[data-toggle="live_summary"]').focus({ preventScroll: true });
  });
});

/* The Meeting view, once Stop is pressed: the notes for the meeting that just ended. */
RENDER.meetingNotes = () => {
  const el = $("#meeting-notes"), id = S.lastMeeting;
  el.hidden = !id;
  if (!id) return;
  const { state, notes, error } = notesState(id, null);
  const count = (items, one, many) => (items?.length ? `${items.length} ${items.length === 1 ? one : many}` : "");
  const recap = S.lastRecap ? `<div class="mn-summary" dir="auto">${esc(S.lastRecap)}</div>` : "";
  const body = state === "working" ? `${recap}<div class="notes-working">Writing notes…</div>`
    : state === "error" ? `${recap}<div class="notes-error">Notes failed: ${esc(error || "unknown error")}</div>`
    : notes ? `<div class="mn-summary">${esc(notes.summary || S.lastRecap || "")}</div><div class="mn-counts">${[
      count(notes.decisions, "decision", "decisions"), count(notes.mine, "promise of mine", "promises of mine"),
      count(notes.theirs, "of theirs", "of theirs"), count(notes.questions, "open question", "open questions"),
      count(notes.replies?.requests, "reply needed", "replies needed")].filter(Boolean).join(" · ")}</div>`
    : recap || `<div class="dim">In History, with its transcript.</div>`;
  const make = state === "none" || state === "error"
    ? `<button class="btn small primary" data-notes="${esc(id)}">${state === "error" ? "Try again" : "Make notes"}</button>` : "";
  el.innerHTML = `<svg class="mn-icon"><use href="#i-notes"/></svg>
    <div class="mn-body"><b>${notes ? "Notes" : "Meeting saved"} · ${esc(started(id))}</b>${body}</div>
    <div class="mn-acts">${make}<button class="btn small" data-session="${esc(id)}">Open<svg><use href="#i-arrow"/></svg></button>
      <button class="icon-btn small" data-dismiss title="Close">×</button></div>`;
};
$("#meeting-notes").addEventListener("click", (e) => {
  const make = e.target.closest("[data-notes]"), open = e.target.closest("[data-session]");
  if (make) makeNotes(make.dataset.notes, false);
  if (open) openSession(open.dataset.session);
  if (e.target.closest("[data-dismiss]")) { S.lastMeeting = null; mark("meetingNotes"); }
});

$("#session-notes").addEventListener("click", (e) => {
  const at = e.target.closest("[data-at]"), make = e.target.closest("[data-notes]");
  if (at) seek(Number(at.dataset.at));
  if (make) makeNotes(make.dataset.notes, make.hasAttribute("data-redo"));
});
$("#session-back").addEventListener("click", () => { S.view = "history"; mark("nav"); });
$("#session-hidden").addEventListener("click", attempt(async () => {
  const s = S.session, r = await api("set_hidden", { session: s.id, hidden: !s.hidden });
  s.hidden = r.hidden; mark("session");
  toast(r.hidden ? "Hidden from Claude" : "Claude can read it again");
}));
$("#session-folder").addEventListener("click", attempt(() => api("open", { path: S.session.folder })));
$("#session-delete").addEventListener("click", attempt(async () => {
  const b = $("#session-delete"), label = b.querySelector("span");
  if (!b.dataset.sure) {
    b.dataset.sure = "1"; label.textContent = "Delete?";
    setTimeout(() => { delete b.dataset.sure; label.textContent = "Delete"; }, 3000);
    return;
  }
  await api("delete_session", { path: S.session.folder });
  if (S.lastMeeting === S.session.id) S.lastMeeting = null;
  S.session = null; S.view = "history";
  mark("nav", "meetingNotes");
  if (S.search.query) runSearch();  // its hits may point into it
}));

/* Settings › Claude */
async function copyText(text) {
  try { await navigator.clipboard.writeText(text); } catch {
    const area = Object.assign(document.createElement("textarea"), { value: text });
    document.body.append(area);
    try {
      area.select();
      if (!document.execCommand("copy")) throw new Error("Could not copy. Select the text and copy it manually.");
    } finally { area.remove(); }
  }
  toast("Copied");
}
$("#settings-page").addEventListener("click", attempt(async (e) => {
  const copy = e.target.closest("[data-copy]");
  if (copy) await copyText(copy.dataset.copy);
  if (e.target.closest('[data-action="claude-desktop"]')) {
    const r = await api("add_to_claude_desktop");
    const access = S.settings.claude_access ? "" : ", and turn on “Let Claude read meetings”";
    toast(r.changed ? `Added to ${r.path}: restart Claude Desktop${access}` : `Claude Desktop already has Subtle${access}`);
  }
}));

/* ---------------- the welcome, and what is asked once ---------------- */

const GB = 2 ** 30;
const GEMMA_SIZE = "5.2 GB";
const STRONG_GPU = 6 * GB;  // Gemma (about 5 GB) and the speech models fit: it runs on the graphics card
const DISCRETE_GPU = 2 * GB;  // below it, integrated graphics: Gemma runs on the processor (system.DISCRETE)

function welcomeChoice(id, title, about, extra = "") {
  const w = S.welcome;
  return `<label class="choice ${w.llm === id ? "selected" : ""}">
      <input type="radio" name="welcome-llm" value="${id}" ${w.llm === id ? "checked" : ""}>
      <div><b>${title}</b>${about}${w.llm === id ? extra : ""}</div></label>`;
}

/* No model download until the user finishes setup. */
RENDER.welcome = () => {
  if (S.settings.welcome_done !== false) return;
  const w = S.welcome, gpu = S.gpu;
  if (w.target === undefined) w.target = S.suggestedTarget ?? "";
  const strong = gpu && gpu.memory >= STRONG_GPU;
  const gemmaNote = strong ? `<span class="tag good">Recommended: ${esc(gpu.name)}, ${Math.round(gpu.memory / GB)} GB</span>`
    : gpu && (gpu.memory === null || gpu.memory >= DISCRETE_GPU) ? `<div class="about">${esc(gpu.name)}${gpu.memory ? ` has ${Math.round(gpu.memory / GB)} GB` : ""}: if Gemma does not fit there, it runs on the processor, a few seconds a sentence.</div>`
    : `<div class="about">No graphics card of its own here: it runs on the processor, a few seconds a sentence.</div>`;
  const choice = welcomeChoice;
  const providers = `<select id="welcome-provider">${S.providers.map((p) => `<option value="${esc(p.id)}" ${p.id === w.provider ? "selected" : ""}>${esc(p.name)}</option>`).join("")}</select>`;
  $("#welcome-page").innerHTML = `<div class="welcome">
    <h1>Welcome to Subtle</h1>
    <p class="lead">Choose how Subtle recognises speech and translates it. You can change these choices later.</p>
    <h2>Speech recognition</h2>
    ${speechModes(w.light, "welcome-mode")}
    ${w.light ? `${lightLanguage("welcome-language", w.language)}<p class="dim">Add more languages in Settings. Speaker labels for calls and files add 110 MB on first use.</p>` : ""}
    <h2>Calls</h2>
    <label class="field"><span>Translate meetings into</span>
      <select id="welcome-target">${[["", "Off (transcribe only)"], ...byName(S.languages.target)].map(([v, l]) =>
        `<option value="${esc(v)}" ${v === w.target ? "selected" : ""}>${esc(l)}</option>`).join("")}</select></label>
    <p class="dim">Each line of a call, as it is said, then in this language${S.suggestedTarget && w.target === S.suggestedTarget ? ", as your computer is set up" : ""}. Dictation has its own language settings.</p>
    <h2>Language model</h2>
    <p class="dim">It translates, tidies up dictation and writes notes after a call.</p>
    <div class="choices">
      ${choice("local", `Gemma 4 E4B on this computer · ${GEMMA_SIZE} download`, `<div class="about">Downloaded after the speech models. Nothing you say leaves the computer.</div>${gemmaNote}`)}
      <div id="welcome-found">${welcomeFound(choice)}</div>
      ${choice("api", "My own API key", `<div class="about">Anthropic, OpenAI, Google or any OpenAI-compatible server. The text of each request goes to that provider and is billed to your key; the audio never does.</div>`, providers)}
      ${choice("none", "Later", `<div class="about">Speech is transcribed; translation, polished dictation and notes wait until you choose in Settings.</div>`)}
    </div>
    <div class="welcome-foot"><button class="btn primary" id="welcome-start">${w.llm === "api" ? "Continue to the key" : "Start"}</button>
      <span class="dim" id="welcome-progress"></span></div>
  </div>`;
  RENDER.welcomeProgress();
};
// The agent CLIs found: offered as soon as the look ends, in their own place (a redrawn page would close an open list).
function welcomeFound(choice) {
  const w = S.welcome;
  return S.harnesses.filter((h) => S.found?.[h.id]).map((h) => {
    const f = S.found[h.id], wsl = f.where === "WSL";
    return choice(h.id, `${esc(h.name)}, found ${wsl ? "in WSL" : "on this computer"} <span class="tag good">No key: your ${esc(h.plan)} plan</span>`,
      `<div class="about">The text of each request goes to ${esc(h.company)} through ${esc(h.name)} and counts against your plan’s limits; the audio never does. A line takes 2–4 s.</div>`
      + (f.signed_in ? "" : `<div class="about err">Not signed in yet: run <code>${esc(h.sign_in)}</code> in a terminal${wsl ? " in WSL" : ""}.</div>`));
  }).join("");
}
RENDER.welcomeFound = () => {
  const el = $("#welcome-found");
  if (el) el.innerHTML = welcomeFound(welcomeChoice);
};
// Status events come with every downloaded MiB: they redraw this line only, not the page (an open list would close).
RENDER.welcomeProgress = () => {
  const el = $("#welcome-progress"), st = S.status;
  if (el) el.textContent = st.models === "loading" && st.loading ? `Meanwhile: ${st.loading}` : "";
};
$("#welcome-page").addEventListener("change", (e) => {
  const w = S.welcome;
  if (e.target.id === "welcome-target") w.target = e.target.value;
  if (e.target.name === "welcome-mode") {
    w.light = e.target.value === "light";
    if (!w.pickedLLM) w.llm = w.light ? "none" : "local";
  }
  if (e.target.id === "welcome-language") w.language = e.target.value;
  if (e.target.name === "welcome-llm") { w.llm = e.target.value; w.pickedLLM = true; }
  if (e.target.id === "welcome-provider") w.provider = e.target.value;
  mark("welcome");
});
$("#welcome-page").addEventListener("click", attempt(async (e) => {
  if (!e.target.closest("#welcome-start")) return;
  const w = S.welcome;
  await api("settings", { changes: {
    ...(w.light ? { light_mode: true, preferred_languages: [$("#welcome-language").value] } : {}),
    ...(w.light && w.llm === "none" ? { dictation_style: "exact", dictation_target: null, target_language: w.target || null } : { target_language: w.target || null }),
    llm_provider: w.llm === "api" ? w.provider : w.llm, welcome_done: true } });
  S.view = w.llm === "api" ? "settings" : "meeting";  // the key goes in Settings › Language model
  mark("nav");
  if (w.llm === "api") requestAnimationFrame(() => requestAnimationFrame(() => {
    const key = $("#llm-key");
    key?.scrollIntoView({ block: "center" }); key?.focus();
  }));
}));

/* Floating above the page: whether a call that fell silent is over; and, asked once each, at the
   first meeting, to tell the others; after the first dictation typed, to start with the computer (the
   hotkey works only while Subtle runs). */
const CONSENT_LINE = "I’m transcribing this call for my notes. Is that OK with everyone?";
let noticeDrawn = "";
RENDER.notice = () => {
  const s = S.settings, el = $("#notice");
  let html = "";
  if (S.status.recording && S.status.stops_at) {  // nobody but you for a while (controller._check_call)
    const at = new Date(S.status.stops_at * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    html = `<div><b>Is the call over?</b> Nobody else has spoken for a while. Recording stops at ${esc(at)}.</div>
      <div class="acts"><button class="btn small" data-notice="call-keep">Keep recording</button>
      <button class="btn small primary" data-notice="call-stop">Stop now</button></div>`;
  } else if (s.welcome_done && S.status.recording && !s.consent_reminded) {
    html = `<div><b>Tell the others Subtle is transcribing.</b> Recording a call can need everyone’s consent. You could say: “${esc(CONSENT_LINE)}”</div>
      <div class="acts"><button class="btn small" data-notice="consent-copy"><svg><use href="#i-copy"/></svg>Copy</button>
      <button class="btn small primary" data-notice="consent-ok">Got it</button></div>`;
  } else if (s.welcome_done && !s.autostart && !s.autostart_offered && S.dictation.some((d) => d.typed)) {
    html = `<div><b>Dictation works while Subtle runs.</b> Start it with ${S.platform === "win32" ? "Windows" : "the computer"}, quietly in the tray, so the hotkey is always there?</div>
      <div class="acts"><button class="btn small" data-notice="autostart-no">Not now</button>
      <button class="btn small primary" data-notice="autostart-yes">${startWith()}</button></div>`;
  }
  else if (S.status.keys_problem && S.status.keys_problem !== S.keysSeen) {
    html = `<div>${esc(S.status.keys_problem)}</div><div class="acts"><button class="btn small primary" data-notice="keys-ok">OK</button></div>`;
  }
  el.hidden = !html;
  if (html !== noticeDrawn) el.innerHTML = noticeDrawn = html;  // redrawn buttons would lose a click
};
$("#notice").addEventListener("click", attempt(async (e) => {
  const b = e.target.closest("[data-notice]");
  if (!b) return;
  const what = b.dataset.notice;
  if (what === "consent-copy") await copyText(CONSENT_LINE);
  if (what === "keys-ok") { S.keysSeen = S.status.keys_problem; mark("notice"); }
  if (what === "call-keep") await api("keep_recording");
  if (what === "call-stop") await api("stop");
  if (what.startsWith("consent")) await api("settings", { changes: { consent_reminded: true } });
  if (what.startsWith("autostart")) {
    await api("settings", { changes: { autostart_offered: true, ...(what === "autostart-yes" ? { autostart: true } : {}) } });
  }
}));

connect();
