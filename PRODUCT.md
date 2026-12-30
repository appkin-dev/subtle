# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

Subtle is one Rust program (`app/`): its core serves the interface, a web page, on 127.0.0.1, and its Tauri window shows it; the speech engine (transcribe.cpp) and the database (SQLite) are compiled in. It is a desktop app: tray, global hotkeys, autostart, installers. It ships for Windows, for a Mac with Apple silicon and for Linux (docs/development.md). The owner has a Mac and tests macOS builds by hand.

## Users

Professionals whose native language is not English and who work in English: calls, chats, documents. Russian speakers are one group among many, not the definition.

The first user is the owner, a Russian-speaking engineer on an English-speaking team. Real usage so far:
- infrastructure, compliance and MCP work calls;
- an English shadowing lesson;
- Russian speech dictated into English text for chats.

The jobs:
- **In a call.** Understand what others say, live, and keep a record afterwards: the transcript, speakers, a translation, and notes with decisions and promises.
- **In writing.** Speak in their own language and have polished English text appear in whatever app they are typing in.
- **After the call.** Find what was said and decided, alone or by asking Claude.
- **Learning English** (planned). Review their own dictations and meeting lines for mistakes, plus shadowing and pronunciation practice.

## Product Purpose

Subtle is a local app with three modes on one speech engine:

- **Meeting.** Hears what plays in the headphones (Zoom, Teams, Meet) and the user's microphone. It shows:
  - live text first;
  - then a final transcript with speakers ("Me" for the mic track) and a translation;
  - then notes: summary, decisions, what I promised, what was promised to me, open questions.
- **Dictation.** Hold a hotkey, speak, release, and the text is pasted into the active window.
  - It can be translated, and "Polished" removes filler and self-corrections.
  - A pill at the bottom of the screen shows each step and its timing.
  - Every dictation is kept on the computer.
- **File.** A recorded meeting or interview transcribed at the best quality: final model, speakers across the whole file, translation.

Around them:
- search over meetings, in the original and the translation;
- corrections that become rules ("cloud code" → "Claude Code");
- read-only access for Claude over MCP.

