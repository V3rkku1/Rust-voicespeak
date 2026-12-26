use crate::net::{Event, Frames, Out};
use eframe::egui::{ColorImage, Context};
use image::{RgbaImage, imageops};
use openh264::{
    OpenH264API,
    decoder::Decoder,
    encoder::{BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, UsageType},
    formats::{RgbaSliceU8, YUVBuffer, YUVSource},
};
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use tokio_tungstenite::tungstenite::Message;
use voicespeak::{VIDEO, VIDEO_KEY};
use xcap::Monitor;

#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Quality {
    Sharp,
    Smooth,
}

impl Quality {
    fn fps(self) -> u32 {
        if self == Self::Sharp { 15 } else { 30 }
    }
    fn max_width(self) -> u32 {
        if self == Self::Sharp { 1920 } else { 1280 }
    }
}

/// Sends one monitor until dropped.
pub struct Share(Arc<AtomicBool>);

impl Drop for Share {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

pub fn share(
    monitor: u32,
    quality: Quality,
    out: Out,
    events: mpsc::Sender<Event>,
    ctx: Context,
) -> Share {
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    thread::spawn(move || {
        if let Err(e) = capture(monitor, quality, &out, &stopped)
            && !stopped.load(Relaxed)
        {
            let _ = events.send(Event::ShareFailed(format!("Screen share failed: {e}")));
            ctx.request_repaint();
        }
    });
    Share(stop)
}

fn encoder(fps: u32) -> Result<Encoder, openh264::Error> {
    let config = EncoderConfig::new()
        .usage_type(UsageType::ScreenContentRealTime)
        // Unsupported for screen content.
        .adaptive_quantization(false)
        .background_detection(false)
        .bitrate(BitRate::from_bps(3_000_000))
        .max_frame_rate(FrameRate::from_hz(fps as f32))
        // New viewers wait for a key frame, so send one every 2 s.
        .intra_frame_period(IntraFramePeriod::from_num_frames(fps * 2));
    Encoder::with_api_config(OpenH264API::from_source(), config)
}

/// Shrinks to `max_width` and to the even size H.264 needs.
fn fit(image: RgbaImage, max_width: u32) -> RgbaImage {
    let (w, h) = image.dimensions();
    let width = w.min(max_width);
    let (tw, th) = (width & !1, (h as u64 * width as u64 / w as u64) as u32 & !1);
    if (tw, th) == (w, h) {
        image
    } else {
        imageops::thumbnail(&image, tw, th)
    }
}

fn capture(id: u32, quality: Quality, out: &Out, stop: &AtomicBool) -> Result<(), Box<dyn Error>> {
    let monitor = Monitor::all()?
        .into_iter()
        .find(|m| m.id().is_ok_and(|i| i == id))
        .ok_or("screen is gone")?;
    let mut encoder = encoder(quality.fps())?;
    while !stop.load(Relaxed) {
        let start = Instant::now();
        // Skipping before encoding keeps the stream decodable on a slow uplink.
        if out.max_capacity() - out.capacity() < 5 {
            let image = fit(monitor.capture_image()?, quality.max_width());
            let size = (image.width() as usize, image.height() as usize);
            let yuv = YUVBuffer::from_rgba8_source(RgbaSliceU8::new(&image, size));
            let encoded = encoder.encode(&yuv)?;
            let kind = if encoded.frame_type() == FrameType::IDR {
                VIDEO_KEY
            } else {
                VIDEO
            };
            let mut data = vec![kind];
            encoded.write_vec(&mut data);
            if data.len() > 1 && !stop.load(Relaxed) {
                let _ = out.try_send(Message::binary(data));
            }
        }
        thread::sleep(
            Duration::from_secs_f64(1.0 / quality.fps() as f64).saturating_sub(start.elapsed()),
        );
    }
    Ok(())
}

enum Job {
    Keep(HashSet<u32>),
    Frame { id: u32, key: bool, data: Vec<u8> },
}

/// Handle to the thread that decodes other people's screens. Dropping it ends the thread.
pub struct VideoIn(mpsc::Sender<Job>, Arc<std::sync::atomic::AtomicUsize>);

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

pub fn decoder(frames: Frames, ctx: Context) -> VideoIn {
    let (tx, rx) = mpsc::channel();
    let backlog = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let queued = backlog.clone();
    thread::spawn(move || {
        // `None` means wait for a key frame.
        let mut decoders: HashMap<u32, Option<Decoder>> = HashMap::new();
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
                        *decoder = None;
                        continue;
                    }
                    if key && decoder.is_none() {
                        *decoder = Decoder::new().ok();
                    }
                    let Some(d) = decoder else { continue };
                    if let Some(image) = decode(d, &data) {
                        frames.lock().unwrap().insert(id, image);
                        ctx.request_repaint();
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

    #[test]
    fn screen_survives_the_codec() {
        let image = fit(
            RgbaImage::from_pixel(2561, 1441, image::Rgba([200, 40, 40, 255])),
            1920,
        );
        assert_eq!(image.dimensions(), (1920, 1080));
        let yuv = YUVBuffer::from_rgba8_source(RgbaSliceU8::new(&image, (1920, 1080)));
        let mut encoder = encoder(15).unwrap();
        let mut decoder = Decoder::new().unwrap();
        let (mut keys, mut shown) = (0, None);
        for _ in 0..31 {
            let encoded = encoder.encode(&yuv).unwrap();
            keys += (encoded.frame_type() == FrameType::IDR) as u32;
            shown = decode(&mut decoder, &encoded.to_vec()).or(shown);
        }
        assert_eq!(keys, 2, "a key frame every 2 s");
        let shown = shown.unwrap();
        assert_eq!(shown.size, [1920, 1080]);
        let [r, g, b, _] = shown.pixels[1000].to_array();
        assert!(
            r.abs_diff(200) < 12 && g.abs_diff(40) < 12 && b.abs_diff(40) < 12,
            "{r} {g} {b}"
        );
    }
}
