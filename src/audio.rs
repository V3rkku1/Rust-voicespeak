use crate::net::Out;
use cpal::{
    BufferSize, ErrorKind, FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig,
    SupportedBufferSize, SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use nnnoiseless::DenoiseState;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio_tungstenite::tungstenite::Message;
use voicespeak::VOICE;

const RATE: usize = 48_000;
/// 20 ms, the usual Opus frame.
const FRAME: usize = RATE / 50;
/// Buffered before playback starts, to ride out uneven arrival. Grows while a connection is unsteady.
const MIN_LEAD: usize = FRAME * 2;
const MAX_LEAD: usize = FRAME * 8;
const MAX_LAG: usize = FRAME * 12;
/// How often, in packets, the delay of a steady connection is cut back. This is 2 s.
const REVIEW: u32 = 100;
/// Quieter than this is not sent, once it has lasted `HOLD` frames.
const SILENCE: f32 = 0.0008;
const HOLD: u32 = 20;

struct Speaker {
    decoder: opus::Decoder,
    buffer: VecDeque<f32>,
    playing: bool,
    loud: Option<Instant>,
    lead: usize,
    /// The sender went quiet, so nothing more comes for now.
    ended: bool,
    /// When the buffer ran dry although more should have come.
    dry: Option<Instant>,
    /// Packets since the last review, and the least that was buffered since.
    packets: u32,
    least: usize,
}

impl Speaker {
    /// Finds the shortest delay that still plays without gaps.
    fn adapt(&mut self) {
        // A long gap is a lost connection, which no reasonable delay would hide.
        if self
            .dry
            .take()
            .is_some_and(|d| d.elapsed() < Duration::from_millis(300))
        {
            self.lead = (self.lead + FRAME).min(MAX_LEAD);
            (self.packets, self.least) = (0, usize::MAX);
        }
        self.packets += 1;
        if self.packets < REVIEW {
            return;
        }
        // Whatever never got used only adds delay.
        if self.least > FRAME * 2 {
            self.buffer
                .drain(..(self.least - FRAME).min(self.buffer.len()));
            self.lead = (self.lead - FRAME).max(MIN_LEAD);
        }
        (self.packets, self.least) = (0, usize::MAX);
    }
}

#[derive(Default)]
struct AtomicF32(AtomicU32);

impl AtomicF32 {
    fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Relaxed))
    }
    fn set(&self, value: f32) {
        self.0.store(value.to_bits(), Relaxed);
    }
}

/// Live controls shared between the UI and the audio threads.
#[derive(Default)]
pub struct Controls {
    pub muted: AtomicBool,
    pub deaf: AtomicBool,
    pub denoise: AtomicBool,
    /// Transmit only while the push-to-talk key is down.
    pub push_to_talk: AtomicBool,
    /// The key as seen system-wide, and as seen by our own window.
    pub talk_global: AtomicBool,
    pub talk_focused: AtomicBool,
    /// Set when a device stopped working, for example because it was unplugged.
    pub failed: AtomicBool,
    /// Bits per second.
    pub bitrate: AtomicU32,
    gain: AtomicF32,
    volume: AtomicF32,
    /// Loudness of the microphone after gain, 0 to 1.
    level: AtomicF32,
}

impl Controls {
    pub fn set_levels(&self, gain: f32, volume: f32) {
        self.gain.set(gain);
        self.volume.set(volume);
    }
    pub fn level(&self) -> f32 {
        self.level.get()
    }
    fn on_error(self: Arc<Self>) -> impl FnMut(cpal::Error) {
        move |e| {
            // The stream keeps running after these.
            if !matches!(
                e.kind(),
                ErrorKind::Xrun | ErrorKind::RealtimeDenied | ErrorKind::DeviceChanged
            ) {
                self.failed.store(true, Relaxed);
            }
        }
    }
    /// Turned off by the user, as others see it.
    pub fn off(&self) -> bool {
        self.muted.load(Relaxed) || self.deaf.load(Relaxed)
    }
    /// Not transmitting right now.
    pub fn silent(&self) -> bool {
        let talk = self.talk_global.load(Relaxed) || self.talk_focused.load(Relaxed);
        self.off() || (self.push_to_talk.load(Relaxed) && !talk)
    }
}

