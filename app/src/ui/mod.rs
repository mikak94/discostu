//! The iced front end.

mod icons;
mod profile_chart;
mod taskbar;
mod theme;
mod video;
mod vu;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::font::Weight;
use iced::widget::{
    canvas, Space, button, center, column, container, image, mouse_area, opaque, pick_list, row, scrollable, shader,
    slider, stack, svg, text, text_input, toggler, tooltip,
};
use iced::animation::Easing;
use iced::{Alignment, Animation, Color, Element, Font, Length, Size, Subscription, Task, Theme, window};

use crate::audio::{DeviceSpec, Driver, ProfileEdit, device};
use crate::engine::{BrokerStatus, Engine, PeerView, Snapshot, Toggle};
use crate::net::portmap::PortMap;
use crate::protocol::{BLOCK, ChannelId, ChannelRef, PeerId, SAMPLE_RATE};
use crate::screen::{self, Source, VideoSink};
use icons::{Icon, icon};
use theme::{ACCENT, AMBER, BG, FAINT, GOLD, GREEN, MUTED, PINK, RED, TEXT, Tone, alpha, avatar_color, group_color};

type El<'a> = Element<'a, Message>;

const BOLD: Font = Font { weight: Weight::Bold, ..Font::DEFAULT };
const SEMIBOLD: Font = Font { weight: Weight::Semibold, ..Font::DEFAULT };
const DEFAULT_DEVICE: &str = "System default";
/// Disco Stu on a lavender→pink badge: window and taskbar icon.
const APP_ICON: &[u8] = include_bytes!("../../assets/icon.png");
/// The same badge as a vector, crisp at any size (`cargo run --example make_art`).
const STU_BADGE: &[u8] = include_bytes!("../../assets/stu-badge.svg");
const NEW_CHANNEL_INPUT: &str = "new-channel";
const GROUP_NAME_INPUT: &str = "group-name";
/// File types the soundpad takes.
const SOUND_FILES: [&str; 9] = ["mp3", "wav", "ogg", "oga", "flac", "m4a", "aac", "mp4", "wave"];
/// Redraw rate while something animates (otherwise the UI ticks at 20 Hz).
const ANIMATION_FRAME: Duration = Duration::from_millis(16);
/// How long a speaking border takes to turn green or back.
const RING_FADE: Duration = Duration::from_millis(120);

