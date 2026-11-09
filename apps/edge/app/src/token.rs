//! The hub token: the `ATRIUM_EDGE_TOKEN` env var (development), else the
//! OS keychain entry `atrium` / `hub-token` (macOS Keychain, Windows
//! Credential Manager). An entry under the pre-rename service `lifehub` is
//! still read.

pub const SERVICE: &str = "atrium";
pub const ACCOUNT: &str = "hub-token";
#[cfg(any(target_os = "macos", windows))]
const LEGACY_SERVICE: &str = "lifehub";

pub fn load() -> Option<String> {
    if let Ok(t) = std::env::var("ATRIUM_EDGE_TOKEN")
        && !t.trim().is_empty()
    {
        return Some(t.trim().to_owned());
    }
    keychain()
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
