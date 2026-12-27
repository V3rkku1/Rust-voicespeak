use crate::{
    audio::{self, Controls},
    card,
    screen::{HEIGHTS, Quality, RATES},
    sound,
    theme::{self, ACCENTS, Look, THEMES, choose_color, dim, heading, icon, primary, toggle},
};
use eframe::egui::{self, Margin, RichText, Sense, StrokeKind, Ui, vec2};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};
use voicespeak::{MAX_BIO, MAX_NAME, MAX_STATUS, MIN_PASSWORD, Person};

use crate::Saved;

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

/// The groups that they are in, and their names. An empty group is the one before.
const TABS: [(&str, &str); 6] = [
    ("User settings", "My account"),
    ("", "Profile"),
    ("App settings", "Voice"),
    ("", "Screen share"),
    ("", "Appearance"),
    ("", "Notifications"),
];

pub struct Window {
    tab: usize,
    name: String,
    status: String,
    /// The status before it was changed here.
    old_status: String,
    bio: String,
    color: u32,
    /// The screen quality that running shares already use.
    pub screen: Quality,
    /// The recovery code of the account.
    code: String,
    /// The server on screen takes a password that the user chose.
    password: bool,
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
    /// The text about the user, and the color of their profile.
    pub profile: Option<(String, u32)>,
    /// Choose a profile picture, or remove it.
    pub picture: Option<bool>,
    /// The old password and the new one.
    pub change_password: Option<[String; 2]>,
}

