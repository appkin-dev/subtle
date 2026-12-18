# Subtle

**Speak your language. Type in English.**

On Windows, hold `Ctrl + Shift + Space`, say it the way you'd say it at home, let go.
Polished English lands wherever your cursor is: Slack, Gmail, Jira, a pull
request. On a decent graphics card it takes about half a second, and the audio
never leaves your PC.

> 🎙 *"eh, dile a Marta que el informe se lo mando el viernes, no, mejor el jueves por la mañana"*
>
> ⌨ **Tell Marta I'll send her the report on Thursday morning.**

![Write and dictate in the same editor with a Russian draft and an editable English result](docs/images/writing.png)

**[Download for Windows](https://updates.subtle.appkin.dev/latest/Subtle-x64-setup.exe)** · [all releases](https://github.com/muspelheim/subtle/releases) · [subtle.appkin.dev](https://subtle.appkin.dev) · free and open source (GPL-3.0)

## Why it's different

- **Translated, not just transcribed.** Speak one of 32 languages, write in
  English or one of 35 others.
- **Polished on the way.** The "um"s, false starts and "at three, no, at four"
  are dropped, and you get "at four".
- **Fast.** `Pasted in 0.45 s · recognize 0.03 s · polish 0.38 s` on an RTX
  4070 Ti. A small pill at the bottom of the screen shows each step. It never
  takes the focus and it stays out of screen shares.
- **Yours.** Speech recognition always runs on your PC. Translation runs on
  your PC too: Gemma 4, through llama.cpp. If you'd rather, use your own API
  key, or the Claude Code or Codex you're already signed in to. There's no
  account to create and no Subtle cloud.
- **Free.** No tiers, no trial, no catch. GPL-3.0.

## Also in the box

- **Write & dictate.** Choose one output language, style and set of instructions for
  typing and speech. Combine both in a draft and press `Ctrl + Enter` to rewrite it.
  In other apps the dictation shortcut produces the finished text immediately.
- **Calls, live.** Zoom, Teams or Meet: every line appears as text with your
  translation under it and the speakers labelled, so you can keep up without
  asking them to repeat.
- **Notes that write themselves.** A few seconds after the call: the summary,
  the decisions, what you promised and what they promised. Click any item to
  jump to that moment in the recording.
- **Meeting summary and replies.** Follow a running recap while people talk.
  Turn on **Suggest replies** for two translated answers or ways to continue
  after you speak. Review open questions in History after the call.
- **Ask Claude about your meetings.** Turn on access over MCP, then ask "What
  did we decide about the release?" in Claude Desktop or Claude Code.
- **Files.** Drop in an interview or a recorded call and get a transcript with
  speakers and a translation, at the best quality.

<details>
<summary>Suggested replies during a call, recording review and language settings</summary>

![A translated question and two possible replies with Russian translations](docs/images/replies.png)
![A saved recording with the summary, open question and reply drafts](docs/images/reply-review.png)
![Live summary, reply language and translation settings](docs/images/replies-settings.png)

</details>

![A call in Subtle: each English line with its Spanish translation below](landing/assets/img/meeting.webp)

<details>
<summary>Shared writing preferences and language model settings</summary>

![Shared language, style and custom instructions above a dictated draft](docs/images/voice.png)
![Settings for choosing languages and where the language model runs](docs/images/writing-settings.png)

</details>

## Get it

1. **[Download](https://updates.subtle.appkin.dev/latest/Subtle-x64-setup.exe)**
   the installer, about 50 MB. You need Windows 10 or 11 (64-bit). A graphics
   card with Vulkan is recommended; without one, everything runs on the
   processor, more slowly.
2. **Run it.** The installer isn't code-signed yet, so SmartScreen may stop
   it: click **More info**, then **Run anyway**. It installs for your account
   only and doesn't ask for admin rights.
3. **Start Subtle.** The first start downloads the models (about 7 GB if you
   choose local translation) and asks two things: which language to translate
   into, and where translation runs.
4. **Hold `Ctrl + Shift + Space` and talk.**

Subtle updates itself. A headset works best: with speakers, your microphone
hears the call a second time.

## Ubuntu 24.04 LTS (amd64)

The [Ubuntu build instructions](docs/development.md#ubuntu-2404-amd64)
cover the desktop package and running from source. Subtle reads the selected
output monitor and microphone separately through PulseAudio or PipeWire.
Use **Write & dictate → Dictate to draft** to compose a message. The desktop
shortcut copies the finished text on Wayland and X11. See the [Ubuntu guide](docs/guide.md#ubuntu)
for local translation, keyboard shortcuts and tray support.

<details>
<summary>Ubuntu controls in the shared interface, previewed on Windows with WebView2</summary>

![Dictation controls for the Ubuntu desktop](docs/images/ubuntu.png)
![Ubuntu shortcut commands, tray options and login settings](docs/images/ubuntu-settings.png)

</details>

## Learn more

- **[The guide](docs/guide.md):** the first start, where your data lives,
  how recognition and translation work, Claude, your own API key, settings,
  speed and the known limits.
- **[Support](https://subtle.appkin.dev/support/):** the microphone, call
  audio, the graphics card and hotkeys.
- **[Building from source](docs/development.md):** running from source, the
  tests, the installers and releases.

## Source code and feedback

This repository is the source. Each release is tagged `v<version>`, and
**Settings › About › Source code** opens the tag of the version you're
running. Bug reports and ideas are welcome as
[issues](https://github.com/muspelheim/subtle/issues). You can also write to
hello@appkin.dev, or use **Settings › About › Send feedback**.

## Licence

Subtle is free software under the GNU GPL 3.0 or (at your option) any later
version ([`LICENSE`](LICENSE)). © 2026 Yauheni Padniuk (Appkin).

It is built on:
- [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp), the
  engine of [Handy](https://github.com/cjpais/Handy);
- [llama.cpp](https://github.com/ggml-org/llama.cpp) and Gemma 4.

The installer's `legal\` folder holds the licences of everything it ships,
and the source of its LGPL parts. The models download on the first start and
keep their own licences ([`docs/site-licenses/`](docs/site-licenses/)).
