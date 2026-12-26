//! Wire format shared by the app and the server.
use serde::{Deserialize, Serialize};

/// Media travels as binary frames: `[kind][payload]` to the server, `[kind][sender id, u32 LE][payload]` from it.
pub const VOICE: u8 = 0;
pub const VIDEO: u8 = 1;
/// A video frame that decodes without earlier ones.
pub const VIDEO_KEY: u8 = 2;

pub const MAX_TEXT: usize = 2000;
pub const MAX_NAME: usize = 32;
pub const MAX_MESSAGE: usize = 2 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub enum ClientMsg {
    Join { name: String, password: String },
    Chat { room: usize, text: String },
    Voice { room: Option<usize> },
    Share { on: bool },
}

#[derive(Serialize, Deserialize)]
pub enum ServerMsg {
    Welcome { id: u32, rooms: Vec<String>, history: Vec<Chat> },
    People(Vec<Person>),
    Chat(Chat),
    Error(String),
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Chat {
    pub room: usize,
    pub name: String,
    pub text: String,
    /// Milliseconds since the Unix epoch.
    pub time: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Person {
    pub id: u32,
    pub name: String,
    pub voice: Option<usize>,
    pub sharing: bool,
}
