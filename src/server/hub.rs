//! Who is connected, what they may do, and who hears about it.
use super::{
    Refused,
    store::{Store, User, now, random_id},
};
use crate::*;
use axum::{body::Bytes, extract::ws::Message};
use std::collections::HashSet;
use tokio::sync::mpsc::{Receiver, Sender, channel};

pub const QUEUE: usize = 256;
/// Video frames a slow viewer may lag behind.
const VIDEO_QUEUE: usize = 30;
const MAX_ROOMS: usize = 100;
const MAX_BADGES: usize = 50;
/// Different emoji under one message.
const MAX_REACTIONS: usize = 20;

type Result<T> = std::result::Result<T, Refused>;

struct Client {
    id: u32,
    /// Tells this connection apart from a later one of the same account.
    token: String,
    tx: Sender<Message>,
    /// Separate, so that voice and chat overtake waiting screens.
    video: Sender<Message>,
    voice: Option<u32>,
    sharing: bool,
    muted: bool,
    deaf: bool,
    /// People whose video this client has followed without a gap since a key frame.
    synced: HashSet<u32>,
}

pub struct Hub {
    pub store: Store,
    pub server: Server,
    /// The invite code comes from the server's configuration.
    fixed_invite: bool,
    clients: Vec<Client>,
}

pub fn encode(msg: &ServerMsg) -> Message {
    Message::Text(
        serde_json::to_string(msg)
            .expect("plain data serializes")
            .into(),
    )
}

pub fn clean_name(name: &str) -> Result<String> {
    let name = name.trim();
    if !(1..=MAX_NAME).contains(&name.chars().count()) || name.contains(char::is_control) {
        return Err(format!("Names have 1 to {MAX_NAME} characters").into());
    }
    Ok(name.into())
}

/// Like a name, but it can be left out.
fn clean_optional(name: &str) -> Result<String> {
    match name.trim() {
        "" => Ok(String::new()),
        name => clean_name(name),
    }
}

/// Text may be empty only when a file comes with it.
fn clean_text(text: &str, has_file: bool) -> Result<String> {
    let text = text.trim();
    match text.chars().count() {
        0 if !has_file => Err("Write something first".into()),
        n if n > MAX_TEXT => Err(format!("Messages have up to {MAX_TEXT} characters").into()),
        _ => Ok(text.into()),
    }
}

impl Hub {
    pub fn new(store: Store, invite: Option<String>) -> Result<Self> {
        let fixed_invite = invite.is_some();
        let invite = match invite {
            Some(invite) => invite,
            None => store.setting("invite")?.unwrap_or_else(random_id),
        };
        store.set("invite", &invite)?;
        let name = store.setting("name")?.unwrap_or("Voicespeak".into());
        let badges = store.badges()?;
        Ok(Self {
            store,
            server: Server {
                name,
                invite,
                badges,
            },
            fixed_invite,
            clients: vec![],
        })
    }

    // A client whose queue is full is dropped here; its closed channel then ends its socket.
    fn send(&mut self, msg: &ServerMsg, to: impl Fn(u32) -> bool) {
        let msg = encode(msg);
        self.clients
            .retain(|c| !to(c.id) || c.tx.try_send(msg.clone()).is_ok());
    }

    fn broadcast(&mut self, msg: &ServerMsg) {
        self.send(msg, |_| true);
    }

    fn broadcast_people(&mut self) -> Result<()> {
        let person = |u: User| {
            let c = self.clients.iter().find(|c| c.id == u.id);
            Person {
                can: self.can(&u),
                id: u.id,
                name: u.name,
                role: u.role,
                banned: u.banned,
                avatar: u.avatar,
                status: u.status,
                presence: u.presence,
                bio: u.bio,
                color: u.color,
                badges: u.badges,
                timed_out_until: u.timed_out_until,
                online: c.is_some(),
                voice: c.and_then(|c| c.voice),
                sharing: c.is_some_and(|c| c.sharing),
                muted: c.is_some_and(|c| c.muted),
                deaf: c.is_some_and(|c| c.deaf),
            }
        };
        let truth: Vec<_> = self.store.users()?.into_iter().map(person).collect();
        let hidden = |p: &Person| p.online && p.presence == Presence::Invisible;
        let mut public = truth.clone();
        for p in &mut public {
            // Not even that somebody hides may leak.
            if p.presence == Presence::Invisible {
                (p.online, p.presence) = (false, Presence::Online);
            }
        }
        for me in truth.iter().filter(|p| hidden(p)) {
            let mut own = public.clone();
            own.iter_mut()
                .filter(|p| p.id == me.id)
                .for_each(|p| *p = me.clone());
            self.send(&ServerMsg::People(own), |c| c == me.id);
        }
        let seen = |id| !truth.iter().any(|p| p.id == id && hidden(p));
        self.send(&ServerMsg::People(public), seen);
        Ok(())
    }

    fn broadcast_server(&mut self) {
        self.broadcast(&ServerMsg::Server(self.server.clone()));
    }

    /// People come along, because their permissions may differ now.
    fn badges_changed(&mut self) -> Result<()> {
        self.server.badges = self.store.badges()?;
        self.broadcast_server();
        self.broadcast_people()
    }

    fn broadcast_rooms(&mut self) -> Result<()> {
        let rooms = self.store.rooms()?;
        self.broadcast(&ServerMsg::Rooms(rooms));
        Ok(())
    }

    /// Sends a message to everyone in its conversation, each from their own side.
    fn deliver(&mut self, id: u64, wrap: fn(Chat) -> ServerMsg) -> Result<()> {
        let stored = self.store.message(id)?;
        match stored.peer {
            None => {
                let msg = wrap(self.store.chat(stored.author, id)?);
                self.broadcast(&msg);
            }
            Some(peer) => {
                for viewer in [stored.author, peer] {
                    let msg = wrap(self.store.chat(viewer, id)?);
                    self.send(&msg, |c| c == viewer);
                }
            }
        }
        Ok(())
    }

