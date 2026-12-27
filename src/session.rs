//! Everything on screen while connected.
mod extras;
mod windows;

use crate::{
    audio::{self, Controls, SPEAKING},
    clip::{self, Player, Recorder},
    emoji,
    files::{Files, Preview, is_image, size},
    net::{self, Net, camera_of},
    screen::{Quality, Share, What},
    settings::{Settings, percent, quality},
    text,
    theme::{
        self, RED, accent, alert, avatar, bold, card, dim, dot, heading, icon, live, look,
        menu_item, paint_avatar, panel, primary,
    },
};
use chrono::{DateTime, Local, TimeZone};
use eframe::egui::{
    self, Align, Align2, AtomExt as _, Color32, FontId, Frame, Layout, Margin, Popup,
    PopupCloseBehavior, Rect, RichText, Sense, TextStyle, Ui, UiBuilder, pos2, vec2,
};
use extras::{Gifs, Plan, bot_tag};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    path::PathBuf,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use voicespeak::*;
use windows::{Asking, Float, Floating, Managing, presence_name};

/// What the session borrows from the app for a frame.
pub struct Env<'a> {
    pub net: &'a Net,
    pub settings: &'a Settings,
    pub controls: &'a Arc<Controls>,
    /// This app hosts the server.
    pub mine: bool,
    /// The server and the channel of a call that runs on another server.
    pub elsewhere: Option<(String, String)>,
}

/// What the user does not want to hear of on this server.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Quiet {
    pub all: bool,
    pub places: HashSet<Place>,
    /// Their messages are hidden too.
    pub people: HashSet<u32>,
}

/// What the session cannot do itself.
pub enum Want {
    Settings,
    /// Tells every server.
    Everywhere(ClientMsg),
    Invite,
    StopHosting,
    /// Leave this server for good.
    Leave,
    /// End the call on another server, or go there.
    HangUp,
    SeeCall,
    /// Play this louder or quieter, and remember it.
    Volume(audio::Source, f32),
    /// Remember this screen quality.
    Quality(Quality),
    Chime(&'static [f32]),
    /// Play this sound of the server into the call.
    Sound(String),
}

struct Screen {
    id: u32,
    label: String,
    size: (u32, u32),
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Chat(Place),
    Voice(u32),
}

enum Action {
    Reply(u64),
    Edit(u64),
    Delete(u64),
    Pin(u64),
    React(u64, String),
    Vote(u64, usize),
    /// Goes to this message, however old it is.
    Jump(u64),
    Older,
    Save(FileInfo),
    Zoom(FileInfo),
    Play(FileInfo),
    Go(View),
    /// Opens this at a place on screen.
    Open(Float, egui::Pos2, Align2),
}

/// Something that cannot be undone, waiting for a yes.
#[derive(Clone, Copy)]
enum Ask {
    DeleteRoom(u32),
    Ban(u32),
    Kick(u32),
    NewOwner(u32),
    Leave,
}

pub struct Session {
    pub me: u32,
    pub wants: Vec<Want>,
    pub server: Server,
    pub quiet: Quiet,
    /// Shown for a few seconds.
    toast: Option<(String, Instant)>,
    pub files: Files,
    rooms: Vec<Room>,
    people: Vec<Person>,
    dms: Vec<u32>,
    /// Loaded messages of the conversations opened so far, oldest first.
    chats: HashMap<Place, Vec<Chat>>,
    /// Conversations with nothing older left to load.
    complete: HashSet<Place>,
    view: View,
    unread: HashMap<Place, u32>,
    /// How many of those mention the user.
    mentions: HashMap<Place, u32>,
    /// The first message that the user had not seen when they came here.
    new_from: Option<u64>,
    /// The user just opened this conversation, or was in another window.
    away: bool,
    /// Categories that show only what matters.
    folded: HashSet<String>,
    float: Option<Floating>,
    /// The channel being created or changed.
    changing: Option<Room>,
    managing: Option<Managing>,
    /// The poll being written.
    asking: Option<Asking>,
    /// The message to go to, and the oldest one that was loaded when older ones were last asked for.
    jump: Option<(u64, Option<u64>)>,
    /// A message that stands out for a moment.
    marked: Option<(u64, Instant)>,
    /// When the user last wrote something. The end of the conversation comes into view then.
    sent: Option<Instant>,
    drafts: HashMap<Place, String>,
    attached: Option<PathBuf>,
    reply: Option<u64>,
    editing: Option<u64>,
    search: String,
    /// Only pinned messages are shown.
    pins: bool,
    /// What the search or `pins` brought up.
    found: Vec<Chat>,
    /// What is typed in the window for going somewhere, while it is open.
    going: Option<String>,
    /// Whether V was down in the last frame.
    v_down: bool,
    hide_people: bool,
    typing: HashMap<u32, (Place, Instant)>,
    typing_sent: Option<Instant>,
    ask: Option<Ask>,
    zoomed: Option<FileInfo>,
    /// Microphone and speakers, open during a call.
    call: Option<[audio::Running; 2]>,
    call_opened: Instant,
    share: Option<Share>,
    camera: Option<Share>,
    /// To choose from: what FFmpeg calls them, and what people do.
    cameras: Vec<(String, String)>,
    /// Screens to choose from while the share window is open, and the choices made there.
    picker: Vec<Screen>,
    picked: usize,
    quality: Quality,
    /// The enlarged screen covers the monitor.
    full: bool,
    /// By the number of the person, and cameras by `camera_of` that.
    screens: HashMap<u32, egui::TextureHandle>,
    enlarged: Option<u32>,
    /// The message that a thread is being created for, and the name of the thread.
    naming: Option<(u64, String)>,
    /// The same message until the thread is there, to go to it.
    opening: Option<u64>,
    events: Vec<Event>,
    events_open: bool,
    /// The event being written.
    plan: Option<Plan>,
    /// Events that the user was told about when they began.
    reminded: HashSet<u32>,
    gifs: Gifs,
    recorder: Option<Recorder>,
    /// The sound file that plays.
    player: Option<Player>,
    /// Whom the user asked to be friends, and who asked the user. Friends are in both.
    friends: (Vec<u32>, Vec<u32>),
    friends_known: bool,
    /// The audit log.
    deeds: Vec<Deed>,
    /// A bot whose token was just made.
    token: Option<(u32, String)>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn local(time: u64) -> DateTime<Local> {
    let time = Local.timestamp_millis_opt(time as i64);
    time.single().unwrap_or_default()
}

fn when(time: u64) -> String {
    let (then, now) = (local(time), Local::now());
    let clock = then.format("%H:%M");
    match (now.date_naive() - then.date_naive()).num_days() {
        0 => format!("Today at {clock}"),
        1 => format!("Yesterday at {clock}"),
        _ => then.format("%d/%m/%Y %H:%M").to_string(),
    }
}

/// `None` is offline.
fn presence_of(p: &Person) -> Option<Presence> {
    p.online.then_some(p.presence)
}

fn category_name(room: &Room) -> String {
    match (room.category.as_str(), room.voice) {
        ("", false) => "Text Channels".into(),
        ("", true) => "Voice Channels".into(),
        (name, _) => name.into(),
    }
}

fn react(env: &Env, id: u64, emoji: &str) {
    // Servers up to 0.5.1 know only the first few.
    env.net.send(&match known_reaction(emoji) {
        Some(reaction) => ClientMsg::React { id, reaction },
        None => ClientMsg::ReactWith {
            id,
            emoji: emoji.into(),
        },
    });
}

/// A line between messages, with the day in the middle and the start of new messages on the right.
fn divider(ui: &mut Ui, day: &str, unseen: bool) {
    let height = if day.is_empty() { 12.0 } else { 32.0 };
    let size = vec2(ui.available_width(), height);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let rect = rect.shrink2(vec2(16.0, 0.0));
    let color = match unseen {
        true => RED,
        false => ui.visuals().widgets.noninteractive.bg_stroke.color,
    };
    let painter = ui.painter();
    let y = rect.center().y;
    let font = FontId::proportional(12.0);
    let text = painter.layout_no_wrap(day.into(), font.clone(), dim(ui));
    let gap = if day.is_empty() {
        0.0
    } else {
        text.size().x / 2.0 + 8.0
    };
    let middle = rect.center().x;
    painter.hline(rect.left()..=middle - gap, y, (1.0, color));
    painter.hline(middle + gap..=rect.right(), y, (1.0, color));
    let at = Align2::CENTER_CENTER.anchor_size(rect.center(), text.size());
    painter.galley(at.min, text, dim(ui));
    if unseen {
        let tag = Rect::from_center_size(pos2(rect.right() - 16.0, y), vec2(34.0, 15.0));
        painter.rect_filled(tag, 4, RED);
        let center = Align2::CENTER_CENTER;
        painter.text(
            tag.center(),
            center,
            "NEW",
            FontId::proportional(10.0),
            Color32::WHITE,
        );
    }
}

fn paint_crown(ui: &Ui, at: Rect) {
    if let Some(crown) = emoji::whole("👑") {
        emoji::image(ui, crown, at.width()).paint_at(ui, at);
    }
}

/// Marks the owner of the server.
fn crown(ui: &mut Ui, p: &Person) {
    if p.role == Role::Owner {
        let (rect, response) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
        paint_crown(ui, rect);
        response.on_hover_text("Server owner");
    }
}

/// Splits an area into `n` equal cells, with the column count that fits the largest wide screens.
fn grid(area: Rect, n: usize) -> Vec<Rect> {
    let size = |columns: usize| {
        vec2(
            area.width() / columns as f32,
            area.height() / n.div_ceil(columns) as f32,
        )
    };
    let fits = |columns: &usize| size(*columns).x.min(size(*columns).y * 16.0 / 9.0);
    let columns = (1..=n)
        .max_by(|a, b| fits(a).total_cmp(&fits(b)))
        .unwrap_or(1);
    let size = size(columns);
    let cell = |i: usize| area.min + size * vec2((i % columns) as f32, (i / columns) as f32);
    (0..n)
        .map(|i| Rect::from_min_size(cell(i), size).shrink(5.0))
        .collect()
}

fn first_room(rooms: &[Room]) -> View {
    let text = |r: &&Room| !r.voice && r.parent.is_none();
    View::Chat(Place::Room(rooms.iter().find(text).map_or(0, |r| r.id)))
}

impl Session {
    pub fn new(
        me: u32,
        server: Server,
        files: Files,
        rooms: Vec<Room>,
        dms: Vec<u32>,
        unread: Vec<(Place, u32)>,
        mentions: Vec<(u32, u32)>,
    ) -> Self {
        Self {
            me,
            wants: vec![],
            server,
            quiet: Quiet::default(),
            toast: None,
            files,
            view: first_room(&rooms),
            rooms,
            people: vec![],
            dms,
            chats: HashMap::new(),
            complete: HashSet::new(),
            unread: unread.into_iter().collect(),
            mentions: mentions
                .into_iter()
                .map(|(room, n)| (Place::Room(room), n))
                .collect(),
            new_from: None,
            away: true,
            folded: HashSet::new(),
            float: None,
            changing: None,
            managing: None,
            asking: None,
            jump: None,
            marked: None,
            sent: None,
            drafts: HashMap::new(),
            attached: None,
            reply: None,
            editing: None,
            search: String::new(),
            pins: false,
            found: vec![],
            going: None,
            v_down: false,
            hide_people: false,
            typing: HashMap::new(),
            typing_sent: None,
            ask: None,
            zoomed: None,
            call: None,
            call_opened: Instant::now(),
            share: None,
            camera: None,
            cameras: vec![],
            picker: vec![],
            picked: 0,
            quality: Quality::default(),
            full: false,
            screens: HashMap::new(),
            enlarged: None,
            naming: None,
            opening: None,
            events: vec![],
            events_open: false,
            plan: None,
            reminded: HashSet::new(),
            gifs: Gifs::default(),
            recorder: None,
            player: None,
            friends: Default::default(),
            friends_known: false,
            deeds: vec![],
            token: None,
        }
    }

