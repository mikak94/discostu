"""Placeholder sounds for discostu: synthesized, short, easy to tell apart.

python3 tools/sounds/make_sounds.py app/assets/sounds   (from the repository root; needs numpy)

These are the placeholders now in the app. See README.md here for what each
sound is for and how to replace them with better ones.
"""
import sys, os, wave
import numpy as np

SR = 48_000
rng = np.random.default_rng(7)


def t(sec):
    return np.arange(int(SR * sec)) / SR


def env(n, attack=0.005, release=0.08):
    e = np.ones(n)
    a, r = int(SR * attack), int(SR * release)
    if a:
        e[:a] = np.linspace(0, 1, a)
    if r:
        e[-r:] *= np.linspace(1, 0, r)
    return e


def tone(freq, sec, kind="sine", decay=None, vib=0.0, vib_hz=5.0):
    x = t(sec)
    f = freq * (1 + vib * np.sin(2 * np.pi * vib_hz * x)) if vib else np.full_like(x, freq)
    ph = 2 * np.pi * np.cumsum(f) / SR
    if kind == "sine":
        y = np.sin(ph) + 0.25 * np.sin(2 * ph) + 0.1 * np.sin(3 * ph)
    elif kind == "saw":
        y = sum(np.sin(k * ph) / k for k in range(1, 16))
    elif kind == "square":
        y = sum(np.sin(k * ph) / k for k in range(1, 16, 2))
    y = y * env(len(y))
    if decay:
        y *= np.exp(-x / decay)
    return y


def noise(sec):
    return rng.standard_normal(int(SR * sec))


def lowpass(y, cutoff):
    a = np.exp(-2 * np.pi * cutoff / SR)
    out = np.empty_like(y)
    s = 0.0
    for i, v in enumerate(y):
        s = (1 - a) * v + a * s
        out[i] = s
    return out


def highpass(y, cutoff):
    return y - lowpass(y, cutoff)


