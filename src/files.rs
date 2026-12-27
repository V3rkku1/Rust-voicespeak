//! Uploads, downloads and image previews. Each runs on its own thread and its own connection, so voice never waits.
use crate::{
    clip,
    host::fetch,
    link,
    net::{Event, Out, send},
};
use eframe::egui::{ColorImage, Context, TextureHandle};
use image::{
    AnimationDecoder, DynamicImage, Frame, ImageDecoder, ImageFormat, ImageReader, Limits,
    RgbaImage,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
    imageops::FilterType,
};
use reqwest::blocking::{Client, RequestBuilder};
use std::{
    collections::HashMap,
    fs,
    io::{Cursor, Read},
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use voicespeak::*;

type Failed = Box<dyn std::error::Error + Send + Sync>;
/// Samples at 48 kHz.
type Sound = Arc<Vec<f32>>;

/// Larger pictures are shrunk to this many pixels on each side before they are shown.
const PREVIEW: u32 = 1600;
/// The same for moving ones, and how many pixels all of their pictures can have together.
// shortcut: an animation is in memory as a whole, so the rest of a long one is cut off, stream it if that bothers people.
const MOVING: u32 = 400;
const MOVING_PIXELS: usize = 12_000_000;

#[derive(Clone)]
pub enum Preview {
    Loading,
    Ready(TextureHandle),
    Failed,
}

/// One picture, or several that take turns. Each comes with the milliseconds that it stays.
struct Picture(Vec<(TextureHandle, u32)>);

enum Loaded {
    Loading,
    Ready(Picture),
    Failed,
}

/// What GIPHY found.
#[derive(Clone)]
pub struct Gif {
    pub title: String,
    /// A small one to look at, and the one to send.
    pub small: String,
    pub large: String,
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
    previews: Arc<Mutex<HashMap<String, Loaded>>>,
    /// The sounds of the server that were played, by their file.
    sounds: Arc<Mutex<HashMap<String, Sound>>>,
    /// Since when animations run. They all share one clock.
    since: Instant,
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
            sounds: Default::default(),
            since: Instant::now(),
        }
    }

    /// Where the server answers, without a slash at the end.
    pub fn base(&self) -> &str {
        self.url.trim_end_matches("/files")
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

    /// Asks for a picture or a sound of the server, and adds it under this name.
    pub fn pick_extra(&self, kind: Kind, name: String) {
        let files = self.clone();
        let (what, ends): (_, &[&str]) = match kind {
            Kind::Sound => ("Sounds", &["mp3", "wav", "ogg", "opus"]),
            _ => ("Pictures", &IMAGES),
        };
        let dialog = rfd::AsyncFileDialog::new().add_filter(what, ends);
        let dialog = dialog.pick_file();
        thread::spawn(move || {
            let Some(Some(file)) = wait(dialog) else {
                return;
            };
            let add = || {
                let data = fs::read(file.path())?;
                let data = match kind {
                    Kind::Sound => clip::squeeze(&data).map_err(|e| e.to_string())?,
                    Kind::Emoji => small_picture(&data, 128)?,
                    Kind::Sticker => small_picture(&data, 320)?,
                };
                let file = files.upload(data, &name)?;
                send(&files.out, &ClientMsg::AddExtra { kind, name, file });
                Ok::<_, Failed>(())
            };
            if let Err(e) = add() {
                files.report(Event::Notice(format!("It was not added: {e}")));
            }
        });
    }

    /// Uploads the file, then sends the message it belongs to.
    pub fn send(&self, path: PathBuf, place: Place, text: String, reply: Option<u64>) {
        self.send_with(place, text, reply, move |files| files.upload_file(&path));
    }

    /// The same with a file that is only in memory.
    pub fn send_data(&self, name: String, data: Vec<u8>, place: Place, reply: Option<u64>) {
        let upload = move |files: &Self| Ok(files.upload(data, &name)?);
        self.send_with(place, String::new(), reply, upload);
    }

    /// Sends a picture from GIPHY as a file, so that those who see it do not have to ask there.
    pub fn send_gif(&self, gif: Gif, place: Place, reply: Option<u64>) {
        self.send_with(place, String::new(), reply, move |files| {
            let data = fetch(&gif.large)?;
            if data.len() > MAX_FILE {
                return Err("this GIF is too large".into());
            }
            let title: String = gif.title.chars().take(60).collect();
            Ok(files.upload(data, &format!("{}.gif", title.trim()))?)
        });
    }

    fn send_with(
        &self,
        place: Place,
        text: String,
        reply: Option<u64>,
        upload: impl FnOnce(&Self) -> Result<String, Failed> + Send + 'static,
    ) {
        let files = self.clone();
        thread::spawn(move || match upload(&files) {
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

    fn upload_file(&self, path: &PathBuf) -> Result<String, Failed> {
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

    fn download(&self, id: &str) -> Result<Vec<u8>, Failed> {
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
        self.load(id, Self::download)
    }

    /// The same for one on the web. Never for an address that somebody else chose.
    pub fn web_preview(&self, url: &str) -> Preview {
        self.load(url, |_, url| fetch(url))
    }

    /// Frees the pictures from the web.
    pub fn forget_web(&self) {
        let mut previews = self.previews.lock().unwrap();
        previews.retain(|id, _| !id.starts_with("http"));
    }

    fn load(&self, id: &str, get: fn(&Self, &str) -> Result<Vec<u8>, Failed>) -> Preview {
        let mut previews = self.previews.lock().unwrap();
        match previews.get(id) {
            Some(Loaded::Loading) => return Preview::Loading,
            Some(Loaded::Failed) => return Preview::Failed,
            Some(Loaded::Ready(picture)) => return Preview::Ready(self.now(picture)),
            None => {}
        }
        previews.insert(id.into(), Loaded::Loading);
        let (files, id) = (self.clone(), id.to_string());
        thread::spawn(move || {
            let data = get(&files, &id).ok();
            let texture = |image| files.ctx.load_texture(&id, image, Default::default());
            let loaded = data.and_then(|data| {
                let moving = decode_moving(&data).into_iter();
                let mut all: Vec<_> = moving.map(|(image, time)| (texture(image), time)).collect();
                if all.is_empty() {
                    all.push((texture(decode(&data)?), 0));
                }
                Some(Loaded::Ready(Picture(all)))
            });
            let loaded = loaded.unwrap_or(Loaded::Failed);
            files.previews.lock().unwrap().insert(id, loaded);
            files.ctx.request_repaint();
        });
        Preview::Loading
    }

    /// The picture of an animation whose turn it is. It stands still while the window is not in use.
    fn now(&self, Picture(all): &Picture) -> TextureHandle {
        let total: u32 = all.iter().map(|(_, time)| time).sum();
        if total == 0 || !self.ctx.input(|i| i.focused) {
            return all[0].0.clone();
        }
        let mut at = (self.since.elapsed().as_millis() % u128::from(total)) as u32;
        for (texture, time) in all {
            if at < *time {
                let left = Duration::from_millis(u64::from(time - at));
                self.ctx.request_repaint_after(left);
                return texture.clone();
            }
            at -= time;
        }
        all[0].0.clone()
    }

    /// Hands over the sound in a file, or `None` if there is no such thing. That runs on a thread of its own.
    pub fn load_sound(
        &self,
        id: &str,
        most: usize,
        done: impl FnOnce(Option<Sound>) + Send + 'static,
    ) {
        let (files, id) = (self.clone(), id.to_string());
        thread::spawn(move || {
            let data = files.download(&id).ok();
            done(data.and_then(|d| clip::decode(&d, most)).map(Arc::new));
        });
    }

    /// Hands over a sound of the server. It is downloaded only once.
    pub fn server_sound(&self, id: &str, done: impl FnOnce(Sound) + Send + 'static) {
        if let Some(sound) = self.sounds.lock().unwrap().get(id) {
            return done(sound.clone());
        }
        let (sounds, id) = (self.sounds.clone(), id.to_string());
        self.load_sound(&id.clone(), clip::MAX_SOUND, move |sound| {
            if let Some(sound) = sound {
                sounds.lock().unwrap().insert(id, sound.clone());
                done(sound);
            }
        });
    }

    /// Asks GIPHY for pictures with these words, or for popular ones. The answer arrives as `Event::Gifs`.
    pub fn find_gifs(&self, key: &str, words: &str) {
        let (files, key, words) = (self.clone(), key.to_string(), words.to_string());
        thread::spawn(move || {
            // Tests put something else there.
            let api = std::env::var("VOICESPEAK_GIFS");
            let api = api.unwrap_or("https://api.giphy.com/v1/gifs".into());
            let what = if words.is_empty() {
                "trending"
            } else {
                "search"
            };
            let find = || {
                let mut url = reqwest::Url::parse(&format!("{api}/{what}"))?;
                let query = [
                    ("api_key", &*key),
                    ("q", &*words),
                    ("limit", "24"),
                    ("rating", "pg-13"),
                ];
                url.query_pairs_mut().extend_pairs(query);
                Ok::<_, Failed>(found_gifs(&serde_json::from_slice(&fetch(url.as_str())?)?))
            };
            // The error would show the address with the key.
            let found = find().map_err(|_| "GIPHY does not answer. Is the key right?".into());
            files.report(Event::Gifs(words, found));
        });
    }
}

/// The useful part of an answer of GIPHY.
fn found_gifs(answer: &serde_json::Value) -> Vec<Gif> {
    let gifs = answer["data"].as_array().into_iter().flatten();
    gifs.filter_map(|gif| {
        let url = |size: &str| Some(gif["images"][size]["url"].as_str()?.to_string());
        Some(Gif {
            title: gif["title"].as_str().unwrap_or("GIF").into(),
            small: url("fixed_width_small").or_else(|| url("fixed_width"))?,
            large: url("downsized").or_else(|| url("fixed_width"))?,
        })
    })
    .collect()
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

/// The pictures of an animation, each with the milliseconds that it stays. Empty for everything else.
fn decode_moving(data: &[u8]) -> Vec<(ColorImage, u32)> {
    let reader = || Cursor::new(data);
    let frames = match image::guess_format(data) {
        Ok(ImageFormat::Gif) => GifDecoder::new(reader())
            .ok()
            .filter(|d| small_enough(d.dimensions()))
            .map(|d| d.into_frames()),
        Ok(ImageFormat::WebP) => WebPDecoder::new(reader())
            .ok()
            .filter(|d| d.has_animation() && small_enough(d.dimensions()))
            .map(|d| d.into_frames()),
        _ => None,
    };
    let mut pixels = 0;
    let shrink = |frame: Frame| {
        let (time, scale) = frame.delay().numer_denom_ms();
        let mut image = DynamicImage::from(frame.into_buffer());
        if image.width().max(image.height()) > MOVING {
            image = image.thumbnail(MOVING, MOVING);
        }
        // Browsers slow down those without a speed as well.
        let time = match time / scale.max(1) {
            0..20 => 100,
            time => time.min(60_000),
        };
        (to_color(&image), time)
    };
    let frames = frames.into_iter().flatten().map_while(Result::ok);
    let all: Vec<_> = frames
        .map(shrink)
        .take_while(|(image, _)| {
            pixels += image.pixels.len();
            pixels <= MOVING_PIXELS
        })
        .collect();
    // One picture is no animation, and is sharper as a whole.
    if all.len() < 2 { vec![] } else { all }
}

/// Every picture of an animation is unpacked at its full size.
fn small_enough((width, height): (u32, u32)) -> bool {
    u64::from(width) * u64::from(height) <= 8_000_000
}

/// A picture of the server with at most this many pixels on each side. Animations stay as they are.
fn small_picture(data: &[u8], most: u32) -> Result<Vec<u8>, Failed> {
    if !decode_moving(data).is_empty() {
        return match data.len() <= MAX_AVATAR {
            true => Ok(data.into()),
            false => Err(format!("moving ones have up to {} KB", MAX_AVATAR / 1024).into()),
        };
    }
    let mut image = read(data).ok_or("this is not a picture")?;
    if image.width().max(image.height()) > most {
        image = image.resize(most, most, FilterType::Triangle);
    }
    let mut out = Cursor::new(vec![]);
    image.write_to(&mut out, ImageFormat::Png)?;
    Ok(out.into_inner())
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
    Some(to_color(&image))
}

fn to_color(image: &DynamicImage) -> ColorImage {
    let image = image.to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    ColorImage::from_rgba_unmultiplied(size, &image)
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

    #[test]
    fn animations_and_what_giphy_answers() {
        let gif = |count: u8| {
            let mut data = vec![];
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut data);
            for i in 0..count {
                let image = RgbaImage::from_pixel(800, 400, image::Rgba([i * 100, 0, 0, 255]));
                let delay = image::Delay::from_numer_denom_ms(u32::from(i) * 50, 1);
                encoder
                    .encode_frame(Frame::from_parts(image, 0, 0, delay))
                    .unwrap();
            }
            drop(encoder);
            data
        };
        let moving = decode_moving(&gif(3));
        let times: Vec<_> = moving.iter().map(|(_, time)| *time).collect();
        assert_eq!(times, [100, 50, 100]);
        assert_eq!(moving[0].0.size, [400, 200]);
        assert!(decode_moving(&gif(1)).is_empty() && decode_moving(b"GIF89a").is_empty());
        assert_eq!(
            small_picture(&gif(2), 128).unwrap(),
            gif(2),
            "it still moves"
        );
        let still = decode(&small_picture(&gif(1), 128).unwrap()).unwrap();
        assert_eq!(still.size, [128, 64]);

        let answer = serde_json::json!({"data": [
            {"title": "Cat", "images": {"downsized": {"url": "l"}, "fixed_width_small": {"url": "s"}}},
            {"title": "Without pictures"},
        ]});
        let found = found_gifs(&answer);
        assert_eq!(
            (found.len(), &*found[0].small, &*found[0].large),
            (1, "s", "l")
        );
        assert!(found_gifs(&serde_json::json!({"meta": {}})).is_empty());
    }
}