impl Window {
    /// `me` is how the server on screen knows the user, if there is one.
    pub fn new(saved: &Saved, me: Option<&Person>, code: String, password: bool) -> Self {
        let own = || (String::new(), saved.bio.clone(), saved.color);
        let profile = |me: &Person| (me.status.clone(), me.bio.clone(), me.color);
        let (status, bio, color) = me.map_or_else(own, profile);
        Self {
            tab: 0,
            name: me.map_or(&saved.name, |me| &me.name).clone(),
            old_status: status.clone(),
            status,
            bio,
            color,
            screen: saved.settings.screen,
            code,
            password,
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
        face: Option<egui::TextureHandle>,
    ) -> Outcome {
        let mut outcome = Outcome::default();
        let mut tab = self.tab;
        let close = pages(ctx, "settings", &TABS, &mut tab, |ui, tab| match tab {
            0 => self.account(ui, &mut outcome),
            1 => self.profile(ui, &mut outcome, face),
            2 => self.voice(ui, s, controls, in_call),
            3 => quality(ui, &mut s.screen, (1920, 1080)),
            4 => look(ui, s),
            _ => {
                toggle(ui, &mut s.sounds, "Sounds for messages and people in calls");
                toggle(ui, &mut s.flash, "Flash the taskbar for new messages");
                ui.separator();
                toggle(ui, &mut s.update, "Install updates automatically");
                let version = env!("CARGO_PKG_VERSION");
                let version = format!("Version {version}. Emoji by Twemoji, CC-BY 4.0");
                ui.label(RichText::new(version).small().color(dim(ui)));
            }
        });
        if tab != self.tab {
            self.tab = tab;
            self.test = None;
        }
        outcome.close = close;
        outcome
    }

    fn account(&mut self, ui: &mut Ui, outcome: &mut Outcome) {
        heading(ui, "Your name");
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.name)
                .char_limit(MAX_NAME)
                .desired_width(260.0);
            ui.add(edit.margin(Margin::symmetric(12, 8)));
            let save = primary(ui, "Save");
            if ui.add_enabled(!self.name.trim().is_empty(), save).clicked() {
                outcome.rename = Some(self.name.trim().into());
            }
        });
        let faint = dim(ui);
        let note = |ui: &mut Ui, text: &str| ui.label(RichText::new(text).small().color(faint));
        note(ui, "Changes it on every server that you are connected to.");
        ui.add_space(12.0);
        heading(ui, "Recovery code");
        if ui.button("Copy my recovery code").clicked() {
            ui.ctx().copy_text(self.code.clone());
        }
        note(
            ui,
            "Your account is only on this computer. With this code you get it back on another one, so keep it somewhere safe. Never show it to anybody: whoever has it is you, on every server that you joined with a link only.",
        );
        if !self.password {
            return;
        }
        ui.add_space(12.0);
        heading(ui, "Change your password on this server");
        ui.horizontal(|ui| {
            for (value, hint) in self.passwords.iter_mut().zip(["Current", "New"]) {
                let edit = egui::TextEdit::singleline(value)
                    .password(true)
                    .hint_text(hint)
                    .desired_width(140.0);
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
    }

    fn profile(&mut self, ui: &mut Ui, outcome: &mut Outcome, face: Option<egui::TextureHandle>) {
        heading(ui, "Avatar");
        ui.horizontal(|ui| {
            theme::avatar(ui, &self.name, face, 64.0, None);
            if ui.add(primary(ui, "Change avatar")).clicked() {
                outcome.picture = Some(true);
            }
            if ui.button("Remove avatar").clicked() {
                outcome.picture = Some(false);
            }
        });
        ui.add_space(12.0);
        heading(ui, "Custom status");
        let status = egui::TextEdit::singleline(&mut self.status)
            .char_limit(MAX_STATUS)
            .hint_text("What are you up to?")
            .desired_width(420.0);
        ui.add(status.margin(Margin::symmetric(12, 8)));
        ui.add_space(12.0);
        heading(ui, "About me");
        let bio = egui::TextEdit::multiline(&mut self.bio)
            .char_limit(MAX_BIO)
            .hint_text("You can use **bold** and more here")
            .desired_rows(4)
            .desired_width(420.0);
        ui.add(bio.margin(Margin::symmetric(12, 8)));
        ui.add_space(12.0);
        heading(ui, "Banner color");
        choose_color(ui, &mut self.color);
        ui.add_space(16.0);
        if ui.add(primary(ui, "Save changes")).clicked() {
            let changed = self.status != self.old_status;
            outcome.status = changed.then(|| self.status.clone());
            outcome.profile = Some((self.bio.clone(), self.color));
        }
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
        toggle(ui, &mut s.denoise, "Noise suppression");
        toggle(ui, &mut s.push_to_talk, "Push to talk");
        ui.add_enabled_ui(s.push_to_talk, |ui| {
            ui.horizontal(|ui| {
                ui.label("Shortcut");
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

/// Covers the window with a list of pages on the left and the chosen one next to it.
/// Tells whether to close.
pub fn pages(
    ctx: &egui::Context,
    id: &'static str,
    tabs: &[(&str, &str)],
    tab: &mut usize,
    add: impl FnOnce(&mut Ui, usize),
) -> bool {
    const LIST: f32 = 216.0;
    let all = ctx.content_rect();
    let visuals = ctx.global_style().visuals.clone();
    let mut close = false;
    let modal = egui::Modal::new(id.into()).frame(egui::Frame::new());
    let modal = modal.show(ctx, |ui| {
        ui.allocate_exact_size(all.size(), Sense::hover());
        // In the middle, but the list reaches the edge.
        let left = all.left() + LIST + ((all.width() - 960.0) / 2.0).max(0.0);
        let list = all.with_max_x(left);
        let back = visuals.window_fill;
        let page = back.lerp_to_gamma(visuals.extreme_bg_color, 0.4);
        ui.painter().rect_filled(all, 0, page);
        ui.painter().rect_filled(list, 0, back);
        let part = |rect| egui::UiBuilder::new().max_rect(rect);
        let list = list.with_min_x(left - LIST).shrink2(vec2(12.0, 40.0));
        ui.scope_builder(part(list), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for (i, (group, name)) in tabs.iter().enumerate() {
                if !group.is_empty() {
                    ui.add_space(if i == 0 { 0.0 } else { 12.0 });
                    heading(ui, group);
                }
                if theme::tab(ui, name, *tab == i).clicked() {
                    *tab = i;
                }
            }
        });
        let right = (left + 700.0).min(all.right() - 72.0);
        let page = all.with_min_x(left + 32.0).with_max_x(right);
        ui.scope_builder(part(page.with_min_y(all.top() + 40.0)), |ui| {
            let area = egui::ScrollArea::vertical().auto_shrink(false);
            area.id_salt((id, *tab)).show(ui, |ui| {
                ui.label(theme::bold(tabs[*tab].1).size(20.0));
                ui.add_space(16.0);
                // Beside the scroll bar, and with labels in the middle of their rows.
                ui.set_max_width(ui.available_width() - 16.0);
                ui.spacing_mut().interact_size.y = 32.0;
                add(ui, *tab);
                ui.add_space(40.0);
            });
        });
        let at = egui::pos2(right + 16.0, all.top() + 36.0);
        let corner = egui::Rect::from_min_size(at, vec2(40.0, 64.0));
        ui.scope_builder(part(corner), |ui| {
            ui.vertical_centered(|ui| {
                close = icon(ui, "✖", "Close settings", None, 36.0).clicked();
                ui.label(theme::bold("ESC").small().color(dim(ui)));
            });
        });
    });
    close || modal.should_close()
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
        toggle(ui, &mut q.sound, "Share the sound of this computer")
            .on_hover_text("Everything that plays, except for Voicespeak itself");
    }
}

/// Everyone who sends or watches 4K needs this, because processors are too slow for it.
fn graphics_card(ui: &mut Ui, wanted: &mut bool) {
    toggle(
        ui,
        wanted,
        "Use the graphics card to send and watch screens",
    );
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
    toggle(ui, &mut look.compact, "Compact messages");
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
