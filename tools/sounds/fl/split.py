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
trimmed to its first sound, its tail cut once decayed (with a short fade),
resampled to 48 kHz and written as 24-bit stereo, levelled as
the sound brief asks (tools/sounds/README.md on claude/sound-brief-1797083973): event sounds (events/...) to a fixed peak
matching enters.wav / leaves.wav, soundpad sounds to -16 LUFS with true peak
under -1 dBTP.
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

# Event sounds: peak in dBFS, longest length in seconds.
EVENT_PEAK = {"default": -18, "you_switched_channel": -19, "viewer_joined": -21, "viewer_left": -21}
EVENT_MAX = {"default": 1.2, "you_switched_channel": 1.0, "viewer_joined": 0.6, "viewer_left": 0.6}
PAD_LUFS, PAD_MAX = -16.0, 4.5
TAIL_DB = {"events": -55, "soundpad": -45}  # cut the tail once this far below the peak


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
    level = np.abs(x).max(1)
    pk = level.max()
    if pk < 1e-5:
        raise SystemExit(f"{name}: silent")
    start = max(0, int(np.argmax(level > pk * 10 ** (-45 / 20))) - SR // 2000)
    win = SR // 100
    env = np.sqrt(np.convolve(x.mean(1) ** 2, np.ones(win) / win, "same"))
    loud = np.nonzero(env > env.max() * 10 ** (TAIL_DB.get(kind, -50) / 20))[0]
    longest = EVENT_MAX.get(base, EVENT_MAX["default"]) if kind == "events" else PAD_MAX
    end = min(len(x), loud[-1] + SR // 50, start + int(longest * SR))
    y = x[start:end].copy()
    fade = min(len(y) // 3, int(0.25 * SR))
    y[-fade:] *= np.linspace(1, 0, fade)[:, None] ** 2
    y[:SR // 2000] *= np.linspace(0, 1, SR // 2000)[:, None]  # 0.5 ms de-click
    if kind == "events":
        y *= 10 ** (EVENT_PEAK.get(base, EVENT_PEAK["default"]) / 20) / np.abs(y).max()
    else:
        meter = pyloudnorm.Meter(SR)
        y *= 10 ** ((PAD_LUFS - meter.integrated_loudness(y)) / 20)
        if np.abs(resample_poly(y, 4, 1, axis=0)).max() > 10 ** (-1 / 20):
            y = np.tanh(y / 0.89) * 0.89  # soft-clip the few peaks above -1 dBTP
            y *= 10 ** ((PAD_LUFS - meter.integrated_loudness(y)) / 20)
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
        stop = cues[i + 1][1] if i + 1 < len(cues) else len(x) / sr
        y = finish(x[round(t * sr):round(stop * sr)], sr, name)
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