/// Decodes everyone's voice and mixes it into one 48 kHz mono signal.
#[derive(Default)]
pub struct Mixer {
    speakers: Mutex<HashMap<u32, Speaker>>,
    /// Personal volume of people the user has adjusted.
    volumes: Mutex<HashMap<u32, f32>>,
    chime: Mutex<VecDeque<f32>>,
}

fn loudness(samples: &[f32]) -> f32 {
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
}

/// Louder than this counts as speaking.
pub const SPEAKING: f32 = 0.01;

impl Mixer {
    /// Forgets everyone else, and admits only these people.
    pub fn keep(&self, ids: &[u32]) {
        let mut speakers = self.speakers.lock().unwrap();
        speakers.retain(|id, _| ids.contains(id));
        for id in ids {
            if !speakers.contains_key(id)
                && let Ok(decoder) = opus::Decoder::new(RATE as u32, opus::Channels::Mono)
            {
                speakers.insert(
                    *id,
                    Speaker {
                        decoder,
                        buffer: VecDeque::new(),
                        playing: false,
                        loud: None,
                        lead: MIN_LEAD,
                        ended: false,
                        dry: None,
                        packets: 0,
                        least: usize::MAX,
                    },
                );
            }
        }
    }

    pub fn push(&self, id: u32, packet: &[u8]) {
        let mut speakers = self.speakers.lock().unwrap();
        let Some(s) = speakers.get_mut(&id) else {
            return;
        };
        s.ended = packet.is_empty();
        if s.ended {
            return;
        }
        let mut pcm = [0.0; FRAME * 6];
        let Ok(n) = s.decoder.decode_float(packet, &mut pcm, false) else {
            return;
        };
        if loudness(&pcm[..n]) > SPEAKING {
            s.loud = Some(Instant::now());
        }
        s.buffer.extend(&pcm[..n]);
        if s.buffer.len() > MAX_LAG {
            s.buffer.drain(..s.buffer.len() - s.lead);
        }
        s.adapt();
    }

    pub fn speaking(&self, id: u32) -> bool {
        let loud = self.speakers.lock().unwrap().get(&id).and_then(|s| s.loud);
        loud.is_some_and(|t| t.elapsed() < Duration::from_millis(300))
    }

    pub fn volume(&self, id: u32) -> f32 {
        self.volumes
            .lock()
            .unwrap()
            .get(&id)
            .copied()
            .unwrap_or(1.0)
    }

    pub fn set_volume(&self, id: u32, volume: f32) {
        self.volumes.lock().unwrap().insert(id, volume);
    }

    fn mix(&self, out: &mut [f32]) {
        out.fill(0.0);
        for (id, s) in self.speakers.lock().unwrap().iter_mut() {
            let volume = self.volume(*id);
            s.playing |= s.buffer.len() >= s.lead || s.ended && !s.buffer.is_empty();
            if !s.playing {
                continue;
            }
            for o in out.iter_mut() {
                let Some(sample) = s.buffer.pop_front() else {
                    s.playing = false;
                    s.dry = (!s.ended).then(Instant::now);
                    break;
                };
                *o += sample * volume;
            }
            s.least = s.least.min(s.buffer.len());
        }
        let mut chime = self.chime.lock().unwrap();
        for (o, sample) in out.iter_mut().zip(std::iter::from_fn(|| chime.pop_front())) {
            *o += sample;
        }
    }
}

// shortcut: linear interpolation, use a sinc resampler if devices that are not 48 kHz sound dull.
struct Resampler {
    step: f64,
    pos: f64,
    a: f32,
    b: f32,
}

impl Resampler {
    fn new(from: usize, to: usize) -> Self {
        Self {
            step: from as f64 / to as f64,
            pos: 1.0,
            a: 0.0,
            b: 0.0,
        }
    }

    /// Next output sample, or `None` when `pull` runs dry; it then continues on the next call.
    fn next(&mut self, mut pull: impl FnMut() -> Option<f32>) -> Option<f32> {
        while self.pos >= 1.0 {
            let sample = pull()?;
            (self.a, self.b) = (self.b, sample);
            self.pos -= 1.0;
        }
        let out = self.a + (self.b - self.a) * self.pos as f32;
        self.pos += self.step;
        Some(out)
    }
}

pub type Error = Box<dyn std::error::Error>;