    pub fn notice(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    pub fn attach(&mut self, path: PathBuf) {
        self.attached = Some(path);
        self.editing = None;
    }

    pub fn receive(&mut self, msg: ServerMsg) {
        match msg {
            ServerMsg::Server(server) => self.server = server,
            ServerMsg::Rooms(rooms) => {
                self.rooms = rooms;
                // Whoever gets back into a channel has missed something.
                let known = |p: &Place| match p {
                    Place::Room(id) => self.rooms.iter().any(|r| r.id == *id),
                    Place::Dm(_) => true,
                };
                self.chats.retain(|p, _| known(p));
                self.complete.retain(known);
                self.unread.retain(|p, _| known(p));
                self.mentions.retain(|p, _| known(p));
                if let View::Chat(Place::Room(id)) | View::Voice(id) = self.view
                    && self.room(id).is_none()
                {
                    self.show(first_room(&self.rooms));
                }
                let new = self.opening.and_then(|m| self.thread_of(m));
                if let Some(id) = new.map(|r| r.id) {
                    self.opening = None;
                    self.show(View::Chat(Place::Room(id)));
                }
            }
            ServerMsg::People(people) => {
                let before = self.voice_room();
                let with_me = |s: &Self| -> HashSet<u32> {
                    let room = s.voice_room();
                    let there = |p: &&Person| room.is_some() && p.voice == room;
                    s.people.iter().filter(there).map(|p| p.id).collect()
                };
                let old = with_me(self);
                self.people = people;
                let new = with_me(self);
                if !new.is_subset(&old) {
                    self.wants.push(Want::Chime(audio::JOIN));
                } else if new != old {
                    self.wants.push(Want::Chime(audio::LEAVE));
                }
                // Leaving by ourselves closes the call first, so this was not our doing.
                if before.is_some() && self.voice_room().is_none() && self.in_call() {
                    (self.call, self.share, self.camera) = (None, None, None);
                    self.notice("You were disconnected from the voice channel");
                }
            }
            ServerMsg::Chat(chat) => {
                if chat.author != self.me {
                    *self.unread.entry(chat.place).or_default() += 1;
                    if self.mentions_me(&chat.text) {
                        *self.mentions.entry(chat.place).or_default() += 1;
                    }
                }
                if let Place::Dm(peer) = chat.place {
                    self.open_dm(peer);
                }
                self.typing.remove(&chat.author);
                // Conversations that are not loaded yet get it with their history.
                if let Some(chats) = self.chats.get_mut(&chat.place) {
                    chats.push(chat);
                }
            }
            ServerMsg::Update(chat) => {
                for old in self
                    .chats
                    .values_mut()
                    .flatten()
                    .chain(&mut self.found)
                    .filter(|c| c.id == chat.id)
                {
                    *old = chat.clone();
                }
            }
            ServerMsg::Deleted(id) => {
                self.chats
                    .values_mut()
                    .chain([&mut self.found])
                    .for_each(|c| c.retain(|c| c.id != id));
                self.reply.take_if(|r| *r == id);
                if self.editing.take_if(|e| *e == id).is_some() {
                    self.draft().clear();
                }
            }
            ServerMsg::Typing { id, place } => {
                self.typing.insert(id, (place, Instant::now()));
            }
            ServerMsg::History {
                place,
                search,
                pinned,
                chats,
                ..
            } if pinned || !search.is_empty() => {
                if self.view == View::Chat(place) && self.search == search && self.pins == pinned {
                    self.found = chats;
                }
            }
            ServerMsg::History {
                place,
                before,
                mut chats,
                ..
            } => {
                if chats.len() < PAGE {
                    self.complete.insert(place);
                }
                if before.is_some() {
                    chats.append(self.chats.entry(place).or_default());
                }
                self.chats.insert(place, chats);
            }
            ServerMsg::Notice(text) => {
                // Such as a channel that was full.
                if self.in_call() && self.voice_room().is_none() {
                    self.call = None;
                }
                self.opening = None;
                self.notice(text);
            }
            ServerMsg::Sound { id, by } => {
                let sound = self.server.extras.iter().find(|e| e.id == id);
                if let Some(sound) = sound.filter(|_| !self.quiet.people.contains(&by)) {
                    self.wants.push(Want::Sound(sound.file.clone()));
                }
            }
            ServerMsg::Events(events) => self.events = events,
            ServerMsg::Friends { asked, asked_by } => self.receive_friends(asked, asked_by),
            ServerMsg::BotToken { id, token } => self.token = Some((id, token)),
            ServerMsg::Log(deeds) => self.deeds = deeds,
            ServerMsg::Welcome { .. } | ServerMsg::Error(_) => {}
        }
    }

    /// What a message should sound like, unless the user is looking at its conversation.
    pub fn sound_for(&self, msg: &ServerMsg, focused: bool) -> Option<&'static [f32]> {
        let ServerMsg::Chat(chat) = msg else {
            return None;
        };
        let seen = focused && self.view == View::Chat(chat.place);
        let busy = |p: &Person| p.presence == Presence::DoNotDisturb;
        let blocked = self.quiet.people.contains(&chat.author);
        if chat.author == self.me || seen || blocked || self.me().is_some_and(busy) {
            return None;
        }
        let mention = self.mentions_me(&chat.text);
        // Muting is against the noise, not against being called.
        if self.is_muted(chat.place) && !mention {
            return None;
        }
        Some(if mention {
            audio::MENTION
        } else {
            audio::MESSAGE
        })
    }

    fn is_muted(&self, place: Place) -> bool {
        let blocked = matches!(place, Place::Dm(peer) if self.quiet.people.contains(&peer));
        blocked || self.quiet.all || self.quiet.places.contains(&place)
    }

    /// By name, by a role, or with everybody else.
    fn mentions_me(&self, text: &str) -> bool {
        let Some(me) = self.me() else { return false };
        let badges = self.server.badges.iter();
        let badges = badges.filter(|b| me.badges.contains(&b.id));
        let names: Vec<_> = badges.map(|b| b.name.as_str()).chain([&*me.name]).collect();
        text::mentions(text, &names)
    }

    /// Whether there is anything new, and how much of it is for this user.
    pub fn waiting(&self) -> (bool, u32) {
        let heard = self.unread.iter().filter(|(p, _)| !self.is_muted(**p));
        let direct = heard.clone().filter(|(p, _)| matches!(p, Place::Dm(_)));
        let count = direct.map(|(_, n)| n).chain(self.mentions.values()).sum();
        (heard.count() > 0, count)
    }

    /// The picture of the server.
    pub fn icon(&self) -> Option<egui::TextureHandle> {
        match self.files.preview(self.server.icon.as_ref()?) {
            Preview::Ready(picture) => Some(picture),
            _ => None,
        }
    }

    pub fn me(&self) -> Option<&Person> {
        self.person(self.me)
    }

    pub fn may(&self, permission: u32) -> bool {
        self.me().is_some_and(|p| p.may(permission))
    }

    /// The first role of somebody, which is where the member list puts them.
    fn badge(&self, p: &Person) -> Option<&Badge> {
        let badges = &self.server.badges;
        badges.iter().find(|b| p.badges.contains(&b.id))
    }

    /// The color of somebody's name, or 0.
    fn color(&self, p: &Person) -> u32 {
        let badges = self.server.badges.iter();
        let mut colored = badges.filter(|b| b.color != 0 && p.badges.contains(&b.id));
        colored.next().map_or(0, |b| b.color)
    }

    fn may_pin(&self, chat: &Chat) -> bool {
        matches!(chat.place, Place::Dm(_)) || self.may(MANAGE_MESSAGES)
    }

    fn may_edit(&self, chat: &Chat) -> bool {
        chat.author == self.me && !chat.joined && chat.poll.is_none()
    }

    fn may_delete(&self, chat: &Chat) -> bool {
        let room = matches!(chat.place, Place::Room(_));
        chat.author == self.me || room && self.may(MANAGE_MESSAGES)
    }

    fn room(&self, id: u32) -> Option<&Room> {
        self.rooms.iter().find(|r| r.id == id)
    }

    fn person(&self, id: u32) -> Option<&Person> {
        self.people.iter().find(|p| p.id == id)
    }

    fn name(&self, id: u32) -> &str {
        self.person(id).map_or("unknown", |p| &p.name)
    }

    fn room_name_of(&self, id: u32) -> &str {
        self.room(id).map_or("", |r| &r.name)
    }

    pub fn role(&self) -> Role {
        self.person(self.me).map_or(Role::Member, |p| p.role)
    }

    pub fn picture(&self, id: u32) -> Option<egui::TextureHandle> {
        match self.files.preview(self.person(id)?.avatar.as_ref()?) {
            Preview::Ready(picture) => Some(picture),
            _ => None,
        }
    }

    fn open_dm(&mut self, peer: u32) {
        if !self.dms.contains(&peer) {
            self.dms.insert(0, peer);
        }
    }

    fn draft(&mut self) -> &mut String {
        let place = if let View::Chat(place) = self.view {
            place
        } else {
            Place::Room(0)
        };
        self.drafts.entry(place).or_default()
    }

    fn show(&mut self, view: View) {
        if self.editing.take().is_some() {
            self.draft().clear();
        }
        self.reply = None;
        self.attached = None;
        self.recorder = None;
        self.search.clear();
        self.pins = false;
        self.jump = None;
        self.new_from = None;
        self.away = true;
        self.view = view;
    }

    pub fn in_call(&self) -> bool {
        self.call.is_some()
    }

    fn voice_room(&self) -> Option<u32> {
        self.person(self.me)?.voice
    }

    /// The channel that the user talks in.
    pub fn call_name(&self) -> String {
        let room = self.voice_room().unwrap_or_default();
        self.room_name_of(room).into()
    }

    /// Shows who is in the call.
    pub fn see_call(&mut self) {
        if let Some(room) = self.voice_room() {
            self.show(View::Voice(room));
        }
    }

    /// Opens the devices again if one stopped working.
    pub fn check_audio(&mut self, net: &Net, settings: &Settings, controls: &Arc<Controls>) {
        // The pause keeps a device that fails right away from being reopened in a tight loop.
        if self.call_opened.elapsed() > Duration::from_secs(2) && controls.failed.load(Relaxed) {
            self.reopen_audio(net, settings, controls);
        }
    }

    fn open_audio(&mut self, net: &Net, settings: &Settings, controls: &Arc<Controls>) -> bool {
        self.call = None;
        self.call_opened = Instant::now();
        // What the last call did not play to its end.
        net.mixer.clips.lock().unwrap().clear();
        controls.failed.store(false, Relaxed);
        let mic = audio::open_mic(&settings.mic, Some(net.out.clone()), controls.clone());
        let speakers =
            audio::open_speakers(&settings.speakers, net.mixer.clone(), controls.clone());
        match mic.and_then(|mic| Ok([mic, speakers?])) {
            Ok(call) => self.call = Some(call),
            Err(e) => self.notice(format!("Cannot open audio: {e}")),
        }
        self.call.is_some()
    }

    /// Switches a running call to the devices chosen in the settings, or to working ones.
    pub fn reopen_audio(&mut self, net: &Net, settings: &Settings, controls: &Arc<Controls>) {
        if !self.open_audio(net, settings, controls) {
            self.leave_voice(net);
        }
    }

    fn join_voice(&mut self, env: &Env, room: u32) {
        let limit = self.room(room).map_or(0, |r| r.limit as usize);
        let there = self.people.iter().filter(|p| p.voice == Some(room));
        if limit > 0 && there.count() >= limit && !self.may(MANAGE_ROOMS) {
            return self.notice("That channel is full");
        }
        self.stop_share(env.net);
        self.stop_camera(env.net);
        if self.in_call() || self.open_audio(env.net, env.settings, env.controls) {
            env.net.send(&ClientMsg::Voice { room: Some(room) });
        }
    }

    pub fn leave_voice(&mut self, net: &Net) {
        self.stop_share(net);
        self.stop_camera(net);
        self.call = None;
        net.send(&ClientMsg::Voice { room: None });
    }

    fn pick_screen(&mut self, env: &Env) {
        let screens = xcap::Monitor::all().unwrap_or_default();
        self.picker = screens
            .iter()
            .filter_map(|m| {
                let name = m
                    .friendly_name()
                    .or_else(|_| m.name())
                    .unwrap_or("Screen".into());
                let size = (m.width().ok()?, m.height().ok()?);
                Some(Screen {
                    id: m.id().ok()?,
                    label: format!("{name}, {} x {}", size.0, size.1),
                    size,
                })
            })
            .collect();
        self.picked = 0;
        self.quality = env.settings.screen;
        if self.picker.is_empty() {
            self.notice("No screen can be captured here");
        }
    }

    fn start_share(&mut self, net: &Net, ctx: &egui::Context, id: u32, quality: Quality) {
        self.picker.clear();
        net.send(&ClientMsg::Share { on: true });
        let outs = [net.out.clone(), net.video.clone()];
        let events = net.events_tx.clone();
        let (what, own) = (What::Screen(id), (self.me, net.frames.clone()));
        self.share = Some(Share::start(what, quality, outs, events, ctx.clone(), own));
    }

