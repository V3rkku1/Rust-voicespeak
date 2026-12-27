//! What a server has beyond channels and calls: threads, events, GIFs, stickers, sounds, voice messages, friends, bots and the audit log.
// Skipped: a calendar to pick days from, a list of them does it. Slash commands of bots, which read messages like everybody else.
use super::{
    windows::{Managing, field},
    *,
};
use crate::{clip::Player, files::Gif, host};
use chrono::Days;

/// An event that is being written.
pub struct Plan {
    event: Event,
    /// Counted from today.
    day: u32,
    hour: u32,
    minute: u32,
}

/// The search for GIFs.
#[derive(Default)]
pub struct Gifs {
    /// What is in the field, and since when.
    typed: Option<(String, Instant)>,
    /// What was last searched for, and what that found.
    asked: Option<String>,
    found: Vec<Gif>,
    error: String,
}

/// How far a file that plays got, like `1:05`.
fn clock(seconds: f32) -> String {
    let seconds = seconds as u32;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn day(from_today: u32) -> chrono::NaiveDate {
    Local::now().date_naive() + Days::new(from_today.into())
}

fn day_name(from_today: u32) -> String {
    match from_today {
        0 => "Today".into(),
        1 => "Tomorrow".into(),
        n => day(n).format("%A, %-d %B").to_string(),
    }
}

impl Plan {
    fn new(mut event: Event) -> Self {
        if event.start == 0 {
            // The next full hour that leaves some time.
            event.start = now() + 2 * 3_600_000 - now() % 3_600_000;
        }
        let start = local(event.start);
        let days = (start.date_naive() - day(0)).num_days();
        let part = |format| start.format(format).to_string().parse().unwrap_or(0);
        Self {
            day: days.max(0) as u32,
            hour: part("%H"),
            minute: part("%M"),
            event,
        }
    }

    /// `None` if clocks jump over that time.
    fn start(&self) -> Option<u64> {
        let time = day(self.day).and_hms_opt(self.hour, self.minute, 0)?;
        let time = time.and_local_timezone(Local).earliest()?;
        Some(time.timestamp_millis() as u64)
    }
}

/// Why the server or this app would not take this name for an emoji, a sticker or a sound.
fn name_problem(name: &str, extras: &[Extra]) -> Option<&'static str> {
    let odd = |c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !(2..=MAX_NAME).contains(&name.len()) || name.contains(odd) {
        Some("A name has at least 2 lowercase letters, digits and underscores.")
    } else if extras.iter().any(|e| e.name == name) || emoji::named(name).is_some() {
        Some("That name is taken.")
    } else {
        None
    }
}

/// Marks a program.
pub fn bot_tag(ui: &mut Ui, p: &Person) {
    if p.bot {
        let tag = bold(" BOT ").size(10.0).color(Color32::WHITE);
        let blue = theme::rgb(0x5865f2);
        ui.label(tag.background_color(blue));
    }
}

/// A card on something that is a card already, or on messages.
fn framed(ui: &Ui, margin: i8) -> Frame {
    let line = ui.visuals().widgets.noninteractive.bg_stroke;
    card(ui, margin).stroke(line).corner_radius(8)
}

fn note(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).small().color(dim(ui)));
}

impl Session {
    pub(super) fn extras(&self, kind: Kind) -> impl Iterator<Item = &Extra> {
        self.server.extras.iter().filter(move |e| e.kind == kind)
    }

    /// The picture of an emoji or a sticker of the server. `code` is its name, with colons.
    pub(super) fn own_picture(&self, code: &str) -> Option<egui::TextureHandle> {
        let name = code.strip_prefix(':')?.strip_suffix(':')?;
        let is_it = |e: &&Extra| e.name == name && e.kind != Kind::Sound;
        match self
            .files
            .preview(&self.server.extras.iter().find(is_it)?.file)
        {
            Preview::Ready(picture) => Some(picture),
            _ => None,
        }
    }

    pub(super) fn sticker(&self, text: &str) -> Option<egui::TextureHandle> {
        let is_it = |e: &Extra| text[1..].strip_suffix(':') == Some(&e.name);
        let found = text.starts_with(':') && self.extras(Kind::Sticker).any(is_it);
        self.own_picture(text).filter(|_| found)
    }

