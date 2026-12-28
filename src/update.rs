//! Updates via the rolling `latest` GitHub release.
//!
//! The downloaded executable is started in a special helper mode. That helper waits for this
//! process to exit, replaces the old executable and starts the new one. Windows cannot overwrite
//! an executable while it is running, so the replacement cannot be done in the UI thread itself.

use crate::api;
use serde_json::Value;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, DETACHED_PROCESS, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

pub const VERSION: &str = env!("SPEECHCONTROL_BUILD_VERSION");
pub const BUILD_COMMIT: &str = env!("SPEECHCONTROL_BUILD_COMMIT");
pub const RELEASE_PAGE: &str = "https://github.com/Vharixce/SpeechControl/releases/tag/latest";

const RELEASE_API: &str =
    "https://api.github.com/repos/Vharixce/SpeechControl/releases/tags/latest";
const ASSET_NAME: &str = "SpeechControl.exe";
const METADATA_NAME: &str = "latest.json";
const APPLY_ARG: &str = "--apply-update";
const CLEANUP_ARG: &str = "--cleanup-update";
const MAX_JSON_BODY: u64 = 4 * 1024 * 1024;
const MAX_METADATA_BODY: u64 = 1024 * 1024;
const MAX_EXE_BODY: u64 = 128 * 1024 * 1024;
const DOWNLOAD_PREFIX: &str = "https://github.com/vharixce/speechcontrol/releases/download/";

#[derive(Clone, Debug)]
pub struct ReleaseInfo {
    pub version: String,
    pub commit: String,
    pub sha256: String,
    pub download_url: String,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct UpdateCheck {
    pub release: ReleaseInfo,
    pub available: bool,
}

#[derive(Clone, Debug)]
pub struct DownloadedUpdate {
    pub release: ReleaseInfo,
    pub path: PathBuf,
}

#[derive(Clone, Debug)]
pub enum UpdateResult {
    Checked(UpdateCheck),
    Downloaded(DownloadedUpdate),
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn asset<'a>(assets: &'a [Value], name: &str) -> Option<&'a Value> {
    assets.iter().find(|asset| {
        asset
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name))
    })
}

fn validate_download_url(url: &str) -> Result<(), String> {
    if url.to_ascii_lowercase().starts_with(DOWNLOAD_PREFIX) {
        Ok(())
    } else {
        Err("GitHub returned an unexpected download address".into())
    }
}

fn get(url: &str, accept: &str) -> Result<ureq::http::Response<ureq::Body>, String> {
    if url != RELEASE_API {
        validate_download_url(url)?;
    }
    let mut response = api::agent()
        .get(url)
        .header("User-Agent", format!("SpeechControl/{VERSION}"))
        .header("Accept", accept)
        .call()
        .map_err(|e| format!("Could not connect to GitHub: {e}"))?;
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status();
    let body = response
        .body_mut()
        .with_config()
        .limit(8192)
        .read_to_string()
        .unwrap_or_default();
    Err(format!("GitHub returned HTTP {status}: {}", body.trim()))
}

fn get_json(url: &str, accept: &str, limit: u64) -> Result<Value, String> {
    let mut response = get(url, accept)?;
    let body = response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_string()
        .map_err(|e| format!("Could not read the GitHub response: {e}"))?;
    serde_json::from_str(&body).map_err(|e| format!("GitHub returned invalid JSON: {e}"))
}

