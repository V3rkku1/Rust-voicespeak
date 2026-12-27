use crate::{
    audio, card,
    net::{Event, Frames, Out, camera_of},
    sound,
};
use eframe::egui::{ColorImage, Context};
use image::RgbaImage;
use openh264::{
    OpenH264API,
    decoder::Decoder,
    encoder::{BitRate, Complexity, Encoder, EncoderConfig, FrameRate, FrameType, UsageType},
    formats::{RgbaSliceU8, YUVBuffer, YUVSource},
};
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};
use tokio_tungstenite::tungstenite::Message;
use voicespeak::{CAMERA, CAMERA_KEY, MAX_MESSAGE, VIDEO, VIDEO_KEY};
use xcap::{FrameReceiver, Monitor, VideoRecorder};

pub const HEIGHTS: [u32; 8] = [144, 240, 360, 480, 720, 1080, 1440, 2160];
pub const RATES: [u32; 5] = [15, 30, 60, 90, 120];

/// New viewers wait for a key frame, so there is one this often.
const KEY_EVERY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Quality {
    /// At most this many lines. Smaller screens are not enlarged.
    pub height: u32,
    pub fps: u32,
    /// Multiplies the bandwidth.
    pub data: f32,
    /// Use the graphics card if it can encode.
    pub card: bool,
    /// Share what plays on this computer too.
    pub sound: bool,
}

impl Default for Quality {
    fn default() -> Self {
        Self {
            height: 1080,
            fps: 30,
            data: 1.0,
            card: true,
            sound: true,
        }
    }
}

impl Quality {
    /// Bits per second. Frames that follow each other faster also differ less, so the rate counts only by its root.
    pub fn bitrate(&self, width: u32, height: u32) -> u32 {
        let pixels = (width * height) as f32;
        let bits = pixels * 1.45 * (self.fps as f32 / 15.0).sqrt() * self.data;
        bits.clamp(150_000.0, 60_000_000.0) as u32
    }
}

/// What is shared.
#[derive(Clone, PartialEq)]
pub enum What {
    /// The id of a monitor.
    Screen(u32),
    /// What FFmpeg calls it.
    Camera(String),
}

/// What was sent so far, for showing the real speed.
#[derive(Default)]
struct Sent {
    camera: bool,
    frames: AtomicU32,
    bytes: AtomicUsize,
    height: AtomicU32,
    /// Whether the graphics card does the work.
    card: AtomicBool,
}

impl Sent {
    fn send(&self, video: &Out, height: usize, key: bool, picture: &[u8]) {
        let kind = match (self.camera, key) {
            (false, false) => VIDEO,
            (false, true) => VIDEO_KEY,
            (true, false) => CAMERA,
            (true, true) => CAMERA_KEY,
        };
        let data = [&[kind], picture].concat();
        self.frames.fetch_add(1, Relaxed);
        self.bytes.fetch_add(data.len(), Relaxed);
        self.height.store(height as u32, Relaxed);
        let _ = video.try_send(Message::binary(data));
    }
}

/// Sends one monitor or camera until dropped.
pub struct Share {
    pub what: What,
    stop: Arc<AtomicBool>,
    sent: Arc<Sent>,
    since: Instant,
    speed: String,
}

impl Drop for Share {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

impl Share {
    /// `show` lets this user see their own camera.
    pub fn start(
        what: What,
        quality: Quality,
        [out, video]: [Out; 2],
        events: mpsc::Sender<Event>,
        ctx: Context,
        (me, show): (u32, Frames),
    ) -> Self {
        let camera = matches!(what, What::Camera(_));
        let sent = Sent {
            camera,
            ..Default::default()
        };
        let (stop, sent) = (Arc::new(AtomicBool::new(false)), Arc::new(sent));
        if quality.sound && sound::SUPPORTED && !camera {
            let (stopped, events, ctx) = (stop.clone(), events.clone(), ctx.clone());
            thread::spawn(move || {
                if let Err(e) = audio::share_sound(out, &stopped) {
                    let text = format!("Your screen is shared without sound: {e}");
                    let _ = events.send(Event::Notice(text));
                    ctx.request_repaint();
                }
            });
        }
        let (stopped, counters, source) = (stop.clone(), sent.clone(), what.clone());
        thread::spawn(move || {
            let mirror = |image: &RgbaImage| {
                if camera {
                    let image = image::imageops::flip_horizontal(image);
                    let size = [image.width() as usize, image.height() as usize];
                    let image = ColorImage::from_rgba_unmultiplied(size, &image);
                    show.lock().unwrap().insert(camera_of(me), image);
                    ctx.request_repaint();
                }
            };
            if let Err(e) = capture(&source, quality, video, &counters, &stopped, mirror)
                && !stopped.load(Relaxed)
            {
                let text = match camera {
                    true => format!("The camera failed: {e}"),
                    false => format!("Screen share failed: {e}"),
                };
                let _ = events.send(Event::ShareFailed { camera, text });
                ctx.request_repaint();
            }
        });
        Self {
            what,
            stop,
            sent,
            since: Instant::now(),
            speed: "Starting".into(),
        }
    }

