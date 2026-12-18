# Building Subtle from source

Running it from source, the tests, the installers, updates and releases, and the site. For what the app does and how, see the [guide](guide.md).

## Running it

On Windows 10/11, with Python 3.12 (`py install 3.12`): clone the
repository and start `run.cmd`. On the first start (and after
`requirements.txt` changes) it installs the dependencies into
`%LOCALAPPDATA%\subtle\venv`, then opens the window. The rest is as for the
installed app ("Install and the first start" in the [guide](guide.md), from the first start on): the models download, the
data goes to the same folder, and the app does not update itself.

On Linux and the Mac the window is the shell's (`app/`): build the app ("Installers"
below), or run the core alone and open its page in a browser (on a Mac that records
nothing: the shell does):

```
pip install -r requirements.txt && python -m subtle --browser
```

## Console mode

```
run.cmd --browser            the same interface in a browser (prints the address), if the window does not open
run.cmd --devices            the audio devices (* marks the defaults)
run.cmd --probe 5            5 s from the headphones and the microphone: how much sound came in
run.cmd --file talk.wav      run a WAV as a meeting (--lang de-DE, --to ru|off, --final Qwen3-ASR-1.7B, --vocab "A,B")
run.cmd --classic            the old minimal window
```

## Tests

```
python -m pytest tests
```

## Dependency updates

Dependabot proposes updates once a week (`.github/dependabot.yml`): pip, the
Rust shell, the build image and the actions, minor and patch versions in one
PR per ecosystem. It proposes a package version only once it is 7 days old (a
major one 30), an image or action version after 7 days whatever it is;
security updates come at once. `.github/workflows/dependabot.yml` checks such
a PR on Linux (`python -m pytest tests`, and `cargo check` of the shell) and
merges nothing: the owner merges once the check passes. The build images are
not checked there, and an
update does not check the Windows build: releasing a version does. Nothing
else runs on GitHub.

## Installers

The app is a Tauri shell (`app/`: the window, the tray, a single instance,
start with Windows, the installer) around a Python core (`subtle-core --core`,
built with PyInstaller). The shell starts the core and shows the page the core
serves on 127.0.0.1; the core writes lines of JSON to it on stdout (`ready`,
`status`, `settings`), and it writes to the core's stdin (`toggle_meeting`,
`quit`). If the core does not start, the shell shows why (its last lines of
stderr) and, if a newer version is out, offers to install it: the next version
mends a broken one. Development builds (debug, or `SUBTLE_CORE`) do not
update.

What differs between systems is in a file of each: `subtle/audio_*.py` (recording),
`subtle/keys_*.py` (hotkeys and typing) and `subtle/system.py`. Off Windows the
shell draws the dictation pill (`app/src/pill.rs`, told what to show by the core's
`pill` lines), and on a Mac it records too (`app/src/capture.rs`), since the
permissions are the app's.

Every build puts an FFmpeg of its own in the core (`packaging/ffmpeg.sh`: under the
LGPL, audio reading only, no GPL parts) and assembles `build/legal/`
(`packaging/legal.sh`), which is installed beside the core: `LICENSE.txt` (the
GPL 3.0 from `LICENSE` with Subtle's notice), `THIRD-PARTY-NOTICES.txt` (FFmpeg,
the core's Python part by the build's dist-info, the Rust crates by `cargo about`,
the downloaded models), the LGPL/GPL texts and the source of the LGPL parts
(FFmpeg, python-soxr with libsoxr; pynput on Windows and python-xlib on Linux are
in the core as their own `.py` files).

### Windows

1. **The core**, with Python 3.12 on Windows: `python packaging/build_core.py`
   → `build/core/subtle-core/`.
2. **The shell and the installer** are built in Docker; nothing is installed
   on the machine:

   ```
   docker build -f packaging/build.Dockerfile -t subtle-build packaging
   packaging/build-windows.sh     # → build/installers/Subtle_<version>_x64-setup.exe
   ```

   `ffmpeg.exe` goes to `build/ffmpeg/` too: the Files page takes it from
   there under `run.cmd`, or ffmpeg from PATH.

   `Subtle_<version>_x64-setup.exe` installs for the current user
   into `%LOCALAPPDATA%\Subtle`; the data goes to
   `%LOCALAPPDATA%\io.github.muspelheim.subtle` (on the first start the old
   `%LOCALAPPDATA%\subtle` moves there, except the venv for `run.cmd`). Until
   it is signed, SmartScreen asks for "More info → Run anyway". Before copying,
   the installer closes Subtle, waits for the core to save a meeting in
   progress (up to 2 minutes), ends whatever still runs from `core\` (Claude
   Desktop's MCP server `subtle-core mcp`: restart Claude Desktop after an
   update) and erases `core\` entirely, so no files of the previous version
   stay beside the new ones. It erases it only if it really is Subtle's
   (`core\subtle-core.exe`).

### Linux

All of it in Docker, on Ubuntu 22.04: what is built there runs on any Linux as new
or newer (glibc 2.35).

```
docker build -f packaging/linux.Dockerfile -t subtle-build-linux packaging
packaging/build-linux.sh       # → build/installers/Subtle_<version>_amd64.AppImage and .deb
```

It replaces the core in `build/core/subtle-core` with Linux's.

### Mac

On a Mac, for its own kind of processor. It takes Xcode's command line tools
(`xcode-select --install`), [Rust](https://rustup.rs) and
[uv](https://docs.astral.sh/uv):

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
5. Record a meeting with a headset that has a microphone as the output: what it
   plays becomes text, not what its microphone hears. With AirPods as both, which
   change their format as the microphone opens, both sides go on.
6. Dictate with the Russian keyboard layout on, and with Dvorak: the text lands.
7. Lock the screen with `Ctrl + Cmd + Q`, unlock it, and press `Shift + Space` in a
   text field: it types a space, and dictation does not start.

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
placeholder, the build does not update itself and says so in Settings.

To release a version: raise `version` in `app/tauri.conf.json` and
`app/Cargo.toml`, commit, then

```
packaging/release.sh 0.5.0
```

The script builds the core on Windows, its installer and Linux's packages in Docker,
all from what is committed (`git archive HEAD`), not from the working folder, signs
them and publishes them through `infra/subtle/publish.sh`. For the Mac, build the
same commit there first and put the files (`.dmg`, `.app.tar.gz`, `.commit`) into
`build/mac/` here; without them the version is not for the Mac. It asks for the
key's password at the very start and checks it with a test signature before
building. Then `packaging/github-release.sh` tags the commit `v<version>`,
pushes the tag (Settings → About → Source code leads there) and makes the
[GitHub release](https://github.com/appkin-dev/subtle/releases): every system's
files under names without the version (`Subtle-x64-setup.exe`), so that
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
