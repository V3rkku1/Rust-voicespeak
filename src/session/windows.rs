//! What opens above the conversation: profiles, menus, the emoji picker, and the windows to change channels and roles.
use super::*;
use crate::{
    settings::pages,
    theme::{choose_color, name_color, own_color, paint_presence, toggle},
};
use eframe::egui::Pos2;

pub enum Float {
    /// Picks an emoji for this message, or for the one being written.
    Emoji(Option<u64>),
    Person(u32),
    Message(u64),
}

pub struct Floating {
    pub what: Float,
    pub at: Pos2,
    /// Which corner of it is there.
    pub corner: Align2,
    /// What is typed to find an emoji.
    part: String,
    /// Emoji, GIFs or stickers.
    tab: usize,
    /// The click that opened it is not one next to it.
    fresh: bool,
}

/// What changes in the settings of the server.
pub struct Managing {
    tab: usize,
    name: String,
    badge: Option<Badge>,
    gif_key: String,
    /// Names of new things.
    pub extra: String,
    pub bot: String,
    /// The channel that the shown address of a bot writes to.
    pub hook: Option<u32>,
    /// The audit log was asked for since its page was opened.
    asked: bool,
}

/// A page of these settings.
#[derive(Clone, Copy, PartialEq)]
pub enum Page {
    Overview,
    Roles,
    Extras,
    Bots,
    Log,
}

/// A poll that is being written.
pub struct Asking {
    question: String,
    answers: Vec<String>,
    several: bool,
    hours: u32,
}

impl Default for Asking {
    fn default() -> Self {
        Self {
            question: String::new(),
            answers: vec![String::new(); 2],
            several: false,
            hours: 24,
        }
    }
}

const POLLS: [(u32, &str); 6] = [
    (1, "1 hour"),
    (4, "4 hours"),
    (8, "8 hours"),
    (24, "1 day"),
    (72, "3 days"),
    (168, "1 week"),
];

/// How long until this moment, in the largest unit that fits.
fn left(until: u64) -> String {
    match until.saturating_sub(now()).div_ceil(60_000) {
        0 => "over".into(),
        minutes @ 1..=90 => format!("{minutes} min left"),
        minutes @ 91..=2880 => format!("{} h left", minutes / 60),
        minutes => format!("{} days left", minutes / 1440),
    }
}

const PRESENCES: [(Presence, &str); 4] = [
    (Presence::Online, "Online"),
    (Presence::Idle, "Idle"),
    (Presence::DoNotDisturb, "Do Not Disturb"),
    (Presence::Invisible, "Invisible"),
];

pub fn presence_name(presence: Presence) -> &'static str {
    let found = PRESENCES.iter().find(|(p, _)| *p == presence);
    found.map_or("", |(_, name)| name)
}

const TIMEOUTS: [(u32, &str); 6] = [
    (1, "60 s"),
    (5, "5 min"),
    (10, "10 min"),
    (60, "1 h"),
    (24 * 60, "1 d"),
    (7 * 24 * 60, "1 w"),
];

const SLOW: [(u32, &str); 11] = [
    (0, "Off"),
    (5, "5 s"),
    (10, "10 s"),
    (15, "15 s"),
    (30, "30 s"),
    (60, "1 min"),
    (300, "5 min"),
    (900, "15 min"),
    (3600, "1 h"),
    (7200, "2 h"),
    (21600, "6 h"),
];

/// A field with its name above.
pub fn field(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    limit: usize,
    hint: &str,
) -> egui::Response {
    ui.add_space(6.0);
    let label = ui.label(bold(label).small().color(dim(ui)));
    let edit = egui::TextEdit::singleline(value)
        .char_limit(limit)
        .hint_text(hint)
        .desired_width(f32::INFINITY);
    ui.add(edit.margin(Margin::symmetric(10, 9)))
        .labelled_by(label.id)
}

