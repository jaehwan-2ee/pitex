//! Self-update — check GitHub Releases for a newer tag, download the
//! platform asset, and hand it to the platform installer.
//!
//! `curl` does the HTTP work on every platform (the .deb depends on it;
//! macOS and Windows 10+ ship it), so the feature needs no extra crate and
//! follows the same process-run model as the rest of the app.
//! Everything here is blocking — callers always run it on a worker thread,
//! never the GTK main loop.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const USER_AGENT: &str = "pitex-update";

/// One release entry reduced to what the updater needs.
#[derive(Clone, Debug)]
pub struct UpdateInfo {
    /// Tag as published (`v1.0.3`).
    pub tag: String,
    /// Chosen asset's file name (`Pitex-v1.0.3-windows-amd64.zip`).
    pub asset_name: String,
    /// Direct download URL for the chosen asset.
    pub asset_url: String,
    /// Direct download URL for the release's `SHA256SUMS` asset.
    pub checksums_url: String,
}

/// What `install` decided to do — the UI maps each variant to a toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    /// Package installed — a restart finishes the update.
    AwaitingRestart,
    /// The updater script was launched; the caller should exit so it can
    /// swap the binaries.
    ExitRequested,
    /// An interactive terminal was opened with the install command.
    HandedToTerminal,
    /// Automatic install was not possible; the downloaded file was opened
    /// for a manual install.
    ManualFallback,
}

pub(crate) fn curl(arguments: &[impl AsRef<std::ffi::OsStr>], timeout_secs: u64) -> Result<Vec<u8>, String> {
    let mut command = Command::new("curl");
    command
        .arg("--max-time")
        .arg(timeout_secs.to_string())
        .args(arguments)
        .stdin(std::process::Stdio::null());
    // A background download must not pop a console window on Windows.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = command
        .output()
        .map_err(|e| format!("curl could not be started: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "Download failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

#[cfg(test)]
thread_local! {
    static ALLOW_FILE_URLS_FOR_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
struct AllowFileUrlsGuard(bool);

#[cfg(test)]
impl Drop for AllowFileUrlsGuard {
    fn drop(&mut self) {
        ALLOW_FILE_URLS_FOR_TEST.with(|flag| flag.set(self.0));
    }
}

#[cfg(test)]
fn allow_file_urls_for_test() -> AllowFileUrlsGuard {
    let prev = ALLOW_FILE_URLS_FOR_TEST.with(|flag| flag.replace(true));
    AllowFileUrlsGuard(prev)
}

/// Enforces `https://` for every updater network call (R14L-60). In unit tests
/// only, an explicit RAII guard permits `file://` fixture URLs without ever
/// allowing `http://` or other schemes.
fn validate_update_url(url: &str) -> Result<&'static str, String> {
    if url.is_empty() || url.starts_with('-') || url.chars().any(char::is_control) {
        return Err(format!("Refusing invalid update URL: {url}"));
    }
    if url.starts_with("https://") {
        if url.chars().any(char::is_whitespace) {
            return Err(format!("Refusing invalid update URL: {url}"));
        }
        return Ok("=https");
    }
    #[cfg(test)]
    if ALLOW_FILE_URLS_FOR_TEST.with(|flag| flag.get()) && url.starts_with("file://") {
        return Ok("=file");
    }
    Err(format!("Refusing non-HTTPS update URL: {url}"))
}

fn curl_https(
    url: &str,
    headers: &[&str],
    output: Option<&Path>,
    timeout_secs: u64,
) -> Result<Vec<u8>, String> {
    let proto = validate_update_url(url)?;
    let mut arguments: Vec<std::ffi::OsString> = vec![
        "-fsSL".into(),
        "--proto".into(),
        proto.into(),
        "--proto-redir".into(),
        proto.into(),
    ];
    for header in headers {
        arguments.push("-H".into());
        arguments.push((*header).into());
    }
    if let Some(path) = output {
        arguments.push("-o".into());
        arguments.push(path.as_os_str().to_os_string());
    }
    arguments.push("--".into());
    arguments.push(url.into());
    curl(&arguments, timeout_secs)
}

/// Ensures `name` is a single safe path component (no `/`, `\`, `:`, `..`,
/// NUL, or control characters) so `request.join(&name)` can never escape the
/// download directory (R14L-60).
fn is_safe_asset_name(name: &str) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains("..")
        || name.contains(['/', '\\', ':', '\0'])
        || name.chars().any(char::is_control)
    {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

fn matches_release_asset(name: &str, tag: &str, nightly: bool, suffix: &str) -> bool {
    if !is_safe_asset_name(name) {
        return false;
    }
    if nightly {
        name == format!("Pitex-Nightly-{tag}-{suffix}")
    } else {
        let without_v = tag.strip_prefix('v').unwrap_or(tag);
        name == format!("Pitex-{tag}-{suffix}")
            || (without_v != tag && name == format!("Pitex-{without_v}-{suffix}"))
    }
}

/// Minimal streaming FIPS 180-4 SHA-256 so `update.rs` stays dependency-free
/// for both `pitex-shell` and `Tools/Native/src/bin/check-updates.rs`.
struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_bytes: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buffer: [0u8; 64],
            buffer_len: 0,
            total_bytes: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
            0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
            0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
            0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
            0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
            0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
            0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
        ];
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                Self::compress(&mut self.state, &block);
                self.buffer_len = 0;
            }
        }
        let mut chunks = data.chunks_exact(64);
        for chunk in &mut chunks {
            let block: &[u8; 64] = chunk.try_into().expect("64-byte chunk");
            Self::compress(&mut self.state, block);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.buffer[..rem.len()].copy_from_slice(rem);
            self.buffer_len = rem.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_bytes.wrapping_mul(8);
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;
        if self.buffer_len > 56 {
            self.buffer[self.buffer_len..].fill(0);
            let block = self.buffer;
            Self::compress(&mut self.state, &block);
            self.buffer_len = 0;
        }
        self.buffer[self.buffer_len..56].fill(0);
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        Self::compress(&mut self.state, &block);
        let mut hex = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{word:08x}");
        }
        hex
    }
}

fn sha256_file_hex(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("Could not read downloaded update: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| format!("Could not hash downloaded update: {e}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hasher.finalize_hex())
}

fn expected_sha256_from_sums(sums: &str, asset_name: &str) -> Result<String, String> {
    let mut found: Option<String> = None;
    for raw_line in sums.lines() {
        let line = raw_line.trim_end_matches('\r');
        let bytes = line.as_bytes();
        // GNU sha256sum / BSD shasum format: "<64-hex>  <name>" or "<64-hex> *<name>"
        if bytes.len() < 67 || !bytes[..64].iter().all(u8::is_ascii_hexdigit) {
            continue;
        }
        let (digest, rest) = line.split_at(64);
        let Some(after_space) = rest.strip_prefix(' ') else {
            continue;
        };
        let Some(file_field) = after_space
            .strip_prefix(' ')
            .or_else(|| after_space.strip_prefix('*'))
        else {
            continue;
        };
        let entry_name = file_field.strip_prefix("./").unwrap_or(file_field);
        if entry_name == asset_name {
            let normalized = digest.to_ascii_lowercase();
            if let Some(prev) = &found {
                if prev != &normalized {
                    return Err(format!("Conflicting SHA256SUMS entries for {asset_name}."));
                }
            } else {
                found = Some(normalized);
            }
        }
    }
    found.ok_or_else(|| format!("SHA256SUMS does not contain a checksum for {asset_name}."))
}

/// `GET` the latest release and pick this platform's asset. Runs the same
/// `releases/latest` lookup on every OS; only the asset filter differs.
fn latest_release() -> Result<UpdateInfo, String> {
    let user_agent = format!("User-Agent: {USER_AGENT}");
    let body = curl_https(
        crate::identity::current().release_api,
        &["Accept: application/vnd.github+json", &user_agent],
        None,
        20,
    )?;
    let json: serde_json::Value =
        serde_json::from_slice(&body).map_err(|e| format!("Bad release response: {e}"))?;
    let assets = json
        .get("assets")
        .and_then(|a| a.as_array())
        .ok_or_else(|| "The release response has no assets.".to_string())?;
    let tag = if crate::identity::current().is_nightly {
        // The nightly release carries a manifest with the real version string.
        let manifest_url = assets
            .iter()
            .find_map(|asset| {
                let name = asset.get("name")?.as_str()?;
                if name != "nightly.json" {
                    return None;
                }
                asset.get("browser_download_url")?.as_str().map(String::from)
            })
            .ok_or_else(|| "No nightly manifest in the release.".to_string())?;
        let manifest = curl_https(
            &manifest_url,
            &["Accept: application/json", &user_agent],
            None,
            20,
        )?;
        let manifest_json: serde_json::Value =
            serde_json::from_slice(&manifest).map_err(|e| format!("Bad nightly manifest: {e}"))?;
        manifest_json
            .get("version")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "The nightly manifest has no version.".to_string())?
            .to_string()
    } else {
        json.get("tag_name")
            .and_then(|t| t.as_str())
            .ok_or_else(|| "The latest release has no tag.".to_string())?
            .to_string()
    };
    select_asset(assets, tag, crate::identity::current().is_nightly, asset_suffixes())
}

fn select_asset(
    assets: &[serde_json::Value],
    tag: String,
    nightly: bool,
    suffixes: &[&str],
) -> Result<UpdateInfo, String> {
    let checksums_url = assets
        .iter()
        .find_map(|asset| {
            let name = asset.get("name")?.as_str()?;
            if name != "SHA256SUMS" {
                return None;
            }
            let url = asset.get("browser_download_url")?.as_str()?;
            validate_update_url(url).ok()?;
            Some(url.to_string())
        })
        .ok_or_else(|| format!("No valid SHA256SUMS asset in release {tag}."))?;
    // Preferred asset first — e.g. Windows favors the setup.exe installer
    // and only falls back to the portable zip if a release lacks one.
    let asset = suffixes
        .iter()
        .find_map(|suffix| {
            assets.iter().find_map(|asset| {
                let name = asset.get("name")?.as_str()?;
                if !matches_release_asset(name, &tag, nightly, suffix) {
                    return None;
                }
                let url = asset.get("browser_download_url")?.as_str()?;
                validate_update_url(url).ok()?;
                Some((name.to_string(), url.to_string()))
            })
        })
        .ok_or_else(|| format!("No suitable asset in release {tag}."))?;
    Ok(UpdateInfo {
        tag,
        asset_name: asset.0,
        asset_url: asset.1,
        checksums_url,
    })
}

/// Asset name tails this platform's packages use, most preferred first.
#[cfg(target_os = "macos")]
fn asset_suffixes() -> &'static [&'static str] {
    &["macos-arm64.dmg"]
}
/// Windows prefers the per-user NSIS installer for installed copies (which
/// carry `uninstall.exe`), and the portable zip for portable copies so they
/// update in place instead of reinstalling to `%LOCALAPPDATA%\Programs` on
/// every launch (R6-87).
#[cfg(any(windows, test))]
fn is_installed_windows_copy(exe: &Path) -> bool {
    exe.parent()
        .and_then(|bin| bin.parent())
        .is_some_and(|root| root.join("uninstall.exe").is_file())
}

#[cfg(any(windows, test))]
fn windows_asset_suffixes_for_exe(exe: Option<&Path>) -> &'static [&'static str] {
    if exe.is_some_and(is_installed_windows_copy) {
        &["windows-amd64-setup.exe", "windows-amd64.zip"]
    } else {
        &["windows-amd64.zip", "windows-amd64-setup.exe"]
    }
}

