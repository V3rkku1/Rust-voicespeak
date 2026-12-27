// Skipped: async UI framework, icon files, connections to several servers at once.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod card;
mod emoji;
mod files;
mod host;
mod link;
mod net;
mod peer;
mod screen;
mod session;
mod settings;
mod sound;
mod text;
mod theme;
mod update;
#[cfg(target_os = "linux")]
mod x11;

use audio::Controls;
use eframe::egui::{self, Align, Layout, Margin, RichText, vec2};
use files::Files;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use host::{Direct, Host, Tunnel};
use net::{Event, Net};
use serde::{Deserialize, Serialize};
use session::{Env, Session, Want};
use settings::Settings;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, OnceLock, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};
use voicespeak::*;

const RETRY: Duration = Duration::from_secs(4);

fn main() -> eframe::Result {
    // Everything that uses TLS shares this one.
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("nothing installed one before");
    // An update renames the running program, so ask for its name first.
    let exe = std::env::current_exe().unwrap_or_default();
    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([1180.0, 740.0])
        .with_min_inner_size([860.0, 540.0]);
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let title = "Voicespeak";
    eframe::run_native(
        title,
        options,
        Box::new(|cc| {
            let saved: Saved = cc
                .storage
                .and_then(|s| eframe::get_value(s, "saved"))
                .unwrap_or_default();
            let mut app = App {
                saved,
                exe,
                data: eframe::storage_dir(title).unwrap_or_default(),
                // Missing where the system has no such thing, like Wayland. The focused window still works then.
                hotkeys: GlobalHotKeyManager::new().ok(),
                ..Default::default()
            };
            let controls = app.controls.clone();
            GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
                controls
                    .talk_global
                    .store(e.state == HotKeyState::Pressed, Relaxed);
            }));
            theme::fonts(&cc.egui_ctx);
            app.saved.settings.look.refresh();
            app.saved.settings.apply(&cc.egui_ctx, &app.controls);
            let ctx = cc.egui_ctx.clone();
            card::prepare(app.data.clone(), false, move || ctx.request_repaint());
            if app.saved.settings.update {
                app.look_for_update(&cc.egui_ctx);
            }
            if let Some(last) = app.saved.last {
                app.resume(last, &cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    )
}

/// A server in the list on the left.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Known {
    title: String,
    /// Empty for the server that this app hosts, because its port changes.
    address: String,
    mine: bool,
    name: String,
    /// Logs in without the password, until logging out.
    login: Option<String>,
    /// Of the people and shared screens that the user has adjusted.
    volumes: HashMap<audio::Source, f32>,
}

/// Kept between runs. Passwords are left out because this file is plain text.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    servers: Vec<Known>,
    /// The server that was open last, unless the user left it.
    last: Option<usize>,
    name: String,
    settings: Settings,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Mode {
    #[default]
    Join,
    LogIn,
    Host,
}

#[derive(Default)]
struct App {
    saved: Saved,
    exe: PathBuf,
    data: PathBuf,
    mode: Mode,
    link: String,
    password: String,
    error: String,
    controls: Arc<Controls>,
    host: Option<Host>,
    net: Option<Net>,
    /// The server that `net` belongs to.
    server: Option<Known>,
    session: Option<Session>,
    /// When to connect to `saved.last` again after losing it.
    retry: Option<Instant>,
    settings: Option<settings::Window>,
    inviting: bool,
    copied: Option<Instant>,
    /// The version that runs after a restart.
    updated: Arc<OnceLock<String>>,
    hide_update: bool,
    hotkeys: Option<GlobalHotKeyManager>,
    /// The push-to-talk key, held only during a call because no other program gets it meanwhile.
    talk_key: Option<HotKey>,
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.receive(ui.ctx());
        if self.retry.is_some_and(|at| at <= Instant::now()) {
            self.retry = None;
            if let Some(last) = self.saved.last {
                self.resume(last, ui.ctx());
            }
        }
        self.rail(ui);
        match (&self.net, &mut self.session) {
            (Some(net), Some(session)) => {
                let env = Env {
                    net,
                    settings: &self.saved.settings,
                    controls: &self.controls,
                    mine: self.server.as_ref().is_some_and(|s| s.mine),
                };
                session.ui(ui, &env);
                for want in std::mem::take(&mut session.wants) {
                    self.fulfil(want);
                }
            }
            _ => self.login(ui),
        }
        self.settings_window(ui.ctx());
        self.invite_window(ui.ctx());
        self.update_window(ui.ctx());
        self.push_to_talk(ui.ctx());
        if let Some(session) = &mut self.session {
            session.toast(ui.ctx());
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "saved", &self.saved);
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        // Closes the router's port and the tunnel.
        self.host = None;
    }

    fn auto_save_interval(&self) -> Duration {
        Duration::from_secs(5)
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }
}

