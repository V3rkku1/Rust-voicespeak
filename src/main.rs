// Skipped: async UI framework, icon set, theme system, saved settings. egui draws everything.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod net;
mod screen;

use audio::Call;
use eframe::egui::{self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Sense, Stroke, vec2};
use net::{Event, Net};
use screen::Share;
use std::{
    collections::{HashMap, HashSet},
    sync::atomic::Ordering::Relaxed,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use voicespeak::*;

const BACK: Color32 = Color32::from_rgb(20, 17, 19);
const CARD: Color32 = Color32::from_rgb(31, 27, 30);
const RAISED: Color32 = Color32::from_rgb(45, 39, 43);
const TEXT: Color32 = Color32::from_rgb(238, 230, 226);
const DIM: Color32 = Color32::from_rgb(164, 151, 152);
const EMBER: Color32 = Color32::from_rgb(255, 148, 92);
const LIVE: Color32 = Color32::from_rgb(126, 214, 165);
const ALERT: Color32 = Color32::from_rgb(255, 122, 122);

fn main() -> eframe::Result {
    let viewport = egui::ViewportBuilder::default().with_inner_size([1120.0, 720.0]).with_min_inner_size([760.0, 480.0]);
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("Voicespeak", options, Box::new(|cc| {
        style(&cc.egui_ctx);
        Ok(Box::new(App { server: "127.0.0.1:3000".into(), ..Default::default() }))
    }))
}

fn style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 7.0);
        for font in s.text_styles.values_mut() {
            font.size *= 1.12;
        }
        let v = &mut s.visuals;
        v.panel_fill = BACK;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1.0, RAISED);
        v.window_corner_radius = CornerRadius::same(16);
        v.extreme_bg_color = RAISED;
        v.weak_text_color = Some(DIM);
        v.selection.bg_fill = EMBER.gamma_multiply(0.35);
        v.selection.stroke = Stroke::new(1.0, EMBER);
        let w = &mut v.widgets;
        for (state, fill) in [
            (&mut w.noninteractive, CARD),
            (&mut w.inactive, RAISED),
            (&mut w.hovered, Color32::from_rgb(62, 53, 58)),
            (&mut w.active, Color32::from_rgb(76, 64, 70)),
        ] {
            state.weak_bg_fill = fill;
            state.bg_fill = fill;
            state.bg_stroke = Stroke::NONE;
            state.fg_stroke.color = TEXT;
            state.corner_radius = CornerRadius::same(10);
        }
    });
}

#[derive(Default)]
struct App {
    server: String,
    name: String,
    password: String,
    error: String,
    net: Option<Net>,
    session: Option<Session>,
}

struct Session {
    me: u32,
    rooms: Vec<String>,
    history: Vec<Chat>,
    people: Vec<Person>,
    room: usize,
    unread: HashSet<usize>,
    draft: String,
    notice: String,
    call: Option<Call>,
    share: Option<Share>,
    /// Screens to choose from, as id and label.
    picker: Vec<(u32, String)>,
    screens: HashMap<u32, egui::TextureHandle>,
    enlarged: Option<u32>,
}

fn server_url(server: &str) -> String {
    let server = server.trim().trim_end_matches('/');
    let scheme = if server.contains("://") { "" } else { "ws://" };
    format!("{scheme}{server}/ws")
}

/// Plain `ws://` is fine on this computer, but anywhere else the network can read it.
fn is_exposed(server: &str) -> bool {
    let url = server_url(server);
    let Some(host) = url.strip_prefix("ws://") else { return false };
    let host = host.split('/').next().unwrap_or("");
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    !["127.0.0.1", "localhost", "[::1]"].contains(&name)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.receive();
        match (&self.net, &mut self.session) {
            (Some(net), Some(session)) => session.ui(ui, net),
            _ => self.login(ui),
        }
    }
}

impl App {
    fn receive(&mut self) {
        while let Some(event) = self.net.as_ref().and_then(|n| n.events.try_recv().ok()) {
            match (event, &mut self.session) {
                (Event::Msg(ServerMsg::Welcome { id, rooms, history }), _) => {
                    self.error.clear();
                    self.session = Some(Session::new(id, rooms, history));
                }
                (Event::Msg(ServerMsg::Error(text)), _) => self.error = text,
                (Event::Msg(ServerMsg::People(people)), Some(s)) => s.people = people,
                (Event::Msg(ServerMsg::Chat(chat)), Some(s)) => {
                    if chat.room != s.room {
                        s.unread.insert(chat.room);
                    }
                    s.history.push(chat);
                }
                (Event::ShareFailed(text), Some(s)) => {
                    s.notice = text;
                    s.stop_share(self.net.as_ref());
                }
                (Event::Closed(text), _) => {
                    if self.error.is_empty() {
                        self.error = text;
                    }
                    self.session = None;
                    self.net = None;
                }
                _ => {}
            }
        }
    }

