"""Write one FL Studio project (.flp) holding every sound.

Starts from FL's own "Create a chord progression" template (valid for this FL
version) and fills it in:

- channels: one per instrument, each a stock plugin preset (*.fst), routed to
  a mixer insert; the template's four channels are reused, more are added;
- one pattern per sound, named after it, placed one after another in the
  playlist, each on its own track;
- a playlist marker at the start of each sound, named after its output file
  (e.g. "soundpad/airhorn"): split.py cuts the render at these markers;
- mixer inserts' effect chains and names; the tempo.

FL refuses a project with template channels removed, so unused ones (if
fewer than four instruments) become a plain Sytrus named "spare".
"""
import os
import struct

import flp

FL = os.environ.get("FL_STUDIO", r"D:/Program Files/Image-Line/FL Studio 2025")
TEMPLATE = FL + "/Data/Templates/Utility/Create a chord progression/Create a chord progression.flp"
PRESETS = FL + "/Data/Patches/Plugin presets"
PPQ = 96
SPARE = ("spare", "Generators/Sytrus/Default", 0.0, 0.0, 0)
TRACK1 = 499  # playlist track index used by the template for track 1 (counts down)


def u(v, n):
    return int(v).to_bytes(n, "little")


def utf16(s):
    return (s + "\0").encode("utf-16-le")


def text(v):
    return v.decode("utf-16-le", "ignore").rstrip("\0")


def load_preset(rel):
    """'Generators/Sytrus/Bell/Glass' -> (plugin name, plugin state)."""
    _, evs = flp.read(f"{PRESETS}/{rel}.fst")
    name = next(v for e, v in evs if e == 201).rstrip(b"\0").decode("latin-1")
    return name, next(v for e, v in evs if e == 213)


def notes_event(notes):
    """notes: (channel, start beats, length beats, MIDI key, vel 0..1, pan -1..1,
    cents, slide). Slide notes glide the channel's sounding note to their pitch."""
    nb = bytearray()
    for c, st, ln, key, vel, pan, cents, slide in sorted(notes, key=lambda n: n[1]):
        nb += struct.pack(
            "<IHHIHHBBBBBBBB", round(st * PPQ), 0x4000 | (0x08 if slide else 0), c,
            max(1, round(ln * PPQ)), key, 0, max(0, min(240, 120 + round(cents / 10))), 0,
            64, 0, max(0, min(128, 64 + round(pan * 64))), max(1, min(128, round(vel * 128))), 128, 128)
    return bytes(nb)


def build(path, channels, inserts, sounds, tempo=120.0):
    """channels: [(label, preset, volume 0..1.25, pan -1..1, mixer insert)]
    inserts: {insert number 1..: (name, [effect presets in slot order])}
    sounds: [(name, start beats, length beats, notes)] - note times relative
    to the sound's start, channel = index into channels."""
    header, evs = flp.read(TEMPLATE)
    evs = [list(x) for x in evs]
    first = next(i for i, (e, _) in enumerate(evs) if e == 65)   # template pattern + notes
    rest_at = next(i for i, (e, _) in enumerate(evs) if e == 99)  # arrangement
    chans = list(channels) + [SPARE] * max(0, 4 - len(channels))

    out = [[e, u(round(tempo * 1000), 4) if e == 156 else v] for e, v in evs[:first]]
    for p, (_, _, _, notes) in enumerate(sounds, 1):
        out += [[65, u(p, 2)], [224, notes_event(notes)]]

    def channel(ev, ch):
        e, v = ev
        label, rel, vol, pan, ins = chans[ch]
        if e == 64:
            v = u(ch, 2)
        elif e == 201:
            v = utf16(load_preset(rel)[0])
        elif e == 203:
            v = utf16(label)
        elif e == 213:
            v = load_preset(rel)[1]
        elif e == 104:
            v = u(ins, 2)
        elif e == 219:
            v = u(round(6400 + pan * 6400), 4) + u(round(vol * 10000), 4) + v[8:]
        return [e, v]

    body = evs[first + 2:rest_at]
    starts = [i for i, (e, _) in enumerate(body) if e == 64]
    sytrus_block = body[starts[2]:starts[3]]
    meta_at = [i for i, (e, _) in enumerate(body) if e == 65]
    pat_meta = body[meta_at[-1]:meta_at[-1] + 6]                  # pattern 4's (unassigned)
    ch = pat = -1
    for e, v in body:
        if e == 64:
            ch, pat = int.from_bytes(v, "little"), -1
        elif e == 65:
            ch, pat = -1, int.from_bytes(v, "little")
        if ch >= 0:
            out.append(channel([e, v], ch))
        elif e == 193:
            out.append([e, utf16(sounds[pat - 1][0] if pat <= len(sounds) else "")])
        else:
            out.append([e, v])
    for c in range(4, len(chans)):
        out += [channel(list(ev), c) for ev in sytrus_block]
    for p in range(5, len(sounds) + 1):
        for e, v in pat_meta:
            out.append([e, u(p, 2) if e == 65 else utf16(sounds[p - 1][0]) if e == 193 else v])

    rest = evs[rest_at:]
    pl = next(i for i, (e, _) in enumerate(rest) if e == 233)
    item = rest[pl][1][:80]
    items, markers = b"", []
    for p, (name, start, length, _) in enumerate(sounds, 1):
        a, L = round(start * PPQ), round(length * PPQ)
        items += u(a, 4) + item[4:6] + u(0x5000 + p, 2) + u(L, 4) + u(TRACK1 - p + 1, 2) + item[14:28] + u(L, 4) + item[32:]
        markers += marker(a, name)
    rest[pl][1] = items
    rest[pl + 1:pl + 1] = markers

    track = 0
    fx_block = None
    for i, (e, v) in enumerate(rest):
        if e == 238:
            track += 1
        elif e == 239:  # playlist track names (template names tracks 1-4)
            rest[i][1] = utf16(sounds[track - 1][0].split("/")[-1] if track <= len(sounds) else "")
        elif e == 204:  # mixer insert names (template names inserts 1-4)
            k = sum(1 for x in rest[:i] if x[0] == 236)
            rest[i][1] = utf16(inserts[k][0] if k in inserts else "")
        elif e == 201 and text(v).startswith("Fruity Reeverb 2") and fx_block is None:
            fx_block = rest[i:i + 6]
    assert [e for e, _ in fx_block] == [201, 212, 155, 128, 41, 213]

    def slots(insert, chain):
        res = []
        for s in range(10):
            if s < len(chain):
                name, data = load_preset(chain[s])
                for e, v in fx_block:
                    if e == 201:
                        v = utf16(name)
                    elif e == 212:
                        v = u(insert, 4) + u(s, 4) + v[8:]
                    elif e == 213:
                        v = data
                    res.append([e, v])
            res.append([98, u(s, 2)])
        return res

    # Mixer inserts start at the 236 events; set every insert's slots (from the
    # last, so earlier indices stay valid). Master gets none.
    ins_at = [i for i, (e, _) in enumerate(rest) if e == 236]
    for k in sorted(set(range(0, 5)) | set(inserts), reverse=True):
        a = ins_at[k] + 1
        b = next(i for i in range(a, len(rest)) if rest[i][0] == 165)
        rest[a:b] = slots(k, inserts.get(k, ("", []))[1])
    hdr = header[:2] + u(len(chans), 2) + header[4:]
    flp.write(path, hdr, out + rest)


