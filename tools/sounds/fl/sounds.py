# /// script
# requires-python = ">=3.10"
# dependencies = ["numpy", "scipy", "soundfile", "pyloudnorm"]
# ///
"""discostu's sounds, all in one FL Studio project, played on FL's stock synths
(Sytrus presets) and rendered by FL itself into one WAV with cue points.

    uv run tools/sounds/fl/sounds.py            # build projects/sounds.flp if missing, render
    uv run tools/sounds/fl/sounds.py --rebuild  # overwrite the project from the spec below
    uv run tools/sounds/fl/sounds.py --add      # append spec sounds the saved project lacks
    uv run tools/sounds/fl/split.py --install   # cut the render into the app's files

The project is only written when missing, so open projects/sounds.flp in FL,
change instruments, notes, effects or timing, save, and run this again: the
render uses your saved project. Each sound is a pattern on its own playlist
track, starting at a playlist marker named after its output file
("soundpad/airhorn"); the cues come from those markers, so move a marker
along with its sound, and add one (same naming) for a new sound.

Output: out/sounds.wav (FL's render; FL stores the playlist markers in it as
named RIFF cue points) and out/sounds.cues.json (the same cues, in seconds).
FL_STUDIO points at the install folder if it isn't
D:/Program Files/Image-Line/FL Studio 2025.
"""
import argparse
import json
import os
import random
import shutil
import struct
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import flp  # noqa: E402
from build import FL, append, build, text  # noqa: E402

PROJECT = os.path.join(HERE, "projects", "sounds.flp")
OUT = os.path.join(HERE, "out")
TEMPO = 120.0
BPS = TEMPO / 60  # beats per second: the spec below is in seconds

SY = "Generators/Sytrus/"
REVERB = "Effects/Fruity Reeverb 2/"
LIMIT = "Effects/Fruity Limiter/Default"

# Mixer inserts: name, effect chain.
INSERTS = {
    1: ("Events", [REVERB + "Small Studio"]),
    2: ("Horn", ["Effects/Fruity Fast Dist/warmth", LIMIT]),
    3: ("Drums", [REVERB + "Drum Room", LIMIT]),
    4: ("Crowd", [REVERB + "The Venue", LIMIT]),
    5: ("Trombone", [REVERB + "Small Studio", LIMIT]),
    6: ("Hall", [REVERB + "Large Hall", LIMIT]),
}

# Instruments: label -> (preset, volume, pan, insert).
CHANNELS = {
    "Rhodes": (SY + "Piano/Rhodes", 0.8, 0.0, 1),
    "Glass": (SY + "Bell/Glass", 0.35, 0.0, 1),
    "Marimba": (SY + "Chromatics/Marimba", 0.8, 0.0, 1),
    "Pluck": (SY + "Plucked/Plastic", 0.7, 0.0, 1),
    "Horn": (SY + "Organ/Synth", 0.9, -0.15, 2),
    "Horn 2": (SY + "Organ/Synth", 0.8, 0.15, 2),
    "Tom": (SY + "Percussion/Talking drum", 1.0, 0.0, 3),
    "Snare": (SY + "Drum/Snare", 0.9, 0.0, 3),
    "Crash": (SY + "Drum/Crash cymbal", 0.55, 0.15, 3),
    "Kick": (SY + "Drum/Kick", 0.75, 0.0, 3),
    "Clap 1": (SY + "Drum/Clap", 0.8, -0.5, 4),
    "Clap 2": (SY + "Drum/Clap", 0.8, 0.0, 4),
    "Clap 3": (SY + "Drum/Clap", 0.8, 0.5, 4),
    "Trombone": (SY + "Wind/Trumpet", 1.0, 0.0, 5),
    "Cricket 1": (SY + "FX/Crickets", 0.9, -0.4, 6),
    "Cricket 2": (SY + "FX/Crickets", 0.7, 0.45, 6),
    "Brass": (SY + "Brass/Fat", 0.8, 0.0, 6),
    "Trumpet": (SY + "Wind/Trumpet", 0.8, 0.0, 6),
    "Edge": (SY + "Brass/Rough saw", 0.35, 0.0, 6),
}
LABELS = list(CHANNELS)

# MIDI keys (60 = middle C)
Bb3, C4, Db4, D4, Eb4, E4, F4, G4, Bb4 = 58, 60, 61, 62, 63, 64, 65, 67, 70
C5, E5, G5, A5, C6, E6 = 72, 76, 79, 81, 84, 88


def n(label, t, dur, key, vel=0.8, pan=0.0, cents=0, slide=False):
    """A note; times in seconds."""
    return (LABELS.index(label), t * BPS, dur * BPS, key, vel, pan, cents, slide)


SOUNDS = []  # (name, length in seconds, notes)


def sound(name, length):
    def deco(fn):
        SOUNDS.append((name, length, fn()))
        return fn
    return deco


# --- Events: only you hear these; short, soft, under a voice. ---------------

def chime(keys, gap=0.11):
    out = []
    for i, k in enumerate(keys):
        out += [n("Rhodes", i * gap, 0.35, k, 0.75 + 0.1 * i), n("Glass", i * gap, 0.3, k + 12, 0.5)]
    return out


