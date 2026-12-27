//! Sound in files: voice messages, sounds of the server, and music that people send.
// Skipped: a format of its own. Ogg Opus is what other programs know, and the codec is here already.
use crate::{
    audio::{self, Controls, Error, FRAME, Mixer, RATE, Resampler, Running},
    files::Files,
    net::Out,
};
use ogg::{PacketReader, PacketWriteEndInfo, PacketWriter};
use std::{
    io::Cursor,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
    time::Duration,
};
use symphonia::core::{
    formats::{TrackType, probe::Hint},
    io::MediaSourceStream,
};
use voicespeak::VOICE;

/// How long a sound of the server can be.
pub const MAX_SOUND: usize = RATE * 5;
/// Longer files and voice messages are cut off here.
// shortcut: a playing file is in memory as a whole, 11 MB a minute, read it piece by piece if people send long music.
const MAX_CLIP: usize = RATE * 600;

const SOUNDS: [&str; 5] = [".ogg", ".opus", ".mp3", ".wav", ".oga"];

pub fn is_sound(name: &str) -> bool {
    let name = name.to_lowercase();
    SOUNDS.iter().any(|end| name.ends_with(end))
}

/// 48 kHz mono samples of a sound file, `most` at most.
pub fn decode(data: &[u8], most: usize) -> Option<Vec<f32>> {
    let mut samples = match data.get(28..36) == Some(b"OpusHead") {
        true => decode_opus(data, most)?,
        false => decode_other(data, most)?,
    };
    samples.truncate(most);
    samples.iter_mut().for_each(|s| *s = audio::clean(*s));
    (!samples.is_empty()).then_some(samples)
}

fn decode_opus(data: &[u8], most: usize) -> Option<Vec<f32>> {
    let mut packets = PacketReader::new(Cursor::new(data));
    let head = packets.read_packet().ok()??.data;
    let skip = u16::from_le_bytes([*head.get(10)?, *head.get(11)?]) as usize;
    // The title and such.
    packets.read_packet().ok()??;
    let mut decoder = opus::Decoder::new(RATE as u32, opus::Channels::Mono).ok()?;
    let (mut samples, mut pcm) = (vec![], [0.0; FRAME * 6]);
    while samples.len() < most + skip
        && let Ok(Some(packet)) = packets.read_packet()
    {
        let n = decoder.decode_float(&packet.data, &mut pcm, false).ok()?;
        samples.extend(&pcm[..n]);
    }
    samples.drain(..skip.min(samples.len()));
    Some(samples)
}

