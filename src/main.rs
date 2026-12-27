// Skipped: async UI framework, icon files, a central place for accounts and friends.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod account;
mod audio;
mod card;
mod clip;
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
mod start;
mod text;
mod theme;
mod update;
#[cfg(target_os = "linux")]
mod x11;

use account::Account;
use audio::Controls;
use eframe::egui::{self, Align, Layout, Margin, RichText, TextureHandle, vec2};
use files::Files;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use host::{Direct, Host, Tunnel};
use net::{Event, Net};
use serde::{Deserialize, Serialize};
use session::{Env, Quiet, Session, Want};
use settings::Settings;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, OnceLock, atomic::Ordering::Relaxed, mpsc},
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
            // Those who come from a version without accounts have everything that the first start asks for.
            if Account::exists(&app.data) || !app.saved.servers.is_empty() {
                app.open_account(&cc.egui_ctx);
            }
            app.saved.last.take_if(|l| *l >= app.saved.servers.len());
            for i in 0..app.saved.servers.len() {
                app.connections.push(Connection::default());
                // Up to version 0.5 the own server ran again only if it was open last.
                app.saved.servers[i].hosting |= app.saved.last == Some(i);
                app.connect(i, &cc.egui_ctx);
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
    /// The user wants the own server to run.
    hosting: bool,
    name: String,
    /// Logs in without the password.
    login: Option<String>,
    /// What the password there is made from, see `account.rs`. Missing where the user chose one.
    identity: Option<String>,
    /// Of the people and shared screens that the user has adjusted.
    volumes: HashMap<audio::Source, f32>,
    quiet: Quiet,
}

/// Kept between runs. Passwords are left out because this file is plain text.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    servers: Vec<Known>,
    /// The server that is on screen.
    last: Option<usize>,
    /// The user's name, their words about themselves, and the color of their profile. New servers get all of it.
    name: String,
    bio: String,
    color: u32,
    settings: Settings,
}

/// The connection to a server in the list.
#[derive(Default)]
struct Connection {
    net: Option<Net>,
    session: Option<Session>,
    /// When to connect again after losing it.
    retry: Option<Instant>,
    error: String,
}

