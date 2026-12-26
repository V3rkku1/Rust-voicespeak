// Skipped: database, accounts, SFU/media server, JS framework. Browsers carry audio and video peer to peer.
use axum::{
    Router,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    env,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::mpsc::{Receiver, Sender, channel},
    time::{interval, timeout},
};

const ROOMS: [&str; 3] = ["lobby", "games", "music"];
// shortcut: history lives in memory and is lost on restart, add SQLite when it must survive.
const HISTORY: usize = 200;

#[derive(Deserialize)]
struct Join {
    name: String,
    password: String,
    room: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum ClientMsg {
    Chat { text: String },
    Voice { on: bool },
    Signal { to: u64, data: Value },
}

#[derive(Serialize)]
struct Client {
    id: u64,
    name: String,
    voice: bool,
    #[serde(skip)]
    tx: Sender<String>,
}

#[derive(Default)]
struct Room {
    next_id: u64,
    clients: Vec<Client>,
    history: VecDeque<Value>,
}

impl Room {
    // A client whose queue is full is dropped here; its closed channel then ends its socket loop.
    fn broadcast(&mut self, msg: &Value) {
        let msg = msg.to_string();
        self.clients.retain(|c| c.tx.try_send(msg.clone()).is_ok());
    }

    fn broadcast_peers(&mut self) {
        let msg = json!({"type": "peers", "peers": self.clients});
        self.broadcast(&msg);
    }

    fn join(&mut self, name: &str) -> Option<(u64, Receiver<String>)> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 32 {
            return None;
        }
        let (tx, rx) = channel(256);
        self.next_id += 1;
        let id = self.next_id;
        let welcome = json!({"type": "welcome", "id": id, "history": self.history});
        tx.try_send(welcome.to_string()).ok()?;
        self.clients.push(Client { id, name: name.into(), voice: false, tx });
        self.broadcast_peers();
        Some((id, rx))
    }

    fn leave(&mut self, id: u64) {
        self.clients.retain(|c| c.id != id);
        self.broadcast_peers();
    }

    fn handle(&mut self, id: u64, msg: ClientMsg) {
        let Some(me) = self.clients.iter_mut().find(|c| c.id == id) else { return };
        match msg {
            ClientMsg::Chat { text } => {
                let text = text.trim();
                if text.is_empty() || text.chars().count() > 2000 {
                    return;
                }
                let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
                let msg = json!({"type": "chat", "name": me.name, "text": text, "time": time});
                self.broadcast(&msg);
                self.history.push_back(msg);
                if self.history.len() > HISTORY {
                    self.history.pop_front();
                }
            }
            ClientMsg::Voice { on } => {
                me.voice = on;
                self.broadcast_peers();
            }
            ClientMsg::Signal { to, data } => {
                if let Some(peer) = self.clients.iter().find(|c| c.id == to) {
                    let _ = peer.tx.try_send(json!({"type": "signal", "from": id, "data": data}).to_string());
                }
            }
        }
    }
}

struct App {
    password: String,
    rooms: [Mutex<Room>; ROOMS.len()],
}

async fn upgrade(State(app): State<Arc<App>>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    // Browsers let any website open a WebSocket here, so only accept our own page.
    let get = |h| headers.get(h).and_then(|v| v.to_str().ok());
    if let Some(origin) = get(header::ORIGIN)
        && origin.split_once("://").map(|(_, host)| host) != get(header::HOST)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.max_message_size(64 * 1024).on_upgrade(move |socket| serve(app, socket))
}

async fn serve(app: Arc<App>, mut socket: WebSocket) {
    let Ok(Some(Ok(Message::Text(first)))) = timeout(Duration::from_secs(10), socket.recv()).await else { return };
    let Ok(join) = serde_json::from_str::<Join>(&first) else { return };
    let room = ROOMS.iter().position(|r| *r == join.room).map(|i| &app.rooms[i]);
    let joined = match room {
        Some(room) if join.password == app.password => {
            room.lock().unwrap().join(&join.name).map(|(id, rx)| (room, id, rx))
        }
        _ => None,
    };
    let Some((room, id, mut rx)) = joined else {
        let error = json!({"type": "error", "text": "Wrong password, name or room"});
        let _ = socket.send(Message::Text(error.to_string().into())).await;
        return;
    };

    let mut ping = interval(Duration::from_secs(30));
    let mut alive = true;
    loop {
        tokio::select! {
            out = rx.recv() => {
                let Some(out) = out else { break };
                if socket.send(Message::Text(out.into())).await.is_err() { break }
            }
            _ = ping.tick() => {
                if !alive || socket.send(Message::Ping(Default::default())).await.is_err() { break }
                alive = false;
            }
            msg = socket.recv() => {
                let Some(Ok(msg)) = msg else { break };
                alive = true;
                if let Message::Text(text) = msg && let Ok(msg) = serde_json::from_str(&text) {
                    room.lock().unwrap().handle(id, msg);
                }
            }
        }
    }
    room.lock().unwrap().leave(id);
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let addr = env::var("ADDR").unwrap_or("127.0.0.1:3000".into());
    let password = env::var("PASSWORD").unwrap_or_default();
    if password.is_empty() {
        eprintln!("PASSWORD is not set: anyone who can reach this server can join");
    }
    let app = Router::new()
        .route("/", get(Html(include_str!("index.html"))))
        .route("/ws", get(upgrade))
        .with_state(Arc::new(App { password, rooms: Default::default() }));
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("Voicespeak on http://{addr}");
    axum::serve(listener, app).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(rx: &mut Receiver<String>) -> Value {
        serde_json::from_str(&rx.try_recv().unwrap()).unwrap()
    }

    #[test]
    fn room_flow() {
        let mut room = Room::default();
        assert!(room.join("  ").is_none());
        let (a, mut arx) = room.join("ann").unwrap();
        let (b, mut brx) = room.join("bob").unwrap();
        while arx.try_recv().is_ok() {}
        while brx.try_recv().is_ok() {}

        room.handle(a, ClientMsg::Chat { text: "x".repeat(2001) });
        room.handle(a, ClientMsg::Chat { text: " hi ".into() });
        assert_eq!(next(&mut brx)["text"], "hi");
        assert_eq!(next(&mut arx)["name"], "ann");

        room.handle(a, ClientMsg::Signal { to: b, data: json!(1) });
        assert_eq!(next(&mut brx)["from"], a);
        assert!(arx.try_recv().is_err());

        room.handle(b, ClientMsg::Voice { on: true });
        assert_eq!(next(&mut arx)["peers"][1]["voice"], true);
        room.leave(b);
        assert_eq!(next(&mut arx)["peers"].as_array().unwrap().len(), 1);

        for _ in 0..300 {
            room.handle(a, ClientMsg::Chat { text: "spam".into() });
        }
        assert!(room.clients.is_empty(), "client that never reads is dropped");
        assert!(room.history.len() <= HISTORY);
    }
}