fn fetch_latest_release() -> Result<ReleaseInfo, String> {
    let value = get_json(RELEASE_API, "application/vnd.github+json", MAX_JSON_BODY).map_err(|e| {
        if e.contains("404") {
            format!("No rolling latest release exists yet. Run the GitHub Actions release workflow first ({e})")
        } else {
            e
        }
    })?;
    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .ok_or("The GitHub release has no assets")?;
    let executable =
        asset(assets, ASSET_NAME).ok_or(format!("The latest release has no {ASSET_NAME} asset"))?;
    let metadata_asset = asset(assets, METADATA_NAME)
        .ok_or(format!("The latest release has no {METADATA_NAME} asset"))?;
    let download_url = string_field(executable, "browser_download_url")
        .ok_or("The executable asset has no download URL")?;
    let metadata_url = string_field(metadata_asset, "browser_download_url")
        .ok_or("The metadata asset has no download URL")?;
    validate_download_url(download_url)?;
    validate_download_url(metadata_url)?;
    let metadata = get_json(metadata_url, "application/json", MAX_METADATA_BODY)?;
    let version =
        string_field(&metadata, "version").ok_or("The release metadata has no version")?;
    let commit = string_field(&metadata, "commit").ok_or("The release metadata has no commit")?;
    let sha256 = string_field(&metadata, "sha256").ok_or("The release metadata has no SHA-256")?;
    if commit.len() < 7 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("The release metadata contains an invalid commit".into());
    }
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("The release metadata contains an invalid SHA-256".into());
    }
    Ok(ReleaseInfo {
        version: version.to_string(),
        commit: commit.to_string(),
        sha256: sha256.to_ascii_lowercase(),
        download_url: download_url.to_string(),
        size: executable.get("size").and_then(Value::as_u64).unwrap_or(0),
    })
}

fn version_parts(version: &str) -> Option<Vec<u64>> {
    let version = version.trim().trim_start_matches(|c| c == 'v' || c == 'V');
    let core = version.split(['-', '+']).next()?;
    if core.is_empty() {
        return None;
    }
    core.split('.')
        .map(|part| part.parse::<u64>().ok())
        .collect()
}

fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if let (Some(left), Some(right)) = (version_parts(left), version_parts(right)) {
        for i in 0..left.len().max(right.len()) {
            let a = left.get(i).copied().unwrap_or(0);
            let b = right.get(i).copied().unwrap_or(0);
            match a.cmp(&b) {
                Ordering::Equal => {}
                other => return other,
            }
        }
        Ordering::Equal
    } else {
        left.cmp(right)
    }
}

fn normalized_commit(commit: &str) -> String {
    let commit = commit
        .trim()
        .trim_end_matches("-dirty")
        .to_ascii_lowercase();
    if commit == "unknown" {
        String::new()
    } else {
        commit
    }
}

fn commits_equal(left: &str, right: &str) -> bool {
    let left = normalized_commit(left);
    let right = normalized_commit(right);
    !left.is_empty()
        && !right.is_empty()
        && (left == right
            || (left.len() >= 7
                && right.len() >= 7
                && (left.starts_with(&right) || right.starts_with(&left))))
}

fn is_newer_build(
    current_version: &str,
    current_commit: &str,
    release_version: &str,
    release_commit: &str,
) -> bool {
    use std::cmp::Ordering;
    match compare_versions(release_version, current_version) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => {
            !normalized_commit(current_commit).is_empty()
                && !normalized_commit(release_commit).is_empty()
                && !commits_equal(current_commit, release_commit)
        }
    }
}

pub fn short_commit(commit: &str) -> String {
    let commit = normalized_commit(commit);
    if commit.is_empty() {
        "unknown".into()
    } else {
        commit.chars().take(12).collect()
    }
}

/// Fetch and compare the rolling release with the build embedded in this executable.
pub fn check_for_update() -> Result<UpdateCheck, String> {
    let release = fetch_latest_release()?;
    let available = is_newer_build(VERSION, BUILD_COMMIT, &release.version, &release.commit);
    Ok(UpdateCheck { release, available })
}

fn validate_pe(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() < 0x40 || &bytes[..2] != b"MZ" {
        return Err("The downloaded asset is not a Windows executable".into());
    }
    let offset = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
    let signature_end = offset
        .checked_add(4)
        .ok_or("The downloaded executable has an invalid PE header")?;
    if signature_end > bytes.len() || &bytes[offset..signature_end] != b"PE\0\0" {
        return Err("The downloaded asset is not a valid Windows executable".into());
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > u32::MAX as usize {
        return Err("The downloaded executable is too large to verify".into());
    }
    let mut digest = [0u8; 32];
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            bytes.as_ptr(),
            bytes.len() as u32,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    };
    if status < 0 {
        return Err(format!("SHA-256 verification failed (NTSTATUS {status})"));
    }
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn updates_dir() -> PathBuf {
    std::env::temp_dir().join("SpeechControl").join("updates")
}

fn is_update_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if !name.starts_with("SpeechControl-update-") {
        return false;
    }
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("exe") || extension.eq_ignore_ascii_case("download")
        })
}

