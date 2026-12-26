//! Who is connected, what they may do, and who hears about it.
use crate::{Refused, store::Store};
use axum::{body::Bytes, extract::ws::Message};
use std::collections::HashSet;
use tokio::sync::mpsc::{Receiver, Sender, channel};
use voicespeak::*;

pub const QUEUE: usize = 256;
const MAX_ROOMS: usize = 100;

type Result<T> = std::result::Result<T, Refused>;

struct Client {
    id: u32,
    /// Tells this connection apart from a later one of the same account.
    token: String,
    tx: Sender<Message>,
    voice: Option<u32>,
    sharing: bool,
    muted: bool,
    deaf: bool,
    /// People whose video this client has followed without a gap since a key frame.
    synced: HashSet<u32>,
}

pub struct Hub {
    pub store: Store,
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
    pub fn new(store: Store) -> Self {
        Self {
            store,
            clients: vec![],
        }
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
        let person = |u: crate::store::User| {
            let c = self.clients.iter().find(|c| c.id == u.id);
            Person {
                id: u.id,
                name: u.name,
                role: u.role,
                banned: u.banned,
                online: c.is_some(),
                voice: c.and_then(|c| c.voice),
                sharing: c.is_some_and(|c| c.sharing),
                muted: c.is_some_and(|c| c.muted),
                deaf: c.is_some_and(|c| c.deaf),
            }
        };
        let people = self.store.users()?.into_iter().map(person).collect();
        self.broadcast(&ServerMsg::People(people));
        Ok(())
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

    pub fn join(&mut self, id: u32, token: String) -> Result<Receiver<Message>> {
        // One connection per account: the newest wins, so a dead one never locks its owner out.
        let elsewhere = ServerMsg::Error("This account connected from somewhere else".into());
        self.send(&elsewhere, |c| c == id);
        self.clients.retain(|c| c.id != id);

        let (tx, rx) = channel(QUEUE);
        let store = &self.store;
        let (rooms, dms, unread) = (store.rooms()?, store.dms(id)?, store.unread(id)?);
        let _ = tx.try_send(encode(&ServerMsg::Welcome {
            id,
            token: token.clone(),
            rooms,
            dms,
            unread,
        }));
        self.clients.push(Client {
            id,
            token,
            tx,
            voice: None,
            sharing: false,
            muted: false,
            deaf: false,
            synced: HashSet::new(),
        });
        self.broadcast_people()?;
        Ok(rx)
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
            Place::Room(_) => Err("That room is gone".into()),
            Place::Dm(peer) if peer != me => self.store.user(peer).map(drop),
            Place::Dm(_) => Err("You cannot write to yourself".into()),
        }
    }

