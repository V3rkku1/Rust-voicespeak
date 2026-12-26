// Skipped: async UI framework, icon files, accounts. egui draws everything, eframe stores the settings.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod net;
mod screen;
mod session;
mod settings;
mod theme;

use audio::Controls;
use eframe::egui::{self, Align, Layout, Margin, RichText, vec2};
use net::{Event, Net};
use serde::{Deserialize, Serialize};
use session::{Env, Session};
use settings::Settings;
use std::{sync::Arc, time::Duration};
use voicespeak::*;

fn main() -> eframe::Result {
    let viewport = egui::ViewportBuilder::default().with_inner_size([1180.0, 740.0]).with_min_inner_size([820.0, 520.0]);
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("Voicespeak", options, Box::new(|cc| {
        let saved: Saved = cc.storage.and_then(|s| eframe::get_value(s, "saved")).unwrap_or_default();
        let app = App { saved, ..Default::default() };
        app.saved.settings.apply(&cc.egui_ctx, &app.controls);
        Ok(Box::new(app))
    }))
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
        Self { server: "127.0.0.1:3000".into(), name: String::new(), settings: Settings::default() }
    }
}

#[derive(Default)]
struct App {
    saved: Saved,
    password: String,
    error: String,
    controls: Arc<Controls>,
    net: Option<Net>,
    session: Option<Session>,
    settings: Option<settings::Window>,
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
        self.receive(ui.ctx());
        match (&self.net, &mut self.session) {
            (Some(net), Some(session)) => {
                session.ui(ui, &Env { net, settings: &self.saved.settings, controls: &self.controls });
                if std::mem::take(&mut session.open_settings) {
                    self.settings = Some(settings::Window::new(&self.saved.name));
                }
            }
            _ => self.login(ui),
        }
        self.settings_window(ui.ctx());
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
                (Event::Msg(ServerMsg::Welcome { id, rooms, voice_rooms, history }), _, Some(net)) => {
                    self.error.clear();
                    let session = Session::new(id, rooms, voice_rooms, history);
                    session.send_mic(&Env { net, settings: &self.saved.settings, controls: &self.controls });
                    self.session = Some(session);
                }
                (Event::Msg(ServerMsg::Error(text)), ..) => self.error = text,
                (Event::Msg(msg), Some(s), _) => {
                    let from_others = matches!(&msg, ServerMsg::Chat(c) if c.author != s.me);
                    if from_others && self.saved.settings.flash && !ctx.input(|i| i.focused) {
                        let attention = egui::UserAttentionType::Informational;
                        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(attention));
                    }
                    s.receive(msg);
                }
                (Event::ShareFailed(text), Some(s), Some(net)) => {
                    s.stop_share(net);
                    s.notice = text;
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

    fn disconnect(&mut self) {
        self.session = None;
        self.net = None;
        self.settings = None;
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let Some(window) = &mut self.settings else { return };
        let before = self.saved.settings.clone();
        let in_call = self.session.as_ref().is_some_and(|s| s.in_call());
        let outcome = window.ui(ctx, &mut self.saved.settings, &self.controls, in_call);
        let now = &self.saved.settings;
        if *now != before {
            now.apply(ctx, &self.controls);
        }
        if let (Some(net), Some(session)) = (&self.net, &mut self.session) {
            if in_call && (&now.mic, &now.speakers) != (&before.mic, &before.speakers) {
                session.reopen_audio(&Env { net, settings: now, controls: &self.controls });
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
                ui.add_space((ui.available_height() - 400.0).max(0.0) / 2.0);
                theme::card(ui, 32).corner_radius(22).show(ui, |ui| {
                    ui.set_width(320.0);
                    ui.label(RichText::new("voicespeak").size(30.0).strong().color(theme::accent(ui)));
                    ui.label(RichText::new("Talk, type, show your screen").color(theme::dim(ui)));
                    ui.add_space(10.0);
                    let mut enter = false;
                    for (label, value, secret) in [
                        ("Server", &mut self.saved.server, false),
                        ("Your name", &mut self.saved.name, false),
                        ("Password", &mut self.password, true),
                    ] {
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            let label = ui.label(RichText::new(label).small().color(theme::dim(ui)));
                            let edit = egui::TextEdit::singleline(value).password(secret).margin(Margin::symmetric(12, 9));
                            let edit = ui.add(edit.desired_width(f32::INFINITY)).labelled_by(label.id);
                            enter |= edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        });
                    }
                    if is_exposed(&self.saved.server) {
                        let warning = "Not encrypted: others on the network can read this. Use wss://";
                        ui.label(RichText::new(warning).small().color(theme::alert(ui)));
                    }
                    ui.label(RichText::new(&self.error).color(theme::alert(ui)));
                    let busy = self.net.is_some();
                    let button = theme::primary(ui, if busy { "Connecting" } else { "Enter" }).min_size(vec2(320.0, 40.0));
                    let ready = !busy && (1..=MAX_NAME).contains(&self.saved.name.trim().chars().count());
                    if ui.add_enabled(ready, button).clicked() || (enter && ready) {
                        self.error.clear();
                        let (url, name) = (server_url(&self.saved.server), self.saved.name.clone());
                        self.net = Some(Net::connect(url, name, self.password.clone(), ui.ctx().clone()));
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
        assert!(!is_exposed("wss://chat.test") && !is_exposed("localhost:3000") && !is_exposed("127.0.0.1"));
    }
}