fn is_cleanup_target(path: &Path) -> bool {
    let directory = updates_dir();
    path.parent() == Some(directory.as_path()) && is_update_file(path)
}

/// Remove superseded helpers and interrupted downloads from our dedicated temp directory.
fn prune_downloads(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if is_update_file(&path) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Download and verify the exact asset described by the release metadata.
pub fn download_update(release: &ReleaseInfo) -> Result<DownloadedUpdate, String> {
    validate_download_url(&release.download_url)?;
    let mut response = get(&release.download_url, "application/octet-stream")?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_EXE_BODY)
        .read_to_vec()
        .map_err(|e| format!("Downloading the update failed: {e}"))?;
    if release.size != 0 && bytes.len() as u64 != release.size {
        return Err(format!(
            "The downloaded file has the wrong size (expected {} bytes, got {})",
            release.size,
            bytes.len()
        ));
    }
    validate_pe(&bytes)?;
    let actual_hash = sha256_hex(&bytes)?;
    if actual_hash != release.sha256.to_ascii_lowercase() {
        return Err("The downloaded executable does not match the release SHA-256".into());
    }

    let directory = updates_dir();
    std::fs::create_dir_all(&directory)
        .map_err(|e| format!("Cannot create the update folder: {e}"))?;
    prune_downloads(&directory);
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = directory.join(format!(
        "SpeechControl-update-{}-{unique}.exe",
        std::process::id()
    ));
    let temporary = path.with_extension("download");
    if let Err(e) = std::fs::write(&temporary, &bytes) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("Cannot save the downloaded update: {e}"));
    }
    if let Err(e) = std::fs::rename(&temporary, &path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("Cannot prepare the downloaded update: {e}"));
    }
    Ok(DownloadedUpdate {
        release: release.clone(),
        path,
    })
}

fn detached_command(program: &Path) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    command
}

/// Start the downloaded copy in helper mode. The caller should exit immediately afterwards.
pub fn launch_installer(downloaded: &DownloadedUpdate) -> Result<(), String> {
    let target = std::env::current_exe()
        .map_err(|e| format!("Cannot locate the running executable: {e}"))?;
    if !downloaded.path.is_file() {
        return Err("The downloaded update is no longer available; check for updates again".into());
    }
    let mut command = detached_command(&downloaded.path);
    command
        .arg(APPLY_ARG)
        .arg(std::process::id().to_string())
        .arg(&target);
    command
        .spawn()
        .map_err(|e| format!("Cannot start the update helper: {e}"))?;
    Ok(())
}

fn wait_for_parent(pid: u32) -> Result<(), String> {
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        let error = unsafe { GetLastError() };
        if error == ERROR_INVALID_PARAMETER {
            return Ok(());
        }
        return Err(format!(
            "Cannot wait for Voice Control to close (Windows error {error})"
        ));
    }
    let result = unsafe { WaitForSingleObject(handle, 60_000) };
    let error = if result == WAIT_FAILED {
        unsafe { GetLastError() }
    } else {
        0
    };
    unsafe { CloseHandle(handle) };
    match result {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_TIMEOUT => Err(
            "Voice Control did not close within 60 seconds; the update was not installed".into(),
        ),
        WAIT_FAILED => Err(format!(
            "Waiting for Voice Control failed (Windows error {error})"
        )),
        _ => Err(format!(
            "Waiting for Voice Control returned an unexpected result ({result})"
        )),
    }
}

fn sibling_path(target: &Path, suffix: &str) -> PathBuf {
    let mut name = target
        .file_name()
        .unwrap_or_else(|| OsStr::new("SpeechControl.exe"))
        .to_os_string();
    name.push(suffix);
    target.with_file_name(name)
}

