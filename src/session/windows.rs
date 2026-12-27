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
    /// The click that opened it is not one next to it.
    fresh: bool,
}

/// What the owner changes in the settings of the server.
pub struct Managing {
    tab: usize,
    name: String,
    badge: Option<Badge>,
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
fn field(ui: &mut Ui, label: &str, value: &mut String, limit: usize, hint: &str) -> egui::Response {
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
            fresh: true,
        });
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
                            self.pick_emoji(ui, env, message, &mut float.part)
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
    ) -> bool {
        let Some(emoji) = emoji::picker(ui, part) else {
            return false;
        };
        match message {
            Some(id) => react(env, id, emoji),
            None => {
                self.draft().push_str(emoji);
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
        if chat.author == self.me && !chat.joined && menu_item(ui, "Edit message", "✏", None) {
            action = Some(Action::Edit(id));
        }
        if menu_item(ui, "Reply", "↩", None) {
            action = Some(Action::Reply(id));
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
            });
            if !p.status.is_empty() {
                text::show(ui, &p.status, &[]);
            }
            let left = p.timed_out_until.saturating_sub(now()).div_ceil(60_000);
            if left > 0 {
                let text = format!("Timed out for {left} more min");
                ui.label(RichText::new(text).color(alert(ui)));
            }
            if !p.bio.is_empty() {
                ui.separator();
                heading(ui, "About me");
                text::show(ui, &p.bio, &[]);
            }
            self.badges_of(ui, env, &p);
            ui.separator();
            match id == self.me {
                true => self.own_menu(ui, env, &p),
                false => self.person_menu(ui, env, &p),
            }
        });
        inside.inner
    }

    /// The roles of a person, which the owner can change here.
    fn badges_of(&self, ui: &mut Ui, env: &Env, p: &Person) {
        let owner = self.role() == Role::Owner;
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

    fn own_menu(&mut self, ui: &mut Ui, env: &Env, me: &Person) -> bool {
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
                env.net.send(&ClientMsg::SetPresence(presence));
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
            self.open_dm(p.id);
            self.show(View::Chat(Place::Dm(p.id)));
            return true;
        }
        if p.online {
            self.wants.extend(volumes(ui, env, p));
        }
        let me = self.person(self.me);
        let above = me.is_some_and(|me| me.may(MODERATE_PEOPLE) && me.rank() > p.rank());
        let red = Some(alert(ui));
        if self.role() == Role::Owner {
            let (label, role) = match p.role {
                Role::Member => ("Make moderator", Role::Moderator),
                _ => ("Make regular member", Role::Member),
            };
            if menu_item(ui, label, "", None) {
                env.net.send(&ClientMsg::SetRole { id: p.id, role });
            }
        }
        if !above {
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
        let modal = egui::Modal::new("channel".into()).show(ctx, |ui| {
            ui.set_width(440.0);
            let title = if new {
                "Create channel"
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
            field(ui, "Category", &mut room.category, MAX_NAME, &standard);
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
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let red = alert(ui);
                if !new
                    && ui
                        .button(RichText::new("Delete channel").color(red))
                        .clicked()
                {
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

    pub fn manage(&mut self) {
        self.managing = Some(Managing {
            tab: 0,
            name: self.server.name.clone(),
            badge: None,
        });
    }

    pub fn server_window(&mut self, ctx: &egui::Context, env: &Env) {
        let Some(mut m) = self.managing.take() else {
            return;
        };
        let tabs = [(self.server.name.as_str(), "Overview"), ("", "Roles")];
        let mut tab = m.tab;
        let (close, _) = pages(ctx, "server settings", &tabs, &mut tab, None, |ui, tab| {
            if tab == 1 {
                return self.roles_page(ui, env, &mut m.badge);
            }
            field(ui, "Server name", &mut m.name, MAX_NAME, "");
            ui.add_space(8.0);
            let changed = !m.name.trim().is_empty() && m.name != self.server.name;
            let save = primary(ui, "Save changes");
            if ui.add_enabled(changed, save).clicked() {
                let name = m.name.clone();
                env.net.send(&ClientMsg::RenameServer { name });
            }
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