@sound("events/you_joined_channel", 1.5)
def _():
    return chime([C5, G5])


@sound("events/you_left_channel", 1.5)
def _():
    return chime([G5, C5])


@sound("events/you_switched_channel", 1.2)
def _():
    return [n("Marimba", 0.0, 0.12, E5, 0.6), n("Marimba", 0.06, 0.12, G5, 0.7),
            n("Marimba", 0.12, 0.2, C6, 0.85), n("Glass", 0.12, 0.2, C6, 0.35)]


@sound("events/stream_started", 1.3)
def _():
    keys = [C5, E5, G5, C6]
    return [n("Pluck", i * 0.065, 0.15, k, 0.6 + 0.1 * i, pan=-0.3 + 0.2 * i) for i, k in enumerate(keys)] + \
           [n("Glass", 0.195, 0.3, C6 + 12, 0.45)]


@sound("events/stream_ended", 1.3)
def _():
    keys = [C6, G5, E5, C5]
    return [n("Pluck", i * 0.065, 0.15, k, 0.9 - 0.1 * i, pan=0.3 - 0.2 * i) for i, k in enumerate(keys)] + \
           [n("Glass", 0.0, 0.3, C6 + 12, 0.4)]


@sound("events/viewer_joined", 0.8)
def _():
    return [n("Marimba", 0.0, 0.08, A5, 0.55), n("Marimba", 0.055, 0.12, E6, 0.7)]


@sound("events/viewer_left", 0.8)
def _():
    return [n("Marimba", 0.0, 0.08, E6, 0.65), n("Marimba", 0.055, 0.12, A5, 0.55)]


# someone else joins / leaves your channel
@sound("events/enters", 1.5)
def _():
    return chime([A5, E6], gap=0.16)


@sound("events/leaves", 1.5)
def _():
    return chime([E6, A5], gap=0.16)


# --- Soundpad: everyone hears these; big and characterful. ----------------

@sound("soundpad/airhorn", 2.2)
def _():
    out = []
    for t, d in ((0.0, 0.13), (0.28, 0.13), (0.56, 1.1)):
        for k, c in ((Bb3, 0), (D4, 8), (F4, -6), (Bb4, 4)):
            out += [n("Horn", t, d, k, 1.0, cents=c), n("Horn 2", t, d, k, 0.9, cents=-c - 12)]
    return out


@sound("soundpad/rimshot", 2.2)
def _():
    return [n("Tom", 0.0, 0.15, G4, 0.85), n("Tom", 0.19, 0.2, C4, 0.95),
            n("Snare", 0.56, 0.15, C4, 1.0), n("Kick", 0.56, 0.2, C4, 0.8), n("Crash", 0.56, 1.0, C4, 0.9)]


@sound("soundpad/drumroll", 3.4)
def _():
    out, t, gap, i = [], 0.0, 0.085, 0
    while t < 1.9:
        out.append(n("Snare", t, 0.05, C4, 0.3 + 0.55 * t / 1.9, pan=0.12 if i % 2 else -0.12))
        t, gap, i = t + gap, max(0.032, gap * 0.94), i + 1
    return out + [n("Snare", 1.95, 0.1, C4, 1.0), n("Crash", 1.95, 1.2, C4, 1.0), n("Kick", 1.95, 0.3, C4, 1.0)]


@sound("soundpad/applause", 3.2)
def _():
    rng = random.Random(7)
    out = []
    for i in range(330):
        t = rng.uniform(0, 2.6) ** 1.1 / 2.6 ** 0.1          # a little denser at the start
        fade = 1.0 if t < 1.8 else max(0.15, 1 - (t - 1.8) / 1.0)
        swell = min(1.0, 0.45 + t / 0.25)
        out.append(n(f"Clap {i % 3 + 1}", t, 0.08, rng.randint(55, 67), rng.uniform(0.45, 1.0) * fade * swell,
                     pan=rng.uniform(-0.8, 0.8), cents=rng.randint(-40, 40)))
    return out


@sound("soundpad/sad_trombone", 3.4)
def _():
    out = [n("Trombone", i * 0.5, 0.42, k, 0.85) for i, k in enumerate((Eb4, D4, Db4))]
    out.append(n("Trombone", 1.5, 1.6, C4, 0.85))
    t, up = 1.85, True                                      # wobble the last note
    while t < 3.0:
        out.append(n("Trombone", t, 0.09, C4 if up else C4 - 1, 0.8, slide=True))
        t, up = t + 0.1, not up
    return out


@sound("soundpad/crickets", 3.0)
def _():
    return [n("Cricket 1", 0.0, 2.4, C5, 0.9), n("Cricket 2", 0.33, 2.1, A5, 0.7)]


@sound("soundpad/tada", 2.4)
def _():
    out = [n(c, 0.0, 0.13, k, 0.85) for c in ("Brass", "Edge") for k in (G4, C5)] + [n("Trumpet", 0.0, 0.13, G5, 0.8)]
    out += [n(c, 0.2, 1.4, k, 1.0) for c in ("Brass", "Edge") for k in (C4, E4, G4, C5)] + \
           [n("Trumpet", 0.2, 1.4, C6, 0.9)]
    return out