macro_rules! for_format {
    ($format:expr, $f:ident($($arg:expr),*)) => {
        match $format {
            SampleFormat::F32 => $f::<f32>($($arg),*),
            SampleFormat::I16 => $f::<i16>($($arg),*),
            SampleFormat::I32 => $f::<i32>($($arg),*),
            SampleFormat::U16 => $f::<u16>($($arg),*),
            other => Err(format!("Unsupported audio format {other}").into()),
        }
    };
}

/// A running microphone or speaker, closed when dropped.
pub struct Running(Option<Stream>);

impl Drop for Running {
    // Closing a stream whose sound server died can block forever, so never do it on the UI thread.
    fn drop(&mut self) {
        let stream = self.0.take();
        std::thread::spawn(move || drop(stream));
    }
}

/// Names of the microphones, then of the speakers.
pub fn devices() -> [Vec<String>; 2] {
    let host = cpal::default_host();
    [
        host.input_devices().map(names).unwrap_or_default(),
        host.output_devices().map(names).unwrap_or_default(),
    ]
}

fn names(devices: impl Iterator<Item = cpal::Device>) -> Vec<String> {
    let mut names: Vec<_> = devices.filter_map(|d| name(&d)).collect();
    names.sort();
    names.dedup();
    names
}

fn name(device: &cpal::Device) -> Option<String> {
    Some(device.description().ok()?.name().to_string())
}

/// Opens the named microphone, or the default one when it is unset or unplugged. Without `out` it only measures.
/// Sounds, as the pitches of their notes.
pub const MESSAGE: &[f32] = &[660.0, 880.0];
pub const MENTION: &[f32] = &[880.0, 1175.0, 880.0, 1175.0];
pub const JOIN: &[f32] = &[523.0, 784.0];
pub const LEAVE: &[f32] = &[784.0, 523.0];

const NOTE: usize = RATE / 10;

/// Plays a sound, unless one is playing.
pub fn chime(notes: &'static [f32], speakers: Option<String>, volume: f32) {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Relaxed) {
        return;
    }
    let note = |pitch: &f32| {
        let step = pitch * std::f32::consts::TAU / RATE as f32;
        (0..NOTE).map(move |i| {
            let fade = (i as f32 / 100.0).min(1.0) * (1.0 - i as f32 / NOTE as f32);
            (i as f32 * step).sin() * fade * 0.15
        })
    };
    let mixer = Mixer::default();
    // Some devices swallow the first moment.
    let pause = std::iter::repeat_n(0.0, NOTE / 2);
    mixer
        .chime
        .lock()
        .unwrap()
        .extend(pause.chain(notes.iter().flat_map(note)));
    std::thread::spawn(move || {
        let controls = Controls::default();
        controls.set_levels(1.0, volume);
        // A sound that cannot be played is nothing to bother anyone with.
        if let Ok(_speakers) = open_speakers(&speakers, Arc::new(mixer), Arc::new(controls)) {
            std::thread::sleep(Duration::from_millis(100 * notes.len() as u64 + 400));
        }
        BUSY.store(false, Relaxed);
    });
}

pub fn open_mic(
    chosen: &Option<String>,
    out: Option<Out>,
    controls: Arc<Controls>,
) -> Result<Running, Error> {
    let host = cpal::default_host();
    let named = chosen.as_ref().and_then(|c| {
        host.input_devices()
            .ok()?
            .find(|d| name(d).as_ref() == Some(c))
    });
    let device = named
        .or_else(|| host.default_input_device())
        .ok_or("No microphone found")?;
    let config = device.default_input_config()?;
    let stream = for_format!(
        config.sample_format(),
        record(&device, config, out, controls)
    )?;
    stream.play()?;
    Ok(Running(Some(stream)))
}

pub fn open_speakers(
    chosen: &Option<String>,
    mixer: Arc<Mixer>,
    controls: Arc<Controls>,
) -> Result<Running, Error> {
    let host = cpal::default_host();
    let named = chosen.as_ref().and_then(|c| {
        host.output_devices()
            .ok()?
            .find(|d| name(d).as_ref() == Some(c))
    });
    let device = named
        .or_else(|| host.default_output_device())
        .ok_or("No speakers found")?;
    let config = device.default_output_config()?;
    let stream = for_format!(
        config.sample_format(),
        play(&device, config, mixer, controls)
    )?;
    stream.play()?;
    Ok(Running(Some(stream)))
}