def seq(parts):
    """[(start_sec, samples)] -> mixed mono."""
    end = max(int(s * SR) + len(p) for s, p in parts)
    out = np.zeros(end + SR // 20)
    for s, p in parts:
        i = int(s * SR)
        out[i:i + len(p)] += p
    return out


def notes(freqs, step, length, **kw):
    return seq([(i * step, tone(f, length, **kw)) for i, f in enumerate(freqs)])


def write(path, mono, width=0.0, peak_db=-3.0):
    y = mono / (np.abs(mono).max() + 1e-9) * 10 ** (peak_db / 20)
    # A touch of stereo: a few samples of delay on one side.
    d = int(width * SR)
    left = y
    right = np.concatenate([np.zeros(d), y[: len(y) - d]]) if d else y
    pcm = (np.stack([left, right], 1) * 32767).astype("<i2")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with wave.open(path, "wb") as w:
        w.setnchannels(2)
        w.setsampwidth(2)
        w.setframerate(SR)
        w.writeframes(pcm.tobytes())
    print(f"{path}: {len(y) / SR:.2f} s")


C5, E5, G5, C6, A5, E6 = 523.25, 659.25, 783.99, 1046.5, 880.0, 1318.5


def events(out):
    d = os.path.join(out, "events")
    write(f"{d}/you_joined_channel.wav", notes([C5, G5], 0.09, 0.35, decay=0.15))
    write(f"{d}/you_left_channel.wav", notes([G5, C5], 0.09, 0.35, decay=0.15))
    write(f"{d}/you_switched_channel.wav", notes([E5, G5, E5 * 2], 0.06, 0.25, decay=0.1))
    write(f"{d}/stream_started.wav", notes([C5, E5, G5, C6], 0.07, 0.4, kind="square", decay=0.12), width=0.004)
    write(f"{d}/stream_ended.wav", notes([C6, G5, E5, C5], 0.07, 0.4, kind="square", decay=0.12), width=0.004)
    write(f"{d}/viewer_joined.wav", notes([A5, E6], 0.05, 0.18, decay=0.06), peak_db=-6)
    write(f"{d}/viewer_left.wav", notes([E6, A5], 0.05, 0.18, decay=0.06), peak_db=-6)


def airhorn():
    y = sum(tone(f, 1.3, kind="saw", vib=0.01, vib_hz=6) for f in (233, 294, 350, 466))
    y = np.tanh(2 * y) * env(len(y), 0.02, 0.15)
    return seq([(0, y[: int(0.25 * SR)] * env(int(0.25 * SR), 0.01, 0.03)), (0.33, y)])


def drum(freq, sec, drop=0.5):
    x = t(sec)
    f = freq * (1 + drop * np.exp(-x / 0.02))
    return np.sin(2 * np.pi * np.cumsum(f) / SR) * np.exp(-x / 0.12)


def rimshot():
    cymbal = highpass(noise(1.4), 5000) * np.exp(-t(1.4) / 0.45)
    snare = highpass(noise(0.2), 1500) * np.exp(-t(0.2) / 0.05)
    return seq([(0, drum(200, 0.3)), (0.22, drum(140, 0.35)), (0.5, snare + np.pad(drum(180, 0.2), (0, 0))), (0.5, 0.6 * cymbal)])


def applause():
    out = np.zeros(int(2.8 * SR))
    for _ in range(420):
        s = rng.uniform(0, 2.4)
        clap = highpass(noise(0.03), 800) * np.exp(-t(0.03) / 0.006) * rng.uniform(0.3, 1.0)
        i = int(s * SR)
        out[i:i + len(clap)] += clap
    return lowpass(out, 6000) * env(len(out), 0.2, 0.8)


def sad_trombone():
    parts = [(0.0, 311.1, 0.45), (0.5, 293.7, 0.45), (1.0, 277.2, 0.45), (1.5, 261.6, 1.3)]
    out = seq([(s, tone(f, l, kind="saw", vib=0.02 if l > 1 else 0.0, vib_hz=5) * env(int(l * SR), 0.04, 0.1)) for s, f, l in parts])
    return lowpass(out, 1400)


def drumroll():
    hits = []
    s, gap = 0.0, 0.09
    while s < 1.8:
        hit = highpass(noise(0.06), 1200) * np.exp(-t(0.06) / 0.02) * (0.4 + 0.4 * s / 1.8)
        hits.append((s, hit))
        s += gap
        gap = max(0.035, gap * 0.95)
    crash = highpass(noise(1.5), 3000) * np.exp(-t(1.5) / 0.5)
    hits += [(1.85, crash), (1.85, drum(110, 0.5))]
    return seq(hits)


def crickets():
    out = []
    for k in range(6):
        start = k * 0.45
        for j in range(3):
            chirp = np.sin(2 * np.pi * 4600 * t(0.04)) * np.sin(np.pi * t(0.04) / 0.04)
            out.append((start + j * 0.06, chirp))
    return seq(out)


def tada():
    pickup = sum(tone(f, 0.14, kind="saw") for f in (392, 523.25))
    chord = sum(tone(f, 1.4, kind="saw", vib=0.006) for f in (261.6, 329.6, 392.0, 523.25)) * env(int(1.4 * SR), 0.02, 0.5)
    return lowpass(seq([(0, pickup), (0.18, chord)]), 3500)


def soundpad(out):
    d = os.path.join(out, "soundpad")
    for name, fn, width in [
        ("airhorn", airhorn, 0.0),
        ("rimshot", rimshot, 0.0005),
        ("applause", applause, 0.011),
        ("sad_trombone", sad_trombone, 0.0),
        ("drumroll", drumroll, 0.0004),
        ("crickets", crickets, 0.007),
        ("tada", tada, 0.003),
    ]:
        write(f"{d}/{name}.wav", fn(), width=width)


if __name__ == "__main__":
    out = sys.argv[1]
    events(out)
    soundpad(out)