    /// Each emoji of the server as people write it.
    pub(super) fn codes(&self) -> Vec<String> {
        let emoji = self.extras(Kind::Emoji);
        emoji.map(|e| format!(":{}:", e.name)).collect()
    }

    /// Text without mentions, like what people write about themselves.
    pub(super) fn plain_text(&self, ui: &mut Ui, text: &str) {
        let codes = self.codes();
        let known = text::Known {
            names: codes.iter().map(String::as_str).collect(),
            picture: &|code| self.own_picture(code),
        };
        text::show(ui, text, &known);
    }

    /// The thread below a message.
    pub(super) fn thread_of(&self, message: u64) -> Option<&Room> {
        self.rooms.iter().find(|r| r.starter == Some(message))
    }

    /// The threads of a channel that are worth showing below it, newest first.
    // shortcut: ten and those with something new, add a list of all of them if people miss old ones.
    pub(super) fn threads_below(&self, room: &Room, folded: bool) -> Vec<Room> {
        let place = |r: &Room| View::Chat(Place::Room(r.id));
        let threads = self.rooms.iter().rev();
        let threads: Vec<_> = threads.filter(|t| t.parent == Some(room.id)).collect();
        let here = |t: &&Room| self.view == place(t);
        let open = !folded && (self.view == place(room) || threads.iter().any(here));
        let threads = threads.into_iter().enumerate();
        let shown = threads.filter(|(n, t)| {
            let place = Place::Room(t.id);
            open && *n < 10 || here(t) || self.unread.contains_key(&place) && !self.is_muted(place)
        });
        shown.map(|(_, t)| t.clone()).collect()
    }

