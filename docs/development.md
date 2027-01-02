# Building Subtle from source

Running it from source, the tests, the installers, updates and releases, and the site. For what the app does and how, see the [guide](guide.md).

## What it is made of

Subtle is one Rust program (`app/`): the window, the tray, one running copy, start
with the computer and updates are [Tauri](https://tauri.app)'s; around them the core
(`app/src/controller.rs`) serves the page (`app/web/`, compiled into the program) on
127.0.0.1, and the window shows it. Light mode uses [TinyASR](https://github.com/dkaraush/tinyasr) (`tinyasr`) with the language packs listed in `app/src/light.rs`. High Quality speech recognition, voice activity and speakers use
[transcribe.cpp](https://github.com/handy-computer/transcribe.cpp) with ggml, linked in
(`transcribe-cpp`); the history is SQLite with full-text search (`rusqlite`, compiled
in); files are read in the program (`symphonia`), and only what it cannot read (Opus,
say) goes to an ffmpeg beside the program or on the PATH. The language model is
llama.cpp's `llama-server`, downloaded on first use and run as a process of its own, as
before.

The parts, by file (in `app/src`):

| | |
| --- | --- |
| `main.rs` | the command line: the app, `--browser`, `--file`, `--devices`, `--probe`, `mcp` |
| `shell.rs`, `update.rs` | the window, the tray, autostart, single instance, the updater |
| `controller.rs`, `server.rs` | the app behind the page, and the page's server (token, Host and Origin checked) |
| `asr.rs`, `pipeline.rs`, `diarize.rs`, `segmenter.rs`, `draft.rs` | two-pass recognition, a meeting, speakers, sentences, what is translated while it is said |
| `audio.rs`, `resample.rs` | devices (cpal: WASAPI with loopback on Windows), mixing, levelling, 16 kHz |
| `llm.rs`, `cloud.rs`, `harness.rs`, `translate.rs` | the language model: llama-server, an API, Claude Code or Codex |
| `notes.rs`, `replies.rs`, `writing.rs`, `dictation.rs` | notes, summaries and drafts, rewriting, dictation |
| `hotkeys.rs`, `keys_windows.rs`, `pill_windows.rs` | Windows' keyboard hook and typing, the dictation pill |
| `keys_other.rs`, `pill.rs`, `pulse.rs`, `capture.rs` | the same off Windows: global shortcuts, the shell's pill, PulseAudio, a Mac's tap |
| `borrowed.rs`, `overlay.rs` | everywhere: the clipboard lent to a paste and given back, what the pill shows |
| `store.rs`, `record.rs`, `files.rs`, `mcp.rs` | the database, recordings, files, Claude's MCP server |

The window is made when it is first shown: started hidden (`--hidden`, "Start
minimized"), Subtle runs without a webview and its processes. `show` in `shell.rs` is
the only way to it, and makes it on a thread of its own, since on Windows a webview made
inside an event handler never comes up. WebView2 does not notice that its window is
hidden or minimized either: `page_seen` tells it, or the page would go on drawing.

## Building it

On Windows 10/11 it takes [Rust](https://rustup.rs) and Visual Studio 2022 or later (or
its Build Tools) with **Desktop development with C++** and its **C++ CMake tools**
(they bring CMake and Ninja). Then, in PowerShell:

```
packaging\build-windows.ps1
```

The first time it builds transcribe.cpp with ggml from the source the `transcribe-cpp-sys`
crate carries (`packaging\build-transcribe.ps1`, into `app\target\transcribe`, a few
minutes), then Subtle itself: `build\installers\Subtle_<version>_x64.exe`, one program to
run from anywhere. Windows 10 and 11 have the WebView2 it shows its page with. Its data
goes to `%LOCALAPPDATA%\io.github.muspelheim.subtle`, as the installed app's.

transcribe.cpp is built apart from cargo (and found through `TRANSCRIBE_DIR`) because its
crate's own build goes through a short NTFS junction, which some machines' file system
filters break (CMake then finds no file it just wrote). It is built for any x64 processor
with AVX2 (2013 on); `-Native` tunes it to this one's. **GPU:** with the
[Vulkan SDK](https://vulkan.lunarg.com/sdk/home#windows) installed,
`packaging\build-windows.ps1 -Vulkan` puts recognition on the graphics card too; without
it, recognition runs on the processor (the language model, llama-server, uses the GPU
either way).

For development, `packaging\cargo.ps1` runs cargo with that environment:

```
packaging\cargo.ps1 run                      the app (a debug build, with a console)
packaging\cargo.ps1 run -- --browser         the same interface in a browser (prints its address)
packaging\cargo.ps1 test                     the unit tests
```

A debug build does not update itself. `SUBTLE_DATA_DIR` puts the data folder elsewhere
(a test, a second copy).

On Linux, with CMake, a C++ compiler and Tauri's libraries (as `packaging/linux.Dockerfile`
installs them), `cargo build` in `app/` builds transcribe.cpp itself; `--features vulkan`
with Vulkan's headers and `glslc`. On a Mac, with Xcode's command line tools and CMake, the
same, on Metal.

## Console mode

```
subtle --browser            the same interface in a browser (prints the address; --port N)
subtle --devices            the audio devices (* marks the defaults)
subtle --probe 5            5 s from the speakers and the microphone: how much sound came in
subtle --file talk.wav --final tinyasr --lang en-US --to off    Light mode with a fixed speech language
subtle --file talk.wav      run a recording as a meeting (--lang de-DE, --to ru|off, --final Qwen3-ASR-1.7B, --vocab "A,B", --fast)
subtle mcp                  Claude's MCP server on stdin/stdout
subtle --quit               the Subtle that runs saves a running meeting and quits
```

## Tests

```
packaging\cargo.ps1 test       (Windows)
cargo test                     (in app/, elsewhere)
```

The unit tests cover what can be checked without devices or models: sentences and joining,
clean-up and corrections, languages, settings, the notes' checks and parts, the store's
reading back, transcripts, translation answers, the MCP protocol, resampling, the WAV
writer, reading files, hotkeys, the pill. With the models downloaded, `subtle --file` runs
a recording through the whole pipeline.

## Dependency updates

Dependabot proposes updates once a week (`.github/dependabot.yml`): Cargo's, the build
images and the actions, minor and patch versions in one PR per ecosystem. It proposes a
package version only once it is 7 days old (a major one 30), an image or action version
after 7 days whatever it is; security updates come at once.
`.github/workflows/dependabot.yml` checks such a PR on Linux (`cargo test`, which builds
transcribe.cpp too) and merges nothing: the owner merges once the check passes. The build
images are not checked there, and an update does not check the Windows build: releasing a
version does. Nothing else runs on GitHub.

## Installers

### Windows

```
packaging\build-windows.ps1 -Installer [-Vulkan]
```

Besides the program it builds `build\installers\Subtle_<version>_x64-setup.exe` with
`cargo tauri build` (tauri-cli and cargo-about are installed if missing) and gathers
`build\legal` (`packaging/legal.sh`, in Git's bash), which the installer puts in
`legal\`: `LICENSE.txt` (the GPL 3.0 from `LICENSE` with Subtle's notice) and
`THIRD-PARTY-NOTICES.txt` (the Rust crates compiled in, transcribe.cpp and ggml among
them, by `cargo about`, and the downloaded models).

`Subtle_<version>_x64-setup.exe` installs for the current user into
`%LOCALAPPDATA%\Subtle`; the data goes to `%LOCALAPPDATA%\io.github.muspelheim.subtle`
(on the first start the old `%LOCALAPPDATA%\subtle` moves there, except run.cmd's venv).
Until it is signed, SmartScreen asks for "More info → Run anyway". Before copying, the
installer asks the running Subtle to quit (`Subtle.exe --quit`: it saves a meeting in
progress, up to 2 minutes), then ends whatever still runs from its folder (Claude
Desktop's MCP server `Subtle.exe mcp`: restart Claude Desktop after an update), and
removes what a version up to 0.5.0 (a shell, `subtle-app.exe`, around a Python core) left:
`subtle-app.exe` and `core\`. That version knew no `--quit`: its shell is ended, and its core
saves a meeting in progress by itself.

### Linux

All of it in Docker, on Ubuntu 22.04: what is built there runs on any Linux as new
or newer (glibc 2.35).

```
docker build -f packaging/linux.Dockerfile -t subtle-build-linux packaging
packaging/build-linux.sh       # → build/installers/Subtle_<version>_amd64.AppImage and .deb
```

Recording needs PulseAudio's `pactl` and `parec` (pulseaudio-utils), there on any desktop
with PulseAudio or PipeWire.

### Mac

On a Mac, for its own kind of processor. It takes Xcode's command line tools
(`xcode-select --install`), CMake (`brew install cmake`) and [Rust](https://rustup.rs):

```
packaging/build-macos.sh       # → build/installers/Subtle_<version>_<arch>.dmg and .app.tar.gz
```

Without a Developer ID certificate (`SUBTLE_SIGN_IDENTITY`, and
`SUBTLE_NOTARY_PROFILE` for Apple to notarize it, with `SUBTLE_NOTARY_KEYCHAIN` if
the profile is not in the default keychain) the app is signed ad hoc: it runs
on the Mac that built it, others stop it until they are told otherwise, and
**macOS forgets its permissions with every build**: remove Subtle from Privacy &
Security → Accessibility and add it again.

To check a build on a Mac:

1. Open the `.dmg`, drag Subtle onto Applications, start it.
2. Start a meeting and play any video: macOS asks for the microphone and for system
   audio; with both allowed, stop, start again, and what plays and what you say
   become text (yours under "Me").
3. Allow Accessibility. In TextEdit hold `Ctrl + Shift + Space` and speak: the pill
   shows at the bottom, TextEdit keeps the focus, the text lands in it.
4. Close the window and click the icon in the Dock: it comes back. Quit from the
   menu bar's icon while a meeting records: the meeting is in History afterwards.

The Linux and Mac parts of the Rust port (PulseAudio through `pactl`/`parec`, the desktop's
global shortcuts, a Mac's tap in the same process) build, and their MCP server answers, but
recording, dictation and the window were checked on Windows only: check them there by hand
before a release.

## Updates and releases

The installed app checks `https://updates.subtle.appkin.dev/latest.json` (the
`endpoints` in `app/tauri.conf.json`) 20 s after the start, then every hour and
on Settings → Updates → Check now. It downloads a new version at once and
installs it when nothing is going on: no meeting, dictation, file or notes (on
Windows the installer runs silently and the app restarts by itself). If the
installer does not start, the app goes on in its own version, says why in
Settings and does not try that version again by itself, only on Check now (the remembered failure is `update-failed.json`
in the data folder). A file is accepted only with a signature by the key in
`app/updater.pub` that names that very version (`requireSignedVersion`), so an
old signed build cannot be passed off under a new number. The bucket and the
address are described in the `infra` repository (`subtle/`).

The signing key is the owner's: `~/.config/subtle/updater.key`, with a
password, and nowhere else. To make it, once:

```
mkdir -p ~/.config/subtle && docker run --rm -it --user "$(id -u):$(id -g)" -e HOME=/tmp \
  -v ~/.config/subtle:/keys subtle-build cargo tauri signer generate -w /keys/updater.key
```

Its public part (`updater.key.pub`, one line) goes into `app/updater.pub` and
into `subtle/updater.pub` of the `infra` repository. While that holds a
placeholder, the build does not update itself and says so in Settings. On Windows
only the installed Subtle updates itself (the setup leaves `uninstall.exe` beside
it): the program alone would install a second Subtle from the update's setup.

To release a version: raise `version` in `app/tauri.conf.json` and
`app/Cargo.toml`, commit, then

```
packaging/release.sh 0.6.0
```

The script builds Windows' installer and program on Windows (`packaging/build-windows.ps1
-Installer -Vulkan`, from WSL through PowerShell: Visual Studio's C++ tools and the Vulkan
SDK must be there) and Linux's packages in Docker, all from what is committed (`git archive
HEAD`), not from the working folder, signs them and publishes them through
`infra/subtle/publish.sh`. For the Mac, build the
same commit there first and put the files (`.dmg`, `.app.tar.gz`, `.commit`) into
`build/mac/` here; without them the version is not for the Mac. It asks for the
key's password at the very start and checks it with a test signature before
building. Then `packaging/github-release.sh` tags the commit `v<version>`,
pushes the tag (Settings → About → Source code leads there) and makes the
[GitHub release](https://github.com/appkin-dev/subtle/releases): every system's
files under names without the version (`Subtle-x64-setup.exe`, and `Subtle-x64.exe`, the
program alone), so that
`releases/latest/download/<name>` is always the latest one and the Download
links point there, their `.sig` and `SHA256SUMS`, with the commits since the last release as notes.
With `--no-publish` it stops after signing, in `build/release/<version>/`; then
`infra/subtle/publish.sh <version> build/release/<version>` and
`packaging/github-release.sh <version>` publish it.

Publishing needs the owner's signing key and the `infra` repository, so only
the owner can release to `updates.subtle.appkin.dev`. An installer you build
yourself is not signed for the updater, and the setup is not code-signed.
Note that a release build keeps the key in `app/updater.pub` and the address
in `app/tauri.conf.json`, so as it is it checks the official address and
replaces itself with a newer official version. To stop that, put a line
starting with `PLACEHOLDER` in `app/updater.pub` (the app then says in
Settings that the build has no update key); to update from your own server,
put your own key there and your address in `app/tauri.conf.json`.

## Site

`landing/` is the site subtle.appkin.dev: finished pages with no build step,
published by `subtle/publish-site.sh` from the `infra` repository. The footer
of every page (and of the licences page waiting in `docs/site-licenses/`)
carries the "by Appkin" block: who makes Subtle and what other apps the
studio has. Its markup sits between `<!-- appkin:by -->` and
`<!-- /appkin:by -->`, its styles in `landing/assets/appkin-by.css`; both are
taken from appkin.dev as they are and never edited by hand, and only the
`--appkin-*` variables in `landing/assets/site.css` fit the block to the
site's colours. When Appkin gets a new app or the block changes, update it:

```
packaging/sync-appkin.sh
```

The script downloads https://appkin.dev/embed/by-appkin/subtle.html and
https://appkin.dev/embed/by-appkin.css and, if both arrived, puts them in place
of the block in every page and of the style file; if either did not download,
it changes nothing. Then look at the pages and commit.
