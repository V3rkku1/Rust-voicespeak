//! Encodes and decodes screens on the graphics card, and reads cameras, by running FFmpeg.
// Skipped: talking to each vendor's encoder directly. FFmpeg covers NVIDIA, AMD, Intel and Apple with one set of pipes.
use crate::host::{fetch, no_window};
use eframe::egui::{Color32, ColorImage};
use image::RgbaImage;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::{
    error::Error,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        mpsc::{Receiver, RecvTimeoutError, sync_channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Clone)]
pub enum State {
    Missing,
    /// What is happening.
    Busy(&'static str),
    /// FFmpeg, and the encoder that works with this graphics card.
    Ready(PathBuf, Option<&'static str>),
    Failed(String),
}

static STATE: Mutex<State> = Mutex::new(State::Missing);
/// Whether the user wants it.
pub static WANTED: AtomicBool = AtomicBool::new(true);

/// Best first. The first one that works is used.
const ENCODERS: &[&str] = if cfg!(windows) {
    &["h264_nvenc", "h264_amf", "h264_qsv"]
} else if cfg!(target_os = "macos") {
    &["h264_videotoolbox"]
} else {
    &["h264_nvenc", "h264_vaapi", "h264_qsv"]
};

/// The build to download. Homebrew has the one for macOS.
const BUILD: Option<&str> = if cfg!(all(windows, target_arch = "x86_64")) {
    Some("ffmpeg-master-latest-win64-lgpl.zip")
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("ffmpeg-master-latest-linux64-lgpl.tar.xz")
} else {
    None
};

pub fn state() -> State {
    STATE.lock().unwrap().clone()
}

fn set(state: State, repaint: &impl Fn()) {
    *STATE.lock().unwrap() = state;
    repaint();
}

fn ready() -> Option<(PathBuf, Option<&'static str>)> {
    match state() {
        State::Ready(program, encoder) if WANTED.load(Relaxed) => Some((program, encoder)),
        _ => None,
    }
}

/// Looks for FFmpeg and a working encoder, and downloads it if `download` is set. Runs in the background.
pub fn prepare(dir: PathBuf, download: bool, repaint: impl Fn() + Send + 'static) {
    set(State::Busy("Looking for FFmpeg"), &repaint);
    thread::spawn(move || {
        let mut found = find(&dir);
        if found.is_none() && download {
            set(State::Busy("Downloading FFmpeg"), &repaint);
            if let Err(e) = install(&dir) {
                return set(
                    State::Failed(format!("Could not get FFmpeg: {e}")),
                    &repaint,
                );
            }
            found = find(&dir);
            if found.is_none() {
                return set(State::Failed("FFmpeg does not start here".into()), &repaint);
            }
        }
        let Some(program) = found else {
            return set(State::Missing, &repaint);
        };
        set(State::Busy("Testing the graphics card"), &repaint);
        let encoder = ENCODERS.iter().copied().find(|e| works(&program, e));
        set(State::Ready(program, encoder), &repaint);
    });
}

fn find(dir: &Path) -> Option<PathBuf> {
    let own = dir.join(if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    });
    // Apps on macOS do not get the PATH of a terminal.
    let places = [own, "ffmpeg".into(), "/opt/homebrew/bin/ffmpeg".into()];
    places.into_iter().find(|program| {
        let mut check = command(program, &["-version"]);
        check.stdin(Stdio::null()).stdout(Stdio::null());
        check.status().is_ok_and(|s| s.success())
    })
}

fn install(dir: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    let build = BUILD.ok_or("install it with: brew install ffmpeg")?;
    let data = fetch(&format!(
        "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/{build}"
    ))?;
    fs::create_dir_all(dir)?;
    let archive = dir.join(build);
    fs::write(&archive, data)?;
    let mut tar = Command::new("tar");
    let mut wanted = "*/bin/ffmpeg";
    if cfg!(windows) {
        // Another tar in the PATH may not know zip files.
        let system = std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into());
        tar = Command::new(Path::new(&system).join("System32").join("tar.exe"));
        wanted = "*/bin/ffmpeg.exe";
    } else {
        tar.arg("--wildcards");
    }
    // The folder counts only for names that come after it.
    tar.arg("-xf").arg(&archive).arg("-C").arg(dir);
    tar.args(["--strip-components", "2", wanted]);
    no_window(&mut tar);
    let unpacked = tar.status();
    let _ = fs::remove_file(archive);
    if !unpacked?.success() {
        return Err("could not unpack it".into());
    }
    Ok(())
}

