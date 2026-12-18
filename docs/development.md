# Building Subtle from source

Running it from source, the tests, the installers, updates and releases, and the site. For what the app does and how, see the [guide](guide.md).

## Running on Windows

You need Windows 10/11 and Python 3.12 (`py install 3.12`). Clone the
repository and start `run.cmd`. On the first start (and after
`requirements.txt` changes) it installs the dependencies into
`%LOCALAPPDATA%\subtle\venv`, then opens the window. The rest is as for the
installed app ("Install and the first start" in the [guide](guide.md), from the first start on): the models download, the
data goes to the same folder, and the app does not update itself.

## Ubuntu 24.04 (amd64)

Build the Debian package with Python 3.12 and pip on Linux or Windows.
The builder downloads hash-pinned Linux wheels. To reuse an existing
directory of those wheels, pass `--wheels DIRECTORY`. The app uses the
distribution's GTK 3 and WebKitGTK 4.1 bindings. Install on Ubuntu using apt
so it resolves the desktop, audio and FFmpeg dependencies.

```sh
python3 packaging/build_ubuntu.py
sudo apt install ./build/installers/subtle_*_amd64.deb
subtle --devices
subtle
```

For development on Ubuntu, start from the project folder instead.

```sh
sudo apt install python3-venv python3-gi gir1.2-gtk-3.0 gir1.2-webkit2-4.1 \
  gir1.2-ayatanaappindicator3-0.1 pulseaudio-utils ffmpeg libvulkan1 xdg-utils
python3 -m venv --system-site-packages .venv
.venv/bin/python -m pip install -r requirements.txt
./run.sh --devices
./run.sh
```

See the [Ubuntu guide](guide.md#ubuntu) for the local language model and
shortcuts. The tray uses Ayatana AppIndicator when the desktop has a host.
To verify a new package, try a call with a headset, check the selected
monitor and microphone separately, transcribe a file, and test the dictation
clipboard and tray actions on both X11 and Wayland.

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
a PR on Linux (`python -m pytest tests` without PyAudioWPatch, which is
Windows-only, and `cargo check` of the shell) and merges nothing: the owner
merges once the check passes. The build image is not checked there, and an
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

1. **The core** is built on its own OS: `python packaging/build_core.py`
   (Python 3.12) → `build/core/subtle-core/`. For Windows, with Python on
   Windows.
2. **The shell and the installer** are built in Docker; nothing is installed
   on the machine:

   ```
   docker build -f packaging/build.Dockerfile -t subtle-build packaging
   packaging/build-windows.sh     # → build/installers/Subtle_<version>_x64-setup.exe
   ```

   On the way the image builds `ffmpeg.exe` (`packaging/ffmpeg.sh`: FFmpeg
   under the LGPL, audio reading only, no GPL parts), and `build-windows.sh`
   puts it in the core and in `build/ffmpeg/` (the Files page takes it from
   there under `run.cmd`, or ffmpeg from PATH) and assembles `build/legal/`,
   the installer's `legal\`: `LICENSE.txt` (the GPL 3.0 from `LICENSE` with
   Subtle's notice), `THIRD-PARTY-NOTICES.txt` (FFmpeg, the core's Python part
   by the build's dist-info, the Rust crates by `cargo about`, the downloaded
   models), the LGPL/GPL texts and the source of the LGPL parts (FFmpeg,
   python-soxr with libsoxr; pynput is in the core as its own `.py` files).

   Windows: `Subtle_<version>_x64-setup.exe` installs for the current user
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
packaging/release.sh 0.4.0
```

The script builds the core on Windows and the installer in Docker, both from
what is committed (`git archive HEAD`), not from the working folder, signs the
installer and publishes it through `infra/subtle/publish.sh`. It asks for the
key's password at the very start and checks it with a test signature before
building. Then `packaging/github-release.sh` tags the commit `v<version>`,
pushes the tag (Settings → About → Source code leads there) and makes the
[GitHub release](https://github.com/muspelheim/subtle/releases): the installer,
its `.sig` and `SHA256SUMS`, with the commits since the last release as notes.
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
