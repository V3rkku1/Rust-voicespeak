//! Runs a server inside the app, and lets friends reach it.
// Skipped: dynamic DNS and IPv6. The link carries the current addresses, and the public key covers networks where they fail.
use axum_server::{
    accept::NoDelayAcceptor,
    tls_rustls::{RustlsAcceptor, RustlsConfig},
};
use igd_next::{AddPortError, Gateway, PortMappingProtocol::TCP, SearchOptions, search_gateway};
use std::{
    error::Error,
    fs,
    io::{BufRead, BufReader},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use tokio::runtime::Runtime;
use voicespeak::server;

use crate::{
    link::{fingerprint, identity},
    peer,
};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

/// The port friends connect to. It stays the same so that links and router settings do too.
pub const PORT: u16 = 47_800;
const LEASE: Duration = Duration::from_secs(3600);

#[derive(Clone, PartialEq)]
pub enum Direct {
    Checking,
    /// The address that works from anywhere.
    Open(String),
    /// The address that works in this network only, and why.
    Local(String, String),
}

#[derive(Clone, PartialEq)]
pub enum Tunnel {
    Off,
    Starting(&'static str),
    Open(String),
    Failed(String),
}

struct Shared {
    direct: Direct,
    /// Friends can connect with the public key.
    peer: bool,
    tunnel: Tunnel,
    process: Option<Child>,
    stopped: bool,
}

pub struct Host {
    /// Where this app itself connects, without encryption because it stays on this computer.
    pub address: String,
    /// The server has no accounts yet.
    pub empty: bool,
    /// The invite code at the start.
    pub invite: String,
    /// The same as in the links for friends, see `link::identity`.
    pub identity: String,
    dir: PathBuf,
    port: u16,
    shared: Arc<Mutex<Shared>>,
    runtime: Option<Runtime>,
    peer: iroh::Endpoint,
    /// Dropping the first closes the router's port, and the second reports that it is done.
    router: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
}

impl Host {
    pub fn start(dir: &Path, repaint: impl Fn() + Send + Sync + Clone + 'static) -> Result<Self> {
        let public = TcpListener::bind((Ipv4Addr::UNSPECIFIED, PORT))
            .map_err(|e| format!("Port {PORT} is taken, maybe by another Voicespeak: {e}"))?;
        let private = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = private.local_addr()?.port();
        for listener in [&public, &private] {
            listener.set_nonblocking(true)?;
        }
        let opened = server::open(dir, None).map_err(|e| e.to_string())?;
        let (certificate, key) = certificate(dir)?;
        let pin = fingerprint(&certificate);

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let tls = runtime.block_on(RustlsConfig::from_der(vec![certificate], key))?;
        // Nagle's algorithm would hold back small voice packets.
        let tls = RustlsAcceptor::new(tls).acceptor(NoDelayAcceptor::new());
        let router = opened.router.clone().into_make_service();
        runtime.spawn(async move {
            axum_server::from_tcp(public)
                .acceptor(tls)
                .serve(router)
                .await
        });
        let router = opened.router.into_make_service();
        let plain = NoDelayAcceptor::new();
        runtime.spawn(async move {
            axum_server::from_tcp(private)
                .acceptor(plain)
                .serve(router)
                .await
        });

        let shared = Arc::new(Mutex::new(Shared {
            direct: Direct::Checking,
            peer: false,
            tunnel: Tunnel::Off,
            process: None,
            stopped: false,
        }));
        let peer = runtime.block_on(peer::serve(own_key(&dir.join("peer.key"))?, port))?;
        let (endpoint, state, changed) = (peer.clone(), shared.clone(), repaint.clone());
        runtime.spawn(async move {
            endpoint.online().await;
            state.lock().unwrap().peer = true;
            changed();
        });
        let id = peer.id();
        let (stop, stopped) = mpsc::channel();
        let (done, is_done) = mpsc::channel();
        let state = shared.clone();
        let rest = format!("{id}/{pin}");
        let identity = identity(&format!("voice://{rest}"));
        thread::spawn(move || {
            keep_port_open(&rest, &stopped, |direct| {
                state.lock().unwrap().direct = direct;
                repaint();
            });
            drop(done);
        });
        Ok(Self {
            address: format!("ws://127.0.0.1:{port}"),
            empty: opened.empty,
            invite: opened.invite,
            identity,
            dir: dir.into(),
            port,
            shared,
            runtime: Some(runtime),
            peer,
            router: Some((stop, is_done)),
        })
    }

    pub fn state(&self) -> (Direct, bool, Tunnel) {
        let shared = self.shared.lock().unwrap();
        (shared.direct.clone(), shared.peer, shared.tunnel.clone())
    }

    /// The best address for friends right now.
    pub fn public_address(&self) -> Option<String> {
        match self.state() {
            (.., Tunnel::Open(address)) => Some(address),
            (Direct::Open(address) | Direct::Local(address, _), ..) => Some(address),
            _ => None,
        }
    }

    /// Goes through Cloudflare instead of the router. Downloads their `cloudflared` program if it is missing.
    pub fn open_tunnel(&self, repaint: impl Fn() + Send + 'static) {
        let (dir, port, shared) = (self.dir.clone(), self.port, self.shared.clone());
        shared.lock().unwrap().tunnel = Tunnel::Starting("Getting cloudflared");
        thread::spawn(move || {
            let result = tunnel(&dir, port, &shared, &repaint);
            let mut shared = shared.lock().unwrap();
            if let Some(process) = shared.process.take() {
                stop_process(process);
            }
            // Closing it on purpose already set this to `Off`.
            if shared.tunnel != Tunnel::Off {
                let error = result.map_or_else(|e| e.to_string(), |()| "The tunnel closed".into());
                shared.tunnel = Tunnel::Failed(error);
            }
            drop(shared);
            repaint();
        });
    }

    pub fn close_tunnel(&self) {
        let mut shared = self.shared.lock().unwrap();
        shared.tunnel = Tunnel::Off;
        if let Some(process) = shared.process.take() {
            stop_process(process);
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.shared.lock().unwrap().stopped = true;
        self.close_tunnel();
        if let Some((stop, done)) = self.router.take() {
            drop(stop);
            let _ = done.recv_timeout(Duration::from_secs(2));
        }
        if let Some(runtime) = self.runtime.take() {
            // Otherwise friends would notice only after a while.
            let close =
                async { tokio::time::timeout(Duration::from_secs(1), self.peer.close()).await };
            let _ = runtime.block_on(close);
            runtime.shutdown_background();
        }
    }
}

fn stop_process(mut process: Child) {
    let _ = process.kill();
    let _ = process.wait();
}

/// The same certificate every time, because invite links name it.
fn certificate(dir: &Path) -> Result<(Vec<u8>, Vec<u8>)> {
    let (certificate, key) = (dir.join("certificate.der"), dir.join("key.der"));
    if !certificate.exists() || !key.exists() {
        let made = rcgen::generate_simple_self_signed(["voicespeak".to_string()])?;
        write_private(&key, &made.signing_key.serialize_der())?;
        fs::write(&certificate, made.cert.der())?;
    }
    Ok((fs::read(certificate)?, fs::read(key)?))
}

/// A secret key that is made the first time, and then stays the same.
pub fn own_key(path: &Path) -> Result<[u8; 32]> {
    if !path.exists() {
        write_private(path, &iroh::SecretKey::generate().to_bytes())?;
    }
    Ok(fs::read(path)?.as_slice().try_into()?)
}

pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(data)
}

/// Asks the router to forward the port, and keeps asking until told to stop. `rest` is the rest of the link.
fn keep_port_open(rest: &str, stopped: &mpsc::Receiver<()>, report: impl Fn(Direct)) {
    let mut opened: Option<Gateway> = None;
    loop {
        let own = own_ip(None);
        let direct = match forward(&mut opened) {
            Ok((public, own)) => {
                Direct::Open(format!("voice://{public}:{PORT},{own}:{PORT},{rest}"))
            }
            Err(why) => Direct::Local(format!("voice://{own}:{PORT},{rest}"), why.to_string()),
        };
        report(direct);
        // Renewed early, and often enough to notice a new address.
        if stopped.recv_timeout(LEASE / 4) == Err(mpsc::RecvTimeoutError::Disconnected) {
            break;
        }
    }
    if let Some(gateway) = opened {
        let _ = gateway.remove_port(TCP, PORT);
    }
}

fn forward(opened: &mut Option<Gateway>) -> Result<(IpAddr, IpAddr)> {
    let options = SearchOptions {
        timeout: Some(Duration::from_secs(4)),
        ..Default::default()
    };
    let gateway = search_gateway(options).map_err(
        |_| "Your router does not offer UPnP. It may be turned off in the router's settings.",
    )?;
    let own = own_ip(Some(gateway.addr));
    let add = |lease| gateway.add_port(TCP, PORT, (own, PORT).into(), lease, "Voicespeak");
    match add(LEASE.as_secs() as u32) {
        Err(AddPortError::OnlyPermanentLeasesSupported) => add(0),
        other => other,
    }
    .map_err(|e| format!("Your router refused to open the port: {e}"))?;
    let public = gateway.get_external_ip();
    *opened = Some(gateway);
    let public = public.map_err(|e| format!("Your router did not tell its address: {e}"))?;
    if !is_public(public) {
        return Err("Your internet provider shares one address between customers, so nobody can reach you directly.".into());
    }
    Ok((public, own))
}

/// This computer's address in the local network. No packet is sent.
fn own_ip(towards: Option<SocketAddr>) -> IpAddr {
    let towards = towards.unwrap_or((Ipv4Addr::new(192, 0, 2, 1), 9).into());
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|s| s.connect(towards).and_then(|()| s.local_addr()))
        .map_or(Ipv4Addr::LOCALHOST.into(), |a| a.ip())
}

fn is_public(ip: IpAddr) -> bool {
    let IpAddr::V4(ip) = ip else { return true };
    let [a, b, ..] = ip.octets();
    let shared_by_provider = a == 100 && (64..128).contains(&b);
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || shared_by_provider)
}