    /// Returns the queue of chat and voice, then the one of video.
    pub fn join(
        &mut self,
        id: u32,
        token: String,
        login: Option<String>,
    ) -> Result<[Receiver<Message>; 2]> {
        // One connection per account: the newest wins, so a dead one never locks its owner out.
        let elsewhere = ServerMsg::Error("This account connected from somewhere else".into());
        self.send(&elsewhere, |c| c == id);
        self.clients.retain(|c| c.id != id);

        let (tx, rx) = channel(QUEUE);
        let (video, video_rx) = channel(VIDEO_QUEUE);
        let store = &self.store;
        let (rooms, dms, unread) = (store.rooms()?, store.dms(id)?, store.unread(id)?);
        let mentions = store.mentions(id)?;
        let _ = tx.try_send(encode(&ServerMsg::Welcome {
            id,
            token: token.clone(),
            login,
            server: self.server.clone(),
            rooms,
            dms,
            unread,
            mentions,
        }));
        self.clients.push(Client {
            id,
            token,
            tx,
            video,
            voice: None,
            sharing: false,
            muted: false,
            deaf: false,
            synced: HashSet::new(),
        });
        self.broadcast_people()?;
        Ok([rx, video_rx])
    }

    pub fn leave(&mut self, token: &str) {
        self.clients.retain(|c| c.token != token);
        let _ = self.broadcast_people();
    }

    pub fn who(&self, token: &str) -> Option<u32> {
        Some(self.clients.iter().find(|c| c.token == token)?.id)
    }

    fn check_place(&self, me: u32, place: Place) -> Result<()> {
        match place {
            Place::Room(id) if self.store.rooms()?.iter().any(|r| r.id == id && !r.voice) => Ok(()),
            Place::Room(_) => Err("That channel is gone".into()),
            Place::Dm(peer) if peer != me => self.store.user(peer).map(drop),
            Place::Dm(_) => Err("You cannot write to yourself".into()),
        }
    }

    /// What the roles made by the owner allow this account.
    fn can(&self, user: &User) -> u32 {
        let badges = self.server.badges.iter();
        badges
            .filter(|b| user.badges.contains(&b.id))
            .fold(0, |all, b| all | b.can)
    }

    fn may(&self, me: u32, permission: u32) -> Result<bool> {
        let user = self.store.user(me)?;
        Ok(user.role >= Role::Moderator || self.can(&user) & permission != 0)
    }

    fn need(&self, me: u32, permission: u32) -> Result<()> {
        match self.may(me, permission)? {
            true => Ok(()),
            false => Err("You are not allowed to do that".into()),
        }
    }

    fn need_owner(&self, me: u32) -> Result<()> {
        match self.store.user(me)?.role {
            Role::Owner => Ok(()),
            _ => Err("You are not allowed to do that".into()),
        }
    }

    /// Whether `me` may ban, time out or disconnect this person.
    fn need_power_over(&self, me: u32, id: u32) -> Result<()> {
        self.need(me, MODERATE_PEOPLE)?;
        // The same as `Person::rank`.
        let rank = |user: User| (user.role, self.can(&user) != 0);
        if rank(self.store.user(id)?) >= rank(self.store.user(me)?) {
            return Err("You can only do that to people ranked below you".into());
        }
        Ok(())
    }

    fn check_timeout(&self, me: u32) -> Result<()> {
        let left = self.store.user(me)?.timed_out_until.saturating_sub(now());
        match left.div_ceil(60_000) {
            0 => Ok(()),
            1 => Err("You are timed out for another minute".into()),
            minutes => Err(format!("You are timed out for another {minutes} minutes").into()),
        }
    }

    /// Slow mode and timeouts. Direct messages are nobody else's business.
    fn check_pace(&self, me: u32, place: Place) -> Result<()> {
        let Place::Room(id) = place else {
            return Ok(());
        };
        self.check_timeout(me)?;
        let rooms = self.store.rooms()?;
        let slow = rooms.iter().find(|r| r.id == id).map_or(0, |r| r.slow);
        if slow == 0 || self.may(me, MANAGE_MESSAGES)? {
            return Ok(());
        }
        let next = self.store.last_message(id, me)? + u64::from(slow) * 1000;
        match next.saturating_sub(now()).div_ceil(1000) {
            0 => Ok(()),
            left => Err(format!("Slow mode is on. Wait {left} s").into()),
        }
    }

    fn react(&mut self, me: u32, id: u64, reaction: impl rusqlite::ToSql) -> Result<()> {
        self.store.react(id, reaction, me)?;
        self.deliver(id, ServerMsg::Update)
    }

    /// Tells everyone about a new account.
    pub fn greet(&mut self, id: u32) -> Result<()> {
        if let Some(message) = self.store.add_joined(id)? {
            self.deliver(message, ServerMsg::Chat)?;
        }
        Ok(())
    }

    fn hang_up(&mut self, id: u32) {
        for c in self.clients.iter_mut().filter(|c| c.id == id) {
            (c.voice, c.sharing) = (None, false);
        }
    }

    /// Handles one request. A refusal goes back to its sender only.
    pub fn handle(&mut self, token: &str, msg: ClientMsg) {
        let Some(me) = self.who(token) else { return };
        if let Err(Refused(text)) = self.try_handle(me, msg) {
            self.send(&ServerMsg::Notice(text), |c| c == me);
        }
    }