    /// Applies a changed quality to a running share.
    pub fn restart_share(&mut self, net: &Net, ctx: &egui::Context, quality: Quality) {
        if let Some(What::Screen(id)) = self.share.take().map(|s| s.what.clone()) {
            self.start_share(net, ctx, id, quality);
        }
    }

    pub fn stop_share(&mut self, net: &Net) {
        self.picker.clear();
        if self.share.take().is_some() {
            net.send(&ClientMsg::Share { on: false });
        }
    }

    fn speaking(&self, env: &Env, id: u32) -> bool {
        if id == self.me {
            return self.in_call() && !env.controls.silent() && env.controls.level() > SPEAKING;
        }
        env.net.mixer.speaking(id)
    }

    pub fn ui(&mut self, ui: &mut Ui, env: &Env) {
        for (id, image) in env.net.frames.lock().unwrap().drain() {
            match self.screens.get_mut(&id) {
                Some(texture) => texture.set(image, Default::default()),
                None => {
                    self.screens.insert(
                        id,
                        ui.ctx().load_texture("screen", image, Default::default()),
                    );
                }
            }
        }
        // egui reads only text from the clipboard, and otherwise leaves out that V was pressed.
        let (v_down, v_up) = ui.input(|i| (i.key_down(egui::Key::V), i.key_released(egui::Key::V)));
        let pasted = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))));
        if v_up && !self.v_down && matches!(self.view, View::Chat(_)) && self.editing.is_none() {
            self.files.paste();
        }
        self.v_down = v_down || pasted || self.v_down && !v_up;
        let room = self.voice_room();
        self.screens.retain(|id, _| {
            let sends = |p: &Person| p.sharing && p.id == *id || p.camera && camera_of(p.id) == *id;
            self.people.iter().any(|p| p.voice == room && sends(p))
        });
        self.check_player();
        self.typing
            .retain(|_, (_, at)| at.elapsed() < Duration::from_secs(4));
        // Speaking rings follow the audio threads; message ages only need a slow tick.
        let tick = if room.is_some() {
            150
        } else if self.typing.is_empty() {
            30_000
        } else {
            1000
        };
        ui.ctx().request_repaint_after(Duration::from_millis(tick));

        // Columns differ by their shade, cards by the gaps between them.
        let visuals = ui.visuals();
        let (card, back) = (visuals.window_fill, visuals.panel_fill);
        let (side_frame, frame) = if look(ui).floating {
            let gap = Frame::new().fill(back).inner_margin(6);
            (gap, gap)
        } else {
            let raised = visuals.extreme_bg_color;
            let middle = match self.view {
                View::Chat(_) => card.lerp_to_gamma(raised, 0.4),
                View::Voice(_) => back,
            };
            (Frame::new().fill(card), Frame::new().fill(middle))
        };
        let side = |panel: egui::Panel, size| {
            panel
                .frame(side_frame)
                .resizable(true)
                .show_separator_line(false)
                .default_size(size)
                .size_range(190.0..=340.0)
        };
        side(egui::Panel::left("rooms"), 256.0).show(ui, |ui| self.sidebar(ui, env));
        if !self.hide_people {
            side(egui::Panel::right("people"), 240.0).show(ui, |ui| self.people_list(ui, env));
        }
        egui::CentralPanel::default()
            .frame(frame)
            .show(ui, |ui| match self.view {
                View::Chat(place) => self.chat_view(ui, env, place),
                View::Voice(room) => self.voice_view(ui, env, room),
            });
        let ctx = ui.ctx().clone();
        self.picker_window(&ctx, env);
        self.full_screen(&ctx);
        self.ask_window(&ctx, env);
        self.zoom_window(&ctx);
        self.go_window(&ctx, env);
        self.channel_window(&ctx, env);
        self.server_window(&ctx, env);
        self.poll_window(&ctx, env);
        self.thread_window(&ctx, env);
        self.events_window(&ctx, env);
        self.camera_window(&ctx, env);
        self.floating(&ctx, env);
    }

    fn sidebar(&mut self, ui: &mut Ui, env: &Env) {
        egui::Panel::bottom("me")
            .frame(Frame::new())
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                if self.in_call() {
                    self.call_dock(ui, env);
                } else if let Some((server, room)) = &env.elsewhere {
                    self.other_call(ui, server, room);
                }
                let fill = self.dock_fill(ui);
                panel(ui, 8).fill(fill).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let Some(me) = self.person(self.me).cloned() else {
                            return;
                        };
                        let ring = self.speaking(env, self.me).then(|| live(ui));
                        let picture = avatar(ui, &me.name, self.picture(self.me), 34.0, ring);
                        dot(ui, picture, presence_of(&me), fill);
                        let click = ui.interact(picture, ui.id().with("me"), Sense::click());
                        let label = "Your status and profile";
                        click.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label)
                        });
                        if click.on_hover_text(label).clicked() {
                            let at = picture.left_top() - vec2(0.0, 16.0);
                            self.open(Float::Person(self.me), at, Align2::LEFT_BOTTOM);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if icon(ui, "⚙", "Settings", None, 30.0).clicked() {
                                self.wants.push(Want::Settings);
                            }
                            self.mic_buttons(ui, env, 30.0);
                            let status = if me.status.is_empty() {
                                presence_name(me.presence)
                            } else {
                                &me.status
                            };
                            two_lines(ui, bold(&me.name), status, dim(ui));
                        });
                    });
                });
            });
        let above = Frame::new().outer_margin(Margin {
            bottom: if look(ui).floating { 8 } else { 0 },
            ..Margin::ZERO
        });
        egui::CentralPanel::default().frame(above).show(ui, |ui| {
            panel(ui, 8).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                self.server_menu(ui, env);
                // Level with the line below the header.
                ui.add(egui::Separator::default().spacing(4.0).grow(8.0));
                ui.add_space(4.0);
                ui.spacing_mut().item_spacing.y = 2.0;
                let faint = dim(ui);
                let mark = |glyph| RichText::new(glyph).color(faint);
                let [invite, go, events_mark] = [mark("👤"), mark("🔍"), mark("📅")];
                if row(ui, invite, "Invite friends", false, false, 0).clicked() {
                    self.wants.push(Want::Invite);
                }
                let key = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::K);
                let hint = ui.ctx().format_shortcut(&key);
                let go =
                    row(ui, go, "Go to a channel or person", false, false, 0).on_hover_text(hint);
                if go.clicked() || ui.input_mut(|i| i.consume_shortcut(&key)) {
                    self.going = Some(String::new());
                }
                let events = match self.events.len() {
                    0 => "Events".into(),
                    n => format!("Events — {n}"),
                };
                if row(ui, events_mark, &events, self.events_open, false, 0).clicked() {
                    self.events_open = true;
                }
                ui.add(egui::Separator::default().spacing(16.0).grow(8.0));
                egui::ScrollArea::vertical().show(ui, |ui| self.room_list(ui, env));
            });
        });
    }

    fn dock_fill(&self, ui: &Ui) -> Color32 {
        let visuals = ui.visuals();
        if look(ui).floating {
            visuals.window_fill
        } else {
            visuals.panel_fill.lerp_to_gamma(visuals.window_fill, 0.4)
        }
    }

    /// The server's name, which opens what can be done with the server.
    fn server_menu(&mut self, ui: &mut Ui, env: &Env) {
        let title = bold(&self.server.name).size(16.0);
        let button =
            egui::Button::new((title, egui::Atom::grow(), RichText::new("⏷").color(dim(ui))));
        let button = ui.add(
            button
                .truncate()
                .frame_when_inactive(false)
                .min_size(vec2(ui.available_width(), 32.0)),
        );
        Popup::menu(&button).width(220.0).show(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let (blue, red) = (Some(accent(ui)), Some(alert(ui)));
            if menu_item(ui, "Invite friends", "👤", blue) {
                self.wants.push(Want::Invite);
            }
            let label = match self.quiet.all {
                true => "Unmute server",
                false => "Mute server",
            };
            if menu_item(ui, label, "🔇", None) {
                self.quiet.all = !self.quiet.all;
            }
            if !self.tabs().is_empty() && menu_item(ui, "Server settings", "⚙", None) {
                self.manage();
            }
            if self.may(MANAGE_ROOMS) && menu_item(ui, "Create channel", "+", None) {
                self.changing = Some(Room::default());
            }
            // The owner first has to make somebody else the owner.
            let owner = self.role() == Role::Owner;
            if env.mine || !owner {
                ui.separator();
            }
            if env.mine && menu_item(ui, "Stop hosting", "", red) {
                self.wants.push(Want::StopHosting);
            }
            if !owner && menu_item(ui, "Leave server", "", red) {
                self.ask = Some(Ask::Leave);
            }
        });
    }

    fn room_list(&mut self, ui: &mut Ui, env: &Env) {
        let mut go = None;
        ui.spacing_mut().item_spacing.y = 2.0;
        let mut categories: Vec<(String, Vec<Room>)> = vec![];
        for room in self.rooms.iter().filter(|r| r.parent.is_none()) {
            let name = category_name(room);
            match categories.iter_mut().find(|(n, _)| *n == name) {
                Some((_, rooms)) => rooms.push(room.clone()),
                None => categories.push((name, vec![room.clone()])),
            }
        }
        for (name, mut rooms) in categories {
            rooms.sort_by_key(|r| r.voice);
            let folded = self.folded.contains(&name);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.may(MANAGE_ROOMS)
                        && icon(ui, "+", "Create channel", None, 22.0).clicked()
                    {
                        self.changing = Some(Room {
                            voice: rooms[0].voice,
                            category: rooms[0].category.clone(),
                            ..Default::default()
                        });
                    }
                    let mark = RichText::new(if folded { "⏵" } else { "⏷" }).size(9.0);
                    let title = bold(&name).small().color(dim(ui));
                    ui.spacing_mut().button_padding = vec2(2.0, 0.0);
                    let title = egui::Button::new((mark.color(dim(ui)), title, egui::Atom::grow()))
                        .gap(4.0)
                        .frame(false)
                        .truncate()
                        .min_size(vec2(ui.available_width(), 24.0));
                    if ui.add(title).clicked() && !self.folded.remove(&name) {
                        self.folded.insert(name.clone());
                    }
                });
            });
            for room in rooms {
                go = self.room_row(ui, env, &room, folded).or(go);
                for thread in self.threads_below(&room, folded) {
                    let margin = Margin {
                        left: 20,
                        ..Margin::ZERO
                    };
                    let row = Frame::new().inner_margin(margin);
                    let row = row.show(ui, |ui| self.room_row(ui, env, &thread, false));
                    go = row.inner.or(go);
                }
            }
            ui.add_space(10.0);
        }
        if !self.dms.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                heading(ui, "Direct messages");
            });
        }
        for id in self.dms.clone().iter() {
            let place = Place::Dm(*id);
            if self.quiet.people.contains(id) {
                continue;
            }
            let view = View::Chat(place);
            let presence = self.person(*id).and_then(presence_of);
            let muted = self.is_muted(place);
            let unread = self.unread.get(&place).copied().unwrap_or(0);
            let unread = if muted { 0 } else { unread };
            let space = egui::Atom::default().atom_size(vec2(24.0, 24.0));
            let selected = self.view == view;
            let row = row(ui, space, self.name(*id), selected, unread > 0, unread);
            let at = row.rect.left_center() + vec2(20.0, 0.0);
            let picture = Rect::from_center_size(at, vec2(24.0, 24.0));
            paint_avatar(ui, picture, self.name(*id), self.picture(*id), None);
            dot(ui, picture, presence, ui.visuals().window_fill);
            if row.clicked() {
                go = Some(view);
            }
            row.context_menu(|ui| self.place_menu(ui, env, place));
        }
        if let Some(view) = go {
            self.go(env, view);
        }
    }

    /// A channel, and who is in it. Returns where a click leads.
    fn room_row(&mut self, ui: &mut Ui, env: &Env, room: &Room, folded: bool) -> Option<View> {
        let place = Place::Room(room.id);
        let (glyph, view) = match room.voice {
            true => ("🔊", View::Voice(room.id)),
            false if room.parent.is_some() => ("💬", View::Chat(place)),
            false if room.roles.is_empty() => ("#", View::Chat(place)),
            false => ("🔒", View::Chat(place)),
        };
        let selected = self.view == view;
        let muted = !room.voice && self.is_muted(place);
        let unread = !room.voice && !muted && self.unread.contains_key(&place);
        let here = room.voice && self.voice_room() == Some(room.id);
        if folded && !selected && !unread && !here {
            return None;
        }
        let mentions = self.mentions.get(&place).copied().unwrap_or(0);
        let mark = RichText::new(glyph).color(dim(ui));
        let row = ui
            .scope(|ui| {
                if muted && !self.quiet.all && !selected {
                    ui.set_opacity(0.5);
                }
                row(ui, mark, &room.name, selected, unread, mentions)
            })
            .inner;
        if !room.voice {
            row.context_menu(|ui| self.place_menu(ui, env, place));
        }
        let mut go = row.clicked().then_some(view);
        let there = self.people.iter().filter(|p| p.voice == Some(room.id));
        let there: Vec<_> = there.cloned().collect();
        let right = row.rect.right_center() - vec2(16.0, 0.0);
        if self.may(MANAGE_ROOMS) && ui.rect_contains_pointer(row.rect) && mentions == 0 {
            let gear = Rect::from_center_size(right, vec2(24.0, 24.0));
            let click = ui.interact(gear, row.id.with("gear"), Sense::click());
            let color = match click.hovered() {
                true => ui.visuals().strong_text_color(),
                false => dim(ui),
            };
            let font = FontId::proportional(15.0);
            let center = Align2::CENTER_CENTER;
            ui.painter().text(right, center, "⚙", font, color);
            if click.on_hover_text("Edit channel").clicked() {
                self.changing = Some(room.clone());
                go = None;
            }
        } else if room.limit > 0 {
            let count = format!("{:02}/{:02}", there.len(), room.limit);
            let right = row.rect.right_center() - vec2(8.0, 0.0);
            let font = FontId::proportional(12.0);
            let edge = Align2::RIGHT_CENTER;
            ui.painter().text(right, edge, count, font, dim(ui));
        }
        for p in there {
            let row = ui.horizontal(|ui| {
                ui.add_space(28.0);
                let ring = self.speaking(env, p.id).then(|| live(ui));
                avatar(ui, &p.name, self.picture(p.id), 24.0, ring);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(8.0);
                    status_marks(ui, &p);
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let name = RichText::new(&p.name).color(dim(ui));
                        ui.add(egui::Label::new(name).truncate().selectable(false));
                    });
                });
            });
            let rect = row.response.rect;
            let click = ui.interact(rect, ui.id().with(("voice", p.id)), Sense::click());
            if click.clicked() {
                self.open(Float::Person(p.id), rect.right_top(), Align2::LEFT_TOP);
            }
        }
        go
    }

    fn go(&mut self, env: &Env, view: View) {
        self.show(view);
        match view {
            View::Voice(room) if self.voice_room() != Some(room) => self.join_voice(env, room),
            View::Chat(Place::Dm(peer)) => self.open_dm(peer),
            _ => {}
        }
    }

    /// Finds rooms and people by a part of their name.
    fn go_window(&mut self, ctx: &egui::Context, env: &Env) {
        let Some(mut wanted) = self.going.take() else {
            return;
        };
        let mut go = None;
        let modal = egui::Modal::new("go".into()).show(ctx, |ui| {
            ui.set_width(340.0);
            let edit = egui::TextEdit::singleline(&mut wanted)
                .hint_text("Where would you like to go?")
                .desired_width(f32::INFINITY);
            let edit = ui.add(edit.margin(Margin::symmetric(12, 10)));
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.memory(|m| m.focused().is_none()) {
                edit.request_focus();
            }
            let rooms = self.rooms.iter().map(|r| match r.voice {
                true => ("🔊", &r.name, View::Voice(r.id)),
                false if r.parent.is_some() => ("💬", &r.name, View::Chat(Place::Room(r.id))),
                false => ("#", &r.name, View::Chat(Place::Room(r.id))),
            });
            let people = self.others();
            let people = people.map(|p| ("•", &p.name, View::Chat(Place::Dm(p.id))));
            let part = wanted.trim().to_lowercase();
            let mut found: Vec<_> = rooms
                .chain(people)
                .filter(|(_, n, _)| n.to_lowercase().contains(&part))
                .collect();
            found.sort_by_key(|(_, name, _)| !name.to_lowercase().starts_with(&part));
            for (i, (glyph, name, view)) in found.into_iter().take(8).enumerate() {
                let mark = RichText::new(glyph).color(dim(ui));
                if row(ui, mark, name, i == 0, false, 0).clicked() || i == 0 && enter {
                    go = Some(view);
                }
            }
        });
        if let Some(view) = go {
            self.go(env, view);
        } else if !modal.should_close() {
            self.going = Some(wanted);
        }
    }

    fn mic_buttons(&self, ui: &mut Ui, env: &Env, size: f32) {
        let (muted, deaf) = (env.controls.off(), env.controls.deaf.load(Relaxed));
        let color = deaf.then(|| alert(ui));
        if icon(
            ui,
            "🎧",
            if deaf { "Undeafen" } else { "Deafen" },
            color,
            size,
        )
        .clicked()
        {
            env.controls.deaf.store(!deaf, Relaxed);
        }
        let color = muted.then(|| alert(ui));
        if icon(
            ui,
            if muted { "🔇" } else { "🎤" },
            if muted { "Unmute" } else { "Mute" },
            color,
            size,
        )
        .clicked()
        {
            // Unmuting while deafened turns both back on.
            env.controls.muted.store(!muted, Relaxed);
            env.controls.deaf.store(false, Relaxed);
        }
    }

    /// What can be done with a channel or a conversation from outside.
    fn place_menu(&mut self, ui: &mut Ui, env: &Env, place: Place) {
        ui.set_width(180.0);
        ui.spacing_mut().item_spacing.y = 2.0;
        let on = self.quiet.places.contains(&place);
        if menu_item(ui, if on { "Unmute" } else { "Mute" }, "🔇", None) {
            match on {
                true => self.quiet.places.remove(&place),
                false => self.quiet.places.insert(place),
            };
            ui.close();
        }
        if self.unread.contains_key(&place) && menu_item(ui, "Mark as read", "✔", None) {
            self.unread.remove(&place);
            self.mentions.remove(&place);
            // The server takes the newest one if this is later.
            let id = i64::MAX as u64;
            env.net.send(&ClientMsg::Read { place, id });
            ui.close();
        }
    }

    /// Everybody else who is a member.
    fn others(&self) -> impl Iterator<Item = &Person> {
        let here = |p: &&Person| p.id != self.me && !p.banned && !p.gone;
        self.people.iter().filter(here)
    }

    /// The call on another server, which goes on while this one is on screen.
    fn other_call(&mut self, ui: &mut Ui, server: &str, room: &str) {
        panel(ui, 12).fill(self.dock_fill(ui)).show(ui, |ui| {
            let size = vec2(ui.available_width(), 34.0);
            ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
                if icon(ui, "📞", "Leave voice", None, 30.0).clicked() {
                    self.wants.push(Want::HangUp);
                }
                if icon(ui, "↪", "Go to the call", None, 30.0).clicked() {
                    self.wants.push(Want::SeeCall);
                }
                let title = bold("Voice connected").color(live(ui));
                two_lines(ui, title, &format!("{room} / {server}"), dim(ui));
            });
        });
        ui.add_space(if look(ui).floating { 8.0 } else { 1.0 });
    }

    fn call_dock(&mut self, ui: &mut Ui, env: &Env) {
        let room = self.voice_room();
        panel(ui, 12).fill(self.dock_fill(ui)).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let (title, place) = match room {
                    Some(r) => ("Voice connected", self.room_name_of(r).to_string()),
                    None => ("Joining", String::new()),
                };
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon(ui, "📞", "Leave voice", None, 30.0).clicked() {
                        self.leave_voice(env.net);
                    }
                    let title = bold(title).color(live(ui));
                    two_lines(ui, title, &place, dim(ui));
                });
            });
            let sharer = self
                .people
                .iter()
                .find(|p| p.sharing && p.id != self.me && p.voice == room && room.is_some());
            if let (Some(sharer), Some(room)) = (sharer, room)
                && self.view != View::Voice(room)
            {
                ui.add_space(8.0);
                let label = format!("Watch {}'s screen", sharer.name);
                if ui
                    .add(
                        egui::Button::new(label)
                            .truncate()
                            .min_size(vec2(ui.available_width(), 0.0)),
                    )
                    .clicked()
                {
                    self.show(View::Voice(room));
                }
            }
        });
        ui.add_space(if look(ui).floating { 8.0 } else { 1.0 });
    }

    fn people_list(&mut self, ui: &mut Ui, env: &Env) {
        // Those online are with their first role, the others by how they are.
        let mut groups: Vec<(String, Vec<Person>)> = vec![];
        for b in &self.server.badges {
            groups.push((b.name.clone(), vec![]));
        }
        let standard = groups.len();
        groups.extend(["Online", "Offline", "Banned"].map(|name| (name.to_string(), vec![])));
        for p in self.people.iter().filter(|p| !p.gone || p.banned) {
            let badge = self.badge(p).map(|b| b.id);
            let index = match (p.online, p.banned) {
                (true, _) => {
                    let same = |b: &Badge| Some(b.id) == badge;
                    let found = self.server.badges.iter().position(same);
                    found.unwrap_or(standard)
                }
                (false, false) => standard + 1,
                (false, true) => standard + 2,
            };
            groups[index].1.push(p.clone());
        }
        if !self.may(MODERATE_PEOPLE) {
            groups.pop();
        }
        panel(ui, 12).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| {
                    for (title, people) in groups.iter().filter(|(_, p)| !p.is_empty()) {
                        heading(ui, &format!("{title} — {}", people.len()));
                        for p in people {
                            self.person_row(ui, env, p);
                        }
                        ui.add_space(8.0);
                    }
                });
        });
    }

    fn person_row(&mut self, ui: &mut Ui, env: &Env, p: &Person) {
        let place = p.voice.map(|v| format!("In {}", self.room_name_of(v)));
        let status = Some(p.status.as_str()).filter(|s| !s.is_empty());
        let status = status.or(p.bot.then_some("Bot"));
        let detail = place.as_deref().or(status).unwrap_or_default();
        let (rect, row) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
        row.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &p.name));
        let mut back = ui.visuals().window_fill;
        if row.hovered() || row.has_focus() {
            back = ui.visuals().extreme_bg_color;
            ui.painter().rect_filled(rect, 8, back);
        }
        let inside = UiBuilder::new()
            .max_rect(rect.shrink2(vec2(6.0, 4.0)))
            .layout(Layout::left_to_right(Align::Center));
        let mut ui = ui.new_child(inside);
        if !p.online {
            ui.set_opacity(0.4);
        }
        ui.style_mut().interaction.selectable_labels = false;
        let ring = self.speaking(env, p.id).then(|| live(&ui));
        let picture = avatar(&mut ui, &p.name, self.picture(p.id), 32.0, ring);
        dot(&ui, picture, presence_of(p), back);
        let color = if place.is_some() { live(&ui) } else { dim(&ui) };
        let name = RichText::new(&p.name).color(theme::name_color(&ui, self.color(p)));
        two_lines(&mut ui, name, detail, color);
        if p.role == Role::Owner {
            // Behind the name, as far as it goes.
            let font = TextStyle::Body.resolve(ui.style());
            let width = ui
                .painter()
                .layout_no_wrap(p.name.clone(), font, color)
                .size()
                .x;
            let y = rect.center().y - if detail.is_empty() { 0.0 } else { 8.0 };
            let x = (picture.right() + 8.0 + width + 12.0).min(rect.right() - 8.0);
            let at = Rect::from_center_size(pos2(x, y), vec2(14.0, 14.0));
            paint_crown(&ui, at);
        }
        if row.clicked() {
            self.open(
                Float::Person(p.id),
                rect.left_top() - vec2(12.0, 0.0),
                Align2::RIGHT_TOP,
            );
        }
    }

    fn header(
        &mut self,
        ui: &mut Ui,
        (mark, title): (&str, String),
        topic: &str,
        add: impl FnOnce(&mut Self, &mut Ui),
    ) {
        let header = panel(ui, 8).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.set_min_height(32.0);
                ui.add_space(8.0);
                ui.label(RichText::new(mark).size(20.0).color(dim(ui)));
                ui.label(bold(title).size(16.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    add(self, ui);
                    let label = if self.hide_people {
                        "Show member list"
                    } else {
                        "Hide member list"
                    };
                    if icon(ui, "👥", label, None, 32.0).clicked() {
                        self.hide_people = !self.hide_people;
                    }
                    if topic.is_empty() || ui.available_width() < 60.0 {
                        return;
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(egui::Separator::default().vertical().shrink(4.0));
                        let topic = RichText::new(topic).color(dim(ui));
                        ui.add(egui::Label::new(topic).truncate());
                    });
                });
            });
        });
        if !look(ui).floating {
            let rect = header.response.rect;
            let line = (1.0, ui.visuals().panel_fill);
            ui.painter().hline(rect.x_range(), rect.bottom(), line);
        }
    }

    fn chat_view(&mut self, ui: &mut Ui, env: &Env, place: Place) {
        // An empty entry marks the request as sent; the answer replaces it.
        let history = |search: &str, pinned| {
            env.net.send(&ClientMsg::History {
                place,
                before: None,
                search: search.into(),
                pinned,
            });
        };
        if let Entry::Vacant(entry) = self.chats.entry(place) {
            entry.insert(vec![]);
            history("", false);
        }
        self.mark_read(ui, env, place);
        let (title, topic) = match place {
            Place::Room(id) => {
                let room = self.room(id).cloned().unwrap_or_default();
                let mark = if room.parent.is_some() { "💬" } else { "#" };
                let topic = match room.parent.filter(|_| room.topic.is_empty()) {
                    Some(parent) => format!("Thread in #{}", self.room_name_of(parent)),
                    None => room.topic,
                };
                ((mark, room.name), topic)
            }
            Place::Dm(peer) => {
                let status = self
                    .person(peer)
                    .map_or(String::new(), |p| p.status.clone());
                (("@", self.name(peer).to_string()), status)
            }
        };
        self.header(ui, title, &topic, |s, ui| {
            // Leaves space for the buttons in a small window.
            let width = (ui.available_width() - 110.0).clamp(60.0, 170.0);
            let search = egui::TextEdit::singleline(&mut s.search)
                .hint_text("🔍 Search")
                .desired_width(width)
                .char_limit(100);
            if ui.add(search.margin(Margin::symmetric(10, 7))).changed() {
                s.found.clear();
                s.pins = false;
                if !s.search.trim().is_empty() {
                    history(&s.search, false);
                }
            }
            let (color, label) = match s.pins {
                true => (Some(accent(ui)), "Show all messages"),
                false => (None, "Pinned messages"),
            };
            if icon(ui, "📌", label, color, 32.0).clicked() {
                s.found.clear();
                s.search.clear();
                s.pins = !s.pins;
                if s.pins {
                    history("", true);
                }
            }
        });
        let floating = look(ui).floating;
        let margin = if floating { 0 } else { 16 };
        egui::Panel::bottom("composer")
            .frame(Frame::new().inner_margin(Margin::symmetric(margin, 4)))
            .show_separator_line(false)
            .show(ui, |ui| self.composer(ui, env, place));
        let mut action = None;
        egui::CentralPanel::default()
            .frame(Frame::new().outer_margin(Margin::symmetric(0, if floating { 8 } else { 0 })))
            .show(ui, |ui| {
                panel(ui, if floating { 8 } else { 0 }).show(ui, |ui| {
                    ui.set_min_size(ui.available_size());
                    let searching = self.searching();
                    let area = egui::ScrollArea::vertical()
                        .id_salt((place, searching))
                        .stick_to_bottom(true)
                        .auto_shrink(false);
                    area.show(ui, |ui| self.messages(ui, place, &mut action));
                });
            });
        self.look_for_jump(place, &mut action);
        if let Some(action) = action {
            self.act(ui.ctx(), env, place, action);
        }
    }

    /// Tells the server what the user sees, and remembers where the new messages start.
    fn mark_read(&mut self, ui: &Ui, env: &Env, place: Place) {
        if !ui.input(|i| i.focused) {
            self.away = true;
            return;
        }
        let chats = &self.chats[&place];
        let Some(newest) = chats.last() else {
            return;
        };
        if let Some(unread) = self.unread.remove(&place) {
            if self.away {
                let mut others = chats.iter().rev().filter(|c| c.author != self.me);
                let first = others.nth(unread.saturating_sub(1) as usize);
                self.new_from = first.or(chats.first()).map(|c| c.id);
            }
            self.mentions.remove(&place);
            env.net.send(&ClientMsg::Read {
                place,
                id: newest.id,
            });
        }
        self.away = false;
    }

    fn act(&mut self, ctx: &egui::Context, env: &Env, place: Place, action: Action) {
        match action {
            Action::Reply(id) => {
                self.reply = Some(id);
                self.editing = None;
            }
            Action::Edit(id) => {
                self.reply = None;
                self.attached = None;
                self.editing = Some(id);
                let text = self.find(place, id).map(|c| c.text.clone());
                *self.draft() = text.unwrap_or_default();
            }
            Action::Delete(id) => env.net.send(&ClientMsg::Delete { id }),
            Action::Pin(id) => env.net.send(&ClientMsg::Pin { id }),
            Action::React(id, emoji) => react(env, id, &emoji),
            Action::Vote(id, answer) => env.net.send(&ClientMsg::Vote { id, answer }),
            Action::Jump(id) => {
                self.search.clear();
                self.pins = false;
                self.found.clear();
                self.jump = Some((id, None));
                return;
            }
            Action::Older => {
                let before = self.chats[&place].first().map(|c| c.id);
                if let Some((_, asked)) = &mut self.jump {
                    *asked = before;
                }
                env.net.send(&ClientMsg::History {
                    place,
                    before,
                    search: String::new(),
                    pinned: false,
                });
                return;
            }
            Action::Save(file) => return self.files.save(&file),
            Action::Play(file) => return self.play(env, &file.id),
            Action::Go(view) => self.go(env, view),
            Action::Zoom(file) => {
                self.zoomed = Some(file);
                return;
            }
            Action::Open(what, at, corner) => return self.open(what, at, corner),
        }
        ctx.memory_mut(|m| m.request_focus("draft".into()));
    }

    /// Loads older messages until the one to go to is there.
    fn look_for_jump(&mut self, place: Place, action: &mut Option<Action>) {
        let Some((id, asked)) = self.jump else { return };
        let oldest = self.chats[&place].first().map(|c| c.id);
        if self.chats[&place].iter().any(|c| c.id == id) {
            self.jump = None;
            self.marked = Some((id, Instant::now()));
        } else if self.complete.contains(&place) || oldest.is_some_and(|o| o < id) {
            self.jump = None;
            self.notice("That message is gone");
        } else if oldest.is_some() && oldest != asked && action.is_none() {
            *action = Some(Action::Older);
        }
    }

    /// The view shows `found`.
    fn searching(&self) -> bool {
        self.pins || !self.search.trim().is_empty()
    }

    fn find(&self, place: Place, id: u64) -> Option<&Chat> {
        self.chats
            .get(&place)?
            .iter()
            .chain(&self.found)
            .find(|c| c.id == id)
    }

    fn messages(&self, ui: &mut Ui, place: Place, action: &mut Option<Action>) {
        ui.spacing_mut().item_spacing.y = 0.0;
        let searching = self.searching();
        let chats = if searching {
            &self.found
        } else {
            &self.chats[&place]
        };
        if !searching && !chats.is_empty() && !self.complete.contains(&place) {
            ui.vertical_centered(|ui| {
                if ui.button("Load older messages").clicked() {
                    *action = Some(Action::Older);
                }
            });
        }
        // The newest messages are next to the input, so what is left of the height goes above.
        let used_id = ui.id().with("used");
        let used: f32 = ui.data(|d| d.get_temp(used_id)).unwrap_or(f32::INFINITY);
        ui.add_space((ui.clip_rect().height() - used).max(0.0));
        let top = ui.cursor().top();
        if !searching && self.complete.contains(&place) {
            self.beginning(ui, place);
        }
        let mut last: Option<&Chat> = None;
        let compact = look(ui).compact;
        let names = self.people.iter().map(|p| p.name.as_str());
        let badges = self.server.badges.iter().map(|b| b.name.as_str());
        let codes = self.codes();
        let codes = codes.iter().map(String::as_str);
        let known = text::Known {
            names: names.chain(badges).chain(text::ALL).chain(codes).collect(),
            picture: &|code| self.own_picture(code),
        };
        for chat in chats.iter().filter(|c| c.pinned || !self.pins) {
            // Messages sent close together share one heading.
            let day = local(chat.time).date_naive();
            let new_day = last.is_none_or(|l| local(l.time).date_naive() != day);
            let unseen = !searching && self.new_from == Some(chat.id);
            let follows = chat.reply.is_none()
                && !searching
                && !new_day
                && !unseen
                && last.is_some_and(|l| {
                    l.author == chat.author
                        && !l.joined
                        && !chat.joined
                        && chat.time.saturating_sub(l.time) < 420_000
                });
            last = Some(chat);
            if new_day || unseen {
                let day = match new_day {
                    true => day.format("%B %-d, %Y").to_string(),
                    false => String::new(),
                };
                divider(ui, &day, unseen);
            }
            ui.add_space(match (follows, compact) {
                (true, _) => 0.0,
                (_, true) => 4.0,
                _ => 14.0,
            });
            let background = ui.painter().add(egui::Shape::Noop);
            let row = Frame::new()
                .inner_margin(Margin::symmetric(16, 2))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.push_id(chat.id, |ui| match chat.joined {
                        true => self.joined(ui, chat),
                        false if self.quiet.people.contains(&chat.author) => {
                            ui.horizontal(|ui| {
                                ui.add_space(56.0);
                                let text = "A message from somebody you blocked";
                                ui.label(RichText::new(text).small().color(dim(ui)));
                            });
                        }
                        false => self.message(ui, chat, follows, &known, action),
                    });
                });
            let rect = row.response.rect;
            let hovered = ui.rect_contains_pointer(rect);
            let marked = self.marked.filter(|(id, _)| *id == chat.id);
            let marked = marked.map(|(_, since)| since.elapsed().as_secs_f32());
            if marked.is_some_and(|s| s < 0.5) {
                ui.scroll_to_rect(rect, Some(Align::Center));
                ui.ctx().request_repaint();
            }
            let fill = if marked.is_some_and(|s| s < 2.5) {
                ui.ctx().request_repaint_after(Duration::from_millis(500));
                accent(ui).gamma_multiply(0.25)
            } else if self.mentions_me(&chat.text) {
                let bar = rect.with_max_x(rect.left() + 2.0);
                ui.painter().rect_filled(bar, 0, theme::GOLD);
                theme::GOLD.gamma_multiply(0.1)
            } else if hovered {
                ui.visuals().extreme_bg_color.gamma_multiply(0.5)
            } else {
                Color32::TRANSPARENT
            };
            ui.painter()
                .set(background, egui::Shape::rect_filled(rect, 0, fill));
            if hovered && self.float.is_none() {
                self.toolbar(ui, rect, chat, action);
            }
            if hovered && ui.input(|i| i.pointer.secondary_clicked()) {
                let at = ui.input(|i| i.pointer.interact_pos()).unwrap_or(rect.min);
                *action = Some(Action::Open(Float::Message(chat.id), at, Align2::LEFT_TOP));
            }
        }
        if chats.is_empty() && (searching || !self.complete.contains(&place)) {
            let text = match searching {
                _ if self.pins => "Nothing is pinned here",
                true => "Nothing found",
                false => "Loading",
            };
            ui.vertical_centered(|ui| ui.label(RichText::new(text).color(dim(ui))));
        }
        ui.add_space(16.0);
        if self.sent.is_some_and(|s| s.elapsed().as_secs_f32() < 0.5) {
            ui.scroll_to_cursor(Some(Align::Max));
            ui.ctx().request_repaint();
        }
        let now = ui.cursor().top() - top;
        if (now - used).abs() > 0.5 {
            ui.data_mut(|d| d.insert_temp(used_id, now));
            ui.ctx().request_repaint();
        }
    }

    /// What is above the first message of a conversation.
    fn beginning(&self, ui: &mut Ui, place: Place) {
        let (title, text) = match place {
            Place::Room(id) => {
                let name = self.room_name_of(id);
                let parent = self.room(id).and_then(|r| r.parent.zip(r.starter));
                if let Some((parent, starter)) = parent {
                    let about = self.find(Place::Room(parent), starter);
                    let about = about.filter(|c| !c.text.is_empty());
                    let about = about.map(|c| format!(" {}: {}", self.name(c.author), c.text));
                    let room = self.room_name_of(parent);
                    let about = about.unwrap_or_default();
                    (name.into(), format!("A thread in #{room}.{about}"))
                } else {
                    let text = format!("This is the start of the #{name} channel.");
                    (format!("Welcome to #{name}!"), text)
                }
            }
            Place::Dm(peer) => {
                let name = self.name(peer);
                let text = format!("This is the start of your messages with {name}.");
                (name.into(), text)
            }
        };
        let frame = Frame::new().inner_margin(Margin::symmetric(16, 8));
        frame.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            match place {
                Place::Room(id) => {
                    let (rect, _) = ui.allocate_exact_size(vec2(68.0, 68.0), Sense::hover());
                    let fill = ui.visuals().widgets.active.bg_fill;
                    let center = Align2::CENTER_CENTER;
                    let font = FontId::proportional(42.0);
                    let painter = ui.painter();
                    painter.circle_filled(rect.center(), 34.0, fill);
                    let thread = self.room(id).is_some_and(|r| r.parent.is_some());
                    let mark = if thread { "💬" } else { "#" };
                    painter.text(rect.center(), center, mark, font, ui.visuals().text_color());
                }
                Place::Dm(peer) => {
                    avatar(ui, self.name(peer), self.picture(peer), 68.0, None);
                }
            }
            ui.label(bold(title).size(28.0));
            ui.label(RichText::new(text).color(dim(ui)));
        });
    }

    fn message(
        &self,
        ui: &mut Ui,
        chat: &Chat,
        follows: bool,
        known: &text::Known,
        action: &mut Option<Action>,
    ) {
        const GAP: f32 = 16.0;
        let picture = if look(ui).compact { 22.0 } else { 40.0 };
        if let Some(reply) = &chat.reply {
            let quote = match &reply.original {
                Some((author, text)) if text.is_empty() => {
                    format!("{} sent a file", self.name(*author))
                }
                Some((author, text)) => {
                    format!("{}: {}", self.name(*author), text.replace('\n', " "))
                }
                None => "a deleted message".into(),
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(picture + GAP);
                let quote = RichText::new(quote).small().color(dim(ui));
                let label = egui::Label::new(quote).truncate().sense(Sense::click());
                let label = ui.add(label);
                if chat.reply.as_ref().is_some_and(|r| r.original.is_some())
                    && label
                        .clone()
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                {
                    *action = reply.id.map(Action::Jump);
                }
                let quote = label.rect;
                // From the picture up to the quote.
                let corner = quote.left_center() - vec2(GAP + picture / 2.0, 0.0);
                let line = vec![
                    pos2(corner.x, quote.bottom()),
                    corner,
                    quote.left_center() - vec2(4.0, 0.0),
                ];
                let stroke = egui::Stroke::new(2.0, ui.visuals().widgets.active.bg_fill);
                ui.painter().line(line, stroke);
            });
        }
        let author = self.name(chat.author);
        ui.horizontal_top(|ui| {
            let spacing = std::mem::replace(&mut ui.spacing_mut().item_spacing, vec2(0.0, 0.0));
            let mut opened = None;
            let mut profile = |ui: &mut Ui, rect: Rect, what: &str| {
                let click = ui.interact(rect, ui.id().with(what), Sense::click());
                if click
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    let at = rect.right_top() + vec2(8.0, 0.0);
                    let person = Float::Person(chat.author);
                    opened = Some(Action::Open(person, at, Align2::LEFT_TOP));
                }
            };
            if follows {
                let (rect, _) = ui.allocate_exact_size(vec2(picture, 20.0), Sense::hover());
                let line = rect.with_max_x(ui.max_rect().right());
                if ui.rect_contains_pointer(line) {
                    let time = local(chat.time).format("%H:%M").to_string();
                    let font = FontId::proportional(11.0);
                    let center = Align2::CENTER_CENTER;
                    ui.painter()
                        .text(rect.center(), center, time, font, dim(ui));
                }
            } else {
                let rect = avatar(ui, author, self.picture(chat.author), picture, None);
                profile(ui, rect, "picture");
            }
            ui.add_space(GAP);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = vec2(spacing.x, 2.0);
                if !follows {
                    ui.horizontal(|ui| {
                        let color = self.person(chat.author).map_or(0, |p| self.color(p));
                        let name = bold(author).color(theme::name_color(ui, color));
                        let name = ui.add(egui::Label::new(name).selectable(false));
                        profile(ui, name.rect, "name");
                        if let Some(p) = self.person(chat.author) {
                            bot_tag(ui, p);
                        }
                        ui.label(RichText::new(when(chat.time)).small().color(dim(ui)));
                    });
                }
                if let Some(sticker) = self.sticker(&chat.text) {
                    let sticker = egui::Image::new(&sticker);
                    let sticker = sticker.max_size(vec2(160.0, 160.0)).alt_text(&chat.text);
                    ui.add(sticker).on_hover_text(&chat.text);
                } else if !chat.text.is_empty() {
                    text::show(ui, &chat.text, known);
                }
                if let Some(file) = &chat.file {
                    self.file(ui, file, action);
                }
                if let Some(poll) = &chat.poll {
                    self.poll(ui, chat.id, poll, action);
                }
                let marks = match (chat.pinned, chat.edited) {
                    (true, true) => "📌 pinned (edited)",
                    (true, false) => "📌 pinned",
                    (false, true) => "(edited)",
                    (false, false) => "",
                };
                if !marks.is_empty() {
                    ui.label(RichText::new(marks).small().color(dim(ui)));
                }
                self.reactions(ui, chat, action);
                if let Some(thread) = self.thread_of(chat.id) {
                    let name = format!("💬 {}", thread.name);
                    let name = RichText::new(name).color(accent(ui));
                    let button = egui::Button::new(name).truncate();
                    if ui.add(button).on_hover_text("Open the thread").clicked() {
                        let place = Place::Room(thread.id);
                        *action = Some(Action::Go(View::Chat(place)));
                    }
                }
            });
            if opened.is_some() {
                *action = opened;
            }
        });
    }

    fn file(&self, ui: &mut Ui, file: &FileInfo, action: &mut Option<Action>) {
        if is_image(&file.name) {
            // Reserve the space while loading, so messages do not jump around.
            let area = vec2(ui.available_width().min(360.0), 240.0);
            match self.files.preview(&file.id) {
                Preview::Ready(texture) => {
                    let image = egui::Image::new(&texture)
                        .max_size(area)
                        .corner_radius(10)
                        .alt_text(&file.name);
                    if ui
                        .add(image.sense(Sense::click()))
                        .on_hover_text(&file.name)
                        .clicked()
                    {
                        *action = Some(Action::Zoom(file.clone()));
                    }
                    return;
                }
                Preview::Loading => {
                    ui.allocate_ui(area, |ui| ui.centered_and_justified(|ui| ui.spinner()));
                    return;
                }
                Preview::Failed => {}
            }
        }
        if clip::is_sound(&file.name) {
            return self.sound(ui, file, action);
        }
        let label = format!("📄 {}  {}", file.name, size(file.size));
        if ui
            .add(egui::Button::new(label).truncate())
            .on_hover_text("Save this file")
            .clicked()
        {
            *action = Some(Action::Save(file.clone()));
        }
    }

    fn joined(&self, ui: &mut Ui, chat: &Chat) {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(12.0);
            ui.label(RichText::new("➡").color(live(ui)));
            ui.add_space(8.0);
            ui.label(bold(self.name(chat.author)));
            ui.label(RichText::new("joined the server.").color(dim(ui)));
            ui.label(RichText::new(when(chat.time)).small().color(dim(ui)));
        });
    }

    fn reactions(&self, ui: &mut Ui, chat: &Chat, action: &mut Option<Action>) {
        let known = REACTIONS.iter().zip(&chat.reactions);
        let known = known.map(|(emoji, who)| (*emoji, who));
        let others = chat.others.iter().map(|(emoji, who)| (emoji.as_str(), who));
        let all: Vec<_> = known.chain(others).filter(|(_, w)| !w.is_empty()).collect();
        if all.is_empty() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().button_padding = vec2(8.0, 3.0);
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            for (emoji, who) in all {
                let count = RichText::new(who.len().to_string()).small().strong();
                let button = match (emoji::whole(emoji), self.own_picture(emoji)) {
                    (Some(i), _) => egui::Button::new((emoji::image(ui, i, 18.0), count)),
                    (_, Some(own)) => {
                        let own = egui::Image::from_texture(&own);
                        let own = own.fit_to_exact_size(vec2(18.0, 18.0));
                        egui::Button::new((own, count))
                    }
                    _ => egui::Button::new((emoji, count)),
                };
                let mine = who.contains(&self.me);
                let mut button = button.corner_radius(8).selected(mine);
                if mine {
                    button = button.stroke((1.0, accent(ui)));
                }
                let names: Vec<_> = who.iter().map(|w| self.name(*w)).collect();
                if ui.add(button).on_hover_text(names.join(", ")).clicked() {
                    *action = Some(Action::React(chat.id, emoji.into()));
                }
            }
            let more = icon(ui, "☺", "Add reaction", Some(dim(ui)), 26.0);
            if more.clicked() {
                let picker = Float::Emoji(Some(chat.id));
                let at = more.rect.right_top();
                *action = Some(Action::Open(picker, at, Align2::LEFT_CENTER));
            }
        });
    }

    fn toolbar(&self, ui: &mut Ui, row: Rect, chat: &Chat, action: &mut Option<Action>) {
        // From what was found, it can only be gone to.
        if self.searching() {
            let at = Rect::from_min_size(row.right_top() - vec2(88.0, -4.0), vec2(72.0, 28.0));
            if ui.put(at, egui::Button::new("Jump")).clicked() {
                *action = Some(Action::Jump(chat.id));
            }
            return;
        }
        const BUTTONS: f32 = 6.0;
        let width = BUTTONS * 30.0 + 4.0;
        // Over the edge above, as far as the pointer still counts as being on this message.
        let top = row.top() + (row.height() - 32.0).min(0.0) / 2.0;
        let rect = Rect::from_min_size(pos2(row.right() - width - 16.0, top), vec2(width, 32.0));
        let (fill, border) = (ui.visuals().window_fill, ui.visuals().window_stroke);
        let inside = egui::StrokeKind::Inside;
        ui.painter().rect(rect, 8, fill, border, inside);
        let layout = Layout::left_to_right(Align::Center);
        let mut ui = ui.new_child(UiBuilder::new().max_rect(rect.shrink(2.0)).layout(layout));
        ui.spacing_mut().item_spacing.x = 2.0;
        for emoji in &REACTIONS[..3] {
            let index = emoji::whole(emoji).unwrap_or_default();
            if emoji::button(&mut ui, index, 28.0, "React").clicked() {
                *action = Some(Action::React(chat.id, emoji.to_string()));
            }
        }
        let at = rect.left_top() - vec2(8.0, 0.0);
        if icon(&mut ui, "☺", "Add reaction", None, 28.0).clicked() {
            let picker = Float::Emoji(Some(chat.id));
            *action = Some(Action::Open(picker, at, Align2::RIGHT_CENTER));
        }
        if self.may_edit(chat) {
            if icon(&mut ui, "✏", "Edit", None, 28.0).clicked() {
                *action = Some(Action::Edit(chat.id));
            }
        } else if icon(&mut ui, "↩", "Reply", None, 28.0).clicked() {
            *action = Some(Action::Reply(chat.id));
        }
        if icon(&mut ui, "…", "More", None, 28.0).clicked() {
            *action = Some(Action::Open(Float::Message(chat.id), at, Align2::RIGHT_TOP));
        }
    }

    fn composer(&mut self, ui: &mut Ui, env: &Env, place: Place) {
        if let Some(path) =
            ui.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()))
        {
            self.attach(path);
        }
        let mut doing = vec![];
        if self.editing.is_some() {
            doing.push("Editing your message".to_string());
        }
        if let Some(chat) = self.reply.and_then(|id| self.find(place, id)) {
            doing.push(format!("Replying to {}", self.name(chat.author)));
        }
        if let Some(path) = &self.attached {
            doing.push(format!(
                "With {}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
        if !doing.is_empty() {
            let cancel = ui.horizontal(|ui| {
                ui.add(
                    egui::Label::new(RichText::new(doing.join(", ")).small().color(accent(ui)))
                        .truncate(),
                );
                ui.small_button("Cancel").clicked()
            });
            let escape = self.float.is_none() && ui.input(|i| i.key_pressed(egui::Key::Escape));
            if cancel.inner || escape {
                self.reply = None;
                self.attached = None;
                if self.editing.take().is_some() {
                    self.draft().clear();
                }
            }
        }
        if self.recording(ui, place) {
            return;
        }
        let suggesting = self.suggest(ui, place);
        let hint = match place {
            Place::Room(id) if self.room(id).is_some_and(|r| r.parent.is_some()) => {
                format!("Message {}", self.room_name_of(id))
            }
            Place::Room(id) => format!("Message #{}", self.room_name_of(id)),
            Place::Dm(peer) => format!("Message @{}", self.name(peer)),
        };
        let bar = card(ui, 6).fill(ui.visuals().extreme_bg_color);
        bar.corner_radius(8).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                let editing = self.editing.is_some();
                let more = ui.add_enabled_ui(!editing, |ui| {
                    // The top alignment would move the picture inside the button too.
                    ui.horizontal(|ui| icon(ui, "+", "Files, voice messages and polls", None, 32.0))
                        .inner
                });
                Popup::menu(&more.inner).width(210.0).show(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if menu_item(ui, "Upload a file", "📄", None) {
                        self.files.pick();
                    }
                    if menu_item(ui, "Voice message", "🎤", None) {
                        match Recorder::start(&env.settings.mic, env.controls) {
                            Ok(recorder) => self.recorder = Some(recorder),
                            Err(e) => self.notice(format!("The microphone does not open: {e}")),
                        }
                    }
                    if menu_item(ui, "Create a poll", "📊", None) {
                        self.asking = Some(Asking::default());
                    }
                });
                // Leaves space for the button behind it.
                let width = ui.available_width() - 40.0;
                let draft = self.drafts.entry(place).or_default();
                let new_line =
                    egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter);
                let edit = egui::TextEdit::multiline(draft)
                    .id("draft".into())
                    .hint_text(hint)
                    .char_limit(MAX_TEXT)
                    .desired_rows(1)
                    .return_key(new_line)
                    // Otherwise Tab would also go to the next button.
                    .lock_focus(suggesting)
                    .frame(Frame::new().inner_margin(Margin::symmetric(4, 6)))
                    .desired_width(width);
                let area = egui::ScrollArea::vertical().max_height(170.0);
                let edit = area.max_width(width).show(ui, |ui| ui.add(edit)).inner;
                let smile =
                    ui.horizontal(|ui| icon(ui, "☺", "Emoji, GIFs and stickers", None, 32.0));
                if smile.inner.clicked() {
                    let at = smile.inner.rect.right_top() - vec2(0.0, 12.0);
                    self.open(Float::Emoji(None), at, Align2::RIGHT_BOTTOM);
                }
                if edit.changed()
                    && !editing
                    && self
                        .typing_sent
                        .is_none_or(|t| t.elapsed() > Duration::from_secs(2))
                {
                    self.typing_sent = Some(Instant::now());
                    env.net.send(&ClientMsg::Typing { place });
                }
                let enter =
                    |i: &egui::InputState| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift;
                if edit.has_focus() && ui.input(enter) {
                    self.submit(env, place);
                }
                let up = |i: &egui::InputState| i.key_pressed(egui::Key::ArrowUp);
                if edit.has_focus() && !editing && self.draft().is_empty() && ui.input(up) {
                    self.edit_last(place);
                    self.cursor_to_end(ui.ctx());
                }
            })
        });
        let typing = |p: &&Person| self.typing.get(&p.id).is_some_and(|(at, _)| *at == place);
        let names: Vec<_> = self
            .people
            .iter()
            .filter(typing)
            .map(|p| p.name.as_str())
            .collect();
        let text = match names[..] {
            [] => String::new(),
            [name] => format!("{name} is typing…"),
            _ => format!("{} are typing…", names.join(", ")),
        };
        ui.add(egui::Label::new(RichText::new(text).small().color(dim(ui))).truncate());
    }

    /// Offers names after an @ and emoji after a colon, and tells if there are any. Tab takes the first.
    // shortcut: only at the end of the text, look at the cursor if people mention in the middle.
    fn suggest(&mut self, ui: &mut Ui, place: Place) -> bool {
        let draft = self.drafts.get(&place).map_or("", |d| d);
        // The picture of an emoji, what is shown, and what is written.
        let mut found: Vec<(Option<egui::Image>, String, String)> = vec![];
        let start = if let Some((start, part)) = text::typing_mention(draft) {
            let part = part.to_lowercase();
            let badges = self.server.badges.iter().map(|b| b.name.as_str());
            let names = self.others().map(|p| p.name.as_str()).chain(badges);
            let names = names.chain(text::ALL);
            let fits = |name: &&str| {
                let name = name.to_lowercase();
                name.starts_with(&part) && name != part
            };
            let shown = |name: &str| (None, name.to_string(), format!("{name} "));
            found.extend(names.filter(fits).take(8).map(shown));
            start
        } else if let Some((start, part)) = text::typing_emoji(draft) {
            let wanted = part.to_lowercase();
            for code in self.codes().into_iter().filter(|c| c.contains(&wanted)) {
                let picture = self.own_picture(&code);
                let picture = picture.map(|p| egui::Image::from_texture(&p));
                let picture = picture.map(|p| p.fit_to_exact_size(vec2(20.0, 20.0)));
                found.push((picture, code.clone(), format!("{code} ")));
            }
            for i in emoji::search(part) {
                let emoji = &emoji::ALL[i];
                let name = format!(":{}:", emoji.name());
                let picture = emoji::image(ui, i, 20.0);
                found.push((Some(picture), name, format!("{} ", emoji.text)));
            }
            found.truncate(8);
            start
        } else {
            return false;
        };
        if found.is_empty() {
            return false;
        }
        let focused = ui.memory(|m| m.has_focus("draft".into()));
        let none = egui::Modifiers::NONE;
        let tab = focused && ui.input_mut(|i| i.consume_key(none, egui::Key::Tab));
        let mut chosen = tab.then(|| found[0].2.clone());
        card(ui, 8).corner_radius(8).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            heading(ui, "Tab takes the first");
            for (n, (emoji, name, written)) in found.into_iter().enumerate() {
                let mark = match emoji {
                    Some(picture) => egui::Atom::from(picture),
                    None => egui::Atom::from(RichText::new("@").color(dim(ui))),
                };
                if row(ui, mark, &name, n == 0, false, 0).clicked() {
                    chosen = Some(written);
                }
            }
        });
        let Some(written) = chosen else {
            return true;
        };
        let draft = self.drafts.entry(place).or_default();
        draft.truncate(start);
        draft.push_str(&written);
        self.cursor_to_end(ui.ctx());
        true
    }

    /// Goes on writing after what was put into the draft.
    fn cursor_to_end(&mut self, ctx: &egui::Context) {
        let end = egui::text::CCursor::new(self.draft().chars().count());
        let mut state = egui::TextEdit::load_state(ctx, "draft".into()).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(end)));
        state.store(ctx, "draft".into());
        ctx.memory_mut(|m| m.request_focus("draft".into()));
    }

    /// Changes the newest message of the user.
    fn edit_last(&mut self, place: Place) {
        let last = self.chats[&place].iter().rev().find(|c| self.may_edit(c));
        if let Some((id, text)) = last.map(|c| (c.id, c.text.clone())) {
            self.editing = Some(id);
            (self.reply, self.attached) = (None, None);
            *self.draft() = text;
        }
    }

    fn submit(&mut self, env: &Env, place: Place) {
        let text = std::mem::take(self.draft());
        let text = match text.split_once(' ') {
            Some(("/me", rest)) => format!("*{}*", rest.trim()),
            Some(("/spoiler", rest)) => format!("||{}||", rest.trim()),
            Some(("/nick", name)) => {
                // Only here. The settings change it everywhere.
                let name = name.trim().into();
                return env.net.send(&ClientMsg::Rename { name });
            }
            _ => emoji::replace_names(&text),
        };
        self.typing_sent = None;
        self.new_from = None;
        self.sent = self.editing.is_none().then(Instant::now);
        if let Some(path) = self.attached.take() {
            self.files.send(path, place, text, self.reply.take());
        } else if text.trim().is_empty() {
        } else if let Some(id) = self.editing.take() {
            env.net.send(&ClientMsg::Edit { id, text });
        } else {
            env.net.send(&ClientMsg::Chat {
                place,
                text,
                reply: self.reply.take(),
                file: None,
            });
        }
    }

    fn voice_view(&mut self, ui: &mut Ui, env: &Env, room: u32) {
        let title = ("🔊", self.room_name_of(room).to_string());
        let speed = self.share.as_mut().map(|s| s.speed().to_string());
        self.header(ui, title, "", |_, ui| {
            if let Some(speed) = speed {
                ui.label(RichText::new(format!("You share {speed}")).color(live(ui)));
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            }
        });
        let here = self.voice_room() == Some(room);
        egui::Panel::bottom("call controls")
            .frame(panel(ui, 12))
            .show_separator_line(false)
            .show(ui, |ui| {
                // A centered row needs its width up front.
                let width = if here { 6.0 * 44.0 + 5.0 * 10.0 } else { 130.0 };
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() - width) / 2.0);
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if !here {
                        if ui
                            .add(primary(ui, "Join voice").min_size(vec2(130.0, 44.0)))
                            .clicked()
                        {
                            self.join_voice(env, room);
                        }
                        return;
                    }
                    self.mic_buttons(ui, env, 44.0);
                    let sharing = self.share.is_some();
                    let color = sharing.then(|| live(ui));
                    if icon(
                        ui,
                        "🖥",
                        if sharing {
                            "Stop sharing"
                        } else {
                            "Share screen"
                        },
                        color,
                        44.0,
                    )
                    .clicked()
                    {
                        if sharing {
                            self.stop_share(env.net)
                        } else {
                            self.pick_screen(env)
                        }
                    }
                    let filming = self.camera.is_some();
                    let (color, label) = match filming {
                        true => (Some(live(ui)), "Turn off camera"),
                        false => (None, "Turn on camera"),
                    };
                    if icon(ui, "📷", label, color, 44.0).clicked() {
                        match filming {
                            true => self.stop_camera(env.net),
                            false => self.find_cameras(env, ui.ctx()),
                        }
                    }
                    self.soundboard(ui, env);
                    let widgets = &mut ui.visuals_mut().widgets;
                    for state in [&mut widgets.inactive, &mut widgets.hovered] {
                        state.weak_bg_fill = RED;
                    }
                    let white = Some(Color32::WHITE);
                    if icon(ui, "📞", "Leave voice", white, 44.0).clicked() {
                        self.leave_voice(env.net);
                    }
                });
            });
        let frame = Frame::new().outer_margin(Margin::symmetric(0, 8));
        egui::CentralPanel::default()
            .frame(frame)
            .show(ui, |ui| self.tiles(ui, env, room));
    }

    fn tiles(&mut self, ui: &mut Ui, env: &Env, room: u32) {
        // Each person, and what to show if there is a picture of it: the camera, the screen, or one after the other.
        let mut shown: Vec<(&Person, u32)> = vec![];
        for p in self.people.iter().filter(|p| p.voice == Some(room)) {
            if p.camera || !p.sharing {
                shown.push((p, camera_of(p.id)));
            }
            if p.sharing {
                shown.push((p, p.id));
            }
        }
        if shown.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("Nobody is here yet").color(dim(ui)))
            });
            return;
        }
        if let Some(one) = shown.iter().find(|(_, key)| Some(*key) == self.enlarged) {
            shown = vec![*one];
        }
        let (mut clicked, mut full) = (None, None);
        let mut wants = vec![];
        for (rect, (p, key)) in grid(ui.available_rect_before_wrap(), shown.len())
            .into_iter()
            .zip(shown)
        {
            let tile = ui.interact(rect, ui.id().with(key), Sense::click());
            let focused = tile.has_focus();
            tile.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &p.name));
            if tile.double_clicked() && self.screens.contains_key(&key) {
                full = Some(key);
            } else if tile.clicked() {
                clicked = Some(key);
            }
            if self.screens.contains_key(&key) {
                tile.clone()
                    .on_hover_text("Click to enlarge, double-click for full screen");
            }
            let speaking = self.speaking(env, p.id);
            ui.painter().rect_filled(rect, 8, ui.visuals().window_fill);
            if let Some(screen) = self.screens.get(&key) {
                let inside = rect.shrink(6.0);
                let size = screen.size_vec2();
                let size = size * (inside.width() / size.x).min(inside.height() / size.y);
                egui::Image::new(screen)
                    .corner_radius(10)
                    .paint_at(ui, Rect::from_center_size(rect.center(), size));
            } else {
                let size = (rect.height() * 0.4).min(rect.width() * 0.4).min(110.0);
                let place = Rect::from_center_size(rect.center(), vec2(size, size));
                paint_avatar(ui, place, &p.name, self.picture(p.id), None);
            }
            if speaking || focused {
                let color = if speaking { live(ui) } else { accent(ui) };
                ui.painter()
                    .rect_stroke(rect, 8, (2.5, color), egui::StrokeKind::Inside);
            }
            let mark = if p.deaf {
                " 🎧"
            } else if p.muted {
                " 🔇"
            } else {
                ""
            };
            let screen = if key == p.id { "🖥 " } else { "" };
            let name = format!("{screen}{}{mark}", p.name);
            let text =
                ui.painter()
                    .layout_no_wrap(name, FontId::proportional(14.0), Color32::WHITE);
            let label = Align2::LEFT_BOTTOM.anchor_size(
                rect.left_bottom() + vec2(12.0, -12.0),
                text.size() + vec2(16.0, 8.0),
            );
            ui.painter()
                .rect_filled(label, 8, Color32::from_black_alpha(170));
            ui.painter()
                .galley(label.min + vec2(8.0, 4.0), text, Color32::WHITE);
            if p.id != self.me {
                let place = Align2::RIGHT_BOTTOM
                    .anchor_size(rect.right_bottom() - vec2(12.0, 12.0), vec2(34.0, 34.0));
                let button = ui
                    .scope_builder(UiBuilder::new().max_rect(place).id_salt(key), |ui| {
                        icon(ui, "🔊", &format!("Volume of {}", p.name), None, 34.0)
                    })
                    .inner;
                for opened in [Popup::menu(&button), Popup::context_menu(&tile)] {
                    opened
                        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                        .width(240.0)
                        .show(|ui| wants.extend(volumes(ui, env, p)));
                }
            }
        }
        self.wants.extend(wants);
        if full.is_some() {
            self.enlarged = full;
            self.set_full(ui.ctx(), true);
        } else if clicked.is_some() {
            self.enlarged = if self.enlarged == clicked {
                None
            } else {
                clicked
            };
        }
    }

    fn picker_window(&mut self, ctx: &egui::Context, env: &Env) {
        if self.picker.is_empty() {
            return;
        }
        let modal = egui::Modal::new("picker".into()).show(ctx, |ui| {
            ui.set_width(430.0);
            ui.label(bold("Share your screen").size(20.0));
            for (i, screen) in self.picker.iter().enumerate() {
                ui.selectable_value(&mut self.picked, i, &screen.label);
            }
            ui.add_space(4.0);
            quality(ui, &mut self.quality, self.picker[self.picked].size);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let share = ui.add(primary(ui, "Start sharing")).clicked();
                (share, ui.button("Cancel").clicked())
            })
            .inner
        });
        let (share, cancel) = modal.inner;
        if share {
            self.wants.push(Want::Quality(self.quality));
            self.start_share(env.net, ctx, self.picker[self.picked].id, self.quality);
        } else if cancel || modal.should_close() {
            self.picker.clear();
        }
    }

    /// The enlarged screen on the whole monitor, until a click or Esc.
    fn full_screen(&mut self, ctx: &egui::Context) {
        if !self.full {
            return;
        }
        let screen = self.enlarged.and_then(|id| self.screens.get(&id));
        let leave = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let area = egui::Area::new("full screen".into()).order(egui::Order::Foreground);
        let clicked = area
            .fixed_pos(egui::Pos2::ZERO)
            .show(ctx, |ui| {
                let all = ctx.content_rect();
                ui.painter().rect_filled(all, 0, Color32::BLACK);
                if let Some(screen) = screen {
                    let size = screen.size_vec2();
                    let size = size * (all.width() / size.x).min(all.height() / size.y);
                    egui::Image::new(screen)
                        .paint_at(ui, Rect::from_center_size(all.center(), size));
                }
                ui.allocate_rect(all, Sense::click()).clicked()
            })
            .inner;
        if leave || clicked || screen.is_none() {
            self.set_full(ctx, false);
        }
    }

    fn set_full(&mut self, ctx: &egui::Context, full: bool) {
        self.full = full;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(full));
    }

    fn ask_window(&mut self, ctx: &egui::Context, env: &Env) {
        let Some(ask) = self.ask else { return };
        let (question, detail, yes, msg) = match ask {
            Ask::DeleteRoom(id) => (
                format!("Delete {}?", self.room_name_of(id)),
                "Everything in it is deleted for everyone. This cannot be undone.",
                "Delete channel",
                ClientMsg::DeleteRoom { id },
            ),
            Ask::Ban(id) => (
                format!("Ban {}?", self.name(id)),
                "They are disconnected and cannot log in until the ban is lifted. Their messages stay. If they still have the invite link, also make a new one, or they can come back under another name.",
                "Ban",
                ClientMsg::Ban { id, banned: true },
            ),
            Ask::Kick(id) => (
                format!("Kick {}?", self.name(id)),
                "They leave the server and lose their roles, but can join again with the invite link. Their messages stay.",
                "Kick",
                ClientMsg::Kick { id },
            ),
            Ask::NewOwner(id) => (
                format!("Make {} the owner?", self.name(id)),
                "They get full control of this server, and you become a moderator. Only they can undo this.",
                "Give them the server",
                ClientMsg::SetRole {
                    id,
                    role: Role::Owner,
                },
            ),
            Ask::Leave => (
                format!("Leave {}?", self.server.name),
                "Your messages stay. To come back you need an invite link.",
                "Leave server",
                ClientMsg::Leave,
            ),
        };
        let modal = egui::Modal::new("ask".into()).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(bold(question).size(18.0));
            ui.label(detail);
            ui.horizontal(|ui| {
                if ui.button(bold(yes).color(alert(ui))).clicked() {
                    match msg {
                        ClientMsg::Leave => self.wants.push(Want::Leave),
                        msg => env.net.send(&msg),
                    }
                    self.ask = None;
                }
                if ui.button("Cancel").clicked() {
                    self.ask = None;
                }
            });
        });
        if modal.should_close() {
            self.ask = None;
        }
    }

    fn zoom_window(&mut self, ctx: &egui::Context) {
        let Some(file) = self.zoomed.clone() else {
            return;
        };
        let Preview::Ready(texture) = self.files.preview(&file.id) else {
            return;
        };
        let modal = egui::Modal::new("zoom".into()).show(ctx, |ui| {
            let screen = ctx.content_rect().size();
            ui.add(
                egui::Image::new(&texture)
                    .max_size(screen * 0.8 - vec2(0.0, 40.0))
                    .corner_radius(8)
                    .alt_text(&file.name),
            );
            ui.horizontal(|ui| {
                ui.label(format!("{}  {}", file.name, size(file.size)));
                if ui.button("Save").clicked() {
                    self.files.save(&file);
                }
                ui.button("Close").clicked()
            })
            .inner
        });
        if modal.inner || modal.should_close() {
            self.zoomed = None;
        }
    }

    /// Drawn last, above every window.
    pub fn toast(&mut self, ctx: &egui::Context) {
        self.toast
            .take_if(|(_, since)| since.elapsed() > Duration::from_secs(6));
        let Some((text, _)) = &self.toast else { return };
        ctx.request_repaint_after(Duration::from_secs(1));
        let area = egui::Area::new("toast".into())
            .order(egui::Order::Tooltip)
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -90.0));
        area.interactable(false).show(ctx, |ui| {
            card(ui, 14)
                .stroke((1.0, accent(ui)))
                .show(ui, |ui| ui.label(text));
        });
    }
}

