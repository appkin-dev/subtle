# Subtle in depth

Everything the [README](../README.md) leaves out: the first start, where your data lives, how the pipeline works, Claude, your own API key, settings, speed and the known limits.

## Install and the first start

**Download** (the link always gives the latest version):

- Windows:
  [Subtle-x64-setup.exe](https://github.com/appkin-dev/subtle/releases/latest/download/Subtle-x64-setup.exe)
  (about 8 MB), or the program alone, to run from anywhere without installing:
  [Subtle-x64.exe](https://github.com/appkin-dev/subtle/releases/latest/download/Subtle-x64.exe)
  (about 28 MB; it does not update itself);
- Linux:
  [Subtle-amd64.AppImage](https://github.com/appkin-dev/subtle/releases/latest/download/Subtle-amd64.AppImage)
  (about 140 MB);
- Mac with Apple silicon:
  [Subtle-arm64.dmg](https://github.com/appkin-dev/subtle/releases/latest/download/Subtle-arm64.dmg);
  with an Intel processor:
  [Subtle-x64.dmg](https://github.com/appkin-dev/subtle/releases/latest/download/Subtle-x64.dmg).

Linux and the Mac with Apple silicon have them since 0.5.0; the Intel Mac's comes
with the first version released for it, until then it can be [built from source](development.md#installers). What differs there is
under [On Linux](#on-linux) and [On a Mac](#on-a-mac): the rest of this guide
speaks of Windows.

You need:

- Windows 10 or Windows 11, 64-bit (x64); or Linux, 64-bit x86, as new as
  Ubuntu 22.04, with PulseAudio or PipeWire; or macOS 14.6 or later;
- ideally a graphics card with Vulkan (any Mac with Apple silicon will do): the language model takes about 3 GB of
  its memory, High Quality speech recognition about 1.6 GB. Without one everything runs on
  the processor, more slowly (see "Speed and hardware");
- about 35 MB of disk for one Light pack and voice detection, or about 7 GB for High Quality with local translation;
- a headset: with speakers the microphone hears the call a second time.

1. **Windows may ask you to confirm.** The installer is not code-signed, so
   SmartScreen can say "Windows protected your PC" and name an unknown
   publisher. Click **More info**, then **Run anyway**.
2. **It installs for your account only,** in `%LOCALAPPDATA%\Subtle`, without
   asking for administrator rights.
3. **Choose how to recognise speech.** Downloads start after you press Start.
   You can switch modes later under **Models**. Existing users keep their current model.
   - **Light** runs TinyASR on the CPU. Select a spoken language. For dictation
     alone, choosing **Later** for the language model pastes the original words.
     One compressed language pack takes 31–39 MB, voice detection another 2 MB.
     Calls and files add about 110 MB for finding speech and identifying speakers
     on first use. To save space, leave translation set to Later or use your own provider.
   - **High Quality** downloads about 1.6 GB of speech models, starting with
     the final model for dictation. It works best with a GPU. Use it for short
     commands, difficult audio and calls that switch languages often.
   - For local translation and editing, Gemma 4 E4B and llama.cpp add about
     5.2 GB. You can also use your own API key, Claude Code or Codex.
     Interrupted downloads resume. Subtle checks each download against its SHA-256.
4. **A meeting:** choose the spoken language (for a meeting in one language
   that is more accurate than Auto) and the translation language, then press
   **Start** or `Ctrl + Alt + M` from any app.

If you record a meeting, tell the people in it: at the first meeting Subtle
reminds you once and offers a sentence you can copy. After the first pasted
dictation it offers once to start with Windows (in the tray), so the hotkey
always works. **Settings → About:** "Send feedback" opens an email to the
developer in your mail app (the version, Windows and the graphics card filled
in; nothing is sent by itself), and the licence (GPL 3.0) is stated there; the
installed app also opens its text and the third-party notices, and the
**Source code** row leads to the source of the version you run.

**Updates** take care of themselves. The app checks 20 s after it starts, then
every hour and on **Settings → Updates → Check now**. It downloads a new
version at once and installs it when nothing is going on: no meeting,
dictation, file or notes (the installer runs silently and the app restarts by
itself). Each version is signed for its version number, and the app refuses
one that is not. Settings → Updates shows what it found, and why, if an update
could not be installed.

More help (microphone and call audio, the graphics card, hotkeys) is on
[subtle.appkin.dev/support](https://subtle.appkin.dev/support/).

### On Linux

Make the AppImage executable (`chmod +x`) and run it. It updates itself, so keep
it where you may write. The `.deb` (with the releases on GitHub) is for Debian 12,
Ubuntu 22.04 and later, and does not update itself.

**Under X11** everything works as on Windows. If another app already has a hotkey,
Subtle says so: choose another in Settings.

**Under Wayland** no app may hear keys meant for another or type into it, so:

- the hotkeys are yours to add: Settings → Hotkeys shows two commands, one for
  dictation and one for meetings. Give each a keyboard shortcut in your desktop's
  settings (GNOME: Settings → Keyboard → Custom Shortcuts). Dictation starts at
  the first press and ends at the second;
- what you dictated goes to the clipboard: paste it with `Ctrl + V`. That takes
  `wl-clipboard`: install it if Subtle says it is missing. Where the
  desktop allows it (Sway, Hyprland and others, not GNOME or KDE) and `wtype` is
  installed, it is typed;
- a notification stands in for the pill.

The tray icon on GNOME takes the AppIndicator extension, which Ubuntu has. Without
it, open Subtle again to get its window back.

Your data is in `~/.local/share/io.github.muspelheim.subtle`.

### On a Mac

Open the disk image and drag Subtle onto Applications. If macOS does not let it
open, allow it in System Settings → Privacy & Security. It then asks for three
permissions, each when it first needs it:

- **Microphone:** your voice in meetings and dictation;
- **System Audio Recording:** what the others say. Without it a meeting records
  your voice only;
- **Accessibility:** the hotkeys, and typing what you dictated.

The language model runs on the graphics of Apple silicon, on the processor of an
Intel Mac. Where this guide says `Ctrl + V`, it is `⌘V`; the hotkeys are the
same keys (`Ctrl + Shift + Space`).

Your data is in `~/Library/Application Support/io.github.muspelheim.subtle`.

### Where your data is

Everything is in `%LOCALAPPDATA%\io.github.muspelheim.subtle` (until
3 December 2026 `%LOCALAPPDATA%\subtle`, moved by itself on the first start):
- `models\`: the models; `llama.cpp\`: the language model's server;
- `settings.json`: the settings (only what you changed);
- `subtle.db`: every meeting and file: sentences, speakers, translations,
  search. It is written as the meeting goes, so a crash loses nothing;
- `sessions\<date_time>\`: `audio.wav` (as recognition heard it),
  `transcript.md` (the export: time, speaker, language, original, translation)
  and `notes.md`;
- `dictations\`: the audio of the last 1,000 dictations (the text and the step
  times are in `subtle.db`; Claude does not see them);
- `subtle.log`: errors and crashes. If the window did not open or the app
  closed by itself, the reason is here (for a crash in native code, the stacks
  of all threads).

### Uninstalling

If you turned on start with Windows, turn it off in Settings first. Then
uninstall Subtle in Windows Settings → Apps → Installed apps (on Windows 10,
Apps & features). The uninstaller closes Subtle and waits for it to save a
meeting in progress. Tick **Delete the application data** to erase the models,
settings and recordings too; leave it unticked to keep them for a later
install. By hand:

```
rmdir /s /q "%LOCALAPPDATA%\io.github.muspelheim.subtle"   # models, settings, recordings
```

The program alone (`Subtle-x64.exe`, without the installer) is uninstalled by deleting
it; turn off start with Windows in its Settings first.

## Write & dictate

Choose **Output language**, **Style** and optional **Custom instructions** once.
They apply to both typed drafts and dictation in other apps. **Spoken language**
only controls speech recognition. The default output is polished English.
Choose **Concise**, **Professional** or **Friendly** to change the tone.
**Word for word** translates literally. With **Original language** it keeps
your text unchanged and requires no language model.

Type or paste into **Draft**. To add speech, focus the draft and use the
dictation hotkey (`Ctrl + Shift + Space` unless you changed it; under Wayland,
your shortcut).
Your original words appear at the cursor. **Insert** does the same for a
recent dictation. Press **Ctrl + Enter** to process the whole draft once
(up to 4,000 characters). You can edit the result before choosing **Copy**.
**Clear** removes both texts.

In another app, the hotkey applies the same preferences immediately and types
the result at the cursor; under Wayland it goes to the clipboard where the
desktop does not let Subtle type ([On Linux](#on-linux)). Up to three words with
no pause between them ("Sounds good.") are typed as recognized, at once: the
**Polished** style has nothing to do there, unless they need translating or you
have custom instructions.
On upgrade, an explicitly saved dictation choice takes precedence over an
editor preference for the same field.

Typed drafts have no history. Voice recordings follow **Keep dictations**.
An external provider or CLI receives the text and any applicable instructions
and vocabulary when you rewrite a draft or use the hotkey for model-assisted
dictation outside the editor.

## Light language packs

**Settings → Preferred languages** controls which languages Auto-detect considers.
With one preferred language Subtle uses it directly. With more than one it
downloads TinyLID (4 MB) and chooses a language per utterance. Keep at least one
preferred language while Auto-detect is selected. If you know the language,
choose it directly in Meeting, Files or Write & dictate for more reliable results.
Short phrases can be missed or assigned the wrong language.

The speech choices for Meeting and Files are shared. Dictation has its own.
Subtle downloads the packs needed by these choices, reuses cached files and
leaves them on disk when you switch modes. English, Russian and Ukrainian share
one pack. Polish, Czech and Slovak share another. Changing the translation
target never downloads a speech pack. Light uses your vocabulary for the
preview and final text.

## How High Quality works

```
audio ─► Silero VAD ─► speech chunks from pause to pause (≤ 8 s) or to a sentence's end
           │
           ├─► Nemotron 3.5 Streaming ─► live preview while the person speaks
           │
           └─► the chunk ends ─► the final model listens to it again
                 (Parakeet Ultra by default; vocabulary; word timestamps)
                      ─► sentences ─► "Me" (microphone) or a meeting speaker (Nemotron 3 Diarization)
                                    ─► translation (Gemma 4) ─► window + subtle.db + audio.wav
```

- **Two passes.** Streaming Nemotron is fast, but Handy rates it C for Russian
  and B for English. The final text comes from an offline model of your choice
  (as in Handy): on a recording of a real meeting Parakeet Ultra gave "100k but
  actual price was 80k" where Nemotron wrote "one hundred K butal privacy
  eighty K". Qwen3-ASR 1.7B is more accurate still and follows the vocabulary
  ("Gemini or Claude"), but slower. Models are switched on the **Models** page.
- **No waiting for a pause.** People go on for many sentences without one. While
  somebody speaks, the final model looks at the chunk so far (twice a second on a
  graphics card, at most a tenth of its time on a slow one), and as soon as a
  sentence in it has ended the chunk is cut there. On two recorded meetings 90% of
  the lines were out within 2.9 s of their end instead of 5.2 s. Around a cut the
  model hears 4 s before it and 1 s after it as well, so the text is no worse for
  it: compared with one pass over the whole recording, 23% of the words differ
  instead of 26%.
- **Loudness.** Meeting audio is often quiet, and the models' accuracy drops
  sharply on quiet speech. So the speech level is raised to −26 dBFS (at most
  +34 dB), separately for the meeting audio and the microphone. From a 7.1
  headset only the channels with sound are taken.
- **Me and them.** The microphone and the meeting audio are separate tracks: a
  sentence is yours ("Me") if it is clearly louder on the microphone than in
  the meeting audio (+10 dB). Echo from speakers and a muted microphone are
  not taken for you. Speakers are looked for in the meeting audio only.
- **Speakers.** Nemotron 3 Diarization follows the meeting as it goes and
  remembers every voice it has heard, up to 8: a speaker has one number for the
  whole meeting, and a label once given does not change. On a graphics card it
  comes about a second after the voice; on the processor or a slow graphics card,
  which cannot do that as people speak, about 30 s after. On three real meetings of 13 to 15 minutes
  84–97% of the speech got the speaker that the same model gives it when it has
  the whole recording (nobody checked either by ear). A line whose voice is not
  known (yet) says "Speaker ?".
- **Translation** is done by Gemma 4 E4B (Apache 2.0) right on the graphics
  card, ~0.3 s a sentence. On a recording of a real meeting it kept names and
  abbreviations ("MP", "KBO") where TranslateGemma wrote "members of
  parliament" and made up what was left unsaid. It works on finished
  sentences. For whole sentences the model gets the two previous sentences
  too (so "cleanup" is translated as clean-up of data, not of a room). Names
  of products and systems are not translated. Sentences already in the target
  language are not repeated.
- **A draft while they speak.** A line is translated for good when it is
  finished, and a long sentence takes 10 s and more to say. So what has been said
  of it is translated meanwhile and shown dimmed under the live text, then in the
  line until its translation comes. A draft never holds up a line, and is not
  saved. On two pieces of recorded meetings the first translation could be read
  2.3 s after a sentence began with Gemma and 3.3 s with Claude Code (`haiku`)
  instead of 6.4 s (the median).
- **Whole sentences.** People pause in the middle of a sentence, and every
  pause used to cut it into fragments that were translated one by one ("It's"
  and "working we have for both" separately). Now an unfinished sentence waits
  for the rest (a pause of up to 1.5 s, the same person) and is translated
  whole; while it waits, it shows as grey live text. On a recording of a real
  meeting 163 lines became 100, with 9 fragments instead of 72.
- **Meeting language.** If the spoken language is not chosen, the majority
  decides: one sentence heard as German in the middle of an English meeting no
  longer switches recognition to German. Changed during a meeting, the
  language applies from the next phrase.
- **Preferred languages.** Choose the languages you speak and hear in
  **Settings → Languages**: Auto-detect then picks only among them (a single
  one is taken as it is), and they come first in the lists. A model that hears
  some other language listens again in one of yours. Parakeet, the default,
  does not say what language it heard and cannot be told: for it they only
  decide the live text's language and the label of each line.
- **The end of the call.** Once nobody but you has spoken for 5 minutes, Subtle
  asks whether the call is over, in its window and, every minute, in the pill
  over other apps, and after 5 more stops recording, unless someone speaks or
  you press **Keep recording**. A recording in which the others said next to
  nothing (you alone, or people in one room) is never stopped.
- **The vocabulary** from Settings helps both recognition and translation:
  names from it ("Liquid") are not translated as words.
- **Text clean-up** as in Handy: "uh, um, hmm", their Russian counterparts and
  repeated words are dropped.

## Translation and suggested replies

Set **Translate to** on **Meeting** to Russian or another language. The original
stays above its translation. **Files** follows this choice unless you pick a
separate target there. Choose **Off** to keep just the transcript. A file can
start translating even if the local model has been unloaded.

**Settings → Translation → While people speak** shows a draft translation under
the live text. It is on by itself with Gemma on a graphics card. With an API, a CLI
or Gemma on the processor it is off until you turn it on: a draft is one more
request, every 3 seconds of speech at most (every second with Gemma), and counts
toward the usual charges or plan limits. With an API server on your own computer
there are none: a line would have to wait for them.

Open **Settings → Meeting summary and replies** to choose **Live summary**
and **Suggest replies** separately.
The link at the bottom of **Meeting** opens the same settings. Choose the
language to speak in **Reply in** and the one you read in **Summary and
translations**. The defaults are English for drafts and the transcript's
translation language for reading, falling back to Russian when translation is off.

- **Live summary** updates a short recap from the previous summary and the
  finished lines since then (ten at least, thirty at most). It works even without a question. The first one
  comes at the first pause, or after five seconds of continuous speech; then
  Subtle rests for 20 seconds after each update. The previous
  summary stays visible while the next update or final notes are being written.
  With Gemma on the processor it is off until you turn it on: an update takes
  many seconds there, and speech recognition needs the same processor.
- **Suggest replies** offers two answers with translations when someone asks
  for your input. When your microphone is the last speaker, **Ways to continue**
  gives two possible next sentences in your own voice. Copy a draft or dismiss
  both without losing the summary. Drafts are made when the talk pauses, not
  while someone is still speaking. Subtle never sends a reply on your behalf.
- **After a call or file**, open **History** to see a summary and drafts for up
  to three requests that are still open. Click a time to see the original line.
  For an older recording or a new language, use **Review recording** or
  **Redo review**. Check the context before using a draft. Speaker identification
  can be uncertain, especially in imported audio without a separate mic track.
- **Privacy and cost.** Suggestions are off by default. The recap defaults to
  on with local Gemma or when suggestions are enabled. Both features share one
  extra request when both are due. An API or CLI receives recent text and the previous
  recap, or the summary and open questions for review, even if transcript
  translation is off. Its usual charges or plan limits apply. Live drafts are
  temporary. After-call suggestions stay with the notes in Subtle, separate
  from the transcript, Markdown export and the notes shared over MCP.

## After a meeting

- **Notes** are written by the same Gemma 4 a few seconds after **Stop**: the
  summary, decisions, "I promised", "promised to me" (who, and by when) and
  open questions. Every item has a time: a click opens that place in the
  recording. Your promises are taken only from your own sentences (the
  microphone track). A recording under a minute gets them only when you ask
  or have enabled reply suggestions.
  The notes are saved in `notes.md` beside the recording
  and can be redone with a button.
- **History and search.** Search works in Russian and English, over the
  original and the translation, and shows the latest sentences first. A recording opens in the app: the notes on top, the text below.
- **Corrections.** Click a sentence to correct it; the translation updates,
  and Subtle offers a rule: "always replace *cloud code* → *Claude Code*".
  Rules match whole phrases, so a plain "cloud" is left alone. The list is in
  **Settings → Corrections**.
- **Claude.** In **Settings → Claude** turn on access and press "Add to Claude
  Desktop" (or copy the `claude mcp add` command for Claude Code). Claude gets
  the tools `list_meetings`, `search`, `get_transcript` and `get_notes`, and
  can answer "what did we decide about the drill?" or make tasks from a
  meeting. The database is opened read-only. Subtle sends nothing itself: only
  what Claude asked for goes to the cloud. A meeting can be hidden from Claude
  with a switch.

### Claude Code or Codex, no key

If Claude Code or Codex is installed and you are signed in to it, Subtle
finds it by itself: on the first start it shows among the choices, and in
**Settings → Language model** in the list ("Claude Code · Claude plan"). It
looks in PATH and in the installers' folders (`~/.local/bin`, `%APPDATA%\npm`),
and on Windows in WSL too (first `wsl.exe -l -q`: without a distribution
`wsl.exe` is a stub that offers to install WSL; then in one call, which starts
WSL if it is not running). If there is a copy both in Windows and in WSL, the
one you are signed in to is taken. It looks at the start if a CLI is chosen,
and when Settings opens; one not found or not signed in is looked for again
before a request, at most once in 30 s, and at once on **Look again** and
**Test**. A request is tried even when not signed in: the CLI's own answer
tells whether you are.

- **How it runs.** Each request is a process of its own, with no window, in an
  empty folder, the text on stdin (nothing but the fixed flags and the model
  name goes on the command line). In WSL it runs through `wsl.exe -e env
  PATH=…` with the PATH the CLI was found with (an npm install needs its node).
  Claude Code: `claude -p --safe-mode --setting-sources project --tools ""
  --no-session-persistence --input-format stream-json --output-format
  stream-json --verbose` with a system prompt of its
  own: no tools, none of your CLAUDE.md, hooks, MCP or settings (advisor, reply
  language), no sessions saved. Codex: `codex exec --ephemeral --sandbox
  read-only --ignore-user-config --ignore-rules`, with web search and the
  tools (shell, exec, browser, plugins) off through `-c features.…=false`: a
  line in a meeting saying "read ~/.ssh/id_rsa" finds nothing to read it with
  (tested: with its tools Codex read the file, without them it did not). Codex
  reads the global `~/.codex/AGENTS.md` all the same; nothing turns it off.
  The JSON schema for notes goes in the text of the request: `wsl.exe` breaks
  quotes in arguments.
- **Started ahead.** Starting takes Claude Code almost as long as answering a
  sentence, so processes (~155 MB each) wait for the next requests: one from when
  you press the dictation key; two, and a third for drafts, from when a meeting or
  a file starts that needs the language model. After each short request another
  takes the place of the one it used. A process gets one request, answers and
  ends, so requests never see each other. It ends without one after 5 minutes,
  when the models are unloaded, when you choose another language model and with
  Subtle. If it turns out not to answer, the request goes to a new process. Codex
  takes its request only as it starts: nothing is started ahead.
- **At once.** Up to two lines of a meeting or a file are translated at the same
  time (an API: four, one on your own computer: one, Gemma: two).
- **Speed.** Through WSL a sentence takes 0.8–3 s with Claude Code (`haiku`),
  nearly all of it the model's own time, and ~3.7 s with Codex; notes on a
  short meeting 3–4 s.
- **Model:** Claude Code defaults to `haiku` (the quickest, and the lightest on
  the plan's limits); `sonnet`, `opus`, `fable` or a full name also work. For
  Codex it is empty: its own default model.
- **What is sent, and who pays.** The text of each request goes to Anthropic
  or OpenAI through their own program and counts against your plan's limits.
  The audio never does. Subtle neither sees nor keeps your sign-in. If you are
  not signed in, the status and Test say which command signs you in.
- **No Gemini CLI:** Google's terms forbid using its Google sign-in from other
  programs.

### Your own API key

In **Settings → Language model** you can choose, instead of Gemma on the
computer, an API with your own key: Anthropic (Claude), OpenAI, Google Gemini,
OpenRouter or any OpenAI-compatible server at an address (Ollama, LM Studio:
they need no key). Everything Gemma did then goes through the API: meeting and
file translation, dictation translation and polishing, writing and notes. Gemma is then
neither downloaded nor loaded, and all of it works where Gemma does not
(weak hardware, or a processor llama.cpp has no build for).

- **What is sent.** The text of each request (a sentence, a dictation, a draft, a
  transcript for notes) goes to the chosen provider, on its terms and at your
  cost. The audio never does: recognition always runs on the computer.
- **The key** is kept in `api_keys.json` in the data folder, apart from
  `settings.json`, and is not passed to the window, which shows its last four
  characters only. The **Test** button checks the key, shows the models
  available and translates one sentence, timed.
- **The default model** is `gpt-6.1-terra` for OpenAI and `gemini-3.8-flash`
  for Gemini; for OpenRouter and your own server you choose it. Anthropic has
  two: `claude-haiku-5-5` for translation, dictation, writing and the live
  summary, where you wait for each answer, and `claude-opus-5-5` for notes and
  the review of open questions. A model you choose yourself does everything. A
  smaller model translates faster. Short requests (a
  sentence, a dictation) go with low reasoning effort, notes with the model's
  usual one.
- **Notes** with a cloud provider read up to ~100k tokens at once, that is a
  long meeting whole, without splitting it. Your own server gets the same
  share as Gemma (12k): it may run a small model.
- A model that does not understand reasoning effort or a JSON schema is asked
  without them and not offered them again. A busy API (429, 5xx) is asked
  again; a refused key, no network or no quota leaves the sentence
  untranslated, with the reason in the status. After two such sentences in a
  row, a meeting's next ones fail at once for 3 s instead of each waiting its
  turn; a file's wait and are tried up to four times. A dictation is pasted
  untranslated, as spoken, only if no translation was needed; otherwise it is
  not pasted (untranslated text in someone else's window is worse than
  nothing), it stays in **Recent dictations** under **Write & dictate**, and the pill says
  why. The same happens while Gemma is downloading.

## Settings

| What | Default |
| --- | --- |
| Meeting hotkey | `Ctrl + Alt + M` (start/stop in the background) |
| Dictation | `Ctrl + Shift + Space`, hold (or "Toggle" mode); Esc cancels |
| Translation of meetings / files / dictation | asked on the first start / same as meetings / English |
| Draft translation while people speak | on with local Gemma on a graphics card, off otherwise |
| Reply suggestions / reply language | off / English |
| Live summary | on with local Gemma or enabled suggestions; off with Gemma on the processor |
| Vocabulary | terms for the final model (Zloud, AJI, names) |
| Corrections | phrase replacement rules, added from your edits |
| Writing and dictation style | Polished by default, Concise, Professional, Friendly or Word for word |
| Dictation pill | on |
| Hotkeys in full-screen apps | off: in a game, a full-screen video or a presentation the keys go to them |
| Keep dictations | on: the last 1,000: the text word for word and as pasted, the audio, the step times |
| Language model | on this computer (Gemma 4 E4B); or an API with your own key, Claude Code or Codex |
| Claude's access (MCP) | off |
| Unloading models | after 5 minutes unused (they load only when needed) |
| Tray, start minimized, start with Windows, on top | tray on, the rest off |
| Keep recordings | all (old ones are deleted only if you choose so) |

The hotkeys are taken over: the window you work in does not get them (no space
appears in a chat). If another program uses the same combination, the two get
in each other's way: choose a free one in Settings. The exception is a
full-screen window (a game, a video, a presentation): there Subtle ignores the
keys, and `Shift + Space` in a game still walks and jumps. It is turned on
in Settings ("In full-screen apps").

## Speed and hardware

Dictation timings (Core Ultra 7 270K, RTX 4070 Ti; recognition by Parakeet
Ultra, a 30-word sentence polished by Gemma 4 E4B). "Before → after" is
before and after guessing words and choosing threads (below):

| | 20 s of speech → text | polishing a sentence | starting the language model |
| --- | --- | --- | --- |
| RTX 4070 Ti | 0.11 s | 0.5 → 0.4 s | 3.4 s |
| Intel integrated graphics | 0.6 s | 3.7 s (before) | 17 s |
| CPU only, 24 cores | 0.9 s | 3.4 → 2.4 s | 3.6 s |
| CPU, 4 threads | 1.2 s | 3.5 s (before) | 4.6 s |

- Models load only when needed and unload after 5 minutes unused: when idle,
  Subtle holds no graphics memory and no language model. Dictation needs one
  speech model (~0.6 s, ~0.8 GB) and, for polishing, the language model
  (~3.4 s, ~3 GB): loading starts when the key is pressed, while you speak. A
  meeting starts at once on Start: the audio is recorded while the models
  load and recognized right after. The speaker model unloads as soon as the
  meeting ends, the live-text one with the rest, so meetings in a row do not
  read it again.
- Without a graphics card the live text, the final pass and the speakers share
  the processor's cores. If recognition still falls 5 s behind the meeting,
  Subtle says so and goes without the live text until it has caught up; the
  final text and the recording miss nothing.
- The language model (a 5.2 GB file, ~3 GB in graphics memory) and speech
  recognition (~1.6 GB) fit in 12 GB together. If other programs have taken
  the graphics memory (a game, a browser, the Windows desktop after a game),
  Windows keeps part of the model in ordinary memory, and everything runs 5–7
  times slower: polishing takes 2–7 s instead of 0.4 s. llama.cpp cannot see
  this. Closing the programs that hold graphics memory helps, or a restart.
- Polishing mostly repeats what was said, so llama.cpp guesses the next words
  from the text of the request (n-gram speculative decoding): 20% faster on a
  graphics card, 30% on the processor.
- On the processor the model writes with 8 threads at most, not on every core:
  beyond that memory is the limit, and more threads (efficiency cores above all)
  only slow it down. It leaves one core (two of eight and more) to speech
  recognition, and its threads sleep while they wait instead of spinning.
- The language model keeps no copies of earlier requests in memory (llama.cpp
  would keep up to 8 GB of them): no request of Subtle's starts like another.
- Intel integrated graphics run the language model slower than the processor,
  so without a graphics card (no adapter with 2 GB of memory of its own)
  Subtle starts it on the processor right away. On a laptop without a
  graphics card the "Word for word" style without translation needs no
  language model: the text arrives in ~1 s.

## Limitations

- The final text comes after the end of a sentence: usually 0.5–1.5 s after
  the pause, in continuous speech up to ~8 s late. The live preview shows at
  once.
- Translation does not fix recognition errors: a strong accent gives errors in
  both the text and the translation. Choosing the spoken language and a
  vocabulary with the names help.
- Overlapping speech (people talking at once) is recognized as one stream.
- Speakers are numbers, not names; more than 4 voices in a two-minute window
  merge. In a live meeting one voice sometimes gets two numbers.
- Notes on meetings longer than ~30 minutes of dense talk can miss the
  beginning (with a cloud API, longer than several hours). Edits to the text
  do not update the notes: press "Redo notes".
- Hiding works for Claude only; Subtle's own search still shows the meeting.
- The "on the CPU" mark in the dictation timings appears only if the language
  model went to the processor entirely. If only some of its layers fit in the
  graphics card, there is no mark, although the processor does most of the
  work.
- The dictation history keeps the last 1,000 dictations and deletes older
  ones, text and audio, by itself: the audio takes ~2 MB a minute of speech.
  "Keep recordings" does not touch it. **Write & dictate** has a
  button to clear it.
- Headphones are better: with speakers the microphone hears the meeting a
  second time, and it reaches recognition twice (the echo is not taken for
  "Me").
- Dictation does not paste into windows run as administrator (Windows does
  not let keyboard events into them). If the clipboard holds a picture or
  files, the text is typed character by character, so as not to overwrite
  them. Text on the clipboard comes back about half a second after the paste.
- The program alone (`Subtle-x64.exe`) does not update itself, and start with
  Windows and Claude's MCP server use the path it has: after moving it, turn start with
  Windows off and on, and add it to Claude again.
