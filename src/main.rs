// Skipped: async UI framework, icon files, emoji picker. egui draws everything, eframe stores the settings.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod files;
mod net;
mod screen;
mod session;
mod settings;
mod theme;

use audio::Controls;
use eframe::egui::{self, Align, Layout, Margin, RichText, vec2};
use files::Files;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use net::{Event, Net};
use serde::{Deserialize, Serialize};
use session::{Env, Session};
use settings::Settings;
use std::{
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};
use voicespeak::*;

fn main() -> eframe::Result {
    // ureq looks for this; tokio-tungstenite would find it by itself.
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("nothing installed one before");
    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([1180.0, 740.0])
        .with_min_inner_size([820.0, 520.0]);
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "Voicespeak",
        options,
        Box::new(|cc| {
            let saved: Saved = cc
                .storage
                .and_then(|s| eframe::get_value(s, "saved"))
                .unwrap_or_default();
            // Missing where the system has no such thing, like Wayland. The focused window still works then.
            let app = App {
                saved,
                hotkeys: GlobalHotKeyManager::new().ok(),
                ..Default::default()
            };
            let controls = app.controls.clone();
            GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
                controls
                    .talk_global
                    .store(e.state == HotKeyState::Pressed, Relaxed);
            }));
            app.saved.settings.apply(&cc.egui_ctx, &app.controls);
            Ok(Box::new(app))
        }),
    )
}

/// Kept between runs. The password is left out because this file is plain text.
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    server: String,
    name: String,
    settings: Settings,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            server: "127.0.0.1:3000".into(),
            name: String::new(),
            settings: Settings::default(),
        }
    }
}

#[derive(Default)]
struct App {
    saved: Saved,
    password: String,
    /// Creating an account instead of logging in.
    registering: bool,
    invite: String,
    error: String,
    controls: Arc<Controls>,
    net: Option<Net>,
    session: Option<Session>,
    settings: Option<settings::Window>,
    hotkeys: Option<GlobalHotKeyManager>,
    /// The push-to-talk key, held only during a call because no other program gets it meanwhile.
    talk_key: Option<HotKey>,
}

fn server_url(server: &str) -> String {
    let server = server.trim().trim_end_matches('/');
    let scheme = if server.contains("://") { "" } else { "ws://" };
    format!("{scheme}{server}/ws")
}

/// Plain `ws://` is fine on this computer, but anywhere else the network can read it.
fn is_exposed(server: &str) -> bool {
    let url = server_url(server);
    let Some(host) = url.strip_prefix("ws://") else {
        return false;
    };
    let host = host.split('/').next().unwrap_or("");
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    !["127.0.0.1", "localhost", "[::1]"].contains(&name)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.receive(ui.ctx());
        match (&self.net, &mut self.session) {
            (Some(net), Some(session)) => {
                session.ui(
                    ui,
                    &Env {
                        net,
                        settings: &self.saved.settings,
                        controls: &self.controls,
                    },
                );
                if std::mem::take(&mut session.open_settings) {
                    self.settings = Some(settings::Window::new(&self.saved.name));
                }
            }
            _ => self.login(ui),
        }
        self.settings_window(ui.ctx());
        self.push_to_talk(ui.ctx());
        if let Some(session) = &mut self.session {
            session.toast(ui.ctx());
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "saved", &self.saved);
    }

    fn auto_save_interval(&self) -> Duration {
        Duration::from_secs(5)
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }
}

impl App {
    fn receive(&mut self, ctx: &egui::Context) {
        while let Some(event) = self.net.as_ref().and_then(|n| n.events.try_recv().ok()) {
            match (event, &mut self.session, &self.net) {
                (
                    Event::Msg(ServerMsg::Welcome {
                        id,
                        token,
                        rooms,
                        dms,
                        unread,
                    }),
                    _,
                    Some(net),
                ) => {
                    self.error.clear();
                    self.password.clear();
                    self.registering = false;
                    let url = server_url(&self.saved.server);
                    let files = Files::new(
                        &url,
                        token,
                        net.out.clone(),
                        net.events_tx.clone(),
                        ctx.clone(),
                    );
                    let session = Session::new(id, files, rooms, dms, unread);
                    session.send_mic(&Env {
                        net,
                        settings: &self.saved.settings,
                        controls: &self.controls,
                    });
                    self.session = Some(session);
                }
                (Event::Msg(ServerMsg::Error(text)), ..) => self.error = text,
                (Event::Msg(msg), Some(s), _) => {
                    let from_others = matches!(&msg, ServerMsg::Chat(c) if c.author != s.me);
                    if from_others && self.saved.settings.flash && !ctx.input(|i| i.focused) {
                        let attention = egui::UserAttentionType::Informational;
                        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                            attention,
                        ));
                    }
                    s.receive(msg);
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
                (Event::Closed(text), ..) => {
                    if self.error.is_empty() {
                        self.error = text;
                    }
                    self.disconnect();
                }
                _ => {}
            }
        }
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