    /// The speed over the last second or so, for example "1080p, 58 fps, 4.1 Mbit/s".
    pub fn speed(&mut self) -> &str {
        let passed = self.since.elapsed().as_secs_f32();
        if passed > 1.0 {
            let frames = self.sent.frames.swap(0, Relaxed) as f32 / passed;
            let bits = self.sent.bytes.swap(0, Relaxed) as f32 * 8.0 / passed / 1e6;
            let height = self.sent.height.load(Relaxed);
            let card = if self.sent.card.load(Relaxed) {
                " (graphics card)"
            } else {
                ""
            };
            self.speed = format!("{height}p, {frames:.0} fps, {bits:.1} Mbit/s{card}");
            self.since = Instant::now();
        }
        &self.speed
    }
}

/// Where frames come from.
enum Source {
    /// The picture is the first one, because Windows streams nothing before something on the screen changes.
    Stream(VideoRecorder, FrameReceiver, Option<RgbaImage>),
    Camera(card::Camera),
    #[cfg(target_os = "linux")]
    Poll(Monitor),
    #[cfg(target_os = "linux")]
    Shared(crate::x11::Grabber),
}

impl Source {
    fn open(monitor: Monitor) -> Result<Self, Box<dyn Error>> {
        // xcap streams X11 as fast as it can whatever the wanted rate, so take single pictures there.
        #[cfg(target_os = "linux")]
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return Ok(crate::x11::Grabber::new(&monitor).map_or(Self::Poll(monitor), Self::Shared));
        }
        #[cfg(any(windows, target_os = "macos"))]
        let (recorder, frames) = monitor.video_recorder_with_native_fps(Default::default())?;
        #[cfg(not(any(windows, target_os = "macos")))]
        let (recorder, frames) = monitor.video_recorder()?;
        recorder.start()?;
        let first = if cfg!(windows) {
            monitor.capture_image().ok()
        } else {
            None
        };
        Ok(Self::Stream(recorder, frames, first))
    }

    /// The newest picture, or `None` if there was no new one for a while.
    fn next(&mut self) -> Result<Option<RgbaImage>, Box<dyn Error>> {
        let frames = match self {
            #[cfg(target_os = "linux")]
            Self::Shared(grabber) => return grabber.grab().map(Some),
            #[cfg(target_os = "linux")]
            Self::Poll(monitor) => return Ok(Some(monitor.capture_image()?)),
            Self::Camera(camera) => return camera.next(),
            Self::Stream(_, frames, first) => match first.take() {
                Some(image) => return Ok(Some(image)),
                None => frames,
            },
        };
        let mut frame = match frames.recv_timeout(Duration::from_millis(200)) {
            Ok(frame) => frame,
            Err(RecvTimeoutError::Timeout) => return Ok(None),
            Err(RecvTimeoutError::Disconnected) => return Err("the screen is gone".into()),
        };
        while let Ok(newer) = frames.try_recv() {
            frame = newer;
        }
        Ok(RgbaImage::from_raw(frame.width, frame.height, frame.raw))
    }
}

/// The size that keeps the shape, has at most `max_height` lines, and is even as H.264 needs.
fn fit((w, h): (u32, u32), max_height: u32) -> (u32, u32) {
    let height = h.min(max_height);
    (
        (w as u64 * height as u64 / h as u64) as u32 & !1,
        height & !1,
    )
}

