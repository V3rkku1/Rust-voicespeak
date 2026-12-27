//! The sound of this computer, for sharing it together with a screen.
use crate::audio::Error;
use std::sync::atomic::AtomicBool;

// Skipped: Linux and macOS. Their loopback contains the call too, so everyone would hear themselves.
pub const SUPPORTED: bool = cfg!(windows);

/// Hands over 48 kHz mono samples of everything that plays, except for this app, until told to stop. An empty piece
/// means that nothing plays for now. Needs Windows 10 version 2004.
#[cfg(windows)]
pub fn capture(stop: &AtomicBool, mut heard: impl FnMut(&[f32])) -> Result<(), Error> {
    use std::{collections::VecDeque, sync::atomic::Ordering::Relaxed};
    use wasapi::{AudioClient, Direction, SampleType, StreamMode, WaveFormat, initialize_mta};

    initialize_mta().ok()?;
    let format = WaveFormat::new(32, 32, SampleType::Float, 48_000, 2, None);
    // Leaving this app out keeps friends from hearing themselves.
    let mut client = AudioClient::new_application_loopback_client(std::process::id(), false)?;
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: 0,
    };
    client.initialize_client(&format, Direction::Capture, mode, None)?;
    let event = client.set_get_eventhandle()?;
    let packets = client.get_audiocaptureclient()?;
    client.start_stream()?;
    let (mut bytes, mut samples) = (VecDeque::new(), vec![]);
    while !stop.load(Relaxed) {
        // Nothing arrives while nothing plays.
        if event.wait_for_event(100).is_err() {
            heard(&[]);
            continue;
        }
        while packets.get_next_packet_size()?.unwrap_or(0) > 0 {
            packets.read_from_device_to_deque(&mut bytes)?;
        }
        samples.clear();
        for frame in bytes.make_contiguous().as_chunks::<8>().0 {
            let [a, b, c, d, e, f, g, h] = *frame;
            samples
                .push((f32::from_le_bytes([a, b, c, d]) + f32::from_le_bytes([e, f, g, h])) / 2.0);
        }
        bytes.clear();
        if !samples.is_empty() {
            heard(&samples);
        }
    }
    client.stop_stream()?;
    Ok(())
}

#[cfg(not(windows))]
pub fn capture(_: &AtomicBool, _: impl FnMut(&[f32])) -> Result<(), Error> {
    Err("Sharing sound works only on Windows".into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::{sync::Arc, thread, time::Duration};

    #[test]
    #[ignore = "needs the Windows audio service, see release.yml"]
    fn records_until_stopped() {
        let stop = Arc::new(AtomicBool::new(false));
        let stopper = stop.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(2));
            stopper.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let (mut pieces, mut samples, mut loudest) = (0, 0, 0f32);
        capture(&stop, |piece| {
            pieces += 1;
            samples += piece.len();
            loudest = piece.iter().fold(loudest, |l, s| l.max(s.abs()));
        })
        .unwrap();
        println!("{pieces} pieces, {samples} samples, loudest {loudest}");
        assert!(pieces > 5, "it reports silence too");
    }
}