    pub fn thread_window(&mut self, ctx: &egui::Context, env: &Env) {
        let Some((message, mut name)) = self.naming.take() else {
            return;
        };
        let modal = egui::Modal::new("thread".into()).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(bold("Create thread").size(20.0));
            note(
                ui,
                "A place to talk about this message without filling the channel.",
            );
            let edit = field(ui, "Thread name", &mut name, MAX_NAME, "");
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.memory(|m| m.focused().is_none()) {
                edit.request_focus();
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let ready = !name.trim().is_empty();
                let create = ui.add_enabled(ready, primary(ui, "Create thread"));
                if create.clicked() || enter && ready {
                    let name = name.clone();
                    env.net.send(&ClientMsg::CreateThread { message, name });
                    self.opening = Some(message);
                    ui.memory_mut(|m| m.request_focus("draft".into()));
                    return true;
                }
                ui.button("Cancel").clicked()
            })
            .inner
        });
        if !modal.inner && !modal.should_close() {
            self.naming = Some((message, name));
        }
    }

    /// Tells about an event that begins, to those who want to come.
    pub fn remind(&mut self, ctx: &egui::Context) {
        let begins = |e: &&Event| {
            let since = now().checked_sub(e.start);
            e.going.contains(&self.me) && since.is_some_and(|s| s < 600_000)
        };
        let new = |e: &&Event| !self.reminded.contains(&e.id);
        let found = self.events.iter().filter(begins).find(new);
        if let Some((id, title)) = found.map(|e| (e.id, e.title.clone())) {
            self.reminded.insert(id);
            self.notice(format!("“{title}” begins"));
            self.wants.push(Want::Chime(audio::MENTION));
        }
        // Nothing else may draw the window until then.
        let mine = self.events.iter().filter(|e| e.going.contains(&self.me));
        if let Some(wait) = mine.filter_map(|e| e.start.checked_sub(now())).min() {
            ctx.request_repaint_after(Duration::from_millis(wait + 1));
        }
    }

    pub fn events_window(&mut self, ctx: &egui::Context, env: &Env) {
        if !self.events_open {
            return;
        }
        let mut plan = self.plan.take();
        let modal = egui::Modal::new("events".into()).show(ctx, |ui| {
            ui.set_width(460.0);
            if let Some(writing) = &mut plan {
                if self.event_form(ui, env, writing) {
                    plan = None;
                }
                return false;
            }
            ui.horizontal(|ui| {
                ui.label(bold("Events").size(20.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let close = icon(ui, "✖", "Close", None, 30.0).clicked();
                    ui.add_space(8.0);
                    ui.spacing_mut().button_padding = vec2(12.0, 6.0);
                    if ui.add(primary(ui, "Create event")).clicked() {
                        plan = Some(Plan::new(Event::default()));
                    }
                    close
                })
                .inner
            })
            .inner
                | self.event_list(ui, env, &mut plan)
        });
        self.plan = plan;
        // Esc leaves the form first.
        if self.plan.is_some() {
            self.plan.take_if(|_| modal.should_close());
        } else if modal.inner || modal.should_close() {
            self.events_open = false;
        }
    }

    /// Tells if the window should close, because the user goes somewhere.
    fn event_list(&mut self, ui: &mut Ui, env: &Env, plan: &mut Option<Plan>) -> bool {
        if self.events.is_empty() {
            ui.add_space(8.0);
            note(
                ui,
                "Nothing is planned. Anybody can create an event, and those who are coming hear a sound when it begins.",
            );
        }
        let mut join = None;
        let most = ui.ctx().content_rect().height() * 0.7;
        let area = egui::ScrollArea::vertical().max_height(most);
        area.show(ui, |ui| {
            for e in &self.events {
                let started = e.start <= now();
                framed(ui, 14).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let start = local(e.start);
                    let (time, color) = match started {
                        true => ("Happening now".into(), live(ui)),
                        false => (start.format("%A, %-d %B, %H:%M").to_string(), accent(ui)),
                    };
                    ui.label(bold(time).small().color(color));
                    ui.label(bold(&e.title).size(17.0));
                    let place = e.room.map(|r| format!("🔊 {}, ", self.room_name_of(r)));
                    let by = format!("{}by {}", place.unwrap_or_default(), self.name(e.author));
                    note(ui, &by);
                    if !e.text.is_empty() {
                        self.plain_text(ui, &e.text);
                    }
                    ui.horizontal_wrapped(|ui| {
                        let mine = e.going.contains(&self.me);
                        let label = format!("✔ I am coming — {}", e.going.len());
                        let names: Vec<_> = e.going.iter().map(|id| self.name(*id)).collect();
                        let button = ui.add(egui::Button::new(label).selected(mine));
                        if button.clicked() {
                            env.net.send(&ClientMsg::Going {
                                id: e.id,
                                on: !mine,
                            });
                        }
                        if !names.is_empty() {
                            button.on_hover_text(names.join(", "));
                        }
                        if let Some(room) = e.room.filter(|_| started)
                            && ui.button("Join voice").clicked()
                        {
                            join = Some(room);
                        }
                        if e.author == self.me || self.may(MANAGE_ROOMS) {
                            if ui.button("Edit").clicked() {
                                *plan = Some(Plan::new(e.clone()));
                            }
                            let red = RichText::new("Delete").color(alert(ui));
                            if ui.button(red).clicked() {
                                env.net.send(&ClientMsg::DeleteEvent { id: e.id });
                            }
                        }
                    });
                });
            }
        });
        if let Some(room) = join {
            self.go(env, View::Voice(room));
        }
        join.is_some()
    }

    /// Tells when it is done.
    fn event_form(&self, ui: &mut Ui, env: &Env, plan: &mut Plan) -> bool {
        let new = plan.event.id == 0;
        let title = if new { "Create event" } else { "Edit event" };
        ui.label(bold(title).size(20.0));
        let hint = "What is it?";
        field(ui, "Event name", &mut plan.event.title, MAX_TITLE, hint);
        let hint = "Whatever people should know";
        field(ui, "Description", &mut plan.event.text, 1000, hint);
        ui.add_space(6.0);
        heading(ui, "When");
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("day")
                .width(200.0)
                .selected_text(day_name(plan.day))
                .show_ui(ui, |ui| {
                    for n in 0..=180 {
                        ui.selectable_value(&mut plan.day, n, day_name(n));
                    }
                });
            let two = |n: f64, _| format!("{n:02}");
            let number = |value, most| {
                let number = egui::DragValue::new(value).range(0..=most).speed(0.1);
                number.custom_formatter(two)
            };
            ui.add(number(&mut plan.hour, 23)).on_hover_text("Hour");
            ui.label(":");
            ui.add(number(&mut plan.minute, 59)).on_hover_text("Minute");
        });
        ui.add_space(6.0);
        heading(ui, "Where");
        let place = |room: Option<u32>| match room {
            Some(id) => format!("🔊 {}", self.room_name_of(id)),
            None => "Somewhere else".into(),
        };
        egui::ComboBox::from_id_salt("where")
            .width(200.0)
            .selected_text(place(plan.event.room))
            .show_ui(ui, |ui| {
                let voice = self.rooms.iter().filter(|r| r.voice).map(|r| Some(r.id));
                for room in [None].into_iter().chain(voice) {
                    ui.selectable_value(&mut plan.event.room, room, place(room));
                }
            });
        ui.add_space(12.0);
        let same = (!new).then_some(plan.event.start);
        let start = plan.start().filter(|s| *s > now() || Some(*s) == same);
        if start.is_none() {
            note(ui, "That time is over.");
        }
        ui.horizontal(|ui| {
            let ready = start.is_some() && !plan.event.title.trim().is_empty();
            let save = primary(ui, if new { "Create event" } else { "Save" });
            if ui.add_enabled(ready, save).clicked() {
                env.net.send(&ClientMsg::SaveEvent(Event {
                    start: start.unwrap_or_default(),
                    ..plan.event.clone()
                }));
                return true;
            }
            ui.button("Cancel").clicked()
        })
        .inner
    }

    /// The popup next to the message being written. Tells when something was chosen.
    pub(super) fn gif_page(&mut self, ui: &mut Ui, part: &mut String) -> bool {
        const COLUMN: f32 = 118.0;
        ui.set_width(3.0 * COLUMN + 12.0);
        if self.server.gif_key.is_empty() {
            note(
                ui,
                "The owner of this server can turn on GIFs in the server settings. You can always upload one as a file.",
            );
            return false;
        }
        emoji::search_field(ui, part, "Search GIPHY");
        let words = part.trim();
        let gifs = &mut self.gifs;
        if gifs.typed.as_ref().is_none_or(|(old, _)| old != words) {
            gifs.typed = Some((words.into(), Instant::now()));
        }
        if gifs.asked.as_deref() != Some(words) {
            // Not for every letter.
            const PAUSE: Duration = Duration::from_millis(500);
            let still = |(_, since): &(_, Instant)| since.elapsed() > PAUSE;
            if gifs.asked.is_none() || gifs.typed.as_ref().is_some_and(still) {
                gifs.asked = Some(words.into());
                gifs.error.clear();
                self.files.find_gifs(&self.server.gif_key, words);
            }
            ui.ctx().request_repaint_after(PAUSE);
        }
        if !self.gifs.error.is_empty() {
            ui.label(RichText::new(&self.gifs.error).color(alert(ui)));
        }
        let mut chosen = None;
        let height = ui.available_height() - 24.0;
        let area = egui::ScrollArea::vertical().max_height(height);
        area.auto_shrink(false).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                for gif in &self.gifs.found {
                    let picture = match self.files.web_preview(&gif.small) {
                        Preview::Ready(picture) => Some(picture),
                        _ => None,
                    };
                    let button = emoji::own_button(ui, picture.as_ref(), COLUMN, &gif.title);
                    if button.clicked() {
                        chosen = Some(gif.clone());
                    }
                }
            });
        });
        note(ui, "Powered by GIPHY, which sees what you search for.");
        if let (Some(gif), View::Chat(place)) = (&chosen, self.view) {
            self.files.send_gif(gif.clone(), place, self.reply.take());
            self.sent = Some(Instant::now());
        }
        chosen.is_some()
    }

    pub fn gifs_found(&mut self, words: &str, found: Result<Vec<Gif>, String>) {
        if self.gifs.asked.as_deref() != Some(words) {
            return;
        }
        self.files.forget_web();
        self.gifs.found = found.unwrap_or_else(|e| {
            self.gifs.error = e;
            vec![]
        });
    }

    /// Lets a search that failed start again.
    pub(super) fn retry_gifs(&mut self) {
        self.gifs.asked.take_if(|_| !self.gifs.error.is_empty());
    }

    pub(super) fn sticker_page(&mut self, ui: &mut Ui, env: &Env) -> bool {
        const COLUMN: f32 = 118.0;
        ui.set_width(3.0 * COLUMN + 12.0);
        if self.extras(Kind::Sticker).next().is_none() {
            note(
                ui,
                "This server has no stickers yet. They are added in the server settings.",
            );
        }
        let mut chosen = None;
        let area = egui::ScrollArea::vertical().auto_shrink(false);
        area.show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                for sticker in self.extras(Kind::Sticker) {
                    let code = format!(":{}:", sticker.name);
                    let picture = self.own_picture(&code);
                    if emoji::own_button(ui, picture.as_ref(), COLUMN, &code).clicked() {
                        chosen = Some(code);
                    }
                }
            });
        });
        let (Some(text), View::Chat(place)) = (chosen, self.view) else {
            return false;
        };
        env.net.send(&ClientMsg::Chat {
            place,
            text,
            reply: self.reply.take(),
            file: None,
        });
        self.sent = Some(Instant::now());
        true
    }

    /// A button with the sounds of the server.
    pub(super) fn soundboard(&self, ui: &mut Ui, env: &Env) {
        let button = icon(ui, "🎵", "Soundboard", None, 44.0);
        Popup::menu(&button)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .width(280.0)
            .show(|ui| {
                heading(ui, "Everybody in the call hears it");
                if self.extras(Kind::Sound).next().is_none() {
                    note(
                        ui,
                        "There are no sounds yet. They are added in the server settings.",
                    );
                }
                ui.horizontal_wrapped(|ui| {
                    for sound in self.extras(Kind::Sound) {
                        if ui.button(format!("🔊 {}", sound.name)).clicked() {
                            env.net.send(&ClientMsg::PlaySound { id: sound.id });
                        }
                    }
                });
            });
    }

    /// Takes the place of the field for writing while a voice message is recorded. Tells if it did.
    pub(super) fn recording(&mut self, ui: &mut Ui, place: Place) -> bool {
        let Some(recorder) = &self.recorder else {
            return false;
        };
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        let broken = recorder.controls.failed.load(Relaxed);
        let seconds = recorder.seconds() as f32;
        let level = recorder.controls.level();
        let (mut send, mut cancel) = (false, false);
        let bar = card(ui, 6).fill(ui.visuals().extreme_bg_color);
        bar.corner_radius(8).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_size(vec2(ui.available_width(), 34.0));
                ui.add_space(8.0);
                let (dot, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                let radius = if level > SPEAKING { 8.0 } else { 5.0 };
                ui.painter().circle_filled(dot.center(), radius, RED);
                ui.label(format!("Recording a voice message, {}", clock(seconds)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    send = ui.add(primary(ui, "Send")).clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        });
        // As high as with the line about who is typing.
        ui.label(RichText::new("").small());
        cancel |= ui.input(|i| i.key_pressed(egui::Key::Escape));
        if broken {
            self.recorder = None;
            self.notice("The microphone stopped working");
        } else if send && let Some(recorder) = self.recorder.take() {
            match recorder.finish() {
                Some(data) => {
                    let name = format!("Voice message, {seconds} s.ogg");
                    let reply = self.reply.take();
                    self.files.send_data(name, data, place, reply);
                    self.sent = Some(Instant::now());
                }
                None => self.notice("Nothing was heard. Check the microphone in the settings"),
            }
        } else if cancel {
            self.recorder = None;
        }
        true
    }

    /// A sound file in a message.
    pub(super) fn sound(&self, ui: &mut Ui, file: &FileInfo, action: &mut Option<Action>) {
        let player = self.player.as_ref().filter(|p| p.file == file.id);
        let state = player.and_then(Player::state);
        let playing = state.is_some_and(|(.., paused)| !paused);
        framed(ui, 8).show(ui, |ui| {
            ui.set_width(ui.available_width().min(340.0));
            ui.horizontal(|ui| {
                let (glyph, label) = if playing {
                    ("⏸", "Pause")
                } else {
                    ("▶", "Play")
                };
                if icon(ui, glyph, label, Some(accent(ui)), 36.0).clicked() {
                    match player.filter(|_| state.is_some()) {
                        Some(player) => player.pause(playing),
                        None => *action = Some(Action::Play(file.clone())),
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon(ui, "💾", "Save this file", None, 28.0).clicked() {
                        *action = Some(Action::Save(file.clone()));
                    }
                    let Some((mut at, length, _)) = state else {
                        let detail = match player {
                            Some(_) => "Loading".into(),
                            None => size(file.size),
                        };
                        two_lines(ui, RichText::new(&file.name), &detail, dim(ui));
                        return;
                    };
                    ui.label(format!("{} / {}", clock(at), clock(length)));
                    ui.spacing_mut().slider_width = ui.available_width() - 8.0;
                    let slider = egui::Slider::new(&mut at, 0.0..=length).show_value(false);
                    if ui.add(slider).changed()
                        && let Some(player) = player
                    {
                        player.seek(at);
                    }
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                });
            });
        });
    }

    /// Plays a file, instead of the one before.
    pub(super) fn play(&mut self, env: &Env, file: &str) {
        let (speakers, volume) = (env.settings.speakers.clone(), env.settings.volume);
        // First, or both would be heard.
        self.player = None;
        self.player = Some(Player::start(&self.files, file, speakers, volume));
    }

    pub(super) fn check_player(&mut self) {
        if let Some(player) = self.player.take_if(|p| p.is_over())
            && player.failed.load(Relaxed)
        {
            self.notice("This sound cannot be played here. Save it to use another program");
        }
    }

    /// Friends, and those who would like to be. The second value tells which.
    pub fn friends(&self) -> Vec<(&Person, bool)> {
        let (asked, asked_by) = &self.friends;
        let people = self.others().filter(|p| asked_by.contains(&p.id));
        let people = people.filter(|p| !self.quiet.people.contains(&p.id));
        people.map(|p| (p, asked.contains(&p.id))).collect()
    }

    pub(super) fn receive_friends(&mut self, asked: Vec<u32>, asked_by: Vec<u32>) {
        let before = std::mem::replace(&mut self.friends, (asked, asked_by));
        // The first list comes with the login.
        if !std::mem::replace(&mut self.friends_known, true) {
            return;
        }
        let friends = self.friends();
        let new = friends.iter().find(|(p, _)| !before.1.contains(&p.id));
        let text = new.map(|(p, friend)| match friend {
            true => format!("You and {} are friends now", p.name),
            false => format!(
                "{} would like to be friends. Answer on the friends page",
                p.name
            ),
        });
        if let Some(text) = text {
            self.notice(text);
            self.wants.push(Want::Chime(audio::MESSAGE));
        }
    }

    /// What is in the menu of a person about being friends.
    pub(super) fn friend_menu(&self, ui: &mut Ui, env: &Env, p: &Person) {
        if p.bot || p.gone || p.banned {
            return;
        }
        let (asked, asked_by) = &self.friends;
        let (asked, asked_by) = (asked.contains(&p.id), asked_by.contains(&p.id));
        let (label, on) = match (asked, asked_by) {
            (true, true) => ("Remove friend", false),
            (true, false) => ("Take back friend request", false),
            (false, true) => ("Accept friend request", true),
            (false, false) => ("Add friend", true),
        };
        let mut send = |label, on| {
            if menu_item(ui, label, "👥", None) {
                env.net.send(&ClientMsg::Friend { id: p.id, on });
            }
        };
        send(label, on);
        if asked_by && !asked {
            send("Decline friend request", false);
        }
    }

    /// Opens the messages with somebody.
    pub fn write_to(&mut self, id: u32) {
        self.open_dm(id);
        self.show(View::Chat(Place::Dm(id)));
    }

    /// Emoji, stickers and sounds.
    pub(super) fn extras_page(&mut self, ui: &mut Ui, env: &Env, m: &mut Managing) {
        note(
            ui,
            "People write emoji as :name:, also as reactions. A sticker is a large picture that is a message of its own. Sounds are for calls, and only their first 5 seconds are used.",
        );
        let hint = "party_cat";
        let name = field(ui, "Name of the new one", &mut m.extra, MAX_NAME, hint);
        if name.changed() {
            m.extra = m.extra.to_lowercase().replace([' ', '-'], "_");
        }
        let problem = name_problem(&m.extra, &self.server.extras);
        if let Some(problem) = problem.filter(|_| !m.extra.is_empty()) {
            note(ui, problem);
        }
        ui.add_space(4.0);
        ui.add_enabled_ui(problem.is_none(), |ui| {
            ui.horizontal(|ui| {
                for (kind, label) in [
                    (Kind::Emoji, "Add as emoji"),
                    (Kind::Sticker, "Add as sticker"),
                    (Kind::Sound, "Add as sound"),
                ] {
                    if ui.button(label).clicked() {
                        self.files.pick_extra(kind, std::mem::take(&mut m.extra));
                    }
                }
            });
        });
        let mut play = None;
        for (kind, title) in [
            (Kind::Emoji, "Emoji"),
            (Kind::Sticker, "Stickers"),
            (Kind::Sound, "Sounds"),
        ] {
            ui.add_space(16.0);
            heading(ui, &format!("{title} — {}", self.extras(kind).count()));
            for extra in self.extras(kind) {
                ui.horizontal(|ui| {
                    let code = format!(":{}:", extra.name);
                    if kind == Kind::Sound {
                        if icon(ui, "▶", &format!("Play {code}"), None, 40.0).clicked() {
                            play = Some(extra.file.clone());
                        }
                    } else {
                        let picture = self.own_picture(&code);
                        emoji::own_button(ui, picture.as_ref(), 40.0, &code);
                    }
                    ui.label(if kind == Kind::Sound {
                        extra.name.clone()
                    } else {
                        code.clone()
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let red = Some(alert(ui));
                        if icon(ui, "🗑", &format!("Delete {code}"), red, 32.0).clicked() {
                            env.net.send(&ClientMsg::DeleteExtra { id: extra.id });
                        }
                    });
                });
            }
        }
        if let Some(file) = play {
            self.play(env, &file);
        }
    }

    pub(super) fn bots_page(&mut self, ui: &mut Ui, env: &Env, m: &mut Managing) {
        note(
            ui,
            "A bot is a member that a program controls. The readme of Voicespeak tells how to write one. Give it roles by clicking its name in the member list.",
        );
        field(ui, "Name of the new bot", &mut m.bot, MAX_NAME, "Weather");
        ui.add_space(4.0);
        let ready = !m.bot.trim().is_empty();
        if ui.add_enabled(ready, primary(ui, "Add bot")).clicked() {
            let name = std::mem::take(&mut m.bot);
            env.net.send(&ClientMsg::AddBot { name });
        }
        if let Some((id, token)) = &self.token {
            ui.add_space(12.0);
            framed(ui, 14).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(bold(format!("The token of {}", self.name(*id))).size(16.0));
                note(
                    ui,
                    "Copy it now, it is not shown again. Whoever has it can write as the bot, so keep it secret.",
                );
                let copy = |ui: &mut Ui, text: &str| {
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Copy").clicked() {
                                ui.ctx().copy_text(text.into());
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let text = RichText::new(text).monospace();
                                ui.add(egui::Label::new(text).truncate());
                            });
                        });
                    });
                };
                copy(ui, token);
                ui.add_space(8.0);
                heading(ui, "Web address that lets it write in a channel");
                let text = self.rooms.iter().filter(|r| !r.voice);
                let first = first_room(&self.rooms);
                let room = m.hook.unwrap_or(match first {
                    View::Chat(Place::Room(id)) => id,
                    _ => 0,
                });
                egui::ComboBox::from_id_salt("hook")
                    .selected_text(format!("#{}", self.room_name_of(room)))
                    .show_ui(ui, |ui| {
                        for r in text {
                            let chosen = room == r.id;
                            if ui.selectable_label(chosen, format!("#{}", r.name)).clicked() {
                                m.hook = Some(r.id);
                            }
                        }
                    });
                // The app itself uses another port, which changes.
                let base = match env.mine {
                    true => format!("https://127.0.0.1:{}", host::PORT),
                    false => self.files.base().into(),
                };
                let url = format!("{base}/hook/{room}/{token}");
                copy(ui, &url);
                note(ui, "For example, in a terminal:");
                let json = r#"-H "Content-Type: application/json" -d "{\"content\": \"Hello\"}""#;
                copy(ui, &format!("curl -k {json} {url}"));
            });
        }
        ui.add_space(16.0);
        let bots: Vec<_> = self.others().filter(|p| p.bot).cloned().collect();
        heading(ui, &format!("Bots — {}", bots.len()));
        for bot in bots {
            ui.horizontal(|ui| {
                let picture = avatar(ui, &bot.name, self.picture(bot.id), 32.0, None);
                dot(ui, picture, presence_of(&bot), ui.visuals().window_fill);
                ui.label(&bot.name);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let red = RichText::new("Remove").color(alert(ui));
                    if ui.button(red).clicked() {
                        self.ask = Some(Ask::Kick(bot.id));
                    }
                    let new = ui.button("New token");
                    let new = new.on_hover_text("The old one stops working");
                    if new.clicked() {
                        env.net.send(&ClientMsg::ResetBot { id: bot.id });
                    }
                });
            });
        }
    }

    pub(super) fn log_page(&self, ui: &mut Ui) {
        note(
            ui,
            "What people with permissions did in the last 90 days, newest first.",
        );
        ui.add_space(8.0);
        for deed in &self.deeds {
            ui.horizontal_wrapped(|ui| {
                let time = RichText::new(when(deed.time)).small().color(dim(ui));
                ui.label(time);
                ui.label(bold(self.name(deed.who)));
                ui.label(&deed.what);
            });
        }
        if self.deeds.is_empty() {
            note(ui, "Nothing yet.");
        }
    }

    /// Which cameras there are is known after a moment.
    pub(super) fn find_cameras(&self, env: &Env, ctx: &egui::Context) {
        let (events, ctx) = (env.net.events_tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = events.send(match crate::card::cameras() {
                Ok(cameras) => net::Event::Cameras(cameras),
                Err(e) => net::Event::Notice(e.into()),
            });
            ctx.request_repaint();
        });
    }

    pub fn cameras_found(&mut self, net: &Net, ctx: &egui::Context, all: Vec<(String, String)>) {
        match &all[..] {
            _ if !self.in_call() || self.camera.is_some() => {}
            [(camera, _)] => self.start_camera(net, ctx, camera.clone()),
            _ => self.cameras = all,
        }
    }

    fn start_camera(&mut self, net: &Net, ctx: &egui::Context, camera: String) {
        self.cameras.clear();
        net.send(&ClientMsg::Camera { on: true });
        let quality = Quality {
            height: 720,
            sound: false,
            ..Default::default()
        };
        let outs = [net.out.clone(), net.video.clone()];
        let (events, own) = (net.events_tx.clone(), (self.me, net.frames.clone()));
        let what = What::Camera(camera);
        let ctx = ctx.clone();
        self.camera = Some(Share::start(what, quality, outs, events, ctx, own));
    }

    pub fn stop_camera(&mut self, net: &Net) {
        self.cameras.clear();
        if self.camera.take().is_some() {
            net.send(&ClientMsg::Camera { on: false });
        }
    }

    pub(super) fn camera_window(&mut self, ctx: &egui::Context, env: &Env) {
        if self.cameras.is_empty() {
            return;
        }
        let mut chosen = None;
        let modal = egui::Modal::new("camera".into()).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(bold("Which camera?").size(20.0));
            for (camera, name) in &self.cameras {
                if menu_item(ui, name, "📷", None) {
                    chosen = Some(camera.clone());
                }
            }
            ui.button("Cancel").clicked()
        });
        if let Some(camera) = chosen {
            self.start_camera(env.net, ctx, camera);
        } else if modal.inner || modal.should_close() {
            self.cameras.clear();
        }
    }

    /// Where the owner puts the key for GIFs.
    pub(super) fn gif_key(&self, ui: &mut Ui, env: &Env, key: &mut String) {
        ui.add_space(16.0);
        field(ui, "Key for GIFs", key, 100, "None");
        note(
            ui,
            "Lets everybody here search GIPHY for GIFs. The key is free at developers.giphy.com. All members can see it, and their searches go to GIPHY.",
        );
        ui.add_space(4.0);
        let changed = key.trim() != self.server.gif_key;
        if ui.add_enabled(changed, primary(ui, "Save key")).clicked() {
            let key = key.trim().into();
            env.net.send(&ClientMsg::SetGifKey { key });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_keep_their_time_and_names_are_checked() {
        let start = Plan::new(Event::default()).start().unwrap();
        assert!((now() + 3_500_000..now() + 7_300_000).contains(&start));
        let event = Event {
            start: start + 86_400_000 * 3,
            ..Default::default()
        };
        // Clocks may change by an hour in between, but never by minutes.
        assert_eq!(Plan::new(event.clone()).start(), Some(event.start));

        let cat = Extra {
            id: 1,
            kind: Kind::Emoji,
            name: "cat_1".into(),
            file: String::new(),
        };
        assert!(name_problem("dog_1", std::slice::from_ref(&cat)).is_none());
        for bad in ["cat_1", "fire", "a", "Dog", "two words", ""] {
            assert!(
                name_problem(bad, std::slice::from_ref(&cat)).is_some(),
                "{bad}"
            );
        }
        assert_eq!(clock(65.4), "1:05");
    }
}
