"""python -m subtle              the app window (meetings, dictation, files)
python -m subtle --core       the app without a window, driven by Subtle's shell (app/)
python -m subtle --browser    the same UI in your browser: prints its address
python -m subtle --classic    the old minimal window
python -m subtle --file a.wav  run a WAV through the same pipeline, print to the console
python -m subtle --devices     list capture devices
python -m subtle --probe 5     capture 5 s from the default speakers + mic, report levels
"""

from __future__ import annotations

import argparse
import sys
import time

from . import asr, models as catalog, translate


def main() -> int:
    ap = argparse.ArgumentParser(prog="subtle")
    ap.add_argument("--file", help="16-bit WAV to transcribe instead of a live device")
    ap.add_argument("--fast", action="store_true", help="with --file: don't pace in real time")
    ap.add_argument("--lang", default=None, help="speech locale, e.g. de-DE (default: auto)")
    ap.add_argument("--to", default="ru", help="target language code, 'off' to only transcribe")
    ap.add_argument("--backend", default="auto", help="auto | vulkan | cpu")
    ap.add_argument("--final", default=None, help="final-pass model id (default: parakeet-ultra)")
    ap.add_argument("--vocab", default="", help="comma-separated terms for the final pass")
    ap.add_argument("--devices", action="store_true")
    ap.add_argument("--core", action="store_true", help="no window: the shell (app/) shows the UI")
    ap.add_argument("--browser", action="store_true", help="serve the UI and print its address, no window")
    ap.add_argument("--port", type=int, default=0, help="with --browser: a fixed port")
    ap.add_argument("--hidden", action="store_true", help="start in the tray")
    if sys.platform.startswith("linux"):
        commands = ap.add_mutually_exclusive_group()
        commands.add_argument("--toggle-meeting", action="store_true", help="Ubuntu desktop shortcut")
        commands.add_argument("--toggle-dictation", action="store_true", help="Ubuntu desktop shortcut")
    ap.add_argument("--classic", action="store_true", help="the old tkinter window")
    ap.add_argument("--probe", type=float, metavar="SECONDS")
    args = ap.parse_args()

    try:  # before anything writes to the data folder (the log does)
        catalog.migrate_data()
    except RuntimeError as e:
        return _cannot_start(args, str(e))
    if args.core:
        return run_core(args)
    if sys.platform == "win32" and sys.stdout:  # pythonw has no stdout
        sys.stdout.reconfigure(encoding="utf-8")
    if sys.executable.lower().endswith("pythonw.exe"):  # no console, even if it got console handles
        _log_to_file()
    if args.devices:
        return list_devices()
    if args.probe:
        return probe(args.probe)
    if args.file:
        return run_file(args)
    if args.classic:
        from .app import run_app

        return run_app(backend=args.backend)
    return run_ui(args)


def _cannot_start(args, message: str) -> int:
    """Say why the app did not start, where its user will see it."""
    if args.core:
        import json

        print(json.dumps({"type": "error", "kind": "in_use", "message": message}), flush=True)
    elif sys.executable.lower().endswith("pythonw.exe"):
        from .system import alert

        alert(message)
    else:
        print(message, file=sys.stderr)
    return 1


def _log_to_file() -> None:
    """pythonw has no console: send errors, with tracebacks, to subtle.log."""
    import faulthandler
    import threading
    import traceback

    from .models import data_dir

    path = data_dir() / "subtle.log"
    path.parent.mkdir(parents=True, exist_ok=True)
    log = open(path, "a", encoding="utf-8", buffering=1)
    log.write(f"\n--- Subtle started {time.strftime('%Y-%m-%d %H:%M:%S')}\n")
    sys.stdout = sys.stderr = log  # uncaught exceptions in the main thread land here too
    threading.excepthook = lambda a: traceback.print_exception(a.exc_type, a.exc_value, a.exc_traceback, file=log)
    faulthandler.enable(log, all_threads=True)  # a crash in native code: which Python code was running