fn command(program: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(program);
    command
        .args(["-hide_banner", "-loglevel", "error"])
        .args(args)
        .stderr(Stdio::null());
    no_window(&mut command);
    command
}

/// Encodes a second of nothing exactly like a real screen.
fn works(program: &Path, encoder: &str) -> bool {
    let input = [
        "-f",
        "lavfi",
        "-i",
        "color=s=1280x720:r=30:d=1,format=yuv420p",
    ];
    let mut test = command(program, &[]);
    device(&mut test, encoder);
    test.args(input);
    output(&mut test, encoder, 2_000_000);
    test.stdin(Stdio::null()).stdout(Stdio::null());
    let Ok(mut process) = test.spawn() else {
        return false;
    };
    // A broken driver may hang.
    for _ in 0..150 {
        match process.try_wait() {
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            status => return status.is_ok_and(|s| s.is_some_and(|s| s.success())),
        }
    }
    stop(&mut process);
    false
}

fn stop(process: &mut Child) {
    let _ = process.kill();
    let _ = process.wait();
}

fn device(command: &mut Command, encoder: &str) {
    if encoder == "h264_vaapi" {
        // shortcut: the first graphics card, let the user choose when someone has two on Linux.
        command.args(["-vaapi_device", "/dev/dri/renderD128"]);
    }
}

fn output(command: &mut Command, encoder: &str, bitrate: u32) {
    // Pictures come only when something changes, so their number says nothing about the time.
    let clock =
        "setpts='if(isnan(PREV_OUTPTS),0,max(PREV_OUTPTS+1,floor((RTCTIME-RTCSTART)/1000000/TB)))'";
    let upload = if encoder == "h264_vaapi" {
        ",format=nv12,hwupload"
    } else {
        ""
    };
    let quick: &[&str] = match encoder {
        "h264_nvenc" => &[
            "-preset",
            "p3",
            "-tune",
            "ull",
            "-zerolatency",
            "1",
            "-delay",
            "0",
            "-rc",
            "vbr",
            "-forced-idr",
            "1",
        ],
        "h264_amf" => &[
            "-usage",
            "lowlatency",
            "-quality",
            "speed",
            "-rc",
            "vbr_latency",
            "-forced_idr",
            "1",
            "-async_depth",
            "1",
        ],
        "h264_qsv" => &[
            "-preset",
            "veryfast",
            "-async_depth",
            "1",
            "-forced_idr",
            "1",
        ],
        "h264_vaapi" => &["-async_depth", "1"],
        "h264_videotoolbox" => &["-realtime", "1"],
        // For tests, on computers without a graphics card.
        _ => &[
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-forced-idr",
            "1",
        ],
    };
    command
        .args([
            "-vf",
            &format!("{clock}{upload}"),
            "-fps_mode",
            "passthrough",
            "-c:v",
            encoder,
        ])
        .args(quick)
        // Pictures that refer to later ones would arrive late.
        .args(["-bf", "0", "-profile:v", "main", "-g", "600"])
        .args([
            "-force_key_frames",
            "expr:isnan(prev_forced_t)+gte(t,prev_forced_t+1.9)",
        ])
        .args([
            "-b:v",
            &bitrate.to_string(),
            "-maxrate",
            &bitrate.to_string(),
        ])
        .args(["-bufsize", &(bitrate / 2).to_string()])
        // FLV tells how long each picture is, so none has to wait for the next one.
        .args([
            "-flush_packets",
            "1",
            "-flvflags",
            "no_duration_filesize",
            "-f",
            "flv",
            "pipe:1",
        ]);
}

