//! Uploads, downloads and image previews. Each runs on its own thread and its own connection, so voice never waits.
use crate::net::{Event, Out, send};
use eframe::egui::{ColorImage, Context, TextureHandle};
use image::{ImageReader, Limits};
use std::{
    collections::HashMap,
    fs,
    io::Cursor,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use ureq::{
    Agent,
    tls::{RootCerts, TlsConfig},
};
use voicespeak::*;

/// Larger pictures are shrunk to this many pixels on each side before they are shown.
const PREVIEW: u32 = 1600;

#[derive(Clone)]
pub enum Preview {
    Loading,
    Ready(TextureHandle),
    Failed,
}

#[derive(Clone)]
pub struct Files {
    url: String,
    token: String,
    agent: Agent,
    out: Out,
    events: mpsc::Sender<Event>,
    ctx: Context,
    // shortcut: previews stay in memory until logout, drop old ones if picture-heavy rooms use too much.
    previews: Arc<Mutex<HashMap<String, Preview>>>,
}

pub fn is_image(name: &str) -> bool {
    let name = name.to_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp"]
        .iter()
        .any(|e| name.ends_with(e))
}

pub fn size(bytes: u64) -> String {
    if bytes < 1_000_000 {
        format!("{} KB", bytes.div_ceil(1000))
    } else {
        format!("{:.1} MB", bytes as f64 / 1e6)
    }
}

/// Waits for a file dialog. It has to be created on the UI thread, but must not be waited for there.
fn wait<T>(dialog: impl Future<Output = T>) -> Option<T> {
    let runtime = tokio::runtime::Builder::new_current_thread().build().ok()?;
    Some(runtime.block_on(dialog))
}

impl Files {
    /// `server` is the address of the WebSocket, whose path is `/ws`.
    pub fn new(
        server: &str,
        token: String,
        out: Out,
        events: mpsc::Sender<Event>,
        ctx: Context,
    ) -> Self {
        let url = format!(
            "http{}files",
            server.trim_start_matches("ws").trim_end_matches("ws")
        );
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let agent = Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(Duration::from_secs(300)))
            .build()
            .into();
        Self {
            url,
            token,
            agent,
            out,
            events,
            ctx,
            previews: Default::default(),
        }
    }

    fn report(&self, event: Event) {
        let _ = self.events.send(event);
        self.ctx.request_repaint();
    }

    /// Asks for a file. The answer arrives as `Event::Picked`.
    pub fn pick(&self) {
        let (files, dialog) = (self.clone(), rfd::AsyncFileDialog::new().pick_file());
        thread::spawn(move || {
            if let Some(Some(file)) = wait(dialog) {
                files.report(Event::Picked(file.path().into()));
            }
        });
    }

    /// Uploads the file, then sends the message it belongs to.
    pub fn send(&self, path: PathBuf, place: Place, text: String, reply: Option<u64>) {
        let files = self.clone();
        thread::spawn(move || match files.upload(&path) {
            Ok(id) => send(
                &files.out,
                &ClientMsg::Chat {
                    place,
                    text,
                    reply,
                    file: Some(id),
                },
            ),
            Err(e) => files.report(Event::Notice(format!("Upload failed: {e}"))),
        });
    }

    fn upload(&self, path: &PathBuf) -> Result<String, Box<dyn std::error::Error>> {
        if fs::metadata(path)?.len() > MAX_FILE as u64 {
            return Err(format!("files can have up to {} MB", MAX_FILE / 1024 / 1024).into());
        }
        let name = path.file_name().ok_or("not a file")?.to_string_lossy();
        let request = self
            .agent
            .post(&self.url)
            .query("name", name)
            .header("Authorization", format!("Bearer {}", self.token));
        Ok(request
            .send(&fs::read(path)?[..])?
            .body_mut()
            .read_to_string()?)
    }

    fn download(&self, id: &str) -> Result<Vec<u8>, ureq::Error> {
        let request = self
            .agent
            .get(format!("{}/{id}", self.url))
            .header("Authorization", format!("Bearer {}", self.token));
        request
            .call()?
            .body_mut()
            .with_config()
            .limit(MAX_FILE as u64 + 1)
            .read_to_vec()
    }

    pub fn save(&self, file: &FileInfo) {
        let (files, id) = (self.clone(), file.id.clone());
        // The sender chose the name, so keep it from pointing at another folder.
        let name = file.name.replace(['/', '\\', ':'], "_");
        let dialog = rfd::AsyncFileDialog::new().set_file_name(name).save_file();
        thread::spawn(move || {
            let Some(Some(target)) = wait(dialog) else {
                return;
            };
            let saved = files.download(&id).map_err(|e| e.to_string());
            let saved =
                saved.and_then(|data| fs::write(target.path(), data).map_err(|e| e.to_string()));
            files.report(Event::Notice(saved.map_or_else(
                |e| format!("Download failed: {e}"),
                |()| "File saved".into(),
            )));
        });
    }

    /// The picture, which starts loading the first time it is asked for.
    pub fn preview(&self, id: &str) -> Preview {
        let mut previews = self.previews.lock().unwrap();
        if let Some(preview) = previews.get(id) {
            return preview.clone();
        }
        previews.insert(id.into(), Preview::Loading);
        let (files, id) = (self.clone(), id.to_string());
        thread::spawn(move || {
            let image = files.download(&id).ok().and_then(|data| decode(&data));
            let preview = image.map_or(Preview::Failed, |i| {
                Preview::Ready(files.ctx.load_texture(&id, i, Default::default()))
            });
            files.previews.lock().unwrap().insert(id, preview);
            files.ctx.request_repaint();
        });
        Preview::Loading
    }
}

fn decode(data: &[u8]) -> Option<ColorImage> {
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    // A small file can claim an enormous picture.
    let mut limits = Limits::default();
    (
        limits.max_image_width,
        limits.max_image_height,
        limits.max_alloc,
    ) = (Some(12_000), Some(12_000), Some(256 << 20));
    reader.limits(limits);
    let mut image = reader.decode().ok()?;
    if image.width().max(image.height()) > PREVIEW {
        image = image.thumbnail(PREVIEW, PREVIEW);
    }
    let image = image.to_rgba8();
    Some(ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        &image,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_are_limited() {
        let png = |w, h| {
            let mut data = Cursor::new(vec![]);
            image::RgbaImage::new(w, h)
                .write_to(&mut data, image::ImageFormat::Png)
                .unwrap();
            data.into_inner()
        };
        assert_eq!(decode(&png(3200, 1600)).unwrap().size, [1600, 800]);
        assert!(decode(&png(12_001, 1)).is_none() && decode(b"not a picture").is_none());
    }
}