#[cfg(windows)]
fn asset_suffixes() -> &'static [&'static str] {
    windows_asset_suffixes_for_exe(std::env::current_exe().ok().as_deref())
}
/// Linux picks the deb matching the distro: the 22.04 compat package for
/// Ubuntu 22.04 and its derivatives (Mint 21, Pop!_OS 22.04, etc. — no
/// VTE-GTK4 there), the full package elsewhere (R6-89).
#[cfg(all(unix, not(target_os = "macos")))]
fn asset_suffixes() -> &'static [&'static str] {
    if is_ubuntu_2204() {
        &["ubuntu22.04-amd64.deb"]
    } else {
        &["ubuntu24.04-amd64.deb"]
    }
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn is_ubuntu_2204_os_release(text: &str) -> bool {
    let field = |key: &str| {
        text.lines()
            .find_map(|line| line.trim().strip_prefix(key))
            .map(|value| value.trim().trim_matches(|c| c == '"' || c == '\''))
            .unwrap_or_default()
    };
    let ubuntu_codename = field("UBUNTU_CODENAME=");
    if ubuntu_codename == "jammy" {
        return true;
    }
    let id = field("ID=");
    let version = field("VERSION_ID=");
    let version_codename = field("VERSION_CODENAME=");
    id == "ubuntu" && (version.starts_with("22.04") || version_codename == "jammy")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn is_ubuntu_2204() -> bool {
    std::fs::read_to_string("/etc/os-release")
        .is_ok_and(|text| is_ubuntu_2204_os_release(&text))
}

/// `v1.0.3` vs `1.0.2` — numeric component compare, suffix-free tags only.
fn version_newer(tag: &str, current: &str) -> bool {
    fn parts(s: &str) -> Vec<u64> {
        s.trim_start_matches('v')
            .split('.')
            .map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0))
            .collect()
    }
    let (new, old) = (parts(tag), parts(current));
    for i in 0..new.len().max(old.len()) {
        let (n, o) = (new.get(i).copied().unwrap_or(0), old.get(i).copied().unwrap_or(0));
        if n != o {
            return n > o;
        }
    }
    false
}

/// Check whether the latest release is newer than `current` (e.g. `1.0.2`).
pub fn check_for_update(current: &str) -> Result<Option<UpdateInfo>, String> {
    let info = latest_release()?;
    if version_newer(&info.tag, current) {
        Ok(Some(info))
    } else {
        Ok(None)
    }
}

static INSTALLING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// This process's claim on the update, a lock on one file every window
/// shares: held from the download to the end of the install, and while an
/// armed Windows helper waits for this process to exit (a window at its
/// exit prompt still owns the update; it ends with the process).
static CLAIM: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);

const ANOTHER_WINDOW: &str = "Another window is already installing this update.";

/// Takes the cross-window claim under `root`, or keeps the one this
/// process already holds. Fails while another window holds it.
fn claim_install(root: &Path) -> Result<(), String> {
    let mut claim = CLAIM.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if claim.is_some() {
        return Ok(());
    }
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    match document_session_core::try_lock_file(&root.join("install.lock"), true) {
        Ok(Some(file)) => {
            *claim = Some(file);
            Ok(())
        }
        Ok(None) => Err(ANOTHER_WINDOW.to_string()),
        Err(error) => Err(error.to_string()),
    }
}

fn release_install() {
    if let Some(file) = CLAIM
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    {
        document_session_core::unlock_file(file);
    }
}

/// Set while an install command waits or runs in a terminal window.
static IN_TERMINAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const IN_TERMINAL_MESSAGE: &str = "The update is already being installed in a terminal window.";

/// `command` wrapped so the terminal acquires `ready_lock` (signalling that
/// it started) and then holds the shared `shared_lock` (`updates/install.lock`)
/// for the full lifetime of `command`. Closing the originating Pitex window
/// therefore does not release the shared claim while the terminal is still
/// running or waiting at `sudo` (R6B-35).
#[cfg(all(unix, not(target_os = "macos")))]
fn terminal_command_holding(ready_lock: &Path, shared_lock: &Path, staging: &Path, command: &str) -> String {
    let inner = format!(
        "flock {} sh -c {}",
        shell_quote(&shared_lock.to_string_lossy()),
        shell_quote(command),
    );
    format!(
        "flock {} sh -c {} || rm -rf -- {}",
        shell_quote(&ready_lock.to_string_lossy()),
        shell_quote(&inner),
        shell_quote(&staging.to_string_lossy()),
    )
}

/// After a terminal took the install: once the terminal acquires `ready_lock`,
/// hand off `CLAIM` by releasing this process's fd so the terminal's inner
/// `flock` immediately owns `updates/install.lock` independently of this
/// window. Keep `IN_TERMINAL` set until the terminal exits and drops
/// `ready_lock` (R6B-35). If `ready_lock` is never acquired before `start`
/// expires, remove `staging` so `/tmp/pitex-update-*` is not leaked (R14L-64).
#[cfg(all(unix, not(target_os = "macos")))]
fn hold_claim_for_terminal(ready_lock: PathBuf, staging: PathBuf, start: Duration, poll: Duration) {
    IN_TERMINAL.store(true, std::sync::atomic::Ordering::Release);
    std::thread::spawn(move || {
        let held = || matches!(document_session_core::try_lock_file(&ready_lock, true), Ok(None));
        let deadline = std::time::Instant::now() + start;
        let mut acquired = false;
        while std::time::Instant::now() < deadline {
            if !staging.exists() {
                acquired = true;
                break;
            }
            if held() {
                acquired = true;
                break;
            }
            std::thread::sleep(poll);
        }
        if !acquired && staging.exists() {
            match document_session_core::try_lock_file(&ready_lock, true) {
                Ok(Some(_guard)) => {
                    let _ = std::fs::remove_dir_all(&staging);
                }
                Ok(None) => {
                    acquired = true;
                }
                Err(_) => {
                    let _ = std::fs::remove_dir_all(&staging);
                }
            }
        }
        // Transfer the shared `install.lock` to the terminal (or release it if
        // the terminal never started within `start`).
        release_install();
        if acquired {
            while staging.exists() && held() {
                std::thread::sleep(poll);
            }
            if staging.exists() {
                let _ = std::fs::remove_dir_all(&staging);
            }
        }
        IN_TERMINAL.store(false, std::sync::atomic::Ordering::Release);
    });
}

/// Download the asset and install it. Every call downloads into its own
/// request directory, so another window fetching the same release — or
/// failing halfway — never rewrites the file this call installs. One
/// install runs at a time, across every window: the others are told it is
/// in progress.
pub fn download_and_install(info: &UpdateInfo) -> Result<InstallOutcome, String> {
    let Ok(_installing) = INSTALLING.try_lock() else {
        return Err("Another update is already being installed.".to_string());
    };
    if IN_TERMINAL.load(std::sync::atomic::Ordering::Acquire) {
        return Err(IN_TERMINAL_MESSAGE.to_string());
    }
    // R9W-15: refuse before the download, not after it.
    #[cfg(windows)]
    ensure_no_other_windows_open()?;
    let root = download_directory()?;
    claim_install(&root)?;
    reclaim_partial_downloads(&root);
    let downloaded = download_into(&root, info);
    let outcome = downloaded.as_ref().map_err(String::clone).and_then(|downloaded| install(downloaded, info));
    // A terminal install keeps the claim until its command ends (`hold_claim_for_terminal`).
    if !matches!(outcome, Ok(InstallOutcome::ExitRequested | InstallOutcome::HandedToTerminal)) {
        release_install();
    }
    let downloaded = downloaded?;
    if !keeps_download(&outcome) {
        if let Some(request) = downloaded.parent() {
            let _ = std::fs::remove_dir_all(request);
        }
    }
    outcome
}

/// Linux installs from its own /tmp copy. On Windows the helper (or the
/// user, after a reveal) still needs the file, and the helper removes it;
/// a refused or failed install reveals nothing, so its copy goes (R9W-15).
fn keeps_download(outcome: &Result<InstallOutcome, String>) -> bool {
    cfg!(windows) && outcome.is_ok()
}

/// Ends the name of a download until it is complete and verified.
const PARTIAL_SUFFIX: &str = ".partial";

/// Removes the downloads that ended with their window: the thread that would
/// have cleaned up is gone. For the holder of the claim, so no other window is
/// downloading. A curl that outlived its window stops after ten minutes, so an
/// hour without a write means nobody is writing. A request directory with a
/// finished asset, a helper or its log has no partial file and is not touched.
fn reclaim_partial_downloads(root: &Path) {
    let is_request = |name: &str| {
        name.len() == 36
            && name.bytes().enumerate().all(|(at, byte)| match at {
                8 | 13 | 18 | 23 => byte == b'-',
                _ => byte.is_ascii_hexdigit(),
            })
    };
    let entries = |directory: &Path| std::fs::read_dir(directory).into_iter().flatten().flatten();
    for request in entries(root) {
        if !request.file_name().to_str().is_some_and(is_request) || !request.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        for file in entries(&request.path()) {
            let abandoned = file.file_name().to_string_lossy().ends_with(PARTIAL_SUFFIX)
                && std::fs::symlink_metadata(file.path()).is_ok_and(|meta| {
                    meta.is_file()
                        && meta.modified().is_ok_and(|written| {
                            written.elapsed().is_ok_and(|age| age > Duration::from_secs(60 * 60))
                        })
                });
            if abandoned && std::fs::remove_file(file.path()).is_ok() {
                // Only an empty one goes.
                let _ = std::fs::remove_dir(request.path());
            }
        }
    }
}

/// Download into a fresh `<root>/<uuid>/` directory; the file name is kept
/// so installers see the versioned name, and marked partial until then. Verifies the downloaded file's
/// SHA-256 digest against the release's `SHA256SUMS` before returning (R14L-60).
/// A failed download or checksum mismatch removes its own directory and nothing else.
fn download_into(root: &Path, info: &UpdateInfo) -> Result<PathBuf, String> {
    if !is_safe_asset_name(&info.asset_name) {
        return Err(format!("Refusing unsafe update asset name: {}", info.asset_name));
    }
    validate_update_url(&info.asset_url)?;
    validate_update_url(&info.checksums_url)?;
    let user_agent = format!("User-Agent: {USER_AGENT}");
    let sums_bytes = curl_https(&info.checksums_url, &[&user_agent], None, 20)?;
    let sums_text = std::str::from_utf8(&sums_bytes)
        .map_err(|_| "SHA256SUMS is not valid UTF-8.".to_string())?;
    let expected = expected_sha256_from_sums(sums_text, &info.asset_name)?;
    let request = root.join(crate::model::uuid_v4());
    std::fs::create_dir_all(&request).map_err(|e| e.to_string())?;
    let path = request.join(&info.asset_name);
    let partial = request.join(format!("{}{PARTIAL_SUFFIX}", info.asset_name));
    // The native path: a lossy one would write somewhere `install` never reads.
    if let Err(error) = curl_https(&info.asset_url, &[&user_agent], Some(&partial), 600) {
        let _ = std::fs::remove_dir_all(&request);
        return Err(error);
    }
    match sha256_file_hex(&partial) {
        Ok(actual) if actual == expected => match std::fs::rename(&partial, &path) {
            Ok(()) => Ok(path),
            Err(error) => {
                let _ = std::fs::remove_dir_all(&request);
                Err(error.to_string())
            }
        },
        Ok(actual) => {
            let _ = std::fs::remove_dir_all(&request);
            Err(format!(
                "Update checksum mismatch for {}: expected {expected}, got {actual}.",
                info.asset_name
            ))
        }
        Err(error) => {
            let _ = std::fs::remove_dir_all(&request);
            Err(error)
        }
    }
}

fn download_directory() -> Result<PathBuf, String> {
    dirs::cache_dir()
        .map(|d| d.join(crate::identity::current().cache_dir_name).join("updates"))
        .ok_or_else(|| "Could not resolve the cache directory.".to_string())
}

/// Install a downloaded asset — per-platform mechanics.
fn install(downloaded: &Path, info: &UpdateInfo) -> Result<InstallOutcome, String> {
    install_impl(downloaded, info)
}