/// A running FFmpeg. Dropping it stops the program and waits for the last output.
struct Pipe {
    process: Child,
    input: Option<ChildStdin>,
    reader: Option<JoinHandle<()>>,
    /// Pictures that went in and came out.
    pushed: usize,
    done: Arc<AtomicUsize>,
    since: Instant,
}

impl Pipe {
    /// `read` runs on its own thread and calls its argument for every picture.
    fn start(
        mut command: Command,
        read: impl FnOnce(&mut dyn Read, &dyn Fn()) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Self> {
        let mut process = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = process.stdin.take();
        let output = process.stdout.take();
        // The standard size makes 4K pictures wait for hundreds of switches between the programs.
        #[cfg(target_os = "linux")]
        for pipe in [
            input.as_ref().map(AsRawFd::as_raw_fd),
            output.as_ref().map(AsRawFd::as_raw_fd),
        ] {
            // Safety: this only changes the buffer of a pipe that is open here. Failing is harmless.
            pipe.map(|pipe| unsafe { libc::fcntl(pipe, libc::F_SETPIPE_SZ, 1 << 20) });
        }
        let done = Arc::new(AtomicUsize::new(0));
        let counter = done.clone();
        let reader = thread::spawn(move || {
            if let Some(mut output) = output {
                let _ = read(&mut output, &|| {
                    counter.fetch_add(1, Relaxed);
                });
            }
        });
        Ok(Self {
            process,
            input,
            reader: Some(reader),
            pushed: 0,
            done,
            since: Instant::now(),
        })
    }

    fn write(&mut self, parts: &[&[u8]]) -> io::Result<()> {
        // Starting a decoder on the card takes a moment.
        let stuck = self.pushed > 5
            && self.done.load(Relaxed) == 0
            && self.since.elapsed() > Duration::from_secs(5);
        let input = self
            .input
            .as_mut()
            .filter(|_| !stuck)
            .ok_or(io::ErrorKind::TimedOut)?;
        for part in parts {
            input.write_all(part)?;
        }
        self.pushed += 1;
        input.flush()
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        stop(&mut self.process);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

pub struct Encoder(Pipe);

impl Encoder {
    /// `None` without a usable card. `deliver` gets every encoded picture, and whether it is a key frame.
    pub fn new(
        (width, height): (usize, usize),
        fps: u32,
        bitrate: u32,
        deliver: impl FnMut(bool, &[u8]) + Send + 'static,
    ) -> Option<Self> {
        let (program, encoder) = ready()?;
        Self::with(&program, encoder?, (width, height), fps, bitrate, deliver).ok()
    }

    fn with(
        program: &Path,
        encoder: &str,
        (width, height): (usize, usize),
        fps: u32,
        bitrate: u32,
        mut deliver: impl FnMut(bool, &[u8]) + Send + 'static,
    ) -> io::Result<Self> {
        let mut command = command(program, &["-probesize", "32", "-analyzeduration", "0"]);
        device(&mut command, encoder);
        command
            .args([
                "-f",
                "rawvideo",
                "-pix_fmt",
                "yuv420p",
                "-framerate",
                &fps.to_string(),
            ])
            .args(["-video_size", &format!("{width}x{height}"), "-i", "pipe:0"]);
        output(&mut command, encoder, bitrate);
        let pipe = Pipe::start(command, move |input, count| {
            read_flv(input, |key, data| {
                count();
                deliver(key, data);
            })
        })?;
        Ok(Self(pipe))
    }

    /// Takes the planes of a YUV 4:2:0 picture. After an error this encoder is of no more use.
    pub fn encode(&mut self, planes: [&[u8]; 3]) -> io::Result<()> {
        self.0.write(&planes)
    }
}

/// Unpacks FLV into H.264 as the network carries it, with start codes and with the parameters before each key frame.
fn read_flv(input: &mut dyn Read, mut deliver: impl FnMut(bool, &[u8])) -> io::Result<()> {
    const START: [u8; 4] = [0, 0, 0, 1];
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    // The header, and the size of the nothing before it.
    input.read_exact(&mut [0; 13])?;
    let (mut parameters, mut body) = (vec![], vec![]);
    loop {
        let mut tag = [0; 11];
        input.read_exact(&mut tag)?;
        body.resize(
            u32::from_be_bytes([0, tag[1], tag[2], tag[3]]) as usize + 4,
            0,
        );
        input.read_exact(&mut body)?;
        let body = &body[..body.len() - 4];
        // Type 9 is video, and codec 7 is H.264.
        if tag[0] != 9 || body.len() < 5 || body[0] & 15 != 7 {
            continue;
        }
        let (key, mut rest) = (body[0] >> 4 == 1, &body[5..]);
        let mut take = |bytes: usize| rest.split_off(..bytes).ok_or_else(bad);
        match body[1] {
            0 => {
                parameters.clear();
                take(5)?;
                // First the sequence parameters, then the picture parameters.
                for mask in [31, 255] {
                    for _ in 0..take(1)?[0] & mask {
                        let size = take(2)?;
                        parameters.extend(START);
                        parameters.extend(take(u16::from_be_bytes([size[0], size[1]]) as usize)?);
                    }
                }
            }
            1 => {
                let mut data = if key { parameters.clone() } else { vec![] };
                while let Ok(size) = take(4) {
                    data.extend(START);
                    data.extend(take(
                        u32::from_be_bytes([size[0], size[1], size[2], size[3]]) as usize,
                    )?);
                }
                deliver(key, &data);
            }
            _ => {}
        }
    }
}

pub struct Decoder {
    pipe: Pipe,
    /// The start of the stream, which differs when the size does.
    pub parameters: Vec<u8>,
}

impl Decoder {
    /// `None` without FFmpeg. `size` is that of the pictures in the stream.
    pub fn new(
        size: [usize; 2],
        key_frame: &[u8],
        show: impl Fn(ColorImage) + Send + 'static,
    ) -> Option<Self> {
        Self::with(&ready()?.0, size, key_frame, show).ok()
    }

    fn with(
        program: &Path,
        [width, height]: [usize; 2],
        key_frame: &[u8],
        show: impl Fn(ColorImage) + Send + 'static,
    ) -> io::Result<Self> {
        let command = command(
            program,
            &[
                "-hwaccel",
                "auto",
                "-flags",
                "low_delay",
                "-thread_type",
                "slice",
                "-probesize",
                "32",
                "-analyzeduration",
                "0",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "yuv420p",
                "-flush_packets",
                "1",
                // More threads would hold a picture back each.
                "-threads",
                "1",
                "-f",
                "rawvideo",
                "pipe:1",
            ],
        );
        let pipe = Pipe::start(command, move |input, count| {
            let mut yuv = vec![0; width * height * 3 / 2];
            loop {
                input.read_exact(&mut yuv)?;
                count();
                show(to_rgb(&yuv, [width, height]));
            }
        })?;
        let parameters = parameters(key_frame).into();
        Ok(Self { pipe, parameters })
    }

    pub fn decode(&mut self, data: &[u8]) -> io::Result<()> {
        // The delimiter tells that the picture is complete. Otherwise it would show only when the next one arrives.
        self.pipe.write(&[data, &[0, 0, 0, 1, 9, 0xf0, 0, 0, 0, 1]])
    }
}

/// Everything before the picture itself in a key frame.
pub fn parameters(key_frame: &[u8]) -> &[u8] {
    let picture = key_frame
        .windows(4)
        .position(|w| w[..3] == [0, 0, 1] && w[3] & 31 == 5);
    &key_frame[..picture.unwrap_or(0)]
}

/// The reverse of what `YUVBuffer` does: BT.601 with limited range, in 1/64ths.
fn to_rgb(yuv: &[u8], [width, height]: [usize; 2]) -> ColorImage {
    let (luma, chroma) = yuv.split_at(width * height);
    let (blue, red) = chroma.split_at(chroma.len() / 2);
    let mut pixels = vec![Color32::BLACK; width * height];
    let lines = (height / 2).div_ceil(4) * 2;
    thread::scope(|scope| {
        for (part, pixels) in pixels.chunks_mut(lines * width).enumerate() {
            scope.spawn(move || {
                for (line, pixels) in pixels.chunks_mut(width).enumerate() {
                    let line = part * lines + line;
                    let luma = &luma[line * width..][..width];
                    let blue = &blue[line / 2 * (width / 2)..][..width / 2];
                    let red = &red[line / 2 * (width / 2)..][..width / 2];
                    let pairs = pixels
                        .as_chunks_mut::<2>()
                        .0
                        .iter_mut()
                        .zip(luma.as_chunks::<2>().0);
                    for (((out, luma), b), r) in pairs.zip(blue).zip(red) {
                        let (b, r) = (*b as i32 - 128, *r as i32 - 128);
                        for (out, y) in out.iter_mut().zip(luma) {
                            let y = (*y as i32 - 16) * 75 + 32;
                            let byte = |v: i32| (v >> 6).clamp(0, 255) as u8;
                            *out = Color32::from_rgb(
                                byte(y + 102 * r),
                                byte(y - 25 * b - 52 * r),
                                byte(y + 129 * b),
                            );
                        }
                    }
                }
            });
        }
    });
    ColorImage::new([width, height], pixels)
}

/// How FFmpeg reads cameras here.
const CAMERAS: &str = if cfg!(windows) {
    "dshow"
} else if cfg!(target_os = "macos") {
    "avfoundation"
} else {
    "v4l2"
};

/// The connected cameras: what FFmpeg calls them, and what people do. This takes a moment.
// Skipped: a library for cameras. FFmpeg knows them on every system, and is here for the graphics card anyway.
pub fn cameras() -> Result<Vec<(String, String)>, &'static str> {
    let State::Ready(program, _) = state() else {
        return Err(
            "The camera needs FFmpeg. Get it with one click in the settings, under Screen share",
        );
    };
    let mut list = Command::new(program);
    list.args(["-hide_banner", "-list_devices", "true", "-f", CAMERAS, "-i"]);
    list.arg(if cfg!(windows) { "dummy" } else { "" });
    no_window(&mut list);
    let found = match CAMERAS {
        "v4l2" => linux_cameras(),
        // It answers with the errors, and always fails.
        _ => list
            .stdin(Stdio::null())
            .output()
            .map(|o| listed(&String::from_utf8_lossy(&o.stderr)))
            .unwrap_or_default(),
    };
    match found.is_empty() {
        true => Err("No camera was found"),
        false => Ok(found),
    }
}

fn linux_cameras() -> Vec<(String, String)> {
    let devices = fs::read_dir("/dev").into_iter().flatten().flatten();
    let names = devices.filter_map(|d| d.file_name().into_string().ok());
    let mut names: Vec<_> = names.filter(|n| n.starts_with("video")).collect();
    names.sort();
    let about = |device: &str, what: &str| {
        fs::read_to_string(format!("/sys/class/video4linux/{device}/{what}"))
            .map(|text| text.trim().to_string())
    };
    names
        .into_iter()
        // The others of a camera tell only about its pictures.
        .filter(|n| about(n, "index").is_ok_and(|i| i == "0") || about(n, "index").is_err())
        .map(|n| (format!("/dev/{n}"), about(&n, "name").unwrap_or(n)))
        .collect()
}

/// Finds the cameras in what FFmpeg lists on Windows and on macOS.
fn listed(log: &str) -> Vec<(String, String)> {
    let windows = |line: &str| {
        let name = line.rsplit_once("\" (video)")?.0.split_once('"')?.1;
        Some((format!("video={name}"), name.to_string()))
    };
    let mac = |line: &str| {
        let (index, name) = line.split_once("] [")?.1.split_once("] ")?;
        index.parse::<u32>().ok()?;
        Some((format!("{index}:none"), name.to_string()))
    };
    log.lines()
        // Microphones follow on macOS, and screens are among the cameras.
        .take_while(|l| !l.contains("AVFoundation audio devices"))
        .filter(|l| !l.contains("Capture screen"))
        .filter_map(|l| windows(l).or_else(|| mac(l)))
        .collect()
}

/// A running camera.
pub struct Camera {
    process: Child,
    frames: Receiver<RgbaImage>,
}

impl Drop for Camera {
    fn drop(&mut self) {
        stop(&mut self.process);
    }
}

impl Camera {
    /// `camera` is the first part of what `cameras` returned.
    pub fn open(camera: &str) -> Result<Self, Box<dyn Error>> {
        let State::Ready(program, _) = state() else {
            return Err("FFmpeg is gone".into());
        };
        let size = ["-video_size", "1280x720", "-framerate", "30"];
        // Those that cannot do it start with what they like best.
        for wanted in [&size[..], &[]] {
            let mut input = vec!["-f", CAMERAS];
            input.extend(wanted);
            input.extend(["-i", camera]);
            if let Ok(camera) = Self::with(&program, &input) {
                return Ok(camera);
            }
        }
        Err("The camera does not start. Another program may use it".into())
    }

    fn with(program: &Path, input: &[&str]) -> Result<Self, Box<dyn Error>> {
        let mut command = command(program, input);
        // This format tells the size of every picture.
        command.args(["-f", "image2pipe", "-c:v", "ppm", "pipe:1"]);
        let mut process = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let output = process.stdout.take().ok_or("no output")?;
        let (tx, frames) = sync_channel(2);
        thread::spawn(move || {
            let mut output = BufReader::with_capacity(1 << 20, output);
            // Without a place for them pictures are left out, or they would arrive later and later.
            while let Ok(image) = read_ppm(&mut output) {
                if let Err(std::sync::mpsc::TrySendError::Disconnected(_)) = tx.try_send(image) {
                    break;
                }
            }
        });
        let camera = Self { process, frames };
        // Some take seconds to wake up.
        camera.frames.recv_timeout(Duration::from_secs(8))?;
        Ok(camera)
    }

    /// The newest picture, or `None` if there was no new one for a while.
    pub fn next(&self) -> Result<Option<RgbaImage>, Box<dyn Error>> {
        match self.frames.recv_timeout(Duration::from_millis(200)) {
            Ok(frame) => Ok(Some(self.frames.try_iter().last().unwrap_or(frame))),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err("the camera is gone".into()),
        }
    }
}

/// Reads one picture: the size as text, then the bytes of red, green and blue.
fn read_ppm(input: &mut impl BufRead) -> io::Result<RgbaImage> {
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    let mut line = || {
        let mut line = String::new();
        input.read_line(&mut line).map(|_| line)
    };
    if line()?.trim() != "P6" {
        return Err(bad());
    }
    let size = line()?;
    let (width, height) = size.trim().split_once(' ').ok_or_else(bad)?;
    let parse = |n: &str| n.parse::<u32>().ok().filter(|n| (2..=8192).contains(n));
    let (width, height) = parse(width).zip(parse(height)).ok_or_else(bad)?;
    line()?;
    let mut rgb = vec![0; (width * height * 3) as usize];
    input.read_exact(&mut rgb)?;
    let rgba = rgb.as_chunks::<3>().0.iter();
    let rgba = rgba.flat_map(|&[r, g, b]| [r, g, b, 255]).collect();
    RgbaImage::from_raw(width, height, rgba).ok_or_else(bad)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn flv_becomes_h264() {
        let tag = |body: &[u8]| {
            let mut tag = vec![9, 0, 0, body.len() as u8, 0, 0, 0, 0, 0, 0, 0];
            tag.extend(body);
            tag.extend([0; 4]);
            tag
        };
        let config = [
            0x17, 0, 0, 0, 0, 1, 77, 0, 40, 0xff, 0xe1, 0, 2, 0x67, 5, 1, 0, 1, 0x68,
        ];
        let key = [0x17, 1, 0, 0, 0, 0, 0, 0, 2, 0x65, 9];
        let next = [0x27, 1, 0, 0, 0, 0, 0, 0, 1, 0x41, 0, 0, 0, 1, 0x41];
        let file = [&[0; 13][..], &tag(&config), &tag(&key), &tag(&next)].concat();
        let mut got = vec![];
        let _ = read_flv(&mut &file[..], |key, data| got.push((key, data.to_vec())));
        let first = [0, 0, 0, 1, 0x67, 5, 0, 0, 0, 1, 0x68, 0, 0, 0, 1, 0x65, 9];
        assert_eq!(got[0], (true, first.into()));
        assert_eq!(got[1], (false, vec![0, 0, 0, 1, 0x41, 0, 0, 0, 1, 0x41]));
        assert_eq!(parameters(&first), &first[..12]);
        // The second length promises more than there is.
        let broken = [&[0; 13][..], &tag(&[0x17, 1, 0, 0, 0, 0, 0, 0, 9, 1])].concat();
        assert!(read_flv(&mut &broken[..], |_, _| panic!()).is_err());
    }

    #[test]
    fn cameras_are_found_in_the_list() {
        let windows = "[dshow @ 0001] \"Ann's \"HD\" Camera\" (video)
[dshow @ 0001]   Alternative name \"@device_pnp_x\"
[dshow @ 0001] \"Microphone (Realtek)\" (audio)
dummy: Immediate exit requested";
        let name = "Ann's \"HD\" Camera".to_string();
        assert_eq!(listed(windows), [(format!("video={name}"), name)]);
        let mac = "[AVFoundation indev @ 0x7] AVFoundation video devices:
[AVFoundation indev @ 0x7] [0] FaceTime HD Camera
[AVFoundation indev @ 0x7] [1] Capture screen 0
[AVFoundation indev @ 0x7] AVFoundation audio devices:
[AVFoundation indev @ 0x7] [0] MacBook Microphone";
        assert_eq!(
            listed(mac),
            [("0:none".into(), "FaceTime HD Camera".into())]
        );
    }

    #[test]
    fn a_camera_sends_pictures() {
        let ffmpeg = Path::new("ffmpeg");
        let input = "color=red:s=320x240:r=30";
        let Ok(camera) = Camera::with(ffmpeg, &["-re", "-f", "lavfi", "-i", input]) else {
            return eprintln!("skipped: no FFmpeg");
        };
        let image = camera.next().unwrap().unwrap();
        assert_eq!(image.dimensions(), (320, 240));
        let [r, g, b, a] = image.get_pixel(160, 120).0;
        assert!(r > 240 && g < 15 && b < 15 && a == 255, "{r} {g} {b}");
        assert!(Camera::with(ffmpeg, &["-i", "no such file"]).is_err());
    }

    #[test]
    fn pictures_pass_ffmpeg_at_once() {
        let ffmpeg = Path::new("ffmpeg");
        if !works(ffmpeg, "libx264") {
            return eprintln!("skipped: no FFmpeg with libx264");
        }
        let (width, height) = (640, 360);
        // Strong red.
        let planes = [
            vec![81; width * height],
            vec![90; width * height / 4],
            vec![240; width * height / 4],
        ];
        let (tx, rx) = mpsc::channel();
        let deliver = move |key, data: &[u8]| drop(tx.send((key, data.to_vec())));
        let mut encoder =
            Encoder::with(ffmpeg, "libx264", (width, height), 30, 2_000_000, deliver).unwrap();
        let (shown_tx, shown) = mpsc::channel();
        let mut decoder = None;
        // Each one has to come out before the next goes in.
        for i in 0..5 {
            encoder
                .encode([&planes[0], &planes[1], &planes[2]])
                .unwrap();
            let (key, data) = rx.recv_timeout(Duration::from_secs(10)).expect("encoded");
            assert_eq!(key, i == 0);
            let decoder = decoder.get_or_insert_with(|| {
                let shown = shown_tx.clone();
                let show = move |image| drop(shown.send(image));
                Decoder::with(ffmpeg, [width, height], &data, show).unwrap()
            });
            decoder.decode(&data).unwrap();
            let image = shown
                .recv_timeout(Duration::from_secs(10))
                .expect("decoded");
            let [r, g, b, _] = image.pixels[width * 100 + 50].to_array();
            assert!(r > 245 && g < 10 && b < 10, "{r} {g} {b}");
        }
    }
}
