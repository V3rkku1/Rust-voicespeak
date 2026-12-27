//! Server addresses and invite links.
//!
//! `wss://chat.example.com/CODE` is a server with a normal certificate, `ws://` one without encryption.
//! `voice://1.2.3.4:47800,192.168.0.5:47800/CERTIFICATE/CODE` is somebody's own computer: the ways to reach it, and the
//! SHA-256 of its certificate, which nobody else vouches for. A way without a port is a public key, see `peer.rs`.
//! An address is a link without the code.
use rustls::{
    ClientConfig, DigitallySignedStruct, Error, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, aws_lc_rs, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const OWN: &str = "voice://";

/// Splits what someone pasted into the address and the invite code.
pub fn split(text: &str) -> (String, Option<String>) {
    let text = text.trim().trim_end_matches('/');
    let (scheme, rest) = match text.split_once("://") {
        Some((scheme, rest)) => (format!("{scheme}://"), rest),
        None => ("ws://".into(), text),
    };
    let scheme = scheme.replace("https", "wss").replace("http", "ws");
    let mut parts = rest.splitn(if scheme == OWN { 3 } else { 2 }, '/');
    let mut address = scheme.clone() + parts.next().unwrap_or("");
    if scheme == OWN
        && let Some(pin) = parts.next()
    {
        address = format!("{address}/{pin}");
    }
    (address, parts.next().map(Into::into))
}

/// The certificate that the server has to show.
pub fn pin(address: &str) -> Option<&str> {
    Some(address.strip_prefix(OWN)?.split_once('/')?.1)
}

/// What the base address of a public key starts with.
pub const PEER: &str = "peer:";

/// Base addresses to try.
pub fn urls(address: &str) -> Vec<String> {
    match address.strip_prefix(OWN) {
        Some(rest) => {
            let hosts = rest.split('/').next().unwrap_or("").split(',');
            let url = |h: &str| match h.contains(':') {
                true => format!("wss://{h}"),
                false => format!("{PEER}{h}"),
            };
            hosts.map(url).collect()
        }
        None => vec![address.into()],
    }
}

/// What a server stays the same by, whatever its address is at the moment: the keys that it has to prove, or its name.
/// Passwords are made from this, so nothing can be left out that a false server would need to change.
pub fn identity(address: &str) -> String {
    let Some(rest) = address.strip_prefix(OWN) else {
        return address.to_lowercase();
    };
    let (ways, pin) = rest.split_once('/').unwrap_or((rest, ""));
    let mut keys: Vec<_> = ways.split(',').filter(|w| !w.contains(':')).collect();
    keys.sort_unstable();
    format!("{OWN}{}/{pin}", keys.join(",")).to_lowercase()
}

/// Plain `ws://` is fine on this computer, but anywhere else the network can read it.
pub fn is_exposed(address: &str) -> bool {
    let Some(host) = address.strip_prefix("ws://") else {
        return false;
    };
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    !["127.0.0.1", "localhost", "[::1]", ""].contains(&name)
}

pub fn fingerprint(certificate: &[u8]) -> String {
    format!("{:x}", Sha256::digest(certificate))
}

/// Accepts exactly one certificate, whatever name or address it is used for.
#[derive(Debug)]
struct Pinned(String, Arc<CryptoProvider>);

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if fingerprint(certificate) == self.0 {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(Error::General(
                "This is not the server the invite link is for".into(),
            ))
        }
    }

    // These prove that the server owns the certificate, instead of only having seen it.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.1.signature_verification_algorithms;
        verify_tls12_signature(message, certificate, signature, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.1.signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.1.signature_verification_algorithms.supported_schemes()
    }
}

/// How to check a pinned server, or `None` for the usual rules.
pub fn tls(address: &str) -> Option<ClientConfig> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let pinned = Pinned(pin(address)?.into(), provider.clone());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(pinned))
        .with_no_client_auth();
    Some(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let parse = |text: &str| {
            let (address, code) = split(text);
            (urls(&address), pin(&address).map(String::from), code)
        };
        let s = String::from;
        assert_eq!(
            parse(" chat.test:3000/ "),
            (vec![s("ws://chat.test:3000")], None, None)
        );
        assert_eq!(
            parse("https://chat.test/abc"),
            (vec![s("wss://chat.test")], None, Some(s("abc")))
        );
        let own = (
            vec![s("wss://1.2.3.4:5"), s("wss://10.0.0.2:5")],
            Some(s("ff")),
        );
        assert_eq!(
            parse("voice://1.2.3.4:5,10.0.0.2:5/ff/abc"),
            (own.0.clone(), own.1.clone(), Some(s("abc")))
        );
        let (address, code) = split("voice://10.0.0.2:5,ab12/ff/abc");
        assert_eq!(urls(&address), ["wss://10.0.0.2:5", "peer:ab12"]);
        assert_eq!((pin(&address), code), (Some("ff"), Some(s("abc"))));
        let (address, _) = split("voice://1.2.3.4:5,10.0.0.2:5/ff/abc");
        assert_eq!(
            parse(&address),
            (own.0, own.1, None),
            "addresses parse again"
        );
        let same = |a, b| identity(&split(a).0) == identity(&split(b).0);
        let home = "voice://1.2.3.4:5,10.0.0.2:5,ab12/ff/abc";
        assert!(same(home, "voice://9.9.9.9:5,ab12/ff/new"), "it moved");
        assert!(same("https://Chat.test/abc", "wss://chat.test/other"));
        for other in [
            "voice://1.2.3.4:5,ab12/ee/abc",
            "voice://1.2.3.4:5,cd34/ff/abc",
            "voice://1.2.3.4:5,ab12,cd34/ff/abc",
            "voice://1.2.3.4:5/ff/abc",
            "voice://1.2.3.4:5,ab12",
            "wss://1.2.3.4:5/abc",
        ] {
            assert!(!same(home, other), "{other}");
        }
        assert!(!same("ws://chat.test", "wss://chat.test"));
        assert!(is_exposed("ws://chat.test") && is_exposed("ws://192.168.0.2:3000"));
        assert!(!is_exposed("wss://chat.test") && !is_exposed("ws://127.0.0.1:3000"));
    }
}
