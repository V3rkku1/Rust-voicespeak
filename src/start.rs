//! What is on screen before a server is: making the account, joining and hosting, and servers that do not answer.
use crate::{
    App, Known,
    account::{self, Account},
    files, link,
    net::Net,
    theme::{self, dim},
};
use eframe::egui::{self, Align, Layout, Margin, RichText, Ui, vec2};
use std::{fs, sync::mpsc};
use voicespeak::*;

/// A picture as `files::avatar` makes it, with the name that came along.
pub type Face = Result<(Option<String>, Vec<u8>), String>;

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Mode {
    #[default]
    Join,
    LogIn,
    Host,
}

/// What is typed here.
#[derive(Default)]
pub struct Form {
    /// The page with the friends is open instead.
    pub friends: bool,
    mode: Mode,
    link: String,
    /// Empty for the one that is made from the account.
    password: String,
    github: String,
    /// The recovery code of an account from another computer, while it is asked for.
    code: Option<String>,
    pub error: String,
}

fn note(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).small().color(dim(ui)));
}

/// A field with its name above. Tells whether Enter was pressed in it.
fn field(ui: &mut Ui, label: &str, value: &mut String, limit: usize, secret: bool) -> bool {
    let left = Layout::top_down(Align::Min);
    let edit = ui.with_layout(left, |ui| {
        let label = ui.label(theme::bold(label).small().color(dim(ui)));
        let edit = egui::TextEdit::singleline(value)
            .password(secret)
            .char_limit(limit)
            .margin(Margin::symmetric(12, 9));
        ui.add(edit.desired_width(f32::INFINITY))
            .labelled_by(label.id)
    });
    edit.inner.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
}

/// The one button of a form, over its whole width.
fn wide(ui: &mut Ui, label: &str, ready: bool) -> bool {
    let button = theme::primary(ui, label);
    ui.add_enabled_ui(ready, |ui| ui.add_sized(vec2(360.0, 40.0), button))
        .inner
        .clicked()
}

fn is_name(name: &str) -> bool {
    (1..=MAX_NAME).contains(&name.trim().chars().count())
}

/// A card in the middle of the window, which is about this high.
fn card(ui: &mut Ui, height: f32, add: impl FnOnce(&mut Ui)) {
    egui::CentralPanel::default().show(ui, |ui| {
        let area = egui::ScrollArea::vertical().auto_shrink(false);
        area.show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() - height).max(0.0) / 2.0);
                theme::card(ui, 32).show(ui, |ui| {
                    ui.set_width(360.0);
                    add(ui);
                });
            });
        });
    });
}

impl App {
    /// Opens the account of this computer, or makes one.
    pub fn open_account(&mut self, ctx: &egui::Context) {
        match Account::open(&self.data) {
            Ok(account) => self.account = Some(account),
            Err(e) => self.start.error = format!("Your account cannot be opened: {e}"),
        }
        if let Ok(picture) = fs::read(account::picture_file(&self.data)) {
            self.show_face(&picture, ctx);
        }
    }

    fn show_face(&mut self, picture: &[u8], ctx: &egui::Context) {
        let picture = files::decode(picture);
        self.face = picture.map(|p| ctx.load_texture("face", p, Default::default()));
    }

    /// Asks for a profile picture. It arrives in `receive_face`.
    pub fn choose_face(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        self.faces = Some(rx);
        let ctx = ctx.clone();
        files::choose_picture(move |picture| {
            let _ = tx.send(picture.map(|p| (None, p)));
            ctx.request_repaint();
        });
    }

    fn github(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        self.faces = Some(rx);
        self.start.error.clear();
        let (ctx, user) = (ctx.clone(), self.start.github.clone());
        std::thread::spawn(move || {
            let found = account::github(&user).map_err(|e| e.to_string());
            let _ = tx.send(found.map(|(name, picture)| (Some(name), picture)));
            ctx.request_repaint();
        });
    }

