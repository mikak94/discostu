# /// script
# requires-python = ">=3.10"
# dependencies = ["numpy", "scipy", "soundfile", "pyloudnorm"]
# ///
"""Cut the one-file render (out/sounds.wav from sounds.py) into the app's sounds.

    uv run tools/sounds/fl/split.py                  # -> tools/sounds/fl/out/<name>.wav
    uv run tools/sounds/fl/split.py --install        # ... and copy into app/assets/sounds
    uv run tools/sounds/fl/split.py other.wav --cues other.cues.json

Each cue (a RIFF cue point labelled e.g. "soundpad/airhorn", or an entry of a
.cues.json file) starts a sound that runs to the next cue. Each piece is
trimmed at both ends where it is more than 60 dB below its loudest moment
or near its noise floor (inaudible), with a 20 ms fade-out (pieces are cut
20 ms before the cues, as FL starts some notes a little early), resampled to
48 kHz and written as 24-bit
stereo, levelled as
the sound brief asks (tools/sounds/README.md on claude/sound-brief-1797083973):
event sounds (events/...) to a fixed peak, as the original enters.wav /
leaves.wav had, soundpad sounds to -16 LUFS with true peak under -1 dBTP.
"""
import argparse
import json
import os
import shutil
import struct

import numpy as np
import pyloudnorm
import soundfile as sf
from scipy.signal import resample_poly

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, "..", "..", ".."))
ASSETS = os.path.join(ROOT, "app", "assets", "sounds")
SR = 48000

# Event sounds: peak in dBFS.
EVENT_PEAK = {"default": -18, "you_switched_channel": -19, "viewer_joined": -21, "viewer_left": -21,
              "enters": -17.5, "leaves": -18.5}  # as the old enters.wav / leaves.wav
PAD_LUFS = -16.0
SILENCE_DB = -60  # below the sound's loudest 10 ms: inaudible, trimmed off both ends
FLOOR_DB = 10  # ... as is anything this close to the piece's noise floor (e.g. a sample's hiss)
PRE_S = 0.02  # pieces start and end this early: FL starts some notes a few samples before their cue
MAX_S = {"events": 3.0, "soundpad": 10.0}  # the brief's limits; longer gets cut with a fade


def read_cues(wav):
    """[(name, seconds)] from a WAV's 'cue ' chunk and LIST/adtl labels."""
    data = open(wav, "rb").read()
    rate, points, labels = None, {}, {}
    p = 12
    while p + 8 <= len(data):
        cid, size = data[p:p + 4], struct.unpack("<I", data[p + 4:p + 8])[0]
        body = data[p + 8:p + 8 + size]
        if cid == b"fmt ":
            rate = struct.unpack("<I", body[4:8])[0]
        elif cid == b"cue ":
            for i in range(struct.unpack("<I", body[:4])[0]):
                ident, _, _, _, _, frame = struct.unpack("<II4sIII", body[4 + 24 * i:28 + 24 * i])
                points[ident] = frame
        elif cid == b"LIST" and body[:4] == b"adtl":
            q = 4
            while q + 8 <= len(body):
                sid, ssize = body[q:q + 4], struct.unpack("<I", body[q + 4:q + 8])[0]
                if sid == b"labl":
                    ident = struct.unpack("<I", body[q + 8:q + 12])[0]
                    labels[ident] = body[q + 12:q + 8 + ssize].split(b"\0")[0].decode()
                q += 8 + ssize + (ssize & 1)
        p += 8 + size + (size & 1)
    cues = {(labels.get(i, f"cue{i}"), f / rate) for i, f in points.items()}
    return sorted(cues, key=lambda c: c[1])