impl App {
    fn look_for_update(&self, ctx: &egui::Context) {
        let (updated, ctx) = (self.updated.clone(), ctx.clone());
        std::thread::spawn(move || match update::update() {
            Ok(Some(version)) => {
                let _ = updated.set(version);
                ctx.request_repaint();
            }
            Ok(None) => {}
            // Being offline or having no release yet is nothing to bother anyone with.
            Err(e) => eprintln!("No update: {e}"),
        });
    }

    fn connect(&mut self, server: Known, enter: &ClientMsg, ctx: &egui::Context) {
        let address = match &self.host {
            Some(host) if server.mine => host.address.clone(),
            _ => server.address.clone(),
        };
        self.server = Some(server);
        self.net = Some(Net::connect(address, enter, ctx.clone()));
    }

    fn start_host(&mut self, ctx: &egui::Context) -> bool {
        if self.host.is_none() {
            let ctx = ctx.clone();
            match Host::start(&self.data.join("server"), move || ctx.request_repaint()) {
                Ok(host) => self.host = Some(host),
                Err(e) => self.error = e.to_string(),
            }
        }
        self.host.is_some()
    }

    /// Goes to a server from the list, without a password if possible.
    fn resume(&mut self, index: usize, ctx: &egui::Context) {
        self.disconnect();
        let Some(server) = self.saved.servers.get(index).cloned() else {
            self.saved.last = None;
            return;
        };
        self.saved.last = Some(index);
        self.saved.name = server.name.clone();
        self.mode = if server.mine { Mode::Host } else { Mode::LogIn };
        self.link = server.address.clone();
        if server.mine && !self.start_host(ctx) {
            return;
        }
        if let Some(token) = server.login.clone() {
            self.connect(server, &ClientMsg::Resume { token }, ctx);
        }
    }