    fn login(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() - 400.0).max(0.0) / 2.0);
                Frame::new().fill(CARD).corner_radius(22).inner_margin(32).show(ui, |ui| {
                    ui.set_width(320.0);
                    ui.label(RichText::new("voicespeak").size(30.0).strong().color(EMBER));
                    ui.label(RichText::new("Talk, type, show your screen").color(DIM));
                    ui.add_space(10.0);
                    let mut enter = false;
                    for (label, value, secret) in [
                        ("Server", &mut self.server, false),
                        ("Your name", &mut self.name, false),
                        ("Password", &mut self.password, true),
                    ] {
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            let label = ui.label(RichText::new(label).small().color(DIM));
                            let edit = egui::TextEdit::singleline(value).password(secret).margin(Margin::symmetric(12, 9));
                            let edit = ui.add(edit.desired_width(f32::INFINITY)).labelled_by(label.id);
                            enter |= edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        });
                    }
                    if is_exposed(&self.server) {
                        ui.label(RichText::new("Not encrypted: others on the network can read this. Use wss://").small().color(ALERT));
                    }
                    ui.label(RichText::new(&self.error).color(ALERT));
                    let busy = self.net.is_some();
                    let button = egui::Button::new(RichText::new(if busy { "Connecting" } else { "Enter" }).strong().color(BACK));
                    let name_ok = (1..=MAX_NAME).contains(&self.name.trim().chars().count());
                    let clicked = ui.add_enabled(!busy && name_ok, button.fill(EMBER).min_size(vec2(320.0, 40.0))).clicked();
                    if clicked || (enter && !busy && name_ok) {
                        self.error.clear();
                        let (url, name, password) = (server_url(&self.server), self.name.clone(), self.password.clone());
                        self.net = Some(Net::connect(url, name, password, ui.ctx().clone()));
                    }
                });
            });
        });
    }
}

fn card(margin: i8) -> Frame {
    Frame::new().fill(CARD).corner_radius(16).inner_margin(margin)
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).small().strong().color(DIM));
}

fn avatar(ui: &mut egui::Ui, name: &str, size: f32, ring: bool) {
    const COLORS: [Color32; 6] = [
        Color32::from_rgb(232, 168, 124),
        Color32::from_rgb(148, 196, 182),
        Color32::from_rgb(214, 145, 163),
        Color32::from_rgb(169, 176, 222),
        Color32::from_rgb(217, 196, 119),
        Color32::from_rgb(176, 205, 134),
    ];
    let color = COLORS[name.bytes().map(usize::from).sum::<usize>() % COLORS.len()];
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    ui.painter().rect_filled(rect, size * 0.34, color);
    if ring {
        ui.painter().rect_stroke(rect.expand(2.5), size * 0.4, Stroke::new(2.0, LIVE), egui::StrokeKind::Middle);
    }
    let initial = name.chars().next().unwrap_or('?').to_uppercase().to_string();
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, initial, egui::FontId::proportional(size * 0.52), BACK);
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

impl Session {
    fn new(me: u32, rooms: Vec<String>, history: Vec<Chat>) -> Self {
        Self {
            me,
            rooms,
            history,
            people: vec![],
            room: 0,
            unread: HashSet::new(),
            draft: String::new(),
            notice: String::new(),
            call: None,
            share: None,
            picker: vec![],
            screens: HashMap::new(),
            enlarged: None,
        }
    }

    fn voice_room(&self) -> Option<usize> {
        self.people.iter().find(|p| p.id == self.me)?.voice
    }

    fn join_voice(&mut self, net: &Net, room: usize) {
        self.notice.clear();
        self.stop_share(Some(net));
        if self.call.is_none() {
            match Call::start(net.out.clone(), net.mixer.clone()) {
                Ok(call) => self.call = Some(call),
                Err(e) => {
                    self.notice = format!("Cannot open audio: {e}");
                    return;
                }
            }
        }
        net.send(&ClientMsg::Voice { room: Some(room) });
    }

    fn leave_voice(&mut self, net: &Net) {
        self.stop_share(Some(net));
        self.call = None;
        net.send(&ClientMsg::Voice { room: None });
    }

