//! Everything that survives a restart: a SQLite database, and uploaded files next to it.
use super::Refused;
use crate::*;
use argon2::{
    Argon2,
    password_hash::{
        PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
        rand_core::{OsRng, RngCore},
    },
};
use rusqlite::{Connection, OptionalExtension, Row, ToSql, params, types::Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Refused>;

pub struct Store {
    db: Connection,
    files: PathBuf,
}

pub struct User {
    pub id: u32,
    pub name: String,
    pub role: Role,
    pub banned: bool,
    pub gone: bool,
    pub avatar: Option<String>,
    pub status: String,
    pub presence: Presence,
    pub bio: String,
    pub color: u32,
    pub timed_out_until: u64,
    pub badges: Vec<u32>,
    pub bot: bool,
}

/// One stored message. `peer` is set for direct messages, `room` for the others.
pub struct Stored {
    pub id: u64,
    pub room: Option<u32>,
    pub author: u32,
    pub peer: Option<u32>,
}

impl Stored {
    /// The conversation as `viewer` sees it, or `None` if it is private to others.
    pub fn place(&self, viewer: u32) -> Option<Place> {
        match (self.room, self.peer) {
            (Some(room), _) => Some(Place::Room(room)),
            (None, Some(peer)) if viewer == self.author => Some(Place::Dm(peer)),
            (None, Some(peer)) if viewer == peer => Some(Place::Dm(self.author)),
            _ => None,
        }
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn random_id() -> String {
    let mut bytes = [0; 16];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Slow on purpose, so call it away from the async threads.
pub fn hash(password: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .expect("default parameters are valid")
        .to_string()
}

pub fn matches(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}

const ROLES: [Role; 3] = [Role::Member, Role::Moderator, Role::Owner];
const KINDS: [Kind; 3] = [Kind::Emoji, Kind::Sticker, Kind::Sound];
const PRESENCES: [Presence; 4] = [
    Presence::Online,
    Presence::Idle,
    Presence::DoNotDisturb,
    Presence::Invisible,
];

/// The columns that `user` reads.
const USER: &str = "id, name, role, banned, avatar, status, presence, bio, color, timeout,
    (SELECT group_concat(badge) FROM (SELECT badge FROM user_badges WHERE user = users.id ORDER BY badge)), gone, bot";

/// Numbers that SQLite keeps as text, with commas between them.
fn numbers(text: &str) -> Vec<u32> {
    text.split(',').filter_map(|n| n.parse().ok()).collect()
}

fn user(row: &Row) -> rusqlite::Result<User> {
    let role = ROLES[row.get::<_, usize>(2)?.min(ROLES.len() - 1)];
    Ok(User {
        id: row.get(0)?,
        name: row.get(1)?,
        role,
        banned: row.get(3)?,
        avatar: row.get(4)?,
        status: row.get(5)?,
        presence: PRESENCES[row.get::<_, usize>(6)?.min(PRESENCES.len() - 1)],
        bio: row.get(7)?,
        color: row.get(8)?,
        timed_out_until: row.get(9)?,
        badges: numbers(&row.get::<_, Option<String>>(10)?.unwrap_or_default()),
        gone: row.get(11)?,
        bot: row.get(12)?,
    })
}

const SCHEMA: &str = "
CREATE TABLE users(
    id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, key TEXT NOT NULL UNIQUE, password TEXT NOT NULL,
    role INTEGER NOT NULL, banned INTEGER NOT NULL DEFAULT 0);
CREATE TABLE rooms(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, voice INTEGER NOT NULL);
CREATE TABLE messages(
    id INTEGER PRIMARY KEY AUTOINCREMENT, room INTEGER REFERENCES rooms ON DELETE CASCADE,
    author INTEGER NOT NULL REFERENCES users, peer INTEGER REFERENCES users,
    text TEXT NOT NULL, time INTEGER NOT NULL, edited INTEGER NOT NULL DEFAULT 0, reply INTEGER);
CREATE INDEX by_room ON messages(room, id);
CREATE INDEX by_people ON messages(peer, author, id);
CREATE TABLE reactions(
    message INTEGER NOT NULL REFERENCES messages ON DELETE CASCADE, reaction INTEGER NOT NULL, user INTEGER NOT NULL,
    PRIMARY KEY(message, reaction, user)) WITHOUT ROWID;
CREATE TABLE files(
    id TEXT PRIMARY KEY, message INTEGER REFERENCES messages ON DELETE SET NULL, owner INTEGER NOT NULL,
    name TEXT NOT NULL, size INTEGER NOT NULL, time INTEGER NOT NULL);
CREATE INDEX by_message ON files(message);
-- time 0 makes the next sweep remove it.
CREATE TRIGGER file_orphaned AFTER UPDATE OF message ON files WHEN new.message IS NULL BEGIN
    UPDATE files SET time = 0 WHERE id = new.id;
END;
CREATE TABLE reads(
    user INTEGER NOT NULL, direct INTEGER NOT NULL, place INTEGER NOT NULL, last INTEGER NOT NULL,
    PRIMARY KEY(user, direct, place)) WITHOUT ROWID;
INSERT INTO rooms(name, voice) VALUES ('lobby', 0), ('games', 0), ('music', 0), ('lounge', 1), ('game night', 1), ('focus', 1);
PRAGMA user_version = 1;
";

const VERSION_2: &str = "
ALTER TABLE users ADD avatar TEXT;
CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE logins(token TEXT PRIMARY KEY, user INTEGER NOT NULL REFERENCES users, used INTEGER NOT NULL) WITHOUT ROWID;
PRAGMA user_version = 2;
";

const VERSION_3: &str = "
ALTER TABLE users ADD status TEXT NOT NULL DEFAULT '';
ALTER TABLE messages ADD pinned INTEGER NOT NULL DEFAULT 0;
PRAGMA user_version = 3;
";

const VERSION_4: &str = "
ALTER TABLE users ADD presence INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD bio TEXT NOT NULL DEFAULT '';
ALTER TABLE users ADD color INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD timeout INTEGER NOT NULL DEFAULT 0;
ALTER TABLE rooms ADD topic TEXT NOT NULL DEFAULT '';
ALTER TABLE rooms ADD category TEXT NOT NULL DEFAULT '';
ALTER TABLE rooms ADD slow INTEGER NOT NULL DEFAULT 0;
ALTER TABLE rooms ADD people INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD joined INTEGER NOT NULL DEFAULT 0;
CREATE TABLE badges(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, color INTEGER NOT NULL, can INTEGER NOT NULL);
CREATE TABLE user_badges(
    user INTEGER NOT NULL REFERENCES users, badge INTEGER NOT NULL REFERENCES badges ON DELETE CASCADE,
    PRIMARY KEY(user, badge)) WITHOUT ROWID;
PRAGMA user_version = 4;
";

// `roles` keeps the numbers of deleted ones, so that a private room never becomes public by itself.
const VERSION_5: &str = "
ALTER TABLE users ADD gone INTEGER NOT NULL DEFAULT 0;
ALTER TABLE rooms ADD roles TEXT NOT NULL DEFAULT '';
CREATE TABLE polls(
    message INTEGER PRIMARY KEY REFERENCES messages ON DELETE CASCADE,
    answers TEXT NOT NULL, several INTEGER NOT NULL, ends INTEGER NOT NULL);
CREATE TABLE votes(
    message INTEGER NOT NULL REFERENCES polls ON DELETE CASCADE, answer INTEGER NOT NULL, user INTEGER NOT NULL,
    PRIMARY KEY(message, answer, user)) WITHOUT ROWID;
PRAGMA user_version = 5;
";

// `starter` may name a message that is deleted. Numbers are never used again, so nothing can go wrong.
const VERSION_6: &str = "
ALTER TABLE users ADD bot INTEGER NOT NULL DEFAULT 0;
ALTER TABLE rooms ADD parent INTEGER REFERENCES rooms ON DELETE CASCADE;
ALTER TABLE rooms ADD starter INTEGER;
CREATE TABLE extras(id INTEGER PRIMARY KEY AUTOINCREMENT, kind INTEGER NOT NULL, name TEXT NOT NULL UNIQUE, file TEXT NOT NULL);
CREATE TABLE events(
    id INTEGER PRIMARY KEY AUTOINCREMENT, author INTEGER NOT NULL REFERENCES users, title TEXT NOT NULL, text TEXT NOT NULL,
    start INTEGER NOT NULL, room INTEGER REFERENCES rooms ON DELETE SET NULL);
CREATE TABLE going(
    event INTEGER NOT NULL REFERENCES events ON DELETE CASCADE, user INTEGER NOT NULL REFERENCES users,
    PRIMARY KEY(event, user)) WITHOUT ROWID;
CREATE TABLE friends(
    user INTEGER NOT NULL REFERENCES users, other INTEGER NOT NULL REFERENCES users,
    PRIMARY KEY(user, other)) WITHOUT ROWID;
CREATE TABLE deeds(time INTEGER NOT NULL, who INTEGER NOT NULL REFERENCES users, what TEXT NOT NULL);
PRAGMA user_version = 6;
";

#[cfg(test)]
pub fn create_version_3(dir: &Path) {
    let db = Connection::open(dir.join("voicespeak.db")).unwrap();
    db.execute_batch(&format!(
        "{SCHEMA} {VERSION_2} {VERSION_3}
        INSERT INTO users(name, key, password, role, status) VALUES ('Ann', 'ann', '', 2, 'busy');
        INSERT INTO messages(room, author, text, time) VALUES (1, 1, 'old', 5);
        INSERT INTO reactions VALUES (1, 0, 1);"
    ))
    .unwrap();
}

/// Tokens are random, so unlike passwords they need no slow hash.
fn digest(token: &str) -> String {
    format!("{:x}", Sha256::digest(token))
}

impl Store {
    pub fn open(dir: &Path) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let files = dir.join("files");
        fs::create_dir_all(&files)?;
        Self::new(Connection::open(dir.join("voicespeak.db"))?, files)
    }

    pub fn new(
        db: Connection,
        files: PathBuf,
    ) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        db.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;",
        )?;
        match db.query_row("PRAGMA user_version", [], |r| r.get(0))? {
            version @ 0..=6 => {
                let steps = [
                    SCHEMA, VERSION_2, VERSION_3, VERSION_4, VERSION_5, VERSION_6,
                ];
                let missing = steps[version..].concat();
                db.execute_batch(&format!("BEGIN; {missing} COMMIT;"))?;
            }
            newer => {
                return Err(
                    format!("the database is version {newer}, made by a newer server").into(),
                );
            }
        }
        Ok(Self { db, files })
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        let sql = "SELECT value FROM settings WHERE key = ?";
        Ok(self.db.query_row(sql, [key], |r| r.get(0)).optional()?)
    }

    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO settings VALUES (?, ?)",
            [key, value],
        )?;
        Ok(())
    }

    // Accounts

    /// Creates a token that logs this account in for as long as it is used now and then.
    pub fn add_login(&self, user: u32) -> Result<String> {
        const DAYS_90: u64 = 90 * 86_400_000;
        self.db.execute(
            "DELETE FROM logins WHERE used < ? AND user NOT IN (SELECT id FROM users WHERE bot)",
            [now().saturating_sub(DAYS_90)],
        )?;
        let token = random_id();
        self.db.execute(
            "INSERT INTO logins VALUES (?, ?, ?)",
            params![digest(&token), user, now()],
        )?;
        Ok(token)
    }

    pub fn use_login(&self, token: &str) -> Result<Option<u32>> {
        let sql = "UPDATE logins SET used = ? WHERE token = ? RETURNING user";
        let key = params![now(), digest(token)];
        Ok(self.db.query_row(sql, key, |r| r.get(0)).optional()?)
    }

    pub fn delete_login(&self, token: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM logins WHERE token = ?", [digest(token)])?;
        Ok(())
    }

    /// Refuses files of others, ones in a message, and large ones.
    fn check_picture(&self, user: u32, file: &str) -> Result<()> {
        let sql =
            "SELECT 1 FROM files WHERE id = ? AND owner = ? AND message IS NULL AND size <= ?";
        let key = params![file, user, MAX_AVATAR];
        match self.db.prepare(sql)?.exists(key)? {
            true => Ok(()),
            false => Err("That file cannot be used".into()),
        }
    }

    pub fn set_icon(&self, user: u32, file: Option<&str>) -> Result<()> {
        if let Some(file) = file {
            self.check_picture(user, file)?;
        }
        let sql =
            "UPDATE files SET time = 0 WHERE id = (SELECT value FROM settings WHERE key = 'icon')";
        self.db.execute(sql, [])?;
        self.set("icon", file.unwrap_or_default())?;
        self.sweep_files()
    }

    pub fn set_avatar(&self, user: u32, file: Option<&str>) -> Result<()> {
        if let Some(file) = file {
            self.check_picture(user, file)?;
        }
        // time 0 lets the next sweep remove the old one.
        self.db.execute(
            "UPDATE files SET time = 0 WHERE id = (SELECT avatar FROM users WHERE id = ?)",
            [user],
        )?;
        self.db.execute(
            "UPDATE users SET avatar = ? WHERE id = ?",
            params![file, user],
        )?;
        self.sweep_files()
    }

    pub fn set_status(&self, user: u32, status: &str) -> Result<()> {
        let sql = "UPDATE users SET status = ? WHERE id = ?";
        self.db.execute(sql, params![status, user])?;
        Ok(())
    }

    pub fn set_presence(&self, user: u32, presence: Presence) -> Result<()> {
        let sql = "UPDATE users SET presence = ? WHERE id = ?";
        self.db.execute(sql, params![presence as u32, user])?;
        Ok(())
    }

    pub fn set_profile(&self, user: u32, bio: &str, color: u32) -> Result<()> {
        let sql = "UPDATE users SET bio = ?, color = ? WHERE id = ?";
        self.db.execute(sql, params![bio, color, user])?;
        Ok(())
    }

    pub fn set_timeout(&self, user: u32, until: u64) -> Result<()> {
        let sql = "UPDATE users SET timeout = ? WHERE id = ?";
        self.db.execute(sql, params![until, user])?;
        Ok(())
    }

    pub fn users(&self) -> Result<Vec<User>> {
        let mut query = self
            .db
            .prepare_cached(&format!("SELECT {USER} FROM users ORDER BY key"))?;
        Ok(query
            .query_map([], user)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn user(&self, id: u32) -> Result<User> {
        let found = self
            .db
            .query_row(
                &format!("SELECT {USER} FROM users WHERE id = ?"),
                [id],
                user,
            )
            .optional()?;
        found.ok_or("That account does not exist".into())
    }

    /// The account and its password hash.
    pub fn find_user(&self, name: &str) -> Result<Option<(User, String)>> {
        let sql = format!("SELECT {USER}, password FROM users WHERE key = ?");
        Ok(self
            .db
            .query_row(&sql, [name.to_lowercase()], |r| Ok((user(r)?, r.get(13)?)))
            .optional()?)
    }

    pub fn add_user(&mut self, name: &str, hash: &str) -> Result<u32> {
        if self.find_user(name)?.is_some() {
            return Err("That name is taken".into());
        }
        let tx = self.db.transaction()?;
        let first: bool =
            tx.query_row("SELECT NOT EXISTS (SELECT 1 FROM users)", [], |r| r.get(0))?;
        let role = if first { Role::Owner } else { Role::Member };
        tx.execute(
            "INSERT INTO users(name, key, password, role) VALUES (?, ?, ?, ?)",
            params![name, name.to_lowercase(), hash, role as u32],
        )?;
        let id = tx.last_insert_rowid() as u32;
        // What was written before someone joined does not count as unread.
        tx.execute("INSERT INTO reads SELECT ?, 0, room, MAX(id) FROM messages WHERE room IS NOT NULL GROUP BY room", [id])?;
        tx.commit()?;
        Ok(id)
    }

    /// Nothing matches the password, so only the token that this returns logs it in.
    pub fn add_bot(&mut self, name: &str) -> Result<(u32, String)> {
        let id = self.add_user(name, "none")?;
        let sql = "UPDATE users SET bot = 1 WHERE id = ?";
        self.db.execute(sql, [id])?;
        Ok((id, self.add_login(id)?))
    }

    /// Returns the new token. The old one stops working.
    pub fn reset_bot(&self, id: u32) -> Result<String> {
        self.db.execute("DELETE FROM logins WHERE user = ?", [id])?;
        self.add_login(id)
    }

    pub fn rename_user(&self, id: u32, name: &str) -> Result<()> {
        if self.find_user(name)?.is_some_and(|(u, _)| u.id != id) {
            return Err("That name is taken".into());
        }
        self.db.execute(
            "UPDATE users SET name = ?, key = ? WHERE id = ?",
            params![name, name.to_lowercase(), id],
        )?;
        Ok(())
    }

    pub fn set_password(&self, id: u32, hash: &str) -> Result<()> {
        self.db.execute(
            "UPDATE users SET password = ? WHERE id = ?",
            params![hash, id],
        )?;
        // Whoever knew the old password may be logged in with it.
        self.db.execute("DELETE FROM logins WHERE user = ?", [id])?;
        Ok(())
    }

    pub fn password(&self, id: u32) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT password FROM users WHERE id = ?", [id], |r| {
                r.get(0)
            })?)
    }

    pub fn set_role(&self, id: u32, role: Role) -> Result<()> {
        self.db.execute(
            "UPDATE users SET role = ? WHERE id = ?",
            params![role as u32, id],
        )?;
        Ok(())
    }

    /// The owner becomes a moderator.
    pub fn set_owner(&self, old: u32, new: u32) -> Result<()> {
        let sql =
            "UPDATE users SET role = CASE id WHEN ?1 THEN ?2 ELSE ?3 END WHERE id IN (?1, ?4)";
        let roles = [new, Role::Owner as u32, Role::Moderator as u32, old];
        self.db.execute(sql, roles)?;
        Ok(())
    }

    /// Whoever leaves loses their roles, and the apps that are logged in.
    pub fn set_gone(&self, id: u32, gone: bool) -> Result<()> {
        if gone {
            self.db.execute("DELETE FROM logins WHERE user = ?", [id])?;
            let sql = "DELETE FROM user_badges WHERE user = ?";
            self.db.execute(sql, [id])?;
            self.set_role(id, Role::Member)?;
        }
        let sql = "UPDATE users SET gone = ? WHERE id = ?";
        self.db.execute(sql, params![gone, id])?;
        Ok(())
    }

    pub fn set_banned(&self, id: u32, banned: bool) -> Result<()> {
        self.db.execute(
            "UPDATE users SET banned = ? WHERE id = ?",
            params![banned, id],
        )?;
        Ok(())
    }

    // Roles made by the owner

    pub fn badges(&self) -> Result<Vec<Badge>> {
        let sql = "SELECT id, name, color, can FROM badges ORDER BY id";
        let badge = |r: &Row| {
            Ok(Badge {
                id: r.get(0)?,
                name: r.get(1)?,
                color: r.get(2)?,
                can: r.get(3)?,
            })
        };
        Ok(self
            .db
            .prepare_cached(sql)?
            .query_map([], badge)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Changes a role, or adds one if its id is 0.
    pub fn save_badge(&self, b: &Badge) -> Result<()> {
        let sql = "INSERT INTO badges VALUES (NULLIF(?, 0), ?, ?, ?)
            ON CONFLICT DO UPDATE SET name = excluded.name, color = excluded.color, can = excluded.can";
        self.db
            .execute(sql, params![b.id, b.name, b.color, b.can])?;
        Ok(())
    }

    pub fn delete_badge(&self, id: u32) -> Result<()> {
        self.db.execute("DELETE FROM badges WHERE id = ?", [id])?;
        Ok(())
    }

    pub fn give_badge(&self, user: u32, badge: u32, on: bool) -> Result<()> {
        let sql = match on {
            true => "INSERT OR IGNORE INTO user_badges VALUES (?, ?)",
            false => "DELETE FROM user_badges WHERE user = ? AND badge = ?",
        };
        self.db.execute(sql, [user, badge])?;
        Ok(())
    }

    // Rooms

    pub fn rooms(&self) -> Result<Vec<Room>> {
        let mut query = self.db.prepare_cached(
            "SELECT r.id, r.name, r.voice, r.topic, COALESCE(p.category, r.category), r.slow, r.people,
                COALESCE(p.roles, r.roles), r.parent, r.starter
            FROM rooms r LEFT JOIN rooms p ON p.id = r.parent ORDER BY r.id",
        )?;
        let room = |r: &Row| {
            Ok(Room {
                id: r.get(0)?,
                name: r.get(1)?,
                voice: r.get(2)?,
                topic: r.get(3)?,
                category: r.get(4)?,
                slow: r.get(5)?,
                limit: r.get(6)?,
                roles: numbers(&r.get::<_, String>(7)?),
                parent: r.get(8)?,
                starter: r.get(9)?,
            })
        };
        Ok(query
            .query_map([], room)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_room(&self, name: &str, voice: bool, category: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO rooms(name, voice, category) VALUES (?, ?, ?)",
            params![name, voice, category],
        )?;
        Ok(())
    }

    pub fn add_thread(&self, name: &str, parent: u32, starter: u64) -> Result<u32> {
        let sql =
            "INSERT INTO rooms(name, voice, parent, starter) VALUES (?, 0, ?, ?) RETURNING id";
        let key = params![name, parent, starter];
        Ok(self.db.query_row(sql, key, |r| r.get(0))?)
    }

    pub fn edit_room(&self, r: &Room) -> Result<()> {
        let roles: Vec<_> = r.roles.iter().map(u32::to_string).collect();
        let sql = "UPDATE rooms SET name = ?, topic = ?, category = ?, slow = ?, people = ?, roles = ? WHERE id = ?";
        let (roles, limit) = (roles.join(","), r.limit);
        self.db.execute(
            sql,
            params![r.name, r.topic, r.category, r.slow, limit, roles, r.id],
        )?;
        Ok(())
    }

    /// When this account last wrote in the room.
    pub fn last_message(&self, room: u32, author: u32) -> Result<u64> {
        let sql =
            "SELECT time FROM messages WHERE room = ? AND author = ? ORDER BY id DESC LIMIT 1";
        let time = self.db.query_row(sql, [room, author], |r| r.get(0));
        Ok(time.optional()?.unwrap_or(0))
    }

    pub fn rename_room(&self, id: u32, name: &str) -> Result<()> {
        self.db
            .execute("UPDATE rooms SET name = ? WHERE id = ?", params![name, id])?;
        Ok(())
    }

    pub fn delete_room(&self, id: u32) -> Result<()> {
        self.db.execute("DELETE FROM rooms WHERE id = ?", [id])?;
        self.db
            .execute("DELETE FROM reads WHERE direct = 0 AND place = ?", [id])?;
        self.sweep_files()
    }

    // Messages

    pub fn message(&self, id: u64) -> Result<Stored> {
        let sql = "SELECT id, room, author, peer FROM messages WHERE id = ?";
        let row = |r: &Row| {
            Ok(Stored {
                id: r.get(0)?,
                room: r.get(1)?,
                author: r.get(2)?,
                peer: r.get(3)?,
            })
        };
        self.db
            .query_row(sql, [id], row)
            .optional()?
            .ok_or("That message is gone".into())
    }

    pub fn add_message(
        &mut self,
        author: u32,
        place: Place,
        text: &str,
        reply: Option<u64>,
        file: Option<&str>,
        poll: Option<&Poll>,
    ) -> Result<Stored> {
        // Quoting copies text, so only quote from the same conversation.
        if let Some(reply) = reply
            && self.message(reply)?.place(author) != Some(place)
        {
            return Err("That message is gone".into());
        }
        let (room, peer) = match place {
            Place::Room(room) => (Some(room), None),
            Place::Dm(peer) => (None, Some(peer)),
        };
        let tx = self.db.transaction()?;
        let sql =
            "INSERT INTO messages(room, author, peer, text, time, reply) VALUES (?, ?, ?, ?, ?, ?)";
        tx.execute(sql, params![room, author, peer, text, now(), reply])?;
        let id = tx.last_insert_rowid() as u64;
        if let Some(file) = file {
            let sql = "UPDATE files SET message = ? WHERE id = ? AND owner = ? AND message IS NULL";
            if tx.execute(sql, params![id, file, author])? == 0 {
                return Err("That upload is gone, try again".into());
            }
        }
        if let Some(poll) = poll {
            let answers: Vec<_> = poll.answers.iter().map(|(text, _)| text).collect();
            let answers = serde_json::to_string(&answers).expect("plain data serializes");
            let sql = "INSERT INTO polls(message, answers, several, ends) VALUES (?, ?, ?, ?)";
            tx.execute(sql, params![id, answers, poll.several, poll.ends])?;
        }
        tx.commit()?;
        Ok(Stored {
            id,
            room,
            author,
            peer,
        })
    }

    /// Votes, or takes the vote back. Unless there can be several, it replaces another one.
    pub fn vote(&self, id: u64, answer: usize, user: u32, several: bool) -> Result<()> {
        let key = params![id, answer, user];
        let sql = "DELETE FROM votes WHERE message = ? AND answer = ? AND user = ?";
        if self.db.execute(sql, key)? > 0 {
            return Ok(());
        }
        if !several {
            let sql = "DELETE FROM votes WHERE message = ? AND user = ?";
            self.db.execute(sql, params![id, user])?;
        }
        let sql = "INSERT INTO votes(message, answer, user) VALUES (?, ?, ?)";
        self.db.execute(sql, key)?;
        Ok(())
    }

    /// Says in the first text room for everyone that somebody is new.
    pub fn add_joined(&self, user: u32) -> Result<Option<u64>> {
        let sql = "INSERT INTO messages(room, author, text, time, joined)
            SELECT id, ?, 'joined the server', ?, 1 FROM rooms WHERE NOT voice AND roles = '' AND parent IS NULL ORDER BY id LIMIT 1 RETURNING id";
        let id = self
            .db
            .query_row(sql, params![user, now()], |r| r.get(0))
            .optional()?;
        Ok(id)
    }

    pub fn edit_message(&self, id: u64, text: &str) -> Result<()> {
        let sql = "UPDATE messages SET text = ?, edited = 1 WHERE id = ? AND NOT joined
            AND id NOT IN (SELECT message FROM polls)";
        match self.db.execute(sql, params![text, id])? {
            0 => Err("That message cannot be edited".into()),
            _ => Ok(()),
        }
    }

    pub fn delete_message(&self, id: u64) -> Result<()> {
        self.db.execute("DELETE FROM messages WHERE id = ?", [id])?;
        self.sweep_files()
    }

    pub fn pin(&self, id: u64) -> Result<()> {
        let sql = "UPDATE messages SET pinned = NOT pinned WHERE id = ?";
        self.db.execute(sql, [id])?;
        Ok(())
    }

    /// `reaction` is a position in `REACTIONS` or another emoji. SQLite keeps either in the same column.
    pub fn react(&self, id: u64, reaction: impl ToSql, user: u32) -> Result<()> {
        let key = params![id, reaction, user];
        if self.db.execute(
            "DELETE FROM reactions WHERE message = ? AND reaction = ? AND user = ?",
            key,
        )? == 0
        {
            self.db.execute(
                "INSERT INTO reactions(message, reaction, user) VALUES (?, ?, ?)",
                key,
            )?;
        }
        Ok(())
    }

    /// The newest messages before `before` that contain `search`, or the pinned ones of them, oldest first.
    pub fn history(
        &self,
        viewer: u32,
        place: Place,
        before: Option<u64>,
        search: &str,
        pinned: bool,
    ) -> Result<Vec<Chat>> {
        let (condition, other) = match place {
            Place::Room(room) => ("m.room = ?1 AND ?2 = ?2", room),
            Place::Dm(peer) => (
                "((m.peer = ?1 AND m.author = ?2) OR (m.peer = ?2 AND m.author = ?1))",
                peer,
            ),
        };
        // SQLite's lower() knows only ASCII, so searching for other letters is case-sensitive.
        let filter = "AND m.id < ?3 AND (?4 = '' OR instr(lower(m.text), lower(?4)) > 0) AND m.pinned >= ?6 ORDER BY m.id DESC LIMIT ?5";
        let before = before.map_or(i64::MAX, |b| b as i64);
        let mut chats = self.chats(
            viewer,
            &format!("{condition} {filter}"),
            params![other, viewer, before, search, PAGE, pinned],
        )?;
        chats.reverse();
        Ok(chats)
    }

    pub fn chat(&self, viewer: u32, id: u64) -> Result<Chat> {
        self.chats(viewer, "m.id = ?1", params![id])?
            .pop()
            .ok_or("That message is gone".into())
    }

    fn chats(
        &self,
        viewer: u32,
        condition: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<Chat>> {
        let mut query = self.db.prepare_cached(&format!(
            "SELECT m.id, m.room, m.author, m.peer, m.text, m.time, m.edited, m.reply, o.author, substr(o.text, 1, 100),
                f.id, f.name, f.size, m.pinned, m.joined, p.answers, p.several, p.ends
            FROM messages m LEFT JOIN messages o ON o.id = m.reply LEFT JOIN files f ON f.message = m.id
            LEFT JOIN polls p ON p.message = m.id
            WHERE {condition}"
        ))?;
        let mut reactions = self
            .db
            .prepare_cached("SELECT reaction, user FROM reactions WHERE message = ?")?;
        let mut votes = self
            .db
            .prepare_cached("SELECT answer, user FROM votes WHERE message = ?")?;
        let mut rows = query.query(params)?;
        let mut chats = vec![];
        while let Some(r) = rows.next()? {
            let row = Stored {
                id: r.get(0)?,
                room: r.get(1)?,
                author: r.get(2)?,
                peer: r.get(3)?,
            };
            let Some(place) = row.place(viewer) else {
                continue;
            };
            let original = r
                .get::<_, Option<u32>>(8)?
                .map(|author| Ok::<_, rusqlite::Error>((author, r.get(9)?)))
                .transpose()?;
            let file = r.get::<_, Option<String>>(10)?;
            let mut chat = Chat {
                id: row.id,
                place,
                author: row.author,
                text: r.get(4)?,
                time: r.get(5)?,
                edited: r.get(6)?,
                pinned: r.get(13)?,
                reply: r.get::<_, Option<u64>>(7)?.map(|id| Reply {
                    id: Some(id),
                    original,
                }),
                file: file
                    .map(|id| {
                        Ok::<_, rusqlite::Error>(FileInfo {
                            id,
                            name: r.get(11)?,
                            size: r.get(12)?,
                        })
                    })
                    .transpose()?,
                reactions: Default::default(),
                others: vec![],
                joined: r.get(14)?,
                poll: None,
            };
            if let Some(answers) = r.get::<_, Option<String>>(15)? {
                let answers: Vec<String> = serde_json::from_str(&answers).unwrap_or_default();
                let mut answers: Vec<_> = answers.into_iter().map(|a| (a, vec![])).collect();
                let mut found = votes.query([row.id])?;
                while let Some(r) = found.next()? {
                    if let Some((_, all)) = answers.get_mut(r.get::<_, usize>(0)?) {
                        all.push(r.get(1)?);
                    }
                }
                chat.poll = Some(Poll {
                    answers,
                    several: r.get(16)?,
                    ends: r.get(17)?,
                });
            }
            let mut found = reactions.query([row.id])?;
            while let Some(r) = found.next()? {
                let who = r.get(1)?;
                match r.get(0)? {
                    Value::Integer(i) => {
                        if let Some(all) = chat.reactions.get_mut(i as usize) {
                            all.push(who);
                        }
                    }
                    // The key of the table keeps the same emoji together.
                    Value::Text(emoji) => match chat.others.last_mut() {
                        Some((last, all)) if *last == emoji => all.push(who),
                        _ => chat.others.push((emoji, vec![who])),
                    },
                    _ => {}
                }
            }
            chats.push(chat);
        }
        Ok(chats)
    }

    /// People this account has direct messages with.
    pub fn dms(&self, me: u32) -> Result<Vec<u32>> {
        let sql = "SELECT author FROM messages WHERE peer = ?1 UNION SELECT peer FROM messages WHERE author = ?1 AND peer IS NOT NULL";
        let mut query = self.db.prepare_cached(sql)?;
        Ok(query
            .query_map([me], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_read(&self, me: u32, place: Place, id: u64) -> Result<()> {
        let (direct, place) = match place {
            Place::Room(room) => (false, room),
            Place::Dm(peer) => (true, peer),
        };
        // Never past the newest message, or later ones would count as read.
        let sql = "INSERT INTO reads SELECT ?1, ?2, ?3, MIN(?4, COALESCE(MAX(id), 0)) FROM messages WHERE true
            ON CONFLICT DO UPDATE SET last = MAX(last, excluded.last)";
        self.db.execute(sql, params![me, direct, place, id])?;
        Ok(())
    }

    pub fn unread(&self, me: u32) -> Result<Vec<(Place, u32)>> {
        let mut query = self.db.prepare_cached(
            "SELECT m.room, m.author, COUNT(*) FROM messages m
            LEFT JOIN reads r ON r.user = ?1 AND r.direct = (m.room IS NULL) AND r.place = COALESCE(m.room, m.author)
            WHERE (m.room IS NOT NULL OR m.peer = ?1) AND m.author != ?1 AND m.id > COALESCE(r.last, 0)
            GROUP BY m.room, CASE WHEN m.room IS NULL THEN m.author END",
        )?;
        let row = |r: &Row| {
            let place = r
                .get::<_, Option<u32>>(0)?
                .map_or(Place::Dm(r.get(1)?), Place::Room);
            Ok((place, r.get(2)?))
        };
        Ok(query
            .query_map([me], row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// How many unread messages in each room mention this account.
    // shortcut: "@ann" also counts "@anna", look at whole words if names like that are common.
    // The name as it is written comes along because SQLite lowers only ASCII.
    pub fn mentions(&self, me: u32) -> Result<Vec<(u32, u32)>> {
        let mut query = self.db.prepare_cached(
            "SELECT m.room, COUNT(*) FROM messages m
            LEFT JOIN reads r ON r.user = ?1 AND NOT r.direct AND r.place = m.room
            WHERE m.room IS NOT NULL AND m.author != ?1 AND m.id > COALESCE(r.last, 0) AND (
                instr(lower(m.text), '@' || (SELECT key FROM users WHERE id = ?1)) > 0
                OR instr(m.text, '@' || (SELECT name FROM users WHERE id = ?1)) > 0
                OR instr(m.text, '@everyone') > 0 OR instr(m.text, '@here') > 0
                OR EXISTS (SELECT 1 FROM user_badges u JOIN badges b ON b.id = u.badge
                    WHERE u.user = ?1 AND instr(lower(m.text), '@' || lower(b.name)) > 0))
            GROUP BY m.room",
        )?;
        Ok(query
            .query_map([me], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    // Emoji, stickers and sounds

    pub fn extras(&self) -> Result<Vec<Extra>> {
        let sql = "SELECT id, kind, name, file FROM extras ORDER BY name";
        let extra = |r: &Row| {
            Ok(Extra {
                id: r.get(0)?,
                kind: KINDS[r.get::<_, usize>(1)?.min(KINDS.len() - 1)],
                name: r.get(2)?,
                file: r.get(3)?,
            })
        };
        Ok(self
            .db
            .prepare_cached(sql)?
            .query_map([], extra)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_extra(&self, owner: u32, kind: Kind, name: &str, file: &str) -> Result<()> {
        self.check_picture(owner, file)?;
        let sql = "INSERT OR IGNORE INTO extras(kind, name, file) VALUES (?, ?, ?)";
        match self.db.execute(sql, params![kind as u32, name, file])? {
            0 => Err("That name is taken".into()),
            _ => Ok(()),
        }
    }

    pub fn delete_extra(&self, id: u32) -> Result<()> {
        let sql = "UPDATE files SET time = 0 WHERE id = (SELECT file FROM extras WHERE id = ?)";
        self.db.execute(sql, [id])?;
        self.db.execute("DELETE FROM extras WHERE id = ?", [id])?;
        self.sweep_files()
    }

    // Events

    /// Those that are over are left out.
    pub fn events(&self) -> Result<Vec<Event>> {
        // Nobody says when they end.
        const LASTS: u64 = 6 * 3_600_000;
        let mut query = self.db.prepare_cached(
            "SELECT id, author, title, text, start, room,
                (SELECT group_concat(user) FROM going WHERE event = events.id)
            FROM events WHERE start > ? ORDER BY start",
        )?;
        let event = |r: &Row| {
            Ok(Event {
                id: r.get(0)?,
                author: r.get(1)?,
                title: r.get(2)?,
                text: r.get(3)?,
                start: r.get(4)?,
                room: r.get(5)?,
                going: numbers(&r.get::<_, Option<String>>(6)?.unwrap_or_default()),
            })
        };
        Ok(query
            .query_map([now().saturating_sub(LASTS)], event)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Changes an event, or adds one if its id is 0. The author stays.
    pub fn save_event(&self, e: &Event) -> Result<()> {
        let sql = "INSERT INTO events VALUES (NULLIF(?, 0), ?, ?, ?, ?, ?)
            ON CONFLICT DO UPDATE SET title = excluded.title, text = excluded.text, start = excluded.start, room = excluded.room";
        let key = params![e.id, e.author, e.title, e.text, e.start, e.room];
        self.db.execute(sql, key)?;
        Ok(())
    }

    pub fn delete_event(&self, id: u32) -> Result<()> {
        self.db.execute("DELETE FROM events WHERE id = ?", [id])?;
        Ok(())
    }

    pub fn set_going(&self, event: u32, user: u32, on: bool) -> Result<()> {
        let sql = match on {
            true => "INSERT OR IGNORE INTO going VALUES (?, ?)",
            false => "DELETE FROM going WHERE event = ? AND user = ?",
        };
        self.db.execute(sql, [event, user])?;
        Ok(())
    }

    // Friends

    /// Whom this account asked, and who asked it.
    pub fn friends(&self, me: u32) -> Result<[Vec<u32>; 2]> {
        let find = |sql: &str| -> Result<Vec<u32>> {
            let mut query = self.db.prepare_cached(sql)?;
            let found = query.query_map([me], |r| r.get(0))?;
            Ok(found.collect::<rusqlite::Result<_>>()?)
        };
        Ok([
            find("SELECT other FROM friends WHERE user = ?")?,
            find("SELECT user FROM friends WHERE other = ?")?,
        ])
    }

    /// Ending it does so for both.
    pub fn set_friend(&self, me: u32, other: u32, on: bool) -> Result<()> {
        let sql = match on {
            true => "INSERT OR IGNORE INTO friends VALUES (?1, ?2)",
            false => {
                "DELETE FROM friends WHERE (user = ?1 AND other = ?2) OR (user = ?2 AND other = ?1)"
            }
        };
        self.db.execute(sql, [me, other])?;
        Ok(())
    }

    // Audit log

    pub fn add_deed(&self, who: u32, what: &str) -> Result<()> {
        const DAYS_90: u64 = 90 * 86_400_000;
        let old = now().saturating_sub(DAYS_90);
        self.db.execute("DELETE FROM deeds WHERE time < ?", [old])?;
        let sql = "INSERT INTO deeds VALUES (?, ?, ?)";
        self.db.execute(sql, params![now(), who, what])?;
        Ok(())
    }

    /// The newest ones first.
    pub fn deeds(&self) -> Result<Vec<Deed>> {
        let sql = "SELECT time, who, what FROM deeds ORDER BY rowid DESC LIMIT 200";
        let deed = |r: &Row| {
            Ok(Deed {
                time: r.get(0)?,
                who: r.get(1)?,
                what: r.get(2)?,
            })
        };
        Ok(self
            .db
            .prepare_cached(sql)?
            .query_map([], deed)?
            .collect::<rusqlite::Result<_>>()?)
    }

    // Files

    /// Registers a file that `path_of` already holds.
    pub fn add_file(&self, owner: u32, id: &str, name: &str, size: usize) -> Result<()> {
        self.sweep_files()?;
        let sql = "INSERT INTO files(id, owner, name, size, time) VALUES (?, ?, ?, ?, ?)";
        self.db
            .execute(sql, params![id, owner, name, size, now()])?;
        Ok(())
    }

    pub fn path_of(&self, id: &str) -> PathBuf {
        self.files.join(id)
    }

    /// The message that the file belongs to, or `None` for the pictures of people and what is the server's own.
    pub fn message_of(&self, id: &str) -> Result<Option<u64>> {
        let public = "SELECT 1 FROM users WHERE avatar = ?1
            UNION SELECT 1 FROM settings WHERE key = 'icon' AND value = ?1
            UNION SELECT 1 FROM extras WHERE file = ?1";
        if self.db.prepare_cached(public)?.exists([id])? {
            return Ok(None);
        }
        let message = self
            .db
            .query_row("SELECT message FROM files WHERE id = ?", [id], |r| {
                r.get::<_, Option<u64>>(0)
            })
            .optional()?;
        Ok(Some(message.flatten().ok_or("That file is gone")?))
    }

    /// Deletes files whose message is gone, or that were uploaded over an hour ago and never sent.
    fn sweep_files(&self) -> Result<()> {
        let old = now().saturating_sub(3_600_000);
        let mut query = self.db.prepare_cached(
            "SELECT id FROM files WHERE message IS NULL AND time < ?
            AND id NOT IN (SELECT avatar FROM users WHERE avatar IS NOT NULL)
            AND id NOT IN (SELECT value FROM settings WHERE key = 'icon')
            AND id NOT IN (SELECT file FROM extras)",
        )?;
        let ids = query
            .query_map([old], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in ids {
            let _ = fs::remove_file(self.path_of(&id));
            self.db.execute("DELETE FROM files WHERE id = ?", [id])?;
        }
        Ok(())
    }
}