    pub fn receive_face(&mut self, ctx: &egui::Context) {
        let Some(faces) = &self.faces else { return };
        let face = match faces.try_recv() {
            Ok(face) => face,
            Err(mpsc::TryRecvError::Empty) => return,
            // The window for choosing was closed.
            Err(mpsc::TryRecvError::Disconnected) => {
                self.faces = None;
                return;
            }
        };
        self.faces = None;
        let saved = face.and_then(|(name, picture)| {
            let file = account::picture_file(&self.data);
            fs::create_dir_all(&self.data)
                .and_then(|()| fs::write(file, &picture))
                .map_err(|e| format!("The picture was not saved: {e}"))?;
            Ok((name, picture))
        });
        match saved {
            Ok((name, picture)) => {
                self.show_face(&picture, ctx);
                self.saved.name = name.unwrap_or(std::mem::take(&mut self.saved.name));
                for session in self.connections.iter().filter_map(|c| c.session.as_ref()) {
                    let what = |file| ClientMsg::SetAvatar { file };
                    session.files.set_picture(picture.clone(), what);
                }
            }
            Err(e) => match self.session() {
                Some(session) => session.notice(e),
                None => self.start.error = e,
            },
        }
    }

    /// Makes the account. Nothing else works before.
    pub fn first_start(&mut self, ui: &mut Ui) {
        card(ui, 660.0, |ui| {
            ui.label(theme::bold("Create your account").size(26.0));
            note(
                ui,
                "It stays on this computer. No email and no password: friends send you an invite, and you are in.",
            );
            ui.add_space(8.0);
            theme::avatar(ui, &self.saved.name, self.face.clone(), 80.0, None);
            if ui.button("Choose a picture").clicked() {
                self.choose_face(ui.ctx());
            }
            let enter = field(ui, "Your name", &mut self.saved.name, MAX_NAME, false);
            let busy = self.faces.is_some();
            let mut look = field(
                ui,
                "Or your user name at GitHub",
                &mut self.start.github,
                usize::MAX,
                false,
            );
            let ready = !busy && !self.start.github.trim().is_empty();
            let label = if busy {
                "One moment"
            } else {
                "Use my GitHub name and picture"
            };
            look |= ui
                .add_enabled(ready, egui::Button::new(label).min_size(vec2(360.0, 34.0)))
                .on_hover_text("Looks up what everybody can see there. It does not log in")
                .clicked();
            if look && ready {
                self.github(ui.ctx());
            }
            ui.separator();
            if let Some(code) = &mut self.start.code {
                field(ui, "Recovery code of your account", code, usize::MAX, true);
                note(
                    ui,
                    "It is in the settings on your other computer. Use the same name as there, then join your servers with their links again.",
                );
            } else if ui.link("I already have an account").clicked() {
                self.start.code = Some(String::new());
            }
            ui.label(RichText::new(&self.start.error).color(theme::alert(ui)));
            let code = self.start.code.clone().filter(|c| !c.trim().is_empty());
            let label = match code {
                Some(_) => "Use this account",
                None => "Create account",
            };
            let ready = is_name(&self.saved.name);
            if !wide(ui, label, ready) && !(enter && ready) {
                return;
            }
            self.start.error.clear();
            self.saved.name = self.saved.name.trim().into();
            match code.map(|code| Account::restore(&self.data, &code)) {
                Some(Err(e)) => self.start.error = e.to_string(),
                _ => self.open_account(ui.ctx()),
            }
            if self.account.is_some() {
                self.start = Form::default();
            }
        });
    }

