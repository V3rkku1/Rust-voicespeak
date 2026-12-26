// Skipped: UDP transport, separate media server, email, backups. One WebSocket per person carries chat, voice and
// screens; files use plain HTTP next to it. All data is in one folder, so copying it is the backup.
mod hub;
mod store;

use axum::{
    Router,
    body::Bytes,
    extract::{
        DefaultBodyLimit, Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use hub::{Hub, clean_name, encode};
use std::{
    collections::HashMap,
    env,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use store::Store;
use tokio::{
    sync::Semaphore,
    task::spawn_blocking,
    time::{interval, timeout},
};
use voicespeak::*;

/// Why a request failed, in words for the person who made it.
#[derive(Debug)]
pub struct Refused(String);

impl From<&str> for Refused {
    fn from(text: &str) -> Self {
        Self(text.into())
    }
}
impl From<String> for Refused {
    fn from(text: String) -> Self {
        Self(text)
    }
}
impl From<rusqlite::Error> for Refused {
    fn from(e: rusqlite::Error) -> Self {
        eprintln!("Database: {e}");
        Self("The server has a problem with its database".into())
    }
}

struct App {
    invite: String,
    hub: Mutex<Hub>,
    /// Hashing a password takes 20 MB and a CPU core for a moment, so only a few run at once.
    hashing: Semaphore,
    failures: Mutex<HashMap<String, (u32, Instant)>>,
}

const LOCKOUT: Duration = Duration::from_secs(30);

impl App {
    fn new(store: Store, invite: String) -> Self {
        Self {
            invite,
            hub: Mutex::new(Hub::new(store)),
            hashing: Semaphore::new(2),
            failures: Default::default(),
        }
    }

    fn hub(&self) -> MutexGuard<'_, Hub> {
        self.hub.lock().unwrap()
    }

    /// Refuses to look at another guess for a while after five wrong ones.
    fn check_guesses(&self, key: &str) -> Result<(), Refused> {
        let mut failures = self.failures.lock().unwrap();
        failures.retain(|_, (_, last)| last.elapsed() < LOCKOUT);
        match failures.get(key) {
            Some((5.., _)) => Err("Too many wrong tries. Wait 30 seconds".into()),
            _ => Ok(()),
        }
    }

    fn wrong_guess(&self, key: String) {
        let mut failures = self.failures.lock().unwrap();
        let entry = failures.entry(key).or_insert((0, Instant::now()));
        *entry = (entry.0 + 1, Instant::now());
    }

    async fn hash(&self, password: String) -> Result<String, Refused> {
        if password.chars().count() < MIN_PASSWORD {
            return Err(format!("Passwords have at least {MIN_PASSWORD} characters").into());
        }
        let _permit = self.hashing.acquire().await;
        spawn_blocking(move || store::hash(&password))
            .await
            .map_err(|_| "Try again".into())
    }

    async fn verify(&self, key: String, password: String, hash: String) -> Result<(), Refused> {
        let _permit = self.hashing.acquire().await;
        self.check_guesses(&key)?;
        if spawn_blocking(move || store::matches(&password, &hash))
            .await
            .unwrap_or(false)
        {
            return Ok(());
        }
        self.wrong_guess(key);
        Err("Wrong name or password".into())
    }

    /// Checks the first message of a connection and returns whose it is.
    async fn enter(&self, msg: ClientMsg) -> Result<u32, Refused> {
        match msg {
            ClientMsg::Login { name, password } => {
                let found = self.hub().store.find_user(name.trim())?;
                let (user, hash) = found.ok_or("Wrong name or password")?;
                self.verify(user.name.to_lowercase(), password, hash)
                    .await?;
                if user.banned {
                    Err("You were banned from this server".into())
                } else {
                    Ok(user.id)
                }
            }
            ClientMsg::Register {
                name,
                password,
                invite,
            } => {
                // A line break cannot be in a name, so this never collides with one.
                let key = "\ninvite";
                self.check_guesses(key)?;
                if invite.trim() != self.invite {
                    self.wrong_guess(key.into());
                    return Err("Wrong invite code".into());
                }
                let name = clean_name(&name)?;
                let hash = self.hash(password).await?;
                self.hub().store.add_user(&name, &hash)
            }
            _ => Err("This app does not match the server's version".into()),
        }
    }

    async fn change_password(&self, id: u32, old: String, new: String) -> Result<(), Refused> {
        let (hash, name) = {
            let hub = self.hub();
            (hub.store.password(id)?, hub.store.user(id)?.name)
        };
        self.verify(name.to_lowercase(), old, hash)
            .await
            .map_err(|e| match &*e.0 {
                "Wrong name or password" => "The current password is wrong".into(),
                _ => e,
            })?;
        let hash = self.hash(new).await?;
        self.hub().store.set_password(id, &hash)
    }

    fn who(&self, headers: &HeaderMap) -> Result<u32, StatusCode> {
        let token = headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok()?.strip_prefix("Bearer "));
        token
            .and_then(|t| self.hub().who(t))
            .ok_or(StatusCode::UNAUTHORIZED)
    }
}

async fn upgrade(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    // Only browsers send Origin, and only a hostile web page would connect from one.
    if headers.contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |socket| serve(app, socket))
}