impl Session {
    pub fn open(&mut self, what: Float, at: Pos2, corner: Align2) {
        self.float = Some(Floating {
            what,
            at,
            corner,
            part: String::new(),
            tab: 0,
            fresh: true,
        });
        self.retry_gifs();
    }

    pub fn floating(&mut self, ctx: &egui::Context, env: &Env) {
        let Some(mut float) = self.float.take() else {
            return;
        };
        let area = egui::Area::new("float".into())
            .order(egui::Order::Foreground)
            .pivot(float.corner)
            .fixed_pos(float.at)
            .constrain(true);
        let area = area.show(ctx, |ui| {
            let frame = Frame::popup(ui.style()).inner_margin(0).corner_radius(8);
            let show = |ui: &mut Ui| match float.what {
                Float::Emoji(message) => {
                    Frame::new()
                        .inner_margin(12)
                        .show(ui, |ui| {
                            ui.set_max_height(380.0);
                            self.pick_emoji(ui, env, message, &mut float.part, &mut float.tab)
                        })
                        .inner
                }
                Float::Person(id) => {
                    let most = ui.ctx().content_rect().height() - 24.0;
                    // Otherwise it would end at the bottom of the window instead of moving up.
                    ui.set_max_height(most);
                    let area = egui::ScrollArea::vertical().max_height(most);
                    area.show(ui, |ui| self.profile(ui, env, id)).inner
                }
                Float::Message(id) => {
                    Frame::new()
                        .inner_margin(8)
                        .show(ui, |ui| self.message_menu(ui, env, id, float.at))
                        .inner
                }
            };
            frame.show(ui, show).inner
        });
        let left = area.response.clicked_elsewhere() && !float.fresh;
        let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        // One can open another, like the menu of a message the emoji picker.
        if !area.inner && !left && !escape && self.float.is_none() {
            float.fresh = false;
            self.float = Some(float);
        }
    }

    fn pick_emoji(
        &mut self,
        ui: &mut Ui,
        env: &Env,
        message: Option<u64>,
        part: &mut String,
        tab: &mut usize,
    ) -> bool {
        // An edited message stays text.
        if message.is_none() && self.editing.is_none() {
            ui.horizontal(|ui| {
                for (i, name) in ["Emoji", "GIFs", "Stickers"].into_iter().enumerate() {
                    if ui.selectable_value(tab, i, name).changed() {
                        part.clear();
                    }
                }
            });
        }
        match tab {
            1 => return self.gif_page(ui, part),
            2 => return self.sticker_page(ui, env),
            _ => {}
        }
        let codes = self.codes().into_iter();
        let own = codes.map(|c| (c.trim_matches(':').to_string(), self.own_picture(&c)));
        let Some(emoji) = emoji::picker(ui, part, &own.collect::<Vec<_>>()) else {
            return false;
        };
        match message {
            Some(id) => react(env, id, &emoji),
            None => {
                self.draft().push_str(&emoji);
                self.cursor_to_end(ui.ctx());
            }
        }
        true
    }