    fn pick_screen(&mut self, net: &Net, ctx: &egui::Context) {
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
            [(id, _)] => self.start_share(net, ctx, id),
            _ => {}
        }
    }

    fn start_share(&mut self, net: &Net, ctx: &egui::Context, id: u32) {
        self.picker.clear();
        net.send(&ClientMsg::Share { on: true });
        self.share = Some(screen::share(id, net.out.clone(), net.events_tx.clone(), ctx.clone()));
    }

    fn stop_share(&mut self, net: Option<&Net>) {
        self.picker.clear();
        if self.share.take().is_some()
            && let Some(net) = net
        {
            net.send(&ClientMsg::Share { on: false });
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, net: &Net) {
        for (id, image) in net.frames.lock().unwrap().drain() {
            match self.screens.get_mut(&id) {
                Some(texture) => texture.set(image, Default::default()),
                None => {
                    self.screens.insert(id, ui.ctx().load_texture("screen", image, Default::default()));
                }
            }
        }
        let room = self.voice_room();
        self.screens.retain(|id, _| self.people.iter().any(|p| p.id == *id && p.sharing && p.voice == room));
        // Speaking rings follow the audio thread; message ages only need a slow tick.
        ui.ctx().request_repaint_after(Duration::from_millis(if room.is_some() { 150 } else { 30_000 }));

        let gap = Frame::new().fill(BACK).inner_margin(6);
        egui::Panel::left("rooms").frame(gap).resizable(false).show_separator_line(false).exact_size(236.0).show(ui, |ui| {
            self.sidebar(ui, net)
        });
        egui::Panel::right("people").frame(gap).resizable(false).show_separator_line(false).exact_size(190.0).show(ui, |ui| {
            card(14).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                heading(ui, &format!("Online, {}", self.people.len()));
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for p in &self.people {
                        ui.horizontal(|ui| {
                            avatar(ui, &p.name, 28.0, false);
                            let you = if p.id == self.me { " (you)" } else { "" };
                            ui.add(egui::Label::new(format!("{}{you}", p.name)).truncate());
                        });
                    }
                });
            });
        });
        egui::CentralPanel::default().frame(gap).show(ui, |ui| self.room_view(ui, net));
        self.picker_window(ui.ctx().clone(), net);
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, net: &Net) {
        let voice = self.voice_room();
        egui::Panel::bottom("call").frame(Frame::new()).show_separator_line(false).show(ui, |ui| {
            if let Some(mute) = self.call.as_ref().map(|c| c.muted.clone()) {
                let muted = mute.load(Relaxed);
                let mut leave = false;
                card(12).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let place = voice.and_then(|v| self.rooms.get(v)).map_or("Joining", |r| r);
                    ui.label(RichText::new(format!("Talking in {place}")).strong().color(LIVE));
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::new(if muted { "Unmute" } else { "Mute" }).selected(muted)).clicked() {
                            mute.store(!muted, Relaxed);
                        }
                        leave = ui.button(RichText::new("Leave").color(ALERT)).clicked();
                    });
                    let sharing = self.share.is_some();
                    let label = if sharing { "Stop sharing" } else { "Share screen" };
                    let button = egui::Button::new(label).selected(sharing).min_size(vec2(ui.available_width(), 0.0));
                    if ui.add_enabled(voice.is_some(), button).clicked() {
                        if sharing { self.stop_share(Some(net)) } else { self.pick_screen(net, &ui.ctx().clone()) }
                    }
                });
                if leave {
                    self.leave_voice(net);
                }
            }
        });
        egui::CentralPanel::default().frame(Frame::new().outer_margin(Margin { bottom: 8, ..Margin::ZERO })).show(ui, |ui| {
            card(14).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.label(RichText::new("voicespeak").size(22.0).strong().color(EMBER));
                ui.add_space(6.0);
                heading(ui, "Rooms");
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (i, name) in self.rooms.iter().enumerate() {
                        let mut text = RichText::new(name);
                        if self.unread.contains(&i) {
                            text = RichText::new(format!("{name}  •")).strong().color(EMBER);
                        }
                        let row = egui::Button::new((text, egui::Atom::grow()));
                        let row = row.selected(self.room == i).frame_when_inactive(self.room == i).min_size(vec2(ui.available_width(), 34.0));
                        if ui.add(row).clicked() {
                            self.room = i;
                            self.unread.remove(&i);
                        }
                        for p in self.people.iter().filter(|p| p.voice == Some(i)) {
                            ui.horizontal(|ui| {
                                ui.add_space(16.0);
                                avatar(ui, &p.name, 22.0, net.mixer.speaking(p.id));
                                if p.sharing {
                                    ui.label(RichText::new("screen").small().color(LIVE));
                                }
                                ui.add(egui::Label::new(RichText::new(&p.name).color(DIM)).truncate());
                            });
                        }
                    }
                });
            });
        });
    }

    fn room_view(&mut self, ui: &mut egui::Ui, net: &Net) {
        card(14).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(&self.rooms[self.room]).size(20.0).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.voice_room() != Some(self.room) {
                        let label = RichText::new("Join voice").strong().color(BACK);
                        if ui.add(egui::Button::new(label).fill(EMBER)).clicked() {
                            self.join_voice(net, self.room);
                        }
                    }
                });
            });
            if !self.notice.is_empty() {
                ui.label(RichText::new(&self.notice).color(ALERT));
            }
        });
        self.stage(ui);
        egui::Panel::bottom("composer").frame(Frame::new()).show_separator_line(false).show(ui, |ui| {
            let hint = format!("Message {}", self.rooms[self.room]);
            let edit = egui::TextEdit::singleline(&mut self.draft).hint_text(hint).char_limit(MAX_TEXT);
            let edit = ui.add(edit.margin(Margin::symmetric(16, 13)).desired_width(f32::INFINITY));
            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                if !self.draft.trim().is_empty() {
                    net.send(&ClientMsg::Chat { room: self.room, text: std::mem::take(&mut self.draft) });
                }
                edit.request_focus();
            }
        });
        egui::CentralPanel::default().frame(Frame::new().outer_margin(Margin { bottom: 8, ..Margin::ZERO })).show(ui, |ui| {
            card(16).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                let area = egui::ScrollArea::vertical().id_salt(self.room).stick_to_bottom(true).auto_shrink(false);
                area.show(ui, |ui| {
                    let mut last: Option<&Chat> = None;
                    for chat in self.history.iter().filter(|c| c.room == self.room) {
                        // Messages sent close together share one heading.
                        let follows = last.is_some_and(|l| l.name == chat.name && chat.time.saturating_sub(l.time) < 300_000);
                        last = Some(chat);
                        ui.horizontal_top(|ui| {
                            if follows {
                                ui.add_space(46.0);
                            } else {
                                avatar(ui, &chat.name, 38.0, false);
                            }
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 3.0;
                                if !follows {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(&chat.name).strong());
                                        ui.label(RichText::new(ago(chat.time)).small().color(DIM));
                                    });
                                }
                                ui.add(egui::Label::new(&chat.text).wrap());
                            });
                        });
                    }
                    if last.is_none() {
                        ui.label(RichText::new("No messages here yet").color(DIM));
                    }
                });
            });
        });
    }

    fn stage(&mut self, ui: &mut egui::Ui) {
        let mut shown: Vec<_> = self.people.iter().filter_map(|p| Some((p, self.screens.get(&p.id)?))).collect();
        if shown.is_empty() {
            return;
        }
        if shown.iter().any(|(p, _)| Some(p.id) == self.enlarged) {
            shown.retain(|(p, _)| Some(p.id) == self.enlarged);
        }
        let height = ui.available_height() * if shown.len() == 1 { 0.68 } else { 0.5 };
        let mut clicked = None;
        card(10).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            // shortcut: one row, make it a grid when more than about 4 people share at once.
            ui.columns(shown.len(), |columns| {
                for (ui, (person, texture)) in columns.iter_mut().zip(&shown) {
                    ui.vertical_centered(|ui| {
                        let image = egui::Image::new(*texture).max_size(vec2(ui.available_width(), height)).corner_radius(10);
                        let image = ui.add(image.sense(Sense::click())).on_hover_text("Click to enlarge or shrink");
                        if image.clicked() {
                            clicked = Some(person.id);
                        }
                        ui.label(RichText::new(format!("{}'s screen", person.name)).small().color(DIM));
                    });
                }
            });
        });
        if clicked.is_some() {
            self.enlarged = if self.enlarged == clicked { None } else { clicked };
        }
    }

    fn picker_window(&mut self, ctx: egui::Context, net: &Net) {
        if self.picker.is_empty() {
            return;
        }
        let mut chosen = None;
        let modal = egui::Modal::new("picker".into()).show(&ctx, |ui| {
            ui.label(RichText::new("Which screen?").size(18.0).strong());
            for (id, label) in &self.picker {
                if ui.button(label).clicked() {
                    chosen = Some(*id);
                }
            }
        });
        if let Some(id) = chosen {
            self.start_share(net, &ctx, id);
        } else if modal.should_close() {
            self.picker.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_addresses() {
        assert_eq!(server_url(" chat.test:3000/ "), "ws://chat.test:3000/ws");
        assert_eq!(server_url("wss://chat.test"), "wss://chat.test/ws");
        assert!(is_exposed("chat.test") && is_exposed("192.168.0.2:3000"));
        assert!(!is_exposed("wss://chat.test") && !is_exposed("localhost:3000") && !is_exposed("127.0.0.1"));
    }
}
