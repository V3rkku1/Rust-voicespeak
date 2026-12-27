//! Installs new releases from GitHub, and tells the user to restart.
// Skipped: signatures and delta updates. HTTPS to GitHub is what vouches for a release.
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{env, error::Error, fs, path::Path, process::Command, time::Duration};

/// The name of this system's program in a release. The release workflow uses the same names.
const ASSET: &str = if cfg!(windows) {
    "voicespeak-windows-x86_64.exe"
} else if cfg!(target_os = "macos") {
    "voicespeak-macos-aarch64"
} else {
    "voicespeak-linux-x86_64"
};
const SUPPORTED: bool = cfg!(any(
    all(windows, target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
));

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
}

fn version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text
        .trim_start_matches('v')
        .split('.')
        .map(|p| p.parse().ok());
    let version = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(version)
}

/// Where GitHub answers. Tests put something else there.
pub fn api() -> String {
    env::var("VOICESPEAK_UPDATES").unwrap_or("https://api.github.com".into())
}

/// Replaces this program if there is a newer one, and returns the new version. It runs from the next start on.
pub fn update() -> Result<Option<String>, Box<dyn Error>> {
    let exe = env::current_exe()?;
    // Windows cannot delete a program while it runs, so the last update left this behind.
    let old = exe.with_extension("old");
    let _ = fs::remove_file(&old);
    // Builds made for development stay as they are.
    if cfg!(debug_assertions) || !SUPPORTED {
        return Ok(None);
    }
    let repository = env!("CARGO_PKG_REPOSITORY").trim_start_matches("https://github.com/");
    let client = reqwest::blocking::Client::builder()
        .user_agent("voicespeak")
        .timeout(Duration::from_secs(300))
        .build()?;
    let latest = client.get(format!("{}/repos/{repository}/releases/latest", api()));
    let release: Release = latest.send()?.error_for_status()?.json()?;
    if version(&release.tag_name) <= version(env!("CARGO_PKG_VERSION")) {
        return Ok(None);
    }
    let asset = release.assets.iter().find(|a| a.name == ASSET);
    let asset = asset.ok_or("the release has no build for this system")?;
    let data = client.get(&asset.browser_download_url).send()?;
    let data = data.error_for_status()?.bytes()?;
    let digest = format!("sha256:{:x}", Sha256::digest(&data));
    if asset.digest.as_ref() != Some(&digest) {
        return Err("the download is damaged".into());
    }
    replace(&exe, &old, &data)?;
    Ok(Some(release.tag_name))
}

fn replace(exe: &Path, old: &Path, data: &[u8]) -> std::io::Result<()> {
    let new = exe.with_extension("new");
    fs::write(&new, data)?;
    fs::set_permissions(&new, fs::metadata(exe)?.permissions())?;
    // Even Windows lets a running program be renamed.
    fs::rename(exe, old)?;
    fs::rename(&new, exe).inspect_err(|_| drop(fs::rename(old, exe)))
}

/// Starts the program again. The caller then closes this one.
pub fn restart(exe: &Path) -> std::io::Result<()> {
    Command::new(exe).spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_replacing() {
        assert!(version("v0.10.0") > version("0.9.3") && version("v1.0.0") > version("0.10.9"));
        assert!(version("nightly") <= version("0.1.0") && version("1.2").is_none());

        let dir = env::temp_dir().join(format!("voicespeak-update-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (exe, old) = (dir.join("app"), dir.join("app.old"));
        fs::write(&exe, "one").unwrap();
        replace(&exe, &old, b"two").unwrap();
        assert_eq!(
            (fs::read(&exe).unwrap(), fs::read(&old).unwrap()),
            (b"two".into(), b"one".into())
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