pub fn run() -> iced::Result {
    iced::application(App::boot, App::update, App::view)
        .title(App::title)
        .subscription(App::subscription)
        .theme(App::theme)
        .window(window::Settings {
            size: Size::new(1200.0, 760.0),
            min_size: Some(Size::new(860.0, 540.0)),
            icon: window::icon::from_file_data(APP_ICON, None).ok(),
            ..Default::default()
        })
        .antialiasing(true)
        .run()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Overlay {
    None,
    Settings,
    SharePicker,
    Groups,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerTab {
    Screens,
    Windows,
}

/// Device choices for the settings panel.
#[derive(Debug, Clone, Default)]
struct DeviceLists {
    asio: Vec<String>,
    wasapi_in: Vec<String>,
    wasapi_out: Vec<String>,
}

/// A labelled `Option<u32>` for pick lists (buffer sizes, channels).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Choice {
    value: Option<u32>,
    label: String,
}

impl std::fmt::Display for Choice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

fn source_key(s: &Source) -> String {
    format!("{:?}", s.kind)
}

struct App {
    engine: Option<Arc<Engine>>,
    fatal: Option<String>,
    snap: Snapshot,
    sink: Option<Arc<VideoSink>>,
    overlay: Overlay,
    expanded: Option<PeerId>,
    sources: Vec<Source>,
    thumbs: HashMap<String, image::Handle>,
    picker_tab: PickerTab,
    devices: DeviceLists,
    name_draft: String,
    /// Friends group code being typed or pasted.
    group_draft: String,
    /// Name for a new group.
    group_name_draft: String,
    broker_draft: String,
    toast: Option<(String, Instant)>,
    fullscreen: bool,
    /// Last mouse movement: fullscreen controls show for a moment after it.
    pointer_moved: Instant,
    logo: svg::Handle,
    /// Name being typed for a new channel.
    new_channel: Option<String>,
    /// Own channel whose delete button was clicked once (click again to confirm).
    armed_delete: Option<ChannelId>,
    /// Group whose leave button was clicked once (click again to confirm).
    armed_leave: Option<String>,
    /// Time of the frame being drawn; animations are evaluated at it.
    now: Instant,
    /// Everyone's speaking ring (us included), fading in and out.
    rings: HashMap<PeerId, Animation<bool>>,
    /// Our mic meter.
    vu: vu::Ballistics,
    /// The soundpad panel is open, and in edit mode (rename and remove).
    pad_open: bool,
    pad_editing: bool,
    /// Names being typed for our sounds in edit mode, by pad id.
    pad_names: HashMap<String, String>,
    /// A file is being read and measured.
    pad_adding: bool,
    /// The pad we pressed last (lit while our sound plays).
    pad_last: Option<String>,
    /// Our sound whose remove button was clicked once (click again to confirm).
    armed_remove: Option<String>,
}

#[derive(Debug, Clone)]
enum Message {
    Tick,
    Frame,
    /// Next animation frame (speaking rings, the mic meter).
    Animate,
    ToggleMute,
    ToggleDeafen,
    ShareClicked,
    Sources(Vec<Source>),
    Thumbs(Vec<(String, u32, u32, Vec<u8>)>),
    PickerTab(PickerTab),
    ShareSource(Source),
    ShareResult(Result<Option<String>, String>),
    ShareAudio(bool),
    OpenSettings,
    Devices(DeviceLists),
    CloseOverlay,
    Watch(PeerId),
    WatchResult(Result<(), String>),
    Unwatch,
    Expand(PeerId),
    Volume(PeerId, f32),
    StreamVolume(f32),
    JoinChannel(ChannelRef),
    Disconnect,
    NewChannel,
    NewChannelDraft(String),
    NewChannelSubmit,
    DeleteChannel(ChannelId),
    NameChanged(String),
    NameSubmit,
    OpenGroups,
    SwitchGroup(String),
    GroupDraft(String),
    GroupJoin,
    GroupNameDraft(String),
    GroupCreate,
    LeaveGroup(String),
    CopyGroupCode,
    BrokerDraft(String),
    BrokerSubmit,
    ForgetBrokerKey,
    Driver(Driver),
    InputDevice(String),
    OutputDevice(String),
    AsioDriver(String),
    AsioBuffer(Choice),
    MicChannel(Choice),
    MaxVolume(Choice),
    MicGain(f32),
    SuppressionAmount(f32),
    Exclusive(bool),
    Toggle(Toggle, bool),
    ResetProfile,
    ProfileBand(usize, f32),
    ProfileIgnore(usize),
    ProfileLearning(bool),
    GateThreshold(f32),
    SaveDiagnostics,
    ToggleFullscreen,
    PointerMoved,
    Escape,
    /// Native handle of our window, once it exists.
    WindowHandle(u64),
    /// Close and start the downloaded update.
    Restart,
    TogglePad,
    PlayPad(String),
    StopPad,
    PadVolume(f32),
    AddPad,
    PadPicked(Option<std::path::PathBuf>),
    PadAdded(Result<String, String>),
    EditPads,
    PadNameDraft(String, String),
    PadRename(String),
    RemovePad(String),
}

/// Runs blocking backend work off the UI thread.
fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> impl Future<Output = T> {
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    async move { rx.await.expect("worker thread finished") }
}

fn load_devices() -> DeviceLists {
    let (wasapi_in, wasapi_out) = device::list(Driver::Wasapi);
    let asio = if device::asio_available() { device::list(Driver::Asio).0 } else { Vec::new() };
    DeviceLists { asio, wasapi_in, wasapi_out }
}

impl App {
    fn boot() -> (Self, Task<Message>) {
        let (engine, fatal) = match Engine::start() {
            Ok(e) => (Some(e), None),
            Err(e) => (None, Some(e)),
        };
        let snap = engine.as_ref().map(|e| e.snapshot()).unwrap_or_default();
        let name_draft = snap.me.name.clone();
        (
            Self {
                engine,
                fatal,
                snap,
                sink: None,
                overlay: Overlay::None,
                expanded: None,
                sources: Vec::new(),
                thumbs: HashMap::new(),
                picker_tab: PickerTab::Screens,
                devices: DeviceLists::default(),
                name_draft,
                group_draft: String::new(),
                group_name_draft: String::new(),
                broker_draft: String::new(),
                toast: None,
                fullscreen: false,
                pointer_moved: Instant::now(),
                logo: svg::Handle::from_memory(STU_BADGE),
                new_channel: None,
                armed_delete: None,
                armed_leave: None,
                now: Instant::now(),
                rings: HashMap::new(),
                vu: vu::Ballistics::default(),
                pad_open: false,
                pad_editing: false,
                pad_names: HashMap::new(),
                pad_adding: false,
                pad_last: None,
                armed_remove: None,
            },
            window::latest().and_then(window::raw_id::<Message>).map(Message::WindowHandle),
        )
    }

    fn title(&self) -> String {
        match (self.current_channel(), self.snap.internet.group_name.as_str()) {
            (Some(c), _) => format!("discostu · {}", c.name),
            (None, "") => "discostu".into(),
            (None, group) => format!("discostu · {group}"),
        }
    }

    fn current_channel(&self) -> Option<&crate::engine::ChannelView> {
        let at = self.snap.channel?;
        self.snap.channels.iter().find(|c| c.at == at)
    }

    /// Peers in `at`; `None`: in no channel we know of (not in voice, or in
    /// a channel the broker didn't tell us about).
    fn members(&self, at: Option<ChannelRef>) -> impl Iterator<Item = &PeerView> {
        self.snap.peers.iter().filter(move |p| {
            let theirs = p.channel.filter(|c| self.snap.channels.iter().any(|v| v.at == *c));
            theirs == at
        })
    }

    fn theme(&self) -> Theme {
        theme::theme()
    }

    fn subscription(&self) -> Subscription<Message> {
        let tick = iced::time::every(Duration::from_millis(50)).map(|_| Message::Tick);
        if self.sink.is_some() {
            // Redraw every display frame while a stream is up; the video
            // primitive uploads whatever arrived since the last one.
            let escape = iced::event::listen_with(|event, _, _| match event {
                iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                    key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                    ..
                }) => Some(Message::Escape),
                _ => None,
            });
            Subscription::batch([tick, window::frames().map(|_| Message::Frame), escape])
        } else if self.animating() {
            Subscription::batch([tick, iced::time::every(ANIMATION_FRAME).map(|_| Message::Animate)])
        } else {
            tick
        }
    }

    /// Something on screen is moving: a speaking border changing colour, or the meter.
    fn animating(&self) -> bool {
        self.vu.is_moving() || self.rings.values().any(|r| r.is_animating(self.now))
    }

    /// Advances the animations to now. The meter reads the mic level itself
    /// (two atomic loads), not the 20 Hz snapshot, so it never steps.
    fn animate(&mut self) {
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.now).as_secs_f32().min(0.1);
        self.now = now;
        if let Some(e) = &self.engine {
            let me = &self.snap.me;
            let level = if me.muted || me.deafened { 0.0 } else { e.mic_level().0 };
            self.vu.step(level, dt);
        }
    }

    /// Points the speaking rings at who is speaking now.
    fn update_rings(&mut self) {
        let now = self.now;
        let speaking: Vec<(PeerId, bool)> = std::iter::once((self.snap.me.id, self.snap.me.speaking))
            .chain(self.snap.peers.iter().map(|p| (p.id, p.speaking)))
            .collect();
        self.rings.retain(|id, _| speaking.iter().any(|(s, _)| s == id));
        for (id, on) in speaking {
            self.rings
                .entry(id)
                .or_insert_with(|| Animation::new(false).duration(RING_FADE).easing(Easing::EaseOutCubic))
                .go_mut(on, now);
        }
    }

    /// How green someone's speaking border is (0..1).
    fn glow(&self, id: PeerId) -> f32 {
        self.rings.get(&id).map_or(0.0, |r| r.interpolate(0.0f32, 1.0, self.now))
    }

    fn avatar(&self, id: PeerId, name: &str, size: f32) -> El<'_> {
        avatar(id, name, size, self.glow(id))
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn refresh(&mut self) {
        if let Some(e) = &self.engine {
            self.snap = e.snapshot();
            self.sink = e.video_sink();
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let Some(engine) = self.engine.clone() else { return Task::none() };
        let mut spec = engine.audio_spec();
        match message {
            Message::Tick => {
                self.refresh();
                self.animate();
                self.update_rings();
                if let Some(n) = engine.take_notice() {
                    self.toast(n);
                }
                match engine.take_diagnostics_result() {
                    Some(Ok(dir)) => self.toast(format!("Saved to {}", dir.display())),
                    Some(Err(e)) => self.toast(format!("Couldn't save diagnostics: {e}")),
                    None => {}
                }
                if self.toast.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(5)) {
                    self.toast = None;
                }
                if self.fullscreen && self.sink.is_none() {
                    // The stream ended (sharer stopped or left): leave fullscreen.
                    return self.update(Message::ToggleFullscreen);
                }
            }
            Message::Frame | Message::Animate => self.animate(),
            Message::ToggleMute => {
                let me = &self.snap.me;
                if me.deafened {
                    engine.set_deafened(false);
                    engine.set_muted(false);
                } else {
                    engine.set_muted(!me.muted);
                }
                self.refresh();
            }
            Message::ToggleDeafen => {
                engine.set_deafened(!self.snap.me.deafened);
                self.refresh();
            }
            Message::ShareClicked => {
                if self.snap.me.sharing.is_some() {
                    engine.stop_share();
                    self.refresh();
                } else {
                    self.overlay = Overlay::SharePicker;
                    return Task::perform(blocking(screen::sources), Message::Sources);
                }
            }
            Message::Sources(list) => {
                self.sources = list.clone();
                // Thumbnails are slow (one capture each): load them after.
                return Task::perform(
                    blocking(move || {
                        list.iter()
                            .filter_map(|s| screen::thumbnail(s).map(|(w, h, px)| (source_key(s), w, h, px)))
                            .collect()
                    }),
                    Message::Thumbs,
                );
            }
            Message::Thumbs(list) => {
                for (key, w, h, px) in list {
                    self.thumbs.insert(key, image::Handle::from_rgba(w, h, px));
                }
            }
            Message::PickerTab(t) => self.picker_tab = t,
            Message::ShareSource(s) => {
                self.overlay = Overlay::None;
                return Task::perform(blocking(move || engine.start_share(&s)), Message::ShareResult);
            }
            Message::ShareResult(r) => {
                match r {
                    Ok(Some(warning)) => self.toast(warning),
                    Ok(None) => {}
                    Err(e) => self.toast(format!("Couldn't start sharing: {e}")),
                }
                self.refresh();
            }
            Message::ShareAudio(on) => {
                engine.set_share_audio(on);
                self.refresh();
            }
            Message::OpenSettings => {
                self.overlay = Overlay::Settings;
                self.name_draft = self.snap.me.name.clone();
                self.broker_draft = self.snap.internet.broker.clone();
                return Task::perform(blocking(load_devices), Message::Devices);
            }
            Message::Devices(d) => self.devices = d,
            Message::CloseOverlay => self.overlay = Overlay::None,
            Message::Watch(id) => {
                return Task::perform(blocking(move || engine.watch(id)), Message::WatchResult);
            }
            Message::WatchResult(r) => {
                if let Err(e) = r {
                    self.toast(format!("Couldn't open stream: {e}"));
                }
                self.refresh();
            }
            Message::Unwatch => {
                engine.unwatch();
                self.refresh();
                if self.fullscreen {
                    return self.update(Message::ToggleFullscreen);
                }
            }
            Message::Expand(id) => {
                self.expanded = if self.expanded == Some(id) { None } else { Some(id) };
            }
            Message::Volume(id, v) => engine.set_volume(id, v),
            Message::StreamVolume(v) => {
                engine.set_stream_volume(v);
                self.refresh();
            }
            Message::JoinChannel(to) => {
                self.armed_delete = None;
                if let Err(e) = engine.join(Some(to)) {
                    self.toast(e);
                }
                self.refresh();
            }
            Message::Disconnect => {
                engine.disconnect();
                self.refresh();
            }
            Message::NewChannel => {
                if self.new_channel.take().is_none() {
                    self.new_channel = Some(String::new());
                    return iced::widget::operation::focus(NEW_CHANNEL_INPUT);
                }
            }
            Message::NewChannelDraft(s) => self.new_channel = Some(s),
            Message::NewChannelSubmit => {
                let name = self.new_channel.take().unwrap_or_default();
                if let Err(e) = engine.create_channel(&name) {
                    self.toast(format!("Couldn't create the channel: {e}"));
                }
                self.refresh();
            }
            Message::DeleteChannel(id) => {
                if self.armed_delete == Some(id) {
                    self.armed_delete = None;
                    engine.delete_channel(id);
                    self.refresh();
                } else {
                    self.armed_delete = Some(id);
                    self.toast("Click the bin again to delete this channel for good");
                }
            }
            Message::NameChanged(s) => self.name_draft = s,
            Message::NameSubmit => {
                engine.set_name(self.name_draft.clone());
                self.refresh();
            }
            Message::OpenGroups => {
                self.overlay = Overlay::Groups;
                self.group_draft.clear();
                self.group_name_draft.clear();
                return iced::widget::operation::focus(GROUP_NAME_INPUT);
            }
            Message::SwitchGroup(code) => {
                self.armed_leave = None;
                self.armed_delete = None;
                self.new_channel = None;
                engine.switch_group(Some(&code));
                self.refresh();
            }
            Message::GroupDraft(s) => self.group_draft = s,
            Message::GroupJoin => match engine.join_group(&self.group_draft) {
                Ok(()) => {
                    self.overlay = Overlay::None;
                    self.group_draft.clear();
                    self.toast("Joined. Friends in the group show up as they come online.");
                    self.refresh();
                }
                Err(e) => self.toast(format!("Couldn't join: {e}")),
            },
            Message::GroupNameDraft(s) => self.group_name_draft = s,
            Message::GroupCreate => match engine.create_group(&self.group_name_draft) {
                Ok(code) => {
                    self.overlay = Overlay::None;
                    self.group_name_draft.clear();
                    self.toast(format!("Group made. Send friends its code: {code}"));
                    self.refresh();
                }
                Err(e) => self.toast(format!("Couldn't make the group: {e}")),
            },
            Message::LeaveGroup(code) => {
                let name = self.snap.groups.iter().find(|g| g.code == code).map(|g| g.name.clone()).unwrap_or_default();
                if self.armed_leave.as_ref() == Some(&code) {
                    self.armed_leave = None;
                    engine.leave_group(&code);
                    self.toast(format!("Left {name}. Its code brings you back."));
                    self.refresh();
                } else {
                    self.armed_leave = Some(code);
                    self.toast(format!("Click again to leave {name}"));
                }
            }
            Message::CopyGroupCode => {
                self.toast("Group code copied");
                return iced::clipboard::write(self.snap.internet.group_code.clone());
            }
            Message::BrokerDraft(s) => self.broker_draft = s,
            Message::BrokerSubmit => {
                engine.set_broker(&self.broker_draft);
                self.refresh();
            }
            Message::ForgetBrokerKey => {
                engine.forget_broker_key();
                self.toast("Forgot the broker's key: the next one it shows will be trusted");
            }
            Message::Driver(d) => {
                if d != spec.driver {
                    spec = DeviceSpec { driver: d, ..Default::default() };
                    if d == Driver::Asio {
                        let first = self.devices.asio.first().cloned();
                        spec.input = first.clone();
                        spec.output = first;
                    }
                    engine.set_audio_spec(spec);
                }
            }
            Message::InputDevice(d) => {
                spec.input = (d != DEFAULT_DEVICE).then_some(d);
                spec.mic_channel = None;
                engine.set_audio_spec(spec);
            }
            Message::OutputDevice(d) => {
                spec.output = (d != DEFAULT_DEVICE).then_some(d);
                engine.set_audio_spec(spec);
            }
            Message::AsioDriver(d) => {
                spec.input = Some(d.clone());
                spec.output = Some(d);
                spec.mic_channel = None;
                spec.asio_buffer = None;
                engine.set_audio_spec(spec);
            }
            Message::AsioBuffer(c) => {
                spec.asio_buffer = c.value;
                engine.set_audio_spec(spec);
            }
            Message::MicGain(db) => {
                engine.set_mic_gain_db(db);
                self.refresh();
            }
            Message::SuppressionAmount(a) => {
                engine.set_suppression_amount(a);
                self.refresh();
            }
            Message::MaxVolume(c) => {
                engine.set_max_volume(c.value.unwrap_or(200) as f32 / 100.0);
                self.refresh();
            }
            Message::MicChannel(c) => {
                spec.mic_channel = c.value.map(|v| v as u16);
                engine.set_audio_spec(spec);
            }
            Message::Exclusive(on) => {
                spec.exclusive = on;
                engine.set_audio_spec(spec);
            }
            Message::Toggle(t, on) => {
                engine.set_toggle(t, on);
                self.refresh();
            }
            Message::SaveDiagnostics => {
                engine.save_diagnostics();
                self.toast("Saving the last 10 seconds of audio…");
            }
            Message::Restart => {
                crate::update::request_restart();
                return iced::exit();
            }
            Message::ProfileBand(band, db) => engine.edit_profile(ProfileEdit::SetBand(band, db)),
            Message::ProfileIgnore(band) => engine.edit_profile(ProfileEdit::ToggleIgnored(band)),
            Message::ProfileLearning(on) => {
                engine.set_profile_learning(on);
                self.refresh();
            }
            Message::GateThreshold(t) => {
                engine.set_gate_threshold(t);
                self.refresh();
            }
            Message::ResetProfile => {
                engine.reset_voice_profile();
                self.toast("Voice profile reset — it will relearn as you talk");
            }
            Message::TogglePad => {
                self.pad_open = !self.pad_open;
                self.pad_editing = false;
                self.armed_remove = None;
            }
            Message::PlayPad(id) => match engine.play_pad(&id) {
                Ok(()) => self.pad_last = Some(id),
                Err(e) => self.toast(format!("Couldn't play it: {e}")),
            },
            Message::StopPad => engine.stop_pad(),
            Message::PadVolume(v) => {
                engine.set_pad_volume(v);
                self.refresh();
            }
            Message::AddPad => {
                return Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .set_title("Add a sound (up to 10 seconds)")
                            .add_filter("Sounds", &SOUND_FILES)
                            .pick_file()
                            .await
                            .map(|f| f.path().to_path_buf())
                    },
                    Message::PadPicked,
                );
            }
            Message::PadPicked(None) => {}
            Message::PadPicked(Some(path)) => {
                self.pad_adding = true;
                return Task::perform(blocking(move || engine.add_pad(&path)), Message::PadAdded);
            }
            Message::PadAdded(r) => {
                self.pad_adding = false;
                match r {
                    Ok(name) => self.toast(format!("Added {name}. Only you can play it; everyone in the channel hears it.")),
                    Err(e) => self.toast(format!("Couldn't add that sound: {e}")),
                }
                self.refresh();
            }
            Message::EditPads => {
                if self.pad_editing {
                    // Done: keep names typed without pressing Enter.
                    for p in self.snap.pads.iter().filter(|p| p.custom) {
                        if let Some(name) = self.pad_names.get(&p.id).filter(|n| **n != p.name) {
                            engine.rename_pad(&p.id, name);
                        }
                    }
                    self.refresh();
                }
                self.pad_editing = !self.pad_editing;
                self.armed_remove = None;
                self.pad_names = self.snap.pads.iter().filter(|p| p.custom).map(|p| (p.id.clone(), p.name.clone())).collect();
            }
            Message::PadNameDraft(id, name) => {
                self.pad_names.insert(id, name);
            }
            Message::PadRename(id) => {
                if let Some(name) = self.pad_names.get(&id) {
                    engine.rename_pad(&id, name);
                    self.refresh();
                }
            }
            Message::RemovePad(id) => {
                if self.armed_remove.as_ref() == Some(&id) {
                    self.armed_remove = None;
                    engine.remove_pad(&id);
                    self.refresh();
                } else {
                    self.armed_remove = Some(id);
                    self.toast("Click the bin again to remove this sound");
                }
            }
            Message::WindowHandle(hwnd) => taskbar::set_large_icon(hwnd),
            Message::PointerMoved => self.pointer_moved = Instant::now(),
            Message::Escape => {
                if self.fullscreen {
                    return self.update(Message::ToggleFullscreen);
                }
            }
            Message::ToggleFullscreen => {
                self.fullscreen = !self.fullscreen;
                self.pointer_moved = Instant::now();
                let mode = if self.fullscreen { window::Mode::Fullscreen } else { window::Mode::Windowed };
                return window::latest().and_then(move |id| window::set_mode(id, mode));
            }
        }
        Task::none()
    }

    // ------------------------------------------------------------------ view

    fn view(&self) -> El<'_> {
        if let Some(err) = &self.fatal {
            return container(center(
                column![
                    text("discostu couldn't start").size(22).font(BOLD),
                    text(err.clone()).color(MUTED),
                ]
                .spacing(8)
                .align_x(Alignment::Center),
            ))
            .style(theme::app)
            .into();
        }

        let watching = self.sink.is_some() && self.snap.watching.is_some();
        let body: El = if watching && self.fullscreen {
            self.stage()
        } else {
            row![self.rail(), self.sidebar(), self.stage()].into()
        };

        let backdrop = if watching && self.fullscreen { theme::fullscreen } else { theme::app };
        let mut layers = vec![container(body).width(Length::Fill).height(Length::Fill).style(backdrop).into()];
        match self.overlay {
            Overlay::Settings => layers.push(self.modal(self.settings(), 600.0)),
            Overlay::SharePicker => layers.push(self.modal(self.share_picker(), 720.0)),
            Overlay::Groups => layers.push(self.modal(self.groups_dialog(), 480.0)),
            Overlay::None => {}
        }
        if let Some((msg, _)) = &self.toast {
            layers.push(
                container(
                    container(text(msg.clone()).size(13).color(TEXT))
                        .padding([10, 16])
                        .style(theme::dock),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::Center)
                .align_y(Alignment::Start)
                .padding(20)
                .into(),
            );
        }
        stack(layers).into()
    }

    fn modal<'a>(&'a self, content: El<'a>, width: f32) -> El<'a> {
        stack![
            mouse_area(container(Space::new()).width(Length::Fill).height(Length::Fill).style(theme::scrim))
                .on_press(Message::CloseOverlay),
            center(opaque(
                container(content).max_width(width).max_height(680.0).padding(24).style(theme::modal)
            ))
            .padding(32),
        ]
        .into()
    }

    // --- group rail ---

    /// Our groups, one button each, plus "add a group".
    fn rail(&self) -> El<'_> {
        let tip = |label: String| container(text(label).size(13)).padding([6, 10]).style(theme::dock);
        let mut groups = column![].spacing(10).align_x(Alignment::Center);
        for g in &self.snap.groups {
            let button = button(
                container(text(initials(&g.name)).size(15).font(BOLD))
                    .width(46)
                    .height(46)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center),
            )
            .padding(0)
            .style(theme::group_button(g.active, group_color(&g.code)))
            .on_press_maybe((!g.active).then(|| Message::SwitchGroup(g.code.clone())));
            let marker: El = if g.active {
                container(Space::new()).width(4).height(36).style(theme::rail_marker).into()
            } else {
                Space::new().width(4).into()
            };
            groups = groups.push(
                row![marker, tooltip(button, tip(g.name.clone()), tooltip::Position::Right).gap(10), Space::new().width(4)]
                    .spacing(10)
                    .align_y(Alignment::Center),
            );
        }
        let add = tooltip(
            button(
                container(icon(Icon::Plus, 20.0, GREEN)).width(46).height(46).align_x(Alignment::Center).align_y(Alignment::Center),
            )
            .padding(0)
            .style(theme::group_add)
            .on_press(Message::OpenGroups),
            tip("Make or join a group".into()),
            tooltip::Position::Right,
        )
        .gap(10);

        container(
            column![
                container(svg(self.logo.clone()).width(42).height(42)).style(theme::stu_badge),
                container(Space::new()).width(32).height(1).style(theme::divider),
                scrollable(groups).height(Length::Shrink),
                add,
            ]
            .spacing(12)
            .align_x(Alignment::Center),
        )
        .width(76)
        .height(Length::Fill)
        .padding([14, 0])
        .style(theme::rail)
        .into()
    }

    // --- sidebar ---

    fn sidebar(&self) -> El<'_> {
        let internet = &self.snap.internet;
        let active = self.snap.groups.iter().find(|g| g.active);
        let header: El = match active {
            Some(g) => {
                let armed = self.armed_leave.as_ref() == Some(&g.code);
                let tip = |label: &'static str| container(text(label).size(12)).padding([5, 9]).style(theme::dock);
                row![
                    column![
                        text(g.name.clone()).size(17).font(BOLD).wrapping(text::Wrapping::None),
                        text(internet.group_code.clone()).size(11).font(Font::MONOSPACE).color(FAINT),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    tooltip(
                        button(icon(Icon::Copy, 14.0, MUTED)).padding(6).style(theme::ghost).on_press(Message::CopyGroupCode),
                        tip("Copy the code for friends"),
                        tooltip::Position::Bottom,
                    )
                    .gap(4),
                    tooltip(
                        button(icon(Icon::LogOut, 14.0, if armed { RED } else { MUTED }))
                            .padding(6)
                            .style(theme::ghost)
                            .on_press(Message::LeaveGroup(g.code.clone())),
                        tip("Leave the group"),
                        tooltip::Position::Bottom,
                    )
                    .gap(4),
                ]
                .spacing(2)
                .align_y(Alignment::Center)
                .into()
            }
            None => column![
                text("No group yet").size(17).font(BOLD),
                text("Make one, or join with a friend's code").size(11).color(FAINT),
            ]
            .spacing(2)
            .into(),
        };

        let mut list = column![].spacing(4);
        if active.is_some() {
            list = list.push(
                row![
                    text("CHANNELS").size(11).font(SEMIBOLD).color(FAINT).width(Length::Fill),
                    tooltip(
                        button(icon(if self.new_channel.is_some() { Icon::Close } else { Icon::Plus }, 14.0, MUTED))
                            .padding(4)
                            .style(theme::ghost)
                            .on_press(Message::NewChannel),
                        container(text("New channel").size(12)).padding([5, 9]).style(theme::dock),
                        tooltip::Position::Bottom,
                    )
                    .gap(6),
                ]
                .align_y(Alignment::Center),
            );
            if let Some(draft) = &self.new_channel {
                list = list.push(
                    text_input("Channel name, then Enter", draft)
                        .id(NEW_CHANNEL_INPUT)
                        .on_input(Message::NewChannelDraft)
                        .on_submit(Message::NewChannelSubmit)
                        .padding([8, 12])
                        .size(13)
                        .style(theme::input),
                );
            }
            for c in &self.snap.channels {
                let host = if c.mine { "made by you".to_string() } else { format!("made by {}", c.host) };
                list = list.push(self.channel_block(c.at, &c.name, host, c.mine));
            }
            if self.snap.channels.is_empty() && self.new_channel.is_none() {
                list = list.push(
                    container(text("No channels yet. Make one with +.").size(12).color(FAINT)).padding([6, 10]),
                );
            }
            let idle: Vec<&PeerView> = self.members(None).collect();
            if !idle.is_empty() {
                list = list.push(Space::new().height(8));
                list = list.push(text(format!("ONLINE · {}", idle.len())).size(11).font(SEMIBOLD).color(FAINT));
                for p in idle {
                    list = list.push(self.peer_row(p));
                }
            }
        } else {
            list = list.push(
                container(
                    text("Groups are how friends find each other. Use + on the left to make one or join one.")
                        .size(12)
                        .color(FAINT),
                )
                .padding([6, 4]),
            );
        }
        if !internet.waiting.is_empty() {
            let mut waiting = column![text("NOT CONNECTED YET").size(10).font(SEMIBOLD).color(FAINT)].spacing(4);
            for w in &internet.waiting {
                waiting = waiting.push(
                    row![icon(Icon::Users, 12.0, FAINT), text(format!("{} · connecting…", w.name)).size(12).color(FAINT)]
                        .spacing(8)
                        .align_y(Alignment::Center),
                );
            }
            list = list.push(container(waiting).padding([10, 10]));
        }

        container(
            column![header]
                .extend(self.update_button())
                .push(Space::new().height(4))
                .push(scrollable(list).height(Length::Fill))
                .extend(self.voice_panel())
                .push(self.me_card())
                .spacing(10)
                .padding(16),
        )
        .width(272)
        .height(Length::Fill)
        .style(theme::sidebar)
        .into()
    }

    /// "Restart to update" once a newer build has been downloaded.
    fn update_button(&self) -> Option<El<'_>> {
        let n = crate::update::ready()?;
        Some(
            button(text(format!("Build {n} is ready · Restart")).size(12))
                .padding([7, 12])
                .width(Length::Fill)
                .style(theme::primary)
                .on_press(Message::Restart)
                .into(),
        )
    }

    /// A channel header (click to join) with its members underneath.
    fn channel_block<'a>(&'a self, at: ChannelRef, name: &str, host: String, mine: bool) -> El<'a> {
        let current = self.snap.channel == Some(at);
        let title = column![
            text(name.to_string()).size(14).font(SEMIBOLD),
            text(host).size(11).color(if mine { GOLD } else { FAINT }),
        ]
        .spacing(1);
        let mut head = row![icon(Icon::Music, 15.0, if current { PINK } else { MUTED }), title.width(Length::Fill)]
            .spacing(10)
            .align_y(Alignment::Center);
        if mine {
            let armed = self.armed_delete == Some(at.id);
            head = head.push(
                button(icon(Icon::Trash, 13.0, if armed { RED } else { FAINT }))
                    .padding(4)
                    .style(theme::ghost)
                    .on_press(Message::DeleteChannel(at.id)),
            );
        }
        let head = button(head)
            .padding([7, 10])
            .width(Length::Fill)
            .style(theme::channel_row(current))
            .on_press_maybe((!current).then_some(Message::JoinChannel(at)));

        let mut members = column![].spacing(2).padding(iced::Padding { left: 14.0, ..iced::Padding::ZERO });
        if current {
            let me = &self.snap.me;
            members = members.push(
                container(
                    row![
                        self.avatar(me.id, &me.name, 34.0),
                        column![text(me.name.clone()).size(14).font(SEMIBOLD), text("you").size(12).color(FAINT)]
                            .spacing(3),
                    ]
                    .spacing(11)
                    .align_y(Alignment::Center),
                )
                .padding([8, 10]),
            );
        }
        for p in self.members(Some(at)) {
            members = members.push(self.peer_row(p));
        }
        column![head, members].spacing(2).into()
    }

    fn peer_row<'a>(&'a self, p: &'a PeerView) -> El<'a> {
        let expanded = self.expanded == Some(p.id);
        let mut subtitle = row![].spacing(6).align_y(Alignment::Center);
        if p.sharing.is_some() {
            subtitle = subtitle.push(live_badge());
        }
        subtitle = subtitle.push(text(latency(p.rtt_us)).size(12).color(latency_color(p.rtt_us)));
        if p.colocated {
            subtitle = subtitle.push(icon(Icon::Home, 12.0, MUTED));
        }
        if p.deafened {
            subtitle = subtitle.push(icon(Icon::HeadphonesOff, 12.0, RED));
        } else if p.muted {
            subtitle = subtitle.push(icon(Icon::MicOff, 12.0, RED));
        }

        let main = button(
            row![
                self.avatar(p.id, &p.name, 34.0),
                column![text(p.name.clone()).size(14).font(SEMIBOLD), subtitle].spacing(3),
            ]
            .spacing(11)
            .align_y(Alignment::Center),
        )
        .padding([8, 10])
        .width(Length::Fill)
        .style(theme::row_button(expanded))
        .on_press(Message::Expand(p.id));

        if !expanded {
            return main.into();
        }

        let id = p.id;
        let jitter_ms = p.jitter.target as f32 * BLOCK as f32 * 1000.0 / SAMPLE_RATE as f32;
        let mut details = column![
            row![
                icon(Icon::Headphones, 14.0, MUTED),
                slider(0.0..=self.snap.max_volume.max(1.0), p.volume, move |v| Message::Volume(id, v)).step(0.01f32).style(theme::volume),
                text(format!("{:>3.0}%", p.volume * 100.0)).size(12).color(MUTED).width(36),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            text(format!(
                "{} {} · jitter {:.2} ms → buffer {:.1} ms · lost {} of {} · late bursts {}",
                p.path,
                p.addr,
                p.jitter.jitter_us / 1000.0,
                jitter_ms,
                p.net.expected - p.net.received,
                p.net.expected,
                p.jitter.underruns,
            ))
            .size(11)
            .color(FAINT),
        ]
        .spacing(10)
        .padding([8, 12]);
        // Only people in our channel share with us.
        let with_us = self.snap.channel.is_some() && p.channel == self.snap.channel;
        if p.sharing.is_some() && with_us && self.snap.watching != Some(p.id) {
            details = details.push(
                button(
                    row![icon(Icon::Eye, 14.0, Color::WHITE), text("Watch screen").size(13)]
                        .spacing(8)
                        .align_y(Alignment::Center),
                )
                .padding([7, 12])
                .style(theme::primary)
                .on_press(Message::Watch(p.id)),
            );
        }
        column![main, details].into()
    }

    /// "Voice connected" with a disconnect button, while we're in a channel.
    fn voice_panel(&self) -> Option<El<'_>> {
        self.snap.channel?;
        let name = self.current_channel().map_or_else(|| "a channel".to_string(), |c| c.name.clone());
        Some(
            container(
                row![
                    column![
                        text("Voice connected").size(13).font(SEMIBOLD).color(GREEN),
                        text(name).size(12).color(MUTED).wrapping(text::Wrapping::None),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    tooltip(
                        button(icon(Icon::PhoneOff, 16.0, RED))
                            .padding(9)
                            .style(theme::dock_button(Tone::Danger))
                            .on_press(Message::Disconnect),
                        container(text("Disconnect").size(12)).padding([5, 9]).style(theme::dock),
                        tooltip::Position::Top,
                    )
                    .gap(6),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .padding([10, 12])
            .style(theme::voice_panel)
            .into(),
        )
    }

    fn me_card(&self) -> El<'_> {
        let me = &self.snap.me;
        let status = if me.deafened {
            "Deafened"
        } else if me.muted {
            "Muted"
        } else if me.sharing.is_some() {
            "Sharing screen"
        } else if self.snap.channel.is_some() {
            "In voice"
        } else {
            "Not in a channel"
        };
        let status_color = if me.deafened || me.muted { RED } else { MUTED };
        let progress = me.profile_progress;

        container(
            column![
                row![
                    self.avatar(me.id, &me.name, 36.0),
                    column![
                        text(me.name.clone()).size(14).font(SEMIBOLD),
                        text(status).size(12).color(status_color),
                    ]
                    .spacing(2),
                ]
                .spacing(11)
                .align_y(Alignment::Center),
                self.mic_meter(-60.0, -6.0),
                row![
                    text("Voice profile").size(11).color(FAINT).width(Length::Fill),
                    text(if progress >= 1.0 { "learned".to_string() } else { format!("{:.0}%", progress * 100.0) })
                        .size(11)
                        .color(if progress >= 1.0 { GREEN } else { FAINT }),
                ],
                meter(progress, alpha(ACCENT, 0.8)),
            ]
            .spacing(10),
        )
        .padding(14)
        .style(theme::card)
        .into()
    }

    /// Our mic, animated, from `lo_db` to `hi_db`.
    fn mic_meter(&self, lo_db: f32, hi_db: f32) -> El<'_> {
        canvas(vu::Meter { level: self.vu, lo_db, hi_db, live: self.snap.me.speaking })
            .width(Length::Fill)
            .height(6)
            .into()
    }

    // --- stage ---

    /// Fullscreen controls (title bar, dock, cursor) after recent mouse movement.
    fn controls_visible(&self) -> bool {
        !self.fullscreen || self.pointer_moved.elapsed() < Duration::from_millis(2500)
    }

    fn stage(&self) -> El<'_> {
        let content: El = match (&self.sink, self.snap.watching) {
            (Some(sink), Some(id)) => self.video_stage(sink.clone(), id),
            _ if self.snap.channel.is_some() => self.room_stage(),
            _ => self.idle_stage(),
        };
        let visible = self.controls_visible();
        let mut layers = vec![content];
        if visible && self.pad_open && self.snap.channel.is_some() {
            layers.push(
                container(self.soundpad())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::End)
                    .padding(iced::Padding { bottom: 96.0, ..iced::Padding::new(22.0) })
                    .into(),
            );
        }
        if visible {
            layers.push(
                container(self.dock())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::End)
                    .padding(22)
                    .into(),
            );
        }
        let stage = stack(layers).width(Length::Fill).height(Length::Fill);
        if !self.fullscreen {
            return stage.into();
        }
        // Any movement (over the video or the controls) keeps them up; the
        // cursor hides with them.
        mouse_area(stage)
            .on_move(|_| Message::PointerMoved)
            .interaction(if visible { iced::mouse::Interaction::None } else { iced::mouse::Interaction::Hidden })
            .into()
    }

    fn dock(&self) -> El<'_> {
        let me = &self.snap.me;
        let silenced = me.muted || me.deafened;
        let btn = |i: Icon, tone: Tone, fg: Color, tip: &'static str, msg: Message| -> El<'_> {
            tooltip(
                button(icon(i, 20.0, fg)).padding(13).style(theme::dock_button(tone)).on_press(msg),
                container(text(tip).size(12)).padding([5, 9]).style(theme::dock),
                tooltip::Position::Top,
            )
            .gap(8)
            .into()
        };
        let mic = if silenced {
            btn(Icon::MicOff, Tone::Danger, RED, "Unmute", Message::ToggleMute)
        } else {
            btn(Icon::Mic, Tone::Normal, TEXT, "Mute", Message::ToggleMute)
        };
        let deafen = if me.deafened {
            btn(Icon::HeadphonesOff, Tone::Danger, RED, "Undeafen", Message::ToggleDeafen)
        } else {
            btn(Icon::Headphones, Tone::Normal, TEXT, "Deafen", Message::ToggleDeafen)
        };
        let share = if me.sharing.is_some() {
            btn(Icon::MonitorUp, Tone::Active, Color::WHITE, "Stop sharing", Message::ShareClicked)
        } else {
            btn(Icon::Monitor, Tone::Normal, TEXT, "Share screen", Message::ShareClicked)
        };
        let settings = btn(Icon::Sliders, Tone::Normal, TEXT, "Settings", Message::OpenSettings);

        // Sharing and the soundpad are for our channel, so need one.
        let mut items = row![mic, deafen].spacing(10).align_y(Alignment::Center);
        if self.snap.channel.is_some() {
            items = items.push(share);
            let (tone, fg) = if self.pad_open { (Tone::Active, BG) } else { (Tone::Normal, TEXT) };
            items = items.push(btn(Icon::Volume, tone, fg, "Soundpad", Message::TogglePad));
        }
        items = items.push(settings);
        if self.snap.channel.is_some() {
            items = items.push(btn(Icon::PhoneOff, Tone::Danger, RED, "Disconnect", Message::Disconnect));
        }
        if let Some(h) = &me.share {
            let audio = if h.audio { " · audio" } else { "" };
            items = items.push(
                container(
                    text(format!("{} watching · {} fps · {:.0} Mb/s{audio}", h.viewers, h.fps, h.mbps)).size(12).color(MUTED),
                )
                .padding([0, 8]),
            );
        }
        container(items).padding(8).style(theme::dock).into()
    }

    /// Pads for everyone in the channel to hear, the volume they all play
    /// at here, and (in edit mode) our own sounds to rename or remove.
    fn soundpad(&self) -> El<'_> {
        let playing = self.snap.pad_playing;
        let small = |i: Icon, tone: Tone, fg: Color, msg: Option<Message>| {
            button(icon(i, 15.0, fg)).padding(8).style(theme::dock_button(tone)).on_press_maybe(msg)
        };
        let has_ours = self.snap.pads.iter().any(|p| p.custom);
        let mut header = row![
            icon(Icon::Volume, 16.0, PINK),
            text("Soundpad").size(15).font(BOLD),
            Space::new().width(Length::Fill),
            tooltip(
                row![
                    icon(Icon::Headphones, 14.0, MUTED),
                    slider(0.0..=1.0, self.snap.pad_volume, Message::PadVolume).step(0.01f32).width(110).style(theme::volume),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                container(text("How loud sounds play for you").size(12)).padding([5, 9]).style(theme::dock),
                tooltip::Position::Top,
            ),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        if playing {
            header = header.push(small(Icon::Square, Tone::Active, BG, Some(Message::StopPad)));
        }
        if has_ours {
            let tone = if self.pad_editing { Tone::Active } else { Tone::Normal };
            let fg = if self.pad_editing { BG } else { TEXT };
            header = header.push(small(Icon::Pencil, tone, fg, Some(Message::EditPads)));
        }
        header = header.push(small(Icon::Close, Tone::Normal, TEXT, Some(Message::TogglePad)));

        let add_label = if self.pad_adding { "Reading…" } else { "+ Add sound" };
        let add = button(container(text(add_label).size(13).color(GREEN)).center_x(Length::Fill))
            .width(118)
            .padding([12, 10])
            .style(theme::pad(GREEN, false))
            .on_press_maybe((!self.pad_adding).then_some(Message::AddPad));

        let body: El = if self.pad_editing {
            let mut list = column![].spacing(8);
            for p in self.snap.pads.iter().filter(|p| p.custom) {
                let draft = self.pad_names.get(&p.id).cloned().unwrap_or_else(|| p.name.clone());
                let armed = self.armed_remove.as_ref() == Some(&p.id);
                let id = p.id.clone();
                list = list.push(
                    row![
                        text_input("Name", &draft)
                            .on_input(move |s| Message::PadNameDraft(id.clone(), s))
                            .on_submit(Message::PadRename(p.id.clone()))
                            .padding([8, 10])
                            .size(13)
                            .style(theme::input),
                        small(
                            Icon::Trash,
                            if armed { Tone::Danger } else { Tone::Normal },
                            if armed { RED } else { MUTED },
                            Some(Message::RemovePad(p.id.clone())),
                        ),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
            }
            column![
                text("Rename your sounds (Enter saves) or remove them. Built-in ones stay.").size(12).color(MUTED),
                scrollable(list).height(Length::Shrink),
            ]
            .spacing(10)
            .into()
        } else {
            let mut pads: Vec<El> = self
                .snap
                .pads
                .iter()
                .map(|p| {
                    let color = if p.custom { theme::group_color(&p.id) } else { avatar_color(xxhash_rust::xxh3::xxh3_64(p.id.as_bytes())) };
                    button(container(text(short(&p.name, 14)).size(13).wrapping(text::Wrapping::None)).center_x(Length::Fill))
                        .width(118)
                        .padding([12, 10])
                        .style(theme::pad(color, playing && self.pad_last.as_ref() == Some(&p.id)))
                        .on_press(Message::PlayPad(p.id.clone()))
                        .into()
                })
                .collect();
            pads.push(add.into());
            scrollable(row(pads).spacing(8).wrap().vertical_spacing(8)).height(Length::Shrink).into()
        };
        container(
            column![
                header,
                body,
                text("Everyone in the channel hears what you play. Sounds you add stay on this computer, for this group.")
                    .size(11)
                    .color(FAINT),
            ]
            .spacing(14),
        )
        .max_width(660)
        .max_height(360)
        .padding(16)
        .style(theme::modal)
        .into()
    }

    /// Not in a channel: what to do next (make or join a group, pick a channel).
    fn idle_stage(&self) -> El<'_> {
        let has_group = !self.snap.internet.group_code.is_empty();
        let online = self.snap.peers.len();
        let (title, lines): (&str, Vec<String>) = if !has_group {
            (
                "Nobody's on the dance floor yet",
                vec![
                    "Make a group and send its code to your friends,".into(),
                    "or paste the code a friend sent you.".into(),
                ],
            )
        } else if self.snap.channels.is_empty() {
            ("You're not in a channel", vec!["Make one with + in the sidebar and friends can join you there.".into()])
        } else {
            let who = match online {
                0 => "Nobody else from the group is online.".to_string(),
                1 => "1 friend is online.".to_string(),
                n => format!("{n} friends are online."),
            };
            ("You're not in a channel", vec!["Pick one in the sidebar to start talking.".into(), who])
        };
        let mut col = column![
            container(svg(self.logo.clone()).width(112).height(112)).style(theme::stu_badge),
            Space::new().height(4),
            text(title).size(22).font(BOLD),
        ]
        .spacing(10)
        .align_x(Alignment::Center);
        for l in lines {
            col = col.push(text(l).size(14).color(MUTED));
        }
        if !has_group {
            col = col.push(Space::new().height(6)).push(
                button(text("Make or join a group").size(14)).padding([10, 18]).style(theme::primary).on_press(Message::OpenGroups),
            );
        }
        center(col).padding(iced::Padding { bottom: 90.0, ..iced::Padding::ZERO }).into()
    }

    fn room_stage(&self) -> El<'_> {
        let me = &self.snap.me;
        let glow = self.glow(me.id);
        let you = if self.snap.pad_playing { "You · playing a sound" } else { "You" };
        let mut tiles: Vec<El> = vec![participant(me.id, &me.name, you, glow, me.muted || me.deafened, false, None)];
        for p in self.members(self.snap.channel) {
            let sub = if p.pad {
                "playing a sound".to_string()
            } else if p.colocated {
                "in this room".to_string()
            } else {
                latency(p.rtt_us)
            };
            let watch = p.sharing.is_some().then_some(Message::Watch(p.id));
            let glow = self.glow(p.id);
            tiles.push(participant(p.id, &p.name, &sub, glow, p.muted || p.deafened, p.sharing.is_some(), watch));
        }
        let alone = tiles.len() == 1;
        let (name, host) = match self.current_channel() {
            Some(c) => (c.name.clone(), if c.mine { "your channel".to_string() } else { format!("made by {}", c.host) }),
            None => ("Joining…".to_string(), String::new()),
        };
        let mut body = column![
            column![text(name).size(26).font(BOLD), text(host).size(13).color(MUTED)]
                .spacing(4)
                .align_x(Alignment::Center),
            row(tiles).spacing(16).wrap().vertical_spacing(16),
        ]
        .spacing(28)
        .align_x(Alignment::Center);
        if alone {
            body = body.push(text("Nobody else here yet. Friends join from their sidebar.").size(13).color(FAINT));
        }
        container(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            // Room for the soundpad above the dock when it's open.
            .padding(iced::Padding { top: 32.0, right: 32.0, bottom: if self.pad_open { 330.0 } else { 110.0 }, left: 32.0 })
            .into()
    }

    fn video_stage(&self, sink: Arc<VideoSink>, id: PeerId) -> El<'_> {
        let peer = self.snap.peers.iter().find(|p| p.id == id);
        let name = peer.map(|p| p.name.clone()).unwrap_or_default();
        let streaming = peer.is_some_and(|p| p.streaming);
        let stats = self.snap.video.clone().unwrap_or_default();
        let has_frame = sink.has_frame.load(std::sync::atomic::Ordering::Relaxed);

        let stat_text = if stats.width > 0 {
            let breakdown = if stats.codec == "H.264" {
                format!(" (enc {:.1} · dec {:.1})", stats.encode_ms, stats.decode_ms)
            } else {
                String::new()
            };
            format!(
                "{} · {}×{} · {} fps · {:.1} ms{breakdown} · {:.0} Mb/s",
                stats.codec, stats.width, stats.height, stats.fps, stats.latency_ms, stats.mbps
            )
        } else {
            "connecting…".into()
        };
        let mut header = row![
            container(
                row![live_badge(), text(format!("{name}'s screen")).size(13).font(SEMIBOLD), text(stat_text).size(12).color(MUTED)]
                    .spacing(10)
                    .align_y(Alignment::Center),
            )
            .padding([7, 12])
            .style(theme::dock),
            Space::new().width(Length::Fill),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if streaming {
            let v = self.snap.stream_volume;
            header = header.push(
                container(
                    row![
                        icon(Icon::Headphones, 14.0, MUTED),
                        slider(0.0..=1.5, v, Message::StreamVolume).step(0.01f32).width(110).style(theme::volume),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .padding([8, 12])
                .style(theme::dock),
            );
        }
        header = header
            .push(button(icon(Icon::Maximize, 16.0, TEXT)).padding(9).style(theme::dock_button(Tone::Normal)).on_press(Message::ToggleFullscreen))
            .push(button(icon(Icon::Close, 16.0, TEXT)).padding(9).style(theme::dock_button(Tone::Normal)).on_press(Message::Unwatch));

        let radius = if self.fullscreen { 0.0 } else { 14.0 };
        let surface: El = if has_frame {
            shader(video::Video { sink, radius }).width(Length::Fill).height(Length::Fill).into()
        } else {
            center(text("Waiting for the first frame…").color(MUTED)).into()
        };
        // Double-click toggles fullscreen.
        let surface = mouse_area(surface).on_double_click(Message::ToggleFullscreen);
        if !self.fullscreen {
            return column![header, surface]
                .spacing(12)
                .padding(iced::Padding { top: 20.0, right: 20.0, bottom: 96.0, left: 20.0 })
                .into();
        }

        // Truly fullscreen: the picture edge to edge, controls float on top
        // and fade with the cursor after a moment without movement.
        let visible = self.controls_visible();
        let mut layers: Vec<El> = vec![surface.into()];
        if visible {
            layers.push(container(header).width(Length::Fill).padding(16).into());
        }
        stack(layers).width(Length::Fill).height(Length::Fill).into()
    }

    // --- overlays ---

    fn share_picker(&self) -> El<'_> {
        let windows_tab = self.picker_tab == PickerTab::Windows;
        let shown: Vec<&Source> = self.sources.iter().filter(|s| s.is_window() == windows_tab).collect();

        let tab = |label: &'static str, t: PickerTab| {
            button(text(label).size(13))
                .padding([6, 14])
                .style(theme::segment(self.picker_tab == t))
                .on_press(Message::PickerTab(t))
        };
        let tabs = container(row![tab("Screens", PickerTab::Screens), tab("Windows", PickerTab::Windows)].spacing(2))
            .padding(3)
            .style(theme::pill(theme::BG));

        let grid: El = if self.sources.is_empty() {
            container(text("Looking for things to share…").color(MUTED)).padding(30).into()
        } else if shown.is_empty() {
            container(text("Nothing here").color(MUTED)).padding(30).into()
        } else {
            let cards: Vec<El> = shown
                .into_iter()
                .map(|s| {
                    let preview: El = match self.thumbs.get(&source_key(s)) {
                        Some(h) => image(h.clone())
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .content_fit(iced::ContentFit::Contain)
                            .into(),
                        None => center(icon(if s.is_window() { Icon::Eye } else { Icon::Monitor }, 26.0, FAINT)).into(),
                    };
                    button(
                        column![
                            container(preview).width(Length::Fill).height(118).style(theme::pill_rect(theme::BG)),
                            text(s.title.clone()).size(13).font(SEMIBOLD).wrapping(text::Wrapping::None),
                            text(s.subtitle.clone()).size(11).color(MUTED).wrapping(text::Wrapping::None),
                        ]
                        .spacing(6),
                    )
                    .padding(8)
                    .width(212)
                    .clip(true)
                    .style(theme::row_button(false))
                    .on_press(Message::ShareSource(s.clone()))
                    .into()
                })
                .collect();
            scrollable(row(cards).spacing(10).wrap().vertical_spacing(10)).height(Length::Fixed(420.0)).into()
        };

        let share_audio = self.snap.share_audio;
        let audio_note = if windows_tab {
            "Only that app's sound"
        } else {
            "Everything except discostu itself — no echo of the call"
        };
        column![
            row![
                text("Share").size(18).font(BOLD),
                Space::new().width(14),
                tabs,
                Space::new().width(Length::Fill),
                button(icon(Icon::Close, 16.0, MUTED)).padding(6).style(theme::ghost).on_press(Message::CloseOverlay),
            ]
            .align_y(Alignment::Center),
            grid,
            row![
                column![
                    text("Share audio").size(14).font(SEMIBOLD),
                    text(audio_note).size(12).color(MUTED),
                ]
                .spacing(2)
                .width(Length::Fill),
                toggler(share_audio).on_toggle(Message::ShareAudio).size(20).style(theme::switch),
            ]
            .align_y(Alignment::Center),
            text("Hardware H.264, low-latency mode, straight from the GPU.").size(11).color(FAINT),
        ]
        .spacing(14)
        .into()
    }

    fn audio_settings(&self) -> El<'_> {
        let d = &self.snap.devices;
        let spec = self.engine.as_ref().map(|e| e.audio_spec()).unwrap_or_default();
        let lists = &self.devices;

        let mut drivers = vec![Driver::Wasapi];
        if !lists.asio.is_empty() || spec.driver == Driver::Asio {
            drivers.push(Driver::Asio);
        }
        let pick = |options: Vec<String>, selected: Option<String>, msg: fn(String) -> Message| -> El<'_> {
            pick_list(options, selected, msg).padding([8, 12]).width(Length::Fill).style(theme::picker).into()
        };
        let mut col = column![
            section("Audio"),
            labeled(
                "Driver",
                pick_list(drivers, Some(spec.driver), Message::Driver)
                    .padding([8, 12])
                    .width(Length::Fill)
                    .style(theme::picker)
                    .into(),
            ),
        ]
        .spacing(10);

        match spec.driver {
            Driver::Asio => {
                col = col.push(labeled("ASIO device", pick(lists.asio.clone(), spec.input.clone(), Message::AsioDriver)));
                // Buffer sizes the driver accepts.
                let mut sizes = vec![Choice { value: None, label: "Auto (smallest glitch-free)".into() }];
                if let Some((lo, hi)) = d.buffer_range {
                    for n in [16u32, 32, 48, 64, 96, 128, 192, 256, 512] {
                        if (lo..=hi).contains(&n) {
                            sizes.push(Choice {
                                value: Some(n),
                                label: format!("{n} frames · {:.2} ms", n as f32 * 1000.0 / d.input_rate.max(1) as f32),
                            });
                        }
                    }
                }
                let current = sizes.iter().find(|c| c.value == spec.asio_buffer).cloned();
                col = col.push(labeled(
                    "Buffer",
                    pick_list(sizes, current, Message::AsioBuffer)
                        .padding([8, 12])
                        .width(Length::Fill)
                        .style(theme::picker)
                        .into(),
                ));
                let wrapper = spec.input.as_deref().is_some_and(|n| {
                    let n = n.to_lowercase();
                    ["fl studio", "asio4all", "flexasio", "generic low latency"].iter().any(|w| n.contains(w))
                });
                if wrapper {
                    col = col.push(
                        text(
                            "This ASIO driver is a wrapper around WASAPI: it only opens the devices picked in its own \
                             control panel and adds its own buffering. Use WASAPI instead — it's at least as fast.",
                        )
                        .size(11)
                        .color(AMBER),
                    );
                }
            }
            Driver::Wasapi => {
                let ins = std::iter::once(DEFAULT_DEVICE.to_string()).chain(lists.wasapi_in.iter().cloned()).collect();
                let outs = std::iter::once(DEFAULT_DEVICE.to_string()).chain(lists.wasapi_out.iter().cloned()).collect();
                col = col
                    .push(labeled(
                        "Microphone",
                        pick(ins, Some(spec.input.clone().unwrap_or_else(|| DEFAULT_DEVICE.into())), Message::InputDevice),
                    ))
                    .push(labeled(
                        "Speakers",
                        pick(outs, Some(spec.output.clone().unwrap_or_else(|| DEFAULT_DEVICE.into())), Message::OutputDevice),
                    ))
                    .push(
                        row![
                            column![
                                text("Exclusive mode").size(14).font(SEMIBOLD),
                                text("Bypasses Windows audio for the lowest latency. Games and other apps can't use your mic or speakers while it's on.")
                                    .size(12)
                                    .color(MUTED),
                            ]
                            .spacing(3)
                            .width(Length::Fill),
                            toggler(spec.exclusive).on_toggle(Message::Exclusive).size(20).style(theme::switch),
                        ]
                        .spacing(16)
                        .align_y(Alignment::Center),
                    );
            }
        }

        if d.input_channels > 1 {
            let mut chans = vec![Choice { value: None, label: "Mix all inputs".into() }];
            chans.extend((0..d.input_channels as u32).map(|c| Choice { value: Some(c), label: format!("Input {}", c + 1) }));
            let current = chans.iter().find(|c| c.value == spec.mic_channel.map(u32::from)).cloned();
            col = col.push(labeled(
                "Mic channel",
                pick_list(chans, current, Message::MicChannel)
                    .padding([8, 12])
                    .width(Length::Fill)
                    .style(theme::picker)
                    .into(),
            ));
        }

        let period = |frames: usize, rate: u32| -> String {
            if frames == 0 {
                "starting…".into()
            } else {
                format!("{frames} frames · {:.2} ms", frames as f32 * 1000.0 / rate.max(1) as f32)
            }
        };
        if let Some(n) = &d.input {
            col = col.push(
                text(format!("In: {n} · {} kHz · {} · {}", d.input_rate / 1000, d.input_mode, period(d.input_period, d.input_rate)))
                    .size(11)
                    .color(FAINT),
            );
        }
        if let Some(n) = &d.output {
            col = col.push(
                text(format!("Out: {n} · {} kHz · {} · {}", d.output_rate / 1000, d.output_mode, period(d.output_period, d.output_rate)))
                    .size(11)
                    .color(FAINT),
            );
        }
        if spec.driver == Driver::Wasapi && (d.input_mode == "shared" || d.output_mode == "shared") {
            col = col.push(
                text("This device's driver only supports Windows' standard 10 ms period. Exclusive mode goes lower.")
                    .size(11)
                    .color(AMBER),
            );
        }
        if let Some(e) = &d.error {
            col = col.push(text(e.clone()).size(12).color(RED));
        }
        let gain = self.snap.mic_gain_db;
        col = col.push(labeled(
            "Mic gain",
            row![
                slider(0.0..=crate::engine::MAX_MIC_GAIN_DB, gain, Message::MicGain).step(1.0f32).style(theme::volume),
                text(format!("+{gain:.0} dB")).size(12).color(MUTED).width(48),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into(),
        ));
        col = col.push(labeled("Your level", self.mic_meter(-60.0, 0.0)));
        col = col.push(
            text("Friends say you're quiet? Turn this up until normal talking fills about half the bar. It's fixed: nothing adjusts it behind your back.")
                .size(11)
                .color(FAINT),
        );

        let limits: Vec<Choice> =
            [200, 400, 800].into_iter().map(|p| Choice { value: Some(p), label: format!("{p}%") }).collect();
        let current = (self.snap.max_volume * 100.0).round() as u32;
        let selected = limits.iter().find(|c| c.value == Some(current)).cloned();
        col = col.push(labeled(
            "Volume limit",
            pick_list(limits, selected, Message::MaxVolume)
                .padding([8, 12])
                .width(Length::Fill)
                .style(theme::picker)
                .into(),
        ));
        col = col.push(
            text("How far each person's volume slider goes. Past 200%, the limiter rounds off their loudest moments instead of letting them clip.")
                .size(11)
                .color(FAINT),
        );
        col = col.push(
            row![
                text("Hear a click or crackle? Save right after it happens.").size(12).color(MUTED).width(Length::Fill),
                button(text("Save last 10 s").size(12)).padding([6, 12]).style(theme::ghost).on_press(Message::SaveDiagnostics),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
        col = col.push(
            text(match crate::update::build() {
                Some(n) => format!("discostu build {n} · updates itself on launch"),
                None => "discostu local build · doesn't update itself".into(),
            })
            .size(11)
            .color(FAINT),
        );
        col.into()
    }

    fn suppression(&self) -> El<'_> {
        let s = &self.snap;
        let switch = switch_row(
            "Noise suppression",
            "Removes fans, hum, keyboards and other background noise from your mic. Adds no delay.".into(),
            s.noise_suppression,
            Toggle::NoiseSuppression,
        );
        if !s.noise_suppression {
            return switch;
        }
        let amount = s.suppression_amount;
        column![
            switch,
            labeled(
                "Strength",
                row![
                    slider(0.0..=1.0, amount, Message::SuppressionAmount).step(0.05f32).style(theme::volume),
                    text(format!("{:.0}%", amount * 100.0)).size(12).color(MUTED).width(48),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .into(),
            ),
        ]
        .spacing(8)
        .into()
    }

    fn settings(&self) -> El<'_> {
        let s = &self.snap;
        let audio = self.audio_settings();

        let echo_note = match s.me.echo_delay_ms {
            Some(ms) => format!("Removes your speakers from your mic. Locked on at {ms:.0} ms."),
            None => "Removes your speakers from your mic.".into(),
        };
        let progress = s.me.profile_progress;
        let voice = column![
            section("Voice processing"),
            switch_row("Echo cancellation", echo_note, s.echo_cancel, Toggle::EchoCancel),
            self.suppression(),
            switch_row(
                "Same-room separation",
                "While someone in your room talks, your mic stays closed, so they never hear themselves come back.".into(),
                s.crosstalk_cancel,
                Toggle::CrosstalkCancel,
            ),
            switch_row(
                "Voice gate",
                "Only transmit when it sounds like you, using your voice profile.".into(),
                s.noise_gate,
                Toggle::NoiseGate,
            ),
            self.profile_card(progress),
        ]
        .spacing(12);

        let connection = self.connection_settings();

        let name = column![
            section("Profile"),
            text_input("Your name", &self.name_draft)
                .on_input(Message::NameChanged)
                .on_submit(Message::NameSubmit)
                .padding([8, 12])
                .size(14)
                .style(theme::input),
        ]
        .spacing(10);

        let budget = self.latency_budget();

        column![
            row![
                text("Settings").size(20).font(BOLD).width(Length::Fill),
                button(icon(Icon::Close, 16.0, MUTED)).padding(6).style(theme::ghost).on_press(Message::CloseOverlay),
            ]
            .align_y(Alignment::Center),
            scrollable(column![name, audio, voice, connection, budget].spacing(26).padding(iced::Padding {
                right: 12.0,
                ..iced::Padding::ZERO
            }))
            .height(Length::Shrink),
        ]
        .spacing(18)
        .into()
    }

    /// Where the milliseconds go, mouth to ear, with the current devices.
    /// The voice profile: what it learned, the mic live against it, and the
    /// controls to reshape it, freeze it, or set how strict the gate is.
    fn profile_card(&self, progress: f32) -> El<'_> {
        let s = &self.snap;
        let p = &s.profile;
        let status = if progress >= 1.0 {
            if s.profile_learning {
                "Trained. Keeps adapting slowly as your voice, mic and room change.".to_string()
            } else {
                "Frozen: it stays exactly as it is until you turn learning back on.".to_string()
            }
        } else {
            format!("{:.0}% trained. It learns the shape of your voice whenever you talk.", progress * 100.0)
        };
        let opens = p.similarity > s.gate_threshold;
        let verdict = if !p.usable {
            "the gate doesn't use the profile until it's trained a little".to_string()
        } else if !p.speaking {
            "waiting for speech".to_string()
        } else if opens {
            "sounds like you, gate opens".to_string()
        } else {
            "doesn't sound like you, gate stays shut".to_string()
        };
        let verdict_color = if p.usable && p.speaking { if opens { GREEN } else { AMBER } } else { FAINT };
        container(
            column![
                row![
                    text("Voice profile").size(14).font(SEMIBOLD).width(Length::Fill),
                    text("Learning").size(12).color(MUTED),
                    toggler(s.profile_learning).on_toggle(Message::ProfileLearning).size(18).style(theme::switch),
                    button(text("Reset").size(12)).padding([4, 10]).style(theme::ghost).on_press(Message::ResetProfile),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                canvas(profile_chart::ProfileChart { view: p }).width(Length::Fill).height(170),
                text(
                    "Line: your voice (shaded: its usual range). Bars: your mic right now, green while you talk. \
                     Drag to reshape a band; right-click a band to ignore it (fan hum, a whine).",
                )
                .size(11)
                .color(FAINT),
                row![
                    text("Strictness").size(13).color(MUTED).width(80),
                    slider(-0.2..=0.8, s.gate_threshold, Message::GateThreshold).step(0.01f32).style(theme::volume),
                    text(format!("{:.2}", s.gate_threshold)).size(12).color(MUTED).width(36),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                text(format!("Match now {:+.2} · {verdict}", p.similarity)).size(12).color(verdict_color),
                text(status).size(12).color(MUTED),
            ]
            .spacing(8),
        )
        .padding(14)
        .style(theme::card)
        .into()
    }

    /// The broker and how reachable we are. (Groups live in the sidebar.)
    fn connection_settings(&self) -> El<'_> {
        let i = &self.snap.internet;
        let mut col = column![section("Connection")].spacing(10);
        let (dot, status) = match &i.status {
            BrokerStatus::Off if i.broker.trim().is_empty() => (FAINT, "Broker off: nobody can find you".to_string()),
            BrokerStatus::Off => (FAINT, "Not connected: make or join a group first".to_string()),
            BrokerStatus::Connecting => (GOLD, "Connecting to the broker…".to_string()),
            BrokerStatus::Connected { observed } => (GREEN, format!("Online. The internet sees you at {observed}.")),
            BrokerStatus::Failed(e) => (RED, e.clone()),
        };
        col = col.push(
            row![container(Space::new()).width(8).height(8).style(move |_| theme::dot(dot)), text(status).size(13).color(MUTED)]
                .spacing(8)
                .align_y(Alignment::Center),
        );
        if !i.group_code.is_empty() {
            let upnp = match &i.portmap {
                PortMap::Trying => "Router port mapping: asking the router…".to_string(),
                PortMap::Mapped { addr, via } => format!("Router port mapping: open at {addr} ({via}), friends can always reach you."),
                PortMap::CarrierNat(ip) => format!(
                    "Router port mapping: your provider puts you behind a shared address ({ip}), so it can't help. \
                     Direct connections still work unless your friend has the same."
                ),
                PortMap::Unavailable(e) => format!("Router port mapping: unavailable ({e}). Hole punching usually works anyway."),
                PortMap::Disabled => "Router port mapping: off".to_string(),
            };
            col = col.push(text(upnp).size(12).color(FAINT));
            let v6 = match i.ipv6.first() {
                Some(a) => format!("IPv6: {a}. Friends with IPv6 reach you directly, no router setup involved."),
                None => "IPv6: none from your provider (IPv4 only).".to_string(),
            };
            col = col.push(text(v6).size(12).color(FAINT));
        }
        let broker_failed_key = matches!(&i.status, BrokerStatus::Failed(e) if e.contains("identity changed"));
        let mut broker_row = row![
            text("Broker").size(13).color(MUTED).width(60),
            text_input(crate::config::DEFAULT_BROKER, &self.broker_draft)
                .on_input(Message::BrokerDraft)
                .on_submit(Message::BrokerSubmit)
                .padding([6, 10])
                .size(13)
                .style(theme::input),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if self.broker_draft.trim() != i.broker.trim() {
            broker_row = broker_row.push(button(text("Save").size(12)).padding([6, 12]).style(theme::primary).on_press(Message::BrokerSubmit));
        }
        if broker_failed_key {
            broker_row = broker_row.push(
                button(text("Trust new key").size(12)).padding([6, 12]).style(theme::ghost).on_press(Message::ForgetBrokerKey),
            );
        }
        col.push(broker_row)
            .push(
                text("The broker only introduces you: voice and video always go straight between you and your friends, encrypted.")
                    .size(11)
                    .color(FAINT),
            )
            .into()
    }

    /// Make a group (with a name) or join one with a code.
    fn groups_dialog(&self) -> El<'_> {
        let create = container(
            column![
                text("Make a group").size(15).font(SEMIBOLD),
                text("Give it a name. You'll get a code to send to your friends.").size(12).color(MUTED),
                row![
                    text_input("Group name", &self.group_name_draft)
                        .id(GROUP_NAME_INPUT)
                        .on_input(Message::GroupNameDraft)
                        .on_submit(Message::GroupCreate)
                        .padding([8, 12])
                        .size(14)
                        .style(theme::input),
                    button(text("Make").size(13)).padding([8, 16]).style(theme::primary).on_press(Message::GroupCreate),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(8),
        )
        .padding(14)
        .style(theme::card);
        let join = container(
            column![
                text("Join a friend's group").size(15).font(SEMIBOLD),
                text("Paste the code they sent you.").size(12).color(MUTED),
                row![
                    text_input("XXXX-XXXX-XXXX-XXXX", &self.group_draft)
                        .on_input(Message::GroupDraft)
                        .on_submit(Message::GroupJoin)
                        .padding([8, 12])
                        .size(14)
                        .font(Font::MONOSPACE)
                        .style(theme::input),
                    button(text("Join").size(13)).padding([8, 16]).style(theme::primary).on_press(Message::GroupJoin),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(8),
        )
        .padding(14)
        .style(theme::card);
        column![
            row![
                text("Groups").size(20).font(BOLD).width(Length::Fill),
                button(icon(Icon::Close, 16.0, MUTED)).padding(6).style(theme::ghost).on_press(Message::CloseOverlay),
            ]
            .align_y(Alignment::Center),
            create,
            join,
            text("Anyone with a group's code can join it: send it only to friends.").size(11).color(FAINT),
        ]
        .spacing(14)
        .into()
    }

    fn latency_budget(&self) -> El<'_> {
        let d = &self.snap.devices;
        let ms = |frames: usize, rate: u32| (frames > 0).then(|| frames as f32 * 1000.0 / rate.max(1) as f32);
        let cap = ms(d.input_period, d.input_rate);
        let play = ms(d.output_period, d.output_rate);
        let block = BLOCK as f32 * 1000.0 / SAMPLE_RATE as f32;
        let best = self.snap.peers.iter().map(|p| p.rtt_us).filter(|r| *r > 0).min();
        let net = best.map(|r| r as f32 / 2000.0);
        let jitter = self
            .snap
            .peers
            .iter()
            .map(|p| p.jitter.target as f32 * block)
            .fold(None, |a: Option<f32>, v| Some(a.map_or(v, |a| a.min(v))));
        let total = [cap, Some(block), net, jitter, play].iter().flatten().sum::<f32>();
        let fmt = |v: Option<f32>, fallback: &str| v.map(|v| format!("{v:.2} ms")).unwrap_or_else(|| fallback.into());
        let line = |label: &'static str, value: String| -> El<'_> {
            row![text(label).size(12).color(MUTED).width(Length::Fill), text(value).size(12).font(SEMIBOLD)].into()
        };
        column![
            section("Latency budget"),
            line("Mic buffer", fmt(cap, "—")),
            line("Processing block", format!("{block:.2} ms")),
            line("Network, one way", fmt(net, "no peers")),
            line("Jitter buffer", fmt(jitter, "—")),
            line("Speaker buffer", fmt(play, "—")),
            line("Total (plus converters)", format!("≈ {total:.1} ms")),
            line("DSP load", format!("{:.0}% of budget", self.snap.dsp_load * 100.0)),
            line("Glitches (xruns / underruns)", format!("{} / {}", d.xruns, self.snap.playback_underruns)),
        ]
        .spacing(6)
        .into()
    }
}

// --- small components -----------------------------------------------------

/// `glow`: the speaking border, see [`App::glow`].
fn avatar<'a>(id: PeerId, name: &str, size: f32, glow: f32) -> El<'a> {
    let initial = name.chars().next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_else(|| "?".into());
    container(text(initial).size(size * 0.42).font(BOLD))
        .width(size)
        .height(size)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        // The low half is the id older versions used: everyone keeps their colour.
        .style(theme::avatar(avatar_color(id as u64), glow, size))
        .into()
}

/// Up to two letters for a group's button: "Disco Crew" → "DC".
/// `name`, cut to `max` characters with an ellipsis.
fn short(name: &str, max: usize) -> String {
    if name.chars().count() <= max {
        return name.to_string();
    }
    let cut: String = name.chars().take(max - 1).collect();
    format!("{}…", cut.trim_end())
}

fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let letters: String = match words.as_slice() {
        [] => "?".into(),
        [one] => one.chars().take(2).collect(),
        [first, .., last] => first.chars().take(1).chain(last.chars().take(1)).collect(),
    };
    letters.to_uppercase()
}

#[allow(clippy::too_many_arguments)]
fn participant<'a>(
    id: PeerId,
    name: &str,
    subtitle: &str,
    glow: f32,
    silenced: bool,
    live: bool,
    on_press: Option<Message>,
) -> El<'a> {
    let mut status = row![].spacing(6).align_y(Alignment::Center);
    if live {
        status = status.push(live_badge());
    }
    if silenced {
        status = status.push(icon(Icon::MicOff, 13.0, RED));
    }
    status = status.push(text(subtitle.to_string()).size(12).color(MUTED));

    let body = container(
        column![
            avatar(id, name, 76.0, glow),
            Space::new().height(4),
            text(name.to_string()).size(15).font(SEMIBOLD),
            status,
        ]
        .spacing(6)
        .align_x(Alignment::Center),
    )
    .width(210)
    .height(186)
    .align_x(Alignment::Center)
    .align_y(Alignment::Center)
    .style(theme::tile(glow));

    match on_press {
        Some(msg) => mouse_area(body).on_press(msg).interaction(iced::mouse::Interaction::Pointer).into(),
        None => body.into(),
    }
}

fn live_badge<'a>() -> El<'a> {
    container(text("LIVE").size(10).font(BOLD).color(Color::WHITE))
        .padding([1, 6])
        .style(theme::pill(RED))
        .into()
}

fn meter<'a>(value: f32, color: Color) -> El<'a> {
    let filled = (value.clamp(0.0, 1.0) * 1000.0).round() as u16;
    let mut r = row![].height(4);
    if filled > 0 {
        r = r.push(container(Space::new()).width(Length::FillPortion(filled)).height(4).style(theme::meter_fill(color)));
    }
    if filled < 1000 {
        r = r.push(container(Space::new()).width(Length::FillPortion(1000 - filled)).height(4).style(theme::meter_track));
    }
    r.into()
}

fn section<'a>(title: &'static str) -> El<'a> {
    column![
        text(title.to_uppercase()).size(11).font(SEMIBOLD).color(FAINT),
        container(Space::new()).width(Length::Fill).height(1).style(theme::divider),
    ]
    .spacing(8)
    .into()
}

