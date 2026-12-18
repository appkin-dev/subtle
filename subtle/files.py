"""Transcribing a recorded file at the best quality the models give.

The file is cut into stretches of speech at pauses, each goes through the
final model, speakers are found over the whole file with the same windowed
diarizer meetings use, sentences are translated, and everything is saved like
a meeting (audio.wav + transcript.md) under History.
"""

from __future__ import annotations

import re
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

import numpy as np

from . import languages, rules
from .asr import SAMPLE_RATE, SPEECH_LEVEL, transcribe
from .cleanup import clean
from .diarize import Diarizer
from .pipeline import JOIN_PAUSE, next_id
from .record import Recorder
from .segmenter import Joiner
from .translate import Translator

MAX_STRETCH = 20 * SAMPLE_RATE   # stretches are at most this long...
JOIN_GAP = SAMPLE_RATE // 2      # ...joining speech segments less than this apart
PAD = SAMPLE_RATE // 5           # each stretch starts and ends 0.2 s outside its speech
DIARIZE_STEP = 15 * SAMPLE_RATE  # audio added per diarization round


def ffmpeg() -> str:
    """The ffmpeg program files are read with: the LGPL, audio-only build beside the
    installed core (packaging/ffmpeg.sh), the one the build scripts leave in build/ffmpeg
    for an app run from source, or one on the PATH."""
    name = "ffmpeg.exe" if sys.platform == "win32" else "ffmpeg"
    beside = (Path(sys.executable).parent if getattr(sys, "frozen", False)
              else Path(__file__).resolve().parents[1] / "build" / "ffmpeg")
    if (beside / name).is_file():
        return str(beside / name)
    if found := shutil.which("ffmpeg"):
        return found
    raise RuntimeError("Reading files needs FFmpeg: it comes with the installed app (with run.cmd, "
                       "build the installer once with packaging/build-windows.sh, or put ffmpeg on the PATH)")


def decode(path: str, progress=lambda share: None) -> np.ndarray:
    """Any audio or video file -> 16 kHz mono float32: its first audio stream, decoded
    and resampled by ffmpeg in a process of its own."""
    args = [ffmpeg(), "-nostdin", "-hide_banner", "-nostats", "-loglevel", "info", "-i", path, "-map", "0:a:0",
            "-ac", "1", "-ar", str(SAMPLE_RATE), "-f", "f32le", "-"]
    proc = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    said: list[str] = []      # what ffmpeg wrote: the reason, if it fails
    duration = [0.0]          # seconds, from the input's "Duration: 00:01:02.50" line

    def listen():
        for raw in proc.stderr:
            line = raw.decode("utf-8", "replace").strip()
            if found := re.search(r"Duration: (\d+):(\d\d):(\d\d(?:\.\d+)?)", line):
                h, m, s = found.groups()
                duration[0] = int(h) * 3600 + int(m) * 60 + float(s)
            if line:
                said[:] = (said + [line])[-8:]

    reader = threading.Thread(target=listen, name="ffmpeg-stderr", daemon=True)
    reader.start()
    chunks, read = [], 0
    while block := proc.stdout.read(1 << 20):
        chunks.append(block)
        read += len(block)
        if duration[0]:
            progress(min(read / (4 * SAMPLE_RATE) / duration[0], 1.0))
    proc.wait()
    reader.join(timeout=5)
    if proc.returncode != 0:
        why = next((line for line in reversed(said) if "matches no streams" in line), None)
        raise RuntimeError("This file has no audio" if why else f"Could not read the file: {said[-1] if said else proc.returncode}")
    data = b"".join(chunks)
    return np.frombuffer(data[:len(data) - len(data) % 4], np.float32).copy()


def stretches(vad_model, pcm: np.ndarray) -> list[tuple[int, int]]:
    """Speech segments joined across short pauses, at most MAX_STRETCH long."""
    with vad_model.vad_session() as vad:
        segments = [(s.start_sample, s.end_sample) for s in vad.run(pcm).segments]
    out: list[list[int]] = []
    for a, b in segments:
        while b - a > MAX_STRETCH:  # one long segment: split it evenly
            out.append([a, a + MAX_STRETCH])
            a += MAX_STRETCH
        if out and a - out[-1][1] < JOIN_GAP and b - out[-1][0] <= MAX_STRETCH:
            out[-1][1] = b
        else:
            out.append([a, b])
    # Pad into the pauses, never into the neighbouring stretch (a forced split has no pause).
    ends = [0] + [b for _, b in out]
    starts = [a for a, _ in out] + [len(pcm)]
    return [(max(ends[i], a - PAD), min(starts[i + 1], b + PAD)) for i, (a, b) in enumerate(out)]


