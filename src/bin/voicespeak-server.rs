// Skipped: database, accounts, UDP transport. One WebSocket per person carries chat, voice and screens.
use axum::{
    Router,
    body::Bytes,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use std::{
    collections::{HashSet, VecDeque},
    env,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::mpsc::{Receiver, Sender, channel},
    time::{interval, timeout},
};
use voicespeak::*;

const ROOMS: [&str; 3] = ["lobby", "games", "music"];
const VOICE_ROOMS: [&str; 3] = ["lounge", "game night", "focus"];
// shortcut: history lives in memory and is lost on restart, add SQLite when it must survive.
const HISTORY: usize = 200;
const QUEUE: usize = 256;

struct Client {
    person: Person,
    tx: Sender<Message>,
    /// People whose video this client has followed without a gap since a key frame.
    synced: HashSet<u32>,
}

#[derive(Default)]
struct Hub {
    next_id: u32,
    next_chat: u64,
    clients: Vec<Client>,
    history: [VecDeque<Chat>; ROOMS.len()],
}

fn encode(msg: &ServerMsg) -> Message {
    Message::Text(serde_json::to_string(msg).expect("plain data serializes").into())
}

fn clean_name(name: &str) -> Option<String> {
    let name = name.trim();
    (1..=MAX_NAME).contains(&name.chars().count()).then(|| name.into())
}

fn clean_text(text: &str) -> Option<String> {
    let text = text.trim();
    (1..=MAX_TEXT).contains(&text.chars().count()).then(|| text.into())
}

impl Hub {
    // A client whose queue is full is dropped here; its closed channel then ends its socket.
    fn broadcast(&mut self, msg: &ServerMsg) {
        let msg = encode(msg);
        self.clients.retain(|c| c.tx.try_send(msg.clone()).is_ok());
    }

    fn broadcast_people(&mut self) {
        let people = self.clients.iter().map(|c| c.person.clone()).collect();
        self.broadcast(&ServerMsg::People(people));
    }

    fn join(&mut self, name: &str) -> Option<(u32, Receiver<Message>)> {
        let name = clean_name(name)?;
        let (tx, rx) = channel(QUEUE);
        self.next_id += 1;
        let id = self.next_id;
        let rooms = ROOMS.map(String::from).to_vec();
        let voice_rooms = VOICE_ROOMS.map(String::from).to_vec();
        let history = self.history.iter().flatten().cloned().collect();
        tx.try_send(encode(&ServerMsg::Welcome { id, rooms, voice_rooms, history })).ok()?;
        let person = Person { id, name, voice: None, sharing: false, muted: false, deaf: false };
        self.clients.push(Client { person, tx, synced: HashSet::new() });
        self.broadcast_people();
        Some((id, rx))
    }

    fn leave(&mut self, id: u32) {
        self.clients.retain(|c| c.person.id != id);
        self.broadcast_people();
    }

    fn find_chat(&mut self, id: u64) -> Option<&mut Chat> {
        self.history.iter_mut().flatten().find(|c| c.id == id)
    }

    fn handle(&mut self, id: u32, msg: ClientMsg) {
        let Some(me) = self.clients.iter_mut().find(|c| c.person.id == id) else { return };
        match msg {
            ClientMsg::Rename { name } => {
                let Some(name) = clean_name(&name) else { return };
                me.person.name = name;
                self.broadcast_people();
            }
            ClientMsg::Chat { room, text, reply } => {
                let Some(text) = clean_text(&text).filter(|_| room < ROOMS.len()) else { return };
                let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                self.next_chat += 1;
                let chat = Chat {
                    id: self.next_chat,
                    room,
                    author: id,
                    name: me.person.name.clone(),
                    text,
                    time,
                    edited: false,
                    reply,
                    reactions: Default::default(),
                };
                self.broadcast(&ServerMsg::Chat(chat.clone()));
                let history = &mut self.history[room];
                history.push_back(chat);
                if history.len() > HISTORY {
                    history.pop_front();
                }
            }
            ClientMsg::Edit { id: chat, text } => {
                let Some(text) = clean_text(&text) else { return };
                let Some(chat) = self.find_chat(chat).filter(|c| c.author == id) else { return };
                chat.text = text;
                chat.edited = true;
                let chat = chat.clone();
                self.broadcast(&ServerMsg::Update(chat));
            }
            ClientMsg::Delete { id: chat } => {
                if self.find_chat(chat).is_none_or(|c| c.author != id) {
                    return;
                }
                self.history.iter_mut().for_each(|h| h.retain(|c| c.id != chat));
                self.broadcast(&ServerMsg::Deleted(chat));
            }
            ClientMsg::React { id: chat, reaction } => {
                let Some(chat) = self.find_chat(chat) else { return };
                let Some(who) = chat.reactions.get_mut(reaction) else { return };
                match who.iter().position(|w| *w == id) {
                    Some(i) => drop(who.remove(i)),
                    None => who.push(id),
                }
                let chat = chat.clone();
                self.broadcast(&ServerMsg::Update(chat));
            }
            ClientMsg::Typing { room } => self.broadcast(&ServerMsg::Typing { id, room }),
            ClientMsg::Mic { muted, deaf } => {
                (me.person.muted, me.person.deaf) = (muted, deaf);
                self.broadcast_people();
            }
            ClientMsg::Voice { room } => {
                me.person.voice = room.filter(|r| *r < VOICE_ROOMS.len());
                me.person.sharing = false;
                me.synced.clear();
                self.broadcast_people();
            }
            ClientMsg::Share { on } => {
                me.person.sharing = on && me.person.voice.is_some();
                self.broadcast_people();
            }
            ClientMsg::Join { .. } => {}
        }
    }

    fn media(&mut self, id: u32, data: &[u8]) {
        let Some((&kind, payload)) = data.split_first() else { return };
        let Some(me) = self.clients.iter().find(|c| c.person.id == id) else { return };
        let Some(room) = me.person.voice else { return };
        if kind > VIDEO_KEY || (kind != VOICE && !me.person.sharing) {
            return;
        }
        let mut out = Vec::with_capacity(data.len() + 4);
        out.push(kind);
        out.extend(id.to_le_bytes());
        out.extend(payload);
        let out = Message::Binary(Bytes::from(out));
        for c in self.clients.iter_mut().filter(|c| c.person.id != id && c.person.voice == Some(room)) {
            // Late media is useless: slow links lose video first, then voice, and never chat.
            let queued = c.tx.max_capacity() - c.tx.capacity();
            let send = if kind == VOICE {
                queued < 50
            } else if queued >= 15 {
                c.synced.remove(&id);
                false
            } else {
                kind == VIDEO_KEY && { c.synced.insert(id); true } || c.synced.contains(&id)
            };
            if send {
                let _ = c.tx.try_send(out.clone());
            }
        }
    }
}

struct App {
    password: String,
    hub: Mutex<Hub>,
}

async fn upgrade(State(app): State<Arc<App>>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    // Only browsers send Origin, and only a hostile web page would connect from one.
    if headers.contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.max_message_size(MAX_MESSAGE).max_frame_size(MAX_MESSAGE).on_upgrade(move |socket| serve(app, socket))
}

async fn serve(app: Arc<App>, mut socket: WebSocket) {
    let Ok(Some(Ok(Message::Text(first)))) = timeout(Duration::from_secs(10), socket.recv()).await else { return };
    let Ok(ClientMsg::Join { name, password }) = serde_json::from_str(&first) else { return };
    let joined = if password == app.password { app.hub.lock().unwrap().join(&name) } else { None };
    let Some((id, mut rx)) = joined else {
        let _ = socket.send(encode(&ServerMsg::Error("Wrong password or name".into()))).await;
        return;
    };

    let (mut sink, mut stream) = socket.split();
    let write = async {
        let mut ping = interval(Duration::from_secs(30));
        loop {
            let msg = tokio::select! {
                msg = rx.recv() => msg,
                _ = ping.tick() => Some(Message::Ping(Bytes::new())),
            };
            let Some(msg) = msg else { break };
            if sink.send(msg).await.is_err() {
                break;
            }
        }
    };
    // Every ping gets a pong, so a minute of silence means the connection is dead.
    let read = async {
        while let Ok(Some(Ok(msg))) = timeout(Duration::from_secs(75), stream.next()).await {
            match msg {
                Message::Text(text) => {
                    if let Ok(msg) = serde_json::from_str(&text) {
                        app.hub.lock().unwrap().handle(id, msg);
                    }
                }
                Message::Binary(data) => app.hub.lock().unwrap().media(id, &data),
                _ => {}
            }
        }
    };
    tokio::select! { _ = write => {}, _ = read => {} }
    app.hub.lock().unwrap().leave(id);
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let addr = env::var("ADDR").unwrap_or("127.0.0.1:3000".into());
    let password = env::var("PASSWORD").unwrap_or_default();
    if password.is_empty() {
        eprintln!("PASSWORD is not set: anyone who can reach this server can join");
    }
    let app = Router::new()
        .route("/ws", get(upgrade))
        .with_state(Arc::new(App { password, hub: Default::default() }));
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("Voicespeak server on {addr}");
    axum::serve(listener, app).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(rx: &mut Receiver<Message>) -> ServerMsg {
        serde_json::from_str(rx.try_recv().unwrap().to_text().unwrap()).unwrap()
    }
    fn drain(rx: &mut Receiver<Message>) {
        while rx.try_recv().is_ok() {}
    }

    #[test]
    fn chat() {
        let mut hub = Hub::default();
        assert!(hub.join("  ").is_none());
        let (a, mut arx) = hub.join("ann").unwrap();
        drain(&mut arx);
        hub.handle(a, ClientMsg::Chat { room: 9, text: "no such room".into(), reply: None });
        hub.handle(a, ClientMsg::Chat { room: 1, text: "x".repeat(MAX_TEXT + 1), reply: None });
        hub.handle(a, ClientMsg::Chat { room: 1, text: " hi ".into(), reply: None });
        assert!(matches!(text(&mut arx), ServerMsg::Chat(c) if c.text == "hi" && c.room == 1 && c.name == "ann"));
        let (_, mut brx) = hub.join("bob").unwrap();
        assert!(matches!(text(&mut brx), ServerMsg::Welcome { history, .. } if history.len() == 1));
        for _ in 0..QUEUE + HISTORY {
            hub.handle(a, ClientMsg::Chat { room: 0, text: "spam".into(), reply: None });
        }
        assert!(hub.clients.is_empty(), "clients that never read are dropped");
        assert!(hub.history[0].len() <= HISTORY);
    }

    #[test]
    fn only_the_author_changes_a_message() {
        let mut hub = Hub::default();
        let (a, _arx) = hub.join("ann").unwrap();
        let (b, mut brx) = hub.join("bob").unwrap();
        hub.handle(a, ClientMsg::Chat { room: 0, text: "one".into(), reply: None });
        drain(&mut brx);

        hub.handle(b, ClientMsg::Edit { id: 1, text: "hacked".into() });
        hub.handle(b, ClientMsg::Delete { id: 1 });
        hub.handle(b, ClientMsg::React { id: 1, reaction: 99 });
        assert!(brx.try_recv().is_err());

        hub.handle(b, ClientMsg::React { id: 1, reaction: 0 });
        assert!(matches!(text(&mut brx), ServerMsg::Update(c) if c.reactions[0] == [b]));
        hub.handle(b, ClientMsg::React { id: 1, reaction: 0 });
        assert!(matches!(text(&mut brx), ServerMsg::Update(c) if c.reactions[0].is_empty()));
        hub.handle(a, ClientMsg::Edit { id: 1, text: "two".into() });
        assert!(matches!(text(&mut brx), ServerMsg::Update(c) if c.text == "two" && c.edited));
        hub.handle(a, ClientMsg::Delete { id: 1 });
        assert!(matches!(text(&mut brx), ServerMsg::Deleted(1)));
        assert!(hub.history[0].is_empty());
    }

    #[test]
    fn media() {
        let mut hub = Hub::default();
        let (a, _arx) = hub.join("ann").unwrap();
        let (b, mut brx) = hub.join("bob").unwrap();
        let (c, mut crx) = hub.join("cat").unwrap();
        hub.handle(a, ClientMsg::Share { on: true });
        assert!(!hub.clients[0].person.sharing, "sharing needs voice");
        for (id, room) in [(a, 0), (b, 0), (c, 1)] {
            hub.handle(id, ClientMsg::Voice { room: Some(room) });
        }
        drain(&mut brx);
        drain(&mut crx);

        hub.media(a, &[VIDEO_KEY, 7]);
        assert!(brx.try_recv().is_err(), "not sharing yet");
        hub.handle(a, ClientMsg::Share { on: true });
        drain(&mut brx);
        drain(&mut crx);
        hub.media(a, &[VIDEO, 7]);
        assert!(brx.try_recv().is_err(), "video starts at a key frame");
        hub.media(a, &[VIDEO_KEY, 7]);
        assert_eq!(brx.try_recv().unwrap().into_data()[..], [VIDEO_KEY, a as u8, 0, 0, 0, 7]);

        for _ in 0..40 {
            hub.media(a, &[VIDEO, 7]);
        }
        drain(&mut brx);
        hub.media(a, &[VIDEO, 7]);
        assert!(brx.try_recv().is_err(), "after a gap, wait for the next key frame");
        hub.media(a, &[VOICE, 7]);
        assert!(brx.try_recv().is_ok());
        hub.media(a, &[]);
        assert!(crx.try_recv().is_err(), "other rooms hear nothing");
    }
}
