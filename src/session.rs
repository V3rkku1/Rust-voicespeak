//! Everything on screen while connected.
use crate::{
    audio::{self, Controls, SPEAKING},
    net::Net,
    screen::{self, Share},
    settings::{Settings, percent},
    theme::{accent, alert, avatar, card, dim, heading, icon, live, paint_avatar, primary},
};
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Frame, Layout, Margin, Popup, PopupCloseBehavior, Rect, RichText, Sense, Ui, UiBuilder,
    pos2, vec2,
};
use std::{
    collections::HashMap,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use voicespeak::*;

/// What the session borrows from the app.
pub struct Env<'a> {
    pub net: &'a Net,
    pub settings: &'a Settings,
    pub controls: &'a Arc<Controls>,
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Text(usize),
    Voice(usize),
}

enum Action {
    Reply(u64),
    Edit(u64),
    Delete(u64),
    React(u64, usize),
}

pub struct Session {
    pub me: u32,
    pub notice: String,
    pub open_settings: bool,
    rooms: Vec<String>,
    voice_rooms: Vec<String>,
    history: Vec<Chat>,
    people: Vec<Person>,
    view: View,
    unread: HashMap<usize, usize>,
    drafts: Vec<String>,
    reply: Option<u64>,
    editing: Option<u64>,
    search: String,
    hide_people: bool,
    typing: HashMap<u32, (usize, Instant)>,
    typing_sent: Option<Instant>,
    /// Microphone and speakers, open during a call.
    call: Option<[audio::Running; 2]>,
    call_opened: Instant,
    share: Option<Share>,
    /// Screens to choose from, as id and label.
    picker: Vec<(u32, String)>,
    screens: HashMap<u32, egui::TextureHandle>,
    enlarged: Option<u32>,
}

// Relative time, because std cannot tell the local time zone.
fn ago(time: u64) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    match now.saturating_sub(time) / 60_000 {
        0 => "now".into(),
        m @ 1..60 => format!("{m} min ago"),
        m @ 60..1440 => format!("{} h ago", m / 60),
        m => format!("{} d ago", m / 1440),
    }
}

/// Splits an area into `n` equal cells, with the column count that fits the largest wide screens.
fn grid(area: Rect, n: usize) -> Vec<Rect> {
    let size = |columns: usize| vec2(area.width() / columns as f32, area.height() / n.div_ceil(columns) as f32);
    let fits = |columns: &usize| size(*columns).x.min(size(*columns).y * 16.0 / 9.0);
    let columns = (1..=n).max_by(|a, b| fits(a).total_cmp(&fits(b))).unwrap_or(1);
    let size = size(columns);
    let cell = |i: usize| area.min + size * vec2((i % columns) as f32, (i / columns) as f32);
    (0..n).map(|i| Rect::from_min_size(cell(i), size).shrink(5.0)).collect()
}

impl Session {
    pub fn new(me: u32, rooms: Vec<String>, voice_rooms: Vec<String>, history: Vec<Chat>) -> Self {
        Self {
            me,
            notice: String::new(),
            open_settings: false,
            drafts: vec![String::new(); rooms.len()],
            rooms,
            voice_rooms,
            history,
            people: vec![],
            view: View::Text(0),
            unread: HashMap::new(),
            reply: None,
            editing: None,
            search: String::new(),
            hide_people: false,
            typing: HashMap::new(),
            typing_sent: None,
            call: None,
            call_opened: Instant::now(),
            share: None,
            picker: vec![],
            screens: HashMap::new(),
            enlarged: None,
        }
    }

    pub fn receive(&mut self, msg: ServerMsg) {
        match msg {
            ServerMsg::People(people) => self.people = people,
            ServerMsg::Chat(chat) => {
                if self.view != View::Text(chat.room) {
                    *self.unread.entry(chat.room).or_default() += 1;
                }
                self.typing.remove(&chat.author);
                self.history.push(chat);
            }
            ServerMsg::Update(chat) => {
                if let Some(old) = self.history.iter_mut().find(|c| c.id == chat.id) {
                    *old = chat;
                }
            }
            ServerMsg::Deleted(id) => {
                self.history.retain(|c| c.id != id);
                self.reply.take_if(|r| *r == id);
                if self.editing.take_if(|e| *e == id).is_some() {
                    self.draft().clear();
                }
            }
            ServerMsg::Typing { id, room } if id != self.me => {
                self.typing.insert(id, (room, Instant::now()));
            }
            _ => {}
        }
    }