#[derive(Default)]
struct App {
    saved: Saved,
    exe: PathBuf,
    data: PathBuf,
    /// Missing until the first start is done.
    account: Option<Account>,
    face: Option<TextureHandle>,
    start: start::Form,
    /// A chosen picture, and a name if one came with it.
    faces: Option<mpsc::Receiver<start::Face>>,
    controls: Arc<Controls>,
    host: Option<Host>,
    /// One for each of `saved.servers`.
    connections: Vec<Connection>,
    /// A server that is not in the list yet.
    joining: Option<(Known, Net)>,
    /// What the servers know of the microphone: whether it is off, and the speakers too.
    mic: (bool, bool),
    settings: Option<settings::Window>,
    inviting: bool,
    /// The server that gets a new address, and what is typed for it.
    moving: Option<(usize, String)>,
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
        let ctx = ui.ctx().clone();
        self.receive(&ctx);
        self.receive_face(&ctx);
        self.update_window(&ctx);
        if self.account.is_none() {
            return self.first_start(ui);
        }
        self.keep_calls(&ctx);
        self.rail(ui);
        match self.saved.last {
            Some(i) if self.connections[i].session.is_some() => self.show_session(ui, i),
            Some(i) => self.offline(ui, i),
            None if self.start.friends => self.friends(ui),
            None => self.home(ui),
        }
        // Backwards, because leaving a server takes it off the list.
        for i in (0..self.connections.len()).rev() {
            let session = self.connections[i].session.as_mut();
            for want in session.map_or(vec![], |s| std::mem::take(&mut s.wants)) {
                self.fulfil(i, want, &ctx);
            }
        }
        self.settings_window(&ctx);
        self.invite_window(&ctx);
        self.moving_window(&ctx);
        self.push_to_talk(&ctx);
        if let Some(session) = self.session() {
            session.toast(&ctx);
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

    /// The one on screen.
    fn session(&mut self) -> Option<&mut Session> {
        self.connections[self.saved.last?].session.as_mut()
    }

    /// The server that the user talks on. There is one at most.
    fn call(&self) -> Option<usize> {
        let in_call = |c: &Connection| c.session.as_ref().is_some_and(Session::in_call);
        self.connections.iter().position(in_call)
    }

    fn send_all(&self, msg: &ClientMsg) {
        let connected = self.connections.iter().filter(|c| c.session.is_some());
        connected
            .filter_map(|c| c.net.as_ref())
            .for_each(|n| n.send(msg));
    }

    fn start_host(&mut self, ctx: &egui::Context) -> Result<&Host, String> {
        if self.host.is_none() {
            let ctx = ctx.clone();
            let host = Host::start(&self.data.join("server"), move || ctx.request_repaint());
            self.host = Some(host.map_err(|e| e.to_string())?);
        }
        Ok(self.host.as_ref().expect("it was just started"))
    }

    /// Where the server is right now. Starts it if it is the own one.
    fn address_of(&mut self, server: &Known, ctx: &egui::Context) -> Result<String, String> {
        match server.mine {
            true => self.start_host(ctx).map(|h| h.address.clone()),
            false => Ok(server.address.clone()),
        }
    }

    /// Connects to a server from the list, unless it takes a password that only the user knows.
    fn connect(&mut self, i: usize, ctx: &egui::Context) {
        let server = &self.saved.servers[i];
        let enter = match (&server.login, &server.identity, &self.account) {
            (Some(token), ..) => Some(ClientMsg::Resume {
                token: token.clone(),
            }),
            (None, Some(identity), Some(account)) => Some(ClientMsg::Login {
                name: server.name.clone(),
                password: account.password(identity),
            }),
            _ => None,
        };
        self.enter(i, enter, ctx);
    }

    fn enter(&mut self, i: usize, enter: Option<ClientMsg>, ctx: &egui::Context) {
        self.connections[i] = Connection::default();
        let server = self.saved.servers[i].clone();
        if server.mine && !server.hosting {
            return;
        }
        match (self.address_of(&server, ctx), enter) {
            (Ok(address), Some(enter)) => {
                self.connections[i].net = Some(Net::connect(address, &enter, ctx.clone()));
            }
            (Ok(_), None) => {}
            (Err(e), _) => self.connections[i].error = e,
        }
    }

    fn receive(&mut self, ctx: &egui::Context) {
        while let Some(event) = self
            .joining
            .as_ref()
            .and_then(|(_, net)| net.events.try_recv().ok())
        {
            match event {
                Event::Msg(msg @ ServerMsg::Welcome { .. }) => {
                    let (known, net) = self.joining.take().expect("it sent this");
                    let i = self.add(known, net);
                    self.event(i, Event::Msg(msg), ctx);
                    self.introduce(i);
                }
                Event::Msg(ServerMsg::Error(text)) => self.start.error = text,
                Event::Closed(text) => {
                    self.joining = None;
                    if self.start.error.is_empty() {
                        self.start.error = text;
                    }
                }
                _ => {}
            }
        }
        for i in 0..self.connections.len() {
            while let Some(event) = self.connections[i]
                .net
                .as_ref()
                .and_then(|n| n.events.try_recv().ok())
            {
                self.event(i, event, ctx);
            }
            let retry = self.connections[i].retry;
            if retry.is_some_and(|at| at <= Instant::now()) {
                self.connect(i, ctx);
            }
        }
    }

    /// Puts a server that let the user in into the list, or finds it there, and shows it.
    fn add(&mut self, known: Known, net: Net) -> usize {
        let same = |k: &Known| {
            k.mine == known.mine && link::identity(&k.address) == link::identity(&known.address)
        };
        let i = match self.saved.servers.iter().position(same) {
            Some(i) => {
                let old = &mut self.saved.servers[i];
                (old.name, old.address) = (known.name, known.address);
                (old.identity, old.hosting) = (known.identity, known.hosting);
                i
            }
            None => {
                self.saved.servers.push(known);
                self.connections.push(Connection::default());
                self.connections.len() - 1
            }
        };
        self.connections[i] = Connection {
            net: Some(net),
            ..Default::default()
        };
        self.start = start::Form::default();
        self.saved.last = Some(i);
        i
    }

    /// Gives a server that the user came to with their account their picture and profile.
    fn introduce(&self, i: usize) {
        let (known, c) = (&self.saved.servers[i], &self.connections[i]);
        let (Some(net), Some(session), Some(_)) = (&c.net, &c.session, &known.identity) else {
            return;
        };
        if let Ok(picture) = std::fs::read(account::picture_file(&self.data)) {
            session
                .files
                .set_picture(picture, |file| ClientMsg::SetAvatar { file });
        }
        if !self.saved.bio.is_empty() || self.saved.color != 0 {
            let (bio, color) = (self.saved.bio.clone(), self.saved.color);
            net.send(&ClientMsg::SetProfile { bio, color });
        }
    }

    fn event(&mut self, i: usize, event: Event, ctx: &egui::Context) {
        let focused = ctx.input(|i| i.focused);
        let seen = focused && self.saved.last == Some(i);
        let (known, c) = (&mut self.saved.servers[i], &mut self.connections[i]);
        match (event, &mut c.session, &c.net) {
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
                if let Some(host) = self.host.as_mut().filter(|_| known.mine) {
                    host.empty = false;
                }
                known.title = server.name.clone();
                known.login = login.or(known.login.take());
                let url = net.url.get().cloned().unwrap_or_default();
                let files = Files::new(
                    &known.address,
                    &url,
                    token,
                    net.out.clone(),
                    net.events_tx.clone(),
                    ctx.clone(),
                );
                let mut session = Session::new(id, server, files, rooms, dms, unread, mentions);
                session.quiet = known.quiet.clone();
                let (muted, deaf) = self.mic;
                net.send(&ClientMsg::Mic { muted, deaf });
                for (source, volume) in &known.volumes {
                    net.mixer.set_volume(*source, *volume);
                }
                c.session = Some(session);
                c.error.clear();
            }
            (Event::Msg(ServerMsg::Error(text)), session, _) => {
                // An old login does not get better by trying again, but the account may still be good.
                let old = session.is_none() && known.login.take().is_some();
                match old && known.identity.is_some() {
                    true => c.retry = Some(Instant::now()),
                    false => c.error = text,
                }
            }
            (Event::Msg(msg), Some(s), _) => {
                let sound = s.sound_for(&msg, seen);
                if sound.is_some() && self.saved.settings.flash && !focused {
                    let attention = egui::UserAttentionType::Informational;
                    let attention = egui::ViewportCommand::RequestUserAttention(attention);
                    ctx.send_viewport_cmd(attention);
                }
                if let ServerMsg::Server(server) = &msg {
                    known.title = server.name.clone();
                }
                s.receive(msg);
                // It may have been changed on another computer, and logging in takes the right one.
                if let Some(me) = s.me().filter(|me| me.name != known.name) {
                    known.name = me.name.clone();
                }
                if let Some(notes) = sound {
                    self.chime(notes);
                }
            }
            (Event::ShareFailed { camera, text }, Some(s), Some(net)) => {
                match camera {
                    true => s.stop_camera(net),
                    false => s.stop_share(net),
                }
                s.notice(text);
            }
            (Event::Cameras(all), Some(s), Some(net)) => s.cameras_found(net, ctx, all),
            (Event::Gifs(words, found), Some(s), _) => s.gifs_found(&words, found),
            (Event::Notice(text), Some(s), _) => s.notice(text),
            (Event::Picked(path), Some(s), _) => {
                s.attach(path);
                ctx.memory_mut(|m| m.request_focus("draft".into()));
            }
            (Event::Closed(text), ..) => {
                // Without a refusal the connection was lost, or the server is not up yet.
                if c.error.is_empty() {
                    c.error = text;
                    c.retry.get_or_insert(Instant::now() + RETRY);
                    ctx.request_repaint_after(RETRY);
                }
                (c.session, c.net) = (None, None);
                if self.saved.last == Some(i) {
                    (self.settings, self.inviting) = (None, false);
                }
            }
            _ => {}
        }
    }