def finish(x, sr, name):
    kind, base = name.split("/", 1)
    if sr != SR:
        g = np.gcd(SR, sr)
        x = resample_poly(x, SR // g, sr // g, axis=0)
    if np.abs(x).max() < 1e-5:
        raise SystemExit(f"{name}: silent")
    win = SR // 100  # 10 ms loudness, both channels
    env = np.sqrt(np.convolve((x ** 2).mean(1), np.ones(win) / win, "same"))
    if env[-SR // 50:].max() > env.max() * 10 ** (-40 / 20):
        print(f"  warning: {name} is still loud where the next cue starts: it is cut short,"
              " or the next sound starts before its marker")
    # Silence: SILENCE_DB below the loudest 10 ms, or within FLOOR_DB of the
    # piece's own noise floor (its quietest 5%), whichever is higher.
    floor = np.percentile(env, 5)
    threshold = env.max() * 10 ** (SILENCE_DB / 20)
    if floor < env.max() * 10 ** (-40 / 20):  # a real floor, not a quiet part of the sound
        threshold = max(threshold, floor * 10 ** (FLOOR_DB / 20))
    audible = np.nonzero(env > threshold)[0]
    start = max(0, audible[0] - win // 2)
    end = min(len(x), audible[-1] + win // 2)
    fade = int(0.02 * SR)
    if end == len(x):  # still fading out where the next cue starts
        tail = 20 * np.log10(env[-win:].max() / env.max())
        print(f"  note: {name} is only {tail:.0f} dB down at the next cue: faded out over 0.3 s;"
              " more room before the next sound would keep the whole tail")
        fade = int(0.3 * SR)
    if end - start > MAX_S[kind] * SR:
        print(f"  warning: {name} cut to {MAX_S[kind]} s")
        end, fade = start + int(MAX_S[kind] * SR), int(0.25 * SR)
    y = x[start:end].copy()
    fade = min(len(y) // 3, fade)
    y[-fade:] *= np.linspace(1, 0, fade)[:, None] ** 2
    y[:SR // 2000] *= np.linspace(0, 1, SR // 2000)[:, None]  # 0.5 ms de-click
    if kind == "events":
        y *= 10 ** (EVENT_PEAK.get(base, EVENT_PEAK["default"]) / 20) / np.abs(y).max()
    else:
        meter = pyloudnorm.Meter(SR)

        def level(y):
            # twice: a gain change moves quiet blocks across the meter's -70 LUFS gate
            for _ in range(2):
                y = y * 10 ** ((PAD_LUFS - meter.integrated_loudness(y)) / 20)
            return y

        def true_peak(y):
            return np.abs(resample_poly(y, 4, 1, axis=0)).max()

        y = base = level(y)
        ceiling = 0.89
        while true_peak(y) > 10 ** (-1.05 / 20) and ceiling > 0.2:
            # soft-clip the few peaks above -1 dBTP, lower each time levelling pushes them back up
            y = level(np.tanh(base / ceiling) * ceiling)
            ceiling *= 0.93
        if true_peak(y) > 10 ** (-1 / 20):
            print(f"  warning: {name} peaks above -1 dBTP at {PAD_LUFS} LUFS")
    if y.shape[1] == 1:
        y = np.repeat(y, 2, 1)
    return y


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("wav", nargs="?", default=os.path.join(HERE, "out", "sounds.wav"))
    ap.add_argument("--cues", help="a .cues.json to use instead of the WAV's cue points")
    ap.add_argument("--out", default=os.path.join(HERE, "out"))
    ap.add_argument("--install", action="store_true", help="copy the results into app/assets/sounds")
    a = ap.parse_args()
    cues = ([(c["name"], c["start"]) for c in json.load(open(a.cues))] if a.cues else read_cues(a.wav))
    if not cues:
        raise SystemExit("no cues")
    x, sr = sf.read(a.wav, always_2d=True)
    for i, (name, t) in enumerate(cues):
        stop = cues[i + 1][1] - PRE_S if i + 1 < len(cues) else len(x) / sr
        y = finish(x[max(0, round((t - PRE_S) * sr)):round(stop * sr)], sr, name)
        dest = os.path.join(a.out, name + ".wav")
        os.makedirs(os.path.dirname(dest), exist_ok=True)
        sf.write(dest, y, SR, subtype="PCM_24")
        lufs = pyloudnorm.Meter(SR, block_size=min(0.4, len(y) / SR)).integrated_loudness(y)
        print(f"{name:32s} {len(y) / SR:5.2f} s  peak {20 * np.log10(np.abs(y).max()):6.1f} dBFS  {lufs:6.1f} LUFS")
        if a.install:
            target = os.path.join(ASSETS, name + ".wav")
            if not os.path.exists(target):
                print(f"  (new file: {target})")
            os.makedirs(os.path.dirname(target), exist_ok=True)
            shutil.copy(dest, target)


if __name__ == "__main__":
    main()