fn labeled<'a>(label: &'static str, control: El<'a>) -> El<'a> {
    row![text(label).size(13).color(MUTED).width(110), control].spacing(12).align_y(Alignment::Center).into()
}

fn switch_row<'a>(title: &'static str, note: String, on: bool, t: Toggle) -> El<'a> {
    row![
        column![text(title).size(14).font(SEMIBOLD), text(note).size(12).color(MUTED)].spacing(3).width(Length::Fill),
        toggler(on).on_toggle(move |v| Message::Toggle(t, v)).size(20).style(theme::switch),
    ]
    .spacing(16)
    .align_y(Alignment::Center)
    .into()
}

/// One-way delay to a peer (half the round trip). Whole milliseconds once
/// it's past 10 ms: internet paths wobble by more than the decimals.
fn latency(rtt_us: u64) -> String {
    let ms = rtt_us as f32 / 2000.0;
    match rtt_us {
        0 => "measuring…".into(),
        _ if ms < 10.0 => format!("{ms:.1} ms"),
        _ => format!("{ms:.0} ms"),
    }
}

/// Colours the one-way delay for voice over the internet. Green covers the
/// same country or continent, amber a long or intercontinental path where
/// people start talking over each other, red where conversation drags.
fn latency_color(rtt_us: u64) -> Color {
    match rtt_us / 2000 {
        _ if rtt_us == 0 => FAINT,
        ms if ms < 50 => GREEN,
        ms if ms < 125 => AMBER,
        _ => RED,
    }
}
