"""`python -m subtle --core`: the shell's side of the pipe."""

import json
import os
import subprocess
import sys
from pathlib import Path

from subtle import models

ROOT = Path(__file__).resolve().parents[1]
# The core as the shell starts it, without hotkeys (no keyboard here) and without
# downloads (boot fetches the models).
START = """
import sys
import subtle.controller as c, subtle.hotkeys as h, subtle.system as system
system.INSTANCE_PORT = int(sys.argv[1])  # never a real Subtle's
c.Controller.boot = lambda self: None
class Keys:
    def __init__(self, controller): self.dictation = type("D", (), {"on_level": None})()
    def start(self): pass
    def stop(self): pass
h.Hotkeys = Keys
sys.argv = ["subtle", "--core"]
from subtle.__main__ import main
sys.exit(main())
"""


def free_port() -> int:
    import socket

    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def core(port=None):
    env = {**os.environ, "PYTHONPATH": str(ROOT)}  # HOME too is conftest's
    return subprocess.Popen([sys.executable, "-c", START, str(port or free_port())], stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, env=env, text=True, encoding="utf-8")


def test_it_says_where_it_serves_and_quits_when_asked():
    p = core()
    ready = json.loads(p.stdout.readline())
    assert ready["type"] == "ready" and ready["url"].startswith("http://127.0.0.1:")
    assert ready["settings"]["tray"] is True and ready["status"]["recording"] is False
    p.stdin.write(json.dumps({"call": "quit"}) + "\n")
    p.stdin.flush()
    assert p.wait(timeout=20) == 0
    assert p.stdout.read() == ""  # nothing but messages on the shell's pipe
    assert "Subtle started" in (models.data_dir() / "subtle.log").read_text()


def test_the_shell_going_away_quits_it():
    p = core()
    assert json.loads(p.stdout.readline())["type"] == "ready"
    p.stdin.close()  # the shell died: its end of the pipe closes
    assert p.wait(timeout=20) == 0


def test_it_says_when_an_update_may_install_and_shows_the_updater():
    p = core()
    assert json.loads(p.stdout.readline())["type"] == "ready"
    for message in ({"call": "idle", "id": 7}, {"call": "update", "state": {"state": "ready", "version": "0.2.0"}}):
        p.stdin.write(json.dumps(message) + "\n")
    p.stdin.flush()
    assert json.loads(p.stdout.readline()) == {"type": "idle", "idle": True, "id": 7}  # nothing runs
    p.stdin.close()
    assert p.wait(timeout=20) == 0


def test_a_shell_that_died_reads_nothing_and_quitting_still_works():
    """The shell killed (Task Manager, an installer): both pipes close. What the
    core still sends on its way out (a meeting's last status) must not stop it."""
    import urllib.parse
    import urllib.request

    p = core()
    ready = json.loads(p.stdout.readline())
    p.stdout.close()
    url = urllib.parse.urlparse(ready["url"])
    base = f"{url.scheme}://{url.netloc}"
    request = urllib.request.Request(base + "/api/settings", json.dumps({"changes": {"on_top": True}}).encode(),
                                     {"Origin": base, "X-Subtle-Token": urllib.parse.parse_qs(url.query)["t"][0]})
    direct = urllib.request.build_opener(urllib.request.ProxyHandler({}))  # not urlopen's: other tests set its proxy
    assert "error" not in json.loads(direct.open(request).read())  # its "settings" event had nowhere to go
    p.stdin.write("not json\n" + json.dumps({"call": "quit"}) + "\n")
    p.stdin.flush()
    assert p.wait(timeout=20) == 0


def test_one_subtle_at_a_time():
    port = free_port()
    first = core(port)
    assert json.loads(first.stdout.readline())["type"] == "ready"
    second = core(port)
    message = json.loads(second.stdout.readline())
    assert message["type"] == "error" and message["kind"] == "in_use" and "Another Subtle is running" in message["message"]
    assert second.wait(timeout=20) == 1
    assert json.loads(first.stdout.readline()) == {"type": "show"}  # the second asked it to show its window
    first.stdin.close()
    assert first.wait(timeout=20) == 0