fn decode_other(data: &[u8], most: usize) -> Option<Vec<f32>> {
    let source = MediaSourceStream::new(Box::new(Cursor::new(data.to_vec())), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(&Hint::new(), source, Default::default(), Default::default())
        .ok()?;
    let track = format.default_track(TrackType::Audio)?;
    let (id, codec) = (track.id, track.codec_params.as_ref()?.audio()?);
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(codec, &Default::default())
        .ok()?;
    let mut resampler = None;
    let (mut samples, mut piece) = (vec![], vec![]);
    while samples.len() < most
        && let Ok(Some(packet)) = format.next_packet()
    {
        if packet.track_id != id {
            continue;
        }
        // Broken pieces are left out.
        let Ok(decoded) = decoder.decode(&packet) else {
            continue;
        };
        let (rate, channels) = (decoded.spec().rate(), decoded.spec().channels().count());
        // A rate far from any real one would fill the memory.
        if !(4_000..=400_000).contains(&rate) || channels == 0 {
            return None;
        }
        piece.clear();
        decoded.copy_to_vec_interleaved::<f32>(&mut piece);
        let mut input = piece
            .chunks(channels)
            .map(|c| c.iter().sum::<f32>() / channels as f32);
        let resampler = resampler.get_or_insert_with(|| Resampler::new(rate as usize, RATE));
        while let Some(sample) = resampler.next(|| input.next()) {
            samples.push(sample);
        }
    }
    Some(samples)
}

/// Puts frames of 20 ms into a file.
pub fn to_ogg(packets: &[Vec<u8>]) -> Vec<u8> {
    /// What the encoder adds at the start.
    const SKIP: u16 = 312;
    let mut head = b"OpusHead\x01\x01".to_vec();
    head.extend(SKIP.to_le_bytes());
    head.extend((RATE as u32).to_le_bytes());
    // No gain, and mono.
    head.extend([0; 3]);
    let tags = b"OpusTags\x0a\0\0\0Voicespeak\0\0\0\0".to_vec();
    let mut file = PacketWriter::new(vec![]);
    let mut write = |data: Vec<u8>, end, time: usize| {
        let written = file.write_packet(data, 1, end, time as u64);
        written.expect("memory does not fail");
    };
    write(head, PacketWriteEndInfo::EndPage, 0);
    write(tags, PacketWriteEndInfo::EndPage, 0);
    for (i, packet) in packets.iter().enumerate() {
        let end = match i + 1 == packets.len() {
            true => PacketWriteEndInfo::EndStream,
            false => PacketWriteEndInfo::NormalPacket,
        };
        write(packet.clone(), end, (i + 1) * FRAME);
    }
    file.into_inner()
}

/// Makes a sound of the server out of any sound file, or of its start.
pub fn squeeze(data: &[u8]) -> Result<Vec<u8>, Error> {
    let mut samples = decode(data, MAX_SOUND).ok_or("This sound cannot be read. Try MP3 or WAV")?;
    // Where a longer one is cut off it would click.
    let end = samples.len().saturating_sub(FRAME);
    for (i, s) in samples[end..].iter_mut().enumerate() {
        *s *= 1.0 - i as f32 / FRAME as f32;
    }
    let (mono, music) = (opus::Channels::Mono, opus::Application::Audio);
    let mut encoder = opus::Encoder::new(RATE as u32, mono, music)?;
    encoder.set_bitrate(opus::Bitrate::Bits(96_000))?;
    let packets = samples.chunks(FRAME).map(|chunk| {
        let mut frame = [0.0; FRAME];
        frame[..chunk.len()].copy_from_slice(chunk);
        encoder.encode_vec_float(&frame, 1000)
    });
    Ok(to_ogg(&packets.collect::<Result<Vec<_>, _>>()?))
}

/// A voice message being recorded. Long pauses are left out of it.
pub struct Recorder {
    _mic: Running,
    pub controls: Arc<Controls>,
    packets: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Recorder {
    pub fn start(mic: &Option<String>, controls: &Controls) -> Result<Self, Error> {
        let (out, mut sent): (Out, _) = tokio::sync::mpsc::channel(256);
        let controls = Arc::new(controls.for_recording());
        let packets = Arc::new(Mutex::new(vec![]));
        let all = packets.clone();
        // Ends with the microphone.
        thread::spawn(move || {
            while let Some(message) = sent.blocking_recv() {
                let data = message.into_data();
                let mut all = all.lock().unwrap();
                if data.len() > 1 && data[0] == VOICE && all.len() < MAX_CLIP / FRAME {
                    all.push(data[1..].to_vec());
                }
            }
        });
        Ok(Self {
            _mic: audio::open_mic(mic, Some(out), controls.clone())?,
            controls,
            packets,
        })
    }

    pub fn seconds(&self) -> usize {
        self.packets.lock().unwrap().len() * FRAME / RATE
    }

    /// The file, or `None` if there was nothing to hear.
    pub fn finish(self) -> Option<Vec<u8>> {
        let packets = self.packets.lock().unwrap();
        (packets.len() > 10).then(|| to_ogg(&packets))
    }
}

/// Plays one file from a message, until it is dropped.
pub struct Player {
    pub file: String,
    mixer: Arc<Mixer>,
    stop: Arc<AtomicBool>,
    pub failed: Arc<AtomicBool>,
    /// The file has arrived, and starts.
    ready: Arc<AtomicBool>,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

impl Player {
    pub fn start(files: &Files, file: &str, speakers: Option<String>, volume: f32) -> Self {
        let player = Self {
            file: file.into(),
            mixer: Default::default(),
            stop: Default::default(),
            failed: Default::default(),
            ready: Default::default(),
        };
        let (mixer, stop) = (player.mixer.clone(), player.stop.clone());
        let (failed, ready) = (player.failed.clone(), player.ready.clone());
        files.load_sound(file, MAX_CLIP, move |samples| {
            let controls = Controls::default();
            controls.set_levels(1.0, volume);
            let opened = samples.and_then(|samples| {
                mixer.play(samples);
                audio::open_speakers(&speakers, mixer.clone(), Arc::new(controls)).ok()
            });
            failed.store(opened.is_none(), Relaxed);
            ready.store(true, Relaxed);
            while opened.is_some() && !stop.load(Relaxed) && !mixer.clips.lock().unwrap().is_empty()
            {
                thread::sleep(Duration::from_millis(50));
            }
        });
        player
    }

    /// Where it is and how long it is in seconds, and whether it is paused. `None` before it starts.
    pub fn state(&self) -> Option<(f32, f32, bool)> {
        let clips = self.mixer.clips.lock().unwrap();
        let clip = clips.first()?;
        let seconds = |samples| samples as f32 / RATE as f32;
        Some((seconds(clip.at), seconds(clip.samples.len()), clip.paused))
    }

    pub fn is_over(&self) -> bool {
        self.ready.load(Relaxed) && self.mixer.clips.lock().unwrap().is_empty()
    }

    pub fn pause(&self, paused: bool) {
        if let Some(clip) = self.mixer.clips.lock().unwrap().first_mut() {
            clip.paused = paused;
        }
    }

    pub fn seek(&self, seconds: f32) {
        if let Some(clip) = self.mixer.clips.lock().unwrap().first_mut() {
            let last = clip.samples.len().saturating_sub(1);
            clip.at = ((seconds * RATE as f32) as usize).min(last);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tone of 440 Hz as a WAV file.
    fn wav(rate: u32, seconds: f32) -> Vec<u8> {
        let count = (rate as f32 * seconds) as u32;
        let mut file = b"RIFF".to_vec();
        file.extend((36 + count * 2).to_le_bytes());
        file.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        file.extend(rate.to_le_bytes());
        file.extend((rate * 2).to_le_bytes());
        file.extend(b"\x02\0\x10\0data");
        file.extend((count * 2).to_le_bytes());
        for i in 0..count {
            let wave = (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin();
            file.extend(((wave * 16_000.0) as i16).to_le_bytes());
        }
        file
    }

    #[test]
    fn sounds_survive_their_file() {
        let sound = squeeze(&wav(44_100, 1.0)).unwrap();
        let samples = decode(&sound, MAX_SOUND).unwrap();
        assert!(
            samples.len().abs_diff(RATE) < FRAME * 2,
            "{}",
            samples.len()
        );
        // The tone goes up through zero 440 times a second.
        let ups = samples.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0);
        assert!(ups.count().abs_diff(440) < 15);
        let long = decode(&squeeze(&wav(8_000, 9.0)).unwrap(), usize::MAX / 2).unwrap();
        assert!(long.len().abs_diff(MAX_SOUND) < FRAME * 2, "only the start");
        assert!(squeeze(b"not a sound at all, but long enough").is_err());
        assert!(decode(&sound[..40], MAX_SOUND).is_none());
        // 32-bit floating point numbers, all of them NaN.
        let mut odd = wav(48_000, 0.5);
        (odd[20], odd[34]) = (3, 32);
        (odd[32], odd[29]) = (4, 0xee);
        odd[30] = 2;
        odd[44..].fill(0xff);
        assert_eq!(decode(&odd, 100).unwrap(), [0.0; 100]);
        assert!(is_sound("Horn.MP3") && !is_sound("mp3"));
    }
}
