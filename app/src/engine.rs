//! The backend the UI talks to: owns peers, audio, and screen sharing.
//!
//! UI calls are cheap, non-blocking methods; the UI reads state by polling
//! [`Engine::snapshot`] (high-rate data like levels lives in atomics, so a
//! snapshot is just a few loads).
//!
//! What others know about us ([`PeerStatus`]: name, mute, screen share,
//! channel) is never sent by hand. [`Engine::local_status`] derives it from
//! our state and [`Engine::publish`] puts it in a watch channel; every peer
//! connection and the broker client follow that channel and send whenever it
//! changes. Actions publish straight away, and a housekeeping tick publishes
//! too, so a change nobody announced (a shared window closing) still reaches
//! everyone within a tick.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use discostu_proto::broker::{ChannelEntry, Member, Presence, ToBroker};
use discostu_proto::identity::{self, Group, Identity};
use parking_lot::{Mutex, RwLock};
use tokio::sync::{mpsc, watch};

use crate::audio::jitter::JitterStats;
use crate::audio::{
    AudioSettings, AudioShared, Cue, DeviceSpec, DeviceStatus, Driver, NetStats, PeerAudio, ProfileEdit, ProfileView,
};
use crate::config::{Config, SavedGroup};
use crate::soundpad::{self, PadView};
use crate::net::{self, Link, portmap::PortMap, quic};
use crate::protocol::{Channel, ChannelId, ChannelRef, Ctrl, PeerId, PeerStatus, ShareInfo};
use crate::screen::{Hub, HubStats, Pass, Source, VideoSink, VideoStats, Viewer};

/// Most a quiet mic can be boosted.
pub const MAX_MIC_GAIN_DB: f32 = 30.0;

/// A channel we created stays listed this long before the broker confirms it.
const PENDING_CHANNEL: Duration = Duration::from_secs(10);
/// How often [`Engine::housekeeping`] runs.
const HOUSEKEEPING: Duration = Duration::from_millis(250);
/// Longest group or channel name.
const MAX_NAME: usize = 32;

pub struct Peer {
    pub id: PeerId,
    /// Where their packets come from (LAN, public, or mapped address).
    pub addr: SocketAddr,
    pub status: Mutex<PeerStatus>,
    /// Their status has arrived: until then `status.channel` says "no
    /// channel" whether they're in one or not.
    heard: AtomicBool,
    pub conn: quinn::Connection,
    /// One-off messages (our status goes out by itself, see [`Engine::publish`]).
    ctrl: mpsc::UnboundedSender<Ctrl>,
    /// Which side opened this connection (for duplicate resolution).
    pub initiator: PeerId,
    pub serial: u64,
    pub audio: Arc<PeerAudio>,
    pub rtt_us: AtomicU64,
    pub best_rtt_us: AtomicU64,
    /// Their clock minus ours, from the lowest-RTT ping samples.
    pub clock_offset_us: Arc<AtomicI64>,
    pub last_pong_us: AtomicU64,
}

impl Peer {
    pub fn send(&self, msg: &Ctrl) -> bool {
        self.ctrl.send(msg.clone()).is_ok()
    }

    pub fn close(&self) {
        self.conn.close(0u32.into(), b"bye");
    }