    /// What goes on for calls and the microphone, whichever server is on screen.
    fn keep_calls(&mut self, ctx: &egui::Context) {
        let open = self.saved.last;
        // Calls start only on the server that is on screen, so another one is the older one.
        let is_new = open.is_some_and(|i| {
            let session = self.connections[i].session.as_ref();
            session.is_some_and(Session::in_call)
        });
        for (i, c) in self.connections.iter_mut().enumerate() {
            let (Some(net), Some(session)) = (&c.net, &mut c.session) else {
                continue;
            };
            session.remind(ctx);
            if !session.in_call() {
                continue;
            }
            if is_new && open != Some(i) {
                session.leave_voice(net);
                continue;
            }
            session.check_audio(net, &self.saved.settings, &self.controls);
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        let mic = (self.controls.off(), self.controls.deaf.load(Relaxed));
        if mic != self.mic {
            self.mic = mic;
            let (muted, deaf) = mic;
            self.send_all(&ClientMsg::Mic { muted, deaf });
        }
    }

    fn show_session(&mut self, ui: &mut egui::Ui, i: usize) {
        let call = self.call().filter(|call| *call != i);
        let elsewhere = call.map(|call| {
            let session = self.connections[call].session.as_ref();
            let place = session.map(Session::call_name).unwrap_or_default();
            (self.saved.servers[call].title.clone(), place)
        });
        let c = &mut self.connections[i];
        let (Some(net), Some(session)) = (&c.net, &mut c.session) else {
            return;
        };
        let env = Env {
            net,
            settings: &self.saved.settings,
            controls: &self.controls,
            mine: self.saved.servers[i].mine,
            elsewhere,
        };
        session.ui(ui, &env);
        if session.quiet != self.saved.servers[i].quiet {
            self.saved.servers[i].quiet = session.quiet.clone();
        }
    }

    fn fulfil(&mut self, i: usize, want: Want, ctx: &egui::Context) {
        match want {
            Want::Settings => self.open_settings(),
            Want::Everywhere(msg) => self.send_all(&msg),
            Want::Chime(notes) => self.chime(notes),
            Want::Sound(file) => {
                let c = &self.connections[i];
                if let (Some(net), Some(session)) = (&c.net, &c.session) {
                    let mixer = net.mixer.clone();
                    let play = move |sound| mixer.play(sound);
                    session.files.server_sound(&file, play);
                }
            }
            Want::Invite => self.inviting = true,
            Want::Quality(quality) => {
                self.saved.settings.screen = quality;
                card::WANTED.store(quality.card, Relaxed);
            }
            Want::Volume(source, volume) => {
                if let Some(net) = &self.connections[i].net {
                    net.mixer.set_volume(source, volume);
                }
                self.saved.servers[i].volumes.insert(source, volume);
            }
            Want::StopHosting => self.stop_hosting(),
            Want::Leave => {
                if let Some(net) = &self.connections[i].net {
                    net.send(&ClientMsg::Leave);
                }
                self.forget(i);
            }
            Want::HangUp | Want::SeeCall => {
                let Some(call) = self.call() else { return };
                let c = &mut self.connections[call];
                if let (Want::HangUp, Some(net), Some(session)) = (&want, &c.net, &mut c.session) {
                    session.leave_voice(net);
                } else if let Some(session) = &mut c.session {
                    session.see_call();
                    self.show(call);
                }
                ctx.request_repaint();
            }
        }
    }

    fn open_settings(&mut self) {
        let password = self.saved.last.is_some_and(|i| {
            self.connections[i].session.is_some() && self.saved.servers[i].identity.is_none()
        });
        let me = self.session().and_then(|s| s.me().cloned());
        self.settings = Some(settings::Window::new(
            &self.saved,
            me.as_ref(),
            self.account.as_ref().map(Account::code).unwrap_or_default(),
            password,
        ));
    }

    fn chime(&self, notes: &'static [f32]) {
        let s = &self.saved.settings;
        if s.sounds {
            audio::chime(notes, s.speakers.clone(), s.volume);
        }
    }

    fn stop_hosting(&mut self) {
        if let Some(i) = self.saved.servers.iter().position(|s| s.mine) {
            self.saved.servers[i].hosting = false;
            self.connections[i] = Connection::default();
        }
        self.inviting = false;
        self.host = None;
    }

    /// Takes a server off the list, and makes the login on this computer useless.
    fn forget(&mut self, i: usize) {
        if let (Some(net), Some(token)) =
            (&self.connections[i].net, self.saved.servers[i].login.take())
        {
            net.send(&ClientMsg::LogOut { token });
        }
        if self.saved.servers[i].mine {
            self.stop_hosting();
        }
        self.saved.servers.remove(i);
        self.connections.remove(i);
        self.moving = None;
        self.saved.last.take_if(|last| *last == i);
        self.saved.last = self.saved.last.map(|l| if l > i { l - 1 } else { l });
        (self.settings, self.inviting) = (None, false);
    }

    /// Puts a server on the screen.
    fn show(&mut self, i: usize) {
        self.start = start::Form::default();
        self.saved.last = Some(i);
        (self.settings, self.inviting) = (None, false);
    }

    fn push_to_talk(&mut self, ctx: &egui::Context) {
        let settings = &self.saved.settings;
        let call = self.call();
        let wanted = (call.is_some() && settings.push_to_talk)
            .then(|| settings.talk_key.parse().ok())
            .flatten();
        if wanted != self.talk_key
            && let Some(hotkeys) = &self.hotkeys
        {
            if let Some(old) = self.talk_key {
                let _ = hotkeys.unregister(old);
            }
            self.controls.talk_global.store(false, Relaxed);
            if let (Some(new), Some(call)) = (wanted, call)
                && let Some(session) = &mut self.connections[call].session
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
        let frame = egui::Frame::new()
            .fill(ui.visuals().panel_fill)
            .inner_margin(Margin::symmetric(12, 12));
        let (mut open, mut remove, mut moving, mut add) = (None, None, None, false);
        let mut friends = false;
        let call = self.call();
        let rail = egui::Panel::left("rail")
            .frame(frame)
            .resizable(false)
            .show_separator_line(false)
            .exact_size(72.0);
        rail.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            let sessions = self.connections.iter().filter_map(|c| c.session.as_ref());
            let requests = sessions.flat_map(Session::friends).filter(|(_, f)| !f);
            let requests = requests.count() as u32;
            let here = self.saved.last.is_none() && self.start.friends;
            let marks = (requests > 0, requests);
            friends = theme::server(ui, "👥", "Friends", here, None, marks).clicked();
            for (i, server) in self.saved.servers.iter_mut().enumerate() {
                let here = self.saved.last == Some(i);
                let session = &mut self.connections[i].session;
                let hosting = server.mine && self.host.is_some();
                let mut hint = server.title.clone();
                if hosting {
                    hint += " (you are hosting)";
                }
                if session.is_none() {
                    hint += " (not connected)";
                }
                let (icon, unread) = match session {
                    Some(s) => (s.icon(), s.waiting()),
                    None => (None, (false, 0)),
                };
                let button = ui
                    .scope(|ui| {
                        if session.is_none() {
                            ui.set_opacity(0.5);
                        }
                        theme::server(ui, &server.title, &hint, here, icon, unread)
                    })
                    .inner;
                let mark = if hosting { Some("") } else { None };
                let mark = if call == Some(i) { Some("🔊") } else { mark };
                if let Some(mark) = mark {
                    let dot = button.rect.right_top() + vec2(-5.0, 5.0);
                    let painter = ui.painter();
                    let size = if mark.is_empty() { 5.0 } else { 8.0 };
                    painter.circle_filled(dot, size + 2.0, ui.visuals().panel_fill);
                    painter.circle_filled(dot, size, theme::live(ui));
                    let font = egui::FontId::proportional(9.0);
                    let color = ui.visuals().panel_fill;
                    painter.text(dot, egui::Align2::CENTER_CENTER, mark, font, color);
                }
                if button.clicked() && !here {
                    open = Some(i);
                }
                button.context_menu(|ui| {
                    if let Some(session) = session {
                        let label = match session.quiet.all {
                            true => "Unmute server",
                            false => "Mute server",
                        };
                        if ui.button(label).clicked() {
                            session.quiet.all = !session.quiet.all;
                            server.quiet = session.quiet.clone();
                            ui.close();
                        }
                    }
                    if !server.mine && ui.button("It has a new link").clicked() {
                        moving = Some(i);
                        ui.close();
                    }
                    if ui.button("Remove from this list").clicked() {
                        remove = Some(i);
                        ui.close();
                    }
                });
            }
            let green = Some(theme::live(ui));
            add = theme::icon(ui, "+", "Join or host a server", green, 48.0).clicked();
        });
        if add || friends {
            self.start = start::Form::default();
            self.start.friends = friends;
            self.saved.last = None;
            (self.settings, self.inviting) = (None, false);
        }
        if let Some(i) = moving {
            self.moving = Some((i, String::new()));
        }
        if let Some(i) = open {
            self.show(i);
        }
        if let Some(i) = remove {
            self.forget(i);
        }
    }

