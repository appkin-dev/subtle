import pytest

from subtle import llm, system


@pytest.fixture(autouse=True)
def local_language_model():
    """Each test starts as llm does on import: the local model chosen, no API. A
    Controller sets what its settings choose (by default none yet) for all that follow."""
    llm.use(None)
    yield
    llm.use(None)


@pytest.fixture(autouse=True)
def home(tmp_path, monkeypatch):
    """No test reads or writes the data, or the Claude settings, of whoever runs it."""
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.delenv("XDG_DATA_HOME", raising=False)
    monkeypatch.setenv("APPDATA", str(tmp_path / "AppData" / "Roaming"))
    monkeypatch.setenv("LOCALAPPDATA", str(tmp_path / "AppData" / "Local"))
    return tmp_path


@pytest.fixture(autouse=True)
def nothing_opens(monkeypatch):
    """No test opens a browser, a mail app or a folder on the screen of whoever runs it.
    What it would have opened."""
    opened = []
    monkeypatch.setattr(system, "open_path", opened.append)
    return opened