/// Debian package: `pkexec apt install` shows the polkit prompt and swaps
/// the binary in place; the running app keeps its mapped pages so a manual
/// restart finishes the update. Without polkit, the same command goes to an
/// interactive terminal (`sudo`).
#[cfg(all(unix, not(target_os = "macos")))]
fn install_impl(downloaded: &Path, info: &UpdateInfo) -> Result<InstallOutcome, String> {
    // apt's `_apt` sandbox user can't read files under $HOME (0700 on
    // Ubuntu 24.04), which makes `apt install ./file.deb` warn "Download is
    // performed unsandboxed as root" — and fail outright on some setups.
    // Stage the package in /tmp, world-readable, before elevating.
    // TMPDIR can also be inside a private home; /tmp is accessible to `_apt`.
    let staging = Path::new("/tmp").join(format!("{}-update-{}", crate::identity::current().temp_prefix, crate::model::uuid_v4()));
    std::fs::create_dir(&staging).map_err(|e| e.to_string())?;
    let staged = staging.join(format!("{}.deb", crate::identity::current().linux_package_name));
    use std::os::unix::fs::PermissionsExt;
    // Keep the directory private until the complete package is readable.
    if let Err(error) = std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o700))
        .and_then(|_| std::fs::copy(downloaded, &staged).map(|_| ()))
        .and_then(|_| std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o644)))
        .and_then(|_| std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755))) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!("Could not stage the update package: {error}"));
    }
    let deb = staged.to_string_lossy().into_owned();
    let elevated = Command::new("pkexec")
        .args(["apt", "install", "-y", &deb])
        .stdin(std::process::Stdio::null())
        .status();
    match elevated {
        Ok(status) if status.success() => {
            let installed = Command::new("dpkg-query")
                .args(["-W", "-f=${Status} ${Version}", crate::identity::current().linux_package_name])
                .output();
            let _ = std::fs::remove_dir_all(&staging);
            let installed = installed.map_err(|e| e.to_string())?;
            let text = String::from_utf8_lossy(&installed.stdout);
            if installed.status.success() && text.strip_prefix("install ok installed ")
                .is_some_and(|version| !version_newer(&info.tag, version.trim())) {
                return Ok(InstallOutcome::AwaitingRestart);
            }
            return Err(format!("{} was not installed: {}", info.tag, text.trim()));
        }
        Ok(status) if pkexec_dismissed(status.code()) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err("The update was cancelled.".into());
        }
        _ => {}
    }
    // No polkit agent (or it failed): hand the install to the user.
    // The terminal acquires `ready_lock` and then takes ownership of the
    // shared `updates/install.lock` so closing this window keeps the claim
    // alive until the terminal finishes (R6B-35).
    let ready_lock = staging.join("terminal.lock");
    let shared_lock = download_directory()
        .map(|root| root.join("install.lock"))
        .unwrap_or_else(|_| staging.join("install.lock"));
    let command = format!("sudo apt install -y {}; rm -rf -- {}", shell_quote(&deb), shell_quote(&staging.to_string_lossy()));
    if crate::compat::run_in_external_terminal(&terminal_command_holding(&ready_lock, &shared_lock, &staging, &command), None) {
        hold_claim_for_terminal(ready_lock, staging, Duration::from_secs(60), Duration::from_millis(50));
        return Ok(InstallOutcome::HandedToTerminal);
    }
    reveal(&staged);
    Ok(InstallOutcome::ManualFallback)
}

/// R9L-11: `pkexec` exits 126 when the user dismissed the authentication
/// dialog (`man pkexec`); 127 (not authorized, no agent) still falls back
/// to the terminal.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn pkexec_dismissed(code: Option<i32>) -> bool {
    code == Some(126)
}

#[cfg(windows)]
const OTHER_WINDOWS_OPEN: &str = "Close the other Pitex windows before installing the update.";

/// Parses `tasklist /FI "IMAGENAME eq <exe>" /FO CSV /NH` output and returns
/// PIDs of other running processes with the same image name (R6-54).
#[cfg(any(windows, test))]
fn other_pids_from_tasklist_csv(csv: &str, exe_name: &str, self_pid: u32) -> Vec<u32> {
    let mut others = Vec::new();
    for line in csv.lines() {
        let mut fields = line.trim().split("\",\"");
        let Some(image) = fields.next().map(|s| s.trim_matches('"')) else {
            continue;
        };
        let Some(pid_str) = fields.next().map(|s| s.trim_matches('"')) else {
            continue;
        };
        if image.eq_ignore_ascii_case(exe_name) {
            if let Ok(pid) = pid_str.parse::<u32>() {
                if pid != self_pid {
                    others.push(pid);
                }
            }
        }
    }
    others
}

#[cfg(any(windows, test))]
fn resolve_windows_system32_tool_from(system_root: Option<&std::ffi::OsStr>, tool: &str) -> PathBuf {
    let root = system_root
        .filter(|r| !r.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join(tool)
}

#[cfg(windows)]
fn resolve_windows_system32_tool(tool: &str) -> PathBuf {
    resolve_windows_system32_tool_from(std::env::var_os("SystemRoot").as_deref(), tool)
}

#[cfg(windows)]
fn ensure_no_other_windows_open() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let exe_name = crate::identity::current().windows_exe_name;
    let output = Command::new(resolve_windows_system32_tool("tasklist.exe"))
        .args(["/FI", &format!("IMAGENAME eq {exe_name}"), "/FO", "CSV", "/NH"])
        .stdin(std::process::Stdio::null())
        .creation_flags(0x0800_0000)
        .output();
    if let Ok(output) = output {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            if !other_pids_from_tasklist_csv(&text, exe_name, std::process::id()).is_empty() {
                return Err(OTHER_WINDOWS_OPEN.to_string());
            }
        }
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn resolve_windows_powershell_from(
    system_root: Option<&std::ffi::OsStr>,
    path_env: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if let Some(root) = system_root.filter(|r| !r.is_empty()) {
        let candidate = PathBuf::from(root)
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths).filter(|dir| dir.is_absolute()) {
            let candidate = dir.join("powershell.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(windows)]
fn resolve_windows_powershell() -> Option<PathBuf> {
    resolve_windows_powershell_from(
        std::env::var_os("SystemRoot").as_deref(),
        std::env::var_os("PATH").as_deref(),
    )
}

#[cfg(windows)]
fn install_impl(downloaded: &Path, info: &UpdateInfo) -> Result<InstallOutcome, String> {
    ensure_no_other_windows_open()?;
    if downloaded
        .extension()
        .map(|e| e.eq_ignore_ascii_case("exe"))
        .unwrap_or(false)
    {
        install_setup(downloaded, info)
    } else {
        install_zip(downloaded, info)
    }
}

/// NSIS setup.exe: the installer does all file work — a helper script
/// waits for this process to exit, runs it silently (/S), and relaunches
/// the installed exe.
#[cfg(windows)]
fn install_setup(setup: &Path, info: &UpdateInfo) -> Result<InstallOutcome, String> {
    let staging = setup
        .parent()
        .ok_or_else(|| "The download path is invalid.".to_string())?;
    let current_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let install_root = current_exe.parent().and_then(|bin| bin.parent())
        .filter(|root| root.join("uninstall.exe").is_file())
        .map(Path::to_path_buf)
        .or_else(|| {
            dirs::data_local_dir()
                .map(|d| d.join("Programs").join(crate::identity::current().windows_install_dir_name))
        })
        .ok_or_else(|| "Could not resolve the install directory.".to_string())?;
    let action = format!(
        "$installer = Start-Process -FilePath {} -ArgumentList {} -Wait -PassThru\nif ($installer.ExitCode -ne 0) {{ throw \"Installer failed: $($installer.ExitCode)\" }}",
        powershell_quote(&setup.to_string_lossy()),
        powershell_quote(&format!("/S /D={}", install_root.display()))
    );
    let exe = install_root.join("bin").join(crate::identity::current().windows_exe_name);
    launch_windows_update(staging, staging, &exe, &current_exe, &action, &info.tag)
}

/// Portable zip: a running exe cannot overwrite itself, so a helper script
/// waits for the process to exit, mirrors the new tree over the install
/// root, and relaunches it.
#[cfg(windows)]
fn install_zip(downloaded: &Path, info: &UpdateInfo) -> Result<InstallOutcome, String> {
    use std::os::windows::process::CommandExt;
    // The bundle layout is <root>/bin/pitex.exe — the install root is the
    // exe's grandparent. Anything else (a cargo target dir) is not a
    // self-installed bundle; open the download instead. So is a bundle this
    // user cannot replace: the helper would only find out after the app is
    // gone, one file at a time (R11W-18).
    let current_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let Some(install_root) = current_exe
        .parent()
        .filter(|bin| {
            bin.file_name()
                .map(|n| n.to_string_lossy().eq_ignore_ascii_case("bin"))
                .unwrap_or(false)
        })
        .and_then(|bin| bin.parent())
        .filter(|root| can_replace_bundle(root))
        .map(|p| p.to_path_buf())
    else {
        reveal(downloaded);
        return Ok(InstallOutcome::ManualFallback);
    };
    let staging = downloaded
        .parent()
        .map(|p| p.join(format!("extract-{}", crate::model::uuid_v4())))
        .ok_or_else(|| "The download path is invalid.".to_string())?;
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    // bsdtar (System32, Win10 1803+) reads zips natively; Expand-Archive is
    // the guaranteed fallback. Both are resolved explicitly from System32 so
    // GNU tar on PATH or missing WindowsPowerShell on PATH cannot break extraction (R14W-31).
    let mut untar = Command::new(resolve_windows_system32_tool("tar.exe"));
    untar
        .args(["-xf", &downloaded.to_string_lossy()])
        .current_dir(&staging)
        .stdin(std::process::Stdio::null())
        .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let extracted = untar
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
        || resolve_windows_powershell().is_some_and(|powershell| {
            Command::new(powershell)
                .env("PITEX_UPDATE_ZIP", downloaded)
                .env("PITEX_UPDATE_DEST", &staging)
                .args([
                    "-NoProfile",
                    "-Command",
                    "Expand-Archive -Force -LiteralPath $env:PITEX_UPDATE_ZIP -DestinationPath $env:PITEX_UPDATE_DEST",
                ])
                .stdin(std::process::Stdio::null())
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        });
    if !extracted || !staging.join(crate::identity::current().windows_zip_root).is_dir() {
        return Err(format!("Could not extract {}", info.asset_name));
    }
    let bundle = staging.join(crate::identity::current().windows_zip_root);
    let exe = install_root.join("bin").join(crate::identity::current().windows_exe_name);
    let action = format!(
        "{} {{ Start-Process -FilePath {}; $script:launched = $true }}",
        windows_bundle_script(&install_root, &bundle),
        powershell_quote(&exe.to_string_lossy()),
    );
    let request = downloaded.parent().unwrap_or(staging.as_path());
    launch_windows_update(&staging, request, &exe, &current_exe, &action, &info.tag)
}

/// Whether this user may add files to the bundle at `root` and replace the
/// ones in it: a folder an administrator made can allow only the first.
#[cfg(any(windows, test))]
fn can_replace_bundle(root: &Path) -> bool {
    let probe = root.join(format!(".pitex-{}.tmp", crate::model::uuid_v4()));
    let list = root.join("installed-files.txt");
    if std::fs::File::options().write(true).create_new(true).open(&probe).is_err()
        || std::fs::remove_file(&probe).is_err() {
        return false;
    }
    if !list.exists() {
        return true;
    }
    if std::fs::File::options().append(true).open(&list).is_err() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // A mapped image need not be writable. A handle denying delete
        // sharing, however, also blocks moving the file into the backup.
        const DELETE: u32 = 0x0001_0000;
        let Ok(names) = std::fs::read_to_string(list) else { return false };
        for name in names.lines() {
            if !Path::new(name).components().all(|c| matches!(c, std::path::Component::Normal(_))) {
                return false;
            }
            let path = root.join(name);
            if let Err(error) = std::fs::File::options().access_mode(DELETE).open(path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    return false;
                }
            }
        }
    }
    true
}

#[cfg(windows)]
fn windows_bundle_script(install_root: &Path, bundle: &Path) -> String {
    format!(
        "{}\nInstall-PortableBundle {} {} {}",
        include_str!("../../../../Windows/update-portable.ps1"),
        powershell_quote(&install_root.to_string_lossy()),
        powershell_quote(&bundle.to_string_lossy()),
        powershell_quote(crate::identity::current().windows_exe_name),
    )
}

/// Escapes `value` as a PowerShell single-quoted string literal, doubling all
/// five single-quote characters recognized by PowerShell (`CharTraits.IsSingleQuote`, R14W-10).
/// Kept self-contained so `Tools/Native/src/bin/check-updates.rs` can compile
/// `update.rs` without pulling in `remote-core`.
#[cfg(any(windows, test))]
fn powershell_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// `request` is the download's own directory; the helper removes it once
/// the update is in place and keeps it (with the log) after a failure.
/// On failure, relaunches `fallback_executable` (if it still exists) so the
/// user is not left without an open app (R6-54).
#[cfg(any(windows, test))]
fn windows_update_script(
    pid: u32,
    executable: &Path,
    fallback_executable: &Path,
    request: &Path,
    action: &str,
) -> String {
    format!(
        r#"$ErrorActionPreference = 'Stop'
try {{
    $app = Get-Process -Id {pid} -ErrorAction SilentlyContinue
    if ($app) {{ Wait-Process -InputObject $app -Timeout 120 }}
    {action}
    if (!$script:launched) {{ Start-Process -FilePath {executable} }}
}} catch {{
    $_ | Out-File -LiteralPath "$PSCommandPath.log"
    Invoke-Item -LiteralPath "$PSCommandPath.log"
    if (!$script:launched -and !$script:rollbackFailed -and (Test-Path -LiteralPath {fallback_executable})) {{
        Start-Process -FilePath {fallback_executable}
    }}
    exit 1
}}
Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath {request} -Recurse -Force -ErrorAction SilentlyContinue
"#,
        executable = powershell_quote(&executable.to_string_lossy()),
        fallback_executable = powershell_quote(&fallback_executable.to_string_lossy()),
        request = powershell_quote(&request.to_string_lossy()),
    )
}

/// Writes the helper script and arms it; `try_exit_for_update` starts it once
/// the user has really agreed to leave.
#[cfg(windows)]
fn launch_windows_update(
    staging: &Path,
    request: &Path,
    executable: &Path,
    fallback_executable: &Path,
    action: &str,
    tag: &str,
) -> Result<InstallOutcome, String> {
    use std::os::windows::process::CommandExt;
    ensure_no_other_windows_open()?;
    let powershell = resolve_windows_powershell()
        .ok_or_else(|| "Windows PowerShell (powershell.exe) could not be found.".to_string())?;
    let script_path = staging.join(format!("{}-update-{}.ps1", crate::identity::current().temp_prefix, crate::model::uuid_v4()));
    let script = windows_update_script(std::process::id(), executable, fallback_executable, request, action);
    // Windows PowerShell 5.1 needs the BOM for non-ASCII installation paths.
    std::fs::write(&script_path, format!("\u{feff}{script}")).map_err(|e| e.to_string())?;
    let mut helper = Command::new(powershell);
    helper
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script_path)
        .creation_flags(0x08000000) // CREATE_NO_WINDOW; survives the app exiting.
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    arm(helper, request.to_path_buf(), tag);
    Ok(InstallOutcome::ExitRequested)
}

/// The installer helper of the latest `ExitRequested` install, its request
/// directory and its release. Nothing runs until `try_exit_for_update`, so an exit the
/// user cancels (Cancel at the unsaved-changes prompt, a failed save)
/// leaves no helper waiting to install behind their back.
static ARMED: std::sync::Mutex<Option<(Command, PathBuf, String)>> = std::sync::Mutex::new(None);

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn arm(helper: Command, request: PathBuf, tag: &str) {
    let previous = ARMED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .replace((helper, request, tag.to_string()));
    // A retried install supersedes the canceled one, whose helper never ran.
    if let Some((_, old, _)) = previous {
        let _ = std::fs::remove_dir_all(old);
    }
}

/// Disarms any pending `ExitRequested` helper, removes its request directory,
/// and releases the cross-window install claim so another window can update
/// after an aborted exit (R6B-36).
pub fn cancel_armed_update() {
    let armed = ARMED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some((_, request, _)) = armed {
        let _ = std::fs::remove_dir_all(request);
    }
    release_install();
}

/// Starts the armed helper, if any. Propagates spawn errors, cleans up the
/// request directory, and releases the claim on failure so the app can stay
/// open and report the error (R6B-37).
pub fn try_start_armed() -> Result<(), String> {
    let armed = ARMED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    let Some((mut helper, request, tag)) = armed else {
        release_install();
        return Err("No update installer is ready to launch.".to_string());
    };
    match helper.spawn() {
        Ok(_) => {
            if let Some(root) = request.parent() {
                if let Ok(marker) = attempt_marker(root) {
                    note_attempt(&marker, &tag);
                }
            }
            Ok(())
        }
        Err(error) => {
            let _ = std::fs::remove_dir_all(&request);
            release_install();
            Err(format!("Could not start the update installer: {error}"))
        }
    }
}

/// The final step of an `ExitRequested` update, once every unsaved buffer
/// is saved or discarded: starts the armed helper (it waits for this process
/// to exit, then installs) and, only if it spawned, runs `before_exit` and
/// exits. Returns `Err` (keeping the app open) when spawning fails (R6B-37).
pub fn try_exit_for_update(before_exit: impl FnOnce()) -> Result<(), String> {
    try_start_armed()?;
    before_exit();
    std::process::exit(0)
}

#[cfg(target_os = "macos")]
fn install_impl(downloaded: &Path, _info: &UpdateInfo) -> Result<InstallOutcome, String> {
    let _ = downloaded;
    Err("macOS updates are installed by the app itself.".to_string())
}

/// Open the downloaded package's folder so the user can install manually.
fn reveal(path: &Path) {
    let _ = reveal_command(path).stdin(std::process::Stdio::null()).spawn();
}

#[cfg(unix)]
fn reveal_command(path: &Path) -> Command {
    let mut command = Command::new("xdg-open");
    command.arg(path.parent().unwrap_or(path));
    command
}

/// Explorer wants the quotes around the path alone; around the whole argument,
/// where `arg` puts them, it opens Documents instead (R12W-14).
#[cfg(windows)]
fn reveal_command(path: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    let mut command = Command::new("explorer");
    command.raw_arg(format!("/select,\"{}\"", path.display()));
    command
}

#[cfg(unix)]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn attempt_marker(root: &Path) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let bin = exe.parent().ok_or("Cannot locate the running application.")?;
    let install = if cfg!(windows) { bin.parent().unwrap_or(bin) } else { bin };
    marker_for_install(root, install, crate::identity::current().channel)
}

