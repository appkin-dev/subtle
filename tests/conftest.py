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
def nothing_opens(monkeypatch):
    """No test opens a browser, a mail app or a folder on the screen of whoever runs it.
    What it would have opened."""
    opened = []
    monkeypatch.setattr(system, "open_path", opened.append)
    return opened
