//! Zet het icoon (assets/icon.ico) in het .exe-bestand, zodat Windows het overal toont.
//! Daarnaast krijgt de updater de commit mee waarvan deze build is gemaakt.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs/heads");
    println!("cargo:rerun-if-changed=.git/packed-refs");
    println!("cargo:rerun-if-env-changed=SPEECHCONTROL_BUILD_COMMIT");

    // GitHub Actions zet deze expliciete waarde op github.sha. Lokaal gebruiken we de huidige HEAD.
    let commit = std::env::var("SPEECHCONTROL_BUILD_COMMIT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| git(&["rev-parse", "HEAD"]))
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=SPEECHCONTROL_BUILD_COMMIT={commit}");

    let mut res = winresource::WindowsResource::new();
    res.set_icon_with_id("assets/icon.ico", "1");
    res.set("ProductName", "SpeechControl");
    res.set("FileDescription", "SpeechControl");
    res.compile()
        .expect("could not add the icon to the program");
}