fn marker_for_install(root: &Path, install: &Path, channel: &str) -> Result<PathBuf, String> {
    let install = install.canonicalize().map_err(|error| error.to_string())?;
    let key = document_session_core::DiskContentHash::hashing_bytes(install.as_os_str().as_encoded_bytes());
    Ok(root.join(format!("attempted-{channel}-{key}")))
}

fn note_attempt(marker: &Path, tag: &str) {
    let _ = std::fs::write(marker, tag);
}

fn was_attempted(marker: &Path, tag: &str) -> bool {
    std::fs::read_to_string(marker).is_ok_and(|attempted| attempted == tag)
}

/// The whole auto-update pass for launch: check, download, install.
/// Returns the outcome so the caller can toast or exit.
pub fn auto_update(current: &str) -> Result<Option<(UpdateInfo, InstallOutcome)>, String> {
    match check_for_update(current)? {
        Some(info) => install_once(info, &attempt_marker(&download_directory()?)?, download_and_install),
        None => Ok(None),
    }
}

/// Installs a release that was not tried before. Trying one that cannot be
/// installed at every start would download it, and may close the app, each
/// time (R11W-18).
fn install_once(
    info: UpdateInfo,
    marker: &Path,
    install: impl FnOnce(&UpdateInfo) -> Result<InstallOutcome, String>,
) -> Result<Option<(UpdateInfo, InstallOutcome)>, String> {
    if was_attempted(marker, &info.tag) {
        return Ok(None);
    }
    let outcome = install(&info)?;
    if outcome == InstallOutcome::ManualFallback {
        note_attempt(marker, &info.tag);
    }
    Ok(Some((info, outcome)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R12W-14: `"/select,C:\Users\Jane Doe\…"` opened Documents.
    #[cfg(windows)]
    #[test]
    fn a_download_under_a_name_with_a_space_is_selected() {
        let command = reveal_command(Path::new(r"C:\Users\Jane Doe\AppData\Local\pitex\updates\Pitex.zip"));
        assert_eq!(command.get_program(), "explorer");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [r#"/select,"C:\Users\Jane Doe\AppData\Local\pitex\updates\Pitex.zip""#]
        );
    }

    /// R9L-11: only a dismissed polkit dialog cancels; other failures fall
    /// back to the terminal.
    #[test]
    fn a_dismissed_polkit_dialog_cancels_the_install() {
        assert!(pkexec_dismissed(Some(126)));
        assert!(!pkexec_dismissed(Some(127)));
        assert!(!pkexec_dismissed(Some(1)));
        assert!(!pkexec_dismissed(None));
    }

    /// R9W-15: a refused or failed install leaves no installer behind.
    #[test]
    fn a_failed_install_discards_its_download() {
        assert!(!keeps_download(&Err("Close the other Pitex windows before installing the update.".into())));
        assert_eq!(keeps_download(&Ok(InstallOutcome::ManualFallback)), cfg!(windows));
        assert_eq!(keeps_download(&Ok(InstallOutcome::ExitRequested)), cfg!(windows));
    }

    #[test]
    fn newer_tag_wins() {
        assert!(version_newer("v1.0.3", "1.0.2"));
        assert!(version_newer("v2.0.0", "1.9.9"));
        assert!(version_newer("v1.1.0", "1.0.9"));
    }

    #[test]
    fn equal_or_older_is_not_an_update() {
        assert!(!version_newer("v1.0.2", "1.0.2"));
        assert!(!version_newer("v1.0.1", "1.0.2"));
        assert!(!version_newer("v0.9.9", "1.0.0"));
    }

    #[test]
    fn version_lengths_may_differ() {
        assert!(version_newer("v1.0.2.1", "1.0.2"));
        assert!(!version_newer("v1.0", "1.0.1"));
        assert!(!version_newer("v1.1.4", "1.1.4-1"));
    }

    #[test]
    fn nightly_download_uses_the_manifest_version_during_publication() {
        let mut assets: Vec<serde_json::Value> = ["old", "new"]
            .into_iter()
            .map(|tag| {
                serde_json::json!({
                    "name": format!("Pitex-Nightly-{tag}-windows-amd64.zip"),
                    "browser_download_url": format!("https://example.invalid/{tag}.zip")
                })
            })
            .collect();
        assets.push(serde_json::json!({
            "name": "SHA256SUMS",
            "browser_download_url": "https://example.invalid/SHA256SUMS"
        }));
        for tag in ["new", "old"] {
            let selected = select_asset(&assets, tag.into(), true, &["windows-amd64.zip"]).unwrap();
            assert_eq!(selected.asset_url, format!("https://example.invalid/{tag}.zip"));
            assert_eq!(selected.checksums_url, "https://example.invalid/SHA256SUMS");
        }
        assert!(select_asset(&assets, "other".into(), true, &["windows-amd64.zip"]).is_err());
    }

    #[test]
    fn nightly_versions_order_by_timestamp() {
        assert!(version_newer(
            "1.0.1-nightly.202610071800",
            "1.0.1-nightly.202610061800"
        ));
        assert!(version_newer(
            "1.0.2-nightly.000000000000",
            "1.0.1-nightly.999999999999"
        ));
        assert!(!version_newer(
            "1.0.1-nightly.202610061800",
            "1.0.1-nightly.202610071800"
        ));
    }

    #[test]
    fn dpkg_nightly_version_is_not_older_than_tag() {
        // cargo-deb turns the tag "-nightly" into a Debian "~nightly" and
        // appends a package revision; the updater must not treat that as old.
        assert!(!version_newer(
            "1.0.1~nightly.202610061800-1",
            "1.0.1-nightly.202610061800"
        ));
        assert!(!version_newer(
            "1.0.1-nightly.202610061800",
            "1.0.1~nightly.202610061800-1"
        ));
    }

    #[test]
    fn windows_script_quotes_paths_and_waits_before_installing() {
        let script = windows_update_script(
            123,
            Path::new("C:\\User's 한글\\bin\\pitex.exe"),
            Path::new("C:\\Old's\\bin\\pitex.exe"),
            Path::new("C:\\cache\\updates\\req"),
            "INSTALL_HERE",
        );
        assert!(script.contains("'C:\\User''s 한글\\bin\\pitex.exe'"));
        assert!(script.find("Wait-Process").unwrap() < script.find("INSTALL_HERE").unwrap());
        assert!(script.find("INSTALL_HERE").unwrap() < script.find("Start-Process").unwrap());
        let catch = script.find("catch").unwrap();
        let exit1 = script.find("exit 1").unwrap();
        // Failure path logs and relaunches the existing exe before exiting 1 (R6-54).
        let fallback = script[catch..exit1].find("'C:\\Old''s\\bin\\pitex.exe'").expect("catch must relaunch fallback exe");
        assert!(script[catch..exit1].contains("Test-Path -LiteralPath") && fallback > 0);
        // The download goes only after success; a failure keeps it with the log.
        let cleanup = script.find("Remove-Item -LiteralPath 'C:\\cache\\updates\\req' -Recurse").unwrap();
        assert!(exit1 < cleanup);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn linux_checks_installed_version_after_successful_apt() {
        // PATH and TMPDIR belong to the process, so isolate these changes
        // from tests that create temporary folders on other worker threads.
        if std::env::var("PITEX_UPDATE_INSTALL_TEST_CHILD").as_deref() != Ok("1") {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "update::tests::linux_checks_installed_version_after_successful_apt", "--nocapture"])
                .env("PITEX_UPDATE_INSTALL_TEST_CHILD", "1")
                .env("TMPDIR", "/tmp")
                .output().unwrap();
            assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
                "Isolated updater check failed:\n{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        let _environment = crate::TEST_ENV_LOCK.lock().unwrap();
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("pitex-install-check-{}", crate::model::uuid_v4()));
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let old_path = std::env::var_os("PATH");
        let old_tmpdir = std::env::var_os("TMPDIR");
        struct Cleanup(PathBuf, Option<std::ffi::OsString>, Option<std::ffi::OsString>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(path) = &self.1 { std::env::set_var("PATH", path); }
                else { std::env::remove_var("PATH"); }
                if let Some(path) = &self.2 { std::env::set_var("TMPDIR", path); }
                else { std::env::remove_var("TMPDIR"); }
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone(), old_path, old_tmpdir);
        let write_script = |path: &Path, content: &str| {
            let tmp = path.with_extension(format!("tmp-{}", crate::model::uuid_v4()));
            std::fs::write(&tmp, content).unwrap();
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::rename(&tmp, path).unwrap();
        };
        let pkexec = root.join("pkexec");
        let observed = root.join("staged-path");
        let id = crate::identity::current();
        write_script(
            &pkexec,
            &format!("#!/bin/sh\n[ \"$1 $2 $3\" = 'apt install -y' ] && [ -r \"$4\" ] || exit 1\ncase \"$4\" in /tmp/{}-update-*/{}.deb) ;; *) exit 1;; esac\n[ \"$(/usr/bin/stat -c %a \"${{4%/*}}\")\" = 755 ] || exit 1\n[ \"$(/usr/bin/stat -c %a \"$4\")\" = 644 ] || exit 1\nprintf '%s' \"$4\" > {}\n", id.temp_prefix, id.linux_package_name, shell_quote(&observed.to_string_lossy())),
        );
        let query = root.join("dpkg-query");
        let package = root.join("update.deb");
        std::fs::write(&package, "test package").unwrap();
        std::fs::set_permissions(&package, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::env::set_var("PATH", &root);
        std::env::set_var("TMPDIR", &root);
        let info = UpdateInfo {
            tag: "v1.1.4".into(),
            asset_name: "Pitex-v1.1.4-ubuntu24.04-amd64.deb".into(),
            asset_url: String::new(),
            checksums_url: String::new(),
        };
        for (version, succeeds) in [("install ok installed 1.1.3-1", false), ("install ok installed 1.1.4-1", true), ("deinstall ok config-files 1.1.4-1", false)] {
            write_script(&query, &format!("#!/bin/sh\nprintf '%s' '{version}'\n"));
            let result = install(&package, &info);
            assert_eq!(result.is_ok(), succeeds, "{version}: {result:?}");
            let staged = PathBuf::from(std::fs::read_to_string(&observed).unwrap());
            assert!(!staged.parent().unwrap().exists(), "Staging was not removed: {}", staged.display());
        }
        std::fs::remove_file(&query).unwrap();
        assert!(install(&package, &info).is_err());
        let staged = PathBuf::from(std::fs::read_to_string(&observed).unwrap());
        assert!(!staged.parent().unwrap().exists(), "Query failure left staging behind");
    }

    /// LX-32: after the automatic install fails, the terminal install keeps
    /// the cross-window claim and refuses a second request in this window
    /// until the terminal command exits.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn terminal_install_holds_the_claim_until_its_command_exits() {
        let _serial = test_serial();
        // Tools/Native check-updates builds this file with a compat stub that
        // never opens a terminal; the pitex-shell suite runs the real one.
        if env!("CARGO_PKG_NAME") != "pitex-shell" {
            return;
        }
        if std::env::var("PITEX_UPDATE_INSTALL_TEST_CHILD").as_deref() != Ok("1") {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "update::tests::terminal_install_holds_the_claim_until_its_command_exits", "--nocapture"])
                .env("PITEX_UPDATE_INSTALL_TEST_CHILD", "1")
                .output().unwrap();
            assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
                "Isolated updater check failed:\n{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        let on_path = |tool: &str| std::env::var_os("PATH")
            .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(tool).is_file()));
        if !on_path("flock") || !on_path("curl") || !on_path("bash") {
            return eprintln!("skipped: flock, curl or bash is not installed");
        }
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("terminal-claim");
        let stand_in = |name: &str, body: &str| {
            let path = root.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let (started, go) = (root.join("sudo-started"), root.join("sudo-go"));
        stand_in("pkexec", "exit 1");
        // A terminal: runs `-- bash -c ...` on its own and returns at once.
        stand_in("kgx", "shift; (\"$@\" </dev/null >/dev/null 2>&1 &)");
        stand_in("sudo", &format!("touch {}; while [ ! -e {} ]; do sleep 0.05; done", shell_quote(&started.to_string_lossy()), shell_quote(&go.to_string_lossy())));
        std::env::set_var("PATH", std::env::join_paths(std::iter::once(root.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap());
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
        let asset_path = root.join("asset.deb");
        std::fs::write(&asset_path, "package").unwrap();
        let sums_path = root.join("SHA256SUMS");
        std::fs::write(
            &sums_path,
            format!("{}  Pitex-v9.0.0-ubuntu24.04-amd64.deb\n", sha256_file_hex(&asset_path).unwrap()),
        )
        .unwrap();
        let _allow_file = allow_file_urls_for_test();
        let info = UpdateInfo {
            tag: "v9.0.0".into(),
            asset_name: "Pitex-v9.0.0-ubuntu24.04-amd64.deb".into(),
            asset_url: format!("file://{}", asset_path.display()),
            checksums_url: format!("file://{}", sums_path.display()),
        };
        let wait = |label: &str, done: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(std::time::Instant::now() < deadline, "timed out: {label}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };

        assert!(matches!(download_and_install(&info), Ok(InstallOutcome::HandedToTerminal)));
        wait("the terminal command started", &|| started.exists());
        assert_eq!(download_and_install(&info).unwrap_err(), IN_TERMINAL_MESSAGE);
        let lock = download_directory().unwrap().join("install.lock");
        assert!(document_session_core::try_lock_file(&lock, true).unwrap().is_none(), "another window could start an install");
        std::thread::sleep(Duration::from_millis(600));
        assert!(IN_TERMINAL.load(std::sync::atomic::Ordering::Acquire), "the claim ended while the command ran");

        std::fs::write(&go, "").unwrap();
        wait("the claim was released", &|| !IN_TERMINAL.load(std::sync::atomic::Ordering::Acquire));
        assert!(document_session_core::try_lock_file(&lock, true).unwrap().is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn windows_helper_waits_and_does_not_relaunch_after_failure() {
        let root = std::env::temp_dir().join(format!("pitex update's 한글 {}", crate::model::uuid_v4()));
        std::fs::create_dir(&root).unwrap();
        let launched = root.join("launched");
        let installed = root.join("installed");
        for fail in [false, true] {
            let mut app = Command::new("powershell.exe").args(["-NoProfile", "-Command", "Start-Sleep -Seconds 3"]).spawn().unwrap();
            let script_path = root.join("update.ps1");
            let action = if fail { "throw 'install failed'".to_string() } else {
                format!("Set-Content -LiteralPath {} -Value done", powershell_quote(&installed.to_string_lossy()))
            };
            // Exercise the real wait/catch flow, replacing only app launch
            // and the error viewer to avoid opening UI during the test.
            let mocks = format!("function Start-Process {{ Set-Content -LiteralPath {} -Value launched }}\nfunction Invoke-Item {{}}\n", powershell_quote(&launched.to_string_lossy()));
            let script = windows_update_script(
                app.id(),
                Path::new("test.exe"),
                &root.join("missing-fallback.exe"),
                &root.join("request"),
                &action,
            );
            std::fs::write(&script_path, format!("\u{feff}{mocks}{script}")).unwrap();
            let mut helper = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&script_path).spawn().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(500));
            assert!(!installed.exists() && !launched.exists(), "Installer ran before app exit");
            let status = helper.wait().unwrap();
            app.wait().unwrap();
            assert_eq!(status.success(), !fail);
            assert_eq!(launched.exists(), !fail);
            if !fail {
                std::fs::remove_file(&installed).unwrap();
                std::fs::remove_file(&launched).unwrap();
            } else { assert!(root.join("update.ps1.log").is_file()); }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_dll_keeps_the_complete_previous_bundle() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = scratch("locked");
        let (install, bundle) = (root.join("install"), root.join("bundle"));
        let exe = format!("bin/{}", crate::identity::current().windows_exe_name);
        for (folder, content) in [(&install, "before"), (&bundle, "after")] {
            std::fs::create_dir_all(folder.join("bin")).unwrap();
            std::fs::write(folder.join(&exe), content).unwrap();
            std::fs::write(folder.join("bin/locked.dll"), content).unwrap();
            std::fs::write(folder.join("installed-files.txt"), format!("{exe}\nbin/locked.dll\n")).unwrap();
        }
        let held = std::fs::File::options().read(true).share_mode(1).open(install.join("bin/locked.dll")).unwrap();
        assert!(!can_replace_bundle(&install));
        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(windows_bundle_script(&install, &bundle))
            .status().unwrap();
        assert!(!status.success());
        for path in [&exe[..], "bin/locked.dll"] {
            assert_eq!(std::fs::read(install.join(path)).unwrap(), b"before");
        }
        drop(held);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// An upgrade deletes the files the old bundle listed and the new one
    /// dropped, and nothing outside the install folder.
    #[cfg(windows)]
    #[test]
    fn windows_upgrade_prunes_files_the_new_bundle_dropped() {
        let root = scratch("prune");
        let (install, bundle) = (root.join("install"), root.join("bundle"));
        std::fs::create_dir_all(install.join("lib")).unwrap();
        std::fs::create_dir_all(&bundle).unwrap();
        for name in ["lib/old.dll", "lib/kept.dll", "user-notes.txt"] {
            std::fs::write(install.join(name), "x").unwrap();
        }
        std::fs::write(root.join("outside.txt"), "x").unwrap();
        std::fs::write(install.join("installed-files.txt"), "lib/old.dll\nlib/kept.dll\n../outside.txt\n").unwrap();
        let exe = format!("bin/{}", crate::identity::current().windows_exe_name);
        std::fs::create_dir_all(bundle.join("bin")).unwrap();
        std::fs::create_dir_all(bundle.join("lib")).unwrap();
        std::fs::write(bundle.join(&exe), "new").unwrap();
        std::fs::write(bundle.join("lib/KEPT.dll"), "updated").unwrap();
        std::fs::write(bundle.join("installed-files.txt"), format!("{exe}\nlib/KEPT.dll\n")).unwrap();
        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(windows_bundle_script(&install, &bundle))
            .status()
            .unwrap();
        assert!(status.success());
        assert!(!install.join("lib/old.dll").exists());
        assert!(install.join("lib/kept.dll").exists());
        assert!(install.join("user-notes.txt").exists(), "a file no list names stays");
        assert!(root.join("outside.txt").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("pitex-{name}-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// LW-27: a second download of the same asset that fails gets its own
    /// directory, removes only that, and leaves the first file intact.
    #[test]
    fn downloads_of_one_asset_never_share_a_path() {
        let _allow_file = allow_file_urls_for_test();
        let root = scratch("download");
        let source = root.join("asset.bin");
        std::fs::write(&source, "COMPLETE").unwrap();
        let sums = root.join("SHA256SUMS");
        std::fs::write(
            &sums,
            format!("{}  Pitex-v9.0.0-ubuntu24.04-amd64.deb\n", sha256_file_hex(&source).unwrap()),
        )
        .unwrap();
        let updates = root.join("updates");
        let good = UpdateInfo {
            tag: "v9.0.0".into(),
            asset_name: "Pitex-v9.0.0-ubuntu24.04-amd64.deb".into(),
            asset_url: format!("file://{}", source.display()),
            checksums_url: format!("file://{}", sums.display()),
        };
        let first = download_into(&updates, &good).unwrap();
        let broken = UpdateInfo { asset_url: format!("file://{}", root.join("missing").display()), ..good.clone() };
        assert!(download_into(&updates, &broken).is_err());
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "COMPLETE");
        assert_eq!(std::fs::read_dir(&updates).unwrap().count(), 1, "the failed request left its directory");
        let second = download_into(&updates, &good).unwrap();
        assert_ne!(first.parent(), second.parent());
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "COMPLETE");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// R18W-16: closing the window ends the download thread but not its curl.
    /// The file it leaves is marked, and a later update removes it.
    #[cfg(unix)]
    #[test]
    fn a_download_its_window_left_is_partial_and_is_reclaimed() {
        const CHILD: &str = "PITEX_ABANDONED_DOWNLOAD_ROOT";
        const ASSET: &str = "Pitex-v9.0.0-ubuntu24.04-amd64.deb";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let updates = root.join("updates");
            let info = UpdateInfo {
                tag: "v9.0.0".into(),
                asset_name: ASSET.into(),
                asset_url: "https://example.invalid/asset".into(),
                checksums_url: "https://example.invalid/sums".into(),
            };
            std::thread::spawn(move || download_into(&updates, &info));
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while !root.join("started").exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::process::exit(0);
        }
        // A child being started shares the install lock another test holds.
        let _serial = test_serial();
        let root = scratch("abandoned");
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // The body after the sums keeps the transfer open when the window ends.
        let curl = format!(
            "#!/bin/sh\nout=\nwhile [ $# -gt 1 ]; do [ \"$1\" = -o ] && out=$2; shift; done\n\
             if [ -z \"$out\" ]; then echo '{}  {ASSET}'; exit 0; fi\n\
             echo part > \"$out\"\n: > {}\nexec sleep 1\n",
            "0".repeat(64),
            shell_quote(&root.join("started").to_string_lossy()),
        );
        // Written by a child: a descriptor of ours could leak into another
        // test's fork and make the script "busy".
        let written = Command::new("/bin/sh")
            .args(["-c", "printf %s \"$2\" > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(bin.join("curl"))
            .arg(curl)
            .status()
            .unwrap();
        assert!(written.success());
        let path = std::env::join_paths(
            std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let window = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "update::tests::a_download_its_window_left_is_partial_and_is_reclaimed"])
            .env(CHILD, &root)
            .env("PATH", path)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(window.success());
        let updates = root.join("updates");
        let mut request = std::fs::read_dir(&updates).unwrap().next().unwrap().unwrap().path();
        // The update check compiles this file alone, with ids that are no UUIDs.
        if env!("CARGO_PKG_NAME") != "pitex-shell" {
            let named = updates.join("00000000-0000-4000-8000-000000000000");
            std::fs::rename(&request, &named).unwrap();
            request = named;
        }
        let partial = request.join(format!("{ASSET}{PARTIAL_SUFFIX}"));
        assert!(partial.is_file() && !request.join(ASSET).exists());
        // Its curl may still be writing.
        reclaim_partial_downloads(&updates);
        assert!(partial.is_file());
        age(&partial);
        reclaim_partial_downloads(&updates);
        assert!(!request.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn age(file: &Path) {
        let old = std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60);
        std::fs::File::options().write(true).open(file).unwrap().set_modified(old).unwrap();
    }

    #[test]
    fn reclaiming_leaves_everything_but_old_partial_downloads() {
        let root = scratch("reclaim");
        let request = |digit: &str| format!("{0}-{1}-{1}-{1}-{2}", digit.repeat(8), digit.repeat(4), digit.repeat(12));
        let put = |directory: &str, name: &str| {
            std::fs::create_dir_all(root.join(directory)).unwrap();
            let file = root.join(directory).join(name);
            std::fs::write(&file, "x").unwrap();
            age(&file);
            file
        };
        let abandoned = put(&request("a"), "Pitex.zip.partial");
        let kept = [
            // Finished: handed over by hand, armed, or failed with its log.
            put(&request("b"), "Pitex.zip"),
            put(&request("c"), "pitex-update.ps1"),
            put(&request("d"), "pitex-update.ps1.log"),
            // Not a request directory of the updater.
            put("backup", "Pitex.zip.partial"),
            put(".", "install.lock"),
            put(".", "x.partial"),
        ];
        let beside = put(&request("e"), "Pitex.zip.partial");
        let unknown = put(&request("e"), "notes.txt");
        let running = put(&request("f"), "Pitex.zip.partial");
        std::fs::write(&running, "more").unwrap();
        std::fs::create_dir_all(root.join(request("0")).join("folder.partial")).unwrap();

        reclaim_partial_downloads(&root);
        assert!(!abandoned.parent().unwrap().exists());
        assert!(!beside.exists() && unknown.is_file());
        assert!(running.is_file());
        assert!(root.join(request("0")).join("folder.partial").is_dir());
        for file in kept {
            assert!(file.is_file(), "{}", file.display());
        }
        reclaim_partial_downloads(&root.join("absent"));
        std::fs::remove_dir_all(root).unwrap();
    }

    fn test_serial() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
        SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// LW-27: a second install in the same process is refused while one
    /// runs, before it downloads anything.
    #[test]
    fn concurrent_install_is_refused() {
        let _serial = test_serial();
        let _running = INSTALLING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let info = UpdateInfo {
            tag: "v9.0.0".into(),
            asset_name: "Pitex-v9.0.0-ubuntu24.04-amd64.deb".into(),
            asset_url: "https://example.invalid/x.deb".into(),
            checksums_url: "https://example.invalid/SHA256SUMS".into(),
        };
        assert!(download_and_install(&info).unwrap_err().contains("already"));
    }

    /// One window owns an update: while another holds the claim, this
    /// one's install is refused before it downloads; this one's claim, once
    /// taken, refuses the others until it is released. Not on macOS, where
    /// this module never installs (the app updates itself) and a released
    /// lock was still refused in CI.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn only_one_window_claims_an_install() {
        let _serial = test_serial();
        let _running = INSTALLING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = scratch("claim");
        std::fs::create_dir_all(&root).unwrap();
        let lock = root.join("install.lock");
        let other_window = document_session_core::try_lock_file(&lock, true).unwrap().unwrap();
        assert_eq!(claim_install(&root), Err(ANOTHER_WINDOW.to_string()));
        drop(other_window);
        // A process that another test starts right now holds the lock until it runs its program.
        let soon = |free: &dyn Fn() -> bool| (0..500).any(|_| free() || { std::thread::sleep(std::time::Duration::from_millis(10)); false });
        assert!(soon(&|| claim_install(&root).is_ok()));
        // Claiming again in this process keeps the claim it holds.
        assert_eq!(claim_install(&root), Ok(()));
        assert!(document_session_core::try_lock_file(&lock, true).unwrap().is_none(), "another window took it too");
        release_install();
        assert!(soon(&|| document_session_core::try_lock_file(&lock, true).unwrap().is_some()));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// LW-28: the installer helper runs only when the exit is final. A
    /// canceled exit leaves it unstarted; a retry replaces it and removes
    /// the superseded download.
    #[cfg(unix)]
    #[test]
    fn armed_helper_runs_only_when_the_exit_is_final() {
        let _serial = test_serial();
        let _running = INSTALLING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = scratch("armed");
        let touch = |marker: &Path| {
            let mut helper = Command::new("sh");
            helper.args(["-c", &format!("touch {}", shell_quote(&marker.to_string_lossy()))]);
            helper
        };
        let (first, second) = (root.join("first-ran"), root.join("second-ran"));
        let (first_request, second_request) = (root.join("first"), root.join("second"));
        std::fs::create_dir_all(&first_request).unwrap();
        std::fs::create_dir_all(&second_request).unwrap();
        arm(touch(&first), first_request.clone(), "v9.9.8");
        // The user cancels at the unsaved-changes prompt: nothing starts.
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!first.exists());
        arm(touch(&second), second_request.clone(), "v9.9.9");
        assert!(!first_request.exists() && second_request.exists());
        assert!(!was_attempted(&attempt_marker(&root).unwrap(), "v9.9.9"), "nothing ran yet");
        assert!(try_start_armed().is_ok());
        // R11W-18: the next start does not install the same release again.
        assert!(was_attempted(&attempt_marker(&root).unwrap(), "v9.9.9") && !was_attempted(&attempt_marker(&root).unwrap(), "v9.9.10"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !second.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(second.exists() && !first.exists());
        assert!(try_start_armed().is_err(), "a helper must start at most once");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ubuntu_2204_derivatives_select_jammy_package() {
        assert!(is_ubuntu_2204_os_release("ID=ubuntu\nVERSION_ID=\"22.04\"\nUBUNTU_CODENAME=jammy\n"));
        assert!(is_ubuntu_2204_os_release("ID=linuxmint\nVERSION_ID=\"21.3\"\nUBUNTU_CODENAME=jammy\n"));
        assert!(is_ubuntu_2204_os_release("ID=pop\nVERSION_ID=\"22.04\"\nUBUNTU_CODENAME=\"jammy\"\n"));
        assert!(!is_ubuntu_2204_os_release("ID=ubuntu\nVERSION_ID=\"24.04\"\nUBUNTU_CODENAME=noble\n"));
        assert!(!is_ubuntu_2204_os_release("ID=linuxmint\nVERSION_ID=\"22\"\nUBUNTU_CODENAME=noble\n"));
        assert!(!is_ubuntu_2204_os_release("ID=debian\nVERSION_ID=\"12\"\n"));
    }

    #[test]
    fn windows_portable_copy_prefers_zip_and_installed_copy_prefers_setup() {
        let root = scratch("win-copy");
        let installed_bin = root.join("installed").join("bin");
        std::fs::create_dir_all(&installed_bin).unwrap();
        std::fs::write(root.join("installed").join("uninstall.exe"), b"").unwrap();
        let installed_exe = installed_bin.join("pitex.exe");

        let portable_bin = root.join("portable").join("bin");
        std::fs::create_dir_all(&portable_bin).unwrap();
        let portable_exe = portable_bin.join("pitex.exe");

        assert_eq!(
            windows_asset_suffixes_for_exe(Some(&installed_exe))[0],
            "windows-amd64-setup.exe"
        );
        assert_eq!(
            windows_asset_suffixes_for_exe(Some(&portable_exe))[0],
            "windows-amd64.zip"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// R11W-18: an update that cannot be installed is tried at one start, not
    /// at each; one that failed on the way (no network) is tried again.
    #[test]
    fn an_automatic_update_is_tried_once_per_release() {
        let root = scratch("once");
        let marker = marker_for_install(&root, &root, "stable").unwrap();
        let release = |tag: &str| UpdateInfo {
            tag: tag.into(),
            asset_name: format!("Pitex-{tag}-windows-amd64.zip"),
            asset_url: String::new(),
            checksums_url: String::new(),
        };
        assert!(install_once(release("v9.0.0"), &marker, |_| Err("offline".into())).is_err());
        let revealed = install_once(release("v9.0.0"), &marker, |_| Ok(InstallOutcome::ManualFallback)).unwrap();
        assert_eq!(revealed.unwrap().1, InstallOutcome::ManualFallback);
        assert!(install_once(release("v9.0.0"), &marker, |_| panic!("downloaded again")).unwrap().is_none());
        assert!(install_once(release("v9.0.1"), &marker, |_| Ok(InstallOutcome::AwaitingRestart)).unwrap().is_some());
        let other = root.join("portable");
        std::fs::create_dir(&other).unwrap();
        for (install, channel) in [(&other, "stable"), (&root, "nightly")] {
            let second = marker_for_install(&root, install, channel).unwrap();
            assert!(install_once(release("v9.0.0"), &second, |_| Ok(InstallOutcome::ExitRequested)).unwrap().is_some());
        }
        assert_eq!(marker_for_install(&root, &other.join(".."), "stable").unwrap(), marker);
        let _ = std::fs::remove_dir_all(root);
    }

    /// R11W-18: a bundle in `C:\Program Files` is not replaced one refused
    /// file at a time after the app has gone.
    #[test]
    fn a_bundle_this_user_cannot_replace_is_not_updated_in_place() {
        let root = scratch("unwritable");
        assert!(can_replace_bundle(&root));
        let list = root.join("installed-files.txt");
        std::fs::write(&list, "bin/pitex.exe\n").unwrap();
        assert!(can_replace_bundle(&root));
        assert_eq!(std::fs::read_to_string(&list).unwrap(), "bin/pitex.exe\n");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1, "the check leaves nothing behind");
        let read_only = |path: &Path, on: bool| {
            let mut permissions = std::fs::metadata(path).unwrap().permissions();
            permissions.set_readonly(on);
            std::fs::set_permissions(path, permissions).unwrap();
        };
        read_only(&list, true);
        // Root on a Unix machine writes to both all the same.
        if std::fs::File::options().append(true).open(&list).is_err() {
            assert!(!can_replace_bundle(&root), "a file it may not replace");
            #[cfg(unix)]
            {
                std::fs::remove_file(&list).unwrap();
                read_only(&root, true);
                assert!(!can_replace_bundle(&root), "a folder it may not write to");
                read_only(&root, false);
            }
        }
        if list.exists() {
            read_only(&list, false);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn tasklist_csv_detects_other_pitex_windows() {
        let csv = "\"pitex.exe\",\"100\",\"Console\",\"1\",\"50,000 K\"\n\"PITEX.EXE\",\"200\",\"Console\",\"1\",\"48,000 K\"\n";
        assert_eq!(other_pids_from_tasklist_csv(csv, "pitex.exe", 100), vec![200]);
        let only_self = "\"pitex.exe\",\"100\",\"Console\",\"1\",\"50,000 K\"\n";
        assert!(other_pids_from_tasklist_csv(only_self, "pitex.exe", 100).is_empty());
        assert!(other_pids_from_tasklist_csv("INFO: No tasks are running.\n", "pitex.exe", 100).is_empty());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn cancel_armed_update_disarms_removes_request_and_releases_claim() {
        let _serial = test_serial();
        let _running = INSTALLING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = scratch("cancel-armed");
        let request = root.join("req");
        std::fs::create_dir_all(&request).unwrap();
        claim_install(&root).unwrap();
        arm(Command::new("nonexistent-helper-for-cancel-test"), request.clone(), "v9.9.9");

        cancel_armed_update();
        assert!(!request.exists(), "canceled request directory must be removed");
        assert!(
            document_session_core::try_lock_file(&root.join("install.lock"), true)
                .unwrap()
                .is_some(),
            "claim must be released so another window can update"
        );
        assert!(try_start_armed().is_err(), "disarmed helper must not launch");
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn failed_helper_spawn_returns_error_cleans_up_and_releases_claim() {
        let _serial = test_serial();
        let _running = INSTALLING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = scratch("spawn-fail");
        let request = root.join("req");
        std::fs::create_dir_all(&request).unwrap();
        claim_install(&root).unwrap();
        arm(
            Command::new("/nonexistent/path/to/powershell.exe"),
            request.clone(),
            "v9.9.9",
        );

        let err = try_exit_for_update(|| panic!("the app stays open")).unwrap_err();
        assert!(err.contains("Could not start the update installer"), "{err}");
        assert!(!request.exists(), "failed spawn must clean up request directory");
        assert!(
            CLAIM
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none(),
            "failed spawn must drop CLAIM immediately"
        );
        // On Unix, a failed `Command::spawn` returns `ENOENT` while the child
        // is still inside `_exit(127)` closing inherited fds; wait briefly for
        // the kernel to release the flock.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while document_session_core::try_lock_file(&root.join("install.lock"), true)
            .unwrap()
            .is_none()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "failed spawn must release install claim"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// R6B-35: closing the originating Pitex window while an external terminal
    /// is still running `sudo apt install` must keep `updates/install.lock`
    /// held until the terminal command finishes.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn closing_first_window_keeps_terminal_install_claim() {
        let _serial = test_serial();
        if env!("CARGO_PKG_NAME") != "pitex-shell" {
            return;
        }
        if std::env::var("PITEX_R6B35_CHILD").as_deref() == Ok("1") {
            let _allow_file = allow_file_urls_for_test();
            let asset = PathBuf::from(std::env::var("PITEX_R6B35_ASSET").unwrap());
            let sums = PathBuf::from(std::env::var("PITEX_R6B35_SUMS").unwrap());
            let info = UpdateInfo {
                tag: "v9.0.0".into(),
                asset_name: "Pitex-v9.0.0-ubuntu24.04-amd64.deb".into(),
                asset_url: format!("file://{}", asset.display()),
                checksums_url: format!("file://{}", sums.display()),
            };
            assert!(matches!(download_and_install(&info), Ok(InstallOutcome::HandedToTerminal)));
            let started = PathBuf::from(std::env::var("PITEX_R6B35_STARTED").unwrap());
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !started.exists() {
                assert!(std::time::Instant::now() < deadline, "terminal sudo did not start");
                std::thread::sleep(Duration::from_millis(20));
            }
            // Window A now exits immediately while the terminal is still at sudo.
            return;
        }
        let on_path = |tool: &str| {
            std::env::var_os("PATH")
                .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(tool).is_file()))
        };
        if !on_path("flock") || !on_path("curl") || !on_path("bash") {
            return eprintln!("skipped: flock, curl or bash is not installed");
        }
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("r6b35");
        let stand_in = |name: &str, body: &str| {
            let path = root.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let (started, go) = (root.join("sudo-started"), root.join("sudo-go"));
        stand_in("pkexec", "exit 1");
        stand_in("kgx", "shift; (\"$@\" </dev/null >/dev/null 2>&1 &)");
        stand_in(
            "sudo",
            &format!(
                "touch {}; while [ ! -e {} ]; do sleep 0.05; done",
                shell_quote(&started.to_string_lossy()),
                shell_quote(&go.to_string_lossy())
            ),
        );
        let asset = root.join("asset.deb");
        std::fs::write(&asset, "package").unwrap();
        let sums = root.join("SHA256SUMS");
        std::fs::write(
            &sums,
            format!("{}  Pitex-v9.0.0-ubuntu24.04-amd64.deb\n", sha256_file_hex(&asset).unwrap()),
        )
        .unwrap();
        let cache = root.join("cache");
        let new_path = std::env::join_paths(
            std::iter::once(root.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();

        // Spawn Window A in a child process and wait for Window A to exit.
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "update::tests::closing_first_window_keeps_terminal_install_claim", "--nocapture"])
            .env("PITEX_R6B35_CHILD", "1")
            .env("PITEX_R6B35_ASSET", &asset)
            .env("PITEX_R6B35_SUMS", &sums)
            .env("PITEX_R6B35_STARTED", &started)
            .env("PATH", &new_path)
            .env("XDG_CACHE_HOME", &cache)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "Window A child failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        // Window A is now dead, but the terminal is still alive waiting on `go`.
        let shared_lock = cache
            .join(crate::identity::current().cache_dir_name)
            .join("updates")
            .join("install.lock");
        assert!(
            document_session_core::try_lock_file(&shared_lock, true)
                .unwrap()
                .is_none(),
            "Window B must NOT acquire install.lock while the surviving terminal still runs"
        );

        // Let the terminal finish and verify the shared claim is released.
        std::fs::write(&go, "").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while document_session_core::try_lock_file(&shared_lock, true)
            .unwrap()
            .is_none()
        {
            assert!(std::time::Instant::now() < deadline, "terminal never released install.lock");
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nightly_version_is_newer_than_its_base_release() {
        assert!(version_newer("1.0.1-nightly.202610061800", "1.0.0"));
        assert!(version_newer("1.0.1-nightly.202610061800", "1.0.1"));
        assert!(!version_newer("1.0.0-nightly.202610061800", "1.0.1"));
    }

    #[test]
    fn r14_sha256_matches_fips_vectors() {
        let hash = |data: &[u8]| {
            let mut h = Sha256::new();
            h.update(data);
            h.finalize_hex()
        };
        assert_eq!(
            hash(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hash(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hash(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let million = vec![b'a'; 1_000_000];
        assert_eq!(
            hash(&million),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn r14_select_asset_validates_name_https_and_sha256sums() {
        let sums = serde_json::json!({
            "name": "SHA256SUMS",
            "browser_download_url": "https://github.com/org/repo/releases/download/v1.2.18/SHA256SUMS"
        });
        // Stable accepts Pitex-<tag>-<suffix> and Pitex-<tag_without_v>-<suffix>.
        let stable_v = [
            serde_json::json!({
                "name": "Pitex-v1.2.18-ubuntu24.04-amd64.deb",
                "browser_download_url": "https://github.com/org/repo/releases/download/v1.2.18/Pitex-v1.2.18-ubuntu24.04-amd64.deb"
            }),
            sums.clone(),
        ];
        assert_eq!(
            select_asset(&stable_v, "v1.2.18".into(), false, &["ubuntu24.04-amd64.deb"])
                .unwrap()
                .asset_name,
            "Pitex-v1.2.18-ubuntu24.04-amd64.deb"
        );
        let stable_no_v = [
            serde_json::json!({
                "name": "Pitex-1.2.18-windows-amd64.zip",
                "browser_download_url": "https://github.com/org/repo/releases/download/v1.2.18/Pitex-1.2.18-windows-amd64.zip"
            }),
            sums.clone(),
        ];
        assert_eq!(
            select_asset(&stable_no_v, "v1.2.18".into(), false, &["windows-amd64.zip"])
                .unwrap()
                .asset_name,
            "Pitex-1.2.18-windows-amd64.zip"
        );
        // Missing SHA256SUMS is rejected.
        assert!(select_asset(&stable_v[..1], "v1.2.18".into(), false, &["ubuntu24.04-amd64.deb"]).is_err());
        // Non-HTTPS URLs are rejected.
        let http_asset = [
            serde_json::json!({
                "name": "Pitex-v1.2.18-ubuntu24.04-amd64.deb",
                "browser_download_url": "http://example.invalid/Pitex-v1.2.18-ubuntu24.04-amd64.deb"
            }),
            sums.clone(),
        ];
        assert!(select_asset(&http_asset, "v1.2.18".into(), false, &["ubuntu24.04-amd64.deb"]).is_err());
        // Path traversal / wrong prefix / control characters in asset_name are rejected.
        for bad_name in [
            "../Pitex-v1.2.18-ubuntu24.04-amd64.deb",
            "sub/Pitex-v1.2.18-ubuntu24.04-amd64.deb",
            r"sub\Pitex-v1.2.18-ubuntu24.04-amd64.deb",
            "Evil-v1.2.18-ubuntu24.04-amd64.deb",
            "Pitex-v1.2.18-ubuntu24.04-amd64.deb\n",
            "Pitex-v1.2.18-ubuntu24.04-amd64.deb\0",
        ] {
            let bad = [
                serde_json::json!({
                    "name": bad_name,
                    "browser_download_url": "https://example.invalid/pkg.deb"
                }),
                sums.clone(),
            ];
            assert!(
                select_asset(&bad, "v1.2.18".into(), false, &["ubuntu24.04-amd64.deb"]).is_err(),
                "must reject asset_name={bad_name:?}"
            );
        }
    }

    #[test]
    fn r14_download_into_rejects_bad_urls_traversal_and_checksum_mismatch() {
        let root = scratch("r14-sec");
        let updates = root.join("updates");

        // Without the test-only file:// override, file:// and http:// and flag-like URLs are refused.
        for bad_url in [
            "http://example.invalid/pkg.deb",
            "file:///etc/passwd",
            "-K/tmp/evil.cfg",
            "https://example.invalid/has space.deb",
        ] {
            let info = UpdateInfo {
                tag: "v9.0.0".into(),
                asset_name: "Pitex-v9.0.0-ubuntu24.04-amd64.deb".into(),
                asset_url: bad_url.into(),
                checksums_url: "https://example.invalid/SHA256SUMS".into(),
            };
            assert!(download_into(&updates, &info).is_err(), "must reject url={bad_url:?}");
        }

        // Unsafe asset_name (including absolute path escape) is rejected before downloading.
        let escaped = root.join("ESCAPED.deb");
        for bad_name in [
            escaped.to_string_lossy().into_owned(),
            "../escape.deb".into(),
            r"C:\escape.deb".into(),
            "bad\x07.deb".into(),
        ] {
            let info = UpdateInfo {
                tag: "v9.0.0".into(),
                asset_name: bad_name.clone(),
                asset_url: "https://example.invalid/pkg.deb".into(),
                checksums_url: "https://example.invalid/SHA256SUMS".into(),
            };
            assert!(download_into(&updates, &info).is_err(), "must reject asset_name={bad_name:?}");
        }
        assert!(!escaped.exists());

        // Checksum verification rejects tampered bytes, missing entries, and conflicting sums,
        // and cleans up the request directory on failure.
        let _allow_file = allow_file_urls_for_test();
        let payload = root.join("payload.deb");
        std::fs::write(&payload, b"real package payload").unwrap();
        let good_hash = sha256_file_hex(&payload).unwrap();
        let wrong_hash = "0".repeat(64);

        let bad_sums = root.join("SHA256SUMS.bad");
        std::fs::write(&bad_sums, format!("{wrong_hash}  Pitex-v9.0.0-ubuntu24.04-amd64.deb\n")).unwrap();
        let info_mismatch = UpdateInfo {
            tag: "v9.0.0".into(),
            asset_name: "Pitex-v9.0.0-ubuntu24.04-amd64.deb".into(),
            asset_url: format!("file://{}", payload.display()),
            checksums_url: format!("file://{}", bad_sums.display()),
        };
        let err = download_into(&updates, &info_mismatch).unwrap_err();
        assert!(err.contains("checksum mismatch"), "{err}");
        assert_eq!(std::fs::read_dir(&updates).unwrap().count(), 0, "tampered download must be deleted");

        let missing_sums = root.join("SHA256SUMS.missing");
        std::fs::write(&missing_sums, format!("{good_hash}  Pitex-v9.0.0-other.deb\n")).unwrap();
        let info_missing = UpdateInfo {
            checksums_url: format!("file://{}", missing_sums.display()),
            ..info_mismatch.clone()
        };
        assert!(download_into(&updates, &info_missing).unwrap_err().contains("SHA256SUMS"));

        // Conflicting duplicate hashes are rejected; binary-mode `*` + `./` prefix succeeds.
        assert!(expected_sha256_from_sums(
            &format!("{good_hash}  a.deb\n{wrong_hash}  a.deb\n"),
            "a.deb"
        ).is_err());
        assert_eq!(
            expected_sha256_from_sums(&format!("{good_hash} *./a.deb\r\n"), "a.deb").unwrap(),
            good_hash
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn r14_curl_https_passes_proto_flags_and_double_dash() {
        // Isolate PATH mutation in a child process so sibling test threads keep real `curl`.
        if std::env::var("PITEX_R14_CURL_ARGV_CHILD").as_deref() != Ok("1") {
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "update::tests::r14_curl_https_passes_proto_flags_and_double_dash",
                    "--nocapture",
                ])
                .env("PITEX_R14_CURL_ARGV_CHILD", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
                "isolated curl argv test failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("r14-curl-argv");
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let log = root.join("argv.txt");
        let fake_curl = bin.join("curl");
        let tmp = bin.join("curl.tmp");
        std::fs::write(
            &tmp,
            format!("#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > {}\nexit 0\n", shell_quote(&log.to_string_lossy())),
        )
        .unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&tmp, &fake_curl).unwrap();

        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        std::env::set_var("PATH", &bin);

        curl_https("https://example.invalid/release.deb", &["User-Agent: test"], None, 15).unwrap();
        let argv: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        let proto = argv.windows(2).any(|w| w[0] == "--proto" && w[1] == "=https");
        let redir = argv.windows(2).any(|w| w[0] == "--proto-redir" && w[1] == "=https");
        let end_of_opts = argv.windows(2).any(|w| w[0] == "--" && w[1] == "https://example.invalid/release.deb");
        assert!(proto && redir && end_of_opts, "missing HTTPS/-- flags in curl argv: {argv:?}");
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn r14_fast_failing_terminal_does_not_hold_claim_or_in_terminal() {
        if env!("CARGO_PKG_NAME") != "pitex-shell" {
            return;
        }
        if std::env::var("PITEX_R14_FAIL_TERM_CHILD").as_deref() != Ok("1") {
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "update::tests::r14_fast_failing_terminal_does_not_hold_claim_or_in_terminal",
                    "--nocapture",
                ])
                .env("PITEX_R14_FAIL_TERM_CHILD", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
                "isolated failing terminal test failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("r14-fail-term");
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let stand_in = |name: &str, body: &str| {
            let path = bin.join(name);
            let tmp = bin.join(format!("{name}.tmp"));
            std::fs::write(&tmp, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::rename(&tmp, &path).unwrap();
        };
        let revealed = root.join("revealed");
        stand_in("pkexec", "exit 1");
        stand_in("kgx", "exit 1");
        stand_in("gnome-terminal", "exit 1");
        stand_in("konsole", "exit 1");
        stand_in("xterm", "exit 1");
        stand_in("xdg-open", &format!("printf '%s' \"$1\" > {}", shell_quote(&revealed.to_string_lossy())));
        // Keep real curl accessible via symlink in `bin` so PATH can be isolated to `bin` only.
        let real_curl = std::env::var_os("PATH")
            .and_then(|p| std::env::split_paths(&p).map(|d| d.join("curl")).find(|f| f.is_file()));
        let Some(real_curl) = real_curl else {
            let _ = std::fs::remove_dir_all(&root);
            return;
        };
        std::os::unix::fs::symlink(real_curl, bin.join("curl")).unwrap();
        std::env::set_var("PATH", &bin);
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));

        let asset = root.join("asset.deb");
        std::fs::write(&asset, b"deb-bytes").unwrap();
        let sums = root.join("SHA256SUMS");
        std::fs::write(
            &sums,
            format!("{}  Pitex-v9.0.0-ubuntu24.04-amd64.deb\n", sha256_file_hex(&asset).unwrap()),
        )
        .unwrap();
        let _allow = allow_file_urls_for_test();
        let info = UpdateInfo {
            tag: "v9.0.0".into(),
            asset_name: "Pitex-v9.0.0-ubuntu24.04-amd64.deb".into(),
            asset_url: format!("file://{}", asset.display()),
            checksums_url: format!("file://{}", sums.display()),
        };
        let outcome = download_and_install(&info).unwrap();
        assert_eq!(outcome, InstallOutcome::ManualFallback);
        assert!(!IN_TERMINAL.load(std::sync::atomic::Ordering::Acquire));
        let lock = download_directory().unwrap().join("install.lock");
        assert!(document_session_core::try_lock_file(&lock, true).unwrap().is_some());
        // Clean up the staged manual-fallback dir revealed to xdg-open.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !revealed.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Ok(staged_dir) = std::fs::read_to_string(&revealed) {
            let p = PathBuf::from(staged_dir.trim());
            if p.starts_with("/tmp") {
                let _ = std::fs::remove_dir_all(p);
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn r14_hold_claim_for_terminal_cleans_staging_and_releases_claim_on_timeout() {
        let _serial = test_serial();
        let _running = INSTALLING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = scratch("r14-term-timeout");
        let staging = root.join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("pitex.deb"), b"staged deb").unwrap();
        let ready_lock = staging.join("terminal.lock");

        claim_install(&root).unwrap();
        hold_claim_for_terminal(
            ready_lock,
            staging.clone(),
            Duration::from_millis(120),
            Duration::from_millis(20),
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while IN_TERMINAL.load(std::sync::atomic::Ordering::Acquire) {
            assert!(std::time::Instant::now() < deadline, "IN_TERMINAL stayed set after timeout");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!staging.exists(), "timed-out terminal staging dir was leaked: {}", staging.display());
        assert!(
            document_session_core::try_lock_file(&root.join("install.lock"), true)
                .unwrap()
                .is_some(),
            "CLAIM must be released after terminal timeout"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn r14_win_powershell_quote_handles_smart_quotes_and_script_silences_self_remove() {
        let quoted = powershell_quote("C:\\O'Brien\u{2018}\u{2019}\u{201A}\u{201B}\\pitex.exe");
        assert_eq!(
            quoted,
            "'C:\\O''Brien\u{2018}\u{2018}\u{2019}\u{2019}\u{201A}\u{201A}\u{201B}\u{201B}\\pitex.exe'"
        );
        let script = windows_update_script(
            42,
            Path::new("C:\\O\u{2019}Brien\\bin\\pitex.exe"),
            Path::new("C:\\Old\\bin\\pitex.exe"),
            Path::new("C:\\cache\\req"),
            "ACTION",
        );
        assert!(script.contains("'C:\\O\u{2019}\u{2019}Brien\\bin\\pitex.exe'"), "{script}");
        assert!(
            script.contains("Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue"),
            "self-cleanup Remove-Item must silence transient locks:\n{script}"
        );
    }

    #[test]
    fn r14_win_resolves_system32_tools_and_prefers_system32_powershell() {
        let root = scratch("r14-win-tools");
        let sysroot = root.join("Windows");
        let ps_dir = sysroot.join("System32").join("WindowsPowerShell").join("v1.0");
        let planted_dir = root.join("Downloads");
        std::fs::create_dir_all(&ps_dir).unwrap();
        std::fs::create_dir_all(&planted_dir).unwrap();
        let sys_ps = ps_dir.join("powershell.exe");
        std::fs::write(&sys_ps, b"").unwrap();
        std::fs::write(planted_dir.join("powershell.exe"), b"").unwrap();

        assert_eq!(
            resolve_windows_system32_tool_from(Some(sysroot.as_os_str()), "tar.exe"),
            sysroot.join("System32").join("tar.exe")
        );
        assert_eq!(
            resolve_windows_system32_tool_from(Some(sysroot.as_os_str()), "tasklist.exe"),
            sysroot.join("System32").join("tasklist.exe")
        );
        let path_env = std::env::join_paths([PathBuf::from("."), planted_dir.clone()]).unwrap();
        assert_eq!(
            resolve_windows_powershell_from(Some(sysroot.as_os_str()), Some(path_env.as_os_str())),
            Some(sys_ps.clone()),
            "System32 WindowsPowerShell must win over PATH entries"
        );
        // If System32 lacks powershell.exe, ignore relative PATH entries and use absolute ones.
        std::fs::remove_file(&sys_ps).unwrap();
        assert_eq!(
            resolve_windows_powershell_from(Some(sysroot.as_os_str()), Some(path_env.as_os_str())),
            Some(planted_dir.join("powershell.exe"))
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn r14_win_try_exit_for_update_runs_before_exit_teardown_before_exiting() {
        if std::env::var("PITEX_R14W30_CHILD").as_deref() == Ok("1") {
            let marker = PathBuf::from(std::env::var("PITEX_R14W30_MARKER").unwrap());
            let request = PathBuf::from(std::env::var("PITEX_R14W30_REQ").unwrap());
            let mut helper = Command::new("/bin/sh");
            helper.args(["-c", "exit 0"]);
            arm(helper, request, "v9.9.9");
            let _ = try_exit_for_update(|| {
                std::fs::write(&marker, b"teardown-ran").unwrap();
            });
            panic!("try_exit_for_update should have exited with 0");
        }
        let root = scratch("r14w30");
        let marker = root.join("teardown.marker");
        let request = root.join("req");
        std::fs::create_dir_all(&request).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "update::tests::r14_win_try_exit_for_update_runs_before_exit_teardown_before_exiting", "--nocapture"])
            .env("PITEX_R14W30_CHILD", "1")
            .env("PITEX_R14W30_MARKER", &marker)
            .env("PITEX_R14W30_REQ", &request)
            .output()
            .unwrap();
        assert!(output.status.success(), "child failed: {:?}", output);
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "teardown-ran");
        let _ = std::fs::remove_dir_all(root);
    }
}
