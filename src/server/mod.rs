// Skipped: UDP transport, separate media server, email, backups. One WebSocket per person carries chat, voice and
// screens; files use plain HTTP next to it. All data is in one folder, so copying it is the backup.
mod hub;
mod store;

use crate::*;
use axum::{
    Json, Router,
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
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use store::{Store, User};
use tokio::{
    sync::Semaphore,
    task::spawn_blocking,
    time::{interval, timeout},
};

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
    hub: Mutex<Hub>,
    /// Hashing a password takes 20 MB and a CPU core for a moment, so only a few run at once.
    hashing: Semaphore,
    failures: Mutex<HashMap<String, (u32, Instant)>>,
}

const LOCKOUT: Duration = Duration::from_secs(30);
const WRONG: &str = "Wrong name or password";

fn may_enter(user: &User) -> Result<(), Refused> {
    if user.banned {
        return Err("You were banned from this server".into());
    }
    if user.gone {
        return Err("You are not on this server any more. Join again with an invite link".into());
    }
    Ok(())
}

impl App {
    fn new(store: Store, invite: Option<String>) -> Result<Self, Refused> {
        Ok(Self {
            hub: Mutex::new(Hub::new(store, invite)?),
            hashing: Semaphore::new(2),
            failures: Default::default(),
        })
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
        Err(WRONG.into())
    }

    /// Checks the first message of a connection. Returns whose it is, and a token for coming back.
    async fn enter(&self, msg: ClientMsg) -> Result<(u32, Option<String>), Refused> {
        let id = match msg {
            ClientMsg::Resume { token } => {
                let hub = self.hub();
                let id = hub.store.use_login(&token)?;
                let id = id.ok_or("Log in again with your password")?;
                may_enter(&hub.store.user(id)?)?;
                return Ok((id, None));
            }
            ClientMsg::Login { name, password } => {
                let found = self.hub().store.find_user(name.trim())?;
                let (user, hash) = found.ok_or(WRONG)?;
                self.verify(user.name.to_lowercase(), password, hash)
                    .await?;
                may_enter(&user)?;
                user.id
            }
            ClientMsg::Register {
                name,
                password,
                invite,
            } => {
                // A line break cannot be in a name, so this never collides with one.
                let key = "\ninvite";
                self.check_guesses(key)?;
                if invite.trim() != self.hub().server.invite {
                    self.wrong_guess(key.into());
                    return Err("Wrong invite code".into());
                }
                let name = clean_name(&name)?;
                let found = self.hub().store.find_user(&name)?;
                if let Some((user, hash)) = found {
                    // Somebody who left, or who has the account on another computer.
                    self.verify(user.name.to_lowercase(), password, hash)
                        .await
                        .map_err(|e| match &*e.0 {
                            WRONG => "That name is taken".into(),
                            _ => e,
                        })?;
                    if user.gone && !user.banned {
                        let mut hub = self.hub();
                        hub.store.set_gone(user.id, false)?;
                        hub.greet(user.id)?;
                    }
                    may_enter(&self.hub().store.user(user.id)?)?;
                    user.id
                } else {
                    let hash = self.hash(password).await?;
                    let mut hub = self.hub();
                    let id = hub.store.add_user(&name, &hash)?;
                    hub.greet(id)?;
                    id
                }
            }
            _ => return Err("This app does not match the server's version".into()),
        };
        Ok((id, Some(self.hub().store.add_login(id)?)))
    }

