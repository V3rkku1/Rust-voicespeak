use crate::{audio::Mixer, link, peer, screen};
use eframe::egui::{ColorImage, Context};
use futures_util::{SinkExt, StreamExt, future::select_ok};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, mpsc},
    thread,
    time::Duration,
};
use tokio::{sync::mpsc as tokio_mpsc, time::timeout};
use tokio_tungstenite::{
    Connector, connect_async_tls_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use voicespeak::*;

// Few of these exist at a time, so their size does not matter.
#[allow(clippy::large_enum_variant)]
pub enum Event {
    Msg(ServerMsg),
    ShareFailed {
        camera: bool,
        text: String,
    },
    /// What FFmpeg calls the connected cameras, and what people do.
    Cameras(Vec<(String, String)>),
    /// What GIPHY has for these words.
    Gifs(String, Result<Vec<crate::files::Gif>, String>),
    Notice(String),
    /// The user chose this file to send.
    Picked(std::path::PathBuf),
    Closed(String),
}

pub type Out = tokio_mpsc::Sender<Message>;
pub type Frames = Arc<Mutex<HashMap<u32, ColorImage>>>;

/// Where the camera of somebody is among the screens, which go by the number of the person.
pub fn camera_of(id: u32) -> u32 {
    id | 1 << 31
}

/// Dropping it, together with every clone of `out`, closes the connection.
pub struct Net {
    pub out: Out,
    /// Separate, so that voice and chat overtake waiting screens.
    pub video: Out,
    /// The address that answered.
    pub url: Arc<OnceLock<String>>,
    pub events: mpsc::Receiver<Event>,
    pub events_tx: mpsc::Sender<Event>,
    pub mixer: Arc<Mixer>,
    /// Newest decoded screen of each sharer, taken by the UI.
    pub frames: Frames,
}

impl Net {
    pub fn connect(address: String, enter: &ClientMsg, ctx: Context) -> Self {
        let (out, out_rx) = tokio_mpsc::channel(256);
        let (video, video_rx) = tokio_mpsc::channel(8);
        let (events_tx, events) = mpsc::channel();
        let net = Net {
            out,
            video,
            url: Default::default(),
            events,
            events_tx,
            mixer: Default::default(),
            frames: Default::default(),
        };
        net.send(enter);
        let url = net.url.clone();
        let (tx, mixer, frames) = (net.events_tx.clone(), net.mixer.clone(), net.frames.clone());
        thread::spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())
                .and_then(|rt| {
                    rt.block_on(run(
                        address,
                        &url,
                        [out_rx, video_rx],
                        &tx,
                        mixer,
                        frames,
                        &ctx,
                    ))
                });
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
    address: String,
    url: &OnceLock<String>,
    [mut out, mut video_out]: [tokio_mpsc::Receiver<Message>; 2],
    events: &mpsc::Sender<Event>,
    mixer: Arc<Mixer>,
    frames: Frames,
    ctx: &Context,
) -> Result<(), String> {
    let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE * 2));
    let tls = link::tls(&address).map(Arc::new);
    // All at once, because most of several addresses are expected to fail.
    let attempts = link::urls(&address).into_iter().map(|base| {
        let connector = tls.clone().map(Connector::Rustls);
        let attempt = async move {
            let base = match base.strip_prefix(link::PEER) {
                Some(id) => {
                    // An open port is better if there is one, so it gets a head start.
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let address = peer::forward(id).await;
                    address.map_err(|e| format!("Cannot reach the server: {e}"))?
                }
                None => base,
            };
            // Nagle's algorithm would hold back small voice packets.
            connect_async_tls_with_config(format!("{base}/ws"), Some(config), true, connector)
                .await
                .map(|(ws, _)| (ws, base))
                .map_err(|e| format!("Cannot reach the server: {e}"))
        };
        Box::pin(async move {
            let silent = |_| Err("The server did not answer. Is it running?".to_string());
            timeout(Duration::from_secs(15), attempt)
                .await
                .unwrap_or_else(silent)
        })
    });
    let ((ws, base), _) = select_ok(attempts).await?;
    let _ = url.set(base);
    let (mut sink, mut stream) = ws.split();
    let video = screen::decoder(frames, ctx.clone());

    let write = async {
        loop {
            let msg = tokio::select! {
                biased;
                msg = out.recv() => msg,
                Some(msg) = video_out.recv() => Some(msg),
            };
            let Some(msg) = msg else { break };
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
                            let voices = here.clone().map(|p| (p.id, false));
                            let sounds = here.clone().filter(|p| p.sharing).map(|p| (p.id, true));
                            mixer.keep(&voices.chain(sounds).collect::<Vec<_>>());
                            let screens = here.clone().filter(|p| p.sharing).map(|p| p.id);
                            let cameras = here.filter(|p| p.camera).map(|p| camera_of(p.id));
                            video.keep(screens.chain(cameras).collect());
                        }
                        _ => {}
                    }
                    let _ = events.send(Event::Msg(msg));
                    ctx.request_repaint();
                }
                Message::Binary(data) if data.len() >= 5 => {
                    let id = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
                    match data[0] {
                        VOICE | SOUND => mixer.push((id, data[0] == SOUND), &data[5..]),
                        kind @ (CAMERA | CAMERA_KEY) => {
                            video.push(camera_of(id), kind == CAMERA_KEY, data[5..].to_vec());
                        }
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
