# discostu

Peer-to-peer voice chat and screen sharing for Windows, in Rust, with an
[Iced](https://iced.rs) UI. Friends meet through a small broker; voice and
video go directly between the two machines, encrypted, never through a server.

```
app/       the Windows app (cargo run --release)
proto/     wire formats, identities, QUIC/TLS setup: shared, cross-platform
broker/    the internet meeting point: Linux, Docker, Fly.io
```

Building the app needs LLVM (for the ASIO bindings; `.cargo/config.toml`
points `LIBCLANG_PATH` at `C:/Program Files/LLVM/bin`). The asio-sys build
script downloads Steinberg's ASIO SDK on first build, and `app/build.rs`
embeds the app icon with the Windows SDK's `rc.exe`.

Named after Disco Stu. The icon and palette (lavender shirt, pink flames, gold
medallion) are his; the artwork is © 20th Television, so keep builds private.
`app/assets/disco-stu.ai` is a fan vector tracing; `cargo run --example
make_art` converts it to SVG and regenerates the badge, `icon.png` and
`discostu.ico`.

## Connections

Everything runs over **QUIC** (quinn) on one UDP port (47802):

- One connection per peer: a control stream (status, channel) plus voice and
  screen-share audio as unreliable datagrams.
- Watching a screen opens a second connection to the same peer, so video has
  its own congestion control and can never delay voice.
- TLS 1.3 always. Each install has a self-signed certificate made on first
  run (`identity.bin` in the config folder); its SHA-256 fingerprint is the
  peer id, so ids can't be faked.

**Groups.** A friends group has a name and a random code
(`XXXX-XXXX-XXXX-XXXX`, 80 bits). Make one with **+** at the bottom of the
group rail (the strip on the far left), give it a name, and send the code to
friends; they paste it in the same place. Only codes the app made are
accepted: made-up ones like `TEST-TEST-TEST-TEST` would be easy to guess,
and the code is all that keeps a group private. You can be in several groups and
switch between them in the rail; you're connected to one at a time.

Everyone's id is 128 bits of their certificate's SHA-256, and TLS proves
they hold that certificate's key, so passing as someone else would take
about 2^128 tries.

Peers prove they know the code with an HMAC over the TLS session's exported
keying material, which ties the proof to that one connection: nobody can
replay it or sit in the middle, the broker included. The broker keeps each
group's name: the creator's app sends it with its first connection, and it
sticks. Groups made before names existed show as "Group XXXX" (the start of
their code).

**Finding each other** (only through the broker; there's no LAN discovery):

1. The app keeps a QUIC connection to the broker from the same UDP socket.
   The broker tells every group member the others' addresses: the public
   address it sees each at, their LAN addresses (for friends behind the same
   router), global IPv6 addresses, and a router port mapping if one exists.
2. Both sides then dial every address at once. Each side's outgoing packets
   open its own router for the other: **UDP hole punching**. Works for most
   home connections.
3. **Port mapping**: on start the app asks the router to forward its port
   (UPnP, then PCP/NAT-PMP). That makes it reachable even when the other side
   is behind a strict NAT. The mapping is renewed while the app runs and
   removed on exit. Behind carrier-grade NAT it can't help, and the app says so.
4. If both sides are behind strict NATs with no mapping, they can't connect:
   the broker never relays. The sidebar lists them as "connecting…".

## Channels

You start out in no channel: no voice goes in or out until you click one.
**Disconnect** (the red button in the dock or the "Voice connected" panel)
leaves it again. Friends who are online but not in a channel are listed
under **Online**. Channels belong to the group and are kept by the broker (on
disk, so they survive restarts):

- A channel lasts until its creator deletes it, online or not: someone's PC
  going to sleep doesn't empty a channel everyone else is talking in.
- Only the creator can delete it; anyone in it is then disconnected.
- You only hear and send voice to people in your channel. Audio flows directly
  between members, so channels add no latency.

## Sounds

Only you hear these, and only for your own channel:

| When | File (`app/assets/sounds/`) |
|---|---|
| Someone joins / leaves your channel | `enters.wav` / `leaves.wav` |
| You join a channel / disconnect / move to another channel | `events/you_joined_channel.wav` / `events/you_left_channel.wav` / `events/you_switched_channel.wav` |
| Someone in your channel (or you) starts / stops sharing a screen | `events/stream_started.wav` / `events/stream_ended.wav` |
| Someone starts / stops watching your share (only you, the sharer, hear it) | `events/viewer_joined.wav` / `events/viewer_left.wav` |

Coming or going while sharing plays only the join/leave sound. The files in
`events/` and `soundpad/` are synthesized placeholders: replace them with real
recordings under the same names (16-bit WAV, any rate, mono or stereo).

## Soundpad

The speaker button in the dock (while in a channel) opens the soundpad.
Pressing a pad plays it to everyone in your channel, and to you. It's sent
as its own stereo stream (`Pad` datagrams, only while a sound plays), so
everyone controls how loud everyone's sounds are with the soundpad volume
slider, scaled by each person's own volume. Pressing another pad cuts off the
one playing; pads go out even while you're muted.

- Built-in pads (`assets/sounds/soundpad/`): airhorn, rimshot, applause,
  sad trombone, drumroll, crickets, ta-da.
- **+ Add sound** takes mp3, m4a/aac, ogg/vorbis, flac or wav files up to 10
  seconds. They're copied to `<config dir>/soundpad/<group code>/` and listed
  in `config.json` under that group: each group has its own, and they never
  leave your computer (the others hear them through the stream). The pencil
  renames or removes them.
- Every sound plays at **-16 LUFS** (ITU-R BS.1770 integrated loudness,
  K-weighted and gated). An added sound is measured once, when added, and its
  gain is saved with it; built-in ones are measured when first played. Gain is
  capped at ±24 dB and never pushes peaks more than 6 dB past full scale (the
  soft limiter rounds them off); beyond that it plays a little quieter.

## Broker

`broker/` is a small tokio + quinn server: presence, address exchange, and
each group's name and channels, nothing else. It never sees group codes (only a hash),
never relays media, and can't impersonate peers. Its own certificate is
self-signed; apps pin its fingerprint on first connect (Settings → Connection
has "Trust new key" for when you redeploy with a new identity). It takes at
most 2000 connections, 16 per address (an IPv4 address or IPv6 /64), so
nobody can fill it with throwaway identities.

Configuration: `BROKER_BIND` (default `0.0.0.0:47900`), `BROKER_DATA`
(default `./broker-data`): the identity key (`identity.bin`) and `broker.db`,
an SQLite database of each group's name and channels. Who's online is only
kept in memory.

`migrate-json` (built alongside, and run before the broker in the Docker
image) copies a `groups.json` or `channels.json` from older brokers into
`broker.db` once and renames it to `*.migrated`. Their channel owners are
old 64-bit ids, so those channels stay undeletable until their owner next
connects and the broker re-keys them to the full id (`Store::claim_legacy`).
Both are temporary: delete them and the Dockerfile line once production has
migrated.

```
cargo run -p discostu-broker                      # locally
fly deploy . --config broker/fly.toml --dockerfile broker/Dockerfile
```

Pushes to `master` that touch `broker/` or `proto/` are tested and deployed
by `.github/workflows/broker.yml` (needs the `FLY_API_TOKEN` repository
secret: `fly tokens create deploy -a discostu-broker`).

On Fly.io, UDP needs a dedicated IPv4 (`fly ips allocate-v4`) and binds
`fly-global-services`; the identity and `broker.db` live on a volume
(`fly volumes create broker_data -s 1`). The app's default broker is
`discostu-broker.fly.dev`.

## Audio

- **ASIO** (default when a hardware ASIO driver is installed): buffers start
  at 64 frames (1.3 ms) and step up only if the driver glitches. Input and
  output share one clock. Pick the mic channel on multi-input interfaces.
- **WASAPI** (native, no driver needed) works with any device. Shared mode
  asks Windows for the smallest engine period the driver supports (2.7 ms on
  Microsoft's in-box drivers, 10 ms on many vendor drivers) and keeps only one
  period plus 2.5 ms queued; games and other apps can still use the mic.
  Optional **exclusive mode** bypasses the Windows audio engine for ~3 ms
  periods, but locks other apps out of the devices.
  `discostu --audio-devices` lists each device's supported periods.
- ASIO wrappers (FL Studio ASIO, ASIO4ALL, FlexASIO) sit on top of WASAPI and
  are never faster than native WASAPI.
- Raw 48 kHz PCM in 2.5 ms QUIC datagrams (no codec delay). Adaptive jitter
  buffer down to 1 block. Clock drift is absorbed by ±0.3% resampling, never
  by dropping samples.

**Voice processing** (`app/src/audio`, one 2.5 ms tick): echo cancellation
(NLMS with GCC-PHAT delay estimation, two-filter double-talk protection,
crossfaded bypass), a voice-profile gate with 250 ms hold, same-room
separation (levels tell who is talking: a roommate talking alone closes your
outgoing mic so their voice never comes back to them, and your voice profile
only learns from speech that is yours; incoming streams are never modified),
and a soft limiter instead of hard clipping. Same-room friends always stay
audible in your headphones.

**Noise suppression** (opt-in, Settings): a small recurrent network (two
128-unit GRUs, 850 KB of weights compiled in) predicts 32 band gains every
2.5 ms from the last 21 ms of mic audio, and a minimum-phase FIR filter built
from those gains cleans the same block, crossfading from the previous filter.
It never waits for future samples, so it adds no latency; at full gain it is
an exact passthrough. It costs about 60 µs per block. Training (Python,
PyTorch, DNS Challenge speech and noise) lives in `train/`; see
`train/README.md`.

## Screen sharing

Windows Graphics Capture (a whole screen or a single window, cursor
included) → D3D11 video processor BGRA→NV12 on the GPU → **hardware H.264**
through Media Foundation (NVENC / AMF / Quick Sync) in low-latency mode, no
B-frames. Decoded with DXVA (software fallback, or force it with
`DISCOSTU_SW_DECODE=1`) and converted NV12→RGB in a wgpu shader.

Each viewer has its own short queue, and the QUIC send window is kept small
(1 MB). A viewer that falls behind drops its backlog and resyncs on a fresh
keyframe, so it never adds lag for anyone.

**Share audio**: per-process loopback. Sharing a screen sends every app's
sound *except discostu's* (no echo of the call). Sharing a window sends only
that app's sound.

If no hardware encoder exists, screen shares fall back to a lossless tile codec.

## Testing on one machine

Set `DISCOSTU_ISOLATED=1` on test instances: they skip router port mapping
(`DISCOSTU_UPNP=1` turns it back on). Give each its own `DISCOSTU_PROFILE`
and a group code nobody else uses. ASIO drivers allow one client at a time,
so give the second instance WASAPI:

```
cargo run -p discostu-broker                       # BROKER_BIND=127.0.0.1:47900
DISCOSTU_PROFILE=a discostu --headless --broker 127.0.0.1 --group K7QM-2XRB-WN4D-HZ8P --create-channel jam --share
DISCOSTU_PROFILE=b discostu --headless --broker 127.0.0.1 --group K7QM-2XRB-WN4D-HZ8P --join-any --watch --leave-after 20
discostu --headless --broker 127.0.0.1 --new-group "Jam crew"   # prints the new code
discostu --headless --share-window "visual studio code"
DISCOSTU_PROFILE=a discostu --headless --add-pad boing.mp3          # adds it to the group's soundpad
DISCOSTU_PROFILE=a discostu --headless --join-any --pad builtin:airhorn --pad-at 5
discostu --audio-devices                           # periods, formats, ASIO drivers
```

Peers only talk to the same protocol version (currently 5, part of the QUIC
ALPN), and apps to the same broker protocol (`discostu-broker/3`), so update
every machine and the broker together.

`cargo test --workspace` covers the DSP, the resampler, the jitter buffer,
the codec, the wire formats and the group proofs.