    fn disconnect(&mut self) {
        self.session = None;
        self.net = None;
        self.settings = None;
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let Some(window) = &mut self.settings else {
            return;
        };
        let before = self.saved.settings.clone();
        let in_call = self.session.as_ref().is_some_and(|s| s.in_call());
        let outcome = window.ui(ctx, &mut self.saved.settings, &self.controls, in_call);
        let now = &self.saved.settings;
        if *now != before {
            now.apply(ctx, &self.controls);
        }
        if let (Some(net), Some(session)) = (&self.net, &mut self.session) {
            if in_call && (&now.mic, &now.speakers) != (&before.mic, &before.speakers) {
                session.reopen_audio(&Env {
                    net,
                    settings: now,
                    controls: &self.controls,
                });
            }
            if let Some([old, new]) = outcome.change_password {
                net.send(&ClientMsg::ChangePassword { old, new });
            }
            if let Some(name) = outcome.rename {
                self.saved.name = name.clone();
                net.send(&ClientMsg::Rename { name });
            }
        }
        if outcome.close {
            self.settings = None;
        }
        if outcome.log_out {
            self.disconnect();
        }
    }

    fn login(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() - 480.0).max(0.0) / 2.0);
                theme::card(ui, 32).corner_radius(22).show(ui, |ui| {
                    ui.set_width(320.0);
                    ui.label(
                        RichText::new("voicespeak")
                            .size(30.0)
                            .strong()
                            .color(theme::accent(ui)),
                    );
                    ui.label(RichText::new("Talk, type, show your screen").color(theme::dim(ui)));
                    ui.columns(2, |columns| {
                        for (ui, (register, label)) in columns
                            .iter_mut()
                            .zip([(false, "Log in"), (true, "Create account")])
                        {
                            let tab =
                                egui::Button::new((egui::Atom::grow(), label, egui::Atom::grow()));
                            let tab = tab
                                .selected(self.registering == register)
                                .min_size(vec2(ui.available_width(), 34.0));
                            if ui.add(tab).clicked() {
                                self.registering = register;
                                self.error.clear();
                            }
                        }
                    });
                    let mut enter = false;
                    let fields = [
                        ("Server", &mut self.saved.server, false),
                        ("Your name", &mut self.saved.name, false),
                        ("Password", &mut self.password, true),
                        (
                            "Invite code, from whoever runs the server",
                            &mut self.invite,
                            false,
                        ),
                    ];
                    for (label, value, secret) in
                        fields
                            .into_iter()
                            .take(if self.registering { 4 } else { 3 })
                    {
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            let label =
                                ui.label(RichText::new(label).small().color(theme::dim(ui)));
                            let edit = egui::TextEdit::singleline(value)
                                .password(secret)
                                .margin(Margin::symmetric(12, 9));
                            let edit = ui
                                .add(edit.desired_width(f32::INFINITY))
                                .labelled_by(label.id);
                            enter |=
                                edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        });
                    }
                    if is_exposed(&self.saved.server) {
                        let warning =
                            "Not encrypted: others on the network can read this. Use wss://";
                        ui.label(RichText::new(warning).small().color(theme::alert(ui)));
                    }
                    ui.label(RichText::new(&self.error).color(theme::alert(ui)));
                    let busy = self.net.is_some();
                    let button = theme::primary(
                        ui,
                        if busy {
                            "Connecting"
                        } else if self.registering {
                            "Create account"
                        } else {
                            "Log in"
                        },
                    )
                    .min_size(vec2(320.0, 40.0));
                    let name_ok = (1..=MAX_NAME).contains(&self.saved.name.trim().chars().count());
                    let ready = !busy && name_ok && !self.password.is_empty();
                    if ui.add_enabled(ready, button).clicked() || (enter && ready) {
                        self.error.clear();
                        let (name, password) = (self.saved.name.clone(), self.password.clone());
                        let enter = if self.registering {
                            ClientMsg::Register {
                                name,
                                password,
                                invite: self.invite.clone(),
                            }
                        } else {
                            ClientMsg::Login { name, password }
                        };
                        self.net = Some(Net::connect(
                            server_url(&self.saved.server),
                            &enter,
                            ui.ctx().clone(),
                        ));
                    }
                });
            });
        });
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
        assert!(
            !is_exposed("wss://chat.test")
                && !is_exposed("localhost:3000")
                && !is_exposed("127.0.0.1")
        );
    }
}
