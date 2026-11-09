//! `probe`: what can the capture backend read in the app in front?
//!
//! The menu bar app has the same test under "Test capture…"; this is the
//! terminal version, with two extra switches. See docs/capture-probe.md.
//!
//! ```text
//! cargo run -p lifehub-capture --bin probe -- [--delay SECS] [--clipboard] [--attributes] [--tree]
//! ```

#[cfg(target_os = "macos")]
fn main() {
    use lifehub_capture::macos::probe::run;
    use lifehub_capture::macos::{MacPlatform, is_trusted};

    let (delay, options) = parse();
    if !is_trusted(true) {
        eprintln!(
            "Accessibility permission is missing. Allow this terminal app in System Settings →\n\
             Privacy & Security → Accessibility, then run the probe again."
        );
        std::process::exit(1);
    }
    for left in (1..=delay).rev() {
        eprint!("\rreading in {left}s: switch to the app and select some text… ");
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    eprintln!();
    print!("{}", run(&MacPlatform::new(), options).text);
}

#[cfg(not(target_os = "macos"))]
fn main() {
    let _ = parse();
    eprintln!("probe: no capture backend for this OS yet (Windows: UI Automation, planned)");
    std::process::exit(2);
}

#[cfg(target_os = "macos")]
use lifehub_capture::macos::probe::ProbeOptions;

#[cfg(not(target_os = "macos"))]
#[derive(Default)]
struct ProbeOptions {
    attributes: bool,
    clipboard: bool,
    tree: bool,
}

fn parse() -> (u64, ProbeOptions) {
    let mut delay = 4;
    let mut o = ProbeOptions::default();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--delay" => {
                delay = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage("--delay needs a number of seconds"));
            }
            "--clipboard" => o.clipboard = true,
            "--attributes" => o.attributes = true,
            "--tree" => o.tree = true,
            "-h" | "--help" => usage(""),
            other => usage(&format!("unknown argument {other}")),
        }
    }
    (delay, o)
}

fn usage(err: &str) -> ! {
    if !err.is_empty() {
        eprintln!("probe: {err}");
    }
    eprintln!(
        "usage: probe [--delay SECS] [--clipboard] [--attributes] [--tree]\n\
         \n  --delay SECS   wait before reading (default 4): switch apps and select text\n\
         \x20 --clipboard    also try the ⌘C fallback (briefly uses the clipboard)\n\
         \x20 --attributes   list every attribute the focused element supports\n\
         \x20 --tree         dump the accessibility elements around the selection (web content)"
    );
    std::process::exit(if err.is_empty() { 0 } else { 2 });
}