    fn try_handle(&mut self, me: u32, msg: ClientMsg) -> Result<()> {
        match msg {
            ClientMsg::Rename { name } => {
                self.store.rename_user(me, &clean_name(&name)?)?;
                self.broadcast_people()?;
            }
            ClientMsg::SetAvatar { file } => {
                self.store.set_avatar(me, file.as_deref())?;
                self.broadcast_people()?;
            }
            ClientMsg::SetStatus { text } => {
                let text = text.trim();
                if text.chars().count() > MAX_STATUS || text.contains(char::is_control) {
                    return Err(format!("A status has up to {MAX_STATUS} characters").into());
                }
                self.store.set_status(me, text)?;
                self.broadcast_people()?;
            }
            ClientMsg::SetPresence(presence) => {
                self.store.set_presence(me, presence)?;
                self.broadcast_people()?;
            }
            ClientMsg::SetProfile { bio, color } => {
                let bio = bio.trim();
                if bio.chars().count() > MAX_BIO {
                    return Err(format!("About me has up to {MAX_BIO} characters").into());
                }
                self.store.set_profile(me, bio, color & 0xffffff)?;
                self.broadcast_people()?;
            }
            ClientMsg::RenameServer { name } => {
                self.need_owner(me)?;
                self.server.name = clean_name(&name)?;
                self.store.set("name", &self.server.name)?;
                self.broadcast_server();
            }
            ClientMsg::NewInvite => {
                self.need(me, MANAGE_INVITE)?;
                if self.fixed_invite {
                    return Err("The invite code is set where the server runs".into());
                }
                self.server.invite = random_id();
                self.store.set("invite", &self.server.invite)?;
                self.broadcast_server();
            }
            ClientMsg::LogOut { token } => self.store.delete_login(&token)?,
            ClientMsg::Chat {
                place,
                text,
                reply,
                file,
            } => {
                self.check_place(me, place)?;
                self.check_pace(me, place)?;
                let text = clean_text(&text, file.is_some())?;
                let stored = self
                    .store
                    .add_message(me, place, &text, reply, file.as_deref())?;
                self.store.mark_read(me, place, stored.id)?;
                self.deliver(stored.id, ServerMsg::Chat)?;
            }
            ClientMsg::Edit { id, text } => {
                let stored = self.store.message(id)?;
                if stored.author != me {
                    return Err("You can only edit your own messages".into());
                }
                if stored.room.is_some() {
                    self.check_timeout(me)?;
                }
                let has_file = self.store.chat(me, id)?.file.is_some();
                self.store.edit_message(id, &clean_text(&text, has_file)?)?;
                self.deliver(id, ServerMsg::Update)?;
            }
            ClientMsg::Delete { id } => {
                let stored = self.store.message(id)?;
                if stored.author != me {
                    // Moderators have no say in, or view of, direct messages.
                    stored.room.ok_or("That message is gone")?;
                    self.need(me, MANAGE_MESSAGES)?;
                }
                self.store.delete_message(id)?;
                let involved = |c| {
                    stored
                        .peer
                        .is_none_or(|peer| c == peer || c == stored.author)
                };
                self.send(&ServerMsg::Deleted(id), involved);
            }
            ClientMsg::Pin { id } => {
                let stored = self.store.message(id)?;
                stored.place(me).ok_or("That message is gone")?;
                if stored.room.is_some() {
                    self.need(me, MANAGE_MESSAGES)?;
                }
                self.store.pin(id)?;
                self.deliver(id, ServerMsg::Update)?;
            }
            ClientMsg::React { id, reaction } => {
                let emoji = REACTIONS.get(reaction).ok_or("There is no such reaction")?;
                let emoji = emoji.to_string();
                self.try_handle(me, ClientMsg::ReactWith { id, emoji })?;
            }
            ClientMsg::ReactWith { id, emoji } => {
                let stored = self.store.message(id)?;
                stored.place(me).ok_or("That message is gone")?;
                if stored.room.is_some() {
                    self.check_timeout(me)?;
                }
                if let Some(known) = known_reaction(&emoji) {
                    return self.react(me, id, known);
                }
                // The longest emoji are families and flags. Whether it really is one is up to the apps.
                let odd = |c: char| c.is_whitespace() || c.is_control() || c.is_ascii_alphabetic();
                if emoji.is_ascii() || emoji.len() > 40 || emoji.contains(odd) {
                    return Err("There is no such reaction".into());
                }
                let others = self.store.chat(me, id)?.others;
                if others.len() >= MAX_REACTIONS && !others.iter().any(|(e, _)| *e == emoji) {
                    return Err("This message has enough different reactions".into());
                }
                self.react(me, id, emoji)?;
            }
            ClientMsg::Typing {
                place: place @ Place::Room(_),
            } => self.send(&ServerMsg::Typing { id: me, place }, |c| c != me),
            ClientMsg::Typing {
                place: Place::Dm(peer),
            } => {
                self.send(
                    &ServerMsg::Typing {
                        id: me,
                        place: Place::Dm(me),
                    },
                    |c| c == peer,
                );
            }
            ClientMsg::Read { place, id } => self.store.mark_read(me, place, id)?,
            ClientMsg::History {
                place,
                before,
                search,
                pinned,
            } => {
                self.check_place(me, place)?;
                let chats = self
                    .store
                    .history(me, place, before, search.trim(), pinned)?;
                self.send(
                    &ServerMsg::History {
                        place,
                        before,
                        search,
                        pinned,
                        chats,
                    },
                    |c| c == me,
                );
            }
            ClientMsg::CreateRoom {
                name,
                voice,
                category,
            } => {
                self.need(me, MANAGE_ROOMS)?;
                if self.store.rooms()?.len() >= MAX_ROOMS {
                    return Err(format!("There can be {MAX_ROOMS} channels at most").into());
                }
                let category = clean_optional(&category)?;
                self.store.add_room(&clean_name(&name)?, voice, &category)?;
                self.broadcast_rooms()?;
            }
            ClientMsg::EditRoom(room) => {
                self.need(me, MANAGE_ROOMS)?;
                let topic = room.topic.trim();
                if topic.chars().count() > MAX_TOPIC || topic.contains(char::is_control) {
                    return Err(format!("A topic has up to {MAX_TOPIC} characters").into());
                }
                self.store.edit_room(&Room {
                    name: clean_name(&room.name)?,
                    topic: topic.into(),
                    category: clean_optional(&room.category)?,
                    slow: room.slow.min(MAX_SLOW),
                    limit: room.limit.min(MAX_LIMIT),
                    ..room
                })?;
                self.broadcast_rooms()?;
            }
            ClientMsg::RenameRoom { id, name } => {
                self.need(me, MANAGE_ROOMS)?;
                self.store.rename_room(id, &clean_name(&name)?)?;
                self.broadcast_rooms()?;
            }
            ClientMsg::DeleteRoom { id } => {
                self.need(me, MANAGE_ROOMS)?;
                if !self.store.rooms()?.iter().any(|r| r.id != id && !r.voice) {
                    return Err("The last text channel has to stay".into());
                }
                self.store.delete_room(id)?;
                for c in self.clients.iter_mut().filter(|c| c.voice == Some(id)) {
                    (c.voice, c.sharing) = (None, false);
                }
                self.broadcast_rooms()?;
                self.broadcast_people()?;
            }
            ClientMsg::SetRole { id, role } => {
                self.need_owner(me)?;
                if id == me || role == Role::Owner {
                    return Err("There is exactly one owner".into());
                }
                self.store.set_role(id, role)?;
                self.broadcast_people()?;
            }
            ClientMsg::SaveBadge(badge) => {
                self.need_owner(me)?;
                let known = self.server.badges.iter().any(|b| b.id == badge.id);
                if badge.id != 0 && !known {
                    return Err("That role is gone".into());
                }
                if badge.id == 0 && self.server.badges.len() >= MAX_BADGES {
                    return Err(format!("There can be {MAX_BADGES} roles at most").into());
                }
                let all = PERMISSIONS.iter().fold(0, |all, (bit, ..)| all | bit);
                self.store.save_badge(&Badge {
                    name: clean_name(&badge.name)?,
                    color: badge.color & 0xffffff,
                    can: badge.can & all,
                    ..badge
                })?;
                self.badges_changed()?;
            }
            ClientMsg::DeleteBadge { id } => {
                self.need_owner(me)?;
                self.store.delete_badge(id)?;
                self.badges_changed()?;
            }
            ClientMsg::GiveBadge { id, badge, on } => {
                self.need_owner(me)?;
                self.store.user(id)?;
                if !self.server.badges.iter().any(|b| b.id == badge) {
                    return Err("That role is gone".into());
                }
                self.store.give_badge(id, badge, on)?;
                self.broadcast_people()?;
            }
            ClientMsg::TimeOut { id, minutes } => {
                self.need_power_over(me, id)?;
                let until = match minutes.min(MAX_TIMEOUT) {
                    0 => 0,
                    minutes => now() + u64::from(minutes) * 60_000,
                };
                self.store.set_timeout(id, until)?;
                if until > 0 {
                    self.hang_up(id);
                }
                self.broadcast_people()?;
            }
            ClientMsg::Disconnect { id } => {
                self.need_power_over(me, id)?;
                self.hang_up(id);
                self.broadcast_people()?;
            }
            ClientMsg::Ban { id, banned } => {
                self.need_power_over(me, id)?;
                self.store.set_banned(id, banned)?;
                if banned {
                    self.send(
                        &ServerMsg::Error("You were banned from this server".into()),
                        |c| c == id,
                    );
                    self.clients.retain(|c| c.id != id);
                }
                self.broadcast_people()?;
            }
            ClientMsg::Voice { room } => {
                if let Some(room) = room {
                    let rooms = self.store.rooms()?;
                    let found = rooms.iter().find(|r| r.id == room && r.voice);
                    let limit = found.ok_or("That channel is gone")?.limit as usize;
                    self.check_timeout(me)?;
                    let there = |c: &&Client| c.voice == Some(room) && c.id != me;
                    let full = limit > 0 && self.clients.iter().filter(there).count() >= limit;
                    if full && !self.may(me, MANAGE_ROOMS)? {
                        return Err("That channel is full".into());
                    }
                }
                if let Some(c) = self.clients.iter_mut().find(|c| c.id == me) {
                    (c.voice, c.sharing) = (room, false);
                    c.synced.clear();
                }
                self.broadcast_people()?;
            }
            ClientMsg::Share { on } => {
                if let Some(c) = self.clients.iter_mut().find(|c| c.id == me) {
                    c.sharing = on && c.voice.is_some();
                }
                self.broadcast_people()?;
            }
            ClientMsg::Mic { muted, deaf } => {
                if let Some(c) = self.clients.iter_mut().find(|c| c.id == me) {
                    (c.muted, c.deaf) = (muted, deaf);
                }
                self.broadcast_people()?;
            }
            // Handled before a connection reaches the hub, or outside its lock.
            ClientMsg::Login { .. }
            | ClientMsg::Resume { .. }
            | ClientMsg::Register { .. }
            | ClientMsg::ChangePassword { .. } => {}
        }
        Ok(())
    }