/// Averages the pixels that fall together. Shrinking a 4K screen on one thread would take too long for 60 fps.
fn shrink(image: &RgbaImage, (tw, th): (u32, u32)) -> Vec<u8> {
    let (w, h) = (image.width() as usize, image.height() as usize);
    let (tw, th) = (tw as usize, th as usize);
    let source: &[u8] = image;
    let mut out = vec![255; tw * th * 4];
    let threads = thread::available_parallelism().map_or(1, |n| n.get().min(4));
    let rows = th.div_ceil(threads);
    let columns: Vec<_> = (0..tw)
        .map(|x| (x * w / tw, ((x + 1) * w / tw).max(x * w / tw + 1)))
        .collect();
    thread::scope(|scope| {
        for (part, out) in out.chunks_mut(rows * tw * 4).enumerate() {
            let columns = &columns;
            scope.spawn(move || {
                for (y, out) in out.chunks_mut(tw * 4).enumerate() {
                    let y = part * rows + y;
                    let lines = y * h / th..((y + 1) * h / th).max(y * h / th + 1);
                    for (&(from, to), out) in columns.iter().zip(out.as_chunks_mut::<4>().0) {
                        let mut sum = [0u32; 3];
                        for line in lines.clone() {
                            for p in source[(line * w + from) * 4..(line * w + to) * 4]
                                .as_chunks::<4>()
                                .0
                            {
                                (0..3).for_each(|c| sum[c] += p[c] as u32);
                            }
                        }
                        let count = (lines.len() * (to - from)) as u32;
                        (0..3).for_each(|c| out[c] = (sum[c] / count) as u8);
                    }
                }
            });
        }
    });
    out
}

/// The picture with at most `max_height` lines.
fn scaled(image: &Arc<RgbaImage>, max_height: u32) -> Arc<RgbaImage> {
    let size = fit(image.dimensions(), max_height);
    if size == image.dimensions() {
        return image.clone();
    }
    let small = RgbaImage::from_raw(size.0, size.1, shrink(image, size));
    Arc::new(small.unwrap_or_default())
}

/// Finds the monitor again after it was lost. Windows takes it away whenever a game switches to full screen, the
/// resolution changes or the computer is locked. Returns `None` when told to stop.
fn reopen(id: u32, name: &str, stop: &AtomicBool) -> Result<Option<Source>, Box<dyn Error>> {
    let lost = Instant::now();
    while !stop.load(Relaxed) {
        thread::sleep(Duration::from_millis(200));
        let monitors = Monitor::all().unwrap_or_default();
        // The id can change together with the resolution.
        let same = monitors
            .iter()
            .find(|m| m.id().is_ok_and(|i| i == id))
            .or_else(|| monitors.iter().find(|m| m.name().is_ok_and(|n| n == name)));
        match same {
            Some(monitor) => match Source::open(monitor.clone()) {
                Ok(source) => return Ok(Some(source)),
                Err(e) if cfg!(test) => println!("{:?} not opened: {e}", lost.elapsed()),
                Err(_) => {}
            },
            None if lost.elapsed() > Duration::from_secs(10) => {
                return Err("the screen is gone".into());
            }
            None => {}
        }
    }
    Ok(None)
}

/// Captures and shrinks on this thread, and encodes on another, so that both can take a whole frame's time.
fn capture(
    what: &What,
    quality: Quality,
    video: Out,
    sent: &Arc<Sent>,
    stop: &AtomicBool,
    show: impl Fn(&RgbaImage),
) -> Result<(), Box<dyn Error>> {
    let (mut source, name) = match what {
        What::Screen(id) => {
            let monitor = Monitor::all()?
                .into_iter()
                .find(|m| m.id().is_ok_and(|i| i == *id))
                .ok_or("screen is gone")?;
            let name = monitor.name().unwrap_or_default();
            (Source::open(monitor)?, name)
        }
        What::Camera(camera) => (Source::Camera(card::Camera::open(camera)?), String::new()),
    };
    let (tx, rx) = mpsc::sync_channel(1);
    let counters = sent.clone();
    let encoding =
        thread::spawn(move || encode(&rx, quality, &video, &counters).map_err(|e| e.to_string()));

    let period = Duration::from_secs_f64(1.0 / quality.fps as f64);
    let mut due = Instant::now();
    let mut last = Arc::new(RgbaImage::default());
    while !stop.load(Relaxed) {
        thread::sleep(due.saturating_duration_since(Instant::now()));
        due = Instant::now().max(due + period);
        let image = match source.next() {
            Ok(Some(image)) => image,
            Ok(None) => continue,
            Err(e) => {
                let What::Screen(id) = what else {
                    return Err(e);
                };
                if cfg!(test) {
                    println!("lost: {e}");
                }
                match reopen(*id, &name, stop)? {
                    Some(again) => {
                        source = again;
                        continue;
                    }
                    None => break,
                }
            }
        };
        // A still screen costs almost nothing this way.
        if image == *last {
            continue;
        }
        let image = Arc::new(image);
        let small = scaled(&image, quality.height);
        show(&small);
        if tx.send(small).is_err() {
            break;
        }
        last = image;
    }
    if let Source::Stream(recorder, ..) = &source {
        let _ = recorder.stop();
    }
    drop(tx);
    Ok(encoding.join().map_err(|_| "the encoder crashed")??)
}

