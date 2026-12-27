//! Wire format shared by the app and the server.
use serde::{Deserialize, Serialize};

#[cfg(feature = "server")]
pub mod server;

/// Media travels as binary frames: `[kind][payload]` to the server, `[kind][sender id, u32 LE][payload]` from it.
pub const VOICE: u8 = 0;
pub const VIDEO: u8 = 1;
/// A video frame that decodes without earlier ones.
pub const VIDEO_KEY: u8 = 2;
/// What plays on the computer whose screen is shared.
pub const SOUND: u8 = 3;

pub const MAX_TEXT: usize = 2000;
pub const MAX_NAME: usize = 32;
pub const MAX_STATUS: usize = 60;
pub const MIN_PASSWORD: usize = 8;
pub const MAX_FILE: usize = 10 * 1024 * 1024;
/// What people can react with. Messages refer to these by position.
pub const REACTIONS: [&str; 6] = ["👍", "❤", "😂", "🎉", "😮", "👀"];
/// Fits a key frame of a 4K screen.
pub const MAX_MESSAGE: usize = 4 * 1024 * 1024;
pub const MAX_AVATAR: usize = 512 * 1024;
/// Messages sent at once when a conversation is opened, searched or scrolled back.
pub const PAGE: usize = 50;

/// Where a message is written. `Dm` names the other person, so each side sees a different id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Place {
    Room(u32),
    Dm(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Role {
    Member,
    /// Manages rooms, deletes messages in them and bans members.
    Moderator,
    /// The first account. Also chooses the moderators.
    Owner,
}

#[derive(Serialize, Deserialize)]
pub enum ClientMsg {
    Login {
        name: String,
        password: String,
    },
    Register {
        name: String,
        password: String,
        invite: String,
    },
    /// Logs in with the `login` token of an earlier `Welcome`.
    Resume {
        token: String,
    },
    /// Makes that token useless.
    LogOut {
        token: String,
    },
    Rename {
        name: String,
    },
    ChangePassword {
        old: String,
        new: String,
    },
    /// Uses an uploaded picture, or none.
    SetAvatar {
        file: Option<String>,
    },
    /// A few words shown under the name, or nothing.
    SetStatus {
        text: String,
    },
    RenameServer {
        name: String,
    },
    /// Replaces the invite code, so that the old one stops working.
    NewInvite,
    /// `file` is the id that uploading it returned.
    Chat {
        place: Place,
        text: String,
        reply: Option<u64>,
        file: Option<String>,
    },
    Edit {
        id: u64,
        text: String,
    },
    Delete {
        id: u64,
    },
    /// Pins the message to its conversation, or takes it off.
    Pin {
        id: u64,
    },
    /// Adds the reaction, or takes it back.
    React {
        id: u64,
        reaction: usize,
    },
    Typing {
        place: Place,
    },
    Read {
        place: Place,
        id: u64,
    },
    /// Asks for messages older than `before` that contain `search`, or only for pinned ones among them.
    History {
        place: Place,
        before: Option<u64>,
        search: String,
        #[serde(default)]
        pinned: bool,
    },
    CreateRoom {
        name: String,
        voice: bool,
    },
    RenameRoom {
        id: u32,
        name: String,
    },
    DeleteRoom {
        id: u32,
    },
    SetRole {
        id: u32,
        role: Role,
    },
    Ban {
        id: u32,
        banned: bool,
    },
    Voice {
        room: Option<u32>,
    },
    Share {
        on: bool,
    },
    Mic {
        muted: bool,
        deaf: bool,
    },
}

#[derive(Serialize, Deserialize)]
pub enum ServerMsg {
    /// `token` authorizes file transfers. `login` is there after a login with a password, and lets the app come back
    /// without one. `dms` are the people this account has written with.
    Welcome {
        id: u32,
        token: String,
        login: Option<String>,
        server: Server,
        rooms: Vec<Room>,
        dms: Vec<u32>,
        unread: Vec<(Place, u32)>,
    },
    Server(Server),
    Rooms(Vec<Room>),
    /// Every account, online or not.
    People(Vec<Person>),
    Chat(Chat),
    /// An edit or a reaction: replaces the message with the same id.
    Update(Chat),
    Deleted(u64),
    Typing {
        id: u32,
        place: Place,
    },
    /// Oldest first. Answers `ClientMsg::History` and repeats what was asked.
    History {
        place: Place,
        before: Option<u64>,
        search: String,
        #[serde(default)]
        pinned: bool,
        chats: Vec<Chat>,
    },
    /// Something was refused, or worked, and the user should know.
    Notice(String),
    /// The connection ends after this.
    Error(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Server {
    pub name: String,
    /// Lets people create an account.
    pub invite: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Room {
    pub id: u32,
    pub name: String,
    pub voice: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Chat {
    pub id: u64,
    pub place: Place,
    pub author: u32,
    pub text: String,
    /// Milliseconds since the Unix epoch.
    pub time: u64,
    pub edited: bool,
    #[serde(default)]
    pub pinned: bool,
    pub reply: Option<Reply>,
    pub file: Option<FileInfo>,
    /// Who reacted, in the order of `REACTIONS`.
    pub reactions: [Vec<u32>; REACTIONS.len()],
}

/// The start of the message being answered, or `None` if it was deleted.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reply {
    pub original: Option<(u32, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileInfo {
    pub id: String,
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Person {
    pub id: u32,
    pub name: String,
    pub role: Role,
    /// File id of the profile picture.
    pub avatar: Option<String>,
    #[serde(default)]
    pub status: String,
    pub online: bool,
    pub banned: bool,
    pub voice: Option<u32>,
    pub sharing: bool,
    pub muted: bool,
    pub deaf: bool,
}