    fn receive(&mut self, ctx: &egui::Context) {
        while let Some(event) = self.net.as_ref().and_then(|n| n.events.try_recv().ok()) {
            match (event, &mut self.session, &self.net) {
                (
                    Event::Msg(ServerMsg::Welcome {
                        id,
                        token,
                        login,
                        server,
                        rooms,
                        dms,
                        unread,
                        mentions,
                    }),
                    _,
                    Some(net),
                ) => {
                    self.error.clear();
                    self.password.clear();
                    let mut known = self.server.take().unwrap_or_default();
                    if let Some(host) = self.host.as_mut().filter(|_| known.mine) {
                        host.empty = false;
                    }
                    known.title = server.name.clone();
                    known.login = login.or(known.login);
                    let url = net.url.get().cloned().unwrap_or_default();
                    let files = Files::new(
                        &known.address,
                        &url,
                        token,
                        net.out.clone(),
                        net.events_tx.clone(),
                        ctx.clone(),
                    );
                    let session = Session::new(id, server, files, rooms, dms, unread, mentions);
                    session.send_mic(&Env {
                        net,
                        settings: &self.saved.settings,
                        controls: &self.controls,
                        mine: known.mine,
                    });
                    self.session = Some(session);
                    let same = |k: &Known| k.mine == known.mine && k.address == known.address;
                    let index = self.saved.servers.iter().position(same);
                    let index = index.unwrap_or(self.saved.servers.len());
                    match self.saved.servers.get_mut(index) {
                        Some(old) => {
                            known.volumes = std::mem::take(&mut old.volumes);
                            *old = known.clone();
                        }
                        None => self.saved.servers.push(known.clone()),
                    }
                    for (source, volume) in &known.volumes {
                        net.mixer.set_volume(*source, *volume);
                    }
                    self.saved.last = Some(index);
                    self.server = Some(known);
                }
                (Event::Msg(ServerMsg::Error(text)), ..) => {
                    // A refusal does not go away by trying again.
                    if let Some(server) =
                        self.saved.last.and_then(|i| self.saved.servers.get_mut(i))
                        && self.session.is_none()
                    {
                        server.login = None;
                    }
                    self.error = text;
                }
                (Event::Msg(msg), Some(s), _) => {
                    let from_others = matches!(&msg, ServerMsg::Chat(c) if c.author != s.me);
                    let flash = self.saved.settings.flash && !s.quiet();
                    if from_others && flash && !ctx.input(|i| i.focused) {
                        let attention = egui::UserAttentionType::Informational;
                        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                            attention,
                        ));
                    }
                    if let (ServerMsg::Server(server), Some(i)) = (&msg, self.saved.last)
                        && let Some(known) = self.saved.servers.get_mut(i)
                    {
                        known.title = server.name.clone();
                    }
                    let sound = s.sound_for(&msg, ctx.input(|i| i.focused));
                    s.receive(msg);
                    if let Some(notes) = sound {
                        self.chime(notes);
                    }
                }
                (Event::ShareFailed(text), Some(s), Some(net)) => {
                    s.stop_share(net);
                    s.notice(text);
                }
                (Event::Notice(text), Some(s), _) => s.notice(text),
                (Event::Picked(path), Some(s), _) => {
                    s.attach(path);
                    ctx.memory_mut(|m| m.request_focus("draft".into()));
                }
                (Event::PickedAvatar(path), Some(s), _) => s.files.set_avatar(path),
                (Event::Closed(text), ..) => {
                    // Without a refusal the connection was lost, or the server is not up yet.
                    let known = self.server.as_ref().is_some_and(|s| s.login.is_some());
                    if self.error.is_empty() && known {
                        self.retry = Some(Instant::now() + RETRY);
                        ctx.request_repaint_after(RETRY);
                    }
                    if self.error.is_empty() {
                        self.error = text;
                    }
                    self.session = None;
                    self.net = None;
                    self.settings = None;
                    self.inviting = false;
                }
                _ => {}
            }
        }
    }

    fn fulfil(&mut self, want: Want) {
        match want {
            Want::Settings => {
                self.settings = Some(settings::Window::new(
                    &self.saved.name,
                    self.session.as_ref().and_then(Session::me),
                    self.saved.settings.screen,
                ))
            }
            Want::Rename(name) => self.rename(name),
            Want::Chime(notes) => self.chime(notes),
            Want::Invite => self.inviting = true,
            Want::Quality(quality) => {
                self.saved.settings.screen = quality;
                card::WANTED.store(quality.card, Relaxed);
            }
            Want::Volume(source, volume) => {
                if let Some(net) = &self.net {
                    net.mixer.set_volume(source, volume);
                }
                let last = self.saved.last;
                if let Some(known) = last.and_then(|i| self.saved.servers.get_mut(i)) {
                    known.volumes.insert(source, volume);
                }
            }
            Want::StopHosting => self.stop_hosting(),
            Want::LogOut => self.log_out(),
        }
    }

    fn rename(&mut self, name: String) {
        self.saved.name = name.clone();
        if let Some(known) = self.saved.last.and_then(|i| self.saved.servers.get_mut(i)) {
            known.name = name.clone();
        }
        if let Some(net) = &self.net {
            net.send(&ClientMsg::Rename { name });
        }
    }

    fn chime(&self, notes: &'static [f32]) {
        let s = &self.saved.settings;
        if s.sounds {
            audio::chime(notes, s.speakers.clone(), s.volume);
        }
    }

    fn stop_hosting(&mut self) {
        if self.server.as_ref().is_some_and(|s| s.mine) {
            self.disconnect();
            self.saved.last = None;
            self.mode = Mode::Host;
        }
        self.inviting = false;
        self.host = None;
    }

    fn log_out(&mut self) {
        if let Some(server) = self.saved.last.and_then(|i| self.saved.servers.get_mut(i))
            && let (Some(token), Some(net)) = (server.login.take(), &self.net)
        {
            net.send(&ClientMsg::LogOut { token });
        }
        self.saved.last = None;
        self.disconnect();
    }

    fn disconnect(&mut self) {
        self.session = None;
        self.net = None;
        self.server = None;
        self.settings = None;
        self.inviting = false;
        self.retry = None;
        self.error.clear();
    }

    fn push_to_talk(&mut self, ctx: &egui::Context) {
        let settings = &self.saved.settings;
        let in_call = self.session.as_ref().is_some_and(|s| s.in_call());
        let wanted = (in_call && settings.push_to_talk)
            .then(|| settings.talk_key.parse().ok())
            .flatten();
        if wanted != self.talk_key
            && let Some(hotkeys) = &self.hotkeys
        {
            if let Some(old) = self.talk_key {
                let _ = hotkeys.unregister(old);
            }
            self.controls.talk_global.store(false, Relaxed);
            if let (Some(new), Some(session)) = (wanted, &mut self.session)
                && hotkeys.register(new).is_err()
            {
                session.notice(
                    "Another program uses the push-to-talk key, so it works only in this window",
                );
            }
            self.talk_key = wanted;
        }
        let key = egui::Key::from_name(&settings.talk_key);
        let down = ctx.input(|i| i.focused && key.is_some_and(|k| i.key_down(k)));
        self.controls.talk_focused.store(down, Relaxed);
    }

    /// The list of servers along the left edge.
    fn rail(&mut self, ui: &mut egui::Ui) {
        if self.saved.servers.is_empty() {
            return;
        }
        let frame = egui::Frame::new()
            .fill(ui.visuals().panel_fill)
            .inner_margin(Margin::symmetric(12, 12));
        let (mut open, mut remove, mut add) = (None, None, false);
        let current = self
            .saved
            .last
            .filter(|_| self.net.is_some() || self.retry.is_some());
        egui::Panel::left("rail")
            .frame(frame)
            .resizable(false)
            .show_separator_line(false)
            .exact_size(72.0)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                for (i, server) in self.saved.servers.iter().enumerate() {
                    let here = current == Some(i);
                    let hint = if server.mine && self.host.is_some() {
                        format!("{} (you are hosting)", server.title)
                    } else {
                        server.title.clone()
                    };
                    let button = theme::server(ui, &server.title, &hint, here);
                    if server.mine && self.host.is_some() {
                        let dot = button.rect.right_bottom() - vec2(5.0, 5.0);
                        ui.painter()
                            .circle_filled(dot, 7.0, ui.visuals().panel_fill);
                        ui.painter().circle_filled(dot, 5.0, theme::live(ui));
                    }
                    if button.clicked() && !here {
                        open = Some(i);
                    }
                    button.context_menu(|ui| {
                        if ui.button("Remove from this list").clicked() {
                            remove = Some(i);
                            ui.close();
                        }
                    });
                }
                let green = Some(theme::live(ui));
                add = theme::icon(ui, "+", "Join or host another server", green, 48.0).clicked();
            });
        if add {
            self.disconnect();
            self.saved.last = None;
            self.link.clear();
            self.mode = Mode::Join;
        }
        if let Some(i) = remove {
            if self.saved.servers[i].mine {
                self.stop_hosting();
            }
            if self.saved.last == Some(i) {
                self.log_out();
            }
            self.saved.servers.remove(i);
            self.saved.last = self.saved.last.map(|l| if l > i { l - 1 } else { l });
        }
        if let Some(i) = open {
            self.resume(i, ui.ctx());
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let (Some(window), Some(net), Some(session)) =
            (&mut self.settings, &self.net, &mut self.session)
        else {
            return;
        };
        let before = self.saved.settings.clone();
        let in_call = session.in_call();
        let outcome = window.ui(ctx, &mut self.saved.settings, &self.controls, in_call);
        let now = &self.saved.settings;
        if *now != before {
            now.apply(ctx, &self.controls);
        }
        let env = Env {
            net,
            settings: now,
            controls: &self.controls,
            mine: false,
        };
        if in_call && (&now.mic, &now.speakers) != (&before.mic, &before.speakers) {
            session.reopen_audio(&env);
        }
        // A slider changes many times a second, so wait until it is let go.
        if now.screen != window.screen && !ctx.egui_is_using_pointer() {
            window.screen = now.screen;
            session.restart_share(&env, ctx);
        }
        if let Some([old, new]) = outcome.change_password {
            net.send(&ClientMsg::ChangePassword { old, new });
        }
        if let Some(text) = outcome.status {
            net.send(&ClientMsg::SetStatus { text });
        }
        if let Some((bio, color)) = outcome.profile {
            net.send(&ClientMsg::SetProfile { bio, color });
        }
        match outcome.picture {
            Some(true) => session.files.pick_avatar(),
            Some(false) => net.send(&ClientMsg::SetAvatar { file: None }),
            None => {}
        }
        if outcome.close {
            self.settings = None;
        }
        if let Some(name) = outcome.rename {
            self.rename(name);
        }
        if outcome.log_out {
            self.log_out();
        }
    }

    fn update_window(&mut self, ctx: &egui::Context) {
        let Some(version) = self.updated.get().filter(|_| !self.hide_update) else {
            return;
        };
        let area = egui::Area::new("update".into())
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, vec2(-16.0, -16.0));
        area.show(ctx, |ui| {
            theme::card(ui, 14)
                .stroke((1.0, theme::accent(ui)))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(format!("Version {version} is ready"));
                        if ui.add(theme::primary(ui, "Restart")).clicked() {
                            // The new one needs the port.
                            self.host = None;
                            match update::restart(&self.exe) {
                                Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                                Err(e) => self.error = e.to_string(),
                            }
                        }
                        self.hide_update |= ui.button("Later").clicked();
                    });
                });
        });
    }

    fn invite_window(&mut self, ctx: &egui::Context) {
        let (true, Some(session), Some(net), Some(server)) =
            (self.inviting, &self.session, &self.net, &self.server)
        else {
            return;
        };
        let host = self.host.as_ref().filter(|_| server.mine);
        let address = match host {
            Some(host) => host.public_address(),
            None => Some(server.address.clone()),
        };
        let mut stop = false;
        let modal = egui::Modal::new("invite".into()).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.label(theme::bold("Invite friends").size(20.0));
            ui.label("Send this link. They paste it into Voicespeak and pick a name.");
            if let Some(address) = address {
                let link = format!("{address}/{}", session.server.invite);
                let mut shown = link.as_str();
                ui.horizontal(|ui| {
                    let edit = egui::TextEdit::singleline(&mut shown)
                        .desired_width(330.0)
                        .background_color(ui.visuals().extreme_bg_color)
                        .margin(Margin::symmetric(12, 9));
                    ui.add(edit);
                    let copied = self.copied.is_some_and(|t| t.elapsed().as_secs() < 3);
                    let copy = theme::primary(ui, if copied { "Copied" } else { "Copy" });
                    if ui.add_sized(vec2(84.0, 36.0), copy).clicked() {
                        ctx.copy_text(link.clone());
                        self.copied = Some(Instant::now());
                    }
                });
            } else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Opening a way in through your router");
                });
            }
            if let Some(host) = host {
                ui.add_space(4.0);
                reach(ui, host);
            }
            if session.may(MANAGE_INVITE) {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Make a new link").clicked() {
                        net.send(&ClientMsg::NewInvite);
                    }
                    let hint = "The old link stops working for new people.";
                    ui.label(RichText::new(hint).small().color(theme::dim(ui)));
                });
            }
            ui.separator();
            ui.horizontal(|ui| {
                if host.is_some() {
                    let label = RichText::new("Stop hosting").color(theme::alert(ui));
                    stop = ui.button(label).clicked();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.button("Done").clicked()
                })
                .inner
            })
            .inner
        });
        if modal.inner || modal.should_close() {
            self.inviting = false;
        }
        if stop {
            self.stop_hosting();
        }
    }

    fn login(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() - 500.0).max(0.0) / 2.0);
                theme::card(ui, 32).show(ui, |ui| {
                    ui.set_width(360.0);
                    let title = theme::bold("voicespeak").size(28.0);
                    ui.label(title.color(theme::accent(ui)));
                    if self.retry.is_some() || (self.net.is_some() && self.password.is_empty()) {
                        self.waiting(ui);
                    } else {
                        self.form(ui);
                    }
                });
            });
        });
    }

    fn waiting(&mut self, ui: &mut egui::Ui) {
        let server = self.saved.last.and_then(|i| self.saved.servers.get(i));
        let title = server.map_or("the server", |s| &s.title);
        ui.label(format!("Connecting to {title}"));
        ui.add_space(8.0);
        ui.spinner();
        ui.label(RichText::new(&self.error).small().color(theme::dim(ui)));
        if ui.button("Cancel").clicked() {
            self.disconnect();
            self.saved.last = None;
        }
    }

    fn form(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Talk, type, show your screen").color(theme::dim(ui)));
        ui.add_space(8.0);
        ui.columns(3, |columns| {
            let modes = [
                (Mode::Join, "Join"),
                (Mode::LogIn, "Log in"),
                (Mode::Host, "Host"),
            ];
            for (ui, (mode, label)) in columns.iter_mut().zip(modes) {
                let tab = egui::Button::new((egui::Atom::grow(), label, egui::Atom::grow()));
                let tab = tab
                    .selected(self.mode == mode)
                    .min_size(vec2(ui.available_width(), 34.0));
                if ui.add(tab).clicked() {
                    self.mode = mode;
                    self.error.clear();
                }
            }
        });
        let hint = match self.mode {
            Mode::Join => "Paste an invite link and choose a name and password.",
            Mode::LogIn => "For a server where you have an account.",
            Mode::Host => {
                "Your own server on this computer, free and in one click. It runs while this app is open."
            }
        };
        ui.label(RichText::new(hint).small().color(theme::dim(ui)));
        let mut enter = false;
        let fields = [
            ("Invite link", &mut self.link, false),
            ("Your name", &mut self.saved.name, false),
            ("Password", &mut self.password, true),
        ];
        for (label, value, secret) in fields.into_iter().skip((self.mode == Mode::Host) as usize) {
            let label = match (self.mode, label) {
                (Mode::LogIn, "Invite link") => "Invite link or server address",
                (_, label) => label,
            };
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                let label = ui.label(theme::bold(label).small().color(theme::dim(ui)));
                let edit = egui::TextEdit::singleline(value)
                    .password(secret)
                    .margin(Margin::symmetric(12, 9));
                let edit = ui
                    .add(edit.desired_width(f32::INFINITY))
                    .labelled_by(label.id);
                enter |= edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            });
        }
        let (address, code) = link::split(&self.link);
        if self.mode != Mode::Host && link::is_exposed(&address) {
            let warning =
                "Not encrypted: others on the network can read this. Use a wss:// address";
            ui.label(RichText::new(warning).small().color(theme::alert(ui)));
        }
        ui.label(RichText::new(&self.error).color(theme::alert(ui)));
        let busy = self.net.is_some();
        let label = match self.mode {
            _ if busy => "Connecting",
            Mode::Join => "Join",
            Mode::LogIn => "Log in",
            Mode::Host => "Start hosting",
        };
        let name = self.saved.name.trim().to_string();
        let ready = !busy
            && (1..=MAX_NAME).contains(&name.chars().count())
            && !self.password.is_empty()
            && (self.mode == Mode::Host || !self.link.trim().is_empty());
        let button = theme::primary(ui, label);
        let clicked = ui
            .add_enabled_ui(ready, |ui| {
                ui.add_sized(vec2(360.0, 40.0), button).clicked()
            })
            .inner;
        if !clicked && !(enter && ready) {
            return;
        }
        self.error.clear();
        let password = self.password.clone();
        let mut server = Known {
            name: name.clone(),
            ..Default::default()
        };
        let enter = match (self.mode, code) {
            (Mode::Host, _) => {
                if password.chars().count() < MIN_PASSWORD {
                    self.error = format!("Passwords have at least {MIN_PASSWORD} characters");
                    return;
                }
                if !self.start_host(ui.ctx()) {
                    return;
                }
                server.mine = true;
                match &self.host {
                    Some(host) if host.empty => ClientMsg::Register {
                        name,
                        password,
                        invite: host.invite.clone(),
                    },
                    _ => ClientMsg::Login { name, password },
                }
            }
            (Mode::LogIn, _) => ClientMsg::Login { name, password },
            (Mode::Join, Some(invite)) => ClientMsg::Register {
                name,
                password,
                invite,
            },
            (Mode::Join, None) => {
                self.error = "That link is incomplete. Ask for the whole invite link".into();
                return;
            }
        };
        if !server.mine {
            server.address = address;
        }
        self.connect(server, &enter, ui.ctx());
    }
}