def marker(pos, name):
    return [[148, u(pos, 4)], [33, u(4, 1)], [34, u(4, 1)], [46, u(0, 1)], [45, u(0, 1)],
            [168, u(0, 4)], [101, u(0, 2)], [205, utf16(name)]]


def append(path, sounds):
    """Add sounds to an existing project (one FL saved), leaving the rest as is.
    sounds: [(name, length beats, notes)], notes as in build(), channel =
    channel index in that project. Each gets a new pattern, a clip after the
    last one on the next free track, and a marker."""
    header, evs = flp.read(path)
    evs = [list(x) for x in evs]
    arr = next(i for i, (e, _) in enumerate(evs) if e == 241)
    first_ch = next(i for i, (e, _) in enumerate(evs) if e == 64)
    pats = [i for i, (e, _) in enumerate(evs[:arr]) if e == 65]
    last = max(int.from_bytes(evs[i][1], "little") for i in pats)
    # the newest pattern's notes (before the channels) and its metadata block (after)
    notes_at = max(i for i in pats if i < first_ch and int.from_bytes(evs[i][1], "little") == last)
    meta_at = max(i for i in pats if i > first_ch and int.from_bytes(evs[i][1], "little") == last)
    meta_end = next(i for i in range(meta_at + 1, arr) if evs[i][0] in (64, 65, 99))
    meta = evs[meta_at:meta_end]
    pl = next(i for i in range(arr, len(evs)) if evs[i][0] == 233)
    items = evs[pl][1]
    rows = [items[k:k + 80] for k in range(0, len(items), 80)]
    end = max(int.from_bytes(r[0:4], "little") + int.from_bytes(r[8:12], "little") for r in rows)
    track = min(int.from_bytes(r[12:14], "little") for r in rows) - 1
    ident = max(int.from_bytes(r[32:36], "little") for r in rows) + 1
    tracks_at = next(i for i in range(pl, len(evs)) if evs[i][0] == 238)
    last_marker = max([i for i in range(pl, tracks_at) if evs[i][0] == 205], default=pl)

    notes, metas, markers = [], [], []
    for k, (name, length, ns) in enumerate(sounds):
        p, L = last + 1 + k, round(length * PPQ)
        notes += [[65, u(p, 2)], [224, notes_event(ns)]]
        metas += [[e, u(p, 2) if e == 65 else utf16(name) if e == 193 else v] for e, v in meta]
        r = rows[-1]
        items += (u(end, 4) + r[4:6] + u(0x5000 + p, 2) + u(L, 4) + u(track - k, 2) + r[14:28]
                  + u(L, 4) + u(ident + k, 4) + r[36:])
        markers += marker(end, name)
        end += L
    evs[pl][1] = items
    # insert from the back so the earlier indices stay valid
    evs[last_marker + 1:last_marker + 1] = markers
    evs[meta_end:meta_end] = metas
    evs[notes_at + 2:notes_at + 2] = notes
    flp.write(path, header, evs)
