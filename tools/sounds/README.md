# discostu sounds: brief for making better ones

Every sound in `app/assets/sounds/` except `enters.wav` and `leaves.wav` is a
synthesized placeholder made by `make_sounds.py` in this folder (numpy:
sine, saw and square tones, filtered noise, sequenced). They work and are
easy to tell apart, but they sound like a test bench. The job: replace them
with real, polished sounds (e.g. made in FL Studio) under the **same file
names**. The app embeds them at build time; nothing else needs to change.

`enters.wav` / `leaves.wav` (someone else joins or leaves your channel) are
the original hand-made sounds. Keep them, and use them as the reference
for the style and loudness of the event sounds.

## File format

- WAV, 16- or 24-bit PCM, stereo (mono works too). 48 kHz preferred; any
  rate works, the app resamples.
- No silence before the sound starts: cues must feel instant. A short
  tail is fine.
- Built into the exe, so keep them small: under ~3 s for event sounds,
  under 10 s for pads (the app refuses longer ones).

## Event sounds (`events/`): only you hear these

UI feedback, mixed on top of people talking, so they must be short,
clean and unobtrusive, and never sharper or louder than a voice. They
play **at the file's own level** (no normalisation), so match the level of
`enters.wav` and `leaves.wav`: their peaks are about -17 and -19 dBFS. The
placeholders peak at -3 dBFS (viewer blips -6), about 14 dB louder than
those: too loud, don't copy that.
Pairs should be recognisably related (same instrument, mirrored motion).

| File | Plays when | Now (placeholder) | Aim for |
|---|---|---|---|
| `you_joined_channel.wav` | You join a voice channel (from none) | Rising fifth C5→G5, soft sine, ~0.5 s | Warm "you're in" chime, rising |
| `you_left_channel.wav` | You leave voice | Falling fifth G5→C5, ~0.5 s | Same chime, falling: "you're out" |
| `you_switched_channel.wav` | You move straight to another channel | E5, G5, E6 quick run, ~0.4 s | Lighter "whoosh"/hop than joining |
| `stream_started.wav` | Anyone in your channel (or you) starts sharing a screen | Square-wave arpeggio up C5-E5-G5-C6, ~0.7 s | Bright, a bit "techy": a screen lighting up |
| `stream_ended.wav` | That share ends | Same arpeggio down, ~0.7 s | Mirror of stream_started |
| `viewer_joined.wav` | Someone starts watching *your* share (only the sharer hears it) | Tiny A5→E6 blip, ~0.3 s, -6 dBFS | Very subtle tick/pop up; may play often |
| `viewer_left.wav` | Someone stops watching your share | E6→A5 blip | Mirror of viewer_joined |

## Soundpad (`soundpad/`): everyone in the channel hears these

Pressed on purpose for fun, so they can be big and characterful. The app
normalises each one to **-16 LUFS** (integrated) when it plays, so exact
level doesn't matter, but:

- Master to roughly -16 LUFS anyway and keep true peak under -1 dBTP; the
  app boosts or cuts by at most 24 dB and won't push peaks past full scale.
- Keep them punchy rather than long; 1-4 s is the sweet spot (0.5-10 s
  allowed).
- They go out over the call as compressed voice audio, so avoid sub-bass
  rumble and very fine highs that won't survive.

| File | Shown as | Now (placeholder) | Aim for |
|---|---|---|---|
| `airhorn.wav` | Airhorn | Four detuned saws (233-466 Hz), saturated: short blast, long blast, 1.7 s | Classic stadium/MLG air horn: brassy, loud, slightly distorted |
| `rimshot.wav` | Rimshot | Two synthetic toms, noise snare and cymbal, 2 s | "Ba-dum-tss": two toms then snare and crash |
| `applause.wav` | Applause | Random filtered noise claps, 2.8 s | Small enthusiastic crowd clapping, a cheer optional, fade out |
| `sad_trombone.wav` | Sad trombone | Saw notes Eb4-D4-Db4-C4, last one long with wobble, 2.9 s | "Wah wah wah waaah", muted trombone, wobbly last note |
| `drumroll.wav` | Drumroll | Accelerating noise hits into a crash, 3.4 s | Snare roll building up, finishing with a cymbal crash |
| `crickets.wav` | Crickets | Six groups of 4.6 kHz chirps, 2.5 s | Awkward-silence night crickets |
| `tada.wav` | Ta-da | Two-note pickup into a C-major saw chord, 1.6 s | Triumphant brass "ta-DA!" fanfare |

## FL Studio notes

- Project at 48 kHz (Options, Audio settings). Export each sound as its
  own WAV (File, Export, WAV; 24-bit, "Leave remainder" off or trimmed).
- Useful stock tools: FL Keys / Sytrus / 3x Osc for chimes and blips,
  FPC or drum samples for rimshot and drumroll, Fruity Limiter and the
  Wave Candy loudness meter (or Youlean) to hit -16 LUFS on pads.
- Use only sounds you made or samples whose licence allows redistribution
  in an app: these files ship inside a public download. No clips from
  films, games or songs.

## Checking the result

From the repository root:

```bash
cargo test -p discostu soundpad
```

That checks every built-in pad decodes, is 0.5-10 s long, and lands within
1.5 LU of -16 LUFS after the app's gain. Then run the app and listen:
join, leave and switch channels, share a screen with a second instance
watching (see "Testing on one machine" in the top-level README), and press
every pad.