/// One line of the sidebar. `badge` is a number that needs attention.
fn row<'a>(
    ui: &mut Ui,
    mark: impl Into<egui::Atom<'a>>,
    name: &str,
    selected: bool,
    unread: bool,
    badge: u32,
) -> egui::Response {
    let label = match (selected, unread) {
        (_, true) => bold(name),
        (true, _) => RichText::new(name).strong(),
        _ => RichText::new(name).color(dim(ui)),
    };
    // Otherwise the mark would be cut off, as the first text.
    let label = label.atom_shrink(true);
    let count = (badge > 0).then(|| {
        let font = FontId::proportional(12.0);
        ui.painter()
            .layout_no_wrap(badge.to_string(), font, Color32::WHITE)
    });
    let badge = count
        .as_ref()
        .map_or(0.0, |c| (c.size().x + 10.0).max(18.0));
    let space = egui::Atom::default().atom_size(vec2(badge, 0.0));
    let button = egui::Button::new((mark.into(), label, egui::Atom::grow(), space))
        .fill(match selected {
            true => ui.visuals().widgets.hovered.bg_fill,
            false => ui.visuals().widgets.inactive.bg_fill,
        })
        .corner_radius(8)
        .gap(8.0)
        .truncate()
        .frame_when_inactive(selected)
        .min_size(vec2(ui.available_width(), 32.0));
    let padding = std::mem::replace(&mut ui.spacing_mut().button_padding.x, 8.0);
    let row = ui.add(button);
    ui.spacing_mut().button_padding.x = padding;
    if unread {
        // Half of it is outside the panel.
        let at = row.rect.left_center() - vec2(8.0, 0.0);
        let color = ui.visuals().strong_text_color();
        ui.painter()
            .rect_filled(Rect::from_center_size(at, vec2(8.0, 8.0)), 4, color);
    }
    if let Some(count) = count {
        let at = row.rect.right_center() - vec2(8.0 + badge / 2.0, 0.0);
        let pill = Rect::from_center_size(at, vec2(badge, 18.0));
        ui.painter().rect_filled(pill, 9, RED);
        let text = Align2::CENTER_CENTER.anchor_size(at, count.size());
        ui.painter().galley(text.min, count, Color32::WHITE);
    }
    row
}