/// Copy to the target directory first, then swap the files so a failed copy leaves the old exe intact.
fn replace_with_backup(source: &Path, target: &Path) -> Result<Option<PathBuf>, String> {
    let suffix = format!(".update-{}", std::process::id());
    let temporary = sibling_path(target, &format!("{suffix}.new"));
    let backup = sibling_path(target, &format!("{suffix}.old"));
    let _ = std::fs::remove_file(&temporary);
    let _ = std::fs::remove_file(&backup);
    std::fs::copy(source, &temporary)
        .map_err(|e| format!("Cannot copy the new executable next to the old one: {e}"))?;
    let had_original = target.exists();
    if had_original {
        if let Err(e) = std::fs::rename(target, &backup) {
            let _ = std::fs::remove_file(&temporary);
            return Err(format!("Cannot move the old executable aside: {e}"));
        }
    }
    if let Err(e) = std::fs::rename(&temporary, target) {
        if had_original {
            let _ = std::fs::rename(&backup, target);
        }
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("Cannot install the new executable: {e}"));
    }
    Ok(had_original.then_some(backup))
}

fn restore_backup(target: &Path, backup: Option<PathBuf>) -> Result<(), String> {
    let _ = std::fs::remove_file(target);
    if let Some(backup) = backup {
        std::fs::rename(&backup, target)
            .map_err(|e| format!("Cannot restore the old executable: {e}"))?;
    }
    Ok(())
}

fn apply_update(pid: u32, target: &Path) -> Result<(), String> {
    wait_for_parent(pid)?;
    let source =
        std::env::current_exe().map_err(|e| format!("Cannot locate the update helper: {e}"))?;
    if source == target {
        Command::new(target)
            .spawn()
            .map_err(|e| format!("Cannot restart Voice Control: {e}"))?;
        return Ok(());
    }
    let backup = replace_with_backup(&source, target)?;
    let mut command = detached_command(target);
    command
        .arg(CLEANUP_ARG)
        .arg(std::process::id().to_string())
        .arg(&source);
    match command.spawn() {
        Ok(_) => {
            if let Some(backup) = backup {
                let _ = std::fs::remove_file(backup);
            }
            Ok(())
        }
        Err(e) => {
            let restore = restore_backup(target, backup);
            match restore {
                Ok(()) => Err(format!(
                    "Cannot start the updated Voice Control; the old version was restored: {e}"
                )),
                Err(restore_error) => Err(format!(
                    "Cannot start the updated Voice Control: {e}; {restore_error}"
                )),
            }
        }
    }
}

