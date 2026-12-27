//! The user's account. It lives on this computer, because there is no central place that could keep it.
//!
//! All there is to it is a random key. Each server gets a password of its own that is made from the key, so an invite
//! link is enough to join, and no server learns anything that works at another one.
// Skipped: logging in at GitHub, because that needs an app registered there. Only what is public is taken from it.
use crate::{files, host, update};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs, io,
    path::{Path, PathBuf},
};
use voicespeak::MAX_NAME;

pub struct Account([u8; 32]);

fn key_file(dir: &Path) -> PathBuf {
    dir.join("account.key")
}

/// The profile picture that every new server gets.
pub fn picture_file(dir: &Path) -> PathBuf {
    dir.join("account.png")
}

impl Account {
    pub fn exists(dir: &Path) -> bool {
        key_file(dir).exists()
    }

    /// The account of this computer, which is made the first time.
    pub fn open(dir: &Path) -> Result<Self, Box<dyn Error + Send + Sync>> {
        fs::create_dir_all(dir)?;
        host::own_key(&key_file(dir)).map(Self)
    }

    /// Takes over the account that `code` is from.
    pub fn restore(dir: &Path, code: &str) -> io::Result<Self> {
        let key = parse(code).ok_or(io::Error::other(
            "This is not a whole recovery code. It has 64 letters and digits",
        ))?;
        fs::create_dir_all(dir)?;
        host::write_private(&key_file(dir), &key)?;
        Ok(Self(key))
    }

    /// Whoever has this has the account.
    pub fn code(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The password for the server with this `link::identity`.
    pub fn password(&self, identity: &str) -> String {
        // The inner hash has a fixed length, so nobody can continue a known password into another one.
        let hash = Sha256::new()
            .chain_update(b"voicespeak account")
            .chain_update(self.0)
            .chain_update(Sha256::digest(identity));
        format!("{:x}", hash.finalize())
    }
}

fn parse(code: &str) -> Option<[u8; 32]> {
    let code: String = code.split_whitespace().collect();
    if code.len() != 64 || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut key = [0; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&code[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(key)
}

#[derive(Deserialize)]
struct Profile {
    login: String,
    name: Option<String>,
    avatar_url: String,
}

/// What somebody typed or pasted, if it can be the name of an account at GitHub. It becomes a part of an address.
fn github_name(text: &str) -> Option<&str> {
    let name = text
        .trim()
        .trim_end_matches('/')
        .rsplit(['/', '@'])
        .next()?;
    let valid = |c: char| c.is_ascii_alphanumeric() || c == '-';
    ((1..=39).contains(&name.len()) && name.chars().all(valid)).then_some(name)
}

/// The public name and picture of somebody at GitHub.
pub fn github(user: &str) -> Result<(String, Vec<u8>), Box<dyn Error>> {
    let user = github_name(user).ok_or("That is not the name of a GitHub account")?;
    let client = reqwest::blocking::Client::builder()
        .user_agent("voicespeak")
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let answer = client
        .get(format!("{}/users/{user}", update::api()))
        .send()?;
    if answer.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("Nobody at GitHub has that name".into());
    }
    let found: Profile = answer.error_for_status()?.json()?;
    let picture = client.get(found.avatar_url).send()?.error_for_status()?;
    let picture = files::avatar(&files::read_all(picture)?).ok_or("The picture is damaged")?;
    let name = found.name.filter(|n| !n.trim().is_empty());
    let name = name.unwrap_or(found.login);
    Ok((name.trim().chars().take(MAX_NAME).collect(), picture))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_codes_and_passwords() {
        let dir = std::env::temp_dir().join(format!("voicespeak-account-{}", std::process::id()));
        assert!(!Account::exists(&dir));
        let account = Account::open(&dir).unwrap();
        let (code, password) = (account.code(), account.password("wss://a"));
        assert_eq!(Account::open(&dir).unwrap().code(), code, "it stays");
        assert_ne!(password, account.password("wss://b"));
        assert!(password.len() == 64 && !password.contains(&code[..8]));

        for wrong in [
            "",
            "abc",
            &code[1..],
            &format!("{}g", &code[1..]),
            &"ä".repeat(32),
        ] {
            assert!(Account::restore(&dir, wrong).is_err());
        }
        assert_eq!(
            Account::open(&dir).unwrap().code(),
            code,
            "nothing was lost"
        );
        fs::remove_dir_all(&dir).unwrap();
        let spaced = format!(" {} {}\n", &code[..30], &code[30..]);
        let restored = Account::restore(&dir, &spaced).unwrap();
        assert_eq!(restored.password("wss://a"), password);
        assert_eq!(Account::open(&dir).unwrap().code(), code);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn github_names() {
        for text in ["ann-lee", " @ann-lee ", "https://github.com/ann-lee/"] {
            assert_eq!(github_name(text), Some("ann-lee"));
        }
        for text in ["", "a b", "a?b", "..", "@", &"x".repeat(40)] {
            assert_eq!(github_name(text), None, "{text}");
        }
    }
}