/// A name and a smaller line below it, if there is one. Both are cut off where the space ends.
fn two_lines(ui: &mut Ui, name: RichText, detail: &str, color: Color32) {
    let mut height = ui.text_style_height(&TextStyle::Body);
    if !detail.is_empty() {
        height += ui.text_style_height(&TextStyle::Small);
    }
    let size = vec2(ui.available_width(), height);
    ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add(egui::Label::new(name).truncate());
        if !detail.is_empty() {
            let detail = RichText::new(detail).small().color(color);
            ui.add(egui::Label::new(detail).truncate());
        }
    });
}

/// Sliders for how loud somebody is for this user.
fn volumes(ui: &mut Ui, env: &Env, p: &Person) -> Vec<Want> {
    let mut wants = vec![];
    for screen in [false, true] {
        if screen && !p.sharing {
            continue;
        }
        let what = if screen { "screen" } else { "voice" };
        let text = format!("Volume of {}'s {what}, only for you", p.name);
        let label = ui.label(RichText::new(text).small().color(dim(ui)));
        let mut volume = env.net.mixer.volume((p.id, screen));
        let slider = ui.add(percent(&mut volume, 4.0));
        if slider.labelled_by(label.id).changed() {
            wants.push(Want::Volume((p.id, screen), volume));
        }
    }
    wants
}

fn status_marks(ui: &mut Ui, p: &Person) {
    for (on, glyph, hint) in [(p.deaf, "🎧", "Deafened"), (p.muted, "🔇", "Muted")] {
        if on {
            ui.label(RichText::new(glyph).small().color(alert(ui)))
                .on_hover_text(hint);
        }
    }
    if p.camera {
        ui.label(RichText::new("📷").small().color(dim(ui)))
            .on_hover_text("With a camera");
    }
    if p.sharing {
        let live = bold(" LIVE ").size(10.0).color(Color32::WHITE);
        ui.label(live.background_color(RED))
            .on_hover_text("Sharing a screen");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_fill_the_area_without_overlap() {
        let area = Rect::from_min_size(pos2(10.0, 20.0), vec2(600.0, 400.0));
        for n in 1..12 {
            let cells = grid(area, n);
            assert_eq!(cells.len(), n);
            for (i, a) in cells.iter().enumerate() {
                assert!(area.contains_rect(*a));
                assert!(cells[i + 1..].iter().all(|b| !a.intersects(*b)));
            }
        }
    }
}