    pub fn notice(&mut self, id: u32, text: &str) {
        self.send(&ServerMsg::Notice(text.into()), |c| c == id);
    }

    pub fn media(&mut self, token: &str, data: &[u8]) {
        let Some((&kind, payload)) = data.split_first() else {
            return;
        };
        let Some(me) = self.clients.iter().find(|c| c.token == token) else {
            return;
        };
        let (id, Some(room)) = (me.id, me.voice) else {
            return;
        };
        if kind > SOUND || (kind != VOICE && !me.sharing) {
            return;
        }
        let mut out = Vec::with_capacity(data.len() + 4);
        out.push(kind);
        out.extend(id.to_le_bytes());
        out.extend(payload);
        let out = Message::Binary(Bytes::from(out));
        for c in self
            .clients
            .iter_mut()
            .filter(|c| c.id != id && c.voice == Some(room))
        {
            // Late media is useless: slow links lose video first, then voice, and never chat.
            if kind == VOICE || kind == SOUND {
                if c.tx.max_capacity() - c.tx.capacity() < 50 {
                    let _ = c.tx.try_send(out.clone());
                }
            } else if kind == VIDEO_KEY || c.synced.contains(&id) {
                // After a lost frame the rest is undecodable until the next key frame.
                if c.video.try_send(out.clone()).is_ok() {
                    c.synced.insert(id);
                } else {
                    c.synced.remove(&id);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Test {
        hub: Hub,
        dir: std::path::PathBuf,
        /// Kept open, in the order of connecting.
        video: Vec<Receiver<Message>>,
    }

    impl Drop for Test {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Test {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("voicespeak-test-{}", random_id()));
            Self {
                hub: Hub::new(Store::open(&dir).unwrap(), None).unwrap(),
                dir,
                video: vec![],
            }
        }
        /// Registers someone whose token is their name, and connects them.
        fn add(&mut self, name: &str) -> (u32, Receiver<Message>) {
            let id = self.hub.store.add_user(name, "").unwrap();
            (id, self.connect(id, name))
        }
        fn connect(&mut self, id: u32, name: &str) -> Receiver<Message> {
            let [mut rx, video] = self.hub.join(id, name.into(), None).unwrap();
            self.video.push(video);
            drain(&mut rx);
            rx
        }
        fn say(&mut self, who: &str, place: Place, text: &str) {
            self.hub.handle(
                who,
                ClientMsg::Chat {
                    place,
                    text: text.into(),
                    reply: None,
                    file: None,
                },
            );
        }
    }

    fn drain(rx: &mut Receiver<Message>) -> Vec<ServerMsg> {
        let mut all = vec![];
        while let Ok(msg) = rx.try_recv() {
            if let Message::Text(text) = msg {
                all.push(serde_json::from_str(&text).unwrap());
            }
        }
        all
    }
    fn refused(rx: &mut Receiver<Message>) -> bool {
        matches!(drain(rx)[..], [ServerMsg::Notice(_)])
    }
    fn texts(hub: &Hub, me: u32, place: Place, search: &str) -> Vec<String> {
        hub.store
            .history(me, place, None, search, false)
            .unwrap()
            .into_iter()
            .map(|c| c.text)
            .collect()
    }

    const LOBBY: Place = Place::Room(1);

    fn badge(id: u32, can: u32) -> Badge {
        Badge {
            id,
            name: "Helper".into(),
            color: 0x5865f2,
            can,
        }
    }
    fn people(rx: &mut Receiver<Message>) -> Vec<Person> {
        let last = |msg| match msg {
            ServerMsg::People(people) => Some(people),
            _ => None,
        };
        drain(rx).into_iter().filter_map(last).next_back().unwrap()
    }

    #[test]
    fn badges_allow_only_what_they_say() {
        let mut t = Test::new();
        let (owner, _orx) = t.add("owner");
        let (ann, mut arx) = t.add("ann");
        let (bob, mut brx) = t.add("bob");
        let (cat, _crx) = t.add("cat");
        let give = |id, badge, on| ClientMsg::GiveBadge { id, badge, on };
        t.hub
            .handle("owner", ClientMsg::SaveBadge(badge(0, MODERATE_PEOPLE)));
        t.hub.handle("owner", give(ann, 1, true));
        t.hub.handle("owner", give(ann, 99, true));
        let me = people(&mut arx).into_iter().find(|p| p.id == ann).unwrap();
        assert!(me.badges == [1] && me.may(MODERATE_PEOPLE) && !me.may(MANAGE_ROOMS));

        t.say("bob", LOBBY, "hello");
        drain(&mut arx);
        for msg in [
            ClientMsg::DeleteRoom { id: 1 },
            ClientMsg::Delete { id: 1 },
            ClientMsg::NewInvite,
            ClientMsg::SaveBadge(badge(1, !0)),
            give(ann, 1, true),
            ClientMsg::Ban {
                id: owner,
                banned: true,
            },
        ] {
            t.hub.handle("ann", msg);
            assert!(refused(&mut arx));
        }

        let time_out = |id, minutes| ClientMsg::TimeOut { id, minutes };
        t.hub.handle("bob", ClientMsg::Voice { room: Some(4) });
        t.hub.handle("ann", time_out(bob, 5));
        let bobs = people(&mut brx).into_iter().find(|p| p.id == bob).unwrap();
        assert!(bobs.voice.is_none() && bobs.timed_out_until > now());
        t.say("bob", LOBBY, "again");
        assert!(refused(&mut brx));
        for msg in [
            ClientMsg::Voice { room: Some(4) },
            ClientMsg::React { id: 1, reaction: 0 },
            ClientMsg::Edit {
                id: 1,
                text: "x".into(),
            },
        ] {
            t.hub.handle("bob", msg);
            assert!(refused(&mut brx));
        }
        t.say("bob", Place::Dm(cat), "psst");
        assert_eq!(texts(&t.hub, bob, Place::Dm(cat), ""), ["psst"]);
        t.hub.handle("ann", time_out(bob, 0));
        t.say("bob", LOBBY, "back");
        assert_eq!(texts(&t.hub, bob, LOBBY, ""), ["hello", "back"]);

        // Two people with the same power cannot turn it on each other.
        t.hub.handle("owner", give(bob, 1, true));
        drain(&mut arx);
        t.hub.handle("ann", time_out(bob, 5));
        assert!(refused(&mut arx));
        t.hub.handle("owner", ClientMsg::DeleteBadge { id: 1 });
        drain(&mut arx);
        t.hub.handle("ann", time_out(cat, 5));
        assert!(refused(&mut arx), "nothing is left of a deleted role");
        assert!(t.hub.store.user(ann).unwrap().badges.is_empty());
    }

    #[test]
    fn channels() {
        let mut t = Test::new();
        let (_, _orx) = t.add("owner");
        let (bob, mut brx) = t.add("bob");
        let (_, _crx) = t.add("cat");
        let edit = |id, slow, limit| {
            ClientMsg::EditRoom(Room {
                id,
                name: " den ".into(),
                topic: "Talk".into(),
                category: "Fun".into(),
                slow,
                limit,
                ..Default::default()
            })
        };
        t.hub.handle("owner", edit(1, 60, 0));
        t.hub.handle("owner", edit(4, 0, 1));
        let rooms = t.hub.store.rooms().unwrap();
        let den = &rooms[0];
        assert_eq!(
            (&*den.name, &*den.topic, &*den.category, den.slow),
            ("den", "Talk", "Fun", 60)
        );
        assert!(rooms[3].voice, "the kind stays");
        t.say("bob", LOBBY, "one");
        drain(&mut brx);
        t.say("bob", LOBBY, "two");
        assert!(refused(&mut brx));
        t.say("owner", LOBBY, "a");
        t.say("owner", LOBBY, "b");
        assert_eq!(texts(&t.hub, bob, LOBBY, ""), ["one", "a", "b"]);

        t.hub.handle("cat", ClientMsg::Voice { room: Some(4) });
        drain(&mut brx);
        t.hub.handle("bob", ClientMsg::Voice { room: Some(4) });
        assert!(refused(&mut brx), "full");
        t.hub.handle("owner", ClientMsg::Voice { room: Some(4) });
        assert_eq!(t.hub.clients[0].voice, Some(4));
    }

    #[test]
    fn invisible_people_look_offline_to_others_only() {
        let mut t = Test::new();
        let (ann, mut arx) = t.add("ann");
        let (_, mut brx) = t.add("bob");
        t.hub
            .handle("ann", ClientMsg::SetPresence(Presence::Invisible));
        let find = |all: Vec<Person>| all.into_iter().find(|p| p.id == ann).unwrap();
        let own = find(people(&mut arx));
        let seen = find(people(&mut brx));
        assert!(own.online && own.presence == Presence::Invisible);
        assert!(!seen.online && seen.presence == Presence::Online);
        t.hub
            .handle("ann", ClientMsg::SetPresence(Presence::DoNotDisturb));
        let seen = find(people(&mut brx));
        assert!(seen.online && seen.presence == Presence::DoNotDisturb);
    }

    #[test]
    fn reactions_mentions_and_greetings() {
        let mut t = Test::new();
        let (ann, mut arx) = t.add("Ann");
        let (bob, _brx) = t.add("bob");
        t.hub.greet(bob).unwrap();
        t.say("bob", LOBBY, "hi @ANN");
        t.say("bob", LOBBY, "hi @everyone");
        t.say("bob", LOBBY, "hi all");
        assert_eq!(t.hub.store.mentions(ann).unwrap(), [(1, 2)]);
        assert!(t.hub.store.mentions(bob).unwrap().is_empty());
        let (other, _oxr) = t.add("Äiti");
        t.say("bob", Place::Room(2), "hei @Äiti");
        assert_eq!(t.hub.store.mentions(other).unwrap(), [(2, 1)]);
        t.hub.handle(
            "Ann",
            ClientMsg::Read {
                place: LOBBY,
                id: 3,
            },
        );
        assert!(t.hub.store.mentions(ann).unwrap().is_empty());

        let greeting = t.hub.store.chat(ann, 1).unwrap();
        assert!(greeting.joined && greeting.author == bob);
        let edit = ClientMsg::Edit {
            id: 1,
            text: "x".into(),
        };
        t.hub.handle("bob", edit);
        assert!(!t.hub.store.chat(ann, 1).unwrap().edited);

        let react = |emoji: &str| ClientMsg::ReactWith {
            id: 2,
            emoji: emoji.into(),
        };
        for (who, emoji) in [
            ("Ann", "🔥"),
            ("bob", "🔥"),
            ("bob", "🐻"),
            ("bob", "❤\u{fe0f}"),
        ] {
            t.hub.handle(who, react(emoji));
        }
        t.hub.handle("bob", react("🐻"));
        let chat = t.hub.store.chat(ann, 2).unwrap();
        assert_eq!(chat.others, [("🔥".to_string(), vec![ann, bob])]);
        assert_eq!(chat.reactions[1], [bob], "old apps see this one too");
        drain(&mut arx);
        for wrong in ["", "x", "1", "a🔥", &"🔥".repeat(11)] {
            t.hub.handle("Ann", react(wrong));
            assert!(refused(&mut arx), "{wrong}");
        }
        for i in 0..30 {
            let emoji = char::from_u32(0x1f400 + i).unwrap().to_string();
            t.hub.handle("Ann", react(&emoji));
        }
        assert_eq!(
            t.hub.store.chat(ann, 2).unwrap().others.len(),
            MAX_REACTIONS
        );
    }

    #[test]
    fn history_survives_a_restart() {
        let mut t = Test::new();
        let (ann, _arx) = t.add("Ann");
        assert!(
            t.hub.store.add_user("ANN", "").is_err(),
            "names are unique, whatever the case"
        );
        for i in 0..60 {
            t.say("Ann", LOBBY, &format!("Line {i}"));
        }
        t.say("Ann", Place::Room(99), "no such room");
        t.say("Ann", LOBBY, &"x".repeat(MAX_TEXT + 1));

        let invite = t.hub.server.invite.clone();
        t.hub = Hub::new(Store::open(&t.dir).unwrap(), None).unwrap();
        assert_eq!(t.hub.server.invite, invite);
        let page = t.hub.store.history(ann, LOBBY, None, "", false).unwrap();
        assert_eq!(
            (page.len(), page[0].text.as_str(), page[49].text.as_str()),
            (PAGE, "Line 10", "Line 59")
        );
        let older = t
            .hub
            .store
            .history(ann, LOBBY, Some(page[0].id), "", false)
            .unwrap();
        assert_eq!((older.len(), older[9].text.as_str()), (10, "Line 9"));
        assert_eq!(texts(&t.hub, ann, LOBBY, "line 5").len(), 11);
        assert!(
            texts(&t.hub, ann, LOBBY, "%").is_empty(),
            "search text is not a pattern"
        );
    }

    #[test]
    fn direct_messages_stay_private() {
        let mut t = Test::new();
        // The owner is the outsider, so this also covers the highest role.
        let (eve, mut erx) = t.add("eve");
        let (ann, mut arx) = t.add("ann");
        let (bob, brx) = t.add("bob");
        drop(brx);
        t.hub.leave("bob");
        drain(&mut erx);
        drain(&mut arx);

        t.say("ann", Place::Dm(bob), "secret");
        assert!(matches!(&drain(&mut arx)[..], [ServerMsg::Chat(c)] if c.place == Place::Dm(bob)));
        assert!(drain(&mut erx).is_empty());
        assert_eq!(
            t.hub.store.unread(bob).unwrap(),
            [(Place::Dm(ann), 1)],
            "waits while bob is offline"
        );
        assert_eq!(t.hub.store.dms(bob).unwrap(), [ann]);
        assert_eq!(texts(&t.hub, bob, Place::Dm(ann), ""), ["secret"]);
        assert!(
            texts(&t.hub, eve, Place::Dm(ann), "").is_empty()
                && texts(&t.hub, eve, Place::Dm(bob), "").is_empty()
        );

        t.hub.handle("eve", ClientMsg::React { id: 1, reaction: 0 });
        assert!(refused(&mut erx));
        t.hub.handle("eve", ClientMsg::Pin { id: 1 });
        assert!(refused(&mut erx));
        t.hub.handle("eve", ClientMsg::Delete { id: 1 });
        assert!(refused(&mut erx));
        t.hub.handle(
            "eve",
            ClientMsg::Edit {
                id: 1,
                text: "x".into(),
            },
        );
        assert!(refused(&mut erx));
        let quote = ClientMsg::Chat {
            place: LOBBY,
            text: "look".into(),
            reply: Some(1),
            file: None,
        };
        t.hub.handle("eve", quote);
        assert!(refused(&mut erx), "quoting would leak the text");

        t.hub.handle(
            "ann",
            ClientMsg::Read {
                place: Place::Dm(bob),
                id: 1,
            },
        );
        assert_eq!(
            t.hub.store.unread(bob).unwrap().len(),
            1,
            "ann reading it does not count for bob"
        );
        t.connect(bob, "bob");
        t.hub.handle(
            "bob",
            ClientMsg::Read {
                place: Place::Dm(ann),
                id: 1,
            },
        );
        assert!(t.hub.store.unread(bob).unwrap().is_empty());
        t.hub.handle(
            "bob",
            ClientMsg::Read {
                place: Place::Dm(ann),
                id: 999,
            },
        );
        t.say("ann", Place::Dm(bob), "later");
        assert_eq!(
            t.hub.store.unread(bob).unwrap(),
            [(Place::Dm(ann), 1)],
            "nobody reads ahead"
        );
    }

    #[test]
    fn roles() {
        let mut t = Test::new();
        let (owner, mut orx) = t.add("owner");
        let (ann, mut arx) = t.add("ann");
        let (bob, mut brx) = t.add("bob");
        t.say("bob", LOBBY, "hello");
        t.hub.handle("bob", ClientMsg::React { id: 1, reaction: 0 });
        t.hub.handle("bob", ClientMsg::React { id: 1, reaction: 1 });
        t.hub.handle("bob", ClientMsg::React { id: 1, reaction: 1 });
        let chat = t.hub.store.chat(ann, 1).unwrap();
        assert!(chat.reactions[0] == [bob] && chat.reactions[1].is_empty());
        drain(&mut arx);

        let forbidden = [
            ClientMsg::Pin { id: 1 },
            ClientMsg::Delete { id: 1 },
            ClientMsg::Edit {
                id: 1,
                text: "x".into(),
            },
            ClientMsg::CreateRoom {
                name: "x".into(),
                voice: false,
                category: String::new(),
            },
            ClientMsg::EditRoom(Room {
                id: 1,
                name: "x".into(),
                ..Default::default()
            }),
            ClientMsg::SaveBadge(badge(0, !0)),
            ClientMsg::DeleteBadge { id: 1 },
            ClientMsg::GiveBadge {
                id: ann,
                badge: 1,
                on: true,
            },
            ClientMsg::TimeOut {
                id: bob,
                minutes: 1,
            },
            ClientMsg::Disconnect { id: bob },
            ClientMsg::RenameRoom {
                id: 1,
                name: "x".into(),
            },
            ClientMsg::DeleteRoom { id: 1 },
            ClientMsg::NewInvite,
            ClientMsg::RenameServer { name: "x".into() },
            ClientMsg::SetRole {
                id: ann,
                role: Role::Moderator,
            },
            ClientMsg::Ban {
                id: bob,
                banned: true,
            },
        ];
        for msg in forbidden {
            t.hub.handle("ann", msg);
            assert!(refused(&mut arx));
        }

        t.hub.handle(
            "owner",
            ClientMsg::SetRole {
                id: ann,
                role: Role::Moderator,
            },
        );
        drain(&mut arx);
        t.hub.handle(
            "ann",
            ClientMsg::Ban {
                id: owner,
                banned: true,
            },
        );
        assert!(refused(&mut arx), "not above the owner");
        t.hub.handle(
            "ann",
            ClientMsg::SetRole {
                id: bob,
                role: Role::Moderator,
            },
        );
        assert!(refused(&mut arx));

        t.say("ann", LOBBY, "not pinned");
        let pinned = |t: &Test| {
            let found = t.hub.store.history(ann, LOBBY, None, "", true).unwrap();
            found.iter().map(|c| c.id).collect::<Vec<_>>()
        };
        t.hub.handle("ann", ClientMsg::Pin { id: 1 });
        assert_eq!(pinned(&t), [1]);
        t.hub.handle("ann", ClientMsg::Pin { id: 1 });
        assert!(pinned(&t).is_empty());
        t.hub.handle("ann", ClientMsg::Delete { id: 2 });
        let status = |text: String| ClientMsg::SetStatus { text };
        t.hub.handle("ann", status(" at work ".into()));
        drain(&mut arx);
        t.hub.handle("ann", status("x".repeat(MAX_STATUS + 1)));
        assert!(refused(&mut arx));
        assert_eq!(t.hub.store.user(ann).unwrap().status, "at work");

        t.hub.handle("ann", ClientMsg::Delete { id: 1 });
        assert!(texts(&t.hub, ann, LOBBY, "").is_empty());

        t.hub.handle(
            "ann",
            ClientMsg::CreateRoom {
                name: "plans".into(),
                voice: false,
                category: "Work".into(),
            },
        );
        let plans = t.hub.store.rooms().unwrap().pop().unwrap().id;
        t.say("bob", Place::Room(plans), "in plans");
        t.hub.handle("ann", ClientMsg::DeleteRoom { id: plans });
        assert!(
            t.hub.store.message(3).is_err(),
            "messages go with their room"
        );
        for id in 1..=3 {
            t.hub.handle("ann", ClientMsg::DeleteRoom { id });
        }
        assert_eq!(
            t.hub
                .store
                .rooms()
                .unwrap()
                .iter()
                .filter(|r| !r.voice)
                .count(),
            1,
            "one text room stays"
        );

        drain(&mut brx);
        t.hub.handle(
            "ann",
            ClientMsg::Ban {
                id: bob,
                banned: true,
            },
        );
        assert!(matches!(drain(&mut brx)[..], [ServerMsg::Error(_)]) && brx.is_closed());
        assert!(t.hub.store.user(bob).unwrap().banned && t.hub.who("bob").is_none());
        drain(&mut orx);
    }

    #[test]
    fn files_follow_their_message() {
        let mut t = Test::new();
        let (ann, _arx) = t.add("ann");
        let (bob, mut brx) = t.add("bob");
        let (eve, _erx) = t.add("eve");
        for id in ["f1", "f2"] {
            std::fs::write(t.hub.store.path_of(id), "data").unwrap();
            t.hub.store.add_file(ann, id, "a.txt", 4).unwrap();
        }
        assert!(t.hub.store.file_for(ann, "f1").is_err(), "not sent yet");
        drain(&mut brx);
        let send = |place, file: &str| ClientMsg::Chat {
            place,
            text: String::new(),
            reply: None,
            file: Some(file.into()),
        };
        t.hub.handle("bob", send(LOBBY, "f1"));
        assert!(refused(&mut brx), "someone else's upload");
        assert!(
            texts(&t.hub, bob, LOBBY, "").is_empty(),
            "nothing is half sent"
        );

        t.hub.handle("ann", send(Place::Dm(bob), "f1"));
        t.hub.handle("ann", send(LOBBY, "f2"));
        assert!(
            t.hub.store.file_for(bob, "f1").is_ok() && t.hub.store.file_for(eve, "f1").is_err()
        );
        assert!(
            t.hub.store.file_for(eve, "f2").is_ok()
                && t.hub.store.file_for(eve, "../voicespeak.db").is_err()
        );

        let id = t.hub.store.history(ann, LOBBY, None, "", false).unwrap()[0].id;
        t.hub.handle("ann", ClientMsg::Delete { id });
        assert!(!t.hub.store.path_of("f2").exists() && t.hub.store.path_of("f1").exists());
    }

    #[test]
    fn profile_pictures() {
        let mut t = Test::new();
        let (ann, _arx) = t.add("ann");
        let (bob, mut brx) = t.add("bob");
        for (id, size) in [("p1", 4), ("p2", 4), ("big", MAX_AVATAR + 1)] {
            std::fs::write(t.hub.store.path_of(id), "data").unwrap();
            t.hub.store.add_file(ann, id, "me.png", size).unwrap();
        }
        let set = |file: &str| ClientMsg::SetAvatar {
            file: Some(file.into()),
        };
        drain(&mut brx);
        t.hub.handle("bob", set("p1"));
        assert!(refused(&mut brx), "someone else's upload");
        assert!(t.hub.store.file_for(bob, "p1").is_err());
        t.hub.handle("ann", set("p1"));
        t.hub.handle("ann", set("big"));
        assert_eq!(t.hub.store.user(ann).unwrap().avatar.as_deref(), Some("p1"));
        assert!(t.hub.store.file_for(bob, "p1").is_ok());
        t.hub.handle("ann", set("p2"));
        assert!(!t.hub.store.path_of("p1").exists() && t.hub.store.path_of("p2").exists());
    }

    #[test]
    fn a_second_connection_replaces_the_first() {
        let mut t = Test::new();
        let (ann, mut old) = t.add("ann");
        let _new = t.connect(ann, "ann2");
        assert!(matches!(drain(&mut old)[..], [ServerMsg::Error(_)]) && old.is_closed());
        t.hub.leave("ann");
        assert!(
            t.hub.who("ann2").is_some(),
            "the old one leaving does not end the new one"
        );
        for _ in 0..QUEUE + 1 {
            t.say("ann2", LOBBY, "spam");
        }
        assert!(
            t.hub.clients.is_empty(),
            "clients that never read are dropped"
        );
    }

    #[test]
    fn media() {
        let mut t = Test::new();
        let (a, _arx) = t.add("ann");
        let (_, mut brx) = t.add("bob");
        let (_, mut crx) = t.add("cat");
        let mut screen = t.video.remove(1);
        t.hub.handle("ann", ClientMsg::Share { on: true });
        assert!(!t.hub.clients[0].sharing, "sharing needs voice");
        for (who, room) in [("ann", 4), ("bob", 4), ("cat", 5)] {
            t.hub.handle(who, ClientMsg::Voice { room: Some(room) });
        }
        drain(&mut brx);
        t.hub.media("ann", &[VIDEO_KEY, 7]);
        t.hub.media("ann", &[SOUND, 7]);
        assert!(
            screen.try_recv().is_err() && brx.try_recv().is_err(),
            "not sharing yet"
        );
        t.hub.handle("ann", ClientMsg::Share { on: true });
        drain(&mut brx);
        drain(&mut crx);
        t.hub.media("ann", &[VIDEO, 7]);
        assert!(screen.try_recv().is_err(), "video starts at a key frame");
        t.hub.media("ann", &[VIDEO_KEY, 7]);
        assert_eq!(
            screen.try_recv().unwrap().into_data()[..],
            [VIDEO_KEY, a as u8, 0, 0, 0, 7]
        );

        for _ in 0..40 {
            t.hub.media("ann", &[VIDEO, 7]);
        }
        t.hub.media("ann", &[VOICE, 7]);
        assert!(brx.try_recv().is_ok(), "voice passes a full video queue");
        t.hub.media("ann", &[SOUND, 7]);
        assert_eq!(brx.try_recv().unwrap().into_data()[0], SOUND);
        drain(&mut screen);
        t.hub.media("ann", &[VIDEO, 7]);
        assert!(
            screen.try_recv().is_err(),
            "after a gap, wait for the next key frame"
        );
        t.hub.media("ann", &[]);
        assert!(crx.try_recv().is_err(), "other rooms hear nothing");
    }
}