/// Runs until the tunnel closes.
fn tunnel(dir: &Path, port: u16, shared: &Mutex<Shared>, repaint: &impl Fn()) -> Result<()> {
    let program = cloudflared(dir)?;
    let mut command = Command::new(program);
    command
        .args([
            "tunnel",
            "--no-autoupdate",
            "--url",
            &format!("http://127.0.0.1:{port}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    no_window(&mut command);
    let log = {
        let mut shared = shared.lock().unwrap();
        // Closed while the download ran.
        if shared.stopped || shared.tunnel == Tunnel::Off {
            return Ok(());
        }
        let mut process = command.spawn()?;
        let log = process.stderr.take().ok_or("no output")?;
        shared.process = Some(process);
        shared.tunnel = Tunnel::Starting("Connecting to Cloudflare");
        log
    };
    repaint();
    let mut last = String::new();
    // Read to the end, or a full pipe would stop the program.
    for line in BufReader::new(log).lines() {
        let line = line?;
        if let Some(address) = tunnel_address(&line) {
            let mut shared = shared.lock().unwrap();
            if shared.tunnel != Tunnel::Off {
                shared.tunnel = Tunnel::Open(address);
            }
            drop(shared);
            repaint();
        }
        last = line;
    }
    Err(format!("The tunnel closed: {last}").into())
}

fn tunnel_address(line: &str) -> Option<String> {
    let host = line.split("https://").nth(1)?;
    let end = host.find(".trycloudflare.com")?;
    let name = &host[..end];
    // Errors mention api.trycloudflare.com.
    let valid = name != "api" && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    valid.then(|| format!("wss://{name}.trycloudflare.com"))
}

pub fn no_window(command: &mut Command) {
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(command, 0x0800_0000);
    let _ = command;
}

pub fn fetch(url: &str) -> Result<Vec<u8>> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(1800))
        .build()?;
    let data = client.get(url).send()?.error_for_status()?.bytes()?;
    Ok(data.into())
}

/// The installed program, or one downloaded from Cloudflare's releases.
fn cloudflared(dir: &Path) -> Result<PathBuf> {
    let mut check = Command::new("cloudflared");
    check
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    no_window(&mut check);
    if check.status().is_ok_and(|s| s.success()) {
        return Ok("cloudflared".into());
    }
    let program = dir.join(if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    });
    if program.exists() {
        return Ok(program);
    }
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    let file = match std::env::consts::OS {
        // There is no ARM build for Windows, which runs this one too.
        "windows" => "cloudflared-windows-amd64.exe".into(),
        "macos" => format!("cloudflared-darwin-{arch}.tgz"),
        os => format!("cloudflared-{os}-{arch}"),
    };
    let url = format!("https://github.com/cloudflare/cloudflared/releases/latest/download/{file}");
    let data = fetch(&url)?;
    let part = dir.join(&file);
    fs::write(&part, data)?;
    if file.ends_with(".tgz") {
        let unpacked = Command::new("tar")
            .arg("-xzf")
            .arg(&part)
            .arg("-C")
            .arg(dir)
            .status()?;
        let _ = fs::remove_file(part);
        if !unpacked.success() {
            return Err("Could not unpack cloudflared".into());
        }
    } else {
        #[cfg(unix)]
        fs::set_permissions(&part, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
        fs::rename(part, &program)?;
    }
    Ok(program)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let log = "2026-01-01 INF |  https://quiet-red-fox.trycloudflare.com   |";
        assert_eq!(
            tunnel_address(log).as_deref(),
            Some("wss://quiet-red-fox.trycloudflare.com")
        );
        assert_eq!(
            tunnel_address("ERR Post \"https://api.trycloudflare.com/tunnel\""),
            None
        );
        let public = |ip: &str| is_public(ip.parse().unwrap());
        assert!(public("93.184.216.34") && public("100.128.0.1"));
        assert!(!public("100.64.0.1") && !public("192.168.1.1") && !public("10.1.1.1"));
    }
}