    fn draft(&mut self) -> &mut String {
        let room = if let View::Text(room) = self.view { room } else { 0 };
        &mut self.drafts[room]
    }

    fn show(&mut self, view: View) {
        if self.editing.take().is_some() {
            self.draft().clear();
        }
        self.reply = None;
        self.view = view;
        self.notice.clear();
        if let View::Text(room) = view {
            self.unread.remove(&room);
        }
    }

    pub fn in_call(&self) -> bool {
        self.call.is_some()
    }

    fn voice_room(&self) -> Option<usize> {
        self.people.iter().find(|p| p.id == self.me)?.voice
    }

    fn open_audio(&mut self, env: &Env) -> bool {
        self.notice.clear();
        self.call = None;
        self.call_opened = Instant::now();
        env.controls.failed.store(false, Relaxed);
        let mic = audio::open_mic(&env.settings.mic, Some(env.net.out.clone()), env.controls.clone());
        let speakers = audio::open_speakers(&env.settings.speakers, env.net.mixer.clone(), env.controls.clone());
        match mic.and_then(|mic| Ok([mic, speakers?])) {
            Ok(call) => self.call = Some(call),
            Err(e) => self.notice = format!("Cannot open audio: {e}"),
        }
        self.call.is_some()
    }

    /// Switches a running call to the devices chosen in the settings, or to working ones.
    pub fn reopen_audio(&mut self, env: &Env) {
        if !self.open_audio(env) {
            let notice = std::mem::take(&mut self.notice);
            self.leave_voice(env);
            self.notice = notice;
        }
    }

    fn join_voice(&mut self, env: &Env, room: usize) {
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
        let (muted, deaf) = (env.controls.silent(), env.controls.deaf.load(Relaxed));
        env.net.send(&ClientMsg::Mic { muted, deaf });
    }

    fn pick_screen(&mut self, env: &Env, ctx: &egui::Context) {
        self.notice.clear();
        let screens = xcap::Monitor::all().unwrap_or_default();
        self.picker = screens
            .iter()
            .filter_map(|m| {
                let name = m.friendly_name().or_else(|_| m.name()).unwrap_or("Screen".into());
                Some((m.id().ok()?, format!("{name}, {} x {}", m.width().ok()?, m.height().ok()?)))
            })
            .collect();
        match self.picker[..] {
            [] => self.notice = "No screen can be captured here".into(),
            [(id, _)] => self.start_share(env, ctx, id),
            _ => {}
        }
    }