fn encoder(
    quality: &Quality,
    (width, height): (usize, usize),
    camera: bool,
) -> Result<Encoder, openh264::Error> {
    let config = EncoderConfig::new()
        .usage_type(match camera {
            true => UsageType::CameraVideoRealTime,
            false => UsageType::ScreenContentRealTime,
        })
        .complexity(Complexity::Low)
        // Unsupported for screen content.
        .adaptive_quantization(false)
        .background_detection(false)
        .bitrate(BitRate::from_bps(
            quality.bitrate(width as u32, height as u32),
        ))
        .max_frame_rate(FrameRate::from_hz(quality.fps as f32));
    Encoder::with_api_config(OpenH264API::from_source(), config)
}

enum Codec {
    Processor(Box<Encoder>),
    Card(card::Encoder),
}

/// The graphics card's encoder if there is one and `card` allows it.
fn codec(
    quality: &Quality,
    size: (usize, usize),
    card: bool,
    video: &Out,
    sent: &Arc<Sent>,
) -> Result<Codec, openh264::Error> {
    let (out, counters) = (video.clone(), sent.clone());
    let mut broken = false;
    let deliver = move |key: bool, data: &[u8]| {
        // The server refuses enormous pictures, and without one the next ones are of no use.
        broken = data.len() >= MAX_MESSAGE || broken && !key;
        if !broken {
            counters.send(&out, size.1, key, data);
        }
    };
    let bitrate = quality.bitrate(size.0 as u32, size.1 as u32);
    let found = card.then(|| card::Encoder::new(size, quality.fps, bitrate, deliver));
    let found = found.flatten();
    sent.card.store(found.is_some(), Relaxed);
    Ok(match found {
        Some(found) => Codec::Card(found),
        None => Codec::Processor(Box::new(encoder(quality, size, sent.camera)?)),
    })
}