    pub fn link(&self) -> Link {
        Link(self.conn.clone())
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum BrokerStatus {
    /// No group, or no broker configured.
    #[default]
    Off,
    Connecting,
    /// `observed`: our public address as the broker sees it.
    Connected { observed: SocketAddr },
    Failed(String),
}

/// The running engine, for a clean shutdown when the window closes.
static RUNNING: Mutex<Option<std::sync::Weak<Engine>>> = Mutex::new(None);

/// Shuts the running engine down (peers told, router mapping removed).
pub fn shutdown_running() {
    if let Some(e) = RUNNING.lock().take().and_then(|w| w.upgrade()) {
        e.shutdown();
    }
}

pub struct Engine {
    pub me: PeerId,
    pub net: quic::Net,
    pub audio: Arc<AudioShared>,
    cfg: Mutex<Config>,
    /// The group we're in; `None`: no group, so nobody to connect to.
    group: RwLock<Option<Group>>,
    pub peers: RwLock<HashMap<PeerId, Arc<Peer>>>,
    pub connecting: Mutex<HashSet<PeerId>>,
    /// Our status as peers and the broker last got it (see [`Engine::publish`]).
    status: watch::Sender<PeerStatus>,
    share: Mutex<Option<Hub>>,
    /// Who we're sending our screen to (see [`Engine::enforce_viewers`]).
    screen_viewers: Mutex<Vec<ScreenViewer>>,
    watching: Mutex<Option<(PeerId, Viewer)>>,
    serials: AtomicU64,
    muted: AtomicBool,
    deafened: AtomicBool,
    /// The voice channel we're in; `None`: none, no voice in or out.
    channel: Mutex<Option<ChannelRef>>,
    /// One-shot message for the UI (e.g. "channel closed").
    notice: Mutex<Option<String>>,
    /// Wakes the broker client when the group or broker address changes.
    pub broker_changed: tokio::sync::Notify,
    /// Messages to the broker while connected.
    pub broker_tx: Mutex<Option<mpsc::UnboundedSender<ToBroker>>>,
    broker_status: Mutex<BrokerStatus>,
    /// Members of our group online at the broker (us included).
    members: Mutex<Vec<Member>>,
    /// The group's open channels, as last heard from the broker (kept while
    /// it's briefly unreachable).
    channels: Mutex<Vec<ChannelEntry>>,
    /// Ours, created but not yet in a broker update.
    pending_channels: Mutex<Vec<(Channel, Instant)>>,
    portmap: Mutex<PortMap>,
    /// What the broker last heard from us.
    last_presence: Mutex<Option<Presence>>,
    /// Our channel and who was in it at the last reroute, to play the
    /// enter/leave sounds when that changes.
    company: Mutex<(Option<ChannelRef>, HashSet<PeerId>)>,
    /// Screen shares around us at the last look, for their sounds.
    shares: Mutex<ShareScene>,
    /// Soundpad sounds decoded so far.
    pads: soundpad::Cache,
}

/// Someone we're sending our screen to, over its own connection.
struct ScreenViewer {
    peer: PeerId,
    conn: quinn::Connection,
    pass: Pass,
}

/// What [`Engine::share_cues`] compares against.
#[derive(Default)]
struct ShareScene {
    here: Option<ChannelRef>,
    /// Peers in our channel, and those of them sharing.
    present: HashSet<PeerId>,
    sharing: HashSet<PeerId>,
    /// We share, and this many people watch.
    mine: bool,
    viewers: usize,
}

#[derive(Debug, Clone, Default)]
pub struct MeView {
    pub id: PeerId,
    pub name: String,
    pub muted: bool,
    pub deafened: bool,
    pub level: f32,
    pub speaking: bool,
    pub sharing: Option<ShareInfo>,
    pub share: Option<HubStats>,
    pub profile_progress: f32,
    pub echo_delay_ms: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct PeerView {
    pub id: PeerId,
    pub name: String,
    pub addr: SocketAddr,
    /// "LAN" or "internet", plus ", IPv6" when connected over IPv6.
    pub path: &'static str,
    pub muted: bool,
    pub deafened: bool,
    pub sharing: Option<ShareInfo>,
    pub rtt_us: u64,
    pub speaking: bool,
    pub colocated: bool,
    pub volume: f32,
    pub jitter: JitterStats,
    pub net: NetStats,
    pub stream_jitter: JitterStats,
    pub stream_net: NetStats,
    /// Their screen-share audio is arriving.
    pub streaming: bool,
    /// One of their soundpad sounds is playing.
    pub pad: bool,
    pub channel: Option<ChannelRef>,
}

/// A group we belong to, for the sidebar.
#[derive(Debug, Clone)]
pub struct GroupView {
    /// Normalized code (what [`Engine::switch_group`] takes).
    pub code: String,
    /// The broker's name for it, or a fallback for groups made before names.
    pub name: String,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct ChannelView {
    pub at: ChannelRef,
    pub name: String,
    pub host: String,
    pub mine: bool,
}

/// Group members the broker says are online but we have no connection to
/// (yet, or at all: both behind strict NATs).
#[derive(Debug, Clone)]
pub struct WaitingView {
    pub name: String,
}

#[derive(Debug, Clone, Default)]
pub struct InternetView {
    /// The active group's code as `XXXX-XXXX-…`, empty without a group.
    pub group_code: String,
    /// The active group's name, empty without a group.
    pub group_name: String,
    pub broker: String,
    pub status: BrokerStatus,
    pub portmap: PortMap,
    pub waiting: Vec<WaitingView>,
    /// Our public IPv6 addresses (empty: the provider gives us none).
    pub ipv6: Vec<std::net::IpAddr>,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub me: MeView,
    pub peers: Vec<PeerView>,
    /// Our channel; `None`: not in one.
    pub channel: Option<ChannelRef>,
    /// Every open channel of the group: ours first, then by host.
    pub channels: Vec<ChannelView>,
    /// Every group we're in, in sidebar order.
    pub groups: Vec<GroupView>,
    pub internet: InternetView,
    pub devices: DeviceStatus,
    pub watching: Option<PeerId>,
    pub video: Option<VideoStats>,
    pub playback_underruns: u64,
    pub send_errors: u64,
    pub echo_cancel: bool,
    pub crosstalk_cancel: bool,
    pub noise_gate: bool,
    pub noise_suppression: bool,
    pub suppression_amount: f32,
    pub share_audio: bool,
    pub stream_volume: f32,
    /// The active group's soundpad.
    pub pads: Vec<PadView>,
    pub pad_volume: f32,
    /// One of our soundpad sounds is going out.
    pub pad_playing: bool,
    /// Top of the per-person volume sliders.
    pub max_volume: f32,
    pub mic_gain_db: f32,
    pub profile: ProfileView,
    pub profile_learning: bool,
    pub gate_threshold: f32,
    pub dsp_load: f32,
}

fn profile_file(base: &str, ext: &str) -> String {
    match std::env::var("DISCOSTU_PROFILE") {
        Ok(p) if !p.is_empty() => format!("{base}-{p}.{ext}"),
        _ => format!("{base}.{ext}"),
    }
}

impl Engine {
    pub fn start() -> Result<Arc<Self>, String> {
        single_instance()?;
        let mut cfg = Config::load();
        if cfg.audio_driver.is_none() {
            // First run: prefer a real ASIO driver when one is installed.
            cfg.audio_driver = Some(match preferred_asio_driver() {
                Some(d) => {
                    cfg.input_device = Some(d.clone());
                    cfg.output_device = Some(d);
                    Driver::Asio
                }
                None => Driver::Wasapi,
            });
            cfg.save();
        }
        let identity = Identity::load_or_create(&Config::dir().join(profile_file("identity", "bin")))
            .map_err(|e| format!("identity: {e}"))?;
        let net = quic::Net::start(&identity).map_err(|e| format!("network: {e}"))?;
        let audio = AudioShared::start(
            AudioSettings {
                spec: device_spec(&cfg),
                stream_volume: cfg.stream_volume,
                pad_volume: cfg.soundpad_volume,
                mic_gain_db: cfg.mic_gain_db,
                profile_learning: cfg.profile_learning,
                gate_threshold: cfg.gate_threshold,
                echo_cancel: cfg.echo_cancel,
                crosstalk_cancel: cfg.crosstalk_cancel,
                noise_gate: cfg.noise_gate,
                noise_suppression: cfg.noise_suppression,
                suppression_amount: cfg.suppression_amount,
                profile_path: Config::dir().join(profile_file("voice-profile", "json")),
            },
        );
        let group = cfg.active_group.as_deref().map(Group::from_code);
        let status = PeerStatus { name: cfg.name.clone(), ..Default::default() };
        let engine = Arc::new(Self {
            me: identity.id,
            net,
            audio,
            cfg: Mutex::new(cfg),
            group: RwLock::new(group),
            peers: RwLock::new(HashMap::new()),
            connecting: Mutex::new(HashSet::new()),
            status: watch::Sender::new(status),
            share: Mutex::new(None),
            screen_viewers: Mutex::new(Vec::new()),
            watching: Mutex::new(None),
            serials: AtomicU64::new(1),
            muted: AtomicBool::new(false),
            deafened: AtomicBool::new(false),
            channel: Mutex::new(None),
            notice: Mutex::new(None),
            broker_changed: tokio::sync::Notify::new(),
            broker_tx: Mutex::new(None),
            broker_status: Mutex::new(BrokerStatus::Off),
            members: Mutex::new(Vec::new()),
            channels: Mutex::new(Vec::new()),
            pending_channels: Mutex::new(Vec::new()),
            portmap: Mutex::new(PortMap::Trying),
            last_presence: Mutex::new(None),
            company: Mutex::new((None, HashSet::new())),
            shares: Mutex::new(ShareScene::default()),
            pads: soundpad::Cache::default(),
        });
        quic::spawn_accept(engine.clone());
        net::media::spawn_pinger(engine.clone());
        net::broker::spawn(engine.clone());
        net::portmap::spawn(engine.clone());
        let weak = Arc::downgrade(&engine);
        net::rt().spawn(async move {
            let mut tick = tokio::time::interval(HOUSEKEEPING);
            loop {
                tick.tick().await;
                let Some(engine) = weak.upgrade() else { break };
                engine.housekeeping();
            }
        });
        *RUNNING.lock() = Some(Arc::downgrade(&engine));
        Ok(engine)
    }

    /// Catches what changes without anyone calling us: a share whose window
    /// closed, someone starting or stopping to watch ours, and through
    /// [`Self::publish`], any status nobody published.
    fn housekeeping(&self) {
        self.reap_share();
        self.enforce_viewers();
        self.publish();
    }

    /// Leaves cleanly: tells peers, removes the router port mapping.
    pub fn shutdown(&self) {
        for p in self.peers.read().values() {
            p.send(&Ctrl::Bye);
        }
        net::portmap::release();
        self.net.endpoint.close(0u32.into(), b"bye");
    }

    pub fn name(&self) -> String {
        self.cfg.lock().name.clone()
    }

    pub fn group(&self) -> Option<Group> {
        self.group.read().clone()
    }

    /// What peers and the broker should know about us, from our state.
    pub fn local_status(&self) -> PeerStatus {
        PeerStatus {
            name: self.name(),
            muted: self.muted.load(Ordering::Relaxed),
            deafened: self.deafened.load(Ordering::Relaxed),
            sharing: self.share.lock().as_ref().filter(|h| !h.is_stopped()).map(|h| h.info()),
            channel: *self.channel.lock(),
        }
    }

    /// Makes our current status the one peers and the broker get. Cheap and
    /// idempotent: nothing is sent unless something changed.
    pub fn publish(&self) {
        let now = self.local_status();
        self.status.send_if_modified(|last| {
            let changed = *last != now;
            if changed {
                *last = now;
            }
            changed
        });
        self.share_cues();
    }

    /// Plays the screen-share sounds for what changed since the last look:
    /// someone in our channel (or we, anywhere) starting or ending a share,
    /// and people starting or stopping to watch ours. Coming or going while
    /// sharing gets the enter/leave sound only.
    fn share_cues(&self) {
        let here = *self.channel.lock();
        let hub = self.share_hub();
        let mine = hub.is_some();
        let viewers = hub.map_or(0, |h| h.stats().viewers);
        let (mut present, mut sharing) = (HashSet::new(), HashSet::new());
        if here.is_some() {
            for p in self.peers.read().values() {
                let st = p.status.lock();
                if st.channel == here && p.heard.load(Ordering::Relaxed) {
                    present.insert(p.id);
                    if st.sharing.is_some() {
                        sharing.insert(p.id);
                    }
                }
            }
        }
        let mut last = self.shares.lock();
        // Leaving the channel ends our share too; its leave sound covers both.
        let (mut started, mut ended) = (mine && !last.mine, !mine && last.mine && last.here == here);
        if last.here == here {
            started |= sharing.iter().any(|id| last.present.contains(id) && !last.sharing.contains(id));
            ended |= last.sharing.iter().any(|id| present.contains(id) && !sharing.contains(id));
        }
        if started {
            self.audio.play_cue(Cue::StreamStarted);
        }
        if ended {
            self.audio.play_cue(Cue::StreamEnded);
        }
        if mine && last.mine && viewers != last.viewers {
            self.audio.play_cue(if viewers > last.viewers { Cue::ViewerJoined } else { Cue::ViewerLeft });
        }
        *last = ShareScene { here, present, sharing, mine, viewers };
    }

    /// Our status, now and whenever it changes. The current one counts as
    /// unseen, so a new connection sends it first thing.
    pub fn status_updates(&self) -> watch::Receiver<PeerStatus> {
        let mut rx = self.status.subscribe();
        rx.mark_changed();
        rx
    }

    pub fn share_hub(&self) -> Option<Hub> {
        self.share.lock().clone().filter(|h| !h.is_stopped())
    }

    pub fn notify(&self, msg: String) {
        *self.notice.lock() = Some(msg);
    }

    // --- peer lifecycle (called from net tasks) ---------------------------

    /// Installs a handshaken connection. Returns the peer if this connection
    /// won duplicate resolution.
    pub fn register(
        &self,
        id: PeerId,
        name: &str,
        conn: quinn::Connection,
        ctrl: mpsc::UnboundedSender<Ctrl>,
        initiator: PeerId,
    ) -> Option<Arc<Peer>> {
        let preferred = self.me.min(id);
        let mut peers = self.peers.write();
        let mut status = PeerStatus { name: name.to_string(), ..Default::default() };
        let mut heard = false;
        if let Some(existing) = peers.get(&id) {
            // Both sides apply the same rule, so they keep the same connection.
            if existing.initiator == preferred && initiator != preferred {
                return None;
            }
            existing.close();
            // Same person, new connection: they haven't gone anywhere.
            status = existing.status.lock().clone();
            heard = existing.heard.load(Ordering::Relaxed);
        }
        let volume = self.cfg.lock().peer_volumes.get(&id).copied().unwrap_or(1.0);
        let audio = self.audio.add_peer(id, Link(conn.clone()), volume);
        let peer = Arc::new(Peer {
            id,
            addr: quic::remote_addr(&conn),
            status: Mutex::new(status),
            heard: AtomicBool::new(heard),
            conn,
            ctrl,
            initiator,
            serial: self.serials.fetch_add(1, Ordering::Relaxed),
            audio,
            rtt_us: AtomicU64::new(0),
            best_rtt_us: AtomicU64::new(u64::MAX),
            clock_offset_us: Arc::new(AtomicI64::new(0)),
            last_pong_us: AtomicU64::new(crate::clock::now_us()),
        });
        peers.insert(id, peer.clone());
        drop(peers);
        self.connecting.lock().remove(&id);
        self.reroute();
        Some(peer)
    }

    pub fn unregister(&self, id: PeerId, serial: u64) {
        let mut peers = self.peers.write();
        if peers.get(&id).is_some_and(|p| p.serial == serial) {
            if let Some(p) = peers.remove(&id) {
                p.close();
            }
            drop(peers);
            self.audio.remove_peer(id);
            self.reroute();
            let mut w = self.watching.lock();
            if w.as_ref().is_some_and(|(pid, _)| *pid == id) {
                *w = None;
            }
        }
    }

    pub fn on_status(&self, id: PeerId, status: PeerStatus) {
        let stopped_sharing = status.sharing.is_none();
        if let Some(p) = self.peers.read().get(&id) {
            *p.status.lock() = status;
            p.heard.store(true, Ordering::Relaxed);
        }
        self.reroute();
        if stopped_sharing {
            let mut w = self.watching.lock();
            if w.as_ref().is_some_and(|(pid, _)| *pid == id) {
                *w = None;
            }
        }
    }

    // --- broker (called from net::broker) ------------------------------------

    /// The group and broker to connect to; `None` without a group or with
    /// the broker turned off.
    pub fn broker_target(&self) -> Option<(Group, String)> {
        let group = self.group()?;
        let broker = self.cfg.lock().broker.trim().to_string();
        (!broker.is_empty()).then_some((group, broker))
    }

    /// The name we know `group` by, to name it at the broker if it has none.
    pub fn group_name(&self, group: &Group) -> Option<String> {
        self.cfg.lock().groups.iter().find(|g| g.code == group.code).and_then(|g| g.name.clone())
    }

    pub fn broker_pin(&self, broker: &str) -> Option<String> {
        self.cfg.lock().broker_pins.get(broker).cloned()
    }

    pub fn set_broker_pin(&self, broker: &str, fingerprint: String) {
        let mut cfg = self.cfg.lock();
        cfg.broker_pins.insert(broker.to_string(), fingerprint);
        cfg.save();
    }

    pub fn set_broker_status(&self, status: BrokerStatus) {
        *self.broker_status.lock() = status;
    }

    /// `group`: the one this session is for (we may have switched since).
    pub fn on_broker_state(&self, group: &Group, name: Option<String>, members: Vec<Member>, channels: Vec<ChannelEntry>) {
        if self.group().is_none_or(|g| g.code != group.code) {
            return;
        }
        if let Some(name) = name {
            let mut cfg = self.cfg.lock();
            if let Some(g) = cfg.groups.iter_mut().find(|g| g.code == group.code)
                && g.name.as_deref() != Some(&name)
            {
                g.name = Some(name);
                cfg.save();
            }
        }
        self.pending_channels.lock().retain(|(c, at)| {
            at.elapsed() < PENDING_CHANNEL && !channels.iter().any(|e| e.owner == self.me && e.channel.id == c.id)
        });
        self.remember_names(members.iter().map(|m| (m.id, m.name.as_str())));
        *self.members.lock() = members;
        *self.channels.lock() = channels;
        self.reroute();
    }

    /// Keeps who-is-who across sessions, so a channel made by someone who's
    /// offline still says who made it.
    fn remember_names<'a>(&self, seen: impl Iterator<Item = (PeerId, &'a str)>) {
        let mut cfg = self.cfg.lock();
        let mut changed = false;
        for (id, name) in seen {
            if id != self.me && cfg.known_names.get(&id).map(String::as_str) != Some(name) {
                cfg.known_names.insert(id, name.to_string());
                changed = true;
            }
        }
        if changed {
            cfg.save();
        }
    }

    pub fn on_broker_lost(&self) {
        self.members.lock().clear();
        *self.broker_tx.lock() = None;
    }

    pub fn broker_members(&self) -> Vec<Member> {
        self.members.lock().clone()
    }

    /// What the group should know about us.
    pub fn presence(&self) -> Presence {
        let port = self.net.port;
        let mut addrs: Vec<SocketAddr> = Vec::new();
        if let PortMap::Mapped { addr: a, .. } = *self.portmap.lock() {
            addrs.push(a);
        }
        addrs.extend(net::local_ipv4s().into_iter().map(|ip| SocketAddr::new(ip, port)));
        if self.net.ipv6 {
            addrs.extend(net::global_ipv6s().into_iter().map(|ip| SocketAddr::new(ip, port)));
        }
        Presence { name: self.name(), addrs, channel: *self.channel.lock() }
    }

    fn send_presence(&self) {
        let presence = self.presence();
        if let Some(tx) = self.broker_tx.lock().as_ref() {
            let _ = tx.send(ToBroker::Presence(presence.clone()));
        }
        *self.last_presence.lock() = Some(presence);
    }

    /// Tells the broker about us if anything it knows changed: our name or
    /// channel (on every status change), or our addresses (a new DHCP lease,
    /// Windows rotating its temporary IPv6 addresses, a network switch).
    pub fn refresh_presence(&self) {
        if self.last_presence.lock().as_ref() != Some(&self.presence()) {
            self.send_presence();
        }
    }

    /// Channels from before they lived on the broker: handed over once.
    pub fn take_legacy_channels(&self) -> Vec<Channel> {
        let mut cfg = self.cfg.lock();
        let legacy = std::mem::take(&mut cfg.channels);
        if !legacy.is_empty() {
            cfg.save();
        }
        legacy
    }

    pub fn set_portmap(&self, state: PortMap) {
        let changed = {
            let mut p = self.portmap.lock();
            let changed = *p != state;
            *p = state;
            changed
        };
        if changed {
            self.refresh_presence();
        }
    }

    // --- UI actions ---------------------------------------------------------

    /// Makes `code` (one of our groups) the active group; `None`: no group.
    /// Drops current connections: they belong to the old group.
    pub fn switch_group(&self, code: Option<&str>) {
        let code = code.map(identity::normalize);
        {
            let mut cfg = self.cfg.lock();
            if cfg.active_group == code || code.as_ref().is_some_and(|c| !cfg.groups.iter().any(|g| &g.code == c)) {
                return;
            }
            cfg.active_group = code.clone();
            cfg.save();
        }
        *self.group.write() = code.as_deref().map(Group::from_code);
        *self.channel.lock() = None;
        self.channels.lock().clear();
        self.pending_channels.lock().clear();
        self.members.lock().clear();
        for p in self.peers.read().values() {
            p.close();
        }
        self.reroute();
        self.publish();
        self.broker_changed.notify_one();
    }

    /// Adds the group with this code (a friend sent it) and switches to it.
    pub fn join_group(&self, code: &str) -> Result<(), String> {
        let code = identity::normalize(code);
        if !identity::is_valid_code(&code) {
            // Codes are a group's only lock: only ones the app made are
            // accepted, never made-up ones like TEST-TEST-TEST-TEST.
            return Err("that isn't a group code: they're 16 letters and digits like K7QM-2XRB-WN4D-HZ8P, made by \"New group\"".into());
        }
        {
            let mut cfg = self.cfg.lock();
            if !cfg.groups.iter().any(|g| g.code == code) {
                cfg.groups.push(SavedGroup { code: code.clone(), name: None });
                cfg.save();
            }
        }
        self.switch_group(Some(&code));
        Ok(())
    }

    /// Starts a new group called `name` and switches to it. Returns its code
    /// (`XXXX-XXXX-…`) to send to friends. The name is given to the broker
    /// when we first connect with it.
    pub fn create_group(&self, name: &str) -> Result<String, String> {
        let name = clip(name);
        if name.is_empty() {
            return Err("give it a name".into());
        }
        let code = identity::normalize(&identity::new_code());
        {
            let mut cfg = self.cfg.lock();
            cfg.groups.push(SavedGroup { code: code.clone(), name: Some(name) });
            cfg.save();
        }
        self.switch_group(Some(&code));
        Ok(identity::pretty_code(&code))
    }

    /// Forgets a group (its code is needed to come back). Leaving the active
    /// group switches to the next one, if any.
    pub fn leave_group(&self, code: &str) {
        let code = identity::normalize(code);
        let next = {
            let mut cfg = self.cfg.lock();
            cfg.groups.retain(|g| g.code != code);
            cfg.save();
            (cfg.active_group.as_deref() == Some(&code)).then(|| cfg.groups.first().map(|g| g.code.clone()))
        };
        if let Some(next) = next {
            self.switch_group(next.as_deref());
        }
    }

    pub fn set_broker(&self, address: &str) {
        {
            let mut cfg = self.cfg.lock();
            let address = address.trim();
            if cfg.broker == address {
                return;
            }
            cfg.broker = address.to_string();
            cfg.save();
        }
        self.broker_changed.notify_one();
    }

    /// Forgets the remembered broker key (after redeploying the broker).
    pub fn forget_broker_key(&self) {
        let mut cfg = self.cfg.lock();
        let broker = cfg.broker.trim().to_string();
        cfg.broker_pins.remove(&broker);
        cfg.save();
        drop(cfg);
        self.broker_changed.notify_one();
    }

    /// Moves us to `to` if that channel is open; `None` leaves voice.
    pub fn join(&self, to: Option<ChannelRef>) -> Result<(), String> {
        if let Some(r) = to
            && !self.channel_open(r)
        {
            return Err("that channel just closed".into());
        }
        *self.channel.lock() = to;
        self.reroute();
        self.publish();
        Ok(())
    }

    /// Leaves our voice channel: no voice in or out until we join another.
    pub fn disconnect(&self) {
        let _ = self.join(None);
    }

    /// Creates a channel (kept by the broker for the group) and moves us in.
    pub fn create_channel(&self, name: &str) -> Result<(), String> {
        let name = clip(name);
        if name.is_empty() {
            return Err("give it a name".into());
        }
        let channel = Channel { id: identity::random_u64(), name };
        {
            let tx = self.broker_tx.lock();
            let tx = tx.as_ref().ok_or("channels live on the broker: wait until you're connected")?;
            let _ = tx.send(ToBroker::CreateChannel(channel.clone()));
        }
        let id = channel.id;
        self.pending_channels.lock().push((channel, Instant::now()));
        self.join(Some(ChannelRef { owner: self.me, id }))
    }

    /// Deletes one of our channels for good; anyone in it leaves voice.
    pub fn delete_channel(&self, id: ChannelId) {
        if let Some(tx) = self.broker_tx.lock().as_ref() {
            let _ = tx.send(ToBroker::DeleteChannel(id));
        }
        self.channels.lock().retain(|e| !(e.owner == self.me && e.channel.id == id));
        self.pending_channels.lock().retain(|(c, _)| c.id != id);
        self.reroute();
        self.publish();
    }

    pub fn take_notice(&self) -> Option<String> {
        self.notice.lock().take()
    }

    /// Open = the broker lists it, or we just made it.
    fn channel_open(&self, r: ChannelRef) -> bool {
        if r.owner == self.me && self.pending_channels.lock().iter().any(|(c, _)| c.id == r.id) {
            return true;
        }
        self.channels.lock().iter().any(|e| e.owner == r.owner && e.channel.id == r.id)
    }

    /// Recomputes who we exchange voice with: the peers in our channel, or
    /// nobody when we're not in one. If our channel was deleted, takes us out.
    fn reroute(&self) {
        let current = *self.channel.lock();
        let mut here = current;
        if let Some(r) = current
            && !self.channel_open(r)
        {
            here = None;
            *self.channel.lock() = None;
            *self.notice.lock() = Some("The channel was deleted by the person who made it.".into());
        }
        if here.is_none() {
            // We share with our channel only; out of voice, nobody may watch.
            self.stop_share();
        }
        let before = self.company.lock().0;
        {
            let mut company = self.company.lock();
            let peers = self.peers.read();
            let mut with_us = HashSet::new();
            for p in peers.values() {
                let in_channel = here.is_some() && p.status.lock().channel == here;
                p.audio.set_in_channel(in_channel);
                if in_channel && p.heard.load(Ordering::Relaxed) {
                    with_us.insert(p.id);
                }
            }
            // Our own moves have their own sounds; nobody else came or went.
            match (company.0, here) {
                (before, now) if before == now => {
                    if with_us.iter().any(|id| !company.1.contains(id)) {
                        self.audio.play_cue(Cue::Enter);
                    } else if company.1.iter().any(|id| !with_us.contains(id)) {
                        self.audio.play_cue(Cue::Leave);
                    }
                }
                (None, Some(_)) => self.audio.play_cue(Cue::YouJoined),
                (Some(_), None) => self.audio.play_cue(Cue::YouLeft),
                (Some(_), Some(_)) => self.audio.play_cue(Cue::YouSwitched),
                (None, None) => unreachable!("covered by the first arm"),
            }
            *company = (here, with_us);
        }
        self.enforce_viewers();
        self.stop_watching_elsewhere(before, here);
        if here != current {
            self.publish();
        } else {
            self.share_cues();
        }
    }

    /// We watch people in our channel only: stops watching once they or we
    /// left it (they stop sending us anything then anyway).
    fn stop_watching_elsewhere(&self, before: Option<ChannelRef>, here: Option<ChannelRef>) {
        let Some(id) = self.watching.lock().as_ref().map(|(id, _)| *id) else { return };
        let with_us = here.is_some() && self.peers.read().get(&id).is_some_and(|p| p.status.lock().channel == here);
        if with_us {
            return;
        }
        {
            let mut w = self.watching.lock();
            if w.as_ref().is_some_and(|(pid, _)| *pid == id) {
                *w = None;
            }
        }
        if here.is_some() && before == here {
            self.notify(format!("{} left the channel, so their screen closed.", self.name_of(id)));
        }
    }

    fn name_of(&self, id: PeerId) -> String {
        if id == self.me {
            return self.name();
        }
        if let Some(p) = self.peers.read().get(&id) {
            return p.status.lock().name.clone();
        }
        if let Some(m) = self.members.lock().iter().find(|m| m.id == id) {
            return m.name.clone();
        }
        self.cfg.lock().known_names.get(&id).cloned().unwrap_or_else(|| "someone".into())
    }

    fn channel_views(&self) -> Vec<ChannelView> {
        let mut all: Vec<(PeerId, Channel)> =
            self.channels.lock().iter().map(|e| (e.owner, e.channel.clone())).collect();
        for (c, _) in self.pending_channels.lock().iter() {
            if !all.iter().any(|(o, x)| *o == self.me && x.id == c.id) {
                all.push((self.me, c.clone()));
            }
        }
        let mut out: Vec<ChannelView> = all
            .into_iter()
            .map(|(owner, c)| ChannelView {
                at: ChannelRef { owner, id: c.id },
                name: c.name,
                host: self.name_of(owner),
                mine: owner == self.me,
            })
            .collect();
        out.sort_by(|a, b| {
            (!a.mine, a.host.to_lowercase(), a.name.to_lowercase()).cmp(&(
                !b.mine,
                b.host.to_lowercase(),
                b.name.to_lowercase(),
            ))
        });
        out
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
        self.audio.muted.store(muted, Ordering::Relaxed);
        self.publish();
    }

    pub fn set_deafened(&self, deafened: bool) {
        self.deafened.store(deafened, Ordering::Relaxed);
        self.audio.deafened.store(deafened, Ordering::Relaxed);
        self.publish();
    }

    pub fn set_name(&self, name: String) {
        let name = clip(&name);
        if name.is_empty() {
            return;
        }
        let mut cfg = self.cfg.lock();
        cfg.name = name;
        cfg.save();
        drop(cfg);
        self.publish();
    }

    /// Starts sharing `source` with our channel. Returns a warning if it had
    /// to fall back.
    pub fn start_share(&self, source: &Source) -> Result<Option<String>, String> {
        if self.channel.lock().is_none() {
            return Err("join a channel to share your screen".into());
        }
        self.stop_share();
        let audio = self.cfg.lock().share_audio;
        let (hub, warning) = Hub::start(source, audio)?;
        *self.share.lock() = Some(hub);
        self.publish();
        Ok(warning)
    }

    pub fn stop_share(&self) {
        // Take it out first: `publish` reads `share` too.
        let hub = self.share.lock().take();
        if let Some(hub) = hub {
            hub.stop();
            self.enforce_viewers();
            self.publish();
        }
    }

    /// May `id` be sent our screen? Only while we share and they're in our
    /// channel, as far as their last status says.
    fn may_watch(&self, id: PeerId) -> bool {
        let here = *self.channel.lock();
        if here.is_none() {
            return false;
        }
        let sharing = self.share.lock().as_ref().is_some_and(|h| !h.is_stopped());
        sharing && self.peers.read().get(&id).is_some_and(|p| p.status.lock().channel == here)
    }

    /// Lets `id` watch our screen over `conn`, if they may. The serve loop
    /// must stop once the returned pass is revoked.
    pub fn admit_viewer(&self, id: PeerId, conn: &quinn::Connection) -> Option<Pass> {
        // Checked under the list's lock, so `enforce_viewers` can't miss them.
        let mut viewers = self.screen_viewers.lock();
        if !self.may_watch(id) {
            return None;
        }
        let pass = Pass::default();
        viewers.push(ScreenViewer { peer: id, conn: conn.clone(), pass: pass.clone() });
        Some(pass)
    }

    /// A serve loop has ended.
    pub fn viewer_done(&self, pass: &Pass) {
        self.screen_viewers.lock().retain(|v| !v.pass.same(pass));
    }

    /// Cuts off everyone who may no longer watch our screen: they left our
    /// channel, we left it or stopped sharing, or they went away. Runs on
    /// every reroute (each status change, peer coming or going, and our own
    /// moves) and on the housekeeping tick.
    pub fn enforce_viewers(&self) {
        self.screen_viewers.lock().retain(|v| {
            if v.conn.close_reason().is_some() {
                return false;
            }
            if self.may_watch(v.peer) {
                return true;
            }
            v.pass.revoke();
            quic::not_in_channel(&v.conn);
            false
        });
    }

    /// Cleans up a share that ended by itself (the shared window closed, the
    /// capture failed) and says so. [`Self::local_status`] already leaves a
    /// stopped share out, so peers hear about it from the next publish.
    fn reap_share(&self) {
        let dead = {
            let mut s = self.share.lock();
            if s.as_ref().is_some_and(|h| h.is_stopped()) { s.take() } else { None }
        };
        if let Some(hub) = dead {
            hub.stop(); // releases the capture and audio loopback
            self.notify("Screen sharing stopped: what you shared went away.".into());
            self.publish();
        }
    }

    /// Opens a second connection to the peer for their screen (blocking).
    /// Only someone in our channel shares with us.
    pub fn watch(self: &Arc<Self>, id: PeerId) -> Result<(), String> {
        let peer = self.peers.read().get(&id).cloned().ok_or("peer is gone")?;
        let here = *self.channel.lock();
        if here.is_none() || peer.status.lock().channel != here {
            return Err("join their channel to watch".into());
        }
        let (conn, send, recv) = net::block_on(quic::open_screen(self.clone(), peer.addr, id))?;
        let viewer = Viewer::start(conn, send, recv, peer.clock_offset_us.clone())?;
        *self.watching.lock() = Some((id, viewer));
        Ok(())
    }

    pub fn unwatch(&self) {
        *self.watching.lock() = None;
    }

    pub fn video_sink(&self) -> Option<Arc<VideoSink>> {
        self.watching.lock().as_ref().map(|(_, v)| v.sink.clone())
    }

    pub fn set_volume(&self, id: PeerId, volume: f32) {
        if let Some(a) = self.audio.peer(id) {
            a.volume.store(volume);
        }
        let mut cfg = self.cfg.lock();
        cfg.peer_volumes.insert(id, volume);
        cfg.save();
    }

    pub fn audio_spec(&self) -> DeviceSpec {
        device_spec(&self.cfg.lock())
    }

    pub fn set_audio_spec(&self, spec: DeviceSpec) {
        let mut cfg = self.cfg.lock();
        cfg.audio_driver = Some(spec.driver);
        cfg.input_device = spec.input.clone();
        cfg.output_device = spec.output.clone();
        cfg.asio_buffer = spec.asio_buffer;
        cfg.mic_channel = spec.mic_channel;
        cfg.exclusive_audio = spec.exclusive;
        cfg.save();
        drop(cfg);
        self.audio.set_spec(spec);
    }

    pub fn set_share_audio(&self, on: bool) {
        let mut cfg = self.cfg.lock();
        cfg.share_audio = on;
        cfg.save();
    }

    /// How far the per-person sliders go. Lowering it turns down anyone
    /// above the new limit.
    pub fn set_max_volume(&self, max: f32) {
        let max = max.clamp(1.0, 8.0);
        let mut cfg = self.cfg.lock();
        cfg.max_volume = max;
        for v in cfg.peer_volumes.values_mut() {
            *v = v.min(max);
        }
        cfg.save();
        drop(cfg);
        for p in self.peers.read().values() {
            if p.audio.volume.load() > max {
                p.audio.volume.store(max);
            }
        }
    }

    /// Manual mic boost in dB, applied before all voice processing.
    pub fn set_mic_gain_db(&self, db: f32) {
        let db = db.clamp(0.0, MAX_MIC_GAIN_DB);
        self.audio.mic_gain.store(crate::audio::db_to_gain(db));
        let mut cfg = self.cfg.lock();
        cfg.mic_gain_db = db;
        cfg.save();
    }

    /// How deep noise suppression cuts (0..1).
    pub fn set_suppression_amount(&self, amount: f32) {
        let amount = amount.clamp(0.0, 1.0);
        self.audio.suppression_amount.store(amount);
        let mut cfg = self.cfg.lock();
        cfg.suppression_amount = amount;
        cfg.save();
    }

    pub fn set_stream_volume(&self, v: f32) {
        self.audio.stream_volume.store(v);
        let mut cfg = self.cfg.lock();
        cfg.stream_volume = v;
        cfg.save();
    }

    pub fn set_toggle(&self, toggle: Toggle, on: bool) {
        let mut cfg = self.cfg.lock();
        let (field, atomic) = match toggle {
            Toggle::EchoCancel => (&mut cfg.echo_cancel, &self.audio.echo_cancel),
            Toggle::CrosstalkCancel => (&mut cfg.crosstalk_cancel, &self.audio.crosstalk_cancel),
            Toggle::NoiseGate => (&mut cfg.noise_gate, &self.audio.noise_gate),
            Toggle::NoiseSuppression => (&mut cfg.noise_suppression, &self.audio.noise_suppression),
        };
        *field = on;
        atomic.store(on, Ordering::Relaxed);
        cfg.save();
    }

    /// Hand edit from the profile editor (applied on the next DSP tick, saved
    /// with the profile).
    pub fn edit_profile(&self, edit: ProfileEdit) {
        self.audio.edit_profile(edit);
    }

    pub fn set_profile_learning(&self, on: bool) {
        self.audio.profile_learning.store(on, Ordering::Relaxed);
        let mut cfg = self.cfg.lock();
        cfg.profile_learning = on;
        cfg.save();
    }

    pub fn set_gate_threshold(&self, t: f32) {
        let t = t.clamp(-1.0, 1.0);
        self.audio.gate_threshold.store(t);
        let mut cfg = self.cfg.lock();
        cfg.gate_threshold = t;
        cfg.save();
    }

    pub fn reset_voice_profile(&self) {
        self.audio.reset_voice_profile();
    }

    /// Saves the last 10 s of every audio stage for diagnosis.
    pub fn save_diagnostics(&self) {
        self.audio.request_snapshot();
    }

    /// The folder once the recording is written (adds who each peer is).
    pub fn take_diagnostics_result(&self) -> Option<Result<std::path::PathBuf, String>> {
        let result = self.audio.take_snapshot_result()?;
        if let Ok(dir) = &result {
            let names: String = self
                .peers
                .read()
                .values()
                .map(|p| format!("{:016x} {} {}\n", p.id, p.status.lock().name, p.addr))
                .collect();
            let _ = std::fs::write(dir.join("peers.txt"), names);
        }
        Some(result)
    }

    // --- soundpad -----------------------------------------------------------

    /// Plays pad `id` to everyone in our channel (cutting off our last one).
    pub fn play_pad(&self, id: &str) -> Result<(), String> {
        if self.channel.lock().is_none() {
            return Err("join a channel to play sounds".into());
        }
        let ours = self.our_pad(id);
        let sound = self.pads.get(id, ours.as_ref().map(|(g, p)| (g.as_str(), p)))?;
        self.audio.play_pad(sound);
        Ok(())
    }

    pub fn stop_pad(&self) {
        self.audio.stop_pad();
    }

    /// The active group and our entry for pad `id`, if we added it there.
    fn our_pad(&self, id: &str) -> Option<(String, crate::config::PadSound)> {
        let cfg = self.cfg.lock();
        let group = cfg.active_group.clone()?;
        let pad = cfg.soundpads.get(&group)?.iter().find(|p| p.id == id)?.clone();
        Some((group, pad))
    }

    /// Adds a sound file to the active group's soundpad (blocking: decodes
    /// and measures it). Returns its name.
    pub fn add_pad(&self, path: &std::path::Path) -> Result<String, String> {
        let group = self.cfg.lock().active_group.clone().ok_or("join a group first")?;
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().replace(['_', '-'], " ");
        let name = match clip(&stem) {
            n if n.is_empty() => "Sound".to_string(),
            n => n,
        };
        let id = format!("{:016x}", identity::random_u64());
        let (pad, sound) = soundpad::import(&group, path, id.clone(), name.clone())?;
        self.pads.insert(&id, sound);
        let mut cfg = self.cfg.lock();
        cfg.soundpads.entry(group).or_default().push(pad);
        cfg.save();
        Ok(name)
    }

    pub fn rename_pad(&self, id: &str, name: &str) {
        let name = clip(name);
        if name.is_empty() {
            return;
        }
        let mut cfg = self.cfg.lock();
        let Some(group) = cfg.active_group.clone() else { return };
        if let Some(p) = cfg.soundpads.get_mut(&group).and_then(|l| l.iter_mut().find(|p| p.id == id)) {
            p.name = name;
            cfg.save();
        }
    }

    /// Takes one of our sounds off the active group's soundpad and deletes
    /// our copy of the file.
    pub fn remove_pad(&self, id: &str) {
        let mut cfg = self.cfg.lock();
        let Some(group) = cfg.active_group.clone() else { return };
        let Some(list) = cfg.soundpads.get_mut(&group) else { return };
        let Some(i) = list.iter().position(|p| p.id == id) else { return };
        let pad = list.remove(i);
        if list.is_empty() {
            cfg.soundpads.remove(&group);
        }
        cfg.save();
        drop(cfg);
        self.pads.forget(id);
        let _ = std::fs::remove_file(soundpad::folder(&group).join(pad.file));
    }

    /// Volume of everyone's soundpad sounds (0..1).
    pub fn set_pad_volume(&self, v: f32) {
        let v = v.clamp(0.0, 1.0);
        self.audio.pad_volume.store(v);
        let mut cfg = self.cfg.lock();
        cfg.soundpad_volume = v;
        cfg.save();
    }

    fn group_views(&self) -> Vec<GroupView> {
        let cfg = self.cfg.lock();
        cfg.groups
            .iter()
            .map(|g| GroupView {
                code: g.code.clone(),
                name: g.name.clone().unwrap_or_else(|| Group::from_code(&g.code).fallback_name()),
                active: cfg.active_group.as_ref() == Some(&g.code),
            })
            .collect()
    }

    fn internet_view(&self, groups: &[GroupView]) -> InternetView {
        let active = groups.iter().find(|g| g.active);
        let group_code = active.map(|g| identity::pretty_code(&g.code)).unwrap_or_default();
        let group_name = active.map(|g| g.name.clone()).unwrap_or_default();
        let broker = self.cfg.lock().broker.clone();
        let peers = self.peers.read();
        let waiting = self
            .members
            .lock()
            .iter()
            .filter(|m| m.id != self.me && !peers.contains_key(&m.id))
            .map(|m| WaitingView { name: m.name.clone() })
            .collect();
        InternetView {
            group_code,
            group_name,
            broker,
            status: self.broker_status.lock().clone(),
            portmap: self.portmap.lock().clone(),
            waiting,
            ipv6: if self.net.ipv6 { net::global_ipv6s() } else { Vec::new() },
        }
    }

    /// The mic level and whether we're transmitting speech: two atomic loads,
    /// cheap enough for every animation frame.
    pub fn mic_level(&self) -> (f32, bool) {
        (self.audio.local_level.load(), self.audio.local_voice.load(Ordering::Relaxed))
    }

    pub fn snapshot(&self) -> Snapshot {
        let a = &self.audio;
        let hub = self.share_hub();
        let echo_delay = a.echo_delay_ms.load();
        let me = MeView {
            id: self.me,
            name: self.name(),
            muted: self.muted.load(Ordering::Relaxed),
            deafened: self.deafened.load(Ordering::Relaxed),
            level: a.local_level.load(),
            speaking: a.local_voice.load(Ordering::Relaxed),
            sharing: hub.as_ref().map(|h| h.info()),
            share: hub.as_ref().map(|h| h.stats()),
            profile_progress: a.profile_progress.load(),
            echo_delay_ms: (echo_delay >= 0.0).then_some(echo_delay),
        };
        let now = crate::clock::now_us();
        let mut peers: Vec<PeerView> = self
            .peers
            .read()
            .values()
            .map(|p| {
                let st = p.status.lock().clone();
                let au = &p.audio;
                let fresh = now.saturating_sub(au.last_packet_us.load(Ordering::Relaxed)) < 200_000;
                PeerView {
                    id: p.id,
                    name: st.name,
                    addr: p.addr,
                    path: match (net::is_private(p.addr.ip()), p.addr.is_ipv6()) {
                        (true, false) => "LAN",
                        (true, true) => "LAN, IPv6",
                        (false, false) => "internet",
                        (false, true) => "internet, IPv6",
                    },
                    muted: st.muted,
                    deafened: st.deafened,
                    sharing: st.sharing,
                    rtt_us: p.rtt_us.load(Ordering::Relaxed),
                    speaking: fresh && au.voice_active.load(Ordering::Relaxed),
                    colocated: au.colocated.load(Ordering::Relaxed),
                    volume: au.volume.load(),
                    jitter: *au.stats.lock(),
                    net: *au.net.lock(),
                    stream_jitter: *au.stream_stats.lock(),
                    stream_net: *au.stream_net.lock(),
                    streaming: au.streaming(),
                    pad: au.in_channel() && au.pad_active(),
                    channel: st.channel,
                }
            })
            .collect();
        peers.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));

        // Drop a viewer whose connection died.
        {
            let mut w = self.watching.lock();
            if w.as_ref().is_some_and(|(_, v)| !v.sink.connected.load(Ordering::Relaxed)) {
                *w = None;
            }
        }
        let (watching, video) = match self.watching.lock().as_ref() {
            Some((id, v)) => (Some(*id), Some(v.sink.stats.lock().expect("stats lock").clone())),
            None => (None, None),
        };
        let channels = self.channel_views();
        let groups = self.group_views();
        let internet = self.internet_view(&groups);
        let cfg = self.cfg.lock();
        Snapshot {
            me,
            peers,
            channel: *self.channel.lock(),
            channels,
            groups,
            internet,
            devices: a.status.lock().clone(),
            watching,
            video,
            playback_underruns: a.playback_underruns(),
            send_errors: a.send_errors(),
            echo_cancel: cfg.echo_cancel,
            crosstalk_cancel: cfg.crosstalk_cancel,
            noise_gate: cfg.noise_gate,
            noise_suppression: cfg.noise_suppression,
            suppression_amount: cfg.suppression_amount,
            share_audio: cfg.share_audio,
            stream_volume: cfg.stream_volume,
            pads: soundpad::pads(&cfg, cfg.active_group.as_deref()),
            pad_volume: cfg.soundpad_volume,
            pad_playing: a.pad_playing.load(Ordering::Relaxed),
            max_volume: cfg.max_volume,
            mic_gain_db: cfg.mic_gain_db,
            profile: a.profile_view.lock().clone(),
            profile_learning: cfg.profile_learning,
            gate_threshold: cfg.gate_threshold,
            dsp_load: a.dsp_load.load(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggle {
    EchoCancel,
    CrosstalkCancel,
    NoiseGate,
    NoiseSuppression,
}

/// A name as typed: trimmed, no control characters, at most [`MAX_NAME`].
fn clip(name: &str) -> String {
    name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME).collect()
}

fn device_spec(cfg: &Config) -> DeviceSpec {
    DeviceSpec {
        driver: cfg.audio_driver.unwrap_or_default(),
        input: cfg.input_device.clone(),
        output: cfg.output_device.clone(),
        asio_buffer: cfg.asio_buffer,
        mic_channel: cfg.mic_channel,
        exclusive: cfg.exclusive_audio,
    }
}

/// An installed ASIO driver for real hardware, skipping software wrappers. Wrappers
/// sit on top of WASAPI, so native WASAPI is never slower than they are.
fn preferred_asio_driver() -> Option<String> {
    if !crate::audio::device::asio_available() {
        return None;
    }
    let (drivers, _) = crate::audio::device::list(Driver::Asio);
    const WRAPPERS: [&str; 5] = ["fl studio", "asio4all", "flexasio", "generic", "realtek"];
    drivers
        .iter()
        .find(|d| !WRAPPERS.iter().any(|w| d.to_lowercase().contains(w)))
        .cloned()
}

/// One running copy per profile. Two with the same identity keep replacing
/// each other's connections at every peer, which looks like a flaky network.
#[cfg(windows)]
fn single_instance() -> Result<(), String> {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::HSTRING;
    let profile = std::env::var("DISCOSTU_PROFILE").unwrap_or_default();
    let name = HSTRING::from(format!("Local\\discostu-{profile}"));
    // Never closed: held until the process exits.
    let mutex = unsafe { CreateMutexW(None, false, &name) }.map_err(|e| e.to_string())?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Err("discostu is already running with this profile. Close the other copy first.".into());
    }
    let _ = mutex;
    Ok(())
}

#[cfg(not(windows))]
fn single_instance() -> Result<(), String> {
    Ok(())
}