    /// Everything that can be done with a message.
    fn message_menu(&mut self, ui: &mut Ui, env: &Env, id: u64, at: Pos2) -> bool {
        ui.set_width(200.0);
        ui.spacing_mut().item_spacing.y = 2.0;
        let View::Chat(place) = self.view else {
            return true;
        };
        let Some(chat) = self.find(place, id).cloned() else {
            return true;
        };
        let mut action = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for emoji in &REACTIONS[..4] {
                let index = emoji::whole(emoji).unwrap_or_default();
                if emoji::button(ui, index, 44.0, "React").clicked() {
                    action = Some(Action::React(id, emoji.to_string()));
                }
            }
        });
        if menu_item(ui, "Add reaction", "☺", None) {
            self.open(Float::Emoji(Some(id)), at, Align2::CENTER_CENTER);
            return true;
        }
        ui.separator();
        if self.may_edit(&chat) && menu_item(ui, "Edit message", "✏", None) {
            action = Some(Action::Edit(id));
        }
        if menu_item(ui, "Reply", "↩", None) {
            action = Some(Action::Reply(id));
        }
        let parent =
            matches!(place, Place::Room(id) if self.room(id).is_some_and(|r| r.parent.is_none()));
        if parent && self.thread_of(id).is_none() && menu_item(ui, "Create thread", "💬", None) {
            let name: String = chat.text.chars().filter(|c| !c.is_control()).collect();
            self.naming = Some((id, name.chars().take(MAX_NAME).collect()));
            return true;
        }
        if menu_item(ui, "Copy text", "📋", None) {
            ui.ctx().copy_text(chat.text.clone());
            return true;
        }
        let pin = match chat.pinned {
            true => "Unpin message",
            false => "Pin message",
        };
        if self.may_pin(&chat) && menu_item(ui, pin, "📌", None) {
            action = Some(Action::Pin(id));
        }
        if self.may_delete(&chat) {
            ui.separator();
            let red = Some(alert(ui));
            if menu_item(ui, "Delete message", "🗑", red) {
                action = Some(Action::Delete(id));
            }
        }
        let done = action.is_some();
        if let Some(action) = action {
            self.act(ui.ctx(), env, place, action);
        }
        done
    }

    fn profile(&mut self, ui: &mut Ui, env: &Env, id: u32) -> bool {
        const WIDTH: f32 = 300.0;
        let Some(p) = self.person(id).cloned() else {
            return true;
        };
        ui.set_width(WIDTH);
        let back = ui.visuals().window_fill;
        let (banner, _) = ui.allocate_exact_size(vec2(WIDTH, 64.0), Sense::hover());
        let color = match p.color {
            0 => own_color(&p.name),
            color => theme::rgb(color),
        };
        let corners = egui::CornerRadius {
            nw: 8,
            ne: 8,
            ..Default::default()
        };
        ui.painter().rect_filled(banner, corners, color);
        let at = banner.left_bottom() + vec2(56.0, 0.0);
        let picture = Rect::from_center_size(at, vec2(80.0, 80.0));
        ui.painter().circle_filled(at, 46.0, back);
        paint_avatar(ui, picture, &p.name, self.picture(id), None);
        dot(ui, picture, presence_of(&p), back);
        ui.add_space(40.0);
        let inside = Frame::new().inner_margin(Margin {
            top: 0,
            ..Margin::same(16)
        });
        let inside = inside.show(ui, |ui| {
            ui.set_width(WIDTH - 32.0);
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.horizontal(|ui| {
                let name = bold(&p.name).size(20.0);
                ui.label(name.color(name_color(ui, self.color(&p))));
                crown(ui, &p);
                bot_tag(ui, &p);
            });
            if !p.status.is_empty() {
                self.plain_text(ui, &p.status);
            }
            if p.timed_out_until > now() {
                let text = format!("Timed out, {}", left(p.timed_out_until));
                ui.label(RichText::new(text).color(alert(ui)));
            }
            if p.gone {
                ui.label(RichText::new("Not on this server any more").color(dim(ui)));
            }
            if !p.bio.is_empty() {
                ui.separator();
                heading(ui, "About me");
                self.plain_text(ui, &p.bio);
            }
            self.badges_of(ui, env, &p);
            ui.separator();
            match id == self.me {
                true => self.own_menu(ui, &p),
                false => self.person_menu(ui, env, &p),
            }
        });
        inside.inner
    }

    /// The roles of a person, which the owner can change here.
    fn badges_of(&self, ui: &mut Ui, env: &Env, p: &Person) {
        let owner = self.role() == Role::Owner && !p.gone;
        let has = |b: &&Badge| owner || p.badges.contains(&b.id);
        let shown: Vec<_> = self.server.badges.iter().filter(has).collect();
        if shown.is_empty() && p.role == Role::Member {
            return;
        }
        ui.separator();
        heading(ui, "Roles");
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            ui.spacing_mut().button_padding = vec2(8.0, 3.0);
            let standard = match p.role {
                Role::Owner => "Owner",
                Role::Moderator => "Moderator",
                Role::Member => "",
            };
            if !standard.is_empty() {
                let label = RichText::new(standard).small();
                ui.add(egui::Button::new(label).sense(Sense::hover()));
            }
            for b in shown {
                let on = p.badges.contains(&b.id);
                let color = if on { name_color(ui, b.color) } else { dim(ui) };
                let mark = if on { "•" } else { "+" };
                let label = RichText::new(format!("{mark} {}", b.name)).small();
                let button = egui::Button::new(label.color(color));
                if !owner {
                    ui.add(button.sense(Sense::hover()));
                } else if ui
                    .add(button)
                    .on_hover_text("Give or take this role")
                    .clicked()
                {
                    env.net.send(&ClientMsg::GiveBadge {
                        id: p.id,
                        badge: b.id,
                        on: !on,
                    });
                }
            }
        });
    }

    fn own_menu(&mut self, ui: &mut Ui, me: &Person) -> bool {
        ui.spacing_mut().item_spacing.y = 2.0;
        for (presence, name) in PRESENCES {
            let space = egui::Atom::default().atom_size(vec2(14.0, 14.0));
            let row = row(ui, space, name, me.presence == presence, false, 0);
            let at = row.rect.left_center() + vec2(15.0, 0.0);
            let back = match me.presence == presence || row.hovered() {
                true => ui.visuals().widgets.hovered.bg_fill,
                false => ui.visuals().window_fill,
            };
            paint_presence(ui, at, 6.0, Some(presence), back);
            if row.clicked() {
                let msg = ClientMsg::SetPresence(presence);
                self.wants.push(Want::Everywhere(msg));
                return true;
            }
        }
        ui.separator();
        if menu_item(ui, "Edit profile", "✏", None) {
            self.wants.push(Want::Settings);
            return true;
        }
        false
    }

    fn person_menu(&mut self, ui: &mut Ui, env: &Env, p: &Person) -> bool {
        let wide = vec2(ui.available_width(), 34.0);
        let message = primary(ui, "Message");
        if ui.add_sized(wide, message).clicked() {
            self.write_to(p.id);
            return true;
        }
        self.friend_menu(ui, env, p);
        if p.online {
            self.wants.extend(volumes(ui, env, p));
        }
        let me = self.person(self.me);
        let above = me.is_some_and(|me| me.may(MODERATE_PEOPLE) && me.rank() > p.rank());
        let red = Some(alert(ui));
        let blocked = self.quiet.people.contains(&p.id);
        let label = if blocked { "Unblock" } else { "Block" };
        if menu_item(ui, label, "", None) {
            match blocked {
                true => self.quiet.people.remove(&p.id),
                false => self.quiet.people.insert(p.id),
            };
        }
        if self.role() == Role::Owner && !p.gone && !p.bot {
            let (label, role) = match p.role {
                Role::Member => ("Make moderator", Role::Moderator),
                _ => ("Make regular member", Role::Member),
            };
            if menu_item(ui, label, "", None) {
                env.net.send(&ClientMsg::SetRole { id: p.id, role });
            }
            if !p.banned && menu_item(ui, "Make the owner", "👑", None) {
                self.ask = Some(Ask::NewOwner(p.id));
                return true;
            }
        }
        if !above || p.gone && !p.banned {
            return false;
        }
        let time_out = |minutes| env.net.send(&ClientMsg::TimeOut { id: p.id, minutes });
        if p.timed_out_until > now() {
            if menu_item(ui, "End timeout", "", None) {
                time_out(0);
            }
        } else if !p.banned {
            heading(ui, "Time out for");
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                ui.spacing_mut().button_padding = vec2(8.0, 4.0);
                for (minutes, label) in TIMEOUTS {
                    if ui.button(RichText::new(label).small()).clicked() {
                        time_out(minutes);
                    }
                }
            });
        }
        if p.voice.is_some() && menu_item(ui, "Disconnect from voice", "📞", red) {
            env.net.send(&ClientMsg::Disconnect { id: p.id });
        }
        if !p.gone && !p.banned && menu_item(ui, "Kick", "", red) {
            self.ask = Some(Ask::Kick(p.id));
            return true;
        }
        let label = if p.banned { "Lift ban" } else { "Ban" };
        if menu_item(ui, label, "🚫", red) {
            match p.banned {
                true => env.net.send(&ClientMsg::Ban {
                    id: p.id,
                    banned: false,
                }),
                false => self.ask = Some(Ask::Ban(p.id)),
            }
            return true;
        }
        false
    }

    /// Creates a channel if its id is 0, and otherwise changes it.
    pub fn channel_window(&mut self, ctx: &egui::Context, env: &Env) {
        let Some(mut room) = self.changing.take() else {
            return;
        };
        let new = room.id == 0;
        // It goes with its channel, also in who can see it.
        let thread = room.parent.is_some();
        let modal = egui::Modal::new("channel".into()).show(ctx, |ui| {
            ui.set_width(440.0);
            let title = if new {
                "Create channel"
            } else if thread {
                "Edit thread"
            } else {
                "Edit channel"
            };
            ui.label(bold(title).size(20.0));
            if new {
                heading(ui, "Channel type");
                for (voice, glyph, name) in [(false, "#", "Text"), (true, "🔊", "Voice")] {
                    let mark = RichText::new(glyph).color(dim(ui));
                    if row(ui, mark, name, room.voice == voice, false, 0).clicked() {
                        room.voice = voice;
                    }
                }
            }
            let name = field(ui, "Channel name", &mut room.name, MAX_NAME, "new-channel");
            let enter = name.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if new && ui.memory(|m| m.focused().is_none()) {
                name.request_focus();
            }
            let standard = category_name(&Room {
                category: String::new(),
                ..room.clone()
            });
            if !thread {
                field(ui, "Category", &mut room.category, MAX_NAME, &standard);
            }
            if !new && !room.voice {
                let hint = "Let everyone know how to use this channel";
                field(ui, "Channel topic", &mut room.topic, MAX_TOPIC, hint);
                ui.add_space(6.0);
                heading(ui, "Slow mode");
                let name = SLOW.iter().find(|(s, _)| *s == room.slow);
                let name = name.map_or(format!("{} s", room.slow), |(_, n)| n.to_string());
                egui::ComboBox::from_id_salt("slow mode")
                    .selected_text(name)
                    .show_ui(ui, |ui| {
                        for (seconds, name) in SLOW {
                            ui.selectable_value(&mut room.slow, seconds, name);
                        }
                    });
            }
            if !new && room.voice {
                ui.add_space(6.0);
                heading(ui, "User limit");
                let shown = |n: f64, _| match n as u32 {
                    0 => "No limit".into(),
                    n => n.to_string(),
                };
                ui.add(egui::Slider::new(&mut room.limit, 0..=MAX_LIMIT).custom_formatter(shown));
            }
            if !new && !thread {
                self.choose_audience(ui, &mut room.roles);
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let red = alert(ui);
                let delete = if thread {
                    "Delete thread"
                } else {
                    "Delete channel"
                };
                if !new && ui.button(RichText::new(delete).color(red)).clicked() {
                    self.ask = Some(Ask::DeleteRoom(room.id));
                    return true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let save = primary(ui, if new { "Create channel" } else { "Save" });
                    let ready = !room.name.trim().is_empty();
                    if ui.add_enabled(ready, save).clicked() || enter && ready {
                        env.net.send(&match new {
                            true => ClientMsg::CreateRoom {
                                name: room.name.clone(),
                                voice: room.voice,
                                category: room.category.clone(),
                            },
                            false => ClientMsg::EditRoom(room.clone()),
                        });
                        return true;
                    }
                    ui.button("Cancel").clicked()
                })
                .inner
            })
            .inner
        });
        if !modal.inner && !modal.should_close() {
            self.changing = Some(room);
        }
    }

    /// Which roles can see a channel.
    fn choose_audience(&self, ui: &mut Ui, roles: &mut Vec<u32>) {
        ui.add_space(6.0);
        heading(ui, "Who can see it");
        ui.horizontal_wrapped(|ui| {
            if ui.selectable_label(roles.is_empty(), "Everyone").clicked() {
                roles.clear();
            }
            for b in &self.server.badges {
                let on = roles.contains(&b.id);
                if ui.selectable_label(on, &b.name).clicked() {
                    match on {
                        true => roles.retain(|r| *r != b.id),
                        false => roles.push(b.id),
                    }
                }
            }
        });
        let text = if self.server.badges.is_empty() {
            "To make it private, first create a role in the server settings."
        } else if roles.is_empty() {
            "Choose roles to make it private."
        } else {
            "Only people with one of these roles, and moderators."
        };
        ui.label(RichText::new(text).small().color(dim(ui)));
    }

    pub fn poll_window(&mut self, ctx: &egui::Context, env: &Env) {
        let (Some(mut poll), View::Chat(place)) = (self.asking.take(), self.view) else {
            return;
        };
        let modal = egui::Modal::new("poll".into()).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(bold("Create a poll").size(20.0));
            let hint = "What would you like to ask?";
            // Typing goes on in the first empty field, also after adding one.
            let mut idle = ui.memory(|m| m.focused().is_none());
            let mut next = |empty: bool, field: egui::Response| {
                if idle && empty {
                    field.request_focus();
                    idle = false;
                }
            };
            let question = field(ui, "Question", &mut poll.question, 300, hint);
            next(poll.question.is_empty(), question);
            for (i, answer) in poll.answers.iter_mut().enumerate() {
                let edit = field(ui, &format!("Answer {}", i + 1), answer, MAX_ANSWER, "");
                next(answer.is_empty(), edit);
            }
            ui.add_space(6.0);
            if poll.answers.len() < MAX_ANSWERS && ui.button("Add another answer").clicked() {
                poll.answers.push(String::new());
            }
            toggle(ui, &mut poll.several, "Allow several answers");
            ui.horizontal_wrapped(|ui| {
                for (hours, name) in POLLS {
                    ui.selectable_value(&mut poll.hours, hours, name);
                }
            });
            ui.add_space(12.0);
            let answers = poll.answers.iter().map(|a| a.trim());
            let answers: Vec<_> = answers.filter(|a| !a.is_empty()).collect();
            let ready = !poll.question.trim().is_empty() && answers.len() >= 2;
            ui.horizontal(|ui| {
                if ui.add_enabled(ready, primary(ui, "Post")).clicked() {
                    env.net.send(&ClientMsg::Poll {
                        place,
                        question: poll.question.clone(),
                        answers: answers.iter().map(|a| a.to_string()).collect(),
                        several: poll.several,
                        hours: poll.hours,
                    });
                    return true;
                }
                ui.button("Cancel").clicked()
            })
            .inner
        });
        if !modal.inner && !modal.should_close() {
            self.asking = Some(poll);
        }
    }

    /// The answers of a poll under its question, with how many chose each.
    pub(super) fn poll(&self, ui: &mut Ui, id: u64, poll: &Poll, action: &mut Option<Action>) {
        let voters: HashSet<_> = poll.answers.iter().flat_map(|(_, who)| who).collect();
        let over = poll.ends <= now();
        let width = ui.available_width().min(420.0);
        for (i, (answer, who)) in poll.answers.iter().enumerate() {
            let sense = if over { Sense::hover() } else { Sense::click() };
            let (rect, row) = ui.allocate_exact_size(vec2(width, 36.0), sense);
            let mine = who.contains(&self.me);
            let share = who.len() as f32 / voters.len().max(1) as f32;
            let text = format!("{} — {:.0}%", who.len(), share * 100.0);
            row.widget_info(|| {
                let label = format!("{answer}, {text}");
                egui::WidgetInfo::selected(egui::WidgetType::RadioButton, !over, mine, label)
            });
            let visuals = ui.visuals();
            let painter = ui.painter();
            painter.rect_filled(rect, 6, visuals.extreme_bg_color);
            let color = if mine {
                accent(ui).gamma_multiply(0.45)
            } else {
                visuals.widgets.active.bg_fill
            };
            let filled = rect.with_max_x(rect.left() + rect.width() * share);
            painter.rect_filled(filled, 6, color);
            if mine || row.hovered() && !over || row.has_focus() {
                let line = (1.0, accent(ui));
                painter.rect_stroke(rect, 6, line, egui::StrokeKind::Inside);
            }
            let font = TextStyle::Body.resolve(ui.style());
            let count = painter.layout_no_wrap(text, font.clone(), visuals.text_color());
            let at = Align2::RIGHT_CENTER
                .anchor_size(rect.right_center() - vec2(12.0, 0.0), count.size());
            let mut job = egui::text::LayoutJob::simple_singleline(
                answer.clone(),
                font,
                visuals.strong_text_color(),
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(at.left() - rect.left() - 24.0);
            let answer = painter.layout_job(job);
            let left = Align2::LEFT_CENTER
                .anchor_size(rect.left_center() + vec2(12.0, 0.0), answer.size());
            painter.galley(left.min, answer, Color32::PLACEHOLDER);
            painter.galley(at.min, count, Color32::PLACEHOLDER);
            let clicked = row.clicked();
            if !who.is_empty() {
                let names: Vec<_> = who.iter().map(|w| self.name(*w)).collect();
                row.on_hover_text(names.join(", "));
            }
            if clicked {
                *action = Some(Action::Vote(id, i));
            }
        }
        let votes = if voters.len() == 1 {
            "person voted"
        } else {
            "people voted"
        };
        let several = if poll.several {
            ", several answers possible"
        } else {
            ""
        };
        let text = format!("{} {votes}, {}{several}", voters.len(), left(poll.ends));
        ui.label(RichText::new(text).small().color(dim(ui)));
    }

    pub fn manage(&mut self) {
        self.managing = Some(Managing {
            tab: 0,
            name: self.server.name.clone(),
            badge: None,
            gif_key: self.server.gif_key.clone(),
            extra: String::new(),
            bot: String::new(),
            hook: None,
            asked: false,
        });
        // Only those who just made it see it.
        self.token = None;
    }

    /// The settings that this user can change.
    pub fn tabs(&self) -> Vec<(Page, &'static str)> {
        let owner = self.role() == Role::Owner;
        let all = [
            (Page::Overview, "Overview", owner),
            (Page::Roles, "Roles", owner),
            (Page::Extras, "Emoji and sounds", self.may(MANAGE_EXTRAS)),
            (Page::Bots, "Bots", owner),
            (Page::Log, "Audit log", self.may(MODERATE_PEOPLE)),
        ];
        let allowed = all.into_iter().filter(|(.., may)| *may);
        allowed.map(|(page, name, _)| (page, name)).collect()
    }

    pub fn server_window(&mut self, ctx: &egui::Context, env: &Env) {
        let Some(mut m) = self.managing.take() else {
            return;
        };
        let tabs = self.tabs();
        // The permission was taken away meanwhile.
        if tabs.is_empty() {
            return;
        }
        let title = self.server.name.clone();
        let group = |i| if i == 0 { title.as_str() } else { "" };
        let names = tabs
            .iter()
            .enumerate()
            .map(|(i, (_, name))| (group(i), *name));
        let mut tab = m.tab.min(tabs.len() - 1);
        let names: Vec<_> = names.collect();
        let close = pages(ctx, "server settings", &names, &mut tab, |ui, tab| {
            let page = tabs[tab].0;
            if page != Page::Log {
                m.asked = false;
            } else if !std::mem::replace(&mut m.asked, true) {
                env.net.send(&ClientMsg::Log);
            }
            match page {
                Page::Overview => {}
                Page::Roles => return self.roles_page(ui, env, &mut m.badge),
                Page::Extras => return self.extras_page(ui, env, &mut m),
                Page::Bots => return self.bots_page(ui, env, &mut m),
                Page::Log => return self.log_page(ui),
            }
            heading(ui, "Server picture");
            ui.horizontal(|ui| {
                avatar(ui, &self.server.name, self.icon(), 64.0, None);
                if ui.add(primary(ui, "Change picture")).clicked() {
                    self.files.pick_icon();
                }
                if self.server.icon.is_some() && ui.button("Remove picture").clicked() {
                    env.net.send(&ClientMsg::SetIcon { file: None });
                }
            });
            field(ui, "Server name", &mut m.name, MAX_NAME, "");
            ui.add_space(8.0);
            let changed = !m.name.trim().is_empty() && m.name != self.server.name;
            let save = primary(ui, "Save changes");
            if ui.add_enabled(changed, save).clicked() {
                let name = m.name.clone();
                env.net.send(&ClientMsg::RenameServer { name });
            }
            self.gif_key(ui, env, &mut m.gif_key);
        });
        m.tab = tab;
        if !close {
            self.managing = Some(m);
        }
    }

    fn roles_page(&self, ui: &mut Ui, env: &Env, editing: &mut Option<Badge>) {
        let faint = dim(ui);
        let note = |ui: &mut Ui, text: &str| ui.label(RichText::new(text).small().color(faint));
        note(
            ui,
            "Roles give people a color, a place of their own in the member list, and permissions. The first one counts most. Give them by clicking somebody.",
        );
        ui.add_space(8.0);
        for b in &self.server.badges {
            let mark = RichText::new("•").size(24.0).color(name_color(ui, b.color));
            let selected = editing.as_ref().is_some_and(|e| e.id == b.id);
            let people = self.people.iter().filter(|p| p.badges.contains(&b.id));
            let name = format!("{} — {}", b.name, people.count());
            if row(ui, mark, &name, selected, false, 0).clicked() {
                *editing = Some(b.clone());
            }
        }
        if ui.add(primary(ui, "Create role")).clicked() {
            *editing = Some(Badge {
                id: 0,
                name: "new role".into(),
                color: 0,
                can: 0,
            });
        }
        let Some(b) = editing else { return };
        ui.separator();
        field(ui, "Role name", &mut b.name, MAX_NAME, "");
        ui.add_space(6.0);
        heading(ui, "Role color");
        choose_color(ui, &mut b.color);
        ui.add_space(6.0);
        heading(ui, "Permissions");
        for (bit, name, what) in PERMISSIONS {
            let mut on = b.can & bit != 0;
            if toggle(ui, &mut on, name).changed() {
                b.can ^= bit;
            }
            note(ui, what);
        }
        ui.add_space(8.0);
        let mut done = false;
        ui.horizontal(|ui| {
            let ready = !b.name.trim().is_empty();
            if ui.add_enabled(ready, primary(ui, "Save changes")).clicked() {
                env.net.send(&ClientMsg::SaveBadge(b.clone()));
                done = true;
            }
            done |= ui.button("Cancel").clicked();
            let red = alert(ui);
            if b.id != 0 && ui.button(RichText::new("Delete role").color(red)).clicked() {
                env.net.send(&ClientMsg::DeleteBadge { id: b.id });
                done = true;
            }
        });
        if done {
            *editing = None;
        }
    }
}
