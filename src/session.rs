//! Everything on screen while connected.
use crate::{
    audio::{self, Controls, SPEAKING},
    files::{Files, Preview, is_image, size},
    net::Net,
    screen::{Quality, Share},
    settings::{Settings, percent, quality},
    text,
    theme::{
        accent, alert, avatar, card, dim, heading, icon, live, look, paint_avatar, panel, primary,
    },
};
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Frame, Layout, Margin, Popup, PopupCloseBehavior, Rect,
    RichText, Sense, Ui, UiBuilder, pos2, vec2,
};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    path::PathBuf,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use voicespeak::*;

/// What the session borrows from the app for a frame.
pub struct Env<'a> {
    pub net: &'a Net,
    pub settings: &'a Settings,
    pub controls: &'a Arc<Controls>,
    /// This app hosts the server.
    pub mine: bool,
}

/// What the session cannot do itself.
pub enum Want {
    Settings,
    Invite,
    StopHosting,
    LogOut,
    /// Play this louder or quieter, and remember it.
    Volume(audio::Source, f32),
    /// Remember this screen quality.
    Quality(Quality),
    Chime(&'static [f32]),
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
    React(u64, usize),
    Older,
    Save(FileInfo),
    Zoom(FileInfo),
}

/// Something that cannot be undone, waiting for a yes.
#[derive(Clone, Copy)]
enum Ask {
    DeleteRoom(u32),
    Ban(u32),
}

pub struct Session {
    pub me: u32,
    pub wants: Vec<Want>,
    pub server: Server,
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
    /// Name being typed for a new or renamed room.
    room_name: String,
    ask: Option<Ask>,
    zoomed: Option<FileInfo>,
    /// Microphone and speakers, open during a call.
    call: Option<[audio::Running; 2]>,
    call_opened: Instant,
    share: Option<Share>,
    /// Screens to choose from while the share window is open, and the choices made there.
    picker: Vec<Screen>,
    picked: usize,
    quality: Quality,
    /// The enlarged screen covers the monitor.
    full: bool,
    /// Name being typed for the server.
    server_name: String,
    screens: HashMap<u32, egui::TextureHandle>,
    enlarged: Option<u32>,
}

// Relative time, because std cannot tell the local time zone.
fn ago(time: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    match now.saturating_sub(time) / 60_000 {
        0 => "now".into(),
        m @ 1..60 => format!("{m} min ago"),
        m @ 60..1440 => format!("{} h ago", m / 60),
        m => format!("{} d ago", m / 1440),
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
    View::Chat(Place::Room(
        rooms.iter().find(|r| !r.voice).map_or(0, |r| r.id),
    ))
}

impl Session {
    pub fn new(
        me: u32,
        server: Server,
        files: Files,
        rooms: Vec<Room>,
        dms: Vec<u32>,
        unread: Vec<(Place, u32)>,
    ) -> Self {
        Self {
            me,
            wants: vec![],
            server,
            toast: None,
            files,
            view: first_room(&rooms),
            rooms,
            people: vec![],
            dms,
            chats: HashMap::new(),
            complete: HashSet::new(),
            unread: unread.into_iter().collect(),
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
            room_name: String::new(),
            ask: None,
            zoomed: None,
            call: None,
            call_opened: Instant::now(),
            share: None,
            picker: vec![],
            picked: 0,
            quality: Quality::default(),
            server_name: String::new(),
            full: false,
            screens: HashMap::new(),
            enlarged: None,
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
                if let View::Chat(Place::Room(id)) | View::Voice(id) = self.view
                    && self.room(id).is_none()
                {
                    self.show(first_room(&self.rooms));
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
                    (self.call, self.share) = (None, None);
                    self.notice("The voice room was closed");
                }
            }
            ServerMsg::Chat(chat) => {
                if chat.author != self.me {
                    *self.unread.entry(chat.place).or_default() += 1;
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
            ServerMsg::Notice(text) => self.notice(text),
            ServerMsg::Welcome { .. } | ServerMsg::Error(_) => {}
        }
    }

    /// What a message should sound like, unless the user is looking at its conversation.
    pub fn sound_for(&self, msg: &ServerMsg, focused: bool) -> Option<&'static [f32]> {
        let ServerMsg::Chat(chat) = msg else {
            return None;
        };
        if chat.author == self.me || focused && self.view == View::Chat(chat.place) {
            None
        } else if text::mentions(&chat.text, self.name(self.me)) {
            Some(audio::MENTION)
        } else {
            Some(audio::MESSAGE)
        }
    }

    pub fn status(&self) -> String {
        self.person(self.me)
            .map_or(String::new(), |p| p.status.clone())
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

    fn picture(&self, id: u32) -> Option<egui::TextureHandle> {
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
        self.search.clear();
        self.pins = false;
        self.view = view;
    }

    pub fn in_call(&self) -> bool {
        self.call.is_some()
    }

    fn voice_room(&self) -> Option<u32> {
        self.person(self.me)?.voice
    }

    fn open_audio(&mut self, env: &Env) -> bool {
        self.call = None;
        self.call_opened = Instant::now();
        env.controls.failed.store(false, Relaxed);
        let mic = audio::open_mic(
            &env.settings.mic,
            Some(env.net.out.clone()),
            env.controls.clone(),
        );
        let speakers = audio::open_speakers(
            &env.settings.speakers,
            env.net.mixer.clone(),
            env.controls.clone(),
        );
        match mic.and_then(|mic| Ok([mic, speakers?])) {
            Ok(call) => self.call = Some(call),
            Err(e) => self.notice(format!("Cannot open audio: {e}")),
        }
        self.call.is_some()
    }

    /// Switches a running call to the devices chosen in the settings, or to working ones.
    pub fn reopen_audio(&mut self, env: &Env) {
        if !self.open_audio(env) {
            self.leave_voice(env);
        }
    }

    fn join_voice(&mut self, env: &Env, room: u32) {
        self.stop_share(env.net);
        if self.in_call() || self.open_audio(env) {
            env.net.send(&ClientMsg::Voice { room: Some(room) });
        }
    }

    fn leave_voice(&mut self, env: &Env) {
        self.stop_share(env.net);
        self.call = None;
        env.net.send(&ClientMsg::Voice { room: None });
    }

    pub fn send_mic(&self, env: &Env) {
        let (muted, deaf) = (env.controls.off(), env.controls.deaf.load(Relaxed));
        env.net.send(&ClientMsg::Mic { muted, deaf });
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

    fn start_share(&mut self, env: &Env, ctx: &egui::Context, id: u32, quality: Quality) {
        self.picker.clear();
        env.net.send(&ClientMsg::Share { on: true });
        let outs = [env.net.out.clone(), env.net.video.clone()];
        let events = env.net.events_tx.clone();
        self.share = Some(Share::start(id, quality, outs, events, ctx.clone()));
    }

    /// Applies a changed quality to a running share.
    pub fn restart_share(&mut self, env: &Env, ctx: &egui::Context) {
        if let Some(id) = self.share.take().map(|s| s.monitor) {
            self.start_share(env, ctx, id, env.settings.screen);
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
        // The pause keeps a device that fails right away from being reopened in a tight loop.
        if self.in_call()
            && self.call_opened.elapsed() > Duration::from_secs(2)
            && env.controls.failed.load(Relaxed)
        {
            self.reopen_audio(env);
        }
        let room = self.voice_room();
        self.screens.retain(|id, _| {
            self.people
                .iter()
                .any(|p| p.id == *id && p.sharing && p.voice == room)
        });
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
            let middle = card.lerp_to_gamma(raised, 0.4);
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
        side(egui::Panel::left("rooms"), 240.0).show(ui, |ui| self.sidebar(ui, env));
        if !self.hide_people {
            side(egui::Panel::right("people"), 210.0).show(ui, |ui| self.people_list(ui, env));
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
    }

    fn sidebar(&mut self, ui: &mut Ui, env: &Env) {
        egui::Panel::bottom("me")
            .frame(Frame::new())
            .show_separator_line(false)
            .show(ui, |ui| {
                if self.in_call() {
                    self.call_dock(ui, env);
                }
                panel(ui, 10).fill(self.dock_fill(ui)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let Some(me) = self.person(self.me).cloned() else {
                            return;
                        };
                        let ring = self.speaking(env, self.me).then(|| live(ui));
                        avatar(ui, &me.name, self.picture(self.me), 34.0, ring);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if icon(ui, "⚙", "Settings", None, 30.0).clicked() {
                                self.wants.push(Want::Settings);
                            }
                            self.mic_buttons(ui, env, 30.0);
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(
                                    egui::Label::new(RichText::new(&me.name).strong()).truncate(),
                                );
                            });
                        });
                    });
                });
            });
        let above = Frame::new().outer_margin(Margin {
            bottom: if look(ui).floating { 8 } else { 0 },
            ..Margin::ZERO
        });
        egui::CentralPanel::default().frame(above).show(ui, |ui| {
            panel(ui, 12).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                self.server_menu(ui, env);
                ui.horizontal(|ui| {
                    let invite = primary(ui, "Invite friends");
                    let wide = vec2(ui.available_width() - 42.0, 34.0);
                    if ui.add_sized(wide, invite).clicked() {
                        self.wants.push(Want::Invite);
                    }
                    let key = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::K);
                    let hint = format!(
                        "Go to a room or person ({})",
                        ui.ctx().format_shortcut(&key)
                    );
                    if icon(ui, "🔍", &hint, None, 34.0).clicked()
                        || ui.input_mut(|i| i.consume_shortcut(&key))
                    {
                        self.going = Some(String::new());
                    }
                });
                ui.add_space(6.0);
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
        let title = RichText::new(&self.server.name).size(18.0).strong();
        let button =
            egui::Button::new((title, egui::Atom::grow(), RichText::new("⏷").color(dim(ui))));
        let button = ui.add(
            button
                .truncate()
                .frame_when_inactive(false)
                .min_size(vec2(ui.available_width(), 38.0)),
        );
        if button.clicked() {
            self.server_name = self.server.name.clone();
        }
        Popup::menu(&button)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .width(240.0)
            .show(|ui| {
                if self.role() == Role::Owner {
                    heading(ui, "Server name");
                    ui.horizontal(|ui| {
                        let edit = egui::TextEdit::singleline(&mut self.server_name)
                            .char_limit(MAX_NAME)
                            .desired_width(140.0);
                        ui.add(edit.margin(Margin::symmetric(10, 7)));
                        let rename = primary(ui, "Rename");
                        if ui.add_sized(vec2(70.0, 32.0), rename).clicked() {
                            let name = self.server_name.clone();
                            env.net.send(&ClientMsg::RenameServer { name });
                            ui.close();
                        }
                    });
                }
                let wide = vec2(ui.available_width(), 34.0);
                let red = alert(ui);
                if env.mine
                    && ui
                        .add_sized(
                            wide,
                            egui::Button::new(RichText::new("Stop hosting").color(red)),
                        )
                        .clicked()
                {
                    self.wants.push(Want::StopHosting);
                    ui.close();
                }
                if ui
                    .add_sized(wide, egui::Button::new(RichText::new("Log out").color(red)))
                    .clicked()
                {
                    self.wants.push(Want::LogOut);
                    ui.close();
                }
            });
    }

