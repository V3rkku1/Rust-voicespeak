use crate::{
    audio::{self, Controls},
    card,
    screen::{HEIGHTS, Quality, RATES},
    sound,
    theme::{self, ACCENTS, Look, THEMES, dim, heading, icon, primary},
};
use eframe::egui::{self, Align, Layout, Margin, RichText, Sense, StrokeKind, Ui, vec2};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};
use voicespeak::{MAX_NAME, MAX_STATUS, MIN_PASSWORD};

/// Keys that both egui and the system-wide hotkey library know, and that nobody types text with.
const TALK_KEYS: [&str; 15] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "Insert", "Home",
    "End",
];

const VOICES: [(u32, &str); 3] = [(24_000, "Light"), (48_000, "Clear"), (96_000, "Studio")];

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub look: Look,
    /// `None` is the system default.
    pub mic: Option<String>,
    pub speakers: Option<String>,
    pub gain: f32,
    pub volume: f32,
    pub denoise: bool,
    pub push_to_talk: bool,
    pub talk_key: String,
    /// Bits per second of the voice.
    pub voice: u32,
    pub screen: Quality,
    pub flash: bool,
    pub sounds: bool,
    pub update: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            look: Look::default(),
            mic: None,
            speakers: None,
            gain: 1.0,
            volume: 1.0,
            denoise: true,
            push_to_talk: false,
            talk_key: TALK_KEYS[7].into(),
            voice: VOICES[1].0,
            screen: Quality::default(),
            flash: true,
            sounds: true,
            update: true,
        }
    }
}

impl Settings {
    pub fn apply(&self, ctx: &egui::Context, controls: &Controls) {
        theme::apply(ctx, &self.look);
        controls.bitrate.store(self.voice, Relaxed);
        controls.set_levels(self.gain, self.volume);
        controls.denoise.store(self.denoise, Relaxed);
        controls.push_to_talk.store(self.push_to_talk, Relaxed);
        card::WANTED.store(self.screen.card, Relaxed);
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
    status: String,
    /// The screen quality that running shares already use.
    pub screen: Quality,
    passwords: [String; 2],
    devices: [Vec<String>; 2],
    test: Option<audio::Running>,
    error: String,
}

#[derive(Default)]
pub struct Outcome {
    pub close: bool,
    pub rename: Option<String>,
    pub status: Option<String>,
    /// Choose a profile picture, or remove it.
    pub picture: Option<bool>,
    /// The old password and the new one.
    pub change_password: Option<[String; 2]>,
    pub log_out: bool,
}

impl Window {
    pub fn new(name: &str, status: String, screen: Quality) -> Self {
        Self {
            tab: Tab::Profile,
            name: name.into(),
            status,
            screen,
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
                ui.set_height(410.0);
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
                    Tab::Screen => quality(ui, &mut s.screen, (1920, 1080)),
                    Tab::Look => look(ui, s),
                });
            });
        });
        outcome.close |= modal.should_close();
        outcome
    }

    fn profile(&mut self, ui: &mut Ui, s: &mut Settings, outcome: &mut Outcome) {
        heading(ui, "Profile picture");
        ui.horizontal(|ui| {
            if ui.add(primary(ui, "Choose a picture")).clicked() {
                outcome.picture = Some(true);
            }
            if ui.button("Remove").clicked() {
                outcome.picture = Some(false);
            }
        });
        ui.add_space(8.0);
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
        ui.add_space(8.0);
        heading(ui, "Your status, for everyone to see");
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.status)
                .char_limit(MAX_STATUS)
                .hint_text("What are you up to?")
                .desired_width(220.0);
            ui.add(edit.margin(Margin::symmetric(12, 8)));
            if ui.add(primary(ui, "Set")).clicked() {
                outcome.status = Some(self.status.clone());
            }
        });
        ui.add_space(8.0);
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
        ui.add_space(8.0);
        heading(ui, "This app");
        ui.checkbox(&mut s.flash, "Flash the taskbar when a message arrives");
        ui.checkbox(
            &mut s.sounds,
            "Play sounds for messages and for people joining a call",
        );
        ui.checkbox(&mut s.update, "Install updates automatically");
        ui.add_space(8.0);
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
                    ui.add(percent(value, 2.0)).labelled_by(label.id);
                    ui.end_row();
                }
            });
        ui.horizontal(|ui| {
            ui.label("Voice quality");
            for (bits, name) in VOICES {
                let hint = format!("{} kbit/s while you talk", bits / 1000);
                ui.selectable_value(&mut s.voice, bits, name)
                    .on_hover_text(hint);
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

pub fn percent(value: &mut f32, most: f32) -> egui::Slider<'_> {
    egui::Slider::new(value, 0.0..=most)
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

/// The choices for sharing a screen of this size.
pub fn quality(ui: &mut Ui, q: &mut Quality, (width, height): (u32, u32)) {
    heading(ui, "Resolution");
    ui.horizontal_wrapped(|ui| {
        for lines in HEIGHTS {
            let name = match lines {
                2160 => "4K".into(),
                lines => format!("{lines}p"),
            };
            ui.selectable_value(&mut q.height, lines, name);
        }
    });
    heading(ui, "Frames per second");
    ui.horizontal(|ui| {
        for fps in RATES {
            ui.selectable_value(&mut q.fps, fps, fps.to_string());
        }
    });
    heading(ui, "Bandwidth");
    ui.horizontal(|ui| {
        for (data, name) in [(0.5, "Save data"), (1.0, "Normal"), (2.0, "Best picture")] {
            ui.selectable_value(&mut q.data, data, name);
        }
    });
    let lines = q.height.min(height);
    let rate = q.bitrate(width * lines / height, lines) as f32 / 1e6;
    let hint = format!(
        "Up to {rate:.1} Mbit/s from you, and as much from the server to each viewer. \
        While sharing you see the speed you really get."
    );
    ui.label(RichText::new(hint).small().color(dim(ui)));
    graphics_card(ui, &mut q.card);
    if sound::SUPPORTED {
        ui.checkbox(&mut q.sound, "Share the sound of this computer")
            .on_hover_text("Everything that plays, except for Voicespeak itself");
    }
}

/// Everyone who sends or watches 4K needs this, because processors are too slow for it.
fn graphics_card(ui: &mut Ui, wanted: &mut bool) {
    ui.checkbox(wanted, "Use the graphics card to send and watch screens");
    if !*wanted {
        return;
    }
    let note = match card::state() {
        card::State::Ready(_, Some(encoder)) => format!("Ready, with {encoder}."),
        card::State::Ready(_, None) => {
            "Watching works. For sending, no supported graphics card or an old driver was \
            found, so the processor does that."
                .into()
        }
        card::State::Busy(step) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(step);
            });
            return;
        }
        state => {
            let ctx = ui.ctx().clone();
            if ui.button("Set it up").clicked() {
                let dir = eframe::storage_dir("Voicespeak").unwrap_or_default();
                card::prepare(dir, true, move || ctx.request_repaint());
            }
            match state {
                card::State::Failed(error) => error,
                _ => "Needed for smooth 4K, for you and for those who watch. Downloads the free program FFmpeg \
                    from github.com/BtbN once (60 to 180 MB)."
                    .into(),
            }
        }
    };
    ui.label(RichText::new(note).small().color(dim(ui)));
}

