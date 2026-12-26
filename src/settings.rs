use crate::{
    audio::{self, Controls},
    screen::Quality,
    theme::{self, ACCENTS, dim, heading, icon, primary},
};
use eframe::egui::{self, Align, Layout, Margin, RichText, Sense, StrokeKind, Ui, vec2};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};
use voicespeak::{MAX_NAME, MIN_PASSWORD};

/// Keys that both egui and the system-wide hotkey library know, and that nobody types text with.
const TALK_KEYS: [&str; 15] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "Insert", "Home",
    "End",
];

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub light: bool,
    pub accent: usize,
    pub zoom: f32,
    /// `None` is the system default.
    pub mic: Option<String>,
    pub speakers: Option<String>,
    pub gain: f32,
    pub volume: f32,
    pub denoise: bool,
    pub push_to_talk: bool,
    pub talk_key: String,
    pub quality: Quality,
    pub flash: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            light: false,
            accent: 0,
            zoom: 1.0,
            mic: None,
            speakers: None,
            gain: 1.0,
            volume: 1.0,
            denoise: true,
            push_to_talk: false,
            talk_key: TALK_KEYS[7].into(),
            quality: Quality::Sharp,
            flash: true,
        }
    }
}

impl Settings {
    pub fn apply(&self, ctx: &egui::Context, controls: &Controls) {
        theme::apply(ctx, self.light, self.accent);
        ctx.set_zoom_factor(self.zoom);
        controls.set_levels(self.gain, self.volume);
        controls.denoise.store(self.denoise, Relaxed);
        controls.push_to_talk.store(self.push_to_talk, Relaxed);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Profile,
    Voice,
    Screen,
    Look,
}

pub struct Window {
    tab: Tab,
    name: String,
    passwords: [String; 2],
    devices: [Vec<String>; 2],
    test: Option<audio::Running>,
    error: String,
}

#[derive(Default)]
pub struct Outcome {
    pub close: bool,
    pub rename: Option<String>,
    /// The old password and the new one.
    pub change_password: Option<[String; 2]>,
    pub log_out: bool,
}

impl Window {
    pub fn new(name: &str) -> Self {
        Self {
            tab: Tab::Profile,
            name: name.into(),
            passwords: Default::default(),
            devices: audio::devices(),
            test: None,
            error: String::new(),
        }
    }

    pub fn ui(
        &mut self,
        ctx: &egui::Context,
        s: &mut Settings,
        controls: &Arc<Controls>,
        in_call: bool,
    ) -> Outcome {
        let mut outcome = Outcome::default();
        let modal = egui::Modal::new("settings".into()).show(ctx, |ui| {
            ui.set_width(620.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Settings").size(22.0).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    outcome.close = icon(ui, "✖", "Close settings", None, 30.0).clicked();
                });
            });
            ui.separator();
            ui.horizontal_top(|ui| {
                ui.set_height(390.0);
                ui.vertical(|ui| {
                    ui.set_width(140.0);
                    for (tab, name) in [
                        (Tab::Profile, "Profile"),
                        (Tab::Voice, "Voice"),
                        (Tab::Screen, "Screen share"),
                        (Tab::Look, "Appearance"),
                    ] {
                        let row =
                            egui::Button::new((name, egui::Atom::grow())).selected(self.tab == tab);
                        if ui
                            .add(row.frame_when_inactive(false).min_size(vec2(140.0, 34.0)))
                            .clicked()
                        {
                            self.tab = tab;
                            self.test = None;
                        }
                    }
                });
                ui.separator();
                ui.vertical(|ui| match self.tab {
                    Tab::Profile => self.profile(ui, s, &mut outcome),
                    Tab::Voice => self.voice(ui, s, controls, in_call),
                    Tab::Screen => screen(ui, s),
                    Tab::Look => look(ui, s),
                });
            });
        });
        outcome.close |= modal.should_close();
        outcome
    }

    fn profile(&mut self, ui: &mut Ui, s: &mut Settings, outcome: &mut Outcome) {
        heading(ui, "Your name");
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.name)
                .char_limit(MAX_NAME)
                .desired_width(220.0);
            ui.add(edit.margin(Margin::symmetric(12, 8)));
            let save = primary(ui, "Save");
            if ui.add_enabled(!self.name.trim().is_empty(), save).clicked() {
                outcome.rename = Some(self.name.trim().into());
            }
        });
        ui.add_space(12.0);
        heading(ui, "Change password");
        ui.horizontal(|ui| {
            for (value, hint) in self.passwords.iter_mut().zip(["Current", "New"]) {
                let edit = egui::TextEdit::singleline(value)
                    .password(true)
                    .hint_text(hint)
                    .desired_width(120.0);
                ui.add(edit.margin(Margin::symmetric(12, 8)));
            }
            let ready =
                !self.passwords[0].is_empty() && self.passwords[1].chars().count() >= MIN_PASSWORD;
            let change = ui.add_enabled(ready, primary(ui, "Change"));
            if change
                .on_disabled_hover_text(format!("At least {MIN_PASSWORD} characters"))
                .clicked()
            {
                outcome.change_password = Some(std::mem::take(&mut self.passwords));
            }
        });
        ui.add_space(12.0);
        heading(ui, "Notifications");
        ui.checkbox(&mut s.flash, "Flash the taskbar when a message arrives");
        ui.add_space(12.0);
        outcome.log_out = ui
            .button(RichText::new("Log out").color(theme::alert(ui)))
            .clicked();
    }

    fn voice(&mut self, ui: &mut Ui, s: &mut Settings, controls: &Arc<Controls>, in_call: bool) {
        let mic_before = s.mic.clone();
        for (title, chosen, names) in [
            ("Microphone", &mut s.mic, &self.devices[0]),
            ("Speakers", &mut s.speakers, &self.devices[1]),
        ] {
            heading(ui, title);
            let current = chosen.clone().unwrap_or("System default".into());
            egui::ComboBox::from_id_salt(title)
                .selected_text(current)
                .width(360.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(chosen, None, "System default");
                    for name in names {
                        ui.selectable_value(chosen, Some(name.clone()), name);
                    }
                });
        }
        egui::Grid::new("volumes")
            .spacing(vec2(14.0, 8.0))
            .show(ui, |ui| {
                for (name, value) in [
                    ("Microphone volume", &mut s.gain),
                    ("Speaker volume", &mut s.volume),
                ] {
                    let label = ui.label(name);
                    ui.add(percent(value)).labelled_by(label.id);
                    ui.end_row();
                }
            });
        ui.checkbox(&mut s.denoise, "Suppress background noise");
        ui.horizontal(|ui| {
            ui.checkbox(&mut s.push_to_talk, "Push to talk, with");
            ui.add_enabled_ui(s.push_to_talk, |ui| {
                egui::ComboBox::from_id_salt("talk key")
                    .selected_text(&s.talk_key)
                    .width(80.0)
                    .show_ui(ui, |ui| {
                        for key in TALK_KEYS {
                            ui.selectable_value(&mut s.talk_key, key.into(), key);
                        }
                    });
            });
        });
        if s.push_to_talk {
            let hint = "During a call this key works in every window, and other programs do not get it. On Wayland it may work only here.";
            ui.label(RichText::new(hint).small().color(dim(ui)));
        }
        ui.horizontal(|ui| {
            if in_call {
                self.test = None;
            } else {
                let testing = self.test.is_some();
                let label = if testing {
                    "Stop test"
                } else {
                    "Test microphone"
                };
                if ui.button(label).clicked() || (testing && mic_before != s.mic) {
                    self.error.clear();
                    let restart = !testing || mic_before != s.mic;
                    self.test = None;
                    if restart {
                        match audio::open_mic(&s.mic, None, controls.clone()) {
                            Ok(stream) => self.test = Some(stream),
                            Err(e) => self.error = e.to_string(),
                        }
                    }
                }
            }
            if in_call || self.test.is_some() {
                meter(ui, controls.level());
            }
        });
        ui.label(RichText::new(&self.error).color(theme::alert(ui)));
    }
}