GAP = 1.5  # seconds of room after each sound, for reverb tails


def slot_beats(length, last):
    """Room for a sound in the playlist, in whole beats. The last gets extra:
    FL's render stops at the end of the last clip."""
    return -(-(length + GAP + (2.0 if last else 0)) * BPS // 1)


def add_missing(path):
    """Append the spec's sounds that the saved project has no marker for."""
    have = {name for name, _ in markers(path)}
    new = [s for s in SOUNDS if s[0] not in have]
    if new:
        append(path, [(name, slot_beats(length, i == len(new) - 1), notes)
                      for i, (name, length, notes) in enumerate(new)])
    return [s[0] for s in new]


def write_project(path):
    sounds, t = [], 0.0
    for name, length, notes in SOUNDS:
        slot = slot_beats(length, name == SOUNDS[-1][0])
        sounds.append((name, t, slot, notes))
        t += slot
    channels = [(label, *CHANNELS[label]) for label in LABELS]
    os.makedirs(os.path.dirname(path), exist_ok=True)
    build(path, channels, INSERTS, sounds, tempo=TEMPO)


def markers(path):
    """[(name, seconds)] from a project's playlist markers, in time order."""
    header, evs = flp.read(path)
    ppq = int.from_bytes(header[4:6], "little")
    tempo = next(int.from_bytes(v, "little") for e, v in evs if e == 156) / 1000
    arr = next(i for i, (e, _) in enumerate(evs) if e == 241)
    res, pos = [], None
    for e, v in evs[arr:]:
        if e == 148:
            p = int.from_bytes(v, "little")
            pos = None if p >> 24 else p  # flagged types (time signatures etc.) aren't cues
        elif e == 205 and pos is not None:
            name = text(v).strip()
            if name:
                res.append((name, pos / ppq * 60 / tempo))
            pos = None
    return sorted(res, key=lambda m: m[1])


def render(project, wav, timeout=180):
    """FL's command line: FL64 /R /Ewav file.flp renders next to the file and quits."""
    with tempfile.TemporaryDirectory() as work:
        tmp = os.path.join(work, "sounds.flp")
        shutil.copy(project, tmp)
        p = subprocess.Popen([os.path.join(FL, "FL64.exe"), "/R", "/Ewav", tmp])
        t0 = time.time()
        while p.poll() is None:
            time.sleep(0.5)
            if time.time() - t0 > timeout:
                subprocess.run(["taskkill", "/F", "/T", "/PID", str(p.pid)], capture_output=True)
                raise SystemExit("FL did not finish: it is probably showing an error dialog")
        if not os.path.exists(tmp[:-4] + ".wav"):
            raise SystemExit("FL rendered nothing")
        shutil.move(tmp[:-4] + ".wav", wav)


def add_cues(wav, cues):
    """Append standard RIFF cue points ('cue ' + LIST/adtl labels) to a WAV."""
    data = bytearray(open(wav, "rb").read())
    fmt = data.index(b"fmt ")
    rate = struct.unpack("<I", data[fmt + 12:fmt + 16])[0]
    cue = struct.pack("<I", len(cues))
    adtl = b"adtl"
    for i, (name, sec) in enumerate(cues, 1):
        frame = round(sec * rate)
        cue += struct.pack("<II4sIII", i, frame, b"data", 0, 0, frame)
        label = name.encode() + b"\0"
        label += b"\0" * (len(label) % 2)
        adtl += b"labl" + struct.pack("<II", 4 + len(label), i) + label
    data += b"cue " + struct.pack("<I", len(cue)) + cue
    data += b"LIST" + struct.pack("<I", len(adtl)) + adtl
    data[4:8] = struct.pack("<I", len(data) - 8)
    open(wav, "wb").write(data)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rebuild", action="store_true", help="overwrite projects/sounds.flp from the spec")
    ap.add_argument("--add", action="store_true",
                    help="append the spec's sounds the project has no marker for, keeping the rest")
    a = ap.parse_args()
    if a.rebuild or not os.path.exists(PROJECT):
        write_project(PROJECT)
        print(f"wrote {PROJECT}")
    elif a.add:
        for name in add_missing(PROJECT):
            print(f"added {name} to {PROJECT}")
    cues = markers(PROJECT)
    if not cues:
        raise SystemExit("the project has no playlist markers to cut at")
    os.makedirs(OUT, exist_ok=True)
    wav = os.path.join(OUT, "sounds.wav")
    render(PROJECT, wav)
    if b"cue " not in open(wav, "rb").read()[-65536:]:  # FL writes markers as cues itself
        add_cues(wav, cues)
    with open(os.path.join(OUT, "sounds.cues.json"), "w") as f:
        json.dump([{"name": name, "start": round(sec, 6)} for name, sec in cues], f, indent=1)
    for name, sec in cues:
        print(f"{sec:8.3f}  {name}")
    print(f"rendered {wav}")


if __name__ == "__main__":
    main()