    /// Servers behind a tunnel, or whose address was typed in, cannot be recognized when it changes.
    fn moving_window(&mut self, ctx: &egui::Context) {
        let Some((i, mut link)) = self.moving.take() else {
            return;
        };
        let title = &self.saved.servers[i].title;
        let modal = egui::Modal::new("moving".into()).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.label(theme::bold(format!("New link for {title}")).size(20.0));
            ui.label("Your account there stays the same. Use only a link from somebody you trust, because whoever made it gets into that account.");
            let edit = egui::TextEdit::singleline(&mut link)
                .hint_text("Invite link")
                .desired_width(f32::INFINITY);
            ui.add(edit.margin(Margin::symmetric(12, 9)));
            ui.horizontal(|ui| {
                let save = theme::primary(ui, "Connect");
                let save = ui.add_enabled(!link.trim().is_empty(), save).clicked();
                (save, ui.button("Cancel").clicked())
            })
            .inner
        });
        let (save, cancel) = modal.inner;
        if save {
            self.saved.servers[i].address = link::split(&link).0;
            self.connect(i, ctx);
            self.show(i);
        } else if !cancel && !modal.should_close() {
            self.moving = Some((i, link));
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let Some(mut window) = self.settings.take() else {
            return;
        };
        let before = self.saved.settings.clone();
        let call = self.call();
        let face = self.face.clone();
        let settings = &mut self.saved.settings;
        let outcome = window.ui(ctx, settings, &self.controls, call.is_some(), face);
        let now = &self.saved.settings;
        if *now != before {
            now.apply(ctx, &self.controls);
        }
        if let Some(c) = call.map(|i| &mut self.connections[i])
            && let (Some(net), Some(session)) = (&c.net, &mut c.session)
        {
            if (&now.mic, &now.speakers) != (&before.mic, &before.speakers) {
                session.reopen_audio(net, now, &self.controls);
            }
            // A slider changes many times a second, so wait until it is let go.
            if now.screen != window.screen && !ctx.egui_is_using_pointer() {
                window.screen = now.screen;
                session.restart_share(net, ctx, now.screen);
            }
        }
        if let Some([old, new]) = outcome.change_password
            && let Some(net) = self
                .saved
                .last
                .and_then(|i| self.connections[i].net.as_ref())
        {
            net.send(&ClientMsg::ChangePassword { old, new });
        }
        if let Some(name) = outcome.rename {
            self.saved.name = name.clone();
            self.send_all(&ClientMsg::Rename { name });
        }
        if let Some(text) = outcome.status {
            self.send_all(&ClientMsg::SetStatus { text });
        }
        if let Some((bio, color)) = outcome.profile {
            (self.saved.bio, self.saved.color) = (bio.clone(), color);
            self.send_all(&ClientMsg::SetProfile { bio, color });
        }
        match outcome.picture {
            Some(true) => self.choose_face(ctx),
            Some(false) => {
                self.face = None;
                let _ = std::fs::remove_file(account::picture_file(&self.data));
                self.send_all(&ClientMsg::SetAvatar { file: None });
            }
            None => {}
        }
        if !outcome.close {
            self.settings = Some(window);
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
                                Err(e) => self.start.error = e.to_string(),
                            }
                        }
                        self.hide_update |= ui.button("Later").clicked();
                    });
                });
        });
    }

    fn invite_window(&mut self, ctx: &egui::Context) {
        let Some(i) = self.saved.last.filter(|_| self.inviting) else {
            return;
        };
        let (server, c) = (&self.saved.servers[i], &self.connections[i]);
        let (Some(session), Some(net)) = (&c.session, &c.net) else {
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
            ui.label("Send this link. They paste it into Voicespeak, and are in.");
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