    async fn change_password(&self, id: u32, old: String, new: String) -> Result<(), Refused> {
        let (hash, name) = {
            let hub = self.hub();
            (hub.store.password(id)?, hub.store.user(id)?.name)
        };
        self.verify(name.to_lowercase(), old, hash)
            .await
            .map_err(|e| match &*e.0 {
                WRONG => "The current password is wrong".into(),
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
    let joined =
        entered.and_then(|(id, login)| Ok((id, app.hub().join(id, token.clone(), login)?)));
    let (id, [mut rx, mut video]) = match joined {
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
                biased;
                _ = ping.tick() => Some(Message::Ping(Bytes::new())),
                msg = rx.recv() => msg,
                Some(msg) = video.recv() => Some(msg),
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
        .file_for(viewer, &id)
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let data = spawn_blocking(move || std::fs::read(path)).await;
    data.ok().and_then(|d| d.ok()).ok_or(StatusCode::NOT_FOUND)
}

/// Lets a bot write with one request: `POST /hook/{room}/{token}` with `{"content": "…"}`, as to a webhook of Discord.
async fn hook(
    State(app): State<Arc<App>>,
    Path((room, token)): Path<(u32, String)>,
    Json(body): Json<HashMap<String, serde_json::Value>>,
) -> Result<StatusCode, (StatusCode, String)> {
    let text = body.get("content").and_then(|c| c.as_str()).unwrap_or("");
    let posted = app.hub().post(&token, room, text);
    posted
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.0))
}

/// A server that is ready to be served on any number of listeners.
pub struct Opened {
    pub router: Router,
    pub invite: String,
    /// Nobody has an account yet.
    pub empty: bool,
}

/// Without `invite` the code is chosen at random once, and kept.
pub fn open(
    dir: &std::path::Path,
    invite: Option<String>,
) -> Result<Opened, Box<dyn std::error::Error>> {
    let invite = invite
        .map(|i| i.trim().to_string())
        .filter(|i| !i.is_empty());
    let app = App::new(Store::open(dir)?, invite).map_err(|e| e.0)?;
    let (invite, empty) = {
        let hub = app.hub();
        let users = hub.store.users().map_err(|e| e.0)?;
        (hub.server.invite.clone(), users.is_empty())
    };
    let router = Router::new()
        .route("/ws", get(upgrade))
        .route(
            "/files",
            post(upload).layer(DefaultBodyLimit::max(MAX_FILE)),
        )
        .route("/files/{id}", get(download))
        .route("/hook/{room}/{token}", post(hook))
        .with_state(Arc::new(app));
    Ok(Opened {
        router,
        invite,
        empty,
    })
}

/// Gives the account a random password and returns it.
pub fn reset_password(
    dir: &std::path::Path,
    name: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let store = Store::open(dir)?;
    let (user, _) = store
        .find_user(name)
        .map_err(|e| e.0)?
        .ok_or("There is no account with that name")?;
    let password = store::random_id();
    store
        .set_password(user.id, &store::hash(&password))
        .map_err(|e| e.0)?;
    Ok(password)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn accounts() {
        let dir = std::env::temp_dir().join(format!("voicespeak-test-{}", store::random_id()));
        let app = App::new(Store::open(&dir).unwrap(), Some("code".into())).unwrap();
        let register = |name: &str, password: &str, invite: &str| ClientMsg::Register {
            name: name.into(),
            password: password.into(),
            invite: invite.into(),
        };
        let pass = |password: &str| ClientMsg::Login {
            name: "ANN".into(),
            password: password.into(),
        };
        assert!(
            app.enter(register("ann", "long enough", "wrong"))
                .await
                .is_err()
        );
        assert!(app.enter(register("ann", "short", "code")).await.is_err());
        let (ann, login) = app
            .enter(register("ann", "long enough", "code"))
            .await
            .unwrap();
        let resume = |token: &Option<String>| ClientMsg::Resume {
            token: token.clone().unwrap(),
        };
        assert_eq!(app.enter(resume(&login)).await.unwrap().0, ann);
        let again = |password| app.enter(register("Ann", password, "code"));
        assert!(again("something else").await.is_err(), "the name is taken");
        assert_eq!(again("long enough").await.unwrap().0, ann, "the same one");
        let (bob, login) = app
            .enter(register("bob", "long enough", "code"))
            .await
            .unwrap();
        app.hub().store.set_gone(bob, true).unwrap();
        assert!(app.enter(resume(&login)).await.is_err());
        let back = |invite| app.enter(register("bob", "long enough", invite));
        assert!(back("wrong").await.is_err());
        assert_eq!(back("code").await.unwrap().0, bob);
        app.hub().store.set_gone(bob, true).unwrap();
        app.hub().store.set_banned(bob, true).unwrap();
        assert!(
            back("code").await.is_err(),
            "the invite does not lift a ban"
        );
        app.failures.lock().unwrap().clear();
        assert_eq!(app.enter(pass("long enough")).await.unwrap().0, ann);

        assert!(
            app.change_password(ann, "not it".into(), "even longer".into())
                .await
                .is_err()
        );
        app.change_password(ann, "long enough".into(), "even longer".into())
            .await
            .unwrap();
        assert!(
            app.enter(resume(&login)).await.is_err(),
            "a new password logs everyone out"
        );
        for _ in 0..4 {
            assert!(app.enter(pass("long enough")).await.is_err());
        }
        assert!(
            app.enter(pass("even longer")).await.is_err(),
            "locked after five wrong tries"
        );
        app.failures.lock().unwrap().clear();
        assert_eq!(app.enter(pass("even longer")).await.unwrap().0, ann);
        let (_, login) = app.enter(pass("even longer")).await.unwrap();
        app.hub().store.set_banned(ann, true).unwrap();
        assert!(app.enter(pass("even longer")).await.is_err());
        assert!(app.enter(resume(&login)).await.is_err());
        app.hub().store.set_banned(ann, false).unwrap();
        app.hub().store.delete_login(&login.unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Everything that servers up to 0.5.1 wrote has to survive the update.
    #[test]
    fn old_databases_are_updated() {
        let dir = std::env::temp_dir().join(format!("voicespeak-test-{}", store::random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        store::create_version_3(&dir);
        let store = Store::open(&dir).unwrap();
        let ann = store.user(1).unwrap();
        assert_eq!((&*ann.name, &*ann.status), ("Ann", "busy"));
        assert!(ann.presence == Presence::Online && ann.badges.is_empty());
        let chat = store.chat(1, 1).unwrap();
        assert!(chat.text == "old" && chat.reactions[0] == [1] && !chat.joined);
        assert_eq!(store.rooms().unwrap().len(), 6);
        drop(store);
        assert!(Store::open(&dir).is_ok(), "the update runs once");
        let _ = std::fs::remove_dir_all(dir);
    }
}