    fn room_list(&mut self, ui: &mut Ui, env: &Env) {
        let mut go = None;
        ui.spacing_mut().item_spacing.y = 4.0;
        for (title, voice) in [("Text", false), ("Voice", true)] {
            ui.horizontal(|ui| {
                heading(ui, title);
                if self.role() >= Role::Moderator {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.new_room(ui, env, voice)
                    });
                }
            });
            for room in self.rooms.iter().filter(|r| r.voice == voice) {
                let (glyph, view) = if voice {
                    ("🔊", View::Voice(room.id))
                } else {
                    ("#", View::Chat(Place::Room(room.id)))
                };
                let unread = self.unread.get(&Place::Room(room.id)).filter(|_| !voice);
                let mark = RichText::new(glyph).color(dim(ui));
                if row(ui, mark, &room.name, self.view == view, unread) {
                    go = Some(view);
                }
                for p in self.people.iter().filter(|p| p.voice == Some(room.id)) {
                    ui.horizontal(|ui| {
                        ui.add_space(20.0);
                        avatar(
                            ui,
                            &p.name,
                            self.picture(p.id),
                            22.0,
                            self.speaking(env, p.id).then(|| live(ui)),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            status_marks(ui, p);
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(
                                    egui::Label::new(RichText::new(&p.name).color(dim(ui)))
                                        .truncate(),
                                );
                            });
                        });
                    });
                }
            }
            ui.add_space(10.0);
        }
        if !self.dms.is_empty() {
            heading(ui, "Direct messages");
        }
        for id in &self.dms {
            let view = View::Chat(Place::Dm(*id));
            let online = self.person(*id).is_some_and(|p| p.online);
            let mark = RichText::new("•").color(if online { live(ui) } else { dim(ui) });
            if row(
                ui,
                mark,
                self.name(*id),
                self.view == view,
                self.unread.get(&Place::Dm(*id)),
            ) {
                go = Some(view);
            }
        }
        if let Some(view) = go {
            self.go(env, view);
        }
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
                .hint_text("Go to a room or person")
                .desired_width(f32::INFINITY);
            let edit = ui.add(edit.margin(Margin::symmetric(12, 10)));
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.memory(|m| m.focused().is_none()) {
                edit.request_focus();
            }
            let rooms = self.rooms.iter().map(|r| match r.voice {
                true => ("🔊", &r.name, View::Voice(r.id)),
                false => ("#", &r.name, View::Chat(Place::Room(r.id))),
            });
            let people = self.people.iter().filter(|p| p.id != self.me && !p.banned);
            let people = people.map(|p| ("•", &p.name, View::Chat(Place::Dm(p.id))));
            let part = wanted.trim().to_lowercase();
            let mut found: Vec<_> = rooms
                .chain(people)
                .filter(|(_, n, _)| n.to_lowercase().contains(&part))
                .collect();
            found.sort_by_key(|(_, name, _)| !name.to_lowercase().starts_with(&part));
            for (i, (glyph, name, view)) in found.into_iter().take(8).enumerate() {
                let mark = RichText::new(glyph).color(dim(ui));
                if row(ui, mark, name, i == 0, None) || i == 0 && enter {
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

    fn new_room(&mut self, ui: &mut Ui, env: &Env, voice: bool) {
        let kind = if voice { "voice room" } else { "text room" };
        let button = icon(ui, "+", &format!("New {kind}"), None, 22.0);
        if button.clicked() {
            self.room_name.clear();
        }
        Popup::menu(&button)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .width(240.0)
            .show(|ui| {
                heading(ui, &format!("New {kind}"));
                if self.name_field(ui, "Create") {
                    env.net.send(&ClientMsg::CreateRoom {
                        name: std::mem::take(&mut self.room_name),
                        voice,
                    });
                    ui.close();
                }
            });
    }

    /// Edits `room_name`. True once it is confirmed.
    fn name_field(&mut self, ui: &mut Ui, action: &str) -> bool {
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.room_name)
                .char_limit(MAX_NAME)
                .desired_width(140.0);
            let edit = ui.add(edit.margin(Margin::symmetric(10, 7)));
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.memory(|m| m.focused().is_none()) {
                edit.request_focus();
            }
            let ready = !self.room_name.trim().is_empty();
            let button = primary(ui, action);
            let clicked = ui
                .add_enabled_ui(ready, |ui| ui.add_sized(vec2(70.0, 32.0), button).clicked())
                .inner;
            clicked || (enter && ready)
        })
        .inner
    }

    fn mic_buttons(&self, ui: &mut Ui, env: &Env, size: f32) {
        let (muted, deaf) = (env.controls.off(), env.controls.deaf.load(Relaxed));
        let mut changed = false;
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
            changed = true;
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
            changed = true;
        }
        if changed {
            self.send_mic(env);
        }
    }

    fn call_dock(&mut self, ui: &mut Ui, env: &Env) {
        let room = self.voice_room();
        panel(ui, 12).fill(self.dock_fill(ui)).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let place = room.map_or("Joining", |r| self.room_name_of(r)).to_string();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let red = Some(alert(ui));
                    if icon(ui, "📞", "Leave voice", red, 30.0).clicked() {
                        self.leave_voice(env);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("In {place}"))
                                .strong()
                                .color(live(ui)),
                        );
                    });
                });
            });
            let sharer = self
                .people
                .iter()
                .find(|p| p.sharing && p.id != self.me && p.voice == room && room.is_some());
            if let (Some(sharer), Some(room)) = (sharer, room)
                && self.view != View::Voice(room)
            {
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
        let mut write_to = None;
        panel(ui, 12).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| {
                    for title in ["Online", "Offline", "Banned"] {
                        let belongs = |p: &&Person| match title {
                            "Online" => p.online,
                            _ => !p.online && p.banned == (title == "Banned"),
                        };
                        let people: Vec<_> = self.people.iter().filter(belongs).cloned().collect();
                        if people.is_empty() || (title == "Banned" && self.role() < Role::Moderator)
                        {
                            continue;
                        }
                        heading(ui, &format!("{title}, {}", people.len()));
                        for p in people {
                            self.person_row(ui, env, &p, &mut write_to);
                        }
                        ui.add_space(8.0);
                    }
                });
        });
        if let Some(id) = write_to {
            self.open_dm(id);
            self.show(View::Chat(Place::Dm(id)));
        }
    }

    fn person_row(&mut self, ui: &mut Ui, env: &Env, p: &Person, write_to: &mut Option<u32>) {
        let place = p.voice.map(|v| format!("In {}", self.room_name_of(v)));
        let role = match p.role {
            Role::Owner => Some("Owner"),
            Role::Moderator => Some("Moderator"),
            Role::Member => None,
        };
        let status = Some(p.status.as_str()).filter(|s| !s.is_empty());
        let detail = place.as_deref().or(status).or(role);
        let (rect, row) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
        row.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &p.name));
        if row.hovered() || row.has_focus() {
            ui.painter()
                .rect_filled(rect, 10, ui.visuals().extreme_bg_color);
        }
        let inside = UiBuilder::new()
            .max_rect(rect.shrink2(vec2(6.0, 4.0)))
            .layout(Layout::left_to_right(Align::Center));
        let mut ui = ui.new_child(inside);
        if !p.online {
            ui.set_opacity(0.55);
        }
        ui.style_mut().interaction.selectable_labels = false;
        let ring = self.speaking(env, p.id).then(|| live(&ui));
        avatar(&mut ui, &p.name, self.picture(p.id), 30.0, ring);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.add_space(if detail.is_some() { 0.0 } else { 7.0 });
            let you = if p.id == self.me { " (you)" } else { "" };
            ui.add(egui::Label::new(format!("{}{you}", p.name)).truncate());
            if let Some(detail) = detail {
                let color = if place.is_some() { live(ui) } else { dim(ui) };
                ui.add(egui::Label::new(RichText::new(detail).small().color(color)).truncate());
            }
        });
        if p.id == self.me {
            return;
        }
        Popup::menu(&row)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .width(240.0)
            .show(|ui| {
                ui.horizontal(|ui| {
                    avatar(ui, &p.name, self.picture(p.id), 40.0, None);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&p.name).size(18.0).strong());
                        ui.label(
                            RichText::new(role.unwrap_or("Member"))
                                .small()
                                .color(dim(ui)),
                        );
                    });
                });
                if let Some(status) = status {
                    ui.label(status);
                }
                let wide = vec2(ui.available_width(), 34.0);
                let message = primary(ui, "Message");
                if ui.add_sized(wide, message).clicked() {
                    *write_to = Some(p.id);
                    ui.close();
                }
                if p.online {
                    self.wants.extend(volumes(ui, env, p));
                }
                if self.role() == Role::Owner {
                    let (label, role) = match p.role {
                        Role::Member => ("Make moderator", Role::Moderator),
                        _ => ("Make regular member", Role::Member),
                    };
                    if ui.add_sized(wide, egui::Button::new(label)).clicked() {
                        env.net.send(&ClientMsg::SetRole { id: p.id, role });
                    }
                }
                if self.role() >= Role::Moderator && self.role() > p.role {
                    let label =
                        RichText::new(if p.banned { "Lift ban" } else { "Ban" }).color(alert(ui));
                    if ui.add_sized(wide, egui::Button::new(label)).clicked() {
                        if p.banned {
                            env.net.send(&ClientMsg::Ban {
                                id: p.id,
                                banned: false,
                            });
                        } else {
                            self.ask = Some(Ask::Ban(p.id));
                        }
                        ui.close();
                    }
                }
            });
    }

    fn header(
        &mut self,
        ui: &mut Ui,
        env: &Env,
        title: String,
        room: Option<u32>,
        add: impl FnOnce(&mut Self, &mut Ui),
    ) {
        let header = panel(ui, 12).fill(ui.visuals().window_fill);
        header.show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.set_min_height(32.0);
                ui.label(RichText::new(title).size(19.0).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if self.hide_people {
                        "Show people"
                    } else {
                        "Hide people"
                    };
                    if icon(ui, "👥", label, None, 32.0).clicked() {
                        self.hide_people = !self.hide_people;
                    }
                    if let Some(id) = room.filter(|_| self.role() >= Role::Moderator) {
                        self.room_menu(ui, env, id);
                    }
                    add(self, ui);
                });
            });
        });
    }

    fn room_menu(&mut self, ui: &mut Ui, env: &Env, id: u32) {
        let button = icon(ui, "✏", "Rename or delete this room", None, 32.0);
        if button.clicked() {
            self.room_name = self.room_name_of(id).into();
        }
        Popup::menu(&button)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .width(240.0)
            .show(|ui| {
                heading(ui, "Room name");
                if self.name_field(ui, "Rename") {
                    env.net.send(&ClientMsg::RenameRoom {
                        id,
                        name: self.room_name.clone(),
                    });
                    ui.close();
                }
                let label = RichText::new("Delete room").color(alert(ui));
                if ui
                    .add_sized(vec2(ui.available_width(), 34.0), egui::Button::new(label))
                    .clicked()
                {
                    self.ask = Some(Ask::DeleteRoom(id));
                    ui.close();
                }
            });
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
        if ui.input(|i| i.focused)
            && self.unread.contains_key(&place)
            && let Some(newest) = self.chats[&place].last()
        {
            env.net.send(&ClientMsg::Read {
                place,
                id: newest.id,
            });
            self.unread.remove(&place);
        }
        let (title, room) = match place {
            Place::Room(id) => (format!("# {}", self.room_name_of(id)), Some(id)),
            Place::Dm(peer) => (self.name(peer).to_string(), None),
        };
        self.header(ui, env, title, room, |s, ui| {
            let search = egui::TextEdit::singleline(&mut s.search)
                .hint_text("🔍 Search")
                .desired_width(170.0)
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
        let margin = if look(ui).floating { 0 } else { 12 };
        egui::Panel::bottom("composer")
            .frame(Frame::new().inner_margin(Margin::symmetric(margin, margin)))
            .show_separator_line(false)
            .show(ui, |ui| self.composer(ui, env, place));
        let mut action = None;
        egui::CentralPanel::default()
            .frame(Frame::new().outer_margin(Margin::symmetric(0, 8)))
            .show(ui, |ui| {
                panel(ui, 10).show(ui, |ui| {
                    ui.set_min_size(ui.available_size());
                    let searching = self.searching();
                    let area = egui::ScrollArea::vertical()
                        .id_salt((place, searching))
                        .stick_to_bottom(true)
                        .auto_shrink(false);
                    area.show(ui, |ui| self.messages(ui, place, &mut action));
                });
            });
        match action {
            Some(Action::Reply(id)) => {
                self.reply = Some(id);
                self.editing = None;
            }
            Some(Action::Edit(id)) => {
                self.reply = None;
                self.attached = None;
                self.editing = Some(id);
                let text = self.find(place, id).map(|c| c.text.clone());
                *self.draft() = text.unwrap_or_default();
            }
            Some(Action::Delete(id)) => env.net.send(&ClientMsg::Delete { id }),
            Some(Action::Pin(id)) => env.net.send(&ClientMsg::Pin { id }),
            Some(Action::React(id, reaction)) => env.net.send(&ClientMsg::React { id, reaction }),
            Some(Action::Older) => {
                let before = self.chats[&place].first().map(|c| c.id);
                env.net.send(&ClientMsg::History {
                    place,
                    before,
                    search: String::new(),
                    pinned: false,
                });
                return;
            }
            Some(Action::Save(file)) => return self.files.save(&file),
            Some(Action::Zoom(file)) => {
                self.zoomed = Some(file);
                return;
            }
            None => return,
        }
        ui.ctx().memory_mut(|m| m.request_focus("draft".into()));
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
        ui.spacing_mut().item_spacing.y = 2.0;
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
        let mut last: Option<&Chat> = None;
        let compact = look(ui).compact;
        let me = self.name(self.me);
        let names: Vec<_> = self.people.iter().map(|p| p.name.as_str()).collect();
        for chat in chats.iter().filter(|c| c.pinned || !self.pins) {
            // Messages sent close together share one heading.
            let follows = chat.reply.is_none()
                && !searching
                && last.is_some_and(|l| {
                    l.author == chat.author && chat.time.saturating_sub(l.time) < 300_000
                });
            last = Some(chat);
            ui.add_space(match (follows, compact) {
                (true, _) => 0.0,
                (_, true) => 2.0,
                _ => 8.0,
            });
            let background = ui.painter().add(egui::Shape::Noop);
            let row = Frame::new()
                .inner_margin(Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    self.message(ui, chat, follows, &names, action);
                });
            let rect = row.response.rect;
            let hovered = ui.rect_contains_pointer(rect);
            let fill = if text::mentions(&chat.text, me) {
                accent(ui).gamma_multiply(0.15)
            } else if hovered {
                ui.visuals().extreme_bg_color.gamma_multiply(0.5)
            } else {
                Color32::TRANSPARENT
            };
            ui.painter()
                .set(background, egui::Shape::rect_filled(rect, 8, fill));
            if hovered {
                self.toolbar(ui, rect, chat, action);
            }
        }
        if chats.is_empty() {
            let text = match (searching, self.complete.contains(&place)) {
                _ if self.pins => "Nothing is pinned here",
                (true, _) => "Nothing found",
                (false, true) => "No messages here yet. Say hello",
                (false, false) => "Loading",
            };
            ui.label(RichText::new(text).color(dim(ui)));
        }
    }

    fn message(
        &self,
        ui: &mut Ui,
        chat: &Chat,
        follows: bool,
        names: &[&str],
        action: &mut Option<Action>,
    ) {
        let picture = if look(ui).compact { 22.0 } else { 38.0 };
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
                ui.add_space(picture + 8.0);
                ui.add(
                    egui::Label::new(RichText::new(format!("↩ {quote}")).small().color(dim(ui)))
                        .truncate(),
                );
            });
        }
        let author = self.name(chat.author);
        ui.horizontal_top(|ui| {
            if follows {
                ui.add_space(picture + 8.0);
            } else {
                avatar(ui, author, self.picture(chat.author), picture, None);
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                if !follows {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(author).strong());
                        ui.label(RichText::new(ago(chat.time)).small().color(dim(ui)));
                    });
                }
                if !chat.text.is_empty() {
                    text::show(ui, &chat.text, names);
                }
                if let Some(file) = &chat.file {
                    self.file(ui, file, action);
                }
                let marks = match (chat.pinned, chat.edited) {
                    (true, true) => "📌 pinned, edited",
                    (true, false) => "📌 pinned",
                    (false, true) => "edited",
                    (false, false) => "",
                };
                if !marks.is_empty() {
                    ui.label(RichText::new(marks).small().color(dim(ui)));
                }
                if chat.reactions.iter().any(|r| !r.is_empty()) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().button_padding = vec2(8.0, 3.0);
                        for (i, who) in chat
                            .reactions
                            .iter()
                            .enumerate()
                            .filter(|(_, who)| !who.is_empty())
                        {
                            let label = format!("{} {}", REACTIONS[i], who.len());
                            let names: Vec<_> = who.iter().map(|w| self.name(*w)).collect();
                            let button =
                                ui.add(egui::Button::new(label).selected(who.contains(&self.me)));
                            if button.on_hover_text(names.join(", ")).clicked() {
                                *action = Some(Action::React(chat.id, i));
                            }
                        }
                    });
                }
            });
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
        let label = format!("📄 {}  {}", file.name, size(file.size));
        if ui
            .add(egui::Button::new(label).truncate())
            .on_hover_text("Save this file")
            .clicked()
        {
            *action = Some(Action::Save(file.clone()));
        }
    }

    fn toolbar(&self, ui: &mut Ui, row: Rect, chat: &Chat, action: &mut Option<Action>) {
        let mine = chat.author == self.me;
        let deletable =
            mine || (self.role() >= Role::Moderator && matches!(chat.place, Place::Room(_)));
        let pinnable = self.role() >= Role::Moderator || matches!(chat.place, Place::Dm(_));
        let count = REACTIONS.len()
            + 1
            + [mine, pinnable, deletable]
                .map(usize::from)
                .iter()
                .sum::<usize>();
        let width = count as f32 * 28.0 + 4.0;
        let top = row.top() + (row.height() - 32.0).min(0.0) / 2.0;
        let rect = Rect::from_min_size(pos2(row.right() - width - 6.0, top), vec2(width, 32.0));
        ui.painter().rect_filled(rect, 10, ui.visuals().window_fill);
        let layout = Layout::left_to_right(Align::Center);
        let mut ui = ui.new_child(UiBuilder::new().max_rect(rect.shrink(2.0)).layout(layout));
        ui.spacing_mut().item_spacing.x = 2.0;
        for (i, glyph) in REACTIONS.iter().enumerate() {
            if icon(&mut ui, glyph, "React", None, 26.0).clicked() {
                *action = Some(Action::React(chat.id, i));
            }
        }
        if icon(&mut ui, "↩", "Reply", None, 26.0).clicked() {
            *action = Some(Action::Reply(chat.id));
        }
        if mine && icon(&mut ui, "✏", "Edit", None, 26.0).clicked() {
            *action = Some(Action::Edit(chat.id));
        }
        let pin = if chat.pinned {
            "Take the pin off"
        } else {
            "Pin"
        };
        if pinnable && icon(&mut ui, "📌", pin, None, 26.0).clicked() {
            *action = Some(Action::Pin(chat.id));
        }
        let red = Some(alert(&ui));
        if deletable && icon(&mut ui, "🗑", "Delete", red, 26.0).clicked() {
            *action = Some(Action::Delete(chat.id));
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
            if cancel.inner || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.reply = None;
                self.attached = None;
                if self.editing.take().is_some() {
                    self.draft().clear();
                }
            }
        }
        let suggesting = self.suggest_names(ui, place);
        let hint = match place {
            Place::Room(id) => format!("Message #{}", self.room_name_of(id)),
            Place::Dm(peer) => format!("Message {}", self.name(peer)),
        };
        ui.horizontal_top(|ui| {
            let editing = self.editing.is_some();
            if ui
                .add_enabled_ui(!editing, |ui| {
                    // The top alignment would move the picture inside the button too.
                    ui.horizontal(|ui| icon(ui, "📎", "Attach a file", None, 44.0).clicked())
                        .inner
                })
                .inner
            {
                self.files.pick();
            }
            let draft = self.drafts.entry(place).or_default();
            let new_line = egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter);
            let edit = egui::TextEdit::multiline(draft)
                .id("draft".into())
                .hint_text(hint)
                .char_limit(MAX_TEXT)
                .desired_rows(1)
                .return_key(new_line)
                // Otherwise Tab would also go to the next button.
                .lock_focus(suggesting)
                .margin(Margin::symmetric(16, 13))
                .desired_width(f32::INFINITY);
            let area = egui::ScrollArea::vertical().max_height(170.0);
            let edit = area.show(ui, |ui| ui.add(edit)).inner;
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
            [name] => format!("{name} is typing"),
            _ => format!("{} are typing", names.join(", ")),
        };
        ui.add(egui::Label::new(RichText::new(text).small().color(dim(ui))).truncate());
    }

    /// Offers names after an @, and tells if there are any. Tab takes the first.
    // shortcut: only at the end of the text, look at the cursor if people mention in the middle.
    fn suggest_names(&mut self, ui: &mut Ui, place: Place) -> bool {
        let draft = self.drafts.get(&place).map_or("", |d| d);
        let Some((start, part)) = text::typing_mention(draft) else {
            return false;
        };
        let part = part.to_lowercase();
        let fits = |p: &&Person| {
            let name = p.name.to_lowercase();
            p.id != self.me && !p.banned && name.starts_with(&part) && name != part
        };
        let names: Vec<_> = self
            .people
            .iter()
            .filter(fits)
            .take(5)
            .map(|p| p.name.clone())
            .collect();
        if names.is_empty() {
            return false;
        }
        let focused = ui.memory(|m| m.has_focus("draft".into()));
        let none = egui::Modifiers::NONE;
        let tab = focused && ui.input_mut(|i| i.consume_key(none, egui::Key::Tab));
        let mut chosen = tab.then(|| names[0].clone());
        ui.horizontal_wrapped(|ui| {
            for name in &names {
                if ui.button(format!("@{name}")).clicked() {
                    chosen = Some(name.clone());
                }
            }
            ui.label(RichText::new("Tab takes the first").small().color(dim(ui)));
        });
        let Some(name) = chosen else {
            return true;
        };
        let draft = self.drafts.entry(place).or_default();
        draft.truncate(start);
        draft.push_str(&format!("{name} "));
        let end = egui::text::CCursor::new(draft.chars().count());
        let mut state = egui::TextEdit::load_state(ui.ctx(), "draft".into()).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(end)));
        state.store(ui.ctx(), "draft".into());
        ui.memory_mut(|m| m.request_focus("draft".into()));
        true
    }

    fn submit(&mut self, env: &Env, place: Place) {
        let text = std::mem::take(self.draft());
        self.typing_sent = None;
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
        let title = format!("🔊 {}", self.room_name_of(room));
        let speed = self.share.as_mut().map(|s| s.speed().to_string());
        self.header(ui, env, title, Some(room), |_, ui| {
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
                let width = if here { 4.0 * 44.0 + 3.0 * 10.0 } else { 130.0 };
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
                    let red = Some(alert(ui));
                    if icon(ui, "📞", "Leave voice", red, 44.0).clicked() {
                        self.leave_voice(env);
                    }
                });
            });
        let frame = Frame::new().outer_margin(Margin::symmetric(0, 8));
        egui::CentralPanel::default()
            .frame(frame)
            .show(ui, |ui| self.tiles(ui, env, room));
    }

    fn tiles(&mut self, ui: &mut Ui, env: &Env, room: u32) {
        let mut shown: Vec<_> = self
            .people
            .iter()
            .filter(|p| p.voice == Some(room))
            .collect();
        if shown.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("Nobody is here yet").color(dim(ui)))
            });
            return;
        }
        if let Some(one) = shown.iter().find(|p| Some(p.id) == self.enlarged) {
            shown = vec![one];
        }
        let (mut clicked, mut full) = (None, None);
        let mut wants = vec![];
        for (rect, p) in grid(ui.available_rect_before_wrap(), shown.len())
            .into_iter()
            .zip(&shown)
        {
            let tile = ui.interact(rect, ui.id().with(p.id), Sense::click());
            let focused = tile.has_focus();
            tile.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &p.name));
            if tile.double_clicked() && self.screens.contains_key(&p.id) {
                full = Some(p.id);
            } else if tile.clicked() {
                clicked = Some(p.id);
            }
            if self.screens.contains_key(&p.id) {
                tile.clone()
                    .on_hover_text("Click to enlarge, double-click for full screen");
            }
            let speaking = self.speaking(env, p.id);
            ui.painter().rect_filled(rect, 16, ui.visuals().window_fill);
            if let Some(screen) = self.screens.get(&p.id) {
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
                    .rect_stroke(rect, 16, (2.5, color), egui::StrokeKind::Inside);
            }
            let mark = if p.deaf {
                " 🎧"
            } else if p.muted {
                " 🔇"
            } else {
                ""
            };
            let name = format!("{}{mark}", p.name);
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
                    .scope_builder(UiBuilder::new().max_rect(place).id_salt(p.id), |ui| {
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
            ui.label(RichText::new("Share your screen").size(20.0).strong());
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
            self.start_share(env, ctx, self.picker[self.picked].id, self.quality);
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
                "Delete room",
                ClientMsg::DeleteRoom { id },
            ),
            Ask::Ban(id) => (
                format!("Ban {}?", self.name(id)),
                "They are disconnected and cannot log in until the ban is lifted. Their messages stay. If they still have the invite link, also make a new one, or they can come back under another name.",
                "Ban",
                ClientMsg::Ban { id, banned: true },
            ),
        };
        let modal = egui::Modal::new("ask".into()).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(RichText::new(question).size(18.0).strong());
            ui.label(detail);
            ui.horizontal(|ui| {
                if ui
                    .button(RichText::new(yes).strong().color(alert(ui)))
                    .clicked()
                {
                    env.net.send(&msg);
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

/// One line of the sidebar. True when clicked.
fn row(ui: &mut Ui, mark: RichText, name: &str, selected: bool, unread: Option<&u32>) -> bool {
    let label = match (selected, unread) {
        (true, _) => RichText::new(name).strong().color(accent(ui)),
        (false, Some(_)) => RichText::new(name).strong(),
        (false, None) => RichText::new(name).color(dim(ui)),
    };
    let badge = RichText::new(unread.map_or(String::new(), |n| n.to_string()))
        .strong()
        .color(accent(ui));
    let button = egui::Button::new((mark, label, egui::Atom::grow(), badge)).selected(selected);
    ui.add(
        button
            .frame_when_inactive(selected)
            .min_size(vec2(ui.available_width(), 34.0)),
    )
    .clicked()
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
    if p.sharing {
        ui.label(RichText::new("🖥").small().color(live(ui)))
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
