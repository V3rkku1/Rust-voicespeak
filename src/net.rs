use crate::{audio::Mixer, screen};
use eframe::egui::{ColorImage, Context};
use futures_util::{SinkExt, StreamExt};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use tokio::{sync::mpsc as tokio_mpsc, time::timeout};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use voicespeak::*;

// Few of these exist at a time, so their size does not matter.
#[allow(clippy::large_enum_variant)]
pub enum Event {
    Msg(ServerMsg),
    ShareFailed(String),
    Notice(String),
    /// The user chose this file to send.
    Picked(std::path::PathBuf),
    Closed(String),
}

pub type Out = tokio_mpsc::Sender<Message>;
pub type Frames = Arc<Mutex<HashMap<u32, ColorImage>>>;

/// Dropping it, together with every clone of `out`, closes the connection.
pub struct Net {
    pub out: Out,
    pub events: mpsc::Receiver<Event>,
    pub events_tx: mpsc::Sender<Event>,
    pub mixer: Arc<Mixer>,
    /// Newest decoded screen of each sharer, taken by the UI.
    pub frames: Frames,
}

impl Net {
    pub fn connect(url: String, enter: &ClientMsg, ctx: Context) -> Self {
        let (out, out_rx) = tokio_mpsc::channel(256);
        let (events_tx, events) = mpsc::channel();
        let net = Net {
            out,
            events,
            events_tx,
            mixer: Default::default(),
            frames: Default::default(),
        };
        net.send(enter);
        let (tx, mixer, frames) = (net.events_tx.clone(), net.mixer.clone(), net.frames.clone());
        thread::spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())
                .and_then(|rt| rt.block_on(run(url, out_rx, &tx, mixer, frames, &ctx)));
            let _ = tx.send(Event::Closed(result.err().unwrap_or("Disconnected".into())));
            ctx.request_repaint();
        });
        net
    }

    pub fn send(&self, msg: &ClientMsg) {
        send(&self.out, msg);
    }
}

pub fn send(out: &Out, msg: &ClientMsg) {
    let text = serde_json::to_string(msg).expect("plain data serializes");
    let _ = out.try_send(Message::text(text));
}

async fn run(
    url: String,
    mut out: tokio_mpsc::Receiver<Message>,
    events: &mpsc::Sender<Event>,
    mixer: Arc<Mixer>,
    frames: Frames,
    ctx: &Context,
) -> Result<(), String> {
    let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE * 2));
    // Nagle's algorithm would hold back small voice packets.
    let connecting = connect_async_with_config(url, Some(config), true);
    let (ws, _) = timeout(Duration::from_secs(10), connecting)
        .await
        .map_err(|_| "Server did not answer".to_string())?
        .map_err(|e| e.to_string())?;
    let (mut sink, mut stream) = ws.split();
    let video = screen::decoder(frames, ctx.clone());

    let write = async {
        while let Some(msg) = out.recv().await {
            if sink.send(msg).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    };
    let read = async {
        let mut me = 0;
        // The server pings every 30 s.
        while let Ok(Some(Ok(msg))) = timeout(Duration::from_secs(75), stream.next()).await {
            match msg {
                Message::Text(text) => {
                    let Ok(msg) = serde_json::from_str(&text) else {
                        continue;
                    };
                    match &msg {
                        ServerMsg::Welcome { id, .. } => me = *id,
                        ServerMsg::People(people) => {
                            let room = people.iter().find(|p| p.id == me).and_then(|p| p.voice);
                            let here = people
                                .iter()
                                .filter(|p| room.is_some() && p.voice == room && p.id != me);
                            mixer.keep(&here.clone().map(|p| p.id).collect::<Vec<_>>());
                            video.keep(here.filter(|p| p.sharing).map(|p| p.id).collect());
                        }
                        _ => {}
                    }
                    let _ = events.send(Event::Msg(msg));
                    ctx.request_repaint();
                }
                Message::Binary(data) if data.len() > 5 => {
                    let id = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
                    match data[0] {
                        VOICE => mixer.push(id, &data[5..]),
                        kind => video.push(id, kind == VIDEO_KEY, data[5..].to_vec()),
                    }
                }
                _ => {}
            }
        }
    };
    tokio::select! { _ = write => {}, _ = read => {} }
    Ok(())
}