    fn start_share(&mut self, env: &Env, ctx: &egui::Context, id: u32) {
        self.picker.clear();
        env.net.send(&ClientMsg::Share { on: true });
        let (out, events) = (env.net.out.clone(), env.net.events_tx.clone());
        self.share = Some(screen::share(id, env.settings.quality, out, events, ctx.clone()));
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
                    self.screens.insert(id, ui.ctx().load_texture("screen", image, Default::default()));
                }
            }
        }
        // The pause keeps a device that fails right away from being reopened in a tight loop.
        if self.in_call() && self.call_opened.elapsed() > Duration::from_secs(2) && env.controls.failed.load(Relaxed) {
            self.reopen_audio(env);
        }
        let room = self.voice_room();
        self.screens.retain(|id, _| self.people.iter().any(|p| p.id == *id && p.sharing && p.voice == room));
        self.typing.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(4));
        // Speaking rings follow the audio threads; message ages only need a slow tick.
        let tick = if room.is_some() { 150 } else if self.typing.is_empty() { 30_000 } else { 1000 };
        ui.ctx().request_repaint_after(Duration::from_millis(tick));

        let gap = Frame::new().fill(ui.visuals().panel_fill).inner_margin(6);
        let side = |panel: egui::Panel, size| panel.frame(gap).resizable(false).show_separator_line(false).exact_size(size);
        side(egui::Panel::left("rooms"), 250.0).show(ui, |ui| self.sidebar(ui, env));
        if !self.hide_people {
            side(egui::Panel::right("people"), 210.0).show(ui, |ui| self.people_list(ui, env));
        }
        egui::CentralPanel::default().frame(gap).show(ui, |ui| match self.view {
            View::Text(room) => self.text_view(ui, env, room),
            View::Voice(room) => self.voice_view(ui, env, room),
        });
        self.picker_window(&ui.ctx().clone(), env);
    }

    fn sidebar(&mut self, ui: &mut Ui, env: &Env) {
        egui::Panel::bottom("me").frame(Frame::new()).show_separator_line(false).show(ui, |ui| {
            if self.in_call() {
                self.call_dock(ui, env);
            }
            card(ui, 10).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let Some(me) = self.people.iter().find(|p| p.id == self.me).cloned() else { return };
                    let ring = self.speaking(env, self.me).then(|| live(ui));
                    avatar(ui, &me.name, 34.0, ring);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        self.open_settings = icon(ui, "⚙", "Settings", None, 30.0).clicked();
                        self.mic_buttons(ui, env, 30.0);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(RichText::new(&me.name).strong()).truncate());
                        });
                    });
                });
            });
        });
        let above = Frame::new().outer_margin(Margin { bottom: 8, ..Margin::ZERO });
        egui::CentralPanel::default().frame(above).show(ui, |ui| {
            card(ui, 14).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.label(RichText::new("voicespeak").size(22.0).strong().color(accent(ui)));
                ui.add_space(4.0);
                egui::ScrollArea::vertical().show(ui, |ui| self.room_list(ui, env));
            });
        });
    }

    fn room_list(&mut self, ui: &mut Ui, env: &Env) {
        let mut go = None;
        let row = |ui: &mut Ui, glyph: &str, name: &str, selected: bool, badge: Option<usize>| {
            let mark = RichText::new(glyph).color(dim(ui));
            let strong = badge.is_some() || selected;
            let label = if strong { RichText::new(name).strong() } else { RichText::new(name).color(dim(ui)) };
            let label = if selected { label.color(accent(ui)) } else { label };
            let badge = RichText::new(badge.map_or(String::new(), |n| n.to_string())).strong().color(accent(ui));
            let button = egui::Button::new((mark, label, egui::Atom::grow(), badge)).selected(selected);
            ui.add(button.frame_when_inactive(selected).min_size(vec2(ui.available_width(), 34.0))).clicked()
        };
        ui.spacing_mut().item_spacing.y = 4.0;
        heading(ui, "Text");
        for (i, name) in self.rooms.iter().enumerate() {
            if row(ui, "#", name, self.view == View::Text(i), self.unread.get(&i).copied()) {
                go = Some(View::Text(i));
            }
        }
        ui.add_space(10.0);
        heading(ui, "Voice");
        for (i, name) in self.voice_rooms.iter().enumerate() {
            if row(ui, "🔊", name, self.view == View::Voice(i), None) {
                go = Some(View::Voice(i));
            }
            for p in self.people.iter().filter(|p| p.voice == Some(i)) {
                ui.horizontal(|ui| {
                    ui.add_space(20.0);
                    avatar(ui, &p.name, 22.0, self.speaking(env, p.id).then(|| live(ui)));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        status_marks(ui, p);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(egui::Label::new(RichText::new(&p.name).color(dim(ui))).truncate());
                        });
                    });
                });
            }
        }
        if let Some(view) = go {
            self.show(view);
        }
    }

    fn mic_buttons(&self, ui: &mut Ui, env: &Env, size: f32) {
        let (muted, deaf) = (env.controls.silent(), env.controls.deaf.load(Relaxed));
        let mut changed = false;
        let color = deaf.then(|| alert(ui));
        if icon(ui, "🎧", if deaf { "Undeafen" } else { "Deafen" }, color, size).clicked() {
            env.controls.deaf.store(!deaf, Relaxed);
            changed = true;
        }
        let color = muted.then(|| alert(ui));
        if icon(ui, if muted { "🔇" } else { "🎤" }, if muted { "Unmute" } else { "Mute" }, color, size).clicked() {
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
        card(ui, 12).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let place = room.and_then(|r| self.voice_rooms.get(r)).map_or("Joining", |r| r).to_string();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let red = Some(alert(ui));
                    if icon(ui, "📞", "Leave voice", red, 30.0).clicked() {
                        self.leave_voice(env);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.label(RichText::new(format!("In {place}")).strong().color(live(ui)));
                    });
                });
            });
            let sharer = self.people.iter().find(|p| p.sharing && p.id != self.me && p.voice == room && room.is_some());
            if let (Some(sharer), Some(room)) = (sharer, room)
                && self.view != View::Voice(room)
            {
                let label = format!("Watch {}'s screen", sharer.name);
                if ui.add(egui::Button::new(label).truncate().min_size(vec2(ui.available_width(), 0.0))).clicked() {
                    self.show(View::Voice(room));
                }
            }
        });
        ui.add_space(8.0);
    }

    fn people_list(&self, ui: &mut Ui, env: &Env) {
        card(ui, 14).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            heading(ui, &format!("Online, {}", self.people.len()));
            egui::ScrollArea::vertical().show(ui, |ui| {
                for p in &self.people {
                    let place = p.voice.and_then(|v| self.voice_rooms.get(v)).map(|r| format!("In {r}"));
                    let (rect, row) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
                    row.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &p.name));
                    if row.hovered() || row.has_focus() {
                        ui.painter().rect_filled(rect, 10, ui.visuals().extreme_bg_color);
                    }
                    let mut ui = ui.new_child(UiBuilder::new().max_rect(rect.shrink2(vec2(6.0, 4.0))).layout(Layout::left_to_right(Align::Center)));
                    ui.style_mut().interaction.selectable_labels = false;
                    let ring = self.speaking(env, p.id).then(|| live(&ui));
                    avatar(&mut ui, &p.name, 30.0, ring);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.add_space(if place.is_some() { 0.0 } else { 7.0 });
                        let you = if p.id == self.me { " (you)" } else { "" };
                        ui.add(egui::Label::new(format!("{}{you}", p.name)).truncate());
                        if let Some(place) = place {
                            ui.add(egui::Label::new(RichText::new(place).small().color(live(ui))).truncate());
                        }
                    });
                    if p.id != self.me {
                        let popup = Popup::menu(&row).close_behavior(PopupCloseBehavior::CloseOnClickOutside).width(240.0);
                        popup.show(|ui| {
                            ui.horizontal(|ui| {
                                avatar(ui, &p.name, 40.0, None);
                                ui.label(RichText::new(&p.name).size(18.0).strong());
                            });
                            let label = ui.label(RichText::new("Volume, only for you").small().color(dim(ui)));
                            let mut volume = env.net.mixer.volume(p.id);
                            if ui.add(percent(&mut volume)).labelled_by(label.id).changed() {
                                env.net.mixer.set_volume(p.id, volume);
                            }
                        });
                    }
                }
            });
        });
    }

    fn header(&mut self, ui: &mut Ui, title: String, add: impl FnOnce(&mut Self, &mut Ui)) {
        card(ui, 12).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.set_min_height(32.0);
                ui.label(RichText::new(title).size(19.0).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if self.hide_people { "Show people" } else { "Hide people" };
                    let padding = ui.spacing().button_padding;
                    if icon(ui, "👥", label, None, 32.0).clicked() {
                        self.hide_people = !self.hide_people;
                    }
                    ui.spacing_mut().button_padding = padding;
                    add(self, ui);
                });
            });
            if !self.notice.is_empty() {
                ui.label(RichText::new(&self.notice).color(alert(ui)));
            }
        });
    }

    fn text_view(&mut self, ui: &mut Ui, env: &Env, room: usize) {
        self.header(ui, format!("# {}", self.rooms[room]), |s, ui| {
            let search = egui::TextEdit::singleline(&mut s.search).hint_text("🔍 Search").desired_width(170.0);
            ui.add(search.margin(Margin::symmetric(10, 7)));
        });
        egui::Panel::bottom("composer").frame(Frame::new()).show_separator_line(false).show(ui, |ui| self.composer(ui, env, room));
        let mut action = None;
        egui::CentralPanel::default().frame(Frame::new().outer_margin(Margin::symmetric(0, 8))).show(ui, |ui| {
            card(ui, 10).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                let area = egui::ScrollArea::vertical().id_salt(room).stick_to_bottom(true).auto_shrink(false);
                area.show(ui, |ui| self.messages(ui, room, &mut action));
            });
        });
        match action {
            Some(Action::Reply(id)) => {
                self.reply = Some(id);
                self.editing = None;
            }
            Some(Action::Edit(id)) => {
                self.reply = None;
                self.editing = Some(id);
                let text = self.history.iter().find(|c| c.id == id).map(|c| c.text.clone());
                *self.draft() = text.unwrap_or_default();
            }
            Some(Action::Delete(id)) => env.net.send(&ClientMsg::Delete { id }),
            Some(Action::React(id, reaction)) => env.net.send(&ClientMsg::React { id, reaction }),
            None => return,
        }
        ui.ctx().memory_mut(|m| m.request_focus("draft".into()));
    }

    fn messages(&self, ui: &mut Ui, room: usize, action: &mut Option<Action>) {
        ui.spacing_mut().item_spacing.y = 2.0;
        let search = self.search.trim().to_lowercase();
        let mut last: Option<&Chat> = None;
        for chat in self.history.iter().filter(|c| c.room == room && c.text.to_lowercase().contains(&search)) {
            // Messages sent close together share one heading.
            let follows = chat.reply.is_none()
                && last.is_some_and(|l| l.author == chat.author && l.name == chat.name && chat.time.saturating_sub(l.time) < 300_000);
            last = Some(chat);
            ui.add_space(if follows { 0.0 } else { 8.0 });
            let background = ui.painter().add(egui::Shape::Noop);
            let row = Frame::new().inner_margin(Margin::symmetric(8, 3)).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                self.message(ui, chat, follows, action);
            });
            let rect = row.response.rect;
            if ui.rect_contains_pointer(rect) {
                ui.painter().set(background, egui::Shape::rect_filled(rect, 8, ui.visuals().extreme_bg_color.gamma_multiply(0.5)));
                self.toolbar(ui, rect, chat, action);
            }
        }
        if last.is_none() {
            let text = if search.is_empty() { "No messages here yet. Say hello" } else { "Nothing found" };
            ui.label(RichText::new(text).color(dim(ui)));
        }
    }

    fn message(&self, ui: &mut Ui, chat: &Chat, follows: bool, action: &mut Option<Action>) {
        if let Some(reply) = chat.reply {
            let original = self.history.iter().find(|c| c.id == reply);
            let quote = original.map_or("a deleted message".into(), |c| format!("{}: {}", c.name, c.text.replace('\n', " ")));
            ui.horizontal(|ui| {
                ui.add_space(46.0);
                ui.add(egui::Label::new(RichText::new(format!("↩ {quote}")).small().color(dim(ui))).truncate());
            });
        }
        ui.horizontal_top(|ui| {
            if follows {
                ui.add_space(46.0);
            } else {
                avatar(ui, &chat.name, 38.0, None);
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                if !follows {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&chat.name).strong());
                        ui.label(RichText::new(ago(chat.time)).small().color(dim(ui)));
                    });
                }
                ui.add(egui::Label::new(&chat.text).wrap());
                if chat.edited {
                    ui.label(RichText::new("edited").small().color(dim(ui)));
                }
                if chat.reactions.iter().any(|r| !r.is_empty()) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().button_padding = vec2(8.0, 3.0);
                        for (i, who) in chat.reactions.iter().enumerate().filter(|(_, who)| !who.is_empty()) {
                            let label = format!("{} {}", REACTIONS[i], who.len());
                            if ui.add(egui::Button::new(label).selected(who.contains(&self.me))).clicked() {
                                *action = Some(Action::React(chat.id, i));
                            }
                        }
                    });
                }
            });
        });
    }

    fn toolbar(&self, ui: &mut Ui, row: Rect, chat: &Chat, action: &mut Option<Action>) {
        let mine = chat.author == self.me;
        let width = (REACTIONS.len() + if mine { 3 } else { 1 }) as f32 * 28.0 + 4.0;
        let rect = Rect::from_min_size(pos2(row.right() - width - 6.0, row.top() + (row.height() - 32.0).min(0.0) / 2.0), vec2(width, 32.0));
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
        if mine {
            if icon(&mut ui, "✏", "Edit", None, 26.0).clicked() {
                *action = Some(Action::Edit(chat.id));
            }
            let red = Some(alert(&ui));
            if icon(&mut ui, "🗑", "Delete", red, 26.0).clicked() {
                *action = Some(Action::Delete(chat.id));
            }
        }
    }

    fn composer(&mut self, ui: &mut Ui, env: &Env, room: usize) {
        let target = self.reply.and_then(|id| self.history.iter().find(|c| c.id == id));
        let doing = match (self.editing, target) {
            (Some(_), _) => Some("Editing your message".to_string()),
            (None, Some(chat)) => Some(format!("Replying to {}", chat.name)),
            _ => None,
        };
        if let Some(doing) = doing {
            let cancel = ui.horizontal(|ui| {
                ui.label(RichText::new(doing).small().color(accent(ui)));
                ui.small_button("Cancel").clicked()
            });
            if cancel.inner || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.reply = None;
                if self.editing.take().is_some() {
                    self.drafts[room].clear();
                }
            }
        }
        let hint = format!("Message #{}", self.rooms[room]);
        let edit = egui::TextEdit::singleline(&mut self.drafts[room]).id("draft".into()).hint_text(hint).char_limit(MAX_TEXT);
        let edit = ui.add(edit.margin(Margin::symmetric(16, 13)).desired_width(f32::INFINITY));
        if edit.changed() && self.editing.is_none() && self.typing_sent.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.typing_sent = Some(Instant::now());
            env.net.send(&ClientMsg::Typing { room });
        }
        if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            let text = std::mem::take(&mut self.drafts[room]);
            if !text.trim().is_empty() {
                env.net.send(&match self.editing.take() {
                    Some(id) => ClientMsg::Edit { id, text },
                    None => ClientMsg::Chat { room, text, reply: self.reply.take() },
                });
                self.typing_sent = None;
            }
            edit.request_focus();
        }
        let typing = |p: &&Person| self.typing.get(&p.id).is_some_and(|(r, _)| *r == room);
        let names: Vec<_> = self.people.iter().filter(typing).map(|p| p.name.as_str()).collect();
        let text = match names[..] {
            [] => String::new(),
            [name] => format!("{name} is typing"),
            _ => format!("{} are typing", names.join(", ")),
        };
        ui.add(egui::Label::new(RichText::new(text).small().color(dim(ui))).truncate());
    }

    fn voice_view(&mut self, ui: &mut Ui, env: &Env, room: usize) {
        self.header(ui, format!("🔊 {}", self.voice_rooms[room]), |_, _| {});
        let here = self.voice_room() == Some(room);
        egui::Panel::bottom("call controls").frame(card(ui, 12)).show_separator_line(false).show(ui, |ui| {
            // A centered row needs its width up front.
            let width = if here { 4.0 * 44.0 + 3.0 * 10.0 } else { 130.0 };
            ui.horizontal(|ui| {
                ui.add_space((ui.available_width() - width) / 2.0);
                ui.spacing_mut().item_spacing.x = 10.0;
                if !here {
                    if ui.add(primary(ui, "Join voice").min_size(vec2(130.0, 44.0))).clicked() {
                        self.join_voice(env, room);
                    }
                    return;
                }
                self.mic_buttons(ui, env, 44.0);
                let sharing = self.share.is_some();
                let color = sharing.then(|| live(ui));
                if icon(ui, "🖥", if sharing { "Stop sharing" } else { "Share screen" }, color, 44.0).clicked() {
                    if sharing { self.stop_share(env.net) } else { self.pick_screen(env, &ui.ctx().clone()) }
                }
                let red = Some(alert(ui));
                if icon(ui, "📞", "Leave voice", red, 44.0).clicked() {
                    self.leave_voice(env);
                }
            });
        });
        let frame = Frame::new().outer_margin(Margin::symmetric(0, 8));
        egui::CentralPanel::default().frame(frame).show(ui, |ui| self.tiles(ui, env, room));
    }

    fn tiles(&mut self, ui: &mut Ui, env: &Env, room: usize) {
        let mut shown: Vec<_> = self.people.iter().filter(|p| p.voice == Some(room)).collect();
        if shown.is_empty() {
            ui.centered_and_justified(|ui| ui.label(RichText::new("Nobody is here yet").color(dim(ui))));
            return;
        }
        if let Some(one) = shown.iter().find(|p| Some(p.id) == self.enlarged) {
            shown = vec![one];
        }
        let mut clicked = None;
        for (rect, p) in grid(ui.available_rect_before_wrap(), shown.len()).into_iter().zip(&shown) {
            let tile = ui.interact(rect, ui.id().with(p.id), Sense::click());
            tile.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &p.name));
            if tile.clicked() {
                clicked = Some(p.id);
            }
            let speaking = self.speaking(env, p.id);
            ui.painter().rect_filled(rect, 16, ui.visuals().window_fill);
            if let Some(screen) = self.screens.get(&p.id) {
                let inside = rect.shrink(6.0);
                let size = screen.size_vec2();
                let size = size * (inside.width() / size.x).min(inside.height() / size.y);
                egui::Image::new(screen).corner_radius(10).paint_at(ui, Rect::from_center_size(rect.center(), size));
            } else {
                let size = (rect.height() * 0.4).min(rect.width() * 0.4).min(110.0);
                paint_avatar(ui.painter(), Rect::from_center_size(rect.center(), vec2(size, size)), &p.name, None);
            }
            if speaking || tile.has_focus() {
                let color = if speaking { live(ui) } else { accent(ui) };
                ui.painter().rect_stroke(rect, 16, (2.5, color), egui::StrokeKind::Inside);
            }
            let mark = if p.deaf { " 🎧" } else if p.muted { " 🔇" } else { "" };
            let name = format!("{}{mark}", p.name);
            let text = ui.painter().layout_no_wrap(name, FontId::proportional(14.0), Color32::WHITE);
            let label = Align2::LEFT_BOTTOM.anchor_size(rect.left_bottom() + vec2(12.0, -12.0), text.size() + vec2(16.0, 8.0));
            ui.painter().rect_filled(label, 8, Color32::from_black_alpha(170));
            ui.painter().galley(label.min + vec2(8.0, 4.0), text, Color32::WHITE);
        }
        if clicked.is_some() {
            self.enlarged = if self.enlarged == clicked { None } else { clicked };
        }
    }

    fn picker_window(&mut self, ctx: &egui::Context, env: &Env) {
        if self.picker.is_empty() {
            return;
        }
        let mut chosen = None;
        let modal = egui::Modal::new("picker".into()).show(ctx, |ui| {
            ui.label(RichText::new("Which screen?").size(18.0).strong());
            for (id, label) in &self.picker {
                if ui.button(label).clicked() {
                    chosen = Some(*id);
                }
            }
        });
        if let Some(id) = chosen {
            self.start_share(env, ctx, id);
        } else if modal.should_close() {
            self.picker.clear();
        }
    }
}

fn status_marks(ui: &mut Ui, p: &Person) {
    for (on, glyph, hint) in [(p.deaf, "🎧", "Deafened"), (p.muted, "🔇", "Muted")] {
        if on {
            ui.label(RichText::new(glyph).small().color(alert(ui))).on_hover_text(hint);
        }
    }
    if p.sharing {
        ui.label(RichText::new("🖥").small().color(live(ui))).on_hover_text("Sharing a screen");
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