    /// Joining and hosting servers.
    pub fn home(&mut self, ui: &mut Ui) {
        card(ui, 560.0, |ui| {
            theme::avatar(ui, &self.saved.name, self.face.clone(), 64.0, None);
            ui.label(theme::bold(format!("Hi {}", self.saved.name)).size(24.0));
            if ui.link("Settings").clicked() {
                self.open_settings();
            }
            ui.add_space(8.0);
            ui.columns(3, |columns| {
                let modes = [
                    (Mode::Join, "Join"),
                    (Mode::Host, "Host"),
                    (Mode::LogIn, "Log in"),
                ];
                for (ui, (mode, label)) in columns.iter_mut().zip(modes) {
                    let tab = egui::Button::new((egui::Atom::grow(), label, egui::Atom::grow()));
                    let tab = tab
                        .selected(self.start.mode == mode)
                        .min_size(vec2(ui.available_width(), 34.0));
                    if ui.add(tab).clicked() {
                        self.start.mode = mode;
                        self.start.error.clear();
                    }
                }
            });
            self.form(ui);
        });
    }

    /// Friends on all servers, those with a request first and then those who are here.
    pub fn friends(&mut self, ui: &mut Ui) {
        let mut write = None;
        card(ui, 480.0, |ui| {
            ui.label(theme::bold("Friends").size(24.0));
            let mut all = vec![];
            for (i, c) in self.connections.iter().enumerate() {
                let (Some(net), Some(session)) = (&c.net, &c.session) else {
                    continue;
                };
                let friends = session.friends().into_iter();
                all.extend(friends.map(|(p, friend)| (friend, !p.online, p, i, net, session)));
            }
            all.sort_by_key(|(friend, offline, p, ..)| (*friend, *offline, &p.name));
            if all.is_empty() {
                note(
                    ui,
                    "Nobody yet. Click somebody on a server that you share, then “Add friend”.",
                );
            }
            for (friend, offline, p, i, net, session) in all {
                let size = vec2(360.0, 44.0);
                let row = Layout::right_to_left(Align::Center);
                ui.allocate_ui_with_layout(size, row, |ui| {
                    let answer = |on| net.send(&ClientMsg::Friend { id: p.id, on });
                    if friend {
                        if ui.button("Message").clicked() {
                            write = Some((i, p.id));
                        }
                    } else {
                        if ui.button("Decline").clicked() {
                            answer(false);
                        }
                        if ui.add(theme::primary(ui, "Accept")).clicked() {
                            answer(true);
                        }
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let picture = session.picture(p.id);
                        let picture = theme::avatar(ui, &p.name, picture, 34.0, None);
                        let presence = (!offline).then_some(p.presence);
                        theme::dot(ui, picture, presence, ui.visuals().window_fill);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.add(egui::Label::new(theme::bold(&p.name)).truncate());
                            let server = RichText::new(&session.server.name).small();
                            ui.add(egui::Label::new(server.color(dim(ui))).truncate());
                        });
                    });
                });
            }
        });
        if let Some((i, id)) = write {
            if let Some(session) = &mut self.connections[i].session {
                session.write_to(id);
            }
            self.show(i);
        }
    }

    fn form(&mut self, ui: &mut Ui) {
        let mode = self.start.mode;
        if mode == Mode::Host
            && let Some(i) = self.saved.servers.iter().position(|s| s.mine)
        {
            note(
                ui,
                "You have a server already. It is in the list on the left.",
            );
            if wide(ui, "Show my server", true) {
                self.show(i);
            }
            return;
        }
        note(
            ui,
            match mode {
                Mode::Join => "Paste the invite link that a friend sent you.",
                Mode::Host => {
                    "Your own server on this computer, free and in one click. It runs while this app is open. Then you invite your friends."
                }
                Mode::LogIn => "For a server where you were before.",
            },
        );
        let mut enter = false;
        let label = match mode {
            Mode::LogIn => "Invite link or server address",
            _ => "Invite link",
        };
        if mode != Mode::Host {
            enter |= field(ui, label, &mut self.start.link, usize::MAX, false);
        }
        enter |= field(ui, "Your name there", &mut self.saved.name, MAX_NAME, false);
        // The own server may have an account from before this app knew accounts of its own.
        let old = mode == Mode::Host && self.host.as_ref().is_some_and(|h| !h.empty);
        if mode == Mode::LogIn || old {
            let label = "Password, only if you chose one";
            enter |= field(ui, label, &mut self.start.password, usize::MAX, true);
        }
        let (address, code) = link::split(&self.start.link);
        if mode != Mode::Host && link::is_exposed(&address) {
            let warning =
                "Not encrypted: others on the network can read this. Use a wss:// address";
            ui.label(RichText::new(warning).small().color(theme::alert(ui)));
        }
        ui.label(RichText::new(&self.start.error).color(theme::alert(ui)));
        let busy = self.joining.is_some();
        let label = match mode {
            _ if busy => "Connecting",
            Mode::Join => "Join",
            Mode::LogIn => "Log in",
            Mode::Host => "Start hosting",
        };
        let linked = mode == Mode::Host || !self.start.link.trim().is_empty();
        let ready = !busy && linked && is_name(&self.saved.name);
        if wide(ui, label, ready) || enter && ready {
            self.start.error.clear();
            if let Err(e) = self.submit(address, code, ui.ctx()) {
                self.start.error = e;
            }
        }
    }

    fn submit(
        &mut self,
        address: String,
        code: Option<String>,
        ctx: &egui::Context,
    ) -> Result<(), String> {
        let mine = self.start.mode == Mode::Host;
        let name = self.saved.name.trim().to_string();
        let (identity, invite) = match self.start.mode {
            Mode::Host => {
                let host = self.start_host(ctx)?;
                let invite = host.empty.then(|| host.invite.clone());
                (host.identity.clone(), invite)
            }
            Mode::LogIn => (link::identity(&address), None),
            Mode::Join => {
                let code = code.ok_or("That link is incomplete. Ask for the whole invite link")?;
                (link::identity(&address), Some(code))
            }
        };
        let account = self.account.as_ref().ok_or("You have no account yet")?;
        let chosen = Some(self.start.password.clone()).filter(|p| !p.is_empty());
        let known = Known {
            name: name.clone(),
            address: if mine { String::new() } else { address },
            mine,
            hosting: mine,
            identity: chosen.is_none().then(|| identity.clone()),
            ..Default::default()
        };
        let password = chosen.unwrap_or_else(|| account.password(&identity));
        let enter = match invite {
            Some(invite) => ClientMsg::Register {
                name,
                password,
                invite,
            },
            None => ClientMsg::Login { name, password },
        };
        let address = self.address_of(&known, ctx)?;
        self.joining = Some((known, Net::connect(address, &enter, ctx.clone())));
        Ok(())
    }

    /// A server from the list that is not connected.
    pub fn offline(&mut self, ui: &mut Ui, i: usize) {
        card(ui, 560.0, |ui| {
            let c = &self.connections[i];
            let connecting = c.net.is_some() || c.retry.is_some();
            let server = &mut self.saved.servers[i];
            ui.label(theme::bold(&server.title).size(24.0));
            if connecting {
                ui.label("Connecting");
                ui.add_space(8.0);
                ui.spinner();
                note(ui, &c.error);
                return;
            }
            ui.label(RichText::new(&c.error).color(theme::alert(ui)));
            if server.mine && !server.hosting {
                note(ui, "Your server is not running, so nobody can talk there.");
                if wide(ui, "Start hosting", true) {
                    server.hosting = true;
                    self.connect(i, ui.ctx());
                }
                return;
            }
            if server.identity.is_some() || server.login.is_some() {
                if wide(ui, "Try again", true) {
                    self.connect(i, ui.ctx());
                }
                return;
            }
            let mut enter = field(ui, "Your name there", &mut server.name, MAX_NAME, false);
            enter |= field(
                ui,
                "Your password there",
                &mut self.start.password,
                usize::MAX,
                true,
            );
            let ready = is_name(&server.name) && !self.start.password.is_empty();
            if wide(ui, "Log in", ready) || enter && ready {
                let msg = ClientMsg::Login {
                    name: server.name.trim().into(),
                    password: std::mem::take(&mut self.start.password),
                };
                self.enter(i, Some(msg), ui.ctx());
            }
        });
    }
}
