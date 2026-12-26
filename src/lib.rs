//! Wire format shared by the app and the server.
use serde::{Deserialize, Serialize};

/// Media travels as binary frames: `[kind][payload]` to the server, `[kind][sender id, u32 LE][payload]` from it.
pub const VOICE: u8 = 0;
pub const VIDEO: u8 = 1;
/// A video frame that decodes without earlier ones.
pub const VIDEO_KEY: u8 = 2;

pub const MAX_TEXT: usize = 2000;
pub const MAX_NAME: usize = 32;
/// What people can react with. Messages refer to these by position.
pub const REACTIONS: [&str; 6] = ["👍", "❤", "😂", "🎉", "😮", "👀"];
pub const MAX_MESSAGE: usize = 2 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub enum ClientMsg {
    Join { name: String, password: String },
    Rename { name: String },
    Chat { room: usize, text: String, reply: Option<u64> },
    Edit { id: u64, text: String },
    Delete { id: u64 },
    /// Adds the reaction, or takes it back.
    React { id: u64, reaction: usize },
    Typing { room: usize },
    Voice { room: Option<usize> },
    Share { on: bool },
    Mic { muted: bool, deaf: bool },
}

#[derive(Serialize, Deserialize)]
pub enum ServerMsg {
    Welcome { id: u32, rooms: Vec<String>, voice_rooms: Vec<String>, history: Vec<Chat> },
    People(Vec<Person>),
    Chat(Chat),
    /// An edit or a reaction: replaces the message with the same id.
    Update(Chat),
    Deleted(u64),
    Typing { id: u32, room: usize },
    Error(String),
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Chat {
    pub id: u64,
    pub room: usize,
    /// The connection that sent it. Reconnecting gives a new id.
    pub author: u32,
    pub name: String,
    pub text: String,
    /// Milliseconds since the Unix epoch.
    pub time: u64,
    pub edited: bool,
    pub reply: Option<u64>,
    /// Who reacted, in the order of `REACTIONS`.
    pub reactions: [Vec<u32>; REACTIONS.len()],
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Person {
    pub id: u32,
    pub name: String,
    pub voice: Option<usize>,
    pub sharing: bool,
    pub muted: bool,
    pub deaf: bool,
}