fn swatch(ui: &mut Ui, name: &str, fill: egui::Color32, chosen: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, chosen, name)
    });
    ui.painter().rect_filled(rect.shrink(4.0), 9, fill);
    if chosen || response.has_focus() {
        let ring = (2.0, ui.visuals().text_color());
        ui.painter().rect_stroke(rect, 12, ring, StrokeKind::Inside);
    }
    response.on_hover_text(name).clicked()
}

fn look(ui: &mut Ui, s: &mut Settings) {
    let look = &mut s.look;
    heading(ui, "Theme");
    ui.horizontal(|ui| {
        for (i, (name, ..)) in THEMES.iter().enumerate() {
            ui.selectable_value(&mut look.theme, i, *name);
        }
    });
    ui.add_space(6.0);
    heading(ui, "Accent");
    ui.horizontal(|ui| {
        for (name, color) in ACCENTS {
            let [r, g, b] = color;
            let fill = egui::Color32::from_rgb(r, g, b);
            if swatch(ui, name, fill, look.accent == color) {
                look.accent = color;
            }
        }
        ui.label("Your own");
        ui.color_edit_button_srgb(&mut look.accent);
    });
    ui.add_space(6.0);
    heading(ui, "Layout");
    ui.horizontal(|ui| {
        ui.selectable_value(&mut look.floating, false, "Columns");
        ui.selectable_value(&mut look.floating, true, "Floating cards");
    });
    ui.checkbox(&mut look.compact, "Compact messages");
    ui.add_space(6.0);
    heading(ui, "Corners");
    ui.add(egui::Slider::new(&mut look.rounding, 0..=24).show_value(false));
    ui.add_space(6.0);
    heading(ui, "Size");
    ui.horizontal(|ui| {
        for zoom in [0.8, 0.9, 1.0, 1.1, 1.25, 1.5] {
            ui.selectable_value(&mut look.zoom, zoom, format!("{:.0}%", zoom * 100.0));
        }
    });
    ui.add_space(6.0);
    if ui.button("Reset appearance").clicked() {
        *look = Look::default();
    }
}
