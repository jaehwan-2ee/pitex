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

/// `GET` the latest release and pick this platform's asset. Runs the same
/// `releases/latest` lookup on every OS; only the asset filter differs.
fn latest_release() -> Result<UpdateInfo, String> {
    let body = curl(
        &[
            "-fsSL",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            &format!("User-Agent: {USER_AGENT}"),
            crate::identity::current().release_api,
        ],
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
        let manifest = curl(
            &[
                "-fsSL",
                "-H",
                "Accept: application/json",
                "-H",
                &format!("User-Agent: {USER_AGENT}"),
                &manifest_url,
            ],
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
    // Preferred asset first — e.g. Windows favors the setup.exe installer
    // and only falls back to the portable zip if a release lacks one.
    let asset = suffixes
        .iter()
        .find_map(|suffix| {
            assets.iter().find_map(|asset| {
                let name = asset.get("name")?.as_str()?;
                if !name.ends_with(suffix) || nightly && name != format!("Pitex-Nightly-{tag}-{suffix}") {
                    return None;
                }
                let url = asset.get("browser_download_url")?.as_str()?;
                Some((name.to_string(), url.to_string()))
            })
        })
        .ok_or_else(|| format!("No suitable asset in release {tag}."))?;
    Ok(UpdateInfo {
        tag,
        asset_name: asset.0,
        asset_url: asset.1,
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
    CLAIM.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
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
fn terminal_command_holding(ready_lock: &Path, shared_lock: &Path, command: &str) -> String {
    let inner = format!(
        "flock {} sh -c {}",
        shell_quote(&shared_lock.to_string_lossy()),
        shell_quote(command),
    );
    format!(
        "flock {} sh -c {}",
        shell_quote(&ready_lock.to_string_lossy()),
        shell_quote(&inner),
    )
}

/// After a terminal took the install: once the terminal acquires `ready_lock`,
/// hand off `CLAIM` by releasing this process's fd so the terminal's inner
/// `flock` immediately owns `updates/install.lock` independently of this
/// window. Keep `IN_TERMINAL` set until the terminal exits and drops
/// `ready_lock` (R6B-35).
#[cfg(all(unix, not(target_os = "macos")))]
fn hold_claim_for_terminal(ready_lock: PathBuf, start: Duration, poll: Duration) {
    IN_TERMINAL.store(true, std::sync::atomic::Ordering::Release);
    std::thread::spawn(move || {
        let held = || matches!(document_session_core::try_lock_file(&ready_lock, true), Ok(None));
        let deadline = std::time::Instant::now() + start;
        while !held() && std::time::Instant::now() < deadline {
            std::thread::sleep(poll);
        }
        // Transfer the shared `install.lock` to the terminal (or release it if
        // the terminal never started within `start`).
        release_install();
        while held() {
            std::thread::sleep(poll);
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

/// Download into a fresh `<root>/<uuid>/` directory; the file name is kept
/// so installers see the versioned name. A failed download removes its
/// own directory and nothing else.
fn download_into(root: &Path, info: &UpdateInfo) -> Result<PathBuf, String> {
    let request = root.join(crate::model::uuid_v4());
    std::fs::create_dir_all(&request).map_err(|e| e.to_string())?;
    let path = request.join(&info.asset_name);
    // The native path: a lossy one would write somewhere `install` never reads.
    let arguments: [&std::ffi::OsStr; 4] = ["-fSL".as_ref(), "-o".as_ref(), path.as_os_str(), info.asset_url.as_ref()];
    if let Err(error) = curl(&arguments, 600) {
        let _ = std::fs::remove_dir_all(&request);
        return Err(error);
    }
    Ok(path)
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
    if crate::compat::run_in_external_terminal(&terminal_command_holding(&ready_lock, &shared_lock, &command), None) {
        hold_claim_for_terminal(ready_lock, Duration::from_secs(60), Duration::from_millis(50));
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

#[cfg(windows)]
fn ensure_no_other_windows_open() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let exe_name = crate::identity::current().windows_exe_name;
    let output = Command::new("tasklist")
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

#[cfg(windows)]
fn resolve_windows_powershell() -> Option<PathBuf> {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("powershell.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(root) = std::env::var_os("SystemRoot") {
        let candidate = PathBuf::from(root)
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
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
    // the guaranteed fallback. Both are console tools — no window.
    let mut untar = Command::new("tar");
    untar
        .args(["-xf", &downloaded.to_string_lossy()])
        .current_dir(&staging)
        .stdin(std::process::Stdio::null())
        .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut expand = Command::new("powershell");
    expand
        .args([
            "-NoProfile",
            "-Command",
            &format!(
                "Expand-Archive -Force -LiteralPath {} -DestinationPath {}",
                powershell_quote(&downloaded.to_string_lossy()),
                powershell_quote(&staging.to_string_lossy())
            ),
        ])
        .stdin(std::process::Stdio::null())
        .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let extracted = untar
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
        || expand.status().map(|s| s.success()).unwrap_or(false);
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

#[cfg(any(windows, test))]
fn powershell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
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
Remove-Item -LiteralPath $PSCommandPath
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
        let assets = ["old", "new"].map(|tag| serde_json::json!({
            "name": format!("Pitex-Nightly-{tag}-windows-amd64.zip"), "browser_download_url": tag
        }));
        for tag in ["new", "old"] {
            let selected = select_asset(&assets, tag.into(), true, &["windows-amd64.zip"]).unwrap();
            assert_eq!(selected.asset_url, tag);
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
        let info = UpdateInfo { tag: "v1.1.4".into(), asset_name: "update.deb".into(), asset_url: String::new() };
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
        std::fs::write(root.join("asset.deb"), "package").unwrap();
        let info = UpdateInfo { tag: "v9.0.0".into(), asset_name: "update.deb".into(), asset_url: format!("file://{}", root.join("asset.deb").display()) };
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
        let root = scratch("download");
        let source = root.join("asset.bin");
        std::fs::write(&source, "COMPLETE").unwrap();
        let updates = root.join("updates");
        let good = UpdateInfo {
            tag: "v9.0.0".into(),
            asset_name: "Pitex-v9.0.0-ubuntu24.04-amd64.deb".into(),
            asset_url: format!("file://{}", source.display()),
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
        let info = UpdateInfo { tag: "v9.0.0".into(), asset_name: "x.deb".into(), asset_url: "file:///nonexistent".into() };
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
        assert_eq!(claim_install(&root), Ok(()));
        // Claiming again in this process keeps the claim it holds.
        assert_eq!(claim_install(&root), Ok(()));
        assert!(document_session_core::try_lock_file(&lock, true).unwrap().is_none(), "another window took it too");
        release_install();
        assert!(document_session_core::try_lock_file(&lock, true).unwrap().is_some());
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
        let release = |tag: &str| UpdateInfo { tag: tag.into(), asset_name: "x.zip".into(), asset_url: String::new() };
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
            let asset = PathBuf::from(std::env::var("PITEX_R6B35_ASSET").unwrap());
            let info = UpdateInfo {
                tag: "v9.0.0".into(),
                asset_name: "update.deb".into(),
                asset_url: format!("file://{}", asset.display()),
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
}