fn encode(
    frames: &mpsc::Receiver<Arc<RgbaImage>>,
    quality: Quality,
    video: &Out,
    sent: &Arc<Sent>,
) -> Result<(), Box<dyn Error>> {
    let mut current: Option<(Codec, YUVBuffer)> = None;
    let mut key_at = Instant::now();
    let mut card = quality.card;
    loop {
        match frames.recv_timeout(Duration::from_millis(100)) {
            Ok(image) => {
                let size = (image.width() as usize, image.height() as usize);
                let yuv = YUVBuffer::from_rgba8_source(RgbaSliceU8::new(&image, size));
                let encoder = match current.take() {
                    Some((encoder, old)) if old.dimensions() == yuv.dimensions() => encoder,
                    _ => codec(&quality, yuv.dimensions(), card, video, sent)?,
                };
                current = Some((encoder, yuv));
            }
            // Nothing moves, but new viewers still need a picture.
            Err(RecvTimeoutError::Timeout) if key_at.elapsed() >= KEY_EVERY => {}
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        let Some((encoder, yuv)) = &mut current else {
            continue;
        };
        // Skipping before encoding keeps the stream decodable on a slow uplink.
        if video.max_capacity() - video.capacity() >= 5 {
            continue;
        }
        if let Codec::Card(card_encoder) = encoder {
            if card_encoder.encode([yuv.y(), yuv.u(), yuv.v()]).is_ok() {
                // It makes a key frame by itself if the last one is this old.
                if key_at.elapsed() >= KEY_EVERY {
                    key_at = Instant::now();
                }
                continue;
            }
            // The card gave up, so go on without it.
            card = false;
            *encoder = codec(&quality, yuv.dimensions(), card, video, sent)?;
        }
        let Codec::Processor(encoder) = encoder else {
            continue;
        };
        if key_at.elapsed() >= KEY_EVERY {
            encoder.force_intra_frame();
        }
        let encoded = encoder.encode(yuv)?;
        let key = encoded.frame_type() == FrameType::IDR;
        let data = encoded.to_vec();
        // The encoder skips frames to keep its bitrate, and the server refuses enormous ones.
        if data.is_empty() {
            continue;
        }
        if data.len() >= MAX_MESSAGE {
            encoder.force_intra_frame();
            continue;
        }
        if key {
            key_at = Instant::now();
        }
        sent.send(video, yuv.dimensions().1, key, &data);
    }
}

enum Job {
    Keep(HashSet<u32>),
    Frame { id: u32, key: bool, data: Vec<u8> },
}

/// Handle to the thread that decodes other people's screens. Dropping it ends the thread.
pub struct VideoIn(mpsc::Sender<Job>, Arc<AtomicUsize>);

impl VideoIn {
    /// Drops the screens of everyone else, and admits only these people.
    pub fn keep(&self, ids: HashSet<u32>) {
        let _ = self.0.send(Job::Keep(ids));
    }

    pub fn push(&self, id: u32, key: bool, data: Vec<u8>) {
        self.1.fetch_add(1, Relaxed);
        let _ = self.0.send(Job::Frame { id, key, data });
    }
}

#[derive(Default)]
enum Viewer {
    /// For a key frame.
    #[default]
    Waiting,
    Processor(Decoder),
    Card(card::Decoder),
}

pub fn decoder(frames: Frames, ctx: Context) -> VideoIn {
    let (tx, rx) = mpsc::channel();
    let backlog = Arc::new(AtomicUsize::new(0));
    let queued = backlog.clone();
    thread::spawn(move || {
        let mut decoders: HashMap<u32, Viewer> = HashMap::new();
        let mut card = true;
        for job in rx {
            match job {
                Job::Keep(ids) => {
                    decoders.retain(|id, _| ids.contains(id));
                    frames.lock().unwrap().retain(|id, _| ids.contains(id));
                    for id in ids {
                        decoders.entry(id).or_default();
                    }
                }
                Job::Frame { id, key, data } => {
                    let behind = queued.fetch_sub(1, Relaxed) > 30;
                    let Some(decoder) = decoders.get_mut(&id) else {
                        continue;
                    };
                    if behind {
                        *decoder = Viewer::Waiting;
                        continue;
                    }
                    let (frames, ctx) = (frames.clone(), ctx.clone());
                    let show = move |image| {
                        frames.lock().unwrap().insert(id, image);
                        ctx.request_repaint();
                    };
                    if let Viewer::Card(d) = decoder {
                        if key && card::parameters(&data) != d.parameters {
                            // Another size, or another encoder.
                            *decoder = Viewer::Waiting;
                        } else if d.decode(&data).is_ok() {
                            continue;
                        } else {
                            card = false;
                            *decoder = Viewer::Waiting;
                        }
                    }
                    if key && matches!(decoder, Viewer::Waiting) {
                        *decoder = Decoder::new().map_or(Viewer::Waiting, Viewer::Processor);
                    }
                    let Viewer::Processor(d) = decoder else {
                        continue;
                    };
                    let Some(image) = decode(d, &data) else {
                        continue;
                    };
                    // The processor's decoder tells the size, which the card's has to know.
                    let size = image.size;
                    show.clone()(image);
                    if key
                        && card
                        && let Some(mut d) = card::Decoder::new(size, &data, show)
                        && d.decode(&data).is_ok()
                    {
                        *decoder = Viewer::Card(d);
                    }
                }
            }
        }
    });
    VideoIn(tx, backlog)
}

fn decode(decoder: &mut Decoder, data: &[u8]) -> Option<ColorImage> {
    let yuv = decoder.decode(data).ok()??;
    let (w, h) = yuv.dimensions();
    let mut rgba = vec![0; w * h * 4];
    yuv.write_rgba8(&mut rgba);
    Some(ColorImage::from_rgba_unmultiplied([w, h], &rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "changes the resolution of the screen, see release.yml"]
    fn goes_on_after_the_screen_changed() {
        // Picks another resolution, as games do. The numbers are places in the DEVMODEA structure.
        const SWITCH: &str = r#"
            $u = Add-Type -PassThru -Name U -MemberDefinition '
                [DllImport("user32.dll")] public static extern int ChangeDisplaySettingsA(byte[] m, int f);
                [DllImport("user32.dll")] public static extern bool EnumDisplaySettingsA(string d, int n, byte[] m);'
            $m = New-Object byte[] 156; $m[36] = 156
            [void]$u::EnumDisplaySettingsA([NullString]::Value, -1, $m)
            $old = [BitConverter]::ToInt32($m, 112)
            for ($i = 0; $u::EnumDisplaySettingsA([NullString]::Value, $i, $m); $i++) {
                $h = [BitConverter]::ToInt32($m, 112)
                if ($h -ne $old -and $h -ge 600 -and $u::ChangeDisplaySettingsA($m, 0) -eq 0) { "$old $h"; exit }
            }"#;
        let (stop, sent) = (Arc::new(AtomicBool::new(false)), Arc::new(Sent::default()));
        let (out, _kept) = tokio::sync::mpsc::channel(10_000);
        let id = Monitor::all().unwrap()[0].id().unwrap();
        let (stopped, counters) = (stop.clone(), sent.clone());
        let sharing = thread::spawn(move || {
            let quality = Quality {
                height: 2160,
                card: false,
                ..Default::default()
            };
            capture(&What::Screen(id), quality, out, &counters, &stopped, |_| {})
                .map_err(|e| e.to_string())
        });
        thread::sleep(Duration::from_secs(3));
        let before = sent.height.load(Relaxed);
        let mut shell = std::process::Command::new("powershell");
        let output = shell
            .args(["-NoProfile", "-Command", SWITCH])
            .output()
            .unwrap();
        println!("{output:?}");
        let state = || {
            for m in Monitor::all().unwrap() {
                let picture = m.capture_image().map(|i| i.dimensions());
                println!("{:?} {:?} {:?} {picture:?}", m.id(), m.name(), m.height());
            }
        };
        for _ in 0..4 {
            thread::sleep(Duration::from_secs(1));
            println!("sent {}", sent.height.load(Relaxed));
            state();
        }
        let after = sent.height.load(Relaxed);
        let frames = sent.frames.load(Relaxed);
        println!("{before} lines, then {after}, in {frames} pictures");
        assert!(!sharing.is_finished(), "still sharing");
        stop.store(true, Relaxed);
        println!("ended {:?}", sharing.join().unwrap());
        match Source::open(Monitor::all().unwrap().remove(0)) {
            Ok(mut again) => {
                for _ in 0..5 {
                    println!(
                        "again {:?}",
                        again.next().map(|i| i.map(|i| i.dimensions()))
                    );
                }
            }
            Err(e) => println!("not opened again: {e}"),
        }
        assert!(before > 0 && after > 0 && before != after);
    }

    #[test]
    fn screen_survives_the_codec() {
        let image = RgbaImage::from_fn(2561, 1441, |x, _| {
            image::Rgba(if x < 1280 {
                [200, 40, 40, 255]
            } else {
                [20, 90, 200, 255]
            })
        });
        let (tx, rx) = mpsc::channel();
        let image = Arc::new(image);
        for _ in 0..3 {
            tx.send(scaled(&image, 1080)).unwrap();
        }
        drop(tx);
        let (out, mut sent) = tokio::sync::mpsc::channel(9);
        encode(&rx, Quality::default(), &out, &Default::default()).unwrap();
        let mut decoder = Decoder::new().unwrap();
        let mut shown = None;
        let mut kinds = vec![];
        while let Ok(message) = sent.try_recv() {
            let data = message.into_data();
            kinds.push(data[0]);
            shown = decode(&mut decoder, &data[1..]).or(shown);
        }
        assert_eq!(kinds[0], VIDEO_KEY, "viewers can start at once");
        let shown = shown.unwrap();
        assert_eq!(shown.size, [1918, 1080]);
        for (x, wanted) in [(100, [200, 40, 40]), (1800, [20, 90, 200])] {
            let pixel = shown.pixels[1918 * 500 + x].to_array();
            assert!(
                (0..3).all(|c| pixel[c].abs_diff(wanted[c]) < 12),
                "{pixel:?} at {x}"
            );
        }
    }
}
