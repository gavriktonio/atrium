//! The hub token: the `LIFEHUB_EDGE_TOKEN` env var (development), else the
//! OS keychain entry `lifehub` / `hub-token` (macOS Keychain, Windows
//! Credential Manager).

pub const SERVICE: &str = "lifehub";
pub const ACCOUNT: &str = "hub-token";

pub fn load() -> Option<String> {
    if let Ok(t) = std::env::var("LIFEHUB_EDGE_TOKEN")
        && !t.trim().is_empty()
    {
        return Some(t.trim().to_owned());
    }
    keychain()
}

#[cfg(any(target_os = "macos", windows))]
fn keychain() -> Option<String> {
    let entry = keyring::Entry::new(SERVICE, ACCOUNT).ok()?;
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