def level(pcm: np.ndarray, speech: list[tuple[int, int]]) -> np.ndarray:
    """Scale the file so its speech sits at the level the models want."""
    if not speech:
        return pcm
    voiced = np.concatenate([pcm[a:b] for a, b in speech])
    rms = float(np.sqrt(np.mean(voiced ** 2))) or 1.0
    return np.clip(pcm * min(50.0, max(1.0, SPEECH_LEVEL / rms)), -1.0, 1.0)


def transcribe_file(path: str, models, language, target, vocabulary, folder: Path, emit, replacements=(),
                    preferred=(), translator_ready=lambda: None) -> None:
    """Run the whole file; `emit(kind, **data)` reports progress, lines, translations, speakers."""
    emit("file", stage="Reading the file", progress=0.0)
    pcm = decode(path, lambda share: emit("file", progress=0.1 * share))
    if not len(pcm):
        raise RuntimeError("No audio in this file")
    emit("file", stage="Finding speech", progress=0.1)
    spans = stretches(models.vad, pcm)
    pcm = level(pcm, spans)

    language = languages.spoken(language, preferred)
    recorder = Recorder(folder, [
        f"Subtle file transcription {time.strftime('%Y-%m-%d %H:%M:%S')}",
        f"File: {path}",
        f"Speech: {language or 'auto'} · Translate to: {target or 'off'} · Final pass: {models.final_id}",
        "audio.wav: the file as 16 kHz mono; times are positions in it",
    ], kind="file", source=str(path))
    recorder.audio(pcm)

    def save(kind, *args) -> bool:
        """As the meeting's events are saved (pipeline.LiveSession): False for the
        translation of a line corrected since; a failed write is reported, not fatal."""
        try:
            return recorder.event(kind, *args)
        except Exception as e:
            emit("error", message=f"Not saved to History: {type(e).__name__}: {e}")
            return True

    def on_translation(sentence_id, text, error):
        if save("translation", sentence_id, text, error):
            emit("translation", id=sentence_id, text=text, error=error)

    def on_speaker(sentence_id, number):
        if save("speaker", sentence_id, number):
            emit("speaker", id=sentence_id, speaker=number)

    translator = Translator(target, on_translation, vocabulary, ready=translator_ready) if target else None
    try:
        lines = _transcribe(pcm, spans, models, language, vocabulary, replacements, translator, recorder, emit, preferred)
        _diarize(pcm, lines, models, on_speaker, emit)
    finally:  # whatever happened, save what was done
        if translator:
            emit("file", stage="Finishing translation", progress=0.95)
            translator.close()
            translator.thread.join(timeout=300)
        recorder.close()


def _transcribe(pcm, spans, models, language, vocabulary, replacements, translator, recorder, emit, preferred) -> list:
    lines = []
    joiner = Joiner(JOIN_PAUSE)  # a sentence cut at a pause, glued back to its rest

    def put(text, lang, start, end):
        sentence_id = next_id()
        line = {"id": sentence_id, "session": recorder.id, "text": text, "lang": lang, "speaker": None,
                "translation": "" if translator else None, "at": start / SAMPLE_RATE}
        lines.append((sentence_id, start, end))
        recorder.sentence(sentence_id, text, lang, start, end)
        emit("file", line=line)
        if translator:
            translator.submit(sentence_id, text, lang)

    with models.final.session() as session:
        for i, (a, b) in enumerate(spans):
            emit("file", stage=f"Transcribing {i + 1} of {len(spans)}", progress=0.1 + 0.75 * i / len(spans))
            try:
                found = transcribe(session, models.final, pcm[a:b], language, vocabulary, a, preferred)
            except Exception as e:  # one bad stretch, not the whole file
                emit("error", message=f"{a / SAMPLE_RATE:.0f}s: {type(e).__name__}: {e}")
                continue
            for s in found:
                if text := clean(s.text, s.lang):
                    for done in joiner.add(rules.apply(text, replacements), s.lang, s.start, s.end):
                        put(*done)
    for done in joiner.flush():
        put(*done)
    return lines


def _diarize(pcm, lines, models, on_speaker, emit) -> None:
    emit("file", stage="Finding speakers", progress=0.85)
    diarizer = Diarizer(lambda: models.diar, on_speaker, lambda msg: emit("error", message=msg))
    with models.diar.diarize_session() as session:
        added = 0
        for at in range(0, len(pcm), DIARIZE_STEP):
            diarizer.feed(pcm[at:at + DIARIZE_STEP])
            while added < len(lines) and lines[added][2] <= diarizer.heard:
                diarizer.add(*lines[added])
                added += 1
            diarizer.step(session, final=False)
            emit("file", progress=0.85 + 0.1 * min(1.0, (at + DIARIZE_STEP) / len(pcm)))
        for sentence_id, start, end in lines[added:]:
            diarizer.add(sentence_id, start, end)
        diarizer.step(session, final=True)