/// How friends reach the server on this computer, and what can be done about it.
fn reach(ui: &mut egui::Ui, host: &Host) {
    let note = |ui: &mut egui::Ui, text: &str| {
        ui.label(RichText::new(text).small().color(theme::dim(ui)));
    };
    let ctx = ui.ctx().clone();
    let (direct, peer, tunnel) = host.state();
    match &tunnel {
        Tunnel::Open(_) => {
            ui.label(RichText::new("• Open through Cloudflare").color(theme::live(ui)));
            note(
                ui,
                "Your IP address stays hidden, but Cloudflare carries the traffic and could read it. The link changes every time you start hosting.",
            );
            if ui.button("Close the tunnel").clicked() {
                host.close_tunnel();
            }
            return;
        }
        Tunnel::Starting(step) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(*step);
                if ui.button("Cancel").clicked() {
                    host.close_tunnel();
                }
            });
            return;
        }
        Tunnel::Failed(error) => {
            ui.label(RichText::new(error).color(theme::alert(ui)));
        }
        Tunnel::Off => {}
    }
    let label = match &direct {
        Direct::Checking => return,
        Direct::Open(_) => {
            ui.label(RichText::new("• Open to the internet").color(theme::live(ui)));
            note(
                ui,
                "Friends connect straight to this computer, encrypted. The link contains your IP address, so share it only with people you trust.",
            );
            "Hide my address with a free tunnel"
        }
        Direct::Local(_, why) if peer => {
            ui.label(RichText::new("• Open to the internet").color(theme::live(ui)));
            note(ui, why);
            note(
                ui,
                "Friends get through anyway: straight to this computer where the routers allow it, otherwise over a free relay, which can be slow for screens. It is encrypted either way. Share the link only with people you trust, because it leads to your IP address.",
            );
            "Hide my address with a free tunnel"
        }
        Direct::Local(_, why) => {
            let text = "This link works only in your own network";
            ui.label(RichText::new(text).color(theme::alert(ui)));
            note(ui, why);
            "Open to the internet with a free tunnel"
        }
    };
    if ui.button(label).clicked() {
        host.open_tunnel(move || ctx.request_repaint());
    }
    note(
        ui,
        "The tunnel uses Cloudflare's program cloudflared, which is downloaded once (about 40 MB).",
    );
}