async fn serve(app: Arc<App>, mut socket: WebSocket) {
    let Ok(Some(Ok(Message::Text(first)))) = timeout(Duration::from_secs(10), socket.recv()).await
    else {
        return;
    };
    let entered = match serde_json::from_str(&first) {
        Ok(msg) => app.enter(msg).await,
        Err(_) => Err("This app does not match the server's version".into()),
    };
    let token = store::random_id();
    let joined = entered.and_then(|id| Ok((id, app.hub().join(id, token.clone())?)));
    let (id, mut rx) = match joined {
        Ok(joined) => joined,
        Err(Refused(text)) => {
            let _ = socket.send(encode(&ServerMsg::Error(text))).await;
            return;
        }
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
                Message::Text(text) => match serde_json::from_str(&text) {
                    Ok(ClientMsg::ChangePassword { old, new }) => {
                        let result = app.change_password(id, old, new).await;
                        app.hub().notice(
                            id,
                            &result.map_or_else(|e| e.0, |()| "Password changed".into()),
                        );
                    }
                    Ok(msg) => app.hub().handle(&token, msg),
                    Err(_) => {}
                },
                Message::Binary(data) => app.hub().media(&token, &data),
                _ => {}
            }
        }
    };
    tokio::select! { _ = write => {}, _ = read => {} }
    app.hub().leave(&token);
}

async fn upload(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    data: Bytes,
) -> Result<String, StatusCode> {
    let owner = app.who(&headers)?;
    let name = query.get("name").map_or("", |n| n.trim());
    let name: String = name.chars().filter(|c| !c.is_control()).take(120).collect();
    if name.is_empty() || data.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let id = store::random_id();
    let path = app.hub().store.path_of(&id);
    let size = data.len();
    let written = spawn_blocking(move || std::fs::write(path, data)).await;
    if !matches!(written, Ok(Ok(()))) {
        eprintln!("Cannot store an upload: {written:?}");
        return Err(StatusCode::INSUFFICIENT_STORAGE);
    }
    app.hub()
        .store
        .add_file(owner, &id, &name, size)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(id)
}

async fn download(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Vec<u8>, StatusCode> {
    let viewer = app.who(&headers)?;
    let path = app
        .hub()
        .store
        .file_for(viewer, &id)
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let data = spawn_blocking(move || std::fs::read(path)).await;
    data.ok().and_then(|d| d.ok()).ok_or(StatusCode::NOT_FOUND)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = env::var("DATA").unwrap_or("data".into());
    let store = Store::open(dir.as_ref())?;
    match &env::args().skip(1).collect::<Vec<_>>()[..] {
        [] => {}
        [command, name] if command == "reset-password" => {
            let (user, _) = store
                .find_user(name)
                .map_err(|e| e.0)?
                .ok_or("There is no account with that name")?;
            let password = store::random_id();
            store
                .set_password(user.id, &store::hash(&password))
                .map_err(|e| e.0)?;
            println!("New password for {}: {password}", user.name);
            return Ok(());
        }
        _ => return Err("usage: voicespeak-server [reset-password NAME]".into()),
    }

    let addr = env::var("ADDR").unwrap_or("127.0.0.1:3000".into());
    let invite = env::var("INVITE").unwrap_or_default().trim().to_string();
    if invite.is_empty() {
        eprintln!("INVITE is not set: anyone who can reach this server can create an account");
    }
    let app = Router::new()
        .route("/ws", get(upgrade))
        .route(
            "/files",
            post(upload).layer(DefaultBodyLimit::max(MAX_FILE)),
        )
        .route("/files/{id}", get(download))
        .with_state(Arc::new(App::new(store, invite)));
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("Voicespeak server on {addr}, data in {dir}");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn accounts() {
        let dir = env::temp_dir().join(format!("voicespeak-test-{}", store::random_id()));
        let app = App::new(Store::open(&dir).unwrap(), "code".into());
        let register = |name: &str, password: &str, invite: &str| ClientMsg::Register {
            name: name.into(),
            password: password.into(),
            invite: invite.into(),
        };
        let login = |password: &str| ClientMsg::Login {
            name: "ANN".into(),
            password: password.into(),
        };
        assert!(
            app.enter(register("ann", "long enough", "wrong"))
                .await
                .is_err()
        );
        assert!(app.enter(register("ann", "short", "code")).await.is_err());
        let ann = app
            .enter(register("ann", "long enough", "code"))
            .await
            .unwrap();
        assert!(
            app.enter(register("Ann", "long enough", "code"))
                .await
                .is_err()
        );
        assert_eq!(app.enter(login("long enough")).await.unwrap(), ann);

        assert!(
            app.change_password(ann, "not it".into(), "even longer".into())
                .await
                .is_err()
        );
        app.change_password(ann, "long enough".into(), "even longer".into())
            .await
            .unwrap();
        for _ in 0..4 {
            assert!(app.enter(login("long enough")).await.is_err());
        }
        assert!(
            app.enter(login("even longer")).await.is_err(),
            "locked after five wrong tries"
        );
        app.failures.lock().unwrap().clear();
        assert_eq!(app.enter(login("even longer")).await.unwrap(), ann);
        app.hub().store.set_banned(ann, true).unwrap();
        assert!(app.enter(login("even longer")).await.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
