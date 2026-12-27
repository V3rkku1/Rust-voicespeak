//! Uploads, downloads and image previews. Each runs on its own thread and its own connection, so voice never waits.
use crate::{
    link,
    net::{Event, Out, send},
};
use eframe::egui::{ColorImage, Context, TextureHandle};
use image::{DynamicImage, ImageFormat, ImageReader, Limits, RgbaImage, imageops::FilterType};
use reqwest::blocking::{Client, RequestBuilder};
use std::{
    collections::HashMap,
    fs,
    io::{Cursor, Read},
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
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
    client: Client,
    out: Out,
    events: mpsc::Sender<Event>,
    ctx: Context,
    // shortcut: previews stay in memory until logout, drop old ones if picture-heavy rooms use too much.
    previews: Arc<Mutex<HashMap<String, Preview>>>,
}

const IMAGES: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

pub fn is_image(name: &str) -> bool {
    let name = name.to_lowercase();
    IMAGES
        .iter()
        .any(|e| name.strip_suffix(e).is_some_and(|n| n.ends_with('.')))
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

/// Reads an answer, but not one without end.
pub fn read_all(answer: impl Read) -> std::io::Result<Vec<u8>> {
    let mut data = vec![];
    answer.take(MAX_FILE as u64).read_to_end(&mut data)?;
    Ok(data)
}

/// Asks for a picture, and passes on what `avatar` makes of it.
pub fn choose_picture(done: impl FnOnce(Result<Vec<u8>, String>) + Send + 'static) {
    let dialog = rfd::AsyncFileDialog::new().add_filter("Pictures", &IMAGES);
    let dialog = dialog.pick_file();
    thread::spawn(move || {
        if let Some(Some(file)) = wait(dialog) {
            let data = fs::read(file.path()).map_err(|e| e.to_string());
            done(data.and_then(|d| avatar(&d).ok_or("This is not a picture".into())));
        }
    });
}

/// Where pictures from the clipboard wait until they are sent.
fn pasted() -> PathBuf {
    std::env::temp_dir().join("voicespeak-pasted")
}

impl Files {
    /// `url` is the one of the server's `address` that answered.
    pub fn new(
        address: &str,
        url: &str,
        token: String,
        out: Out,
        events: mpsc::Sender<Event>,
        ctx: Context,
    ) -> Self {
        let url = format!("http{}/files", url.trim_start_matches("ws"));
        // The WebSocket connects directly too.
        let mut client = Client::builder()
            .timeout(Duration::from_secs(300))
            .no_proxy();
        if let Some(tls) = link::tls(address) {
            client = client.use_preconfigured_tls(tls);
        }
        let client = client.build().unwrap_or_default();
        Self {
            url,
            token,
            client,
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

    /// Takes a picture from the clipboard, if there is one. It arrives as `Event::Picked`.
    pub fn paste(&self) {
        let files = self.clone();
        thread::spawn(move || {
            let Ok(picture) = arboard::Clipboard::new().and_then(|mut c| c.get_image()) else {
                return;
            };
            let size = (picture.width as u32, picture.height as u32);
            let Some(image) = RgbaImage::from_raw(size.0, size.1, picture.bytes.into_owned())
            else {
                return;
            };
            let time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let path = pasted().join(format!("picture {}.png", time.as_millis()));
            let saved = fs::create_dir_all(pasted()).map_err(|e| e.to_string());
            files.report(
                match saved.and_then(|()| image.save(&path).map_err(|e| e.to_string())) {
                    Ok(()) => Event::Picked(path),
                    Err(e) => Event::Notice(format!("The picture was not pasted: {e}")),
                },
            );
        });
    }

    /// Asks for a picture for the server.
    pub fn pick_icon(&self) {
        let files = self.clone();
        choose_picture(move |picture| match picture {
            Ok(picture) => files.set_picture(picture, |file| ClientMsg::SetIcon { file }),
            Err(e) => files.report(Event::Notice(e)),
        });
    }

    /// Uploads what `avatar` returned, and tells the server with `what` to use it.
    pub fn set_picture(&self, picture: Vec<u8>, what: fn(Option<String>) -> ClientMsg) {
        let files = self.clone();
        thread::spawn(move || match files.upload(picture, "avatar.png") {
            Ok(id) => send(&files.out, &what(Some(id))),
            Err(e) => files.report(Event::Notice(format!("The picture was not changed: {e}"))),
        });
    }

    /// Uploads the file, then sends the message it belongs to.
    pub fn send(&self, path: PathBuf, place: Place, text: String, reply: Option<u64>) {
        let files = self.clone();
        thread::spawn(move || match files.upload_file(&path) {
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

    fn upload_file(&self, path: &PathBuf) -> Result<String, Box<dyn std::error::Error>> {
        if fs::metadata(path)?.len() > MAX_FILE as u64 {
            return Err(format!("files can have up to {} MB", MAX_FILE / 1024 / 1024).into());
        }
        let name = path.file_name().ok_or("not a file")?.to_string_lossy();
        let id = self.upload(fs::read(path)?, &name)?;
        if path.starts_with(pasted()) {
            let _ = fs::remove_file(path);
        }
        Ok(id)
    }

    fn upload(&self, data: Vec<u8>, name: &str) -> reqwest::Result<String> {
        let request = self.client.post(&self.url).query(&[("name", name)]);
        self.call(request.body(data))?.text()
    }

    fn call(&self, request: RequestBuilder) -> reqwest::Result<reqwest::blocking::Response> {
        request.bearer_auth(&self.token).send()?.error_for_status()
    }

    fn download(&self, id: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let response = self.call(self.client.get(format!("{}/{id}", self.url)))?;
        Ok(read_all(response)?)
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

fn read(data: &[u8]) -> Option<DynamicImage> {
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
    reader.decode().ok()
}

/// Cuts a picture to a small square.
pub fn avatar(data: &[u8]) -> Option<Vec<u8>> {
    let image = read(data)?.resize_to_fill(256, 256, FilterType::Triangle);
    let mut out = Cursor::new(vec![]);
    image.write_to(&mut out, ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

pub fn decode(data: &[u8]) -> Option<ColorImage> {
    let mut image = read(data)?;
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
        assert_eq!(
            decode(&avatar(&png(900, 300)).unwrap()).unwrap().size,
            [256; 2]
        );
        assert!(is_image("Cat.PNG") && !is_image("png"));
        assert!(decode(&png(12_001, 1)).is_none() && decode(b"not a picture").is_none());
    }
}