/// Asks for blocks of 10 ms where the device allows it. Some systems default to ten times that.
fn low_latency(config: &SupportedStreamConfig) -> StreamConfig {
    let block = config.sample_rate() / 100;
    let mut wanted: StreamConfig = (*config).into();
    if let SupportedBufferSize::Range { min, max } = *config.buffer_size()
        && (min..=max).contains(&block)
    {
        wanted.buffer_size = BufferSize::Fixed(block);
    }
    wanted
}

fn suppress_noise(state: &mut DenoiseState, frame: &mut [f32]) {
    for part in frame.as_chunks_mut::<{ DenoiseState::FRAME_SIZE }>().0 {
        // RNNoise works on samples in the 16-bit range.
        let noisy: Vec<f32> = part.iter().map(|s| s * 32768.0).collect();
        state.process_frame(&mut part[..], &noisy);
        part.iter_mut().for_each(|s| *s /= 32768.0);
    }
}

// shortcut: no echo cancellation, so speakers feed back into the microphone; add WebRTC's AEC when headphones are not enough.
fn record<T: SizedSample>(
    device: &cpal::Device,
    config: SupportedStreamConfig,
    out: Option<Out>,
    controls: Arc<Controls>,
) -> Result<Stream, Error>
where
    f32: FromSample<T>,
{
    let mut encoder =
        opus::Encoder::new(RATE as u32, opus::Channels::Mono, opus::Application::Voip)?;
    let channels = config.channels() as usize;
    let mut resampler = Resampler::new(config.sample_rate() as usize, RATE);
    let mut frame = Vec::with_capacity(FRAME);
    let mut denoiser = DenoiseState::new();
    let (mut bitrate, mut quiet, mut sending) = (0, 0, false);
    let on_error = controls.clone().on_error();
    let on_audio = move |data: &[T], _: &_| {
        let mut input = data
            .chunks(channels)
            .map(|c| c.iter().map(|s| f32::from_sample(*s)).sum::<f32>() / channels as f32);
        while let Some(sample) = resampler.next(|| input.next()) {
            frame.push(sample);
            if frame.len() < FRAME {
                continue;
            }
            if controls.denoise.load(Relaxed) {
                suppress_noise(&mut denoiser, &mut frame);
            }
            let gain = controls.gain.get();
            frame
                .iter_mut()
                .for_each(|s| *s = (*s * gain).clamp(-1.0, 1.0));
            controls.level.set(loudness(&frame));
            let wanted = controls.bitrate.load(Relaxed);
            if wanted != bitrate
                && encoder
                    .set_bitrate(opus::Bitrate::Bits(wanted as i32))
                    .is_ok()
            {
                bitrate = wanted;
            }
            quiet = if loudness(&frame) > SILENCE {
                0
            } else {
                quiet + 1
            };
            let send = !controls.silent() && quiet < HOLD;
            // An empty packet tells that this is a pause, not a slow connection.
            let ending = std::mem::replace(&mut sending, send) && !send;
            // On a stalled uplink drop voice instead of sending it late.
            if let Some(out) = &out
                && (send || ending)
                && out.max_capacity() - out.capacity() < 50
                && let Ok(packet) = encoder.encode_vec_float(&frame, 1000)
            {
                let packet = if send { &packet[..] } else { &[] };
                let _ = out.try_send(Message::binary([&[VOICE], packet].concat()));
            }
            frame.clear();
        }
    };
    Ok(device.build_input_stream(low_latency(&config), on_audio, on_error, None)?)
}

