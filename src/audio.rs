use crate::net::Out;
use cpal::{
    FromSample, Sample, SampleFormat, SizedSample, Stream, SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio_tungstenite::tungstenite::Message;
use voicespeak::VOICE;

const RATE: usize = 48_000;
/// 20 ms, the usual Opus frame.
const FRAME: usize = RATE / 50;
/// Buffered before playback starts, to ride out uneven arrival.
const LEAD: usize = FRAME * 3;
const MAX_LAG: usize = FRAME * 12;

struct Speaker {
    decoder: opus::Decoder,
    buffer: VecDeque<f32>,
    playing: bool,
    loud: Option<Instant>,
}

/// Decodes everyone's voice and mixes it into one 48 kHz mono signal.
#[derive(Default)]
pub struct Mixer(Mutex<HashMap<u32, Speaker>>);

fn is_loud(samples: &[f32]) -> bool {
    samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32 > 0.0001
}

impl Mixer {
    /// Forgets everyone else, and admits only these people.
    pub fn keep(&self, ids: &[u32]) {
        let mut speakers = self.0.lock().unwrap();
        speakers.retain(|id, _| ids.contains(id));
        for id in ids {
            if !speakers.contains_key(id)
                && let Ok(decoder) = opus::Decoder::new(RATE as u32, opus::Channels::Mono)
            {
                speakers.insert(*id, Speaker { decoder, buffer: VecDeque::new(), playing: false, loud: None });
            }
        }
    }

    pub fn push(&self, id: u32, packet: &[u8]) {
        let mut speakers = self.0.lock().unwrap();
        let Some(s) = speakers.get_mut(&id) else { return };
        let mut pcm = [0.0; FRAME * 6];
        let Ok(n) = s.decoder.decode_float(packet, &mut pcm, false) else { return };
        if is_loud(&pcm[..n]) {
            s.loud = Some(Instant::now());
        }
        s.buffer.extend(&pcm[..n]);
        if s.buffer.len() > MAX_LAG {
            s.buffer.drain(..s.buffer.len() - LEAD);
        }
    }

    pub fn speaking(&self, id: u32) -> bool {
        let loud = self.0.lock().unwrap().get(&id).and_then(|s| s.loud);
        loud.is_some_and(|t| t.elapsed() < Duration::from_millis(300))
    }

    fn mix(&self, out: &mut [f32]) {
        out.fill(0.0);
        for s in self.0.lock().unwrap().values_mut() {
            s.playing |= s.buffer.len() >= LEAD;
            if !s.playing {
                continue;
            }
            for o in out.iter_mut() {
                let Some(sample) = s.buffer.pop_front() else {
                    s.playing = false;
                    break;
                };
                *o += sample;
            }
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
        Self { step: from as f64 / to as f64, pos: 1.0, a: 0.0, b: 0.0 }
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

/// Microphone and speakers, open for as long as this lives.
pub struct Call {
    _streams: [Stream; 2],
    pub muted: Arc<AtomicBool>,
}

type Error = Box<dyn std::error::Error>;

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

impl Call {
    pub fn start(out: Out, mixer: Arc<Mixer>) -> Result<Self, Error> {
        let host = cpal::default_host();
        let mic = host.default_input_device().ok_or("No microphone found")?;
        let speakers = host.default_output_device().ok_or("No speakers found")?;
        let muted = Arc::new(AtomicBool::new(false));
        let mic_config = mic.default_input_config()?;
        let speaker_config = speakers.default_output_config()?;
        let input = for_format!(mic_config.sample_format(), record(&mic, mic_config, out, muted.clone()))?;
        let output = for_format!(speaker_config.sample_format(), play(&speakers, speaker_config, mixer))?;
        input.play()?;
        output.play()?;
        Ok(Self { _streams: [input, output], muted })
    }
}

// shortcut: no echo cancellation, so speakers feed back into the microphone; add WebRTC's AEC when headphones are not enough.
fn record<T: SizedSample>(
    device: &cpal::Device,
    config: SupportedStreamConfig,
    out: Out,
    muted: Arc<AtomicBool>,
) -> Result<Stream, Error>
where
    f32: FromSample<T>,
{
    let mut encoder = opus::Encoder::new(RATE as u32, opus::Channels::Mono, opus::Application::Voip)?;
    let channels = config.channels() as usize;
    let mut resampler = Resampler::new(config.sample_rate() as usize, RATE);
    let mut frame = Vec::with_capacity(FRAME);
    let on_audio = move |data: &[T], _: &_| {
        let mut input = data.chunks(channels).map(|c| c.iter().map(|s| f32::from_sample(*s)).sum::<f32>() / channels as f32);
        while let Some(sample) = resampler.next(|| input.next()) {
            frame.push(sample);
            if frame.len() < FRAME {
                continue;
            }
            // On a stalled uplink drop voice instead of sending it late.
            let backlog = out.max_capacity() - out.capacity();
            if !muted.load(Relaxed)
                && backlog < 50
                && let Ok(packet) = encoder.encode_vec_float(&frame, 1000)
            {
                let _ = out.try_send(Message::binary([&[VOICE], &packet[..]].concat()));
            }
            frame.clear();
        }
    };
    Ok(device.build_input_stream(config.into(), on_audio, |e| eprintln!("Microphone: {e}"), None)?)
}

fn play<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: SupportedStreamConfig,
    mixer: Arc<Mixer>,
) -> Result<Stream, Error> {
    let channels = config.channels() as usize;
    let mut resampler = Resampler::new(RATE, config.sample_rate() as usize);
    let mut block = [0.0; FRAME / 4];
    let mut used = block.len();
    let on_audio = move |data: &mut [T], _: &_| {
        for out in data.chunks_mut(channels) {
            let sample = resampler.next(|| {
                if used == block.len() {
                    mixer.mix(&mut block);
                    used = 0;
                }
                used += 1;
                Some(block[used - 1])
            });
            out.fill(T::from_sample(sample.unwrap_or(0.0).clamp(-1.0, 1.0)));
        }
    };
    Ok(device.build_output_stream(config.into(), on_audio, |e| eprintln!("Speakers: {e}"), None)?)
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
        assert!(out[10..].windows(2).all(|w| (w[1] - w[0] - 0.91875).abs() < 0.01), "ramp stays even");
    }

    #[test]
    fn mixer_plays_only_admitted_people() {
        let mixer = Mixer::default();
        mixer.keep(&[1]);
        let mut encoder = opus::Encoder::new(48_000, opus::Channels::Mono, opus::Application::Voip).unwrap();
        for f in 0..5 {
            let tone: Vec<f32> = (0..FRAME).map(|i| ((f * FRAME + i) as f32 * 0.05).sin() * 0.5).collect();
            let packet = encoder.encode_vec_float(&tone, 1000).unwrap();
            mixer.push(1, &packet);
            mixer.push(2, &packet);
        }
        assert!(mixer.speaking(1) && !mixer.speaking(2));
        let mut out = [0.0; LEAD];
        mixer.mix(&mut out);
        assert!(is_loud(&out));
        mixer.keep(&[]);
        mixer.mix(&mut out);
        assert!(!is_loud(&out));
    }
}