pub fn percent(value: &mut f32) -> egui::Slider<'_> {
    egui::Slider::new(value, 0.0..=2.0)
        .custom_formatter(|v, _| format!("{:.0}%", v * 100.0))
        .custom_parser(|s| Some(s.trim_end_matches('%').parse::<f64>().ok()? / 100.0))
}

fn meter(ui: &mut Ui, level: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(200.0, 12.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, 6, ui.visuals().extreme_bg_color);
    // Square root spreads normal speech over the bar.
    let filled = rect.with_max_x(rect.left() + rect.width() * (level * 2.0).sqrt().min(1.0));
    let color = if level > audio::SPEAKING {
        theme::live(ui)
    } else {
        dim(ui)
    };
    ui.painter().rect_filled(filled, 6, color);
    ui.ctx().request_repaint_after(Duration::from_millis(50));
}

fn screen(ui: &mut Ui, s: &mut Settings) {
    heading(ui, "Quality");
    ui.radio_value(
        &mut s.quality,
        Quality::Sharp,
        "Sharp: up to 1920 wide, 15 fps. Best for text",
    );
    ui.radio_value(
        &mut s.quality,
        Quality::Smooth,
        "Smooth: up to 1280 wide, 30 fps. Best for games",
    );
    ui.label(
        RichText::new("Applies the next time you share")
            .small()
            .color(dim(ui)),
    );
}

fn look(ui: &mut Ui, s: &mut Settings) {
    heading(ui, "Theme");
    ui.horizontal(|ui| {
        ui.selectable_value(&mut s.light, false, "Dark");
        ui.selectable_value(&mut s.light, true, "Light");
    });
    ui.add_space(8.0);
    heading(ui, "Accent");
    ui.horizontal(|ui| {
        for (i, (name, on_dark, on_light)) in ACCENTS.iter().enumerate() {
            let color = if s.light { *on_light } else { *on_dark };
            let (rect, response) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
            response.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::RadioButton,
                    true,
                    s.accent == i,
                    *name,
                )
            });
            ui.painter().rect_filled(rect.shrink(4.0), 9, color);
            if s.accent == i || response.has_focus() {
                ui.painter().rect_stroke(
                    rect,
                    12,
                    (2.0, ui.visuals().text_color()),
                    StrokeKind::Inside,
                );
            }
            if response.on_hover_text(*name).clicked() {
                s.accent = i;
            }
        }
    });
    ui.add_space(8.0);
    heading(ui, "Size");
    ui.horizontal(|ui| {
        for zoom in [0.9, 1.0, 1.1, 1.25] {
            ui.selectable_value(&mut s.zoom, zoom, format!("{:.0}%", zoom * 100.0));
        }
    });
}