fn play<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: SupportedStreamConfig,
    mixer: Arc<Mixer>,
    controls: Arc<Controls>,
) -> Result<Stream, Error> {
    let channels = config.channels() as usize;
    let mut resampler = Resampler::new(RATE, config.sample_rate() as usize);
    let mut block = [0.0; FRAME / 4];
    let mut used = block.len();
    let on_error = controls.clone().on_error();
    let on_audio = move |data: &mut [T], _: &_| {
        let volume = if controls.deaf.load(Relaxed) {
            0.0
        } else {
            controls.volume.get()
        };
        for out in data.chunks_mut(channels) {
            let sample = resampler.next(|| {
                if used == block.len() {
                    mixer.mix(&mut block);
                    used = 0;
                }
                used += 1;
                Some(block[used - 1])
            });
            out.fill(T::from_sample(
                (sample.unwrap_or(0.0) * volume).clamp(-1.0, 1.0),
            ));
        }
    };
    Ok(device.build_output_stream(low_latency(&config), on_audio, on_error, None)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_keeps_pitch_across_calls() {
        let mut r = Resampler::new(44_100, 48_000);
        let mut input = (0..44_100).map(|i| i as f32);
        let mut out = vec![];
        for _ in 0..100 {
            let mut chunk = input.by_ref().take(441);
            while let Some(s) = r.next(|| chunk.next()) {
                out.push(s);
            }
        }
        assert!(out.len().abs_diff(48_000) < 3);
        assert!(
            out[10..]
                .windows(2)
                .all(|w| (w[1] - w[0] - 0.91875).abs() < 0.01),
            "ramp stays even"
        );
    }

    #[test]
    fn fan_noise_is_suppressed() {
        let mut state = DenoiseState::new();
        let (mut seed, mut low) = (1u32, 0.0);
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            low = low * 0.9 + (seed as f32 / u32::MAX as f32 - 0.5) * 0.05;
            low
        };
        let mut frame = vec![0.0; FRAME];
        let mut before = 0.0;
        for _ in 0..200 {
            frame.fill_with(&mut noise);
            before = loudness(&frame);
            suppress_noise(&mut state, &mut frame);
        }
        assert!(
            before > SPEAKING && loudness(&frame) < before / 30.0,
            "{before} became {}",
            loudness(&frame)
        );
    }

    #[test]
    fn delay_follows_the_connection() {
        let mixer = Mixer::default();
        mixer.keep(&[1]);
        let mut encoder =
            opus::Encoder::new(48_000, opus::Channels::Mono, opus::Application::Voip).unwrap();
        let packet = encoder.encode_vec_float(&[0.1; FRAME], 1000).unwrap();
        let lead = || mixer.speakers.lock().unwrap()[&1].lead;
        let buffered = || mixer.speakers.lock().unwrap()[&1].buffer.len();
        let mut out = [0.0; FRAME];
        // Short words with pauses are not a bad connection.
        for _ in 0..5 {
            (0..3).for_each(|_| mixer.push(1, &packet));
            mixer.push(1, &[]);
            (0..5).for_each(|_| mixer.mix(&mut out));
        }
        assert!(lead() == MIN_LEAD && buffered() == 0);
        // Two packets at a time with nothing in between: every second frame is late.
        for _ in 0..3 {
            mixer.push(1, &packet);
            mixer.push(1, &packet);
            (0..3).for_each(|_| mixer.mix(&mut out));
        }
        assert!(lead() > MIN_LEAD, "an unsteady connection gets more room");
        (0..10).for_each(|_| mixer.push(1, &packet));
        for _ in 0..REVIEW * 10 {
            mixer.push(1, &packet);
            mixer.mix(&mut out);
        }
        assert!(
            lead() == MIN_LEAD && buffered() <= FRAME * 3,
            "a steady one loses the delay"
        );
    }

    #[test]
    fn mixer_plays_only_admitted_people() {
        let mixer = Mixer::default();
        mixer.keep(&[1]);
        let mut encoder =
            opus::Encoder::new(48_000, opus::Channels::Mono, opus::Application::Voip).unwrap();
        for f in 0..5 {
            let tone: Vec<f32> = (0..FRAME)
                .map(|i| ((f * FRAME + i) as f32 * 0.05).sin() * 0.5)
                .collect();
            let packet = encoder.encode_vec_float(&tone, 1000).unwrap();
            mixer.push(1, &packet);
            mixer.push(2, &packet);
        }
        assert!(mixer.speaking(1) && !mixer.speaking(2));
        let mut out = [0.0; MIN_LEAD];
        mixer.mix(&mut out);
        assert!(loudness(&out) > SPEAKING);
        mixer.set_volume(1, 0.0);
        mixer.push(1, &encoder.encode_vec_float(&[0.5; FRAME], 1000).unwrap());
        mixer.mix(&mut out);
        assert_eq!(loudness(&out), 0.0);
    }
}