fn show_error(message: &str) {
    let text: Vec<u16> = format!("Voice Control update failed:\n\n{message}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let caption: Vec<u16> = "Voice Control\0".encode_utf16().collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn helper_arguments(args: &mut std::env::ArgsOs) -> Option<(u32, PathBuf)> {
    let pid = args
        .next()
        .and_then(|value| value.to_string_lossy().parse::<u32>().ok())?;
    let path = PathBuf::from(args.next()?);
    if path.as_os_str().is_empty() || args.next().is_some() {
        return None;
    }
    Some((pid, path))
}

/// Cleanup is best-effort and does not report an error after a successful update.
fn cleanup_source(pid: u32, source: &Path) {
    if !is_cleanup_target(source) {
        return;
    }
    if wait_for_parent(pid).is_ok() {
        let _ = std::fs::remove_file(source);
    }
}

/// Let the newly installed app remove the helper in the background after the installer exits.
pub fn cleanup_from_args() {
    let mut args = std::env::args_os();
    args.next();
    let Some(flag) = args.next() else {
        return;
    };
    if flag.as_os_str() != OsStr::new(CLEANUP_ARG) {
        return;
    }
    if let Some((pid, source)) = helper_arguments(&mut args) {
        std::thread::spawn(move || cleanup_source(pid, &source));
    }
}

/// Handle the private helper command line before any UI, audio or global-hotkey threads start.
/// Returns `None` for a normal launch and an exit code for a helper launch.
pub fn apply_from_args() -> Option<i32> {
    let mut args = std::env::args_os();
    args.next()?;
    let flag = args.next()?;
    if flag.as_os_str() != OsStr::new(APPLY_ARG) {
        return None;
    }
    let Some((pid, target)) = helper_arguments(&mut args) else {
        show_error("Invalid update helper arguments");
        return Some(1);
    };
    let result = apply_update(pid, &target);
    if let Err(error) = &result {
        show_error(error);
    }
    Some(if result.is_ok() { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_version_matches_the_package_version() {
        let mut parts = env!("CARGO_PKG_VERSION").split('.');
        let expected = format!("{}.{}", parts.next().unwrap(), parts.next().unwrap());
        assert_eq!(VERSION, expected);
    }

    #[test]
    fn versions_and_commits_determine_updates() {
        assert!(is_newer_build("1.1", "aaaaaaaaaaa", "1.2", "bbbbbbbbbbb"));
        assert!(is_newer_build("1.9", "aaaaaaaaaaa", "2.0", "bbbbbbbbbbb"));
        assert!(!is_newer_build("2.0", "aaaaaaaaaaa", "1.9", "bbbbbbbbbbb"));
        assert!(is_newer_build(
            "0.1.0",
            "aaaaaaaaaaa",
            "0.2.0",
            "bbbbbbbbbbb"
        ));
        assert!(!is_newer_build(
            "0.2.0",
            "aaaaaaaaaaa",
            "0.1.0",
            "bbbbbbbbbbb"
        ));
        assert!(is_newer_build(
            "0.1.0",
            "aaaaaaaaaaa",
            "v0.1.0",
            "bbbbbbbbbbb"
        ));
        assert!(!is_newer_build(
            "0.1.0",
            "aaaaaaaaaaa",
            "0.1.0",
            "aaaaaaaaaaa"
        ));
        assert!(!is_newer_build("0.1.0", "aaaaaaaaaaa", "0.1.0", "aaaaaaa"));
        assert!(!is_newer_build("0.1.0", "unknown", "0.1.0", "bbbbbbbbbbb"));
    }

    #[test]
    fn pe_validation_rejects_html_and_accepts_a_minimal_pe() {
        assert!(validate_pe(b"<html>not an exe</html>").is_err());
        let mut pe = vec![0u8; 128];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&64u32.to_le_bytes());
        pe[64..68].copy_from_slice(b"PE\0\0");
        assert!(validate_pe(&pe).is_ok());
    }

    #[test]
    fn github_download_urls_are_restricted() {
        assert!(validate_download_url("https://github.com/Vharixce/SpeechControl/releases/download/latest/SpeechControl.exe").is_ok());
        assert!(validate_download_url("https://example.com/SpeechControl.exe").is_err());
    }

    #[test]
    fn sha256_matches_the_standard_abc_vector() {
        assert_eq!(
            sha256_hex(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn pruning_removes_only_speechcontrol_downloads() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "speechcontrol-prune-test-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let old = directory.join("SpeechControl-update-old.exe");
        let interrupted = directory.join("SpeechControl-update-old.download");
        let unrelated = directory.join("keep.txt");
        std::fs::write(&old, b"old").unwrap();
        std::fs::write(&interrupted, b"partial").unwrap();
        std::fs::write(&unrelated, b"keep").unwrap();

        assert!(is_cleanup_target(
            &updates_dir().join("SpeechControl-update-test.exe")
        ));
        assert!(!is_cleanup_target(&old));
        prune_downloads(&directory);
        assert!(!old.exists());
        assert!(!interrupted.exists());
        assert!(unrelated.exists());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn replacement_and_restore_keep_the_old_executable() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "speechcontrol-update-test-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let source = directory.join("source.exe");
        let target = directory.join("SpeechControl.exe");
        std::fs::write(&source, b"new").unwrap();
        std::fs::write(&target, b"old").unwrap();

        let backup = replace_with_backup(&source, &target).unwrap().unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new".to_vec());
        assert_eq!(std::fs::read(&backup).unwrap(), b"old".to_vec());

        restore_backup(&target, Some(backup)).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"old".to_vec());
        std::fs::remove_dir_all(directory).unwrap();
    }
}
