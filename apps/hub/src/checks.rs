//! Config validation for `--check-config` and startup.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;

use atrium_core::config::Config;
use chrono_tz::Tz;

/// Tailscale assigns IPv4 addresses from the CGNAT range 100.64.0.0/10.
fn is_tailnet_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 100 && (64..128).contains(&b)
}

/// Tailscale IPv6 addresses live in fd7a:115c:a1e0::/48.
fn is_tailnet_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
}

/// The hub may only listen on loopback or a tailnet address, never on a
/// wildcard or public address.
pub fn validate_bind(addr: SocketAddr) -> Result<(), String> {
    let ip = addr.ip();
    let ok = ip.is_loopback()
        || match ip {
            IpAddr::V4(v4) => is_tailnet_v4(v4),
            IpAddr::V6(v6) => is_tailnet_v6(v6),
        };
    if ok {
        Ok(())
    } else if ip.is_unspecified() {
        Err(format!(
            "hub.bind {addr} listens on every interface; use the tailnet IP or loopback"
        ))
    } else {
        Err(format!(
            "hub.bind {addr} is neither loopback nor a tailnet address (100.64.0.0/10, fd7a:115c:a1e0::/48)"
        ))
    }
}

/// `hub.timezone`, or UTC when unset.
pub fn timezone(config: &Config) -> Result<Tz, String> {
    match config.hub.timezone.as_deref() {
        None => Ok(Tz::UTC),
        Some(name) => name
            .parse()
            .map_err(|_| format!("hub.timezone {name:?} is not an IANA time zone")),
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// Checks a loaded config. Missing secrets are errors here; at startup the
/// caller downgrades them to warnings, since no connector needs them yet.
pub fn check(config: &Config, config_path: &Path) -> Report {
    let mut report = Report::default();
    if let Err(e) = validate_bind(config.hub.bind) {
        report.errors.push(e);
    }
    if let Err(e) = timezone(config) {
        report.errors.push(e);
    }
    for name in config.secret_env_vars() {
        match std::env::var(name) {
            Ok(v) if !v.trim().is_empty() => {}
            Ok(_) => report
                .errors
                .push(format!("secret env var {name} is empty")),
            Err(_) => report
                .errors
                .push(format!("secret env var {name} is not set")),
        }
    }
    for g in &config.google {
        if let Ok(text) = std::env::var(&g.credentials_env)
            && !text.trim().is_empty()
            && let Err(e) = atrium_google::ServiceAccountKey::parse(&text)
        {
            report.errors.push(format!("{}: {e}", g.credentials_env));
        }
        if g.show.iter().any(|s| s.calendar == "primary") {
            report.warnings.push(format!(
                "google account {:?} shows \"primary\": that is the service account's own calendar; use your calendar's id (your address)",
                g.id
            ));
        }
        if g.show.iter().any(|s| s.writable) && !g.writable {
            report.warnings.push(format!(
                "google account {:?} is read-only, so its calendars marked writable take no writes",
                g.id
            ));
        }
    }
    let config_dir = config_path
        .parent()
        .unwrap_or(Path::new("."))
        .join(&config.hub.config_dir);
    if !config_dir.is_dir() {
        report.warnings.push(format!(
            "hub.config_dir {} does not exist",
            config_dir.display()
        ));
    }
    // The hub refuses to start on a mapping it cannot parse.
    let mappings = config_dir.join("mappings");
    if mappings.is_dir()
        && let Err(e) = atrium_notion::connector::read_mappings_dir(&mappings)
    {
        report.errors.push(e.to_string());
    }
    if config.hub.data_dir.is_relative() {
        report.warnings.push(format!(
            "hub.data_dir {} is relative; use an absolute path in production",
            config.hub.data_dir.display()
        ));
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bind(s: &str) -> Result<(), String> {
        validate_bind(s.parse().unwrap())
    }

    #[test]
    fn allows_loopback_and_tailnet() {
        assert!(bind("127.0.0.1:7410").is_ok());
        assert!(bind("[::1]:7410").is_ok());
        assert!(bind("100.64.0.1:7410").is_ok());
        assert!(bind("100.127.255.254:7410").is_ok());
        assert!(bind("[fd7a:115c:a1e0::1]:7410").is_ok());
    }

    #[test]
    fn rejects_wildcard_and_other_addresses() {
        assert!(
            bind("0.0.0.0:7410")
                .unwrap_err()
                .contains("every interface")
        );
        assert!(bind("[::]:7410").is_err());
        assert!(bind("100.128.0.1:7410").is_err());
        assert!(bind("100.63.255.255:7410").is_err());
        assert!(bind("192.168.1.10:7410").is_err());
        assert!(bind("203.0.113.5:7410").is_err());
    }

    #[test]
    fn reports_missing_secrets_and_bad_bind() {
        let config = Config::from_yaml(
            "hub: { bind: '0.0.0.0:7410', data_dir: /var/lib/atrium }\n\
             notion: [{ id: personal, token_env: ATRIUM_TEST_SURELY_UNSET_TOKEN }]",
        )
        .unwrap();
        let report = check(&config, Path::new("/nonexistent/hub.yaml"));
        assert_eq!(report.errors.len(), 2, "{report:?}");
        assert!(report.errors[1].contains("ATRIUM_TEST_SURELY_UNSET_TOKEN"));
        assert_eq!(report.warnings.len(), 1, "{report:?}");
    }

    #[test]
    fn checks_google_keys_and_calendar_ids() {
        let var = "ATRIUM_TEST_GOOGLE_KEY_NOT_A_KEY";
        let config = Config::from_yaml(&format!(
            "hub: {{ bind: '127.0.0.1:7410', data_dir: /var/lib/atrium }}\n\
             google: [{{ id: personal, credentials_env: {var}, show: [{{ calendar: primary, writable: true }}] }}]"
        ))
        .unwrap();
        let report = check(&config, Path::new("/nonexistent/hub.yaml"));
        assert!(report.errors.iter().any(|e| e.contains(var)), "{report:?}");
        assert!(
            report.warnings.iter().any(|w| w.contains("primary")),
            "{report:?}"
        );
        assert!(
            report.warnings.iter().any(|w| w.contains("read-only")),
            "{report:?}"
        );
    }

    #[test]
    fn reports_mappings_the_hub_cannot_load() {
        let tmp = tempfile::tempdir().unwrap();
        let mappings = tmp.path().join("mappings");
        std::fs::create_dir(&mappings).unwrap();
        let example = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/mappings");
        for name in ["example.yaml", "example-calendar.yaml"] {
            std::fs::copy(Path::new(example).join(name), mappings.join(name)).unwrap();
        }
        let config =
            Config::from_yaml("hub: { bind: '127.0.0.1:7410', data_dir: /var/lib/atrium }")
                .unwrap();
        let config_path = tmp.path().join("hub.yaml");
        assert!(check(&config, &config_path).errors.is_empty());

        std::fs::write(mappings.join("empty.yaml"), "").unwrap();
        let report = check(&config, &config_path);
        assert_eq!(report.errors.len(), 1, "{report:?}");
        assert!(report.errors[0].contains("empty.yaml"), "{report:?}");
    }

    #[test]
    fn timezone_defaults_to_utc_and_rejects_unknown_names() {
        let mut config =
            Config::from_yaml("hub: { bind: '127.0.0.1:7410', data_dir: /d }").unwrap();
        assert_eq!(timezone(&config), Ok(Tz::UTC));
        config.hub.timezone = Some("Europe/Amsterdam".into());
        assert_eq!(timezone(&config), Ok(Tz::Europe__Amsterdam));
        config.hub.timezone = Some("Mars/Olympus".into());
        assert!(timezone(&config).is_err());
    }
}