Business model: none. Subtle is free and open source under the GNU GPL 3.0 or later (`LICENSE`), with no paid tier (owner's decision, 2026-12-07).

## Positioning

Four claims, all confirmed by the owner as what Subtle stands on against Otter, Granola, Handy and Wispr Flow:

1. **Local by default.** Speech recognition always runs on the user's machine, and so do translation, polishing and notes unless the user chooses their own API key, Claude Code or Codex. There is no account, no Subtle cloud service, and audio never leaves the computer.
2. **Your own speech, translated.** Speak your language and English arrives, polished, in any app.
3. **Claude reads your meetings.**
   - Claude Desktop and Claude Code get read-only MCP access to meetings, and the user can hide a meeting from it.
   - Subtle sends nothing itself: only what Claude asks for leaves the machine, through Claude.
4. **Live understanding in calls.** Live captions and translation of what others say while the call is going on.

## Operating Context

- **It runs in the background all day.**
  - It starts with the computer and lives in the tray.
  - Global hotkeys work over every other app.
  - The dictation pill never takes focus and stays out of screen sharing.
  - In full-screen apps (games), hotkeys are off by default.
- **Meetings happen in other apps.** Subtle listens to system audio and the microphone. The user is talking at the same time, so the meeting view is glanced at, not studied.
- **Dictation happens in other apps.** Slack, mail, editors, terminals. The text goes into the active window.
- **Hardware varies widely.**

  | Hardware | 20 s of speech to text | Polishing a 30-word line |
  |---|---|---|
  | RTX 4070 Ti | 0.11 s | 0.4 s |
  | Intel iGPU | 0.6 s | 3.7 s |
  | CPU only | about 1 s | 2.4–3.5 s |

  - Models load on use (the speech model while the user is still speaking) and unload after 5 idle minutes.
  - VRAM taken by other programs (games, browsers) slows the language model 5–7×.
- **First run.** Light uses TinyASR on the CPU and downloads selected speech packs (31–39 MB each). Meetings and files add about 110 MB on first use. High Quality downloads about 1.6 GB. Local translation adds about 5.2 GB to either mode. Downloads show progress and are SHA-256 checked.
- **Updates** come from updates.subtle.appkin.dev, signed per version. They install only when nothing is running.

## Capabilities and Constraints

**High Quality uses four models through transcribe.cpp.**
- Parakeet Ultra: the final pass (default; Qwen3-ASR 1.7B is an option);
- Nemotron streaming: the live preview;
- Silero VAD: speech detection;
- Nemotron 3 Diarization: speakers, up to 8 in a meeting.

Gemma 4 E4B in llama.cpp does translation, polishing and notes.

**Bring your own key.** In Settings › Language model the user can hand translation, polishing and notes to an API with their own key instead of Gemma (`app/src/cloud.rs`): Anthropic's Messages API, or any OpenAI-compatible API (OpenAI, Google Gemini, OpenRouter, or a server at an address the user gives, such as Ollama). Then the text of each request goes to that provider, billed to the user's key; audio never does, and Gemma is neither downloaded nor loaded. Keys live in `api_keys.json` in the data folder and never reach the window. The owner decided this on 5 December 2026.

**Storage.** Data lives in `subtle.db`, with a session folder per meeting holding `audio.wav`, the transcript and `notes.md`. API keys, if any, are in `api_keys.json`. On Windows the data folder is `%LOCALAPPDATA%\io.github.muspelheim.subtle`.

**Terminology used in the product:**

| Term | Meaning |
|---|---|
| Meeting | the live mode |
| Dictation | the hotkey mode |
| File | transcribing a recording |
| Live preview / Final pass | the two recognition passes |
| Me | the microphone track |
| Speakers | voices found in the meeting audio |
| Notes | the after-meeting summary |
| Corrections | phrase replacement rules |
| Polished | the cleaned-up dictation style |
| Models | the models page |
| Claude | the MCP access setting |

**Interface language.** The interface is to be localized broadly; the owner decided this.
- Today the UI is English only.
- The Windows installer already ships six languages: English, Russian, Polish, German, French, Spanish.
- UI work should keep strings translatable and layouts tolerant of longer languages.

**Hard constraints:**
- no cloud speech API, ever;
- no cloud LLM except the user's own API key (BYOK) or an agent CLI the user is signed in to (Claude Code, Codex: run unmodified, headless, on their own plan), opt-in: the first start's welcome asks, with the local model (Gemma) preselected, and nothing big downloads before it is answered ("Later" chooses none);
- every part Subtle ships must be under a licence compatible with GPL-3.0 (MIT, BSD, Apache-2.0, MPL-2.0, LGPL and the like; not GPL-2.0-only); models are downloaded, not shipped, and keep their own terms;
- nothing under the LGPL is compiled in (files are read by symphonia, MPL-2.0; an ffmpeg the user has, on the PATH or beside the program, reads the rest), and the installers carry every notice in `legal` (`packaging/legal.sh`). The site's licences page waits in `docs/site-licenses/` until the owner publishes it.

**Undecided:**
- code signing for Windows.

## Brand Commitments

- **Name.** "Subtle".
- **Identifiers.** App identifier `io.github.muspelheim.subtle`; update domain `updates.subtle.appkin.dev`.
- **Icon.** `packaging/icon.png`; the app icons in `app/icons/` are generated from it.
- **Voice, as seen in the existing copy (not confirmed as binding).**
  - Plain and concrete, with numbers from real use: "Pasted in 0.45 s · recognize 0.03 s · polish 0.38 s", and failures that say what to do.
  - Claims are backed by measurements on real recordings rather than adjectives.

## Evidence on Hand

- **Measurements on real recordings, in `docs/guide.md`:**
  - final-pass accuracy examples: Parakeet "100k but actual price was 80k" against Nemotron "one hundred K butal privacy eighty K";
  - whole-phrase translation turned 163 lines into 100 and 72 fragments into 9;
  - on three meetings Nemotron 3 Diarization agreed with its own whole-recording labels for 84–97% of speech, without a human reference;
  - the dictation speed table per hardware.
- **Screenshots.** `landing/assets/img/`: a meeting in English translated into Spanish, suggested replies, a draft rewritten in English, a finished meeting's notes, the Claude settings.
- **Absent, and not to be fabricated:** customers, testimonials, user counts, press, prices, reviews and comparison benchmarks against competitors.

## Product Principles

1. **Nothing leaves the machine unless the user sends it.** Every feature must work offline on the user's hardware. Sending text to a language model via API, Claude Code or Codex requires an explicit choice. Giving Claude read access to meetings is a separate opt-in. Subtle runs no cloud service of its own.
2. **The user's language in, the work language out.** Speech in any language becomes usable English (or the chosen target) where the user needs it. Translation and polish serve being understood, not literal fidelity.
3. **Say what is happening and how long it takes.** The user sees:
   - each step: listening, recognizing, polishing, loading models;
   - its timing;
   - why something failed and what to do about it.

   A wait is acceptable; an unexplained wait is not.
4. **Stay out of the way.**
   - Run quietly in the background and never steal focus.
   - Leave games and full-screen apps alone.
   - Free memory when idle.
   - Update only when nothing is running.
5. **The user decides what Claude sees.** Access is read-only and opt-in, and a meeting can be hidden.