def run_core(args) -> int:
    """The app without a window, for Subtle's shell, which shows the UI, the tray
    and the dialogs and starts with the computer. Its stdout carries JSON lines to
    the shell: {"type": "ready", "url", "settings", "status"} once it serves, then
    every "status" and "settings" event ({"type": "error", "message"} if it cannot
    start; "kind": "in_use" when something else holds what it needs), {"type": "idle", "idle", "id"} when asked, {"type": "check_updates"} when the
    user asks for that, {"type": "show"} when another launch wants the window. Its stdin,
    JSON lines from the shell: {"call": "toggle_meeting"}, {"call": "idle", "id"} (may an
    update install now?), {"call": "update", "state"} (the
    shell's updater, shown in Settings), {"call": "quit"}; stdin closing (the shell is
    gone) quits too. Quitting saves a running meeting first. Everything else it prints
    goes to subtle.log."""
    import json
    import os
    import threading

    shell = os.fdopen(os.dup(sys.stdout.fileno()), "w", encoding="utf-8", buffering=1)
    sending = threading.Lock()
    gone = threading.Event()  # the shell's end of the pipe closed: nobody reads any more

    def send(message: dict) -> None:
        with sending:
            if gone.is_set():
                return
            try:
                shell.write(json.dumps(message, ensure_ascii=False) + "\n")
                shell.flush()
            except (OSError, ValueError):  # quitting must still save the meeting
                gone.set()

    _log_to_file()
    for fd in (1, 2):  # what native code prints goes to the log too, never onto the shell's pipe
        os.dup2(sys.stdout.fileno(), fd)
    try:
        from .controller import Controller
        from .hotkeys import Hotkeys
        from .overlay import Overlay
        from .server import Server
        from .system import claim_instance

        # One Subtle per user: a second (run.cmd) asks this one to show its window.
        if not claim_instance(lambda: send({"type": "show"})):
            send({"type": "error", "kind": "in_use", "message": "Another Subtle is running, or still saving "
                  "its last meeting: quit it (its tray icon, Quit) or wait a moment, and start again"})
            return 1
        controller = Controller(args.backend)
        controller.set_autostart = lambda enabled: None  # the shell's: it starts with the computer
        controller.check_updates = lambda: send({"type": "check_updates"})  # the shell updates the app
        controller.listeners.append(lambda e: e["type"] in ("status", "settings") and send(e))
        server = Server(controller, port=args.port)
        server.start()
        hotkeys = Hotkeys(controller)
        hotkeys.start()
        overlay = Overlay()  # dictation happens in other apps: the pill shows there
        overlay.start()
        hotkeys.dictation.on_level = overlay.level
        controller.listeners.append(lambda e: overlay.on_event(e, bool(controller.settings["dictation_overlay"])))
        controller.boot()
    except Exception as e:
        import traceback

        traceback.print_exc()
        send({"type": "error", "message": f"{type(e).__name__}: {e}"})
        return 1
    from .models import data_dir

    send({"type": "ready", "url": server.url, "settings": controller.settings.snapshot(),
          "status": controller.status(), "log": str(data_dir() / "subtle.log")})
    try:
        for line in sys.stdin.buffer:  # UTF-8 from the shell, whatever Windows' code page
            try:
                message = json.loads(line.decode("utf-8", "replace"))
            except ValueError:
                continue
            call = message.get("call") if isinstance(message, dict) else None
            if call == "quit":
                break
            if call == "toggle_meeting":
                threading.Thread(target=controller.toggle_meeting, daemon=True).start()
            elif call == "idle":
                send({"type": "idle", "idle": not controller.busy(), "id": message.get("id")})
            elif call == "update":
                controller.set_update(message.get("state") or {})
    finally:
        overlay.stop()
        hotkeys.stop()
        controller.shutdown()
    return 0


def run_ui(args) -> int:
    try:
        return _run_ui(args)
    except Exception as e:
        if args.browser:  # a console app: the traceback says it
            raise
        import traceback  # the window app has no console: say it, don't just vanish

        from .models import data_dir
        from .system import alert

        traceback.print_exc()
        if sys.platform.startswith("linux"):
            alert(f"Subtle could not start. Check the GTK and WebKitGTK dependencies. "
                  f"Run subtle --browser to open the interface in a browser.\n{type(e).__name__}: {e}")
            return 1
        alert(f"Subtle could not start:\n{type(e).__name__}: {e}\n\n"
              f"Details: {data_dir() / 'subtle.log'}\n"
              "The same interface in a browser: run.cmd --browser")
        return 1


