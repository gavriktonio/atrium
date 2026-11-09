//! The hub token: the `ATRIUM_EDGE_TOKEN` env var (development), else the
//! OS keychain entry `atrium` / `hub-token` (macOS Keychain, Windows
//! Credential Manager), else the file `hub-token` in the app's data folder.
//! An entry under the pre-rename service `lifehub` is still read.
//!
//! Android has no keychain the `keyring` crate can use, so pairing stores
//! the token in that file there: app-private storage that other apps
//! cannot read.

use std::path::Path;

pub const SERVICE: &str = "atrium";
pub const ACCOUNT: &str = "hub-token";
/// The token file's name in the app's data folder.
pub const FILE: &str = "hub-token";
#[cfg(any(target_os = "macos", windows))]
const LEGACY_SERVICE: &str = "lifehub";

pub fn load(data_dir: &Path) -> Option<String> {
    if let Ok(t) = std::env::var("ATRIUM_EDGE_TOKEN")
        && !t.trim().is_empty()
    {
        return Some(t.trim().to_owned());
    }
    keychain().or_else(|| from_file(data_dir))
}

fn from_file(data_dir: &Path) -> Option<String> {
    let t = std::fs::read_to_string(data_dir.join(FILE)).ok()?;
    Some(t.trim().to_owned()).filter(|t| !t.is_empty())
}

/// Stores a token from pairing: in the keychain where there is one,
/// otherwise in the token file (readable by this user only).
pub fn save(data_dir: &Path, token: &str) -> Result<(), String> {
    #[cfg(any(target_os = "macos", windows))]
    {
        let _ = data_dir;
        keyring::Entry::new(SERVICE, ACCOUNT)
            .and_then(|e| e.set_password(token))
            .map_err(|e| format!("cannot store the token in the keychain: {e}"))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
        let path = data_dir.join(FILE);
        write_private(&path, token).map_err(|e| format!("{}: {e}", path.display()))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn write_private(path: &Path, token: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(token.as_bytes())
}

#[cfg(any(target_os = "macos", windows))]
fn keychain() -> Option<String> {
    keychain_entry(SERVICE).or_else(|| keychain_entry(LEGACY_SERVICE))
}

#[cfg(any(target_os = "macos", windows))]
fn keychain_entry(service: &str) -> Option<String> {
    let entry = keyring::Entry::new(service, ACCOUNT).ok()?;
    match entry.get_password() {
        Ok(t) if !t.trim().is_empty() => Some(t.trim().to_owned()),
        Ok(_) | Err(keyring::Error::NoEntry) => None,
        Err(e) => {
            tracing::warn!(error = %e, "cannot read the hub token from the keychain");
            None
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn keychain() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_is_read_trimmed_and_empty_means_none() {
        let dir = std::env::temp_dir().join(format!("atrium-token-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(from_file(&dir), None);
        std::fs::write(dir.join(FILE), " t0k\n").unwrap();
        assert_eq!(from_file(&dir).as_deref(), Some("t0k"));
        std::fs::write(dir.join(FILE), "\n").unwrap();
        assert_eq!(from_file(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