    fn need(&self, me: u32, role: Role) -> Result<()> {
        if self.store.user(me)?.role < role {
            Err("You are not allowed to do that".into())
        } else {
            Ok(())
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
            ClientMsg::Chat {
                place,
                text,
                reply,
                file,
            } => {
                self.check_place(me, place)?;
                let text = clean_text(&text, file.is_some())?;
                let stored = self
                    .store
                    .add_message(me, place, &text, reply, file.as_deref())?;
                self.store.mark_read(me, place, stored.id)?;
                self.deliver(stored.id, ServerMsg::Chat)?;
            }
            ClientMsg::Edit { id, text } => {
                if self.store.message(id)?.author != me {
                    return Err("You can only edit your own messages".into());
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
                    self.need(me, Role::Moderator)?;
                }
                self.store.delete_message(id)?;
                let involved = |c| {
                    stored
                        .peer
                        .is_none_or(|peer| c == peer || c == stored.author)
                };
                self.send(&ServerMsg::Deleted(id), involved);
            }
            ClientMsg::React { id, reaction } => {
                self.store
                    .message(id)?
                    .place(me)
                    .ok_or("That message is gone")?;
                if reaction < REACTIONS.len() {
                    self.store.react(id, reaction, me)?;
                    self.deliver(id, ServerMsg::Update)?;
                }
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
            } => {
                self.check_place(me, place)?;
                let chats = self.store.history(me, place, before, search.trim())?;
                self.send(
                    &ServerMsg::History {
                        place,
                        before,
                        search,
                        chats,
                    },
                    |c| c == me,
                );
            }
            ClientMsg::CreateRoom { name, voice } => {
                self.need(me, Role::Moderator)?;
                if self.store.rooms()?.len() >= MAX_ROOMS {
                    return Err(format!("There can be {MAX_ROOMS} rooms at most").into());
                }
                self.store.add_room(&clean_name(&name)?, voice)?;
                self.broadcast_rooms()?;
            }
            ClientMsg::RenameRoom { id, name } => {
                self.need(me, Role::Moderator)?;
                self.store.rename_room(id, &clean_name(&name)?)?;
                self.broadcast_rooms()?;
            }
            ClientMsg::DeleteRoom { id } => {
                self.need(me, Role::Moderator)?;
                if !self.store.rooms()?.iter().any(|r| r.id != id && !r.voice) {
                    return Err("The last text room has to stay".into());
                }
                self.store.delete_room(id)?;
                for c in self.clients.iter_mut().filter(|c| c.voice == Some(id)) {
                    (c.voice, c.sharing) = (None, false);
                }
                self.broadcast_rooms()?;
                self.broadcast_people()?;
            }
            ClientMsg::SetRole { id, role } => {
                self.need(me, Role::Owner)?;
                if id == me || role == Role::Owner {
                    return Err("There is exactly one owner".into());
                }
                self.store.set_role(id, role)?;
                self.broadcast_people()?;
            }
            ClientMsg::Ban { id, banned } => {
                self.need(me, Role::Moderator)?;
                if self.store.user(id)?.role >= self.store.user(me)?.role {
                    return Err("You can only ban people ranked below you".into());
                }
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
                if let Some(room) = room
                    && !self.store.rooms()?.iter().any(|r| r.id == room && r.voice)
                {
                    return Err("That room is gone".into());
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
        if kind > VIDEO_KEY || (kind != VOICE && !me.sharing) {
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
            let queued = c.tx.max_capacity() - c.tx.capacity();
            let send = match kind {
                VOICE => queued < 50,
                _ if queued >= 15 => {
                    c.synced.remove(&id);
                    false
                }
                VIDEO_KEY => {
                    c.synced.insert(id);
                    true
                }
                _ => c.synced.contains(&id),
            };
            if send {
                let _ = c.tx.try_send(out.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::random_id;

    struct Test {
        hub: Hub,
        dir: std::path::PathBuf,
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
                hub: Hub::new(Store::open(&dir).unwrap()),
                dir,
            }
        }
        /// Registers someone whose token is their name, and connects them.
        fn add(&mut self, name: &str) -> (u32, Receiver<Message>) {
            let id = self.hub.store.add_user(name, "").unwrap();
            (id, self.connect(id, name))
        }
        fn connect(&mut self, id: u32, name: &str) -> Receiver<Message> {
            let mut rx = self.hub.join(id, name.into()).unwrap();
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
            .history(me, place, None, search)
            .unwrap()
            .into_iter()
            .map(|c| c.text)
            .collect()
    }

    const LOBBY: Place = Place::Room(1);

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

        t.hub = Hub::new(Store::open(&t.dir).unwrap());
        let page = t.hub.store.history(ann, LOBBY, None, "").unwrap();
        assert_eq!(
            (page.len(), page[0].text.as_str(), page[49].text.as_str()),
            (PAGE, "Line 10", "Line 59")
        );
        let older = t
            .hub
            .store
            .history(ann, LOBBY, Some(page[0].id), "")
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
            ClientMsg::Delete { id: 1 },
            ClientMsg::Edit {
                id: 1,
                text: "x".into(),
            },
            ClientMsg::CreateRoom {
                name: "x".into(),
                voice: false,
            },
            ClientMsg::RenameRoom {
                id: 1,
                name: "x".into(),
            },
            ClientMsg::DeleteRoom { id: 1 },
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
        t.hub.handle("ann", ClientMsg::Delete { id: 1 });
        assert!(texts(&t.hub, ann, LOBBY, "").is_empty());

        t.hub.handle(
            "ann",
            ClientMsg::CreateRoom {
                name: "plans".into(),
                voice: false,
            },
        );
        let plans = t.hub.store.rooms().unwrap().pop().unwrap().id;
        t.say("bob", Place::Room(plans), "in plans");
        t.hub.handle("ann", ClientMsg::DeleteRoom { id: plans });
        assert!(
            t.hub.store.message(2).is_err(),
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

        let id = t.hub.store.history(ann, LOBBY, None, "").unwrap()[0].id;
        t.hub.handle("ann", ClientMsg::Delete { id });
        assert!(!t.hub.store.path_of("f2").exists() && t.hub.store.path_of("f1").exists());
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
        t.hub.handle("ann", ClientMsg::Share { on: true });
        assert!(!t.hub.clients[0].sharing, "sharing needs voice");
        for (who, room) in [("ann", 4), ("bob", 4), ("cat", 5)] {
            t.hub.handle(who, ClientMsg::Voice { room: Some(room) });
        }
        drain(&mut brx);
        t.hub.media("ann", &[VIDEO_KEY, 7]);
        assert!(brx.try_recv().is_err(), "not sharing yet");
        t.hub.handle("ann", ClientMsg::Share { on: true });
        drain(&mut brx);
        drain(&mut crx);
        t.hub.media("ann", &[VIDEO, 7]);
        assert!(brx.try_recv().is_err(), "video starts at a key frame");
        t.hub.media("ann", &[VIDEO_KEY, 7]);
        assert_eq!(
            brx.try_recv().unwrap().into_data()[..],
            [VIDEO_KEY, a as u8, 0, 0, 0, 7]
        );

        for _ in 0..40 {
            t.hub.media("ann", &[VIDEO, 7]);
        }
        drain(&mut brx);
        t.hub.media("ann", &[VIDEO, 7]);
        assert!(
            brx.try_recv().is_err(),
            "after a gap, wait for the next key frame"
        );
        t.hub.media("ann", &[VOICE, 7]);
        assert!(brx.try_recv().is_ok());
        t.hub.media("ann", &[]);
        assert!(crx.try_recv().is_err(), "other rooms hear nothing");
    }
}