def _run_ui(args) -> int:
    import threading

    if sys.platform.startswith("linux") and not args.browser:
        from .ubuntu import run

        return run(args)

    from .controller import Controller
    from .server import Server
    from .system import claim_instance

    controller = Controller(args.backend)
    if not args.browser and not claim_instance(lambda: controller.show_window()):
        return 0  # another Subtle is running: it shows its window
    server = Server(controller, port=args.port)
    server.start()
    controller.boot()
    if args.browser:
        print(server.url, flush=True)
        try:
            threading.Event().wait()
        except KeyboardInterrupt:
            pass
        controller.shutdown()
        return 0
    from .window import run

    run(controller, server, hidden=args.hidden)
    return 0


def list_devices() -> int:
    from .audio import list_devices as devices

    found, default, mic = devices()
    for d in found:
        mark = "*" if d.index in (default, mic) else " "
        print(f"{mark} [{d.index:2}] {d.label}  ({d.channels} ch, {d.rate} Hz)")
    return 0


def probe(seconds: float) -> int:
    """Capture from the default speakers and their mic, as a session would; keep nothing."""
    import numpy as np

    from .audio import DeviceCapture, Mixer, list_devices as devices

    found, default, mic_index = devices()
    speakers = next((d for d in found if d.index == default), None)
    mic = next((d for d in found if d.index == mic_index), None)
    if speakers is None:
        print("No default speakers found; see --devices")
        return 1
    parts = {"meeting": [], "mic": [], "mixed": []}
    def tap(name, make):
        return lambda feed: make(lambda pcm: (parts[name].append(pcm), feed(pcm)))
    cap = Mixer(tap("meeting", lambda f: DeviceCapture(speakers, f)),
                tap("mic", lambda f: DeviceCapture(mic, f)), parts["mixed"].append) if mic \
        else DeviceCapture(speakers, parts["mixed"].append)
    cap.start()
    time.sleep(seconds)
    cap.stop()
    for name, label in (("meeting", speakers.label), ("mic", mic.label if mic else "-"), ("mixed", "")):
        pcm = np.concatenate(parts[name]) if parts[name] else np.zeros(0, np.float32)
        rms = float(np.sqrt(np.mean(pcm**2))) if len(pcm) else 0.0
        print(f"{name:7} {len(pcm) / asr.SAMPLE_RATE:5.1f}s  RMS {rms:.4f}  {label}")
    if not parts["meeting"]:
        print("No meeting buffers: WASAPI loopback is silent while nothing is playing.")
    return 0


def run_file(args) -> int:
    from .audio import FileCapture
    from .pipeline import LiveSession

    target = None if args.to == "off" else args.to
    if target and (problem := translate.prepare()):
        print(f"translation off: {problem}")
        target = None
    t0 = time.monotonic()
    models = asr.Models(args.final or catalog.DEFAULT_FINAL, args.backend)
    print(f"models on {models.backend}, final pass: {models.final_id}, "
          f"loaded in {time.monotonic() - t0:.1f}s")
    pending: dict[int, float] = {}
    said: dict[int, list] = {}  # sentence id -> [speaker, text]

    def on_event(kind, *a):
        stamp = f"{time.monotonic() - start:6.2f}s"
        if kind == "sentence":
            sid, text, lang = a
            said[sid] = [None, text]
            pending[sid] = time.monotonic()
            print(f"{stamp}  [{lang or '?'}] {text}", flush=True)
            if not target:
                pending.pop(sid)
        elif kind == "translation":
            sid, text, err = a
            took = time.monotonic() - pending.pop(sid)
            print(f"{stamp}   -> {text or err or '(same language)'}  (+{took:.2f}s)", flush=True)
        elif kind == "speaker":
            sid, number = a
            said[sid][0] = number
            print(f"{stamp}   #{sid} was said by speaker {number}", flush=True)
        elif kind == "error":
            print(f"{stamp}  ERROR {a[0]}", flush=True)

    session = LiveSession(
        models,
        lambda feed: FileCapture(args.file, feed, fast=args.fast),
        args.lang,
        target,
        on_event,
        vocabulary=[t.strip() for t in args.vocab.split(",") if t.strip()],
    )
    start = time.monotonic()
    session.start()
    session.source.done.wait()
    session.stop()
    deadline = time.monotonic() + 60
    while pending and time.monotonic() < deadline:
        time.sleep(0.05)
    print(f"done in {time.monotonic() - start:.1f}s\n")
    for speaker, text in said.values():
        print(f"Speaker {speaker or '?'}: {text}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
