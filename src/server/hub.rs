//! Who is connected, what they may do, and who hears about it.
use super::{
    Refused,
    store::{Store, Stored, User, now, random_id},
};
use crate::*;
use axum::{body::Bytes, extract::ws::Message};
use std::{
    collections::HashSet,
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{Receiver, Sender, channel};

pub const QUEUE: usize = 256;
/// Video frames a slow viewer may lag behind.
const VIDEO_QUEUE: usize = 30;
const MAX_ROOMS: usize = 100;
const MAX_THREADS: usize = 500;
const MAX_BADGES: usize = 50;
/// Emoji, stickers and sounds together.
const MAX_EXTRAS: usize = 300;
const MAX_EVENTS: usize = 50;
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
    camera: bool,
    muted: bool,
    deaf: bool,
    /// People whose screen, or with `true` whose camera, this client has followed without a gap since a key frame.
    synced: HashSet<(u32, bool)>,
    /// When it last played a sound for everybody.
    sounded: Option<Instant>,
}

impl Client {
    fn move_to(&mut self, room: Option<u32>) {
        (self.voice, self.sharing, self.camera) = (room, false, false);
    }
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

/// Moderators see every room, and so does everybody if it has no roles.
fn sees(user: &User, room: &Room) -> bool {
    let has = |r: &u32| user.badges.contains(r);
    user.role >= Role::Moderator || room.roles.is_empty() || room.roles.iter().any(has)
}

/// Something that is never empty and has a limit, on one line.
fn clean_line(text: &str, most: usize, what: &str) -> Result<String> {
    let text = text.trim();
    if !(1..=most).contains(&text.chars().count()) || text.contains(char::is_control) {
        return Err(format!("{what} has 1 to {most} characters").into());
    }
    Ok(text.into())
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
        let icon = store.setting("icon")?.filter(|i| !i.is_empty());
        let extras = store.extras()?;
        let gif_key = store.setting("gif key")?.unwrap_or_default();
        Ok(Self {
            store,
            server: Server {
                name,
                invite,
                badges,
                icon,
                extras,
                gif_key,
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

    /// Everybody gets a list of their own: who hides, and who is in a room they cannot see, stays secret.
    // shortcut: serializes everyone for everyone, share the lists if a server has hundreds of people.
    fn broadcast_people(&mut self) -> Result<()> {
        let users = self.store.users()?;
        let rooms = self.store.rooms()?;
        let person = |u: &User| {
            let c = self.clients.iter().find(|c| c.id == u.id);
            Person {
                can: self.can(u),
                id: u.id,
                name: u.name.clone(),
                role: u.role,
                banned: u.banned,
                gone: u.gone,
                avatar: u.avatar.clone(),
                status: u.status.clone(),
                presence: u.presence,
                bio: u.bio.clone(),
                color: u.color,
                badges: u.badges.clone(),
                timed_out_until: u.timed_out_until,
                online: c.is_some(),
                voice: c.and_then(|c| c.voice),
                sharing: c.is_some_and(|c| c.sharing),
                camera: c.is_some_and(|c| c.camera),
                bot: u.bot,
                muted: c.is_some_and(|c| c.muted),
                deaf: c.is_some_and(|c| c.deaf),
            }
        };
        let truth: Vec<_> = users.iter().map(person).collect();
        let mut lists = vec![];
        for me in users
            .iter()
            .filter(|u| self.clients.iter().any(|c| c.id == u.id))
        {
            let mut seen = truth.clone();
            for p in seen.iter_mut().filter(|p| p.id != me.id) {
                // Not even that somebody hides may leak.
                if p.presence == Presence::Invisible {
                    (p.online, p.presence) = (false, Presence::Online);
                }
                let hidden = |r: &Room| Some(r.id) == p.voice && !sees(me, r);
                if rooms.iter().any(hidden) {
                    (p.voice, p.sharing, p.camera) = (None, false, false);
                }
            }
            lists.push((me.id, ServerMsg::People(seen)));
        }
        for (id, people) in lists {
            self.send(&people, |c| c == id);
        }
        Ok(())
    }

    fn broadcast_server(&mut self) {
        self.broadcast(&ServerMsg::Server(self.server.clone()));
    }

    /// People come along, because their permissions may differ now.
    fn badges_changed(&mut self) -> Result<()> {
        self.server.badges = self.store.badges()?;
        self.broadcast_server();
        self.access_changed()
    }

    /// The rooms that this account may know about.
    fn rooms_for(&self, me: u32) -> Result<Vec<Room>> {
        let (user, mut rooms) = (self.store.user(me)?, self.store.rooms()?);
        rooms.retain(|r| sees(&user, r));
        Ok(rooms)
    }

    fn room_for(&self, me: u32, id: u32) -> Result<Room> {
        let mut rooms = self.rooms_for(me)?.into_iter();
        rooms
            .find(|r| r.id == id)
            .ok_or("That channel is gone".into())
    }

    /// Who may see what happens in this room.
    fn audience(&self, room: u32) -> Result<Vec<u32>> {
        let rooms = self.store.rooms()?;
        let room = rooms.iter().find(|r| r.id == room);
        let room = room.ok_or("That channel is gone")?;
        let users = self.store.users()?.into_iter();
        Ok(users.filter(|u| sees(u, room)).map(|u| u.id).collect())
    }

    /// After a change of rooms or roles: everybody gets the rooms they may see now, and leaves a call they may not.
    fn access_changed(&mut self) -> Result<()> {
        for id in self.clients.iter().map(|c| c.id).collect::<Vec<_>>() {
            let rooms = self.rooms_for(id)?;
            for c in self.clients.iter_mut().filter(|c| c.id == id) {
                if c.voice.is_some_and(|v| !rooms.iter().any(|r| r.id == v)) {
                    c.move_to(None);
                }
            }
            self.send(&ServerMsg::Rooms(rooms), |c| c == id);
            self.send_events(id)?;
        }
        self.broadcast_people()
    }

    /// The events that are not in a room that is hidden from this account.
    fn send_events(&mut self, id: u32) -> Result<()> {
        let (rooms, mut events) = (self.rooms_for(id)?, self.store.events()?);
        events.retain(|e| e.room.is_none_or(|e| rooms.iter().any(|r| r.id == e)));
        self.send(&ServerMsg::Events(events), |c| c == id);
        Ok(())
    }

    fn broadcast_events(&mut self) -> Result<()> {
        for id in self.clients.iter().map(|c| c.id).collect::<Vec<_>>() {
            self.send_events(id)?;
        }
        Ok(())
    }

    fn send_friends(&mut self, id: u32) -> Result<()> {
        let [asked, asked_by] = self.store.friends(id)?;
        self.send(&ServerMsg::Friends { asked, asked_by }, |c| c == id);
        Ok(())
    }

    fn extras_changed(&mut self) -> Result<()> {
        self.server.extras = self.store.extras()?;
        self.broadcast_server();
        Ok(())
    }

    /// Writes to the audit log what somebody did, like "banned Bob".
    fn log(&self, who: u32, what: String) -> Result<()> {
        self.store.add_deed(who, &what)
    }

    fn name(&self, id: u32) -> Result<String> {
        Ok(self.store.user(id)?.name)
    }

    /// The message, if `me` can read it.
    fn message_for(&self, me: u32, id: u64) -> Result<Stored> {
        let stored = self.store.message(id)?;
        if let Place::Room(room) = stored.place(me).ok_or("That message is gone")? {
            self.room_for(me, room)
                .map_err(|_| "That message is gone")?;
        }
        Ok(stored)
    }

    /// Where the file is, if `me` can read the message it belongs to or it belongs to none.
    pub fn file_for(&self, me: u32, id: &str) -> Result<PathBuf> {
        if let Some(message) = self.store.message_of(id)? {
            self.message_for(me, message)?;
        }
        // The id is one from the database here, so it cannot point outside the folder.
        Ok(self.store.path_of(id))
    }

    /// Sends a message to everyone in its conversation, each from their own side.
    fn deliver(&mut self, id: u64, wrap: fn(Chat) -> ServerMsg) -> Result<()> {
        let stored = self.store.message(id)?;
        match stored.peer {
            None => {
                let msg = wrap(self.store.chat(stored.author, id)?);
                let audience = self.audience(stored.room.unwrap_or_default())?;
                self.send(&msg, |c| audience.contains(&c));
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
        let rooms = self.rooms_for(id)?;
        let sees = |room: u32| rooms.iter().any(|r| r.id == room);
        let (dms, mut unread) = (store.dms(id)?, store.unread(id)?);
        unread.retain(|(place, _)| !matches!(place, Place::Room(r) if !sees(*r)));
        let mut mentions = store.mentions(id)?;
        mentions.retain(|(room, _)| sees(*room));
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
            camera: false,
            muted: false,
            deaf: false,
            synced: HashSet::new(),
            sounded: None,
        });
        self.broadcast_people()?;
        self.send_events(id)?;
        self.send_friends(id)?;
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
            Place::Room(id) => match self.room_for(me, id)?.voice {
                true => Err("That channel is for talking".into()),
                false => Ok(()),
            },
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

    /// Slow mode and timeouts. Direct messages are nobody else's business, but somebody has to be there to read them.
    fn check_pace(&self, me: u32, place: Place) -> Result<()> {
        let id = match place {
            Place::Room(id) => id,
            Place::Dm(peer) if self.store.user(peer)?.gone => {
                return Err("They are not on this server any more".into());
            }
            Place::Dm(_) => return Ok(()),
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

    /// Takes somebody off the server. Their messages stay.
    fn remove(&mut self, id: u32, why: &str) -> Result<()> {
        self.store.set_gone(id, true)?;
        self.send(&ServerMsg::Error(why.into()), |c| c == id);
        self.clients.retain(|c| c.id != id);
        self.broadcast_people()
    }

    /// Everybody needs a room to read and write in.
    fn check_last_room(&self, except: u32) -> Result<()> {
        let open =
            |r: &Room| r.id != except && !r.voice && r.roles.is_empty() && r.parent.is_none();
        match self.store.rooms()?.iter().any(open) {
            true => Ok(()),
            false => Err("One text channel for everyone has to stay".into()),
        }
    }

    /// Writes a message and tells everyone who can read it.
    fn write(
        &mut self,
        me: u32,
        place: Place,
        text: &str,
        reply: Option<u64>,
        file: Option<&str>,
        poll: Option<&Poll>,
    ) -> Result<()> {
        let stored = self.store.add_message(me, place, text, reply, file, poll)?;
        self.store.mark_read(me, place, stored.id)?;
        self.deliver(stored.id, ServerMsg::Chat)
    }

    fn hang_up(&mut self, id: u32) {
        for c in self.clients.iter_mut().filter(|c| c.id == id) {
            c.move_to(None);
        }
    }

    /// Writes a message of a bot that is not connected.
    pub fn post(&mut self, token: &str, room: u32, text: &str) -> Result<()> {
        let id = self.store.use_login(token)?.ok_or("Wrong token")?;
        let user = self.store.user(id)?;
        if !user.bot || user.banned || user.gone {
            return Err("Wrong token".into());
        }
        let place = Place::Room(room);
        self.check_place(id, place)?;
        self.check_pace(id, place)?;
        self.write(id, place, &clean_text(text, false)?, None, None, None)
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
                self.log(me, format!("renamed the server to {}", self.server.name))?;
                self.broadcast_server();
            }
            ClientMsg::SetIcon { file } => {
                self.need_owner(me)?;
                self.store.set_icon(me, file.as_deref())?;
                self.server.icon = file;
                self.log(me, "changed the picture of the server".into())?;
                self.broadcast_server();
            }
            ClientMsg::NewInvite => {
                self.need(me, MANAGE_INVITE)?;
                if self.fixed_invite {
                    return Err("The invite code is set where the server runs".into());
                }
                self.server.invite = random_id();
                self.store.set("invite", &self.server.invite)?;
                self.log(me, "replaced the invite link".into())?;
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
                self.write(me, place, &text, reply, file.as_deref(), None)?;
            }
            ClientMsg::Poll {
                place,
                question,
                answers,
                several,
                hours,
            } => {
                self.check_place(me, place)?;
                self.check_pace(me, place)?;
                let question = clean_text(&question, false)?;
                let answers: Vec<_> = answers.iter().map(|a| a.trim()).collect();
                let odd = |a: &&str| {
                    !(1..=MAX_ANSWER).contains(&a.chars().count()) || a.contains(char::is_control)
                };
                if !(2..=MAX_ANSWERS).contains(&answers.len()) || answers.iter().any(odd) {
                    let text = format!(
                        "A poll has 2 to {MAX_ANSWERS} answers with up to {MAX_ANSWER} characters"
                    );
                    return Err(text.into());
                }
                let poll = Poll {
                    answers: answers.iter().map(|a| (a.to_string(), vec![])).collect(),
                    several,
                    ends: now() + u64::from(hours.clamp(1, MAX_POLL)) * 3_600_000,
                };
                self.write(me, place, &question, None, None, Some(&poll))?;
            }
            ClientMsg::Vote { id, answer } => {
                let stored = self.message_for(me, id)?;
                if stored.room.is_some() {
                    self.check_timeout(me)?;
                }
                let poll = self.store.chat(me, id)?.poll;
                let poll = poll.filter(|p| answer < p.answers.len());
                let poll = poll.ok_or("There is no such answer")?;
                if poll.ends <= now() {
                    return Err("This poll is over".into());
                }
                self.store.vote(id, answer, me, poll.several)?;
                self.deliver(id, ServerMsg::Update)?;
            }
            ClientMsg::Edit { id, text } => {
                let stored = self.message_for(me, id)?;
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
                let stored = self.message_for(me, id)?;
                if stored.author != me {
                    // Moderators have no say in, or view of, direct messages.
                    let room = stored.room.ok_or("That message is gone")?;
                    self.need(me, MANAGE_MESSAGES)?;
                    let (author, room) = (self.name(stored.author)?, self.room_for(me, room)?.name);
                    self.log(me, format!("deleted a message of {author} in #{room}"))?;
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
                let stored = self.message_for(me, id)?;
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
                let stored = self.message_for(me, id)?;
                if stored.room.is_some() {
                    self.check_timeout(me)?;
                }
                if let Some(known) = known_reaction(&emoji) {
                    return self.react(me, id, known);
                }
                let named = |e: &Extra| e.kind == Kind::Emoji && emoji == format!(":{}:", e.name);
                // The longest emoji are families and flags. Whether it really is one is up to the apps.
                let odd = |c: char| c.is_whitespace() || c.is_control() || c.is_ascii_alphabetic();
                let real = !emoji.is_ascii() && emoji.len() <= 40 && !emoji.contains(odd);
                if !real && !self.server.extras.iter().any(named) {
                    return Err("There is no such reaction".into());
                }
                let others = self.store.chat(me, id)?.others;
                if others.len() >= MAX_REACTIONS && !others.iter().any(|(e, _)| *e == emoji) {
                    return Err("This message has enough different reactions".into());
                }
                self.react(me, id, emoji)?;
            }
            ClientMsg::Typing {
                place: place @ Place::Room(room),
            } => {
                self.room_for(me, room)?;
                let audience = self.audience(room)?;
                let typing = ServerMsg::Typing { id: me, place };
                self.send(&typing, |c| c != me && audience.contains(&c));
            }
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
                let rooms = self.store.rooms()?.into_iter();
                if rooms.filter(|r| r.parent.is_none()).count() >= MAX_ROOMS {
                    return Err(format!("There can be {MAX_ROOMS} channels at most").into());
                }
                let (name, category) = (clean_name(&name)?, clean_optional(&category)?);
                self.store.add_room(&name, voice, &category)?;
                self.log(me, format!("created the channel {name}"))?;
                self.access_changed()?;
            }
            ClientMsg::CreateThread { message, name } => {
                let room = self.message_for(me, message)?.room;
                let room = room.ok_or("Direct messages have no threads")?;
                self.check_pace(me, Place::Room(room))?;
                if self.room_for(me, room)?.parent.is_some() {
                    return Err("This is a thread already".into());
                }
                let rooms = self.store.rooms()?;
                if rooms.iter().any(|r| r.starter == Some(message)) {
                    return Err("That message has a thread already".into());
                }
                if rooms.iter().filter(|r| r.parent.is_some()).count() >= MAX_THREADS {
                    return Err("There are too many threads. Delete some first".into());
                }
                self.store.add_thread(&clean_name(&name)?, room, message)?;
                self.access_changed()?;
            }
            ClientMsg::EditRoom(room) => {
                self.need(me, MANAGE_ROOMS)?;
                let old = self.room_for(me, room.id)?;
                if !old.voice && !room.roles.is_empty() {
                    self.check_last_room(room.id)?;
                }
                let topic = room.topic.trim();
                if topic.chars().count() > MAX_TOPIC || topic.contains(char::is_control) {
                    return Err(format!("A topic has up to {MAX_TOPIC} characters").into());
                }
                let name = clean_name(&room.name)?;
                self.store.edit_room(&Room {
                    name: name.clone(),
                    topic: topic.into(),
                    category: clean_optional(&room.category)?,
                    slow: room.slow.min(MAX_SLOW),
                    limit: room.limit.min(MAX_LIMIT),
                    roles: room.roles.into_iter().take(MAX_BADGES).collect(),
                    ..old
                })?;
                self.log(me, format!("changed the channel {name}"))?;
                self.access_changed()?;
            }
            ClientMsg::RenameRoom { id, name } => {
                self.need(me, MANAGE_ROOMS)?;
                self.room_for(me, id)?;
                let name = clean_name(&name)?;
                self.store.rename_room(id, &name)?;
                self.log(me, format!("changed the channel {name}"))?;
                self.access_changed()?;
            }
            ClientMsg::DeleteRoom { id } => {
                self.need(me, MANAGE_ROOMS)?;
                let room = self.room_for(me, id)?;
                self.check_last_room(id)?;
                self.store.delete_room(id)?;
                self.log(me, format!("deleted the channel {}", room.name))?;
                self.access_changed()?;
            }
            ClientMsg::SetRole { id, role } => {
                self.need_owner(me)?;
                let user = self.store.user(id)?;
                if id == me {
                    return Err("There is exactly one owner".into());
                }
                if user.gone || user.banned {
                    return Err("They are not on this server any more".into());
                }
                let what = match role {
                    Role::Owner if user.bot => return Err("A bot cannot be the owner".into()),
                    Role::Owner => {
                        self.store.set_owner(me, id)?;
                        "the owner"
                    }
                    role => {
                        self.store.set_role(id, role)?;
                        ["a regular member", "a moderator"][usize::from(role == Role::Moderator)]
                    }
                };
                self.log(me, format!("made {} {what}", user.name))?;
                self.access_changed()?;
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
                let name = clean_name(&badge.name)?;
                self.log(me, format!("saved the role {name}"))?;
                self.store.save_badge(&Badge {
                    name,
                    color: badge.color & 0xffffff,
                    can: badge.can & all,
                    ..badge
                })?;
                self.badges_changed()?;
            }
            ClientMsg::DeleteBadge { id } => {
                self.need_owner(me)?;
                let badge = self.server.badges.iter().find(|b| b.id == id);
                let name = &badge.ok_or("That role is gone")?.name;
                self.log(me, format!("deleted the role {name}"))?;
                self.store.delete_badge(id)?;
                self.badges_changed()?;
            }
            ClientMsg::GiveBadge { id, badge, on } => {
                self.need_owner(me)?;
                let user = self.store.user(id)?;
                if user.gone {
                    return Err("They are not on this server any more".into());
                }
                let known = self.server.badges.iter().find(|b| b.id == badge);
                let (role, name) = (&known.ok_or("That role is gone")?.name, user.name);
                self.store.give_badge(id, badge, on)?;
                self.log(
                    me,
                    match on {
                        true => format!("gave {name} the role {role}"),
                        false => format!("took the role {role} from {name}"),
                    },
                )?;
                self.access_changed()?;
            }
            ClientMsg::TimeOut { id, minutes } => {
                self.need_power_over(me, id)?;
                let until = match minutes.min(MAX_TIMEOUT) {
                    0 => 0,
                    minutes => now() + u64::from(minutes) * 60_000,
                };
                self.store.set_timeout(id, until)?;
                let name = self.name(id)?;
                if until > 0 {
                    self.hang_up(id);
                    self.log(me, format!("timed out {name} for {minutes} min"))?;
                } else {
                    self.log(me, format!("ended the timeout of {name}"))?;
                }
                self.broadcast_people()?;
            }
            ClientMsg::Disconnect { id } => {
                self.need_power_over(me, id)?;
                let name = self.name(id)?;
                self.log(me, format!("disconnected {name} from voice"))?;
                self.hang_up(id);
                self.broadcast_people()?;
            }
            ClientMsg::Kick { id } => {
                self.need_power_over(me, id)?;
                self.log(me, format!("kicked {}", self.name(id)?))?;
                self.remove(id, "You were kicked from this server")?;
            }
            ClientMsg::Leave => {
                if self.need_owner(me).is_ok() {
                    return Err("Make somebody else the owner first".into());
                }
                self.remove(me, "You left this server")?;
            }
            ClientMsg::Ban { id, banned } => {
                self.need_power_over(me, id)?;
                self.store.set_banned(id, banned)?;
                let what = if banned {
                    "banned"
                } else {
                    "lifted the ban of"
                };
                self.log(me, format!("{what} {}", self.name(id)?))?;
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
                    let found = Some(self.room_for(me, room)?).filter(|r| r.voice);
                    let limit = found.ok_or("That channel is gone")?.limit as usize;
                    self.check_timeout(me)?;
                    let there = |c: &&Client| c.voice == Some(room) && c.id != me;
                    let full = limit > 0 && self.clients.iter().filter(there).count() >= limit;
                    if full && !self.may(me, MANAGE_ROOMS)? {
                        return Err("That channel is full".into());
                    }
                }
                if let Some(c) = self.clients.iter_mut().find(|c| c.id == me) {
                    c.move_to(room);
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
            ClientMsg::Camera { on } => {
                if let Some(c) = self.clients.iter_mut().find(|c| c.id == me) {
                    c.camera = on && c.voice.is_some();
                }
                self.broadcast_people()?;
            }
            ClientMsg::AddExtra { kind, name, file } => {
                self.need(me, MANAGE_EXTRAS)?;
                let odd = |c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
                if !(2..=MAX_NAME).contains(&name.len()) || name.contains(odd) {
                    let text = format!(
                        "Such a name has 2 to {MAX_NAME} lowercase letters, digits and underscores"
                    );
                    return Err(text.into());
                }
                if self.server.extras.len() >= MAX_EXTRAS {
                    return Err("This server is full of emoji, stickers and sounds".into());
                }
                self.store.add_extra(me, kind, &name, &file)?;
                self.log(me, format!("added :{name}:"))?;
                self.extras_changed()?;
            }
            ClientMsg::DeleteExtra { id } => {
                self.need(me, MANAGE_EXTRAS)?;
                if let Some(extra) = self.server.extras.iter().find(|e| e.id == id) {
                    self.log(me, format!("deleted :{}:", extra.name))?;
                }
                self.store.delete_extra(id)?;
                self.extras_changed()?;
            }
            ClientMsg::PlaySound { id } => {
                let sound = |e: &Extra| e.id == id && e.kind == Kind::Sound;
                if !self.server.extras.iter().any(sound) {
                    return Err("That sound is gone".into());
                }
                self.check_timeout(me)?;
                let Some(c) = self.clients.iter_mut().find(|c| c.id == me) else {
                    return Ok(());
                };
                let room = c.voice.ok_or("Join a voice channel first")?;
                let pause = Duration::from_millis(500);
                if c.sounded.is_some_and(|s| s.elapsed() < pause) {
                    return Ok(());
                }
                c.sounded = Some(Instant::now());
                let there = self.clients.iter().filter(|c| c.voice == Some(room));
                let there: Vec<_> = there.map(|c| c.id).collect();
                self.send(&ServerMsg::Sound { id, by: me }, |c| there.contains(&c));
            }
            ClientMsg::SetGifKey { key } => {
                self.need_owner(me)?;
                let key = key.trim();
                if key.len() > 100 || !key.chars().all(|c| c.is_ascii_alphanumeric()) {
                    return Err("This is not a key for GIPHY".into());
                }
                self.store.set("gif key", key)?;
                self.server.gif_key = key.into();
                self.broadcast_server();
            }
            ClientMsg::SaveEvent(event) => {
                let events = self.store.events()?;
                let old = events.iter().find(|e| e.id == event.id);
                match old {
                    Some(old) if old.author != me => self.need(me, MANAGE_ROOMS)?,
                    None if event.id != 0 => return Err("That event is over".into()),
                    None if events.len() >= MAX_EVENTS => {
                        return Err(format!("There can be {MAX_EVENTS} events at most").into());
                    }
                    _ => self.check_timeout(me)?,
                }
                if event.start < now() && old.is_none_or(|o| o.start != event.start) {
                    return Err("Choose a time that is still to come".into());
                }
                if let Some(room) = event.room {
                    self.room_for(me, room)?;
                }
                self.store.save_event(&Event {
                    author: me,
                    title: clean_line(&event.title, MAX_TITLE, "The name of an event")?,
                    text: match event.text.trim() {
                        "" => String::new(),
                        text => clean_text(text, false)?,
                    },
                    // Enough for everything that people plan, and it fits the database.
                    start: event.start.min(now() + 10 * 365 * 86_400_000),
                    ..event
                })?;
                self.broadcast_events()?;
            }
            ClientMsg::DeleteEvent { id } => {
                let events = self.store.events()?;
                let event = events.iter().find(|e| e.id == id);
                if event.ok_or("That event is over")?.author != me {
                    self.need(me, MANAGE_ROOMS)?;
                }
                self.store.delete_event(id)?;
                self.broadcast_events()?;
            }
            ClientMsg::Going { id, on } => {
                let events = self.store.events()?;
                let event = events.iter().find(|e| e.id == id);
                if let Some(room) = event.ok_or("That event is over")?.room {
                    self.room_for(me, room).map_err(|_| "That event is over")?;
                }
                self.store.set_going(id, me, on)?;
                self.broadcast_events()?;
            }
            ClientMsg::Friend { id, on } => {
                let user = self.store.user(id)?;
                if on && (id == me || user.gone || user.banned || user.bot) {
                    return Err("You cannot be friends with them".into());
                }
                self.store.set_friend(me, id, on)?;
                self.send_friends(me)?;
                self.send_friends(id)?;
            }
            ClientMsg::AddBot { name } => {
                self.need_owner(me)?;
                let name = clean_name(&name)?;
                let (id, token) = self.store.add_bot(&name)?;
                self.log(me, format!("added the bot {name}"))?;
                self.greet(id)?;
                self.broadcast_people()?;
                self.send(&ServerMsg::BotToken { id, token }, |c| c == me);
            }
            ClientMsg::ResetBot { id } => {
                self.need_owner(me)?;
                let bot = self.store.user(id)?;
                if !bot.bot || bot.gone {
                    return Err("That bot is gone".into());
                }
                let token = self.store.reset_bot(id)?;
                self.log(me, format!("replaced the token of {}", bot.name))?;
                let text = "Your token was replaced".into();
                self.send(&ServerMsg::Error(text), |c| c == id);
                self.clients.retain(|c| c.id != id);
                self.broadcast_people()?;
                self.send(&ServerMsg::BotToken { id, token }, |c| c == me);
            }
            ClientMsg::Log => {
                self.need(me, MODERATE_PEOPLE)?;
                let deeds = self.store.deeds()?;
                self.send(&ServerMsg::Log(deeds), |c| c == me);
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
        let camera = kind >= CAMERA;
        let on = match kind {
            VOICE => true,
            VIDEO | VIDEO_KEY | SOUND => me.sharing,
            CAMERA | CAMERA_KEY => me.camera,
            _ => false,
        };
        if !on {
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
            } else if matches!(kind, VIDEO_KEY | CAMERA_KEY) || c.synced.contains(&(id, camera)) {
                // After a lost frame the rest is undecodable until the next key frame.
                if c.video.try_send(out.clone()).is_ok() {
                    c.synced.insert((id, camera));
                } else {
                    c.synced.remove(&(id, camera));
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

    fn rooms(rx: &mut Receiver<Message>) -> Vec<u32> {
        let last = |msg| match msg {
            ServerMsg::Rooms(rooms) => Some(rooms.iter().map(|r| r.id).collect()),
            _ => None,
        };
        drain(rx).into_iter().filter_map(last).next_back().unwrap()
    }

    #[test]
    fn private_channels_stay_private() {
        let mut t = Test::new();
        let (owner, _orx) = t.add("owner");
        let (ann, mut arx) = t.add("ann");
        let (bob, mut brx) = t.add("bob");
        t.hub.handle("owner", ClientMsg::SaveBadge(badge(0, 0)));
        // Bob may manage channels, but not ones that he cannot see.
        let manager = Badge {
            name: "Manager".into(),
            ..badge(0, MANAGE_ROOMS | MANAGE_MESSAGES)
        };
        t.hub.handle("owner", ClientMsg::SaveBadge(manager));
        let give = |id, badge, on| ClientMsg::GiveBadge { id, badge, on };
        t.hub.handle("owner", give(ann, 1, true));
        t.hub.handle("owner", give(bob, 2, true));
        for who in ["ann", "bob"] {
            t.hub.handle(who, ClientMsg::Voice { room: Some(4) });
        }
        t.say("ann", LOBBY, "before");
        drain(&mut arx);
        drain(&mut brx);

        let hide = |id, roles: &[u32]| {
            ClientMsg::EditRoom(Room {
                id,
                name: "secret".into(),
                roles: roles.into(),
                ..Default::default()
            })
        };
        t.hub.handle("owner", hide(1, &[1]));
        assert_eq!(rooms(&mut arx), [1, 2, 3, 4, 5, 6]);
        assert_eq!(rooms(&mut brx), [2, 3, 4, 5, 6]);
        t.hub.handle("owner", hide(4, &[1]));
        let seen = people(&mut brx);
        let voice = |id| seen.iter().find(|p| p.id == id).unwrap().voice;
        assert_eq!((voice(ann), voice(bob)), (None, None), "bob had to leave");
        let seen = people(&mut arx);
        assert_eq!(seen.iter().find(|p| p.id == ann).unwrap().voice, Some(4));

        std::fs::write(t.hub.store.path_of("f"), "data").unwrap();
        t.hub.store.add_file(ann, "f", "a.txt", 4).unwrap();
        let with_file = ClientMsg::Chat {
            place: LOBBY,
            text: "@Manager @bob".into(),
            reply: None,
            file: Some("f".into()),
        };
        t.hub.handle("ann", with_file);
        t.hub.handle("ann", ClientMsg::Typing { place: LOBBY });
        t.hub.handle("ann", ClientMsg::Pin { id: 2 });
        assert!(drain(&mut brx).is_empty(), "nothing of it reaches bob");
        assert!(t.hub.file_for(ann, "f").is_ok() && t.hub.file_for(bob, "f").is_err());
        let text = || "x".to_string();
        for msg in [
            ClientMsg::Chat {
                place: LOBBY,
                text: text(),
                reply: None,
                file: None,
            },
            ClientMsg::History {
                place: LOBBY,
                before: None,
                search: String::new(),
                pinned: false,
            },
            ClientMsg::Poll {
                place: LOBBY,
                question: text(),
                answers: vec![text(), text()],
                several: false,
                hours: 1,
            },
            ClientMsg::Typing { place: LOBBY },
            ClientMsg::React { id: 1, reaction: 0 },
            ClientMsg::Pin { id: 1 },
            ClientMsg::Delete { id: 1 },
            hide(1, &[]),
            ClientMsg::RenameRoom {
                id: 1,
                name: text(),
            },
            ClientMsg::DeleteRoom { id: 1 },
            ClientMsg::Voice { room: Some(4) },
        ] {
            t.hub.handle("bob", msg);
            assert!(refused(&mut brx));
        }
        let [mut rx, _video] = t.hub.join(bob, "bob".into(), None).unwrap();
        let ServerMsg::Welcome {
            rooms: seen,
            unread,
            mentions,
            ..
        } = drain(&mut rx).remove(0)
        else {
            panic!()
        };
        assert!(seen.len() == 4 && unread.is_empty() && mentions.is_empty());

        // Losing the role, or the role itself, does not open the door.
        t.hub.handle("owner", give(ann, 1, false));
        assert_eq!(rooms(&mut arx), [2, 3, 5, 6]);
        t.hub.handle("owner", give(bob, 1, true));
        assert_eq!(rooms(&mut rx), [1, 2, 3, 4, 5, 6]);
        t.hub.handle("owner", ClientMsg::DeleteBadge { id: 1 });
        assert_eq!(rooms(&mut rx), [2, 3, 5, 6]);
        assert_eq!(t.hub.rooms_for(owner).unwrap().len(), 6);
        t.hub.handle("owner", hide(2, &[2]));
        t.hub.handle("owner", hide(3, &[2]));
        t.hub.handle("owner", ClientMsg::DeleteRoom { id: 3 });
        assert!(t.hub.room_for(ann, 3).is_ok(), "one stays for everyone");
    }

    #[test]
    fn threads_follow_their_channel() {
        let mut t = Test::new();
        let (_, _orx) = t.add("owner");
        let (bob, mut brx) = t.add("bob");
        let thread = |message| ClientMsg::CreateThread {
            message,
            name: "side".into(),
        };
        t.say("owner", LOBBY, "about this");
        t.say("owner", Place::Dm(bob), "and this");
        t.hub.handle("bob", thread(1));
        let side = t.hub.store.rooms().unwrap().pop().unwrap();
        assert_eq!((side.parent, side.starter), (Some(1), Some(1)));
        t.say("bob", Place::Room(side.id), "inside");
        drain(&mut brx);
        // One per message, none in a thread, and none in a direct message.
        for message in [1, 2, 3] {
            t.hub.handle("bob", thread(message));
            assert!(refused(&mut brx));
        }
        t.hub.handle("bob", ClientMsg::DeleteRoom { id: side.id });
        assert!(refused(&mut brx));

        t.hub.handle("owner", ClientMsg::SaveBadge(badge(0, 0)));
        let hidden = Room {
            id: 1,
            name: "lobby".into(),
            roles: vec![1],
            ..Default::default()
        };
        t.hub.handle("owner", ClientMsg::EditRoom(hidden));
        assert_eq!(
            rooms(&mut brx),
            [2, 3, 4, 5, 6],
            "neither it nor its thread"
        );
        t.say("bob", Place::Room(side.id), "still here?");
        assert!(refused(&mut brx));
        for id in [2, 3] {
            t.hub.handle("owner", ClientMsg::DeleteRoom { id });
        }
        assert!(t.hub.room_for(bob, 3).is_ok(), "a thread is no channel");
        t.hub.handle("owner", ClientMsg::DeleteRoom { id: 1 });
        assert!(t.hub.store.message(3).is_err(), "gone with its channel");
    }

    #[test]
    fn emoji_and_sounds_of_the_server() {
        let mut t = Test::new();
        let (owner, _orx) = t.add("owner");
        let (bob, mut brx) = t.add("bob");
        let (_, mut crx) = t.add("cat");
        for (who, id) in [(owner, "a"), (owner, "b"), (bob, "c")] {
            std::fs::write(t.hub.store.path_of(id), "data").unwrap();
            t.hub.store.add_file(who, id, "x", 4).unwrap();
        }
        let add = |kind, name: &str, file: &str| ClientMsg::AddExtra {
            kind,
            name: name.into(),
            file: file.into(),
        };
        drain(&mut brx);
        t.hub.handle("bob", add(Kind::Emoji, "mine", "c"));
        assert!(refused(&mut brx));
        for (kind, name, file) in [
            (Kind::Emoji, "cat", "a"),
            (Kind::Sound, "cat", "b"),
            (Kind::Sound, "Horn", "b"),
            (Kind::Sound, "stolen", "c"),
            (Kind::Sound, "horn", "b"),
        ] {
            t.hub.handle("owner", add(kind, name, file));
        }
        let names: Vec<_> = t.hub.server.extras.iter().map(|e| &*e.name).collect();
        assert_eq!(names, ["cat", "horn"]);
        assert!(t.hub.file_for(bob, "a").is_ok(), "everybody can see it");

        t.say("bob", LOBBY, ":cat:");
        let react = |emoji: &str| ClientMsg::ReactWith {
            id: 1,
            emoji: emoji.into(),
        };
        t.hub.handle("bob", react(":cat:"));
        drain(&mut brx);
        t.hub.handle("bob", react(":horn:"));
        assert!(refused(&mut brx));
        let others = t.hub.store.chat(bob, 1).unwrap().others;
        assert_eq!(others, [(":cat:".into(), vec![bob])]);

        let horn = t.hub.server.extras[1].id;
        let play = |id| ClientMsg::PlaySound { id };
        t.hub.handle("bob", play(horn));
        assert!(refused(&mut brx), "not in a call");
        t.hub.handle("bob", ClientMsg::Voice { room: Some(4) });
        drain(&mut brx);
        drain(&mut crx);
        t.hub.handle("bob", play(horn));
        t.hub.handle("bob", play(horn));
        let heard = drain(&mut brx);
        assert!(matches!(heard[..], [ServerMsg::Sound { by, .. }] if by == bob));
        assert!(drain(&mut crx).is_empty());
        t.hub.handle("owner", ClientMsg::DeleteExtra { id: horn });
        assert!(!t.hub.store.path_of("b").exists() && t.hub.store.path_of("a").exists());
    }

    #[test]
    fn events_and_friends() {
        let mut t = Test::new();
        let (owner, mut orx) = t.add("owner");
        let (bob, mut brx) = t.add("bob");
        let event = |id, start, room| {
            ClientMsg::SaveEvent(Event {
                id,
                title: "Game night".into(),
                start,
                room,
                ..Default::default()
            })
        };
        let events = |rx: &mut Receiver<Message>| {
            let mut found = drain(rx).into_iter().filter_map(|msg| match msg {
                ServerMsg::Events(events) => Some(events),
                _ => None,
            });
            found.next_back().unwrap()
        };
        t.hub.handle("bob", event(0, 5, None));
        assert!(refused(&mut brx), "in the past");
        t.hub.handle("owner", event(0, now() + 60_000, Some(4)));
        t.hub.handle("bob", ClientMsg::Going { id: 1, on: true });
        let seen = events(&mut brx).remove(0);
        assert_eq!((seen.author, seen.going), (owner, vec![bob]));
        t.hub.handle("bob", event(1, now() + 90_000, None));
        assert!(refused(&mut brx), "not his");
        t.hub.handle("owner", ClientMsg::SaveBadge(badge(0, 0)));
        let hidden = Room {
            id: 4,
            name: "secret".into(),
            roles: vec![1],
            ..Default::default()
        };
        t.hub.handle("owner", ClientMsg::EditRoom(hidden));
        assert!(events(&mut brx).is_empty() && events(&mut orx).len() == 1);
        t.hub.handle("owner", ClientMsg::DeleteRoom { id: 4 });
        assert_eq!(events(&mut brx)[0].room, None);

        let friend = |id, on| ClientMsg::Friend { id, on };
        t.hub.handle("bob", friend(bob, true));
        assert!(refused(&mut brx));
        t.hub.handle("bob", friend(owner, true));
        assert_eq!(t.hub.store.friends(owner).unwrap(), [vec![], vec![bob]]);
        t.hub.handle("owner", friend(bob, true));
        assert_eq!(t.hub.store.friends(bob).unwrap(), [[owner], [owner]]);
        t.hub.handle("owner", friend(bob, false));
        assert_eq!(t.hub.store.friends(bob).unwrap(), [[0; 0]; 2]);
    }

    #[test]
    fn bots_and_the_log() {
        let mut t = Test::new();
        let (_, mut orx) = t.add("owner");
        let (_, mut brx) = t.add("bob");
        let add = || ClientMsg::AddBot {
            name: "Robo".into(),
        };
        t.hub.handle("bob", add());
        assert!(refused(&mut brx));
        t.hub.handle("bob", ClientMsg::Log);
        assert!(refused(&mut brx));
        t.hub.handle("owner", add());
        let token = |rx: &mut Receiver<Message>| match drain(rx).pop() {
            Some(ServerMsg::BotToken { id, token }) => (id, token),
            _ => panic!("no token"),
        };
        let (robo, first) = token(&mut orx);
        t.hub.post(&first, 1, "beep").unwrap();
        assert_eq!(texts(&t.hub, robo, LOBBY, "beep"), ["beep"]);
        assert!(t.hub.post(&first, 4, "in a voice channel").is_err());
        let person = t.hub.store.add_login(1).unwrap();
        assert!(t.hub.post(&person, 1, "as the owner").is_err());
        drain(&mut orx);
        t.hub.handle("owner", ClientMsg::ResetBot { id: robo });
        let (_, second) = token(&mut orx);
        assert!(t.hub.post(&first, 1, "old").is_err());
        t.hub.post(&second, 1, "new").unwrap();
        t.hub.handle("owner", ClientMsg::Kick { id: robo });
        assert!(t.hub.post(&second, 1, "kicked").is_err());

        drain(&mut orx);
        t.hub.handle("owner", ClientMsg::Log);
        let Some(ServerMsg::Log(deeds)) = drain(&mut orx).pop() else {
            panic!("no log")
        };
        let deeds: Vec<_> = deeds.iter().map(|d| &*d.what).collect();
        assert_eq!(
            deeds,
            [
                "kicked Robo",
                "replaced the token of Robo",
                "added the bot Robo"
            ]
        );
    }

    #[test]
    fn polls() {
        let mut t = Test::new();
        let (ann, mut arx) = t.add("ann");
        let (bob, mut brx) = t.add("bob");
        let poll = |answers: &[&str], several| ClientMsg::Poll {
            place: LOBBY,
            question: "Which game?".into(),
            answers: answers.iter().map(|a| a.to_string()).collect(),
            several,
            hours: 1,
        };
        let long = "x".repeat(MAX_ANSWER + 1);
        drain(&mut arx);
        for wrong in [&["a"][..], &["a", " "], &["a", &long], &["a"; 11]] {
            t.hub.handle("ann", poll(wrong, false));
            assert!(refused(&mut arx));
        }
        t.hub.handle("ann", poll(&["a", "b", "c"], false));
        t.hub.handle("ann", poll(&["a", "b", "c"], true));
        for (who, id, answer) in [
            ("ann", 1, 0),
            ("ann", 1, 1),
            ("bob", 1, 1),
            ("bob", 1, 3),
            ("ann", 2, 0),
            ("ann", 2, 2),
            ("bob", 2, 0),
            ("bob", 2, 0),
        ] {
            t.hub.handle(who, ClientMsg::Vote { id, answer });
        }
        let votes = |id| {
            let poll = t.hub.store.chat(bob, id).unwrap().poll.unwrap();
            poll.answers
                .into_iter()
                .map(|(_, who)| who)
                .collect::<Vec<_>>()
        };
        assert_eq!(votes(1), [vec![], vec![ann, bob], vec![]]);
        assert_eq!(votes(2), [vec![ann], vec![], vec![ann]]);
        t.say("ann", LOBBY, "no poll");
        drain(&mut brx);
        t.hub.handle("bob", ClientMsg::Vote { id: 3, answer: 0 });
        assert!(refused(&mut brx));
        drain(&mut arx);
        let edit = ClientMsg::Edit {
            id: 1,
            text: "Another question?".into(),
        };
        t.hub.handle("ann", edit);
        assert!(refused(&mut arx), "people voted on the old question");
        let over = Poll {
            answers: vec![("a".into(), vec![]), ("b".into(), vec![])],
            several: false,
            ends: 1,
        };
        t.hub
            .write(ann, LOBBY, "Over", None, None, Some(&over))
            .unwrap();
        drain(&mut brx);
        t.hub.handle("bob", ClientMsg::Vote { id: 4, answer: 0 });
        assert!(refused(&mut brx));
    }

    #[test]
    fn leaving_kicking_and_a_new_owner() {
        let mut t = Test::new();
        let (owner, mut orx) = t.add("owner");
        let (ann, mut arx) = t.add("ann");
        let (bob, mut brx) = t.add("bob");
        t.hub.handle("owner", ClientMsg::SaveBadge(badge(0, 0)));
        let give = ClientMsg::GiveBadge {
            id: bob,
            badge: 1,
            on: true,
        };
        t.hub.handle("owner", give);
        let login = t.hub.store.add_login(bob).unwrap();
        t.say("bob", LOBBY, "hello");
        drain(&mut arx);
        t.hub.handle("ann", ClientMsg::Kick { id: bob });
        assert!(refused(&mut arx));
        drain(&mut orx);
        t.hub.handle("owner", ClientMsg::Leave);
        assert!(refused(&mut orx), "a server needs an owner");

        t.hub.handle("owner", ClientMsg::Kick { id: bob });
        assert!(brx.is_closed() || matches!(drain(&mut brx).last(), Some(ServerMsg::Error(_))));
        assert!(t.hub.who("bob").is_none() && t.hub.store.use_login(&login).unwrap().is_none());
        let seen = people(&mut arx).into_iter().find(|p| p.id == bob).unwrap();
        assert!(seen.gone && seen.badges.is_empty() && seen.name == "bob");
        t.say("ann", Place::Dm(bob), "still there?");
        assert!(refused(&mut arx));

        let own = |id| ClientMsg::SetRole {
            id,
            role: Role::Owner,
        };
        drain(&mut orx);
        t.hub.handle("owner", own(bob));
        assert!(refused(&mut orx), "not somebody who left");
        t.hub.handle("owner", own(ann));
        let role = |t: &Test, id| t.hub.store.user(id).unwrap().role;
        assert_eq!(
            (role(&t, owner), role(&t, ann)),
            (Role::Moderator, Role::Owner)
        );
        t.hub.handle("owner", ClientMsg::Leave);
        assert!(t.hub.store.user(owner).unwrap().gone && role(&t, owner) == Role::Member);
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
        t.hub.handle("Ann", ClientMsg::SaveBadge(badge(0, 0)));
        t.hub.store.give_badge(other, 1, true).unwrap();
        t.say("bob", Place::Room(3), "@helper please");
        assert_eq!(t.hub.store.mentions(other).unwrap(), [(2, 1), (3, 1)]);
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
        assert!(t.hub.file_for(ann, "f1").is_err(), "not sent yet");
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
        assert!(t.hub.file_for(bob, "f1").is_ok() && t.hub.file_for(eve, "f1").is_err());
        assert!(
            t.hub.file_for(eve, "f2").is_ok() && t.hub.file_for(eve, "../voicespeak.db").is_err()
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
        assert!(t.hub.file_for(bob, "p1").is_err());
        t.hub.handle("ann", set("p1"));
        t.hub.handle("ann", set("big"));
        assert_eq!(t.hub.store.user(ann).unwrap().avatar.as_deref(), Some("p1"));
        assert!(t.hub.file_for(bob, "p1").is_ok());
        let icon = |file: Option<&str>| ClientMsg::SetIcon {
            file: file.map(String::from),
        };
        std::fs::write(t.hub.store.path_of("icon"), "data").unwrap();
        t.hub.store.add_file(ann, "icon", "me.png", 4).unwrap();
        drain(&mut brx);
        t.hub.handle("bob", icon(Some("icon")));
        assert!(refused(&mut brx), "only the owner");
        t.hub.handle("ann", icon(Some("icon")));
        assert!(t.hub.file_for(bob, "icon").is_ok());
        t.hub = Hub::new(Store::open(&t.dir).unwrap(), None).unwrap();
        assert_eq!(t.hub.server.icon.as_deref(), Some("icon"));
        let _arx = t.connect(ann, "ann");
        t.hub.handle("ann", icon(None));
        assert!(!t.hub.store.path_of("icon").exists() && t.hub.server.icon.is_none());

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
