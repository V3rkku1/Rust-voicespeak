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
pub const MAX_BIO: usize = 190;
pub const MAX_TOPIC: usize = 200;
/// Seconds that slow mode can keep somebody waiting.
pub const MAX_SLOW: u32 = 6 * 3600;
/// People that a full voice channel can be limited to.
pub const MAX_LIMIT: u32 = 99;
/// Different answers of a poll, how long each can be, and how many hours people can vote.
pub const MAX_ANSWERS: usize = 10;
pub const MAX_ANSWER: usize = 55;
pub const MAX_POLL: u32 = 32 * 24;
/// Four weeks.
pub const MAX_TIMEOUT: u32 = 28 * 24 * 60;
pub const MIN_PASSWORD: usize = 8;
pub const MAX_FILE: usize = 10 * 1024 * 1024;
/// Reactions that versions up to 0.5.1 know. Messages refer to these by position, and to others by their text.
pub const REACTIONS: [&str; 6] = ["👍", "❤", "😂", "🎉", "😮", "👀"];
/// Fits a key frame of a 4K screen.
pub const MAX_MESSAGE: usize = 4 * 1024 * 1024;
pub const MAX_AVATAR: usize = 512 * 1024;
/// Messages sent at once when a conversation is opened, searched or scrolled back.
pub const PAGE: usize = 50;

/// What a role can allow, as bits.
pub const MANAGE_ROOMS: u32 = 1;
pub const MANAGE_MESSAGES: u32 = 2;
pub const MODERATE_PEOPLE: u32 = 4;
pub const MANAGE_INVITE: u32 = 8;
pub const PERMISSIONS: [(u32, &str, &str); 4] = [
    (
        MANAGE_ROOMS,
        "Manage Channels",
        "Create, edit and delete channels",
    ),
    (
        MANAGE_MESSAGES,
        "Manage Messages",
        "Pin and delete messages of others, and ignore slow mode",
    ),
    (
        MODERATE_PEOPLE,
        "Moderate Members",
        "Time out, kick, ban and disconnect people who have no permissions",
    ),
    (
        MANAGE_INVITE,
        "Manage Invite",
        "Replace the invite link, so that the old one stops working",
    ),
];

/// The position in `REACTIONS`, with or without the mark that asks for the colored version.
pub fn known_reaction(emoji: &str) -> Option<usize> {
    let plain = emoji.trim_end_matches('\u{fe0f}');
    REACTIONS.iter().position(|r| *r == plain)
}

/// Where a message is written. `Dm` names the other person, so each side sees a different id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Place {
    Room(u32),
    Dm(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Role {
    Member,
    /// Has every permission.
    Moderator,
    /// The first account. Also chooses the moderators and makes other roles.
    Owner,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Presence {
    #[default]
    Online,
    Idle,
    DoNotDisturb,
    /// Others see this account as offline.
    Invisible,
}

/// A role made by the owner. The first one with a color also colors the names of its people.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Badge {
    /// 0 asks the server for a new one.
    pub id: u32,
    pub name: String,
    /// 0xRRGGBB, or 0 for none.
    pub color: u32,
    /// Bits like `MANAGE_ROOMS`.
    pub can: u32,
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
    SetPresence(Presence),
    /// `color` is behind the picture in the profile.
    SetProfile {
        bio: String,
        color: u32,
    },
    RenameServer {
        name: String,
    },
    /// Uses an uploaded picture for the server, or none.
    SetIcon {
        file: Option<String>,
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
    /// A message that people answer by voting. `several` lets everybody choose more than one answer.
    Poll {
        place: Place,
        question: String,
        answers: Vec<String>,
        several: bool,
        hours: u32,
    },
    /// Votes for the answer at this position, or takes the vote back.
    Vote {
        id: u64,
        answer: usize,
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
    /// The same with any emoji.
    ReactWith {
        id: u64,
        emoji: String,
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
        #[serde(default)]
        category: String,
    },
    /// Changes everything but the kind of room.
    EditRoom(Room),
    RenameRoom {
        id: u32,
        name: String,
    },
    DeleteRoom {
        id: u32,
    },
    /// Making somebody else the owner makes the owner a moderator.
    SetRole {
        id: u32,
        role: Role,
    },
    SaveBadge(Badge),
    DeleteBadge {
        id: u32,
    },
    GiveBadge {
        id: u32,
        badge: u32,
        on: bool,
    },
    Ban {
        id: u32,
        banned: bool,
    },
    /// Takes somebody off the server until they join again with the invite.
    Kick {
        id: u32,
    },
    /// The same for the one who sends it.
    Leave,
    /// Keeps somebody from writing, reacting and talking. 0 ends it.
    TimeOut {
        id: u32,
        minutes: u32,
    },
    /// Takes somebody out of their voice room.
    Disconnect {
        id: u32,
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
        /// How many of the unread ones in each room mention this account.
        #[serde(default)]
        mentions: Vec<(u32, u32)>,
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
    /// From the highest to the lowest.
    #[serde(default)]
    pub badges: Vec<Badge>,
    /// File id of the server's picture.
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Room {
    pub id: u32,
    pub name: String,
    pub voice: bool,
    pub topic: String,
    /// Empty for the standard one of its kind.
    pub category: String,
    /// Seconds between two messages of one person.
    pub slow: u32,
    /// How many people fit in, or 0 for any number.
    pub limit: u32,
    /// Ids of the badges that let people see it. Empty is for everyone, and moderators see every room.
    pub roles: Vec<u32>,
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
    /// Who reacted with other emoji.
    #[serde(default)]
    pub others: Vec<(String, Vec<u32>)>,
    /// Written by the server because the author joined.
    #[serde(default)]
    pub joined: bool,
    /// The question is the text.
    #[serde(default)]
    pub poll: Option<Poll>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Poll {
    /// Each with those who voted for it.
    pub answers: Vec<(String, Vec<u32>)>,
    pub several: bool,
    /// Milliseconds since the Unix epoch.
    pub ends: u64,
}

/// The start of the message being answered, or `None` if it was deleted.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reply {
    #[serde(default)]
    pub id: Option<u64>,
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
    /// Left or was kicked. Still sent, because their messages stay.
    #[serde(default)]
    pub gone: bool,
    pub voice: Option<u32>,
    pub sharing: bool,
    pub muted: bool,
    pub deaf: bool,
    #[serde(default)]
    pub presence: Presence,
    #[serde(default)]
    pub bio: String,
    #[serde(default)]
    pub color: u32,
    /// Ids of their badges, from the highest to the lowest.
    #[serde(default)]
    pub badges: Vec<u32>,
    /// What those allow together. Moderators and the owner may do more, see `may`.
    #[serde(default)]
    pub can: u32,
    /// Milliseconds since the Unix epoch, or 0.
    #[serde(default)]
    pub timed_out_until: u64,
}

impl Person {
    pub fn may(&self, permission: u32) -> bool {
        self.role >= Role::Moderator || self.can & permission != 0
    }

    /// People can only moderate others of a lower rank.
    pub fn rank(&self) -> (Role, bool) {
        (self.role, self.can != 0)
    }
}
