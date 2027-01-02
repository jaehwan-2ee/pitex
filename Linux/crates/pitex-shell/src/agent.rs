//! Port of `PiRPC.swift`, `PiAgentProcess.swift`, `PiAuthStore.swift`, and
//! `AgentCoordinator.swift` — the `pi --mode rpc` subprocess plus the
//! transcript/state machine driving the assistant panel.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};

use crate::model::uuid_v4;

// ─── PiPaths (verbatim) ─────────────────────────────────────────────────────

/// App-local pi home — `~/.config/pitex/pi` on Linux, `PI_CODING_AGENT_DIR`
/// wins for debugging.
pub mod pi_paths {
    use std::path::PathBuf;

    pub fn agent_directory() -> PathBuf {
        if let Ok(override_dir) = std::env::var("PI_CODING_AGENT_DIR") {
            if !override_dir.is_empty() {
                let expanded = if let Some(rest) = override_dir.strip_prefix("~/") {
                    dirs::home_dir()
                        .map(|h| h.join(rest))
                        .unwrap_or_else(|| PathBuf::from(&override_dir))
                } else {
                    PathBuf::from(override_dir)
                };
                return expanded;
            }
        }
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(crate::identity::current().xdg_dir_name)
            .join("pi")
    }
    pub fn auth_file() -> PathBuf {
        agent_directory().join("auth.json")
    }
    pub fn settings_file() -> PathBuf {
        agent_directory().join("settings.json")
    }
    pub fn models_file() -> PathBuf {
        agent_directory().join("models.json")
    }
    pub fn skills_directory() -> PathBuf {
        agent_directory().join("skills")
    }
    /// App-owned parent for managed runtimes (`pi-runtime`, `node`). When
    /// `PI_CODING_AGENT_DIR` is overridden (e.g. `/home/user/agent`), keep
    /// managed directories inside it rather than climbing to its parent where
    /// an unrelated `/home/user/node` project may live.
    fn managed_root() -> PathBuf {
        if std::env::var_os("PI_CODING_AGENT_DIR").is_some_and(|v| !v.is_empty()) {
            return agent_directory().join(".pitex-managed");
        }
        agent_directory()
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    }
    pub fn runtime_directory() -> PathBuf {
        managed_root().join("pi-runtime")
    }
    /// Node.js that Pitex installs for itself (`pi_installer::install_pinned_node`).
    pub fn pinned_node_directory() -> PathBuf {
        managed_root().join("node")
    }
    /// The pinned Node's executable directory (Windows archives have no bin/).
    pub fn pinned_node_bin() -> PathBuf {
        if cfg!(windows) { pinned_node_directory() } else { pinned_node_directory().join("bin") }
    }
    /// The app-local launcher. Unix publishes a `bin/pi` symlink into the
    /// package's `dist/cli.js`; Windows skips the indirection (no symlink
    /// privilege) and points straight at the installed `cli.js` — `launch`
    /// runs `.js` entry points through Bun/Node on every platform.
    #[cfg(unix)]
    pub fn runtime_executable() -> PathBuf {
        runtime_directory().join("bin/pi")
    }
    #[cfg(windows)]
    pub fn runtime_executable() -> PathBuf {
        let dist = runtime_directory().join("node_modules/@earendil-works/pi-coding-agent/dist");
        let unbundled = dist.join("cli.js");
        if unbundled.exists() {
            unbundled
        } else {
            dist.join("bundle/cli.js")
        }
    }
    /// `configurationFile(customProvider:)` — creates the file when missing.
    pub fn configuration_file(custom_provider: bool) -> std::io::Result<PathBuf> {
        let url = if custom_provider {
            models_file()
        } else {
            settings_file()
        };
        std::fs::create_dir_all(agent_directory())?;
        if !url.exists() {
            let initial = if custom_provider {
                "{\n  \"providers\": {}\n}\n"
            } else {
                "{\n}\n"
            };
            std::fs::write(&url, initial)?;
        }
        Ok(url)
    }
}

/// `PiAuthStore` — true when any provider credential exists in app-local
/// `auth.json`. Token material never leaves the file.
pub fn pi_has_any_credential() -> bool {
    std::fs::read(pi_paths::auth_file())
        .ok()
        .and_then(|d| serde_json::from_slice::<Value>(&d).ok())
        .and_then(|v| v.as_object().map(|o| !o.is_empty()))
        .unwrap_or(false)
}

/// `PiExecutableLocator.resolve(environment:)` — PI_AGENT_PATH wins, then a
/// runtime bundled with the install, then the app-local runtime, then PATH.
pub fn locate_pi_executable_in(environment: &HashMap<String, String>) -> Option<PathBuf> {
    if let Some(env) = environment.get("PI_AGENT_PATH") {
        if !env.is_empty() && is_executable(Path::new(env)) {
            return Some(PathBuf::from(env));
        }
    }
    if let Some(bundled) = bundled_executable() {
        return Some(bundled);
    }
    if is_executable(&pi_paths::runtime_executable()) {
        return Some(pi_paths::runtime_executable());
    }
    PiToolchain::find("pi", environment)
}

/// A pi runtime shipped inside the install image — the Linux counterpart of
/// `Bundle.main.resourceURL/pi-runtime/bin/pi`. Packaging can drop the
/// runtime next to the executable or under the shared data directory.
/// On Windows the launcher is the package's `cli.js` itself (see
/// `runtime_executable`), so the candidates mirror that layout.
#[cfg(unix)]
fn bundled_executable() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    for candidate in [
        dir.join("pi-runtime/bin/pi"),
        dir.join(format!("../share/{}/pi-runtime/bin/pi", crate::identity::current().linux_share_dir_name)),
        dir.join(format!("../lib/{}/pi-runtime/bin/pi", crate::identity::current().linux_share_dir_name)),
    ] {
        let candidate = candidate.canonicalize().unwrap_or(candidate);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}
#[cfg(windows)]
fn bundled_executable() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    const ENTRY: &str = "pi-runtime/node_modules/@earendil-works/pi-coding-agent/dist/cli.js";
    for candidate in [
        dir.join(ENTRY),
        dir.join(format!("../share/{}/{ENTRY}", crate::identity::current().linux_share_dir_name)),
        dir.join(format!("../lib/{}/{ENTRY}", crate::identity::current().linux_share_dir_name)),
    ] {
        let candidate = candidate.canonicalize().unwrap_or(candidate);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

pub fn app_local_runtime_installed() -> bool {
    is_executable(&pi_paths::runtime_executable())
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Windows has no permission-bit executability: a file is launchable when it
/// exists and carries a runnable extension — `launch` routes `.js`-family
/// entry points through Bun/Node, the rest through `cmd`.
#[cfg(windows)]
fn is_executable(path: &Path) -> bool {
    const RUNNABLE: [&str; 7] = ["exe", "com", "bat", "cmd", "ps1", "js", "mjs"];
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| RUNNABLE.contains(&e.to_ascii_lowercase().as_str()))
            .unwrap_or(false)
}

/// Successful login-shell PATH probes by (home, environment). An interactive
/// shell sources rc files and can take seconds, so each input probes once
/// until discovery misses a tool. A failed or timed-out probe is not stored.
#[cfg(unix)]
static LOGIN_SHELL_PATHS: Mutex<LoginShellPaths> = Mutex::new(std::collections::BTreeMap::new());
#[cfg(unix)]
type LoginShellPaths =
    std::collections::BTreeMap<(PathBuf, std::collections::BTreeMap<String, String>), String>;

/// `PiToolchain` — an app launched from a desktop session misses the PATH
/// entries shell startup files and version managers add. Discover once per
/// operation, then reuse the same PATH for installation, RPC and
/// authentication. The login-shell PATH is cached per input (see
/// `LOGIN_SHELL_PATHS`). `discover` blocks (shell probe + npm prefix probe),
/// so it always runs on a worker thread, never the GTK main loop.
#[derive(Clone, Debug)]
pub struct PiToolchain {
    pub environment: HashMap<String, String>,
    pub bun: Option<PathBuf>,
    pub node: Option<PathBuf>,
    pub npm: Option<PathBuf>,
}

impl PiToolchain {
    /// System directories appended after the ambient PATH — the Linux
    /// counterpart of `/opt/homebrew/bin` & friends in the Swift default.
    #[cfg(unix)]
    pub const SYSTEM_DIRECTORIES: [&'static str; 7] = [
        "/usr/local/bin",
        "/home/linuxbrew/.linuxbrew/bin",
        "/opt/bin",
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
    ];
    /// The Windows counterpart: the standard Node.js installer targets plus
    /// the `nvm-windows` shim directory (covered again via `NVM_SYMLINK`).
    #[cfg(windows)]
    pub const SYSTEM_DIRECTORIES: [&'static str; 3] = [
        "C:\\Program Files\\nodejs",
        "C:\\Program Files (x86)\\nodejs",
        "C:\\Program Files\\Git\\bin",
    ];

    /// Names a PATH probe should try: on Unix the bare name, on Windows the
    /// name plus each PATHEXT-style runnable suffix (`npm` resolves to
    /// `npm.cmd`, `pi` to `pi.cmd`, …).
    #[cfg(unix)]
    fn executable_names(name: &str) -> Vec<String> {
        vec![name.to_string()]
    }
    #[cfg(windows)]
    fn executable_names(name: &str) -> Vec<String> {
        [".exe", ".cmd", ".bat", ".ps1", ""]
            .iter()
            .map(|ext| format!("{name}{ext}"))
            .collect()
    }

    pub fn find(name: &str, environment: &HashMap<String, String>) -> Option<PathBuf> {
        let path = environment.get("PATH")?;
        std::env::split_paths(path)
            .flat_map(|dir| {
                Self::executable_names(name)
                    .into_iter()
                    .map(move |n| dir.join(&n))
            })
            .find(|candidate| is_executable(candidate))
    }

    /// `PiToolchain.discover(environment:home:systemDirectories:)` — verbatim.
    /// Order matters: ambient PATH, system dirs, version-manager homes,
    /// package-manager prefixes, then an interactive login-shell probe whose
    /// entries lead, then nvm/fnm version directories, and finally npm's
    /// global prefix (for a bun installed globally without PATH).
    pub fn discover(
        environment: HashMap<String, String>,
        home: &Path,
        system_directories: &[&str],
    ) -> PiToolchain {
        // Explorer commonly supplies "Path"; Windows keys are case-insensitive.
        #[cfg(windows)]
        let environment = environment.into_iter().map(|(key, value)| (key.to_ascii_uppercase(), value)).collect();
        let mut result = PiToolchain {
            environment,
            bun: None,
            node: None,
            npm: None,
        };
        let mut paths: Vec<String> = result
            .environment
            .get("PATH")
            .map(|p| {
                std::env::split_paths(std::ffi::OsStr::new(p))
                    .map(|d| d.to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        paths.extend(system_directories.iter().map(|s| s.to_string()));
        // Version-manager and user-prefix install dirs, relative to home.
        #[cfg(unix)]
        let home_relative: [&str; 8] = [
            ".bun/bin",
            ".npm-global/bin",
            ".local/bin",
            ".volta/bin",
            ".asdf/shims",
            ".local/share/mise/shims",
            ".nix-profile/bin",
            ".local/share/pnpm",
        ];
        #[cfg(windows)]
        let home_relative: [&str; 6] = [
            ".bun/bin",
            "AppData/Roaming/npm",
            "AppData/Local/Programs/bun",
            "AppData/Local/pnpm",
            "scoop/shims",
            ".volta/bin",
        ];
        for rel in home_relative {
            paths.push(home.join(rel).to_string_lossy().into_owned());
        }
        // Prefix env keys — the value is a prefix, the binaries live in bin/
        // (except on Windows, where the npm/pnpm prefix IS the shim directory,
        // while BUN_INSTALL places bun.exe under bin\).
        #[cfg(unix)]
        for key in [
            "BUN_INSTALL",
            "NPM_CONFIG_PREFIX",
            "npm_config_prefix",
            "HOMEBREW_PREFIX",
        ] {
            if let Some(prefix) = result.environment.get(key) {
                if !prefix.is_empty() {
                    let expanded = expand_tilde(prefix, home);
                    paths.push(format!("{expanded}/bin"));
                }
            }
        }
        #[cfg(windows)]
        paths.extend(windows_prefix_env_dirs(&result.environment, home));
        // These keys already name the executable directory itself —
        // nvm-windows' active-version symlink is the main one.
        #[cfg(windows)]
        for key in ["NVM_SYMLINK", "NVM_HOME"] {
            if let Some(dir) = result.environment.get(key) {
                if !dir.is_empty() {
                    paths.push(expand_tilde(dir, home));
                }
            }
        }
        update_path(&mut result.environment, &paths);
        // Interactive startup is needed for .zshrc/.bashrc-managed installs.
        // The timeout prevents a shell startup prompt from hanging the app.
        // Windows has no login shell — PATH probing ends here.
        #[cfg(unix)]
        let probe_key = (home.to_path_buf(), result.environment.clone().into_iter().collect());
        #[cfg(unix)]
        {
            let shell = result
                .environment
                .get("SHELL")
                .cloned()
                .unwrap_or_else(|| "/bin/bash".into());
            // The lock is held across the probe so concurrent discovers share one shell.
            let mut cache = LOGIN_SHELL_PATHS.lock().unwrap_or_else(|e| e.into_inner());
            let probed = match cache.get(&probe_key) {
                Some(path) => Some(path.clone()),
                None => {
                    let path = run_probe(
                        &shell,
                        &[
                            "-ilc".into(),
                            "/usr/bin/printf '\\0'; /usr/bin/printenv PATH".into(),
                        ],
                        &result.environment,
                        home,
                        5,
                    )
                    .and_then(|out| {
                        String::from_utf8_lossy(&out)
                            .rsplit('\0')
                            .next()
                            .and_then(|s| s.lines().next())
                            .map(|s| s.to_string())
                    });
                    if let Some(path) = &path {
                        cache.insert(probe_key.clone(), path.clone());
                    }
                    path
                }
            };
            drop(cache);
            if let Some(path) = probed {
                let mut shell_paths: Vec<String> =
                    std::env::split_paths(std::ffi::OsStr::new(&path))
                        .map(|d| d.to_string_lossy().into_owned())
                        .collect();
                shell_paths.extend(paths);
                paths = shell_paths;
            }
        }
        // nvm/fnm may only initialize in a terminal with a TTY. Their
        // installed binaries are still usable directly.
        #[cfg(unix)]
        for (directory, suffix) in [
            (".nvm/versions/node", "bin"),
            (".local/share/fnm/node-versions", "installation/bin"),
        ] {
            let root = home.join(directory);
            let mut versions: Vec<String> = std::fs::read_dir(&root)
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            versions.sort_by(|a, b| numeric_compare(b, a));
            for version in versions {
                paths.push(
                    root.join(&version)
                        .join(suffix)
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
        // Last, so a user's own Bun or Node wins over the one Pitex installed.
        paths.push(pi_paths::pinned_node_bin().to_string_lossy().into_owned());
        update_path(&mut result.environment, &paths);
        result.node = Self::find("node", &result.environment);
        result.npm = Self::find("npm", &result.environment);
        // npm's global prefix can be customized without adding it to PATH.
        if Self::find("bun", &result.environment).is_none() {
            if let Some((exe, args)) =
                result.npm_command(&["prefix".into(), "--global".into()])
            {
                if let Some(prefix) =
                    exe.to_str()
                        .and_then(|exe| run_probe(exe, &args, &result.environment, home, 5))
                        .and_then(|out| {
                            String::from_utf8_lossy(&out)
                                .lines()
                                .filter(|l| !l.is_empty())
                                .last()
                                .filter(|l| Path::new(l).is_absolute())
                                .map(|s| s.to_string())
                        })
                {
                    #[cfg(unix)]
                    paths.insert(0, format!("{prefix}/bin"));
                    #[cfg(windows)]
                    paths.insert(0, prefix);
                    update_path(&mut result.environment, &paths);
                }
            }
        }
        result.bun = Self::find("bun", &result.environment);
        #[cfg(windows)]
        if let Some(bun) = &mut result.bun {
            follow_npm_bun(bun);
        }
        // A Node older than pi's minimum fails the install's smoke check:
        // put the pinned Node first instead, or report none so the
        // installer downloads it.
        if result.bun.is_none()
            && result.node.as_ref().is_some_and(|node| !node_meets_minimum(node, &result.environment, home))
        {
            paths.insert(0, pi_paths::pinned_node_bin().to_string_lossy().into_owned());
            update_path(&mut result.environment, &paths);
            result.node = Self::find("node", &result.environment)
                .filter(|node| node_meets_minimum(node, &result.environment, home));
            result.npm = result.node.as_ref().and_then(|_| Self::find("npm", &result.environment));
        }
        // Forget the probe when a needed tool is missing, so one installed
        // into a shell-only PATH is found on the next try without a restart.
        #[cfg(unix)]
        if result.bun.is_none() && result.node.is_none()
            || locate_pi_executable_in(&result.environment).is_none()
        {
            LOGIN_SHELL_PATHS.lock().unwrap_or_else(|e| e.into_inner()).remove(&probe_key);
        }
        result
    }

    /// npm can be a JS symlink or an executable version-manager shim; a `.js`
    /// script runs through node instead of relying on its `env` shebang.
    pub fn npm_command(&self, arguments: &[String]) -> Option<(PathBuf, Vec<String>)> {
        let (npm, node) = (self.npm.as_ref()?, self.node.as_ref()?);
        let script = crate::model::standardize(npm.clone());
        if script
            .extension()
            .map(|e| e == "js")
            .unwrap_or(false)
        {
            let mut args = vec![script.to_string_lossy().into_owned()];
            args.extend(arguments.iter().cloned());
            Some((node.clone(), args))
        } else {
            Some((npm.clone(), arguments.to_vec()))
        }
    }

    /// `launch(_:arguments:)` — do not rely on a JavaScript executable's
    /// `env node` shebang: Bun-only machines must use Bun for the agent
    /// itself, not just for its installer.
    pub fn launch(
        &self,
        executable: &Path,
        arguments: &[String],
    ) -> Result<(PathBuf, Vec<String>), String> {
        // Node cannot load a main module spelled as a Windows verbatim disk
        // path (\\?\C:\...). Reuse the app's canonical, plain-path helper.
        let script = crate::model::standardize(executable.to_path_buf());
        let header = std::fs::File::open(&script)
            .ok()
            .and_then(|mut f| {
                let mut buf = vec![0u8; 256];
                let n = std::io::Read::read(&mut f, &mut buf).ok()?;
                buf.truncate(n);
                Some(buf)
            })
            .map(|b| {
                String::from_utf8_lossy(&b)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string()
            })
            .unwrap_or_default();
        // Rust handles cmd/bat escaping natively; PowerShell needs an interpreter.
        #[cfg(windows)]
        if let Some(ext) = script.extension().and_then(|e| e.to_str()) {
            let lower = ext.to_ascii_lowercase();
            if lower == "cmd" || lower == "bat" {
                return Ok((script, arguments.to_vec()));
            }
            if lower == "ps1" {
                let mut args = vec![
                    "-NoProfile".into(),
                    "-ExecutionPolicy".into(),
                    "Bypass".into(),
                    "-File".into(),
                    script.to_string_lossy().into_owned(),
                ];
                args.extend(arguments.iter().cloned());
                let powershell = resolve_windows_powershell_in(
                    std::env::var("SystemRoot").ok().as_deref(),
                    |p| p.is_file(),
                );
                return Ok((powershell, args));
            }
        }
        let java_script = ["js", "mjs", "cjs", "ts", "mts", "cts"]
            .iter()
            .any(|ext| script.extension().map(|e| e == *ext).unwrap_or(false))
            || (header.starts_with("#!")
                && (header.contains("node") || header.contains("bun")));
        if !java_script {
            return Ok((executable.to_path_buf(), arguments.to_vec()));
        }
        if let Some(bun) = &self.bun {
            // Pi 0.85's bundled undici imports fail under Bun 1.3. The
            // package also ships an unbundled CLI that avoids those imports.
            let unbundled = script
                .parent()
                .and_then(|p| p.parent())
                .map(|p| p.join("cli.js"));
            let entry = if script.file_name().map(|n| n == "cli.js").unwrap_or(false)
                && script
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n == "bundle")
                    .unwrap_or(false)
                && unbundled.as_ref().map(|p| p.exists()).unwrap_or(false)
            {
                unbundled.unwrap()
            } else {
                script
            };
            let mut args = vec!["--bun".into(), entry.to_string_lossy().into_owned()];
            args.extend(arguments.iter().cloned());
            return Ok((bun.clone(), args));
        }
        if let Some(node) = &self.node {
            let mut args = vec![script.to_string_lossy().into_owned()];
            args.extend(arguments.iter().cloned());
            return Ok((node.clone(), args));
        }
        Err(pi_installer::RUNTIME_MISSING.into())
    }
}

/// npm installs Bun as `bun.cmd`, and Rust passes no argument with a line
/// break to a `.cmd`; the program that one starts takes any (R11W-15).
#[cfg(any(windows, test))]
fn follow_npm_bun(bun: &mut PathBuf) {
    let program = bun.with_file_name("node_modules/bun/bin/bun.exe");
    if bun.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("cmd")) && program.is_file() {
        *bun = program;
    }
}

/// Windows env-prefix directories for Node/Bun discovery: Bun installs to
/// `%BUN_INSTALL%\bin\bun.exe`, whereas npm/pnpm prefixes are shim directories.
#[cfg(any(windows, test))]
fn windows_prefix_env_dirs(environment: &HashMap<String, String>, home: &Path) -> Vec<String> {
    let mut dirs = Vec::new();
    if let Some(prefix) = environment.get("BUN_INSTALL").filter(|s| !s.is_empty()) {
        let expanded = expand_tilde(prefix, home);
        let trimmed = expanded.trim_end_matches(['\\', '/']);
        dirs.push(format!(r"{trimmed}\bin"));
    }
    for key in ["NPM_CONFIG_PREFIX", "npm_config_prefix", "PNPM_HOME"] {
        if let Some(prefix) = environment.get(key).filter(|s| !s.is_empty()) {
            dirs.push(expand_tilde(prefix, home));
        }
    }
    dirs
}

/// Resolves a Windows `System32` executable explicitly so `CreateProcessW`
/// never searches the install directory, CWD, or an untrusted `PATH`.
#[cfg(any(windows, test))]
fn resolve_windows_system_exe(system_root: Option<&str>, name: &str) -> PathBuf {
    let root = system_root.filter(|s| !s.is_empty()).unwrap_or(r"C:\Windows");
    let trimmed = root.trim_end_matches(['\\', '/']);
    PathBuf::from(format!(r"{trimmed}\System32\{name}"))
}

/// Resolves Windows PowerShell explicitly (preferring `Sysnative` under WOW64),
/// never returning bare `"powershell"` whose empty parent would pollute `PATH`.
#[cfg(any(windows, test))]
fn resolve_windows_powershell_in(
    system_root: Option<&str>,
    is_file: impl Fn(&Path) -> bool,
) -> PathBuf {
    let root = system_root.filter(|s| !s.is_empty()).unwrap_or(r"C:\Windows");
    let trimmed = root.trim_end_matches(['\\', '/']);
    for sub in ["Sysnative", "System32"] {
        let candidate = PathBuf::from(format!(
            r"{trimmed}\{sub}\WindowsPowerShell\v1.0\powershell.exe"
        ));
        if is_file(&candidate) {
            return candidate;
        }
    }
    PathBuf::from(format!(
        r"{trimmed}\System32\WindowsPowerShell\v1.0\powershell.exe"
    ))
}

/// Rewrite `environment["PATH"]` to the deduped absolute entries of `paths`
/// (`updatePath` in the Swift closure).
fn update_path(environment: &mut HashMap<String, String>, paths: &[String]) {
    let mut seen = std::collections::HashSet::new();
    let separator = if cfg!(windows) { ";" } else { ":" };
    environment.insert(
        "PATH".into(),
        paths
            .iter()
            .filter(|p| Path::new(p).is_absolute() && seen.insert((*p).clone()))
            .cloned()
            .collect::<Vec<_>>()
            .join(separator),
    );
}

/// `ProcessRunner().run(DirectCommandPlan…)` — a short-lived probe: run the
/// command with the toolchain PATH and return stdout only on a clean
/// completed exit(0).
/// pi's `engines.node` (`@earendil-works/pi-coding-agent` 1.5.2 and its
/// pi-codemode dependency both declare `>=22.19.0`).
pub const MINIMUM_NODE_VERSION: &str = "22.19.0";

/// `node --version` prints `v22.19.0`; an unreadable answer counts as too old.
fn node_version_meets_minimum(output: &str) -> bool {
    let version = output.trim().strip_prefix('v').unwrap_or("");
    version.split('.').count() == 3
        && version.split('.').all(|part| part.starts_with(|c: char| c.is_ascii_digit()))
        && !pi_installer::is_older(version, MINIMUM_NODE_VERSION)
}

fn node_meets_minimum(node: &Path, environment: &HashMap<String, String>, home: &Path) -> bool {
    // A lossy name could run a sibling executable.
    node.to_str()
        .and_then(|node| run_probe(node, &["--version".into()], environment, home, 5))
        .is_some_and(|output| node_version_meets_minimum(&String::from_utf8_lossy(&output)))
}

fn run_probe(
    executable: &str,
    arguments: &[String],
    environment: &HashMap<String, String>,
    home: &Path,
    timeout_secs: u64,
) -> Option<Vec<u8>> {
    let plan = build_core::DirectCommandPlan::new(
        executable,
        arguments.to_vec(),
        // `home` itself, never a lossy rename of it.
        build_core::WorkingDirectoryPolicy::ProjectRoot,
        build_core::EnvironmentPolicy::Inherit {
            overrides: environment.clone(),
        },
    )
    .ok()?;
    let result = build_core::ProcessRunner::default()
        .run(
            &plan,
            home,
            None,
            Some(std::time::Duration::from_secs(timeout_secs)),
            None,
            None,
        )
        .ok()?;
    if result.stop_reason == build_core::ProcessStopReason::Completed
        && result.termination
            == (build_core::ProcessTermination::Exited { code: 0 })
    {
        Some(result.standard_output)
    } else {
        None
    }
}

/// `compare(_:options:.numeric)` — version-directory ordering where digit
/// runs compare numerically ("v9" < "v18").
fn numeric_compare(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut ac, mut bc) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (ac.peek().copied(), bc.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| -> u64 {
                    let mut v = String::new();
                    while let Some(c) = it.peek() {
                        if !c.is_ascii_digit() {
                            break;
                        }
                        v.push(*c);
                        it.next();
                    }
                    v.parse().unwrap_or(0)
                };
                let (an, bn) = (take(&mut ac), take(&mut bc));
                if an != bn {
                    return an.cmp(&bn);
                }
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(&y);
                }
                ac.next();
                bc.next();
            }
        }
    }
}

/// `expandingTildeInPath` — only a leading `~` expands.
fn expand_tilde(value: &str, home: &Path) -> String {
    if value == "~" {
        return home.to_string_lossy().into_owned();
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return home.join(rest).to_string_lossy().into_owned();
    }
    value.to_string()
}

// ─── PiRPC (verbatim wire protocol) ─────────────────────────────────────────

/// Outbound commands — identical `type` field values.
#[derive(Debug, Clone)]
pub enum PiRPCCommand {
    Prompt {
        message: String,
        images: Vec<crate::composer::AgentImage>,
        streaming_behavior: Option<String>,
    },
    /// pi's own `steer`: into the running turn now.
    Steer {
        message: String,
        images: Vec<crate::composer::AgentImage>,
    },
    Abort,
    NewSession,
    GetState,
    GetAvailableModels,
    GetAvailableThinkingLevels,
    GetSessionStats,
    GetCommands,
    SetModel {
        provider: String,
        model_id: String,
    },
    SetThinkingLevel {
        level: String,
    },
    ExtensionUICancelled {
        id: String,
    },
    /// Reply to a CLI `approval_request`. `decision` is `approve`, `deny`,
    /// or `always_allow`; the card's button id, question answers, and
    /// feedback text ride along when the card had them.
    ApprovalResponse {
        id: String,
        answer: ApprovalAnswer,
    },
    /// Bridge backends: pick a permission mode from `get_state.mode.options`.
    SetMode {
        mode_id: String,
    },
    SwitchSession {
        path: String,
    },
    /// Bridge backends with `capabilities.fork`: a new chat holding the first `keep_turns` turns.
    /// `turns` is how many prompts the chat on screen has; the bridge refuses a cut when its count differs.
    ForkSession {
        keep_turns: usize,
        turns: usize,
    },
    /// Bridge backends with `capabilities.rewind`: drop the turns after the first `keep_turns`,
    /// restoring the conversation and/or the files the agent changed; `dry_run` only lists the files.
    Rewind {
        keep_turns: usize,
        turns: usize,
        conversation: bool,
        files: bool,
        dry_run: bool,
    },
    GetMessages,
    /// Bridge backends: mirror the CLI's own sessions before the history list opens.
    RefreshSessions,
    /// pi's own compaction; pi reads `/compact` in a prompt as plain text.
    Compact {
        custom_instructions: Option<String>,
    },
}
impl PiRPCCommand {
    pub fn object(&self) -> Value {
        match self {
            Self::Prompt {
                message,
                images,
                streaming_behavior,
            } => {
                let mut o = json!({"type": "prompt", "message": message});
                if !images.is_empty() {
                    o["images"] = images.iter().map(|i| i.wire()).collect();
                }
                if let Some(b) = streaming_behavior {
                    o["streamingBehavior"] = json!(b);
                }
                o
            }
            Self::Steer { message, images } => {
                let mut o = json!({"type": "steer", "message": message});
                if !images.is_empty() {
                    o["images"] = images.iter().map(|i| i.wire()).collect();
                }
                o
            }
            Self::Abort => json!({"type": "abort"}),
            Self::NewSession => json!({"type": "new_session"}),
            Self::SwitchSession { path } => json!({"type": "switch_session", "sessionPath": path}),
            Self::ForkSession { keep_turns, turns } => json!({"type": "fork_session", "keepTurns": keep_turns, "turns": turns}),
            Self::Rewind { keep_turns, turns, conversation, files, dry_run } => {
                let mut o = json!({"type": "rewind", "keepTurns": keep_turns, "turns": turns, "conversation": conversation, "files": files});
                if *dry_run {
                    o["dryRun"] = json!(true);
                }
                o
            }
            Self::GetMessages => json!({"type": "get_messages"}),
            Self::RefreshSessions => json!({"type": "refresh_sessions"}),
            Self::GetState => json!({"type": "get_state"}),
            Self::GetAvailableModels => json!({"type": "get_available_models"}),
            Self::GetAvailableThinkingLevels => {
                json!({"type": "get_available_thinking_levels"})
            }
            Self::GetSessionStats => json!({"type": "get_session_stats"}),
            Self::GetCommands => json!({"type": "get_commands"}),
            Self::Compact { custom_instructions } => match custom_instructions {
                Some(text) => json!({"type": "compact", "customInstructions": text}),
                None => json!({"type": "compact"}),
            },
            Self::SetModel { provider, model_id } => {
                json!({"type": "set_model", "provider": provider, "modelId": model_id})
            }
            Self::SetThinkingLevel { level } => {
                json!({"type": "set_thinking_level", "level": level})
            }
            Self::ExtensionUICancelled { id } => {
                json!({"type": "extension_ui_response", "id": id, "cancelled": true})
            }
            Self::ApprovalResponse { id, answer } => {
                let mut o = json!({"type": "approval_response", "id": id, "decision": answer.decision});
                if let Some(action) = &answer.action_id {
                    o["actionId"] = json!(action);
                }
                if !answer.answers.is_empty() {
                    o["answers"] = Value::Object(answer.answers.clone());
                }
                if let Some(message) = answer.message.as_ref().filter(|m| !m.trim().is_empty()) {
                    o["message"] = json!(message.trim());
                }
                o
            }
            Self::SetMode { mode_id } => json!({"type": "set_mode", "modeId": mode_id}),
        }
    }
}

/// `get_state.capabilities`: may the composer steer a running turn, and attach images.
/// Defaults to nothing the backend has not promised (before the first `get_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct AgentCapabilities {
    pub steer: bool,
    pub images: bool,
    /// `fork_session` works; otherwise Fork quotes the earlier chat into a new one.
    pub fork: bool,
    /// What `rewind` can restore.
    pub rewind_conversation: bool,
    pub rewind_files: bool,
}

impl AgentCapabilities {
    /// The bridges report `capabilities`; pi does not, but has `steer` and takes
    /// images when the model's `input` lists them.
    pub fn from_state(data: &serde_json::Map<String, Value>) -> Self {
        if let Some(caps) = data.get("capabilities") {
            let flag = |value: Option<&Value>| value.and_then(Value::as_bool).unwrap_or(false);
            let rewind = caps.get("rewind");
            return Self {
                steer: flag(caps.get("steer")),
                images: flag(caps.get("images")),
                fork: flag(caps.get("fork")),
                rewind_conversation: flag(rewind.and_then(|r| r.get("conversation"))),
                rewind_files: flag(rewind.and_then(|r| r.get("files"))),
            };
        }
        let images = match data.get("model").and_then(|m| m.get("input")).and_then(Value::as_array) {
            Some(input) => input.iter().any(|kind| kind.as_str() == Some("image")),
            None => true,
        };
        Self { steer: true, images, ..Default::default() }
    }
}

/// The rewind confirmation the panel shows for one message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct RewindOffer {
    /// Whole turns kept (the `rewind.keepTurns`).
    pub keep_turns: usize,
    /// A rewound prompt goes back into the composer.
    pub draft: Option<String>,
    /// Files a file rewind would restore; None while the dry run is out.
    pub files: Option<Vec<String>>,
    /// Why files cannot be restored (no checkpoint, outside the project, unsupported).
    pub files_note: Option<String>,
    /// The dry run, then the confirmed rewind, in flight.
    pub request_id: Option<String>,
}

impl RewindOffer {
    /// The confirmed rewind is out (the dry run, if any, has answered).
    pub fn is_rewinding(&self) -> bool {
        self.files.is_some() && self.request_id.is_some()
    }
}

/// One CLI approval the transcript is waiting on. pi does not use this.
/// `kind` is command, file, permissions, plan, or question.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentApprovalRequest {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub detail: String,
    /// The typed tool detail (the edit diff, the command line).
    pub tool: Option<ToolDetail>,
    /// Buttons from the bridge; empty means Approve / Deny / Always allow.
    pub actions: Vec<ApprovalAction>,
    pub questions: Vec<ApprovalQuestion>,
    /// Markdown of a plan to review.
    pub plan: Option<String>,
}

/// One button on an approval card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalAction {
    pub id: String,
    pub label: String,
    pub allow: bool,
    /// primary, secondary, danger, or empty.
    pub variant: String,
}

/// One AskUserQuestion item: choose an option (or several), or type "Other".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    /// (label, description)
    pub options: Vec<(String, String)>,
    pub multi_select: bool,
    pub allow_other: bool,
}

/// What the user picked on the card on screen.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ApprovalAnswer {
    /// approve, deny, or always_allow.
    pub decision: String,
    pub action_id: Option<String>,
    /// Question id → label string, or an array of labels for multi-select.
    pub answers: Map<String, Value>,
    pub message: Option<String>,
}

impl ApprovalAnswer {
    pub fn decision(decision: &str) -> Self {
        Self { decision: decision.to_string(), ..Default::default() }
    }

    /// A card button: its id goes along with the matching legacy decision.
    pub fn action(action: &ApprovalAction, message: Option<String>) -> Self {
        let decision = match action.id.as_str() {
            "approve" | "deny" | "always_allow" => action.id.as_str(),
            _ if action.allow => "approve",
            _ => "deny",
        };
        Self { decision: decision.into(), action_id: Some(action.id.clone()), message, ..Default::default() }
    }
}

impl AgentApprovalRequest {
    pub fn decode(object: &Map<String, Value>) -> Self {
        let text = |value: Option<&Value>| value.and_then(|v| v.as_str()).unwrap_or_default().trim().to_string();
        let array = |key: &str| object.get(key).and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let id = text(object.get("id"));
        let actions = array("actions")
            .iter()
            .filter_map(|row| {
                let id = text(row.get("id"));
                let behavior = text(row.get("behavior"));
                if id.is_empty() || !matches!(behavior.as_str(), "allow" | "deny") {
                    return None;
                }
                let label = text(row.get("label"));
                Some(ApprovalAction {
                    label: if label.is_empty() { id.clone() } else { label },
                    id,
                    allow: behavior == "allow",
                    variant: text(row.get("variant")),
                })
            })
            .collect();
        let questions = array("questions")
            .iter()
            .filter_map(|row| {
                let question = text(row.get("question"));
                let id = text(row.get("id"));
                if question.is_empty() || id.is_empty() {
                    return None;
                }
                let options = row
                    .get("options")
                    .and_then(|v| v.as_array())
                    .map(|options| {
                        options
                            .iter()
                            .map(|o| (text(o.get("label")), text(o.get("description"))))
                            .filter(|(label, _)| !label.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                Some(ApprovalQuestion {
                    id,
                    header: text(row.get("header")),
                    question,
                    options,
                    multi_select: row.get("multiSelect").and_then(|v| v.as_bool()).unwrap_or(false),
                    allow_other: row.get("allowOther").and_then(|v| v.as_bool()).unwrap_or(false),
                })
            })
            .collect();
        let title = text(object.get("title"));
        let detail = object.get("toolDetail").and_then(|v| v.as_object());
        let mut tool = detail.and_then(|d| ToolDetail::decode(&id, d));
        if let Some(tool) = &mut tool {
            // Not cut as on a tool card: the user approves all of it (R11M-04).
            tool.command = detail.and_then(|d| d.get("command")).and_then(|c| c.as_str()).filter(|c| !c.is_empty()).map(String::from);
        }
        Self {
            tool,
            id,
            kind: Some(text(object.get("kind"))).filter(|k| !k.is_empty()).unwrap_or_else(|| "command".into()),
            title: if title.is_empty() { "Approval".into() } else { title },
            detail: text(object.get("detail")),
            actions,
            questions,
            plan: object.get("plan").and_then(|v| v.as_str()).filter(|p| !p.trim().is_empty()).map(|p| bounded(p, 32_000)),
        }
    }
}

/// One row of the agent's todo list (`todo_update.items`, `get_messages.todos`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoItem {
    pub id: Option<String>,
    pub text: String,
    pub status: TodoStatus,
    pub active_form: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

/// One transcript line for a change between two todo snapshots (Paseo's task activity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TodoActivity {
    Created(usize),
    Added(String),
    Started(String),
    Completed(String),
}

impl TodoActivity {
    /// The `assistant.todo.<kind>` string key and its argument.
    pub fn key_and_arg(&self) -> (&'static str, String) {
        match self {
            Self::Created(count) => ("assistant.todo.created", count.to_string()),
            Self::Added(text) => ("assistant.todo.added", text.clone()),
            Self::Started(text) => ("assistant.todo.started", text.clone()),
            Self::Completed(text) => ("assistant.todo.completed", text.clone()),
        }
    }
}

impl TodoItem {
    /// The bridge's list; rows without text are dropped.
    pub fn decode_list(value: Option<&Value>) -> Vec<Self> {
        let Some(rows) = value.and_then(|v| v.as_array()) else { return Vec::new() };
        let text = |row: &Value, key: &str| {
            row.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|t| !t.is_empty()).map(str::to_string)
        };
        rows.iter()
            .filter_map(|row| {
                Some(Self {
                    id: text(row, "id"),
                    text: text(row, "text")?,
                    status: match row.get("status").and_then(|v| v.as_str()) {
                        Some("completed") => TodoStatus::Completed,
                        Some("in_progress") => TodoStatus::InProgress,
                        _ => TodoStatus::Pending,
                    },
                    active_form: text(row, "activeForm"),
                })
            })
            .collect()
    }
}

/// What changed from `previous` to `current`: a new list, new rows, and rows that
/// started or finished. Rows match by id, else by text (the first unmatched row
/// with it), so a dropped or moved row does not shift the rest. A list that shares
/// no row with the previous one is a new list.
pub fn todo_activities(previous: &[TodoItem], current: &[TodoItem]) -> Vec<TodoActivity> {
    if current.is_empty() {
        return Vec::new();
    }
    let mut unmatched: Vec<&TodoItem> = previous.iter().collect();
    let activities: Vec<TodoActivity> = current
        .iter()
        .filter_map(|item| {
            let found = unmatched.iter().position(|was| match (&was.id, &item.id) {
                (Some(a), Some(b)) => a == b,
                (None, None) => was.text == item.text,
                _ => false,
            });
            let was = found.map(|at| unmatched.remove(at).status);
            match (was, item.status) {
                (None, _) => Some(TodoActivity::Added(item.text.clone())),
                (Some(was), now) if was == now => None,
                (Some(_), TodoStatus::Completed) => Some(TodoActivity::Completed(item.text.clone())),
                (Some(_), TodoStatus::InProgress) => Some(TodoActivity::Started(item.text.clone())),
                (Some(_), TodoStatus::Pending) => None,
            }
        })
        .collect();
    if unmatched.len() == previous.len() {
        return vec![TodoActivity::Created(current.len())];
    }
    activities
}

/// (done, total) for the checklist header and its accessible label.
pub fn todo_progress(items: &[TodoItem]) -> (usize, usize) {
    (items.iter().filter(|item| item.status == TodoStatus::Completed).count(), items.len())
}

/// What the agent is doing now: the first in-progress row's active form, or its text.
pub fn todo_current(items: &[TodoItem]) -> Option<&str> {
    let item = items.iter().find(|item| item.status == TodoStatus::InProgress)?;
    Some(item.active_form.as_deref().unwrap_or(&item.text))
}

/// The bridge's permission mode (`get_state.mode`, `mode_changed.mode`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AgentMode {
    pub id: String,
    /// (id, label) in the bridge's order.
    pub options: Vec<(String, String)>,
}

impl AgentMode {
    pub fn decode(value: Option<&Value>) -> Option<Self> {
        let object = value?.as_object()?;
        let id = object.get("id")?.as_str()?.to_string();
        let options: Vec<(String, String)> = object
            .get("options")?
            .as_array()?
            .iter()
            .filter_map(|o| {
                let id = o.get("id")?.as_str()?.to_string();
                let label = o.get("label").and_then(|v| v.as_str()).unwrap_or(&id).to_string();
                Some((id, label))
            })
            .collect();
        (!options.is_empty()).then_some(Self { id, options })
    }

    /// Localization key for a mode (Claude's or agy's spelling), if known.
    /// `default` labeled `"Ask before edits"` (Claude Code, and Antigravity CLI
    /// with isolated `request-review` settings) asks before edits; an unisolated
    /// CLI default reads `"Default"` so the picker stays tinted.
    pub fn label_key(id: &str, label: &str) -> Option<&'static str> {
        match id {
            "default" if label == "Ask before edits" => Some("assistant.mode.default"),
            "default" => Some("assistant.mode.cli_default"),
            "acceptEdits" | "accept-edits" => Some("assistant.mode.accept_edits"),
            "plan" => Some("assistant.mode.plan"),
            _ => None,
        }
    }

    /// Edits apply without asking (`accept-edits`, or an unisolated CLI default):
    /// the picker is tinted so it stays visible.
    pub fn auto_applies_edits(&self) -> bool {
        let label = self.options.iter().find(|(id, _)| *id == self.id).map_or("", |(_, label)| label.as_str());
        matches!(
            Self::label_key(&self.id, label),
            Some("assistant.mode.accept_edits" | "assistant.mode.cli_default")
        )
    }
}

/// A decoded stdout line.
#[derive(Debug, Clone)]
pub struct PiRPCEvent {
    pub event_type: String,
    pub object: Map<String, Value>,
}
impl PiRPCEvent {
    pub fn new(object: Map<String, Value>) -> Option<Self> {
        let t = object.get("type")?.as_str()?.to_string();
        Some(Self {
            event_type: t,
            object,
        })
    }
    pub fn string(&self, key: &str) -> Option<String> {
        self.object.get(key)?.as_str().map(String::from)
    }
    pub fn bool(&self, key: &str) -> bool {
        self.object.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
    }
    pub fn int(&self, key: &str) -> Option<i64> {
        self.object.get(key)?.as_i64()
    }
    pub fn nested(&self, key: &str) -> Option<&Map<String, Value>> {
        self.object.get(key)?.as_object()
    }
    pub fn array(&self, key: &str) -> Option<&Vec<Value>> {
        self.object.get(key)?.as_array()
    }
    pub fn is_response(&self) -> bool {
        self.event_type == "response"
    }
    pub fn response_succeeded(&self) -> bool {
        self.bool("success")
    }
    pub fn response_error(&self) -> Option<String> {
        self.string("error")
    }
    pub fn response_command(&self) -> Option<String> {
        self.string("command")
    }
    pub fn response_data(&self) -> Option<&Map<String, Value>> {
        self.nested("data")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PiModelDescriptor {
    pub id: String,
    pub provider: String,
    pub name: String,
    /// `contextWindow` from the model JSON — optional upstream.
    pub context_window: Option<u64>,
}
impl PiModelDescriptor {
    pub fn from_value(v: &Value) -> Option<Self> {
        let d = v.as_object()?;
        Some(Self {
            id: d.get("id")?.as_str()?.to_string(),
            provider: d.get("provider")?.as_str()?.to_string(),
            name: d
                .get("name")
                .and_then(|n| n.as_str())
                .map(String::from)
                .unwrap_or_else(|| d.get("id").unwrap().as_str().unwrap().to_string()),
            context_window: d.get("contextWindow").and_then(|v| v.as_u64()),
        })
    }
    pub fn picker_title(&self) -> String {
        if self.name == self.id {
            self.id.clone()
        } else {
            format!("{} ({})", self.name, self.id)
        }
    }
}

/// `get_session_stats` response payload — token totals, cost, and the
/// context-window occupancy pi reports for the current session.
#[derive(Debug, Clone, Default)]
pub struct PiSessionStats {
    pub total_tokens: u64,
    pub cost: f64,
    pub context_tokens: Option<u64>,
    pub context_window: Option<u64>,
    pub context_percent: Option<f64>,
}
impl PiSessionStats {
    pub fn from_value(d: &Map<String, Value>) -> Self {
        let tokens = d.get("tokens").and_then(|t| t.as_object());
        let usage = d.get("contextUsage").and_then(|u| u.as_object());
        Self {
            total_tokens: tokens
                .and_then(|t| t.get("total"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            cost: d.get("cost").and_then(|v| v.as_f64()).unwrap_or(0.0),
            context_tokens: usage
                .and_then(|u| u.get("tokens"))
                .and_then(|v| v.as_u64()),
            context_window: usage
                .and_then(|u| u.get("contextWindow"))
                .and_then(|v| v.as_u64()),
            context_percent: usage
                .and_then(|u| u.get("percent"))
                .and_then(|v| v.as_f64()),
        }
    }
}

/// One entry of the `get_commands` response — a slash command the composer
/// can complete (`source`: "extension" | "prompt" | "skill").
#[derive(Debug, Clone)]
pub struct PiSlashCommand {
    pub name: String,
    pub description: Option<String>,
    /// Claude Code's `argumentHint` ("<optional instructions>").
    pub argument_hint: Option<String>,
    pub source: String,
}
impl PiSlashCommand {
    pub fn from_value(v: &Value) -> Option<Self> {
        let d = v.as_object()?;
        Some(Self {
            name: d.get("name")?.as_str()?.to_string(),
            description: d
                .get("description")
                .and_then(|x| x.as_str())
                .map(String::from),
            argument_hint: d
                .get("argumentHint")
                .and_then(|x| x.as_str())
                .map(String::from),
            source: d
                .get("source")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        })
    }
}

// ─── PiAgentProcess (verbatim I/O model) ────────────────────────────────────

/// One running `pi --mode rpc` subprocess. Commands encode as JSONL on
/// stdin; stdout lines decode into events on the returned receiver. The
/// stream ends when the process exits.
pub struct PiAgentProcess {
    child: Arc<Mutex<Child>>,
    /// Commands queue to a writer thread: a child that stops reading stdin
    /// must not block the UI thread that sends.
    stdin: std::sync::mpsc::Sender<Vec<u8>>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    /// Shared receivers — the UI drains them via `try_recv`.
    pub events: Arc<Mutex<Receiver<PiRPCEvent>>>,
    /// Fires once when the process exits (sent from the reader thread).
    pub exited: Arc<Mutex<Receiver<()>>>,
    /// The agent is being ended: what is left of its process group/tree goes with it.
    stopping: Arc<std::sync::atomic::AtomicBool>,
    _stdout_thread: std::thread::JoinHandle<()>,
    _stderr_thread: std::thread::JoinHandle<()>,
    _exit_thread: std::thread::JoinHandle<()>,
}
impl PiAgentProcess {
    pub fn start(
        executable: &Path,
        working_directory: &Path,
        arguments: &[String],
        environment: &HashMap<String, String>,
    ) -> std::io::Result<Self> {
        let mut command = Command::new(executable);
        command
            .args(arguments)
            .current_dir(working_directory)
            .env_clear()
            .envs(environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Own the tool subprocesses too, so a forced SSH Save can stop all
        // writers before taking its final snapshot.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        // Ask the Linux kernel to SIGTERM the agent if the parent dies unexpectedly.
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            let parent_pid = unsafe { libc::getpid() };
            unsafe {
                command.pre_exec(move || {
                    if libc::prctl(
                        libc::PR_SET_PDEATHSIG,
                        libc::SIGTERM as libc::c_ulong,
                        0 as libc::c_ulong,
                        0 as libc::c_ulong,
                        0 as libc::c_ulong,
                    ) != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::getppid() != parent_pid {
                        libc::raise(libc::SIGTERM);
                    }
                    Ok(())
                });
            }
        }
        // The agent is a background RPC peer — no console window.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = command.spawn()?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");

        let (event_tx, event_rx) = channel::<PiRPCEvent>();
        let (exit_tx, exit_rx) = channel::<()>();
        let stderr_tail = Arc::new(Mutex::new(Vec::<u8>::new()));
        let stdout_done = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let stdout_done_writer = stdout_done.clone();

        let stdout_thread = std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Some(item) = next_agent_stdout_line(&mut reader, AGENT_STDOUT_LINE_CAP) {
                match item {
                    AgentStdoutLine::Line(line) => {
                        match parse_json_repairing_surrogates::<Value>(&line) {
                            Ok(value) => {
                                if let Some(object) = value.as_object() {
                                    if let Some(event) = PiRPCEvent::new(object.clone()) {
                                        if event_tx.send(event).is_err() {
                                            break;
                                        }
                                        crate::app_ui::wake_agent();
                                    }
                                }
                            }
                            Err(_) if line.iter().copied().find(|b| !b.is_ascii_whitespace()) == Some(b'{') => {
                                let mut object = Map::new();
                                object.insert("type".into(), Value::String("decode_error".into()));
                                if let Some(event) = PiRPCEvent::new(object) {
                                    if event_tx.send(event).is_err() {
                                        break;
                                    }
                                    crate::app_ui::wake_agent();
                                }
                            }
                            Err(_) => {}
                        }
                    }
                    AgentStdoutLine::TooLong => {
                        let mut object = Map::new();
                        object.insert("type".into(), Value::String("line_too_long".into()));
                        object.insert("limitBytes".into(), Value::from(AGENT_STDOUT_LINE_CAP as u64));
                        if let Some(event) = PiRPCEvent::new(object) {
                            if event_tx.send(event).is_err() {
                                break;
                            }
                            crate::app_ui::wake_agent();
                        }
                    }
                }
            }
            drop(event_tx);
            let (done, notify) = &*stdout_done_writer;
            *done.lock().unwrap() = true;
            notify.notify_all();
            crate::app_ui::wake_agent();
        });

        let tail = stderr_tail.clone();
        let stderr_done = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let stderr_done_writer = stderr_done.clone();
        let stderr_thread = std::thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut chunk = [0u8; 4096];
            while let Ok(n) = reader.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                let mut guard = tail.lock().unwrap();
                guard.extend_from_slice(&chunk[..n]);
                if guard.len() > 65_536 {
                    let drop = guard.len() - 65_536;
                    guard.drain(..drop);
                }
            }
            let (done, notify) = &*stderr_done_writer;
            *done.lock().unwrap() = true;
            notify.notify_all();
        });

        let child_arc = Arc::new(Mutex::new(child));
        let (stdin_tx, stdin_rx) = channel::<Vec<u8>>();
        let writer_child = child_arc.clone();
        std::thread::spawn(move || {
            for data in stdin_rx {
                if stdin.write_all(&data).and_then(|_| stdin.flush()).is_err() {
                    // A child that closed stdin cannot take commands: end it so the exit path settles them.
                    let _ = writer_child.lock().unwrap().kill();
                    break;
                }
            }
        });
        let exit_child = child_arc.clone();
        let stopping = Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(unix)]
        let exit_stopping = stopping.clone();
        let exit_thread = std::thread::spawn(move || {
            // Wait in the OS without holding the Child mutex used by send/kill.
            // WNOWAIT leaves reaping to Child, which retains the exit status.
            #[cfg(unix)]
            {
                let pid = exit_child.lock().unwrap().id();
                let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                loop {
                    let result = unsafe { libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT) };
                    if result == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted { break; }
                }
                if exit_stopping.load(std::sync::atomic::Ordering::SeqCst) {
                    signal_group(&exit_child, libc::SIGKILL);
                }
            }
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawHandle;
                #[link(name = "kernel32")]
                extern "system" { fn WaitForSingleObject(handle: *mut std::ffi::c_void, milliseconds: u32) -> u32; }
                let handle = exit_child.lock().unwrap().as_raw_handle();
                unsafe { WaitForSingleObject(handle, u32::MAX); }
            }
            let _ = exit_child.lock().unwrap().try_wait();
            // Let stdout_thread and stderr_thread drain buffered output before signaling exit
            // (bounded so a lingering descendant holding a pipe cannot stall shutdown).
            let (done, notify) = &*stdout_done;
            let guard = done.lock().unwrap();
            let _ = notify.wait_timeout_while(guard, std::time::Duration::from_millis(500), |d| !*d);
            let (done, notify) = &*stderr_done;
            let guard = done.lock().unwrap();
            let _ = notify.wait_timeout_while(guard, std::time::Duration::from_millis(200), |d| !*d);
            let _ = exit_tx.send(());
            crate::app_ui::wake_agent();
        });

        Ok(Self {
            child: child_arc,
            stdin: stdin_tx,
            stderr_tail,
            events: Arc::new(Mutex::new(event_rx)),
            exited: Arc::new(Mutex::new(exit_rx)),
            stopping,
            _stdout_thread: stdout_thread,
            _stderr_thread: stderr_thread,
            _exit_thread: exit_thread,
        })
    }

    /// `send(_:id:)` — the optional id is echoed back on pi's response so the
    /// coordinator can drop replies to superseded model-settings requests.
    pub fn send(&self, command: &PiRPCCommand, id: Option<&str>) -> Result<(), String> {
        if !self.is_running() {
            return Err("The pi agent process is not running.".into());
        }
        let mut object = command.object();
        if let Some(id) = id {
            object["id"] = json!(id);
        }
        let mut data = serde_json::to_vec(&object).map_err(|e| e.to_string())?;
        data.push(b'\n');
        self.stdin
            .send(data)
            .map_err(|_| "The pi agent process is not running.".into())
    }

    pub fn is_running(&self) -> bool {
        self.child
            .lock()
            .unwrap()
            .try_wait()
            .map(|s| s.is_none())
            .unwrap_or(false)
    }

    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr_tail.lock().unwrap()).into_owned()
    }

    /// Ends the agent without waiting for it. pi and the bridge stop the commands they run in
    /// sessions of their own on SIGTERM; what then still runs of their process group, or all of it
    /// after `AGENT_STOP_GRACE`, gets SIGKILL.
    #[cfg(unix)]
    pub fn terminate(&self) {
        if self.stopping.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        signal_group(&self.child, libc::SIGTERM);
        let child = self.child.clone();
        std::thread::spawn(move || {
            std::thread::sleep(AGENT_STOP_GRACE);
            signal_group(&child, libc::SIGKILL);
        });
    }

    /// `terminate`, back once the agent and its process group/tree are gone, within `AGENT_STOP_GRACE`.
    pub fn terminate_and_wait(&self) {
        #[cfg(unix)]
        {
            self.terminate();
            let deadline = std::time::Instant::now() + AGENT_STOP_GRACE;
            while leader_exited(&self.child.lock().unwrap()) == Some(false) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            signal_group(&self.child, libc::SIGKILL);
            let _ = self.child.lock().unwrap().wait();
        }
        #[cfg(windows)]
        {
            if !self.stopping.swap(true, std::sync::atomic::Ordering::SeqCst) {
                kill_windows_process_tree(&self.child, true);
            } else {
                wait_windows_child_bounded(&self.child);
            }
        }
    }

    /// Ends the agent tree asynchronously off the GTK UI thread using an
    /// explicit `System32\taskkill.exe` path (never bare `"taskkill"`).
    #[cfg(windows)]
    pub fn terminate(&self) {
        if self.stopping.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let child = self.child.clone();
        std::thread::spawn(move || {
            kill_windows_process_tree(&child, false);
        });
    }
}

impl Drop for PiAgentProcess {
    fn drop(&mut self) {
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        #[cfg(unix)]
        {
            if self.is_running() {
                self.terminate();
            } else {
                self.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
                signal_group(&self.child, libc::SIGTERM);
            }
        }
        #[cfg(windows)]
        {
            if self.is_running() {
                self.terminate_and_wait();
            }
        }
    }
}

const AGENT_STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(windows)]
fn wait_windows_child_bounded(child: &Mutex<Child>) {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    extern "system" {
        fn WaitForSingleObject(handle: *mut std::ffi::c_void, milliseconds: u32) -> u32;
    }
    let handle = {
        let mut guard = child.lock().unwrap();
        if guard.try_wait().ok().flatten().is_some() {
            return;
        }
        guard.as_raw_handle()
    };
    unsafe {
        WaitForSingleObject(handle, AGENT_STOP_GRACE.as_millis() as u32);
    }
    let _ = child.lock().unwrap().try_wait();
}

#[cfg(windows)]
fn kill_windows_process_tree(child: &Mutex<Child>, wait_bounded: bool) {
    use std::os::windows::process::CommandExt;
    let pid = {
        let mut guard = child.lock().unwrap();
        if guard.try_wait().ok().flatten().is_some() {
            return;
        }
        guard.id()
    };
    let taskkill = resolve_windows_system_exe(std::env::var("SystemRoot").ok().as_deref(), "taskkill.exe");
    let _ = Command::new(&taskkill)
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .status();
    {
        let mut guard = child.lock().unwrap();
        let _ = guard.kill();
        let _ = guard.try_wait();
    }
    if wait_bounded {
        wait_windows_child_bounded(child);
    }
}

/// Signals the agent's process group until its leader is reaped, which happens only through
/// `child`: until then no other group can have its id.
#[cfg(unix)]
fn signal_group(child: &Mutex<Child>, signal: libc::c_int) {
    let guard = child.lock().unwrap();
    if leader_exited(&guard).is_some() {
        unsafe { libc::kill(-(guard.id() as libc::pid_t), signal); }
    }
}

/// Whether the agent has exited; `None` once it is reaped.
#[cfg(unix)]
fn leader_exited(child: &Child) -> Option<bool> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    let known = unsafe { libc::waitid(libc::P_PID, child.id(), &mut info, options) } == 0;
    known.then(|| unsafe { info.si_pid() } != 0)
}

#[cfg(all(test, unix))]
mod process_group_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn terminating_agent_stops_descendant_file_writes() {
        let directory = std::env::temp_dir().join(format!(
            "pitex-agent-group-{}-{}", std::process::id(), uuid_v4()
        ));
        std::fs::create_dir(&directory).unwrap();
        let ready = directory.join("ready");
        let late_write = directory.join("late-write");
        let process = PiAgentProcess::start(
            Path::new("/bin/sh"),
            &directory,
            &[
                "-c".into(),
                "(sleep 0.3; printf 'late write' > \"$1\") & printf 'ready' > \"$2\"; wait".into(),
                "pitex-test".into(),
                late_write.to_string_lossy().into_owned(),
                ready.to_string_lossy().into_owned(),
            ],
            &utf8_env_vars(),
        ).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !ready.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        process.terminate();
        assert!(ready.exists(), "the agent started its background writer");
        process.exited.lock().unwrap().recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(!process.is_running());
        std::thread::sleep(Duration::from_millis(400));
        assert!(!late_write.exists(), "a tool descendant must not write after forced Save");
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn wait_for(path: &Path) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !path.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(path.exists(), "{} never appeared", path.display());
    }

    #[test]
    fn ending_the_agent_lets_it_stop_a_command_it_runs_in_a_session_of_its_own() {
        let directory = std::env::temp_dir().join(format!("pitex-agent-session-{}", uuid_v4()));
        std::fs::create_dir(&directory).unwrap();
        let (started, armed, late) = (directory.join("started"), directory.join("armed"), directory.join("late"));
        // Like pi's shell tool: the command runs in a session of its own, which pi ends on SIGTERM.
        let script = "trap 'kill -TERM -$tool; exit 0' TERM\n\
                      setsid sh -c 'printf started > \"$2\"; sleep 0.5; printf late > \"$1\"' tool \"$1\" \"$2\" & tool=$!\n\
                      while [ ! -e \"$2\" ]; do sleep 0.01; done; printf armed > \"$3\"\n\
                      wait";
        let process = PiAgentProcess::start(
            Path::new("/bin/sh"),
            &directory,
            &["-c".into(), script.into(), "agent".into(), late.display().to_string(), started.display().to_string(), armed.display().to_string()],
            &utf8_env_vars(),
        ).unwrap();
        wait_for(&armed);
        process.terminate();
        process.exited.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
        std::thread::sleep(Duration::from_millis(1000));
        assert!(!late.exists(), "the command the agent started went on writing after the agent ended");
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// An agent that writes once more on SIGTERM, with a command in its group that ignores it.
    fn agent_with_a_last_write(directory: &Path) -> (PiAgentProcess, PathBuf, PathBuf) {
        std::fs::create_dir(directory).unwrap();
        let [late, log, ready] = ["late", "log", "ready"].map(|name| directory.join(name));
        let script = "trap 'sleep 0.2; printf late > \"$1\"; exit 0' TERM\n\
                      (trap '' TERM; while :; do printf x >> \"$2\"; sleep 0.02; done) &\n\
                      while [ ! -e \"$2\" ]; do sleep 0.01; done; printf ready > \"$3\"\n\
                      while :; do sleep 0.02; done";
        let mut arguments = vec!["-c".to_string(), script.into(), "agent".into()];
        arguments.extend([&late, &log, &ready].map(|path| path.display().to_string()));
        let process = PiAgentProcess::start(Path::new("/bin/sh"), directory, &arguments, &utf8_env_vars()).unwrap();
        wait_for(&ready);
        (process, late, log)
    }

    fn written(path: &Path) -> u64 {
        std::fs::metadata(path).map_or(0, |meta| meta.len())
    }

    #[test]
    fn an_agent_that_was_waited_for_writes_nothing_more() {
        let directory = std::env::temp_dir().join(format!("pitex-agent-wait-{}", uuid_v4()));
        let (process, late, log) = agent_with_a_last_write(&directory);
        process.terminate_and_wait();
        assert!(!process.is_running());
        let at_return = (written(&late), written(&log));
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!((written(&late), written(&log)), at_return, "the agent wrote after the wait");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_command_that_ignores_sigterm_goes_with_the_agent() {
        let directory = std::env::temp_dir().join(format!("pitex-agent-group-{}", uuid_v4()));
        let (process, _, log) = agent_with_a_last_write(&directory);
        process.terminate();
        process.exited.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
        let at_exit = written(&log);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(written(&log), at_exit, "the command runs on without the agent");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn an_agent_that_ignores_sigterm_is_killed_without_holding_up_the_caller() {
        let directory = std::env::temp_dir().join(format!("pitex-agent-stubborn-{}", uuid_v4()));
        std::fs::create_dir(&directory).unwrap();
        let ready = directory.join("ready");
        let process = PiAgentProcess::start(
            Path::new("/bin/sh"),
            &directory,
            &["-c".into(), "trap '' TERM; printf ready > \"$1\"; while :; do sleep 0.05; done".into(), "agent".into(), ready.display().to_string()],
            &utf8_env_vars(),
        ).unwrap();
        wait_for(&ready);
        let started = std::time::Instant::now();
        process.terminate();
        assert!(started.elapsed() < Duration::from_millis(500), "terminate waited {:?} on the UI thread", started.elapsed());
        process.exited.lock().unwrap().recv_timeout(Duration::from_secs(10)).expect("the agent was never killed");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_prompt_larger_than_the_pipe_does_not_block_while_the_agent_stops_reading() {
        let process = Arc::new(PiAgentProcess::start(
            Path::new("/bin/sh"),
            &std::env::temp_dir(),
            &["-c".into(), "sleep 30".into()],
            &utf8_env_vars(),
        ).unwrap());
        let command = PiRPCCommand::Prompt {
            message: "x".repeat(4 * 1024 * 1024),
            images: Vec::new(),
            streaming_behavior: None,
        };
        let (done_tx, done_rx) = channel();
        let sender = process.clone();
        std::thread::spawn(move || { let _ = done_tx.send(sender.send(&command, None)); });
        let returned = done_rx.recv_timeout(Duration::from_secs(5));
        process.terminate();
        assert_eq!(returned, Ok(Ok(())), "send must return while the agent withholds stdin reads");
        process.exited.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
    }
}

// ─── AgentCoordinator (verbatim state machine) ──────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum Connection {
    Idle,
    Connecting,
    PiMissing,
    Ready,
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TranscriptRole {
    User,
    Assistant,
    Thinking,
    Tool,
    Notice,
    /// A todo-list change. `title` holds the `assistant.todo.*` key and `text` its argument,
    /// so the row is localized when drawn.
    Activity,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TranscriptStatus {
    Streaming,
    Running,
    Done,
    Failed,
    /// A tool call cut off by stop/interrupt (`status: "canceled"`).
    Canceled,
}
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AgentTranscriptEntry {
    pub role: TranscriptRole,
    pub title: String,
    pub text: String,
    pub detail: String,
    pub status: TranscriptStatus,
    /// Tool-call detail; `kind: "other"` with only the call id for pi's own
    /// provider. `None` on non-tool rows and history-rebuilt tool rows.
    pub tool: Option<ToolDetail>,
    /// Images the user sent with this message (thumbnails in the transcript).
    pub images: Vec<crate::composer::AgentImage>,
    pub meta: EntryMeta,
}

/// Row state beyond role and status: how long a thinking block took, or a failed turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum EntryMeta {
    #[default]
    None,
    /// Seconds from the first reasoning delta to the next non-reasoning event.
    Thought { seconds: Option<u64> },
    /// On a prompt: how long its turn ran (the folded turn's "Worked for").
    Worked { seconds: u64 },
    /// `text` is the raw error. `backend` is the provider id for the wording;
    /// `retry` is true on the newest failure while its message can be resent.
    TurnError { code: crate::turn_state::ErrorCode, backend: String, can_compact: bool, retry: bool },
}

/// Cap for the diff text a tool card keeps (the bridge caps at the same size).
pub const TOOL_DIFF_CAP: usize = 12_000;

/// The optional `detail` object on `tool_execution_*` events. `oldText` and
/// `newText` are not kept: the diff carries the change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ToolDetail {
    pub call_id: String,
    /// shell, read, edit, write, search, fetch, sub_agent, think or other.
    pub kind: String,
    pub path: Option<String>,
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub exit_code: Option<i64>,
    pub diff: Option<String>,
    pub query: Option<String>,
    pub url: Option<String>,
    pub num_matches: Option<i64>,
    pub label: Option<String>,
    pub start_line: Option<i64>,
    pub end_line: Option<i64>,
    /// The Task/Agent call this one ran inside (`parentToolCallId`).
    pub parent_call_id: Option<String>,
    /// sub_agent: the agent type and how many calls it started.
    pub sub_agent_type: Option<String>,
    pub tool_uses: Option<i64>,
}

impl ToolDetail {
    pub fn decode(call_id: &str, object: &Map<String, Value>) -> Option<Self> {
        let text = |key: &str| {
            object
                .get(key)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from)
        };
        let int = |key: &str| object.get(key).and_then(|v| v.as_i64());
        Some(Self {
            call_id: call_id.to_string(),
            kind: text("kind")?,
            path: text("path"),
            command: text("command").map(|c| bounded(&c, 2_000)),
            cwd: text("cwd"),
            exit_code: int("exitCode"),
            diff: text("diff").map(|d| bounded_diff(&d)),
            query: text("query"),
            url: text("url"),
            num_matches: int("numMatches"),
            label: text("label"),
            start_line: int("startLine"),
            end_line: int("endLine"),
            parent_call_id: None,
            sub_agent_type: text("subAgentType"),
            tool_uses: int("toolUses"),
        })
    }

    /// Paseo's merge rule: a later event fills in fields; an untyped
    /// (`other`) detail never replaces a typed one.
    pub fn merge(&mut self, incoming: ToolDetail) {
        if incoming.kind == "other" && self.kind != "other" {
            return;
        }
        self.kind = incoming.kind;
        macro_rules! take {
            ($($field:ident),*) => { $(if incoming.$field.is_some() { self.$field = incoming.$field; })* };
        }
        take!(path, command, cwd, exit_code, diff, query, url, num_matches, label, start_line, end_line);
        take!(parent_call_id, sub_agent_type, tool_uses);
    }

    /// No typed fields for the card body (pi's provider, MCP tools, sub-agents).
    pub fn is_untyped(&self) -> bool {
        matches!(self.kind.as_str(), "other" | "sub_agent")
    }

    /// Added and removed line counts of the diff.
    pub fn diff_counts(&self) -> (usize, usize) {
        let Some(diff) = &self.diff else { return (0, 0) };
        let mut counts = (0, 0);
        let mut in_hunk = false;
        let mut remaining: Option<(usize, usize)> = None;
        let mut lines = diff.lines().peekable();
        while let Some(line) = lines.next() {
            if line.starts_with("@@") {
                in_hunk = true;
                remaining = parse_hunk_counts(line);
                continue;
            }
            if !in_hunk {
                continue;
            }
            let hunk_done = remaining == Some((0, 0));
            let is_file_header = line.starts_with("diff --git ")
                || ((line.starts_with("--- a/") || line.starts_with("--- /dev/null"))
                    && lines
                        .peek()
                        .is_some_and(|n| n.starts_with("+++ b/") || n.starts_with("+++ /dev/null")))
                || ((hunk_done || remaining.is_none())
                    && line.starts_with("--- ")
                    && lines.peek().is_some_and(|n| n.starts_with("+++ ")));
            if is_file_header {
                in_hunk = false;
                remaining = None;
                continue;
            }
            if line.starts_with('+') {
                counts.0 += 1;
                if let Some((_, new_rem)) = &mut remaining {
                    *new_rem = new_rem.saturating_sub(1);
                }
            } else if line.starts_with('-') {
                counts.1 += 1;
                if let Some((old_rem, _)) = &mut remaining {
                    *old_rem = old_rem.saturating_sub(1);
                }
            } else if !line.starts_with('\\') {
                if let Some((old_rem, new_rem)) = &mut remaining {
                    *old_rem = old_rem.saturating_sub(1);
                    *new_rem = new_rem.saturating_sub(1);
                }
            }
        }
        counts
    }

    /// The file path relative to `root` when inside it, else as given.
    pub fn display_path(&self, root: Option<&Path>) -> String {
        let Some(path) = &self.path else { return String::new() };
        root.and_then(|root| Path::new(path).strip_prefix(root).ok())
            .filter(|rel| !rel.as_os_str().is_empty())
            .map(|rel| rel.display().to_string())
            .unwrap_or_else(|| path.clone())
    }

    /// The absolute file this card can open in the editor: inside `root` only.
    pub fn openable_path(&self, root: Option<&Path>) -> Option<PathBuf> {
        if !matches!(self.kind.as_str(), "edit" | "write" | "read") {
            return None;
        }
        let root = root?;
        let path = Path::new(self.path.as_ref()?);
        let path = if path.is_absolute() { path.to_path_buf() } else { root.join(path) };
        let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        canonical(&path).starts_with(canonical(root)).then_some(path)
    }

    /// The folder a command runs in, when it is not `root`, the folder the agent runs in.
    pub fn other_folder(&self, root: Option<&Path>) -> Option<&str> {
        let cwd = self.cwd.as_deref()?;
        let Some(root) = root else { return Some(cwd) };
        use crate::model::standardize;
        (standardize(root.join(cwd)) != standardize(root.to_path_buf())).then_some(cwd)
    }

    /// One-line card title, e.g. `Ran latexmk -pdf main.tex`,
    /// `Read main.tex (lines 10-40)`, `Searched "\cite" · 12 matches`.
    pub fn title(&self, fallback: &str, root: Option<&Path>, lang: &str) -> String {
        use crate::l10n::{tr, tr1};
        let path = self.display_path(root);
        let first_line = |s: &str| s.lines().next().unwrap_or_default().to_string();
        match self.kind.as_str() {
            "shell" => tr1(lang, "assistant.tool.ran", &first_line(self.command.as_deref().unwrap_or(fallback))),
            "edit" if !path.is_empty() => tr1(lang, "assistant.tool.edited", &path),
            "write" if !path.is_empty() => tr1(lang, "assistant.tool.wrote", &path),
            "read" if !path.is_empty() => {
                let target = match (self.start_line, self.end_line) {
                    (Some(start), Some(end)) => {
                        format!("{path} ({})", tr1(lang, "assistant.tool.lines", &format!("{start}-{end}")))
                    }
                    (Some(start), None) => format!("{path} ({})", tr1(lang, "assistant.tool.lines", &format!("{start}-"))),
                    _ => path,
                };
                tr1(lang, "assistant.tool.read", &target)
            }
            "search" => {
                let query = self.query.as_deref().or(self.label.as_deref()).unwrap_or(fallback);
                let mut title = tr1(lang, "assistant.tool.searched", &format!("\"{query}\""));
                if let Some(count) = self.num_matches {
                    title.push_str(" · ");
                    title.push_str(&tr1(lang, "assistant.tool.matches", &count.to_string()));
                }
                title
            }
            "fetch" => {
                let url = self.url.as_deref().unwrap_or(fallback);
                let host = url
                    .split("://")
                    .nth(1)
                    .and_then(|rest| rest.split('/').next())
                    .filter(|host| !host.is_empty())
                    .unwrap_or(url);
                tr1(lang, "assistant.tool.fetched", host)
            }
            "sub_agent" => tr1(lang, "assistant.tool.subagent", self.label.as_deref().unwrap_or(fallback)),
            "think" => self.label.clone().unwrap_or_else(|| tr(lang, "assistant.tool.thought")),
            _ => self.label.clone().unwrap_or_else(|| fallback.to_string()),
        }
    }

    /// The header badge: `exit 1` for a failing command, `+3 -1` for a diff.
    pub fn badge(&self, lang: &str) -> Option<String> {
        if self.kind == "sub_agent" {
            return self.sub_agent_type.clone();
        }
        if self.kind == "shell" {
            return self
                .exit_code
                .filter(|code| *code != 0)
                .map(|code| crate::l10n::tr1(lang, "assistant.tool.exit", &code.to_string()));
        }
        let (added, removed) = self.diff_counts();
        (added + removed > 0).then(|| format!("+{added} -{removed}"))
    }
}

fn parse_hunk_counts(header: &str) -> Option<(usize, usize)> {
    let rest = header.strip_prefix("@@")?.trim_start();
    let mut parts = rest.split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let count = |spec: &str| -> Option<usize> {
        match spec.split_once(',') {
            Some((_, c)) => c.parse().ok(),
            None => {
                spec.parse::<usize>().ok()?;
                Some(1)
            }
        }
    };
    Some((count(old)?, count(new)?))
}

fn bounded_diff(diff: &str) -> String {
    if diff.len() <= TOOL_DIFF_CAP {
        return diff.to_string();
    }
    let mut end = TOOL_DIFF_CAP;
    while !diff.is_char_boundary(end) {
        end -= 1;
    }
    let end = diff[..end].rfind('\n').unwrap_or(end);
    // A leading backslash is a meta line for the diff parser.
    format!("{}\n\\ diff truncated", &diff[..end])
}

fn tool_status(event: &PiRPCEvent) -> Option<TranscriptStatus> {
    status_named(&event.string("status")?)
}

/// The bridge's `status` (live events and replayed `toolResult` rows).
fn status_named(status: &str) -> Option<TranscriptStatus> {
    match status {
        "running" => Some(TranscriptStatus::Running),
        "completed" => Some(TranscriptStatus::Done),
        "failed" => Some(TranscriptStatus::Failed),
        "canceled" => Some(TranscriptStatus::Canceled),
        _ => None,
    }
}

/// A saved conversation for the current project — one pi session file.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentSessionSummary {
    pub path: PathBuf,
    pub modified: std::time::SystemTime,
    pub title: String,
    /// The backend that owns it (`session_source`): pi, claude, agy, or a retired codex or grok.
    pub source: &'static str,
}

/// `sessionFile` of a `get_state` or prompt reply.
fn session_file(data: &Map<String, Value>) -> Option<PathBuf> {
    data.get("sessionFile").and_then(|f| f.as_str()).filter(|f| !f.is_empty()).map(PathBuf::from)
}

/// Bridge mirrors are named `<backend>-<id>.jsonl`; any other file is pi's own.
/// `codex` and `grok` are retired direct backends, recognised only so their old
/// mirrors stay out of the history list instead of opening as pi sessions.
pub fn session_source(path: &Path) -> &'static str {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    ["claude", "agy", "codex", "grok"]
        .into_iter()
        .find(|id| name.strip_prefix(id).is_some_and(|rest| rest.starts_with('-')))
        .unwrap_or("pi")
}

/// The history row badge: product names, the same in every language.
pub fn session_source_label(source: &str) -> &'static str {
    match source {
        "claude" => "Claude Code",
        "agy" => "Antigravity",
        _ => "pi",
    }
}

/// "Just now", "5 min ago", "3 h ago", "Yesterday", "4 days ago", then the date.
pub fn relative_time(lang: &str, now: std::time::SystemTime, then: std::time::SystemTime) -> String {
    let seconds = now.duration_since(then).map(|d| d.as_secs()).unwrap_or(0);
    let count = |key: &str, n: u64| crate::l10n::trn(lang, key, &[&n.to_string()]);
    match seconds {
        0..=59 => crate::l10n::tr(lang, "assistant.time_now"),
        60..=3_599 => count("assistant.time_minutes", seconds / 60),
        3_600..=86_399 => count("assistant.time_hours", seconds / 3_600),
        86_400..=172_799 => crate::l10n::tr(lang, "assistant.time_yesterday"),
        172_800..=604_799 => count("assistant.time_days", seconds / 86_400),
        _ => {
            let secs = then.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
            gtk4::glib::DateTime::from_unix_local(secs)
                .and_then(|d| d.format("%Y-%m-%d"))
                .map(|s| s.to_string())
                .unwrap_or_default()
        }
    }
}

/// The history search: every word of `query` appears in the title, ignoring case.
pub fn session_matches(title: &str, query: &str) -> bool {
    let title = title.to_lowercase();
    query.to_lowercase().split_whitespace().all(|word| title.contains(word))
}

/// Each project's conversations live in their own folder (`--session-dir`),
/// so the history list only shows this project's chats. A short SHA-256 suffix
/// keeps paths that differ only in punctuation distinct and bounds the folder
/// name well below NAME_MAX (255 bytes) even for long CJK paths.
pub fn session_directory(root: &Path) -> PathBuf {
    let digest = tex_domain::sha256(root.as_os_str().as_encoded_bytes());
    let suffix: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let mut prefix = String::new();
    for c in root.to_string_lossy().chars() {
        let mapped = if c.is_ascii_alphanumeric() { c } else { '-' };
        if prefix.len() + mapped.len_utf8() > 100 {
            break;
        }
        prefix.push(mapped);
    }
    let name = format!("{prefix}-{suffix}");
    pi_paths::agent_directory().join("pitex-sessions").join(name)
}

/// The folder name Pitex 1.2.10 and earlier used: the whole path with every
/// non-alphanumeric character replaced by `-`.
fn legacy_session_directory(root: &Path) -> PathBuf {
    let name: String = root
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    pi_paths::agent_directory().join("pitex-sessions").join(name)
}

/// `session_directory`, created, after moving the chats of a pre-1.2.11
/// folder of this project into it so they stay in History. 1.2.11 created the
/// new folder without moving the old one, so both can exist: then each chat
/// whose name is free moves over, and the old folder goes once it is empty.
fn prepare_session_directory(root: &Path) -> PathBuf {
    let sessions = session_directory(root);
    let legacy = legacy_session_directory(root);
    if legacy.is_dir() && std::fs::rename(&legacy, &sessions).is_err() {
        for entry in std::fs::read_dir(&legacy).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let target = sessions.join(&name);
            if Path::new(&name).extension().is_some_and(|e| e == "jsonl") && !target.exists() {
                let _ = std::fs::rename(entry.path(), target);
            }
        }
        merge_legacy_index(&legacy, &sessions);
        let _ = std::fs::remove_dir(&legacy);
    }
    let _ = std::fs::create_dir_all(&sessions);
    remove_duplicate_mirrors(&sessions);
    sessions
}

/// The bridge's map from a chat file to its CLI conversation (Claude, agy).
const SESSION_INDEX_NAME: &str = "codex-session-index.json";

/// Repairs unpaired UTF-16 surrogate escapes (`\uD800`-`\uDFFF`) inside JSON
/// string literals to `\uFFFD` so `serde_json` can parse agent stdout frames
/// and saved session JSONL lines emitted by adapters without wedging turns or
/// hiding saved sessions from History.
fn repair_lone_json_surrogates(bytes: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    fn parse_hex4(slice: &[u8]) -> Option<u16> {
        if slice.len() < 4 || !slice[..4].iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let s = std::str::from_utf8(&slice[..4]).ok()?;
        u16::from_str_radix(s, 16).ok()
    }
    if !bytes.windows(2).any(|w| w == b"\\u") {
        return std::borrow::Cow::Borrowed(bytes);
    }
    let mut out: Option<Vec<u8>> = None;
    let mut in_string = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if !in_string {
            if b == b'"' {
                in_string = true;
            }
            if let Some(buf) = out.as_mut() {
                buf.push(b);
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = false;
            if let Some(buf) = out.as_mut() {
                buf.push(b);
            }
            i += 1;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'u' {
                if let Some(code) = bytes.get(i + 2..i + 6).and_then(parse_hex4) {
                    if (0xD800..=0xDBFF).contains(&code) {
                        let paired = bytes.get(i + 6..i + 8) == Some(b"\\u")
                            && bytes
                                .get(i + 8..i + 12)
                                .and_then(parse_hex4)
                                .is_some_and(|low| (0xDC00..=0xDFFF).contains(&low));
                        if paired {
                            if let Some(buf) = out.as_mut() {
                                buf.extend_from_slice(&bytes[i..i + 12]);
                            }
                            i += 12;
                            continue;
                        }
                        let buf = out.get_or_insert_with(|| bytes[..i].to_vec());
                        buf.extend_from_slice(b"\\uFFFD");
                        i += 6;
                        continue;
                    } else if (0xDC00..=0xDFFF).contains(&code) {
                        let buf = out.get_or_insert_with(|| bytes[..i].to_vec());
                        buf.extend_from_slice(b"\\uFFFD");
                        i += 6;
                        continue;
                    }
                }
            }
            if let Some(buf) = out.as_mut() {
                buf.extend_from_slice(&bytes[i..i + 2]);
            }
            i += 2;
            continue;
        }
        if let Some(buf) = out.as_mut() {
            buf.push(b);
        }
        i += 1;
    }
    match out {
        Some(buf) => std::borrow::Cow::Owned(buf),
        None => std::borrow::Cow::Borrowed(bytes),
    }
}

fn parse_json_repairing_surrogates<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
) -> Result<T, serde_json::Error> {
    match serde_json::from_slice(bytes) {
        Ok(value) => Ok(value),
        Err(err) => match repair_lone_json_surrogates(bytes) {
            std::borrow::Cow::Owned(repaired) => serde_json::from_slice(&repaired),
            std::borrow::Cow::Borrowed(_) => Err(err),
        },
    }
}

fn load_session_index(path: &Path) -> Option<Map<String, Value>> {
    let index: Map<String, Value> =
        parse_json_repairing_surrogates(&std::fs::read(path).ok()?).ok()?;
    (index.get("version") == Some(&Value::from(1)) && index.get("sessions").is_some_and(Value::is_object)).then_some(index)
}

fn index_file_name(key: &str) -> &str {
    Path::new(key).file_name().and_then(|n| n.to_str()).unwrap_or(key)
}

fn write_session_index(sessions: &Path, index: &Map<String, Value>) -> bool {
    let Ok(text) = serde_json::to_string_pretty(index) else { return false };
    let temporary = sessions.join(format!("{SESSION_INDEX_NAME}.{}.tmp", std::process::id()));
    let written = std::fs::write(&temporary, format!("{text}\n"))
        .and_then(|_| std::fs::rename(&temporary, sessions.join(SESSION_INDEX_NAME)));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written.is_ok()
}

/// R9M-04: adds the legacy index entries the current index lacks, so moved
/// chats keep their CLI conversation. An index that cannot be read or
/// parsed stays as it is.
fn merge_legacy_index(legacy: &Path, sessions: &Path) {
    let legacy_file = legacy.join(SESSION_INDEX_NAME);
    let current_file = sessions.join(SESSION_INDEX_NAME);
    let Some(old) = load_session_index(&legacy_file) else { return };
    let mut index = if current_file.exists() {
        let Some(current) = load_session_index(&current_file) else { return };
        current
    } else {
        serde_json::from_str(r#"{"version":1,"sessions":{}}"#).expect("empty index")
    };
    let Some(current) = index.get_mut("sessions").and_then(Value::as_object_mut) else { return };
    let mut changed = false;
    for (key, record) in old.get("sessions").and_then(Value::as_object).into_iter().flatten() {
        if current.keys().any(|known| index_file_name(known) == index_file_name(key)) {
            continue;
        }
        current.insert(key.clone(), record.clone());
        changed = true;
    }
    if changed && !write_session_index(sessions, &index) {
        return;
    }
    let _ = std::fs::remove_file(&legacy_file);
}

/// R9M-04, R10M-07: 1.2.11 to 1.2.13 mirrored every CLI conversation as
/// `<prefix>-<threadId>.jsonl`, and 1.2.13 also kept the moved legacy chat
/// of that thread, so History listed it twice. Such a mirror goes with its
/// entry, but only while the other chat of that thread is on disk (R10L-03).
fn remove_duplicate_mirrors(sessions: &Path) {
    let Some(mut index) = load_session_index(&sessions.join(SESSION_INDEX_NAME)) else { return };
    let Some(current) = index.get_mut("sessions").and_then(Value::as_object_mut) else { return };
    fn thread_of(record: &Value) -> Option<&str> {
        record.get("threadId").and_then(Value::as_str)
    }
    let mirrors: Vec<String> = current
        .iter()
        .filter_map(|(key, record)| {
            let thread = thread_of(record)?;
            let suffix = format!("-{thread}.jsonl");
            let is_mirror = |k: &str| index_file_name(k).ends_with(&suffix);
            let kept = current.iter().any(|(other, r)| {
                thread_of(r) == Some(thread) && !is_mirror(other) && sessions.join(index_file_name(other)).is_file()
            });
            (is_mirror(key) && kept).then(|| key.clone())
        })
        .collect();
    if mirrors.is_empty() {
        return;
    }
    for key in &mirrors {
        let _ = std::fs::remove_file(sessions.join(index_file_name(key)));
        current.remove(key);
    }
    write_session_index(sessions, &index);
}

/// `/compact` with its optional instructions (None when there are none); None for any other text.
fn compact_instructions(text: &str) -> Option<Option<String>> {
    let rest = text.strip_prefix("/compact")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim();
    Some((!rest.is_empty()).then(|| rest.to_string()))
}

/// A user message as typed: prose prompts carry the `<editor-context>`
/// envelope in front (see `envelope`).
fn user_prompt_text(message: &Map<String, Value>) -> String {
    let raw = match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    match raw.strip_prefix("<editor-context>").and_then(|r| r.split_once("\n</editor-context>\n")) {
        Some((_, prompt)) => prompt.trim().to_string(),
        None => raw.trim().to_string(),
    }
}

/// Title = the first prompt with text as typed, or "Image message" when the
/// prompts read are images only; sessions without a prompt are skipped.
/// Opens only regular files (non-blocking, so a FIFO in the session directory
/// cannot wedge the app) and reads whole lines bounded by line count so a
/// first message carrying large base64 images is not truncated mid-line.
fn session_summary(path: &Path) -> Option<AgentSessionSummary> {
    const MAX_HEADER_LINES: usize = 128;
    let file = document_session_core::open_regular_file(path).ok()?;
    let modified = file.metadata().and_then(|m| m.modified()).ok()?;
    let mut reader = BufReader::new(file);
    let mut title = None;
    for _ in 0..MAX_HEADER_LINES {
        let Some(item) = next_agent_stdout_line(&mut reader, AGENT_STDOUT_LINE_CAP) else {
            break;
        };
        let AgentStdoutLine::Line(bytes) = item else {
            continue;
        };
        let Ok(entry) = parse_json_repairing_surrogates::<Value>(&bytes) else {
            continue;
        };
        let Some(message) = entry.get("message").and_then(|m| m.as_object()) else {
            continue;
        };
        if entry.get("type").and_then(|t| t.as_str()) == Some("message")
            && message.get("role").and_then(|r| r.as_str()) == Some("user")
        {
            title = Some(user_prompt_text(message));
            if title.as_ref().is_some_and(|t| !t.is_empty()) {
                break;
            }
        }
    }
    let title = match title? {
        title if title.is_empty() => "Image message".to_string(),
        title => title,
    };
    Some(AgentSessionSummary {
        path: path.to_path_buf(),
        modified,
        title: title.chars().take(120).collect(),
        source: session_source(path),
    })
}

#[derive(Debug, Clone, Default)]
pub struct AgentContextSnapshot {
    pub project_root: Option<PathBuf>,
    pub active_path: Option<String>,
    pub active_text: Option<String>,
    pub selection_text: Option<String>,
    pub project_files: Vec<String>,
    pub pdf_path: Option<String>,
    pub pdf_data: Option<Arc<[u8]>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentSelectionAttachment {
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
}

/// Resolved command line for one agent spawn.
struct AgentLaunch {
    executable: PathBuf,
    arguments: Vec<String>,
    environment: HashMap<String, String>,
}

/// The bundled CLI bridge (`PitexAgent/bridge/cli.ts`), next to the install
/// or the repo's Mac resources during development. Same lookup as skills.
fn bridge_script() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for rel in [
                format!(
                    "../share/{}/PitexAgent/bridge/cli.ts",
                    crate::identity::current().linux_share_dir_name
                ),
                format!(
                    "../../share/{}/PitexAgent/bridge/cli.ts",
                    crate::identity::current().linux_share_dir_name
                ),
            ] {
                let candidate = dir.join(rel);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../Mac/Resources/PitexAgent/bridge/cli.ts");
    if dev.is_file() {
        return Some(dev);
    }
    None
}

fn bridge_missing_message(provider: &str) -> String {
    if provider == "claude" {
        "The Claude Code bridge is not installed with this Pitex build.".to_string()
    } else if provider == "agy" {
        "The Antigravity CLI bridge is not installed with this Pitex build.".to_string()
    } else {
        "The CLI bridge is not installed with this Pitex build.".to_string()
    }
}

/// Where a pending direct prompt's transcript bubble sits, if `agent_start` (pi)
/// showed it before the prompt `response` landed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShownPromptRow {
    NotShown,
    At(usize),
    Trimmed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingPrompt {
    id: String,
    text: String,
    images: Vec<crate::composer::AgentImage>,
    steer: bool,
    row: ShownPromptRow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingPromptResolution {
    Append { text: String, images: Vec<crate::composer::AgentImage> },
    AlreadyShown,
    Restore { text: String, images: Vec<crate::composer::AgentImage>, remove_row: ShownPromptRow },
}

/// Direct sends (`prompt` and `steer`) stay correlated until the backend answers
/// the request (port of `#307` `AgentPendingPrompts`).
#[derive(Debug, Default)]
struct PendingPrompts {
    items: Vec<PendingPrompt>,
}

impl PendingPrompts {
    fn record(
        &mut self,
        id: String,
        text: String,
        images: Vec<crate::composer::AgentImage>,
        steer: bool,
    ) {
        self.items.push(PendingPrompt {
            id,
            text,
            images,
            steer,
            row: ShownPromptRow::NotShown,
        });
    }

    fn resolve(&mut self, id: Option<&str>, accepted: bool) -> Option<PendingPromptResolution> {
        let id = id?;
        let index = self.items.iter().position(|item| item.id == id)?;
        let request = self.items.remove(index);
        if !accepted {
            return Some(PendingPromptResolution::Restore {
                text: request.text,
                images: request.images,
                remove_row: request.row,
            });
        }
        Some(match request.row {
            ShownPromptRow::NotShown => PendingPromptResolution::Append {
                text: request.text,
                images: request.images,
            },
            ShownPromptRow::At(_) | ShownPromptRow::Trimmed => PendingPromptResolution::AlreadyShown,
        })
    }

    /// pi may emit `agent_start` before its prompt `response`. A steer joins an existing turn.
    fn started(
        &mut self,
        append: impl FnOnce(&str, Vec<crate::composer::AgentImage>) -> ShownPromptRow,
    ) {
        let Some(index) = self
            .items
            .iter()
            .position(|item| !item.steer && matches!(item.row, ShownPromptRow::NotShown))
        else {
            return;
        };
        let text = self.items[index].text.clone();
        let images = self.items[index].images.clone();
        self.items[index].row = append(&text, images);
    }

    fn abandon(&mut self) -> Vec<(String, Vec<crate::composer::AgentImage>)> {
        self.items
            .drain(..)
            .filter(|item| matches!(item.row, ShownPromptRow::NotShown))
            .map(|item| (item.text, item.images))
            .collect()
    }

    fn adjust_removing(&mut self, range: std::ops::Range<usize>) {
        for item in &mut self.items {
            if let ShownPromptRow::At(index) = item.row {
                item.row = if range.contains(&index) {
                    ShownPromptRow::Trimmed
                } else if index < range.start {
                    ShownPromptRow::At(index)
                } else {
                    ShownPromptRow::At(index - range.len())
                };
            }
        }
    }

    fn clear(&mut self) {
        self.items.clear();
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// The coordinator is main-thread-owned like the Swift `@MainActor` class.
/// The process's event receiver is drained by the UI's idle loop.
pub struct AgentCoordinator {
    pub connection: Connection,
    pub transcript: Vec<AgentTranscriptEntry>,
    /// The history list (`/resume` or the clock button), newest first.
    pub past_sessions: Vec<AgentSessionSummary>,
    /// `/resume` was typed or the history button clicked, and the list is
    /// fresh — the panel opens the history popover.
    pub history_requested: bool,
    /// The `refresh_sessions` reply the history list waits for.
    refresh_request_id: Option<String>,
    /// A history row of another backend: opened once that backend is up.
    pending_resume: Option<PathBuf>,
    /// Where pi saves this project's sessions (`--session-dir`).
    session_directory: Option<PathBuf>,
    /// The file the chat on screen is saved in (`sessionFile` of `get_state`, or of a
    /// bridge's prompt reply): what a restart reopens so the chat keeps its context.
    session_file: Option<PathBuf>,
    /// The restart's own `switch_session` back to `session_file` is out; its failure stays silent.
    reopening: bool,
    /// The crash Retry's rewind of the cut-off turn (request id, first row of that turn).
    retry_rewind: Option<(String, usize)>,
    pub preferred_model_id: Option<String>,
    pub history_limit: usize,
    pub is_running: bool,
    pub models: Vec<PiModelDescriptor>,
    pub current_model: Option<PiModelDescriptor>,
    pub thinking_level: String,
    /// Both the effective level and the model's choices come from pi:
    /// `get_available_thinking_levels` for the active model; empty while a
    /// model-settings refresh is in flight.
    pub thinking_levels: Vec<String>,
    pub is_updating_model_settings: bool,
    /// `get_session_stats` payload — refreshed after spawn and on every
    /// `agent_end`; `None` until the first reply lands.
    pub session_stats: Option<PiSessionStats>,
    /// Latest pushed usage (`usage_update`); the meter falls back to `session_stats` (pi).
    pub usage: crate::turn_state::Usage,
    /// The model that wrote the current answer (`message_start.message.modelName`).
    live_model_name: Option<String>,
    /// When the open thinking block got its first delta.
    thinking_started: Option<std::time::Instant>,
    /// The last message sent as a prompt, with its images: what Retry resends.
    last_sent: Option<(String, Vec<crate::composer::AgentImage>)>,
    /// Retry after a crash: the message goes out once the restarted process is up.
    pending_retry: bool,
    /// `get_commands` payload — slash commands the composer completes.
    pub commands: Vec<PiSlashCommand>,
    pub status_message: Option<String>,
    agent_provider: String,
    /// Unanswered CLI approvals, oldest first. The panel shows the head.
    approval_queue: VecDeque<AgentApprovalRequest>,
    /// Approval replies the coordinator tried to send. Tests read this
    /// because a unit test has no child process to capture stdin.
    #[cfg(test)]
    approval_sent: Vec<(String, String)>,
    #[cfg(test)]
    approval_wire: Vec<Value>,
    #[cfg(test)]
    prompt_wire: Vec<Value>,
    /// The approval the panel is showing. Further requests wait behind it.
    pub pending_approval: Option<AgentApprovalRequest>,
    /// Bridge backends' permission mode; None hides the picker (pi).
    pub mode: Option<AgentMode>,
    /// The conversation's todo list; empty hides the checklist.
    pub todos: Vec<TodoItem>,
    pub attach_active_document: bool,
    pub pending_composer_insertion: Option<String>,
    pub selection_attachment: Option<AgentSelectionAttachment>,
    suppressed_attachment: Option<AgentSelectionAttachment>,
    /// Tracks the in-flight model-settings request; replies echoing a
    /// different id are stale and ignored. Public for integration tests.
    #[doc(hidden)]
    pub model_settings_request_id: Option<String>,
    /// The get_messages request still in force. An older reply must not
    /// replace the transcript of the session now on screen.
    messages_request_id: Option<String>,
    /// Bumped on every mutation of UI-visible state; the panel rebuilds
    /// only when this changes instead of on every agent event.
    pub ui_revision: u64,
    /// `get_state.capabilities`; pi omits it (see `AgentCapabilities::from_state`).
    pub capabilities: AgentCapabilities,
    /// The rewind confirmation on screen (Rewind to here).
    pub rewind_offer: Option<RewindOffer>,
    /// The `fork_session` in flight, with the prompt a fork from a user message puts back.
    fork_request: Option<(String, Option<String>)>,
    /// Replaces the composer text once (a forked or rewound prompt, a quoted chat).
    pub composer_replacement: Option<String>,
    /// When the running turn started (`agent_start`); its prompt row gets `Worked`.
    turn_started: Option<std::time::Instant>,
    /// Prompt rows trimmed off the top by `history_limit`, so turn counts stay right.
    dropped_prompts: usize,
    /// A fork or rewind notice, shown under the chat once it is reloaded.
    notice_after_reload: Option<String>,
    /// Messages typed while a turn runs, sent one per agent_end.
    pub queue: crate::composer::MessageQueue,
    /// The `prompt` id of the queued message in flight, and that message's queue id.
    drain_request: Option<(String, u64)>,
    /// Unacknowledged direct `prompt` and `steer` sends waiting for backend acceptance.
    pending_prompts: PendingPrompts,
    /// The `prompt` id of the message sent last, until its turn starts, it is refused or handled,
    /// or the turn ends: pi takes a second prompt meanwhile and never runs it.
    prompt_in_flight: Option<String>,
    /// Images attached to the draft, shown as chips above the composer.
    pub draft_images: Vec<crate::composer::AgentImage>,
    /// Set by the first `prepare()` — pi spawns lazily when the Assistant
    /// is first shown, and restart/install hooks must not start it for a
    /// window whose Assistant was never opened (macOS `wantsConnection`).
    pub wants_connection: bool,
    pdf_text_cache: std::cell::RefCell<Option<(Arc<[u8]>, Option<String>)>>,
    /// What this backend session has already been given ("doc:<path>", "files", "pdf"), so a
    /// follow-up sends only what changed. Cleared whenever the session may have lost it.
    context_sent: HashMap<String, String>,

    /// Workspace hooks.
    pub context_provider: Option<Box<dyn Fn() -> AgentContextSnapshot>>,
    pub persist_dirty_sessions: Option<Box<dyn FnMut() -> Option<String>>>,
    /// Fired when a run finishes so the workspace adopts agent edits.
    pub on_agent_activity_finished: Option<Box<dyn FnMut()>>,

    process: Option<PiAgentProcess>,
    intentional_stop: bool,
    /// `prepareTask` equivalent — the in-flight toolchain discovery; the
    /// result arrives through event dispatch via `poll_toolchain`.
    toolchain_rx: Option<std::sync::mpsc::Receiver<(PiToolchain, Option<PathBuf>)>>,
    pending_root: Option<PathBuf>,
    assistant_entry_index: Option<usize>,
    thinking_entry_index: Option<usize>,
    text_content_index: Option<i64>,
    thinking_content_index: Option<i64>,
    tool_index_by_call_id: HashMap<String, usize>,
    catalog_slots: Vec<crate::catalog::Slot>,
    catalog_generation: u64,
    switch_ticket: Option<SwitchTicket>,
    catalog_tools: Option<PiToolchain>,
    catalog_pi: Option<PathBuf>,
    catalog_root: Option<PathBuf>,
    probes: Vec<CatalogProbe>,
    probe_generation: u64,
    /// Why a backend's catalog failed: the bridge's text, or None for the
    /// generic "could not start". Shown until the backend lists models; a
    /// re-armed (Pending) slot keeps showing it while it is checked again.
    catalog_reasons: HashMap<String, Option<String>>,
    /// The new session's model list arrived while a settings round trip was
    /// still in flight. Commit it once that round trip goes idle.
    catalog_commit_pending: bool,
    launch_idle: bool,
    /// A saved chat is being opened, or a new one started. Until its messages
    /// are loaded (or `new_session` answers) the backend may still be in the
    /// chat before it, so turn events are dropped and what is typed waits in
    /// the queue, which drains then (R11M-02).
    drain_after_reload: bool,
    /// New chat cut off a running turn: its events are dropped and what is
    /// typed waits until its agent_end.
    cut_off_turn: bool,
    /// The prompt New chat cut off before its turn began. Refused or
    /// `handled`, it never has an agent_end.
    cut_off_prompt: Option<String>,
    /// The `switch_session` of the History row picked last, while it is out;
    /// the reply to an earlier pick says nothing about the chat being opened.
    switch_request_id: Option<String>,
    /// That chat did not open: the one drawn again is the chat before it.
    switch_failed: bool,
    /// The rows on screen (and those trimmed above them) when that pick went out, for a backend
    /// that stays in the chat before but no longer lists its messages.
    chat_before_switch: Option<(Vec<AgentTranscriptEntry>, usize)>,
    /// Config files changed mid-turn: restart once the running turn finishes.
    pending_restart: bool,
    /// When true, `drain_queue` defers dispatch to the host (`drain_pending()` /
    /// `flush_pending_drain()`) so the host can refresh editor context and save
    /// dirty buffers at dispatch time.
    pub defer_drain_to_host: bool,
    drain_pending: bool,
    /// Background history-folder scan result (off the GTK thread).
    history_rx: Option<Receiver<Vec<AgentSessionSummary>>>,
    #[cfg(test)]
    model_requests: Vec<(String, String)>,
}

#[derive(Clone)]
struct SwitchTicket {
    backend: String,
    model: Option<crate::catalog::CatalogModel>,
}

struct CatalogProbe {
    backend: String,
    generation: u64,
    process: PiAgentProcess,
    started: std::time::Instant,
    sessions: std::path::PathBuf,
    /// The first `extension_error` the probe printed (e.g. the CLI is missing).
    error: Option<String>,
}

const CATALOG_PROBE_LIMIT: std::time::Duration = std::time::Duration::from_secs(15);

fn catalog_models_from_event(
    event: &PiRPCEvent,
) -> Option<Result<Vec<crate::catalog::CatalogModel>, Option<String>>> {
    if event.event_type != "response"
        || event.response_command().as_deref() != Some("get_available_models")
    {
        return None;
    }
    if !event.response_succeeded() {
        return Some(Err(event.response_error()));
    }
    let raw = event
        .response_data()
        .and_then(|data| data.get("models"))
        .and_then(|models| models.as_array())
        .cloned()
        .unwrap_or_default();
    let models: Vec<_> = raw
        .iter()
        .filter_map(PiModelDescriptor::from_value)
        .map(|model| crate::catalog::CatalogModel {
            id: model.id,
            provider: model.provider,
            name: model.name,
            context_window: model.context_window,
        })
        .collect();
    if models.is_empty() {
        Some(Err(None))
    } else {
        Some(Ok(models))
    }
}

impl AgentCoordinator {
    const ATTACH_DOCUMENT_KEY: &'static str = "ai.attachActiveDocument";
    /// Level choices are reported per model by pi via
    /// `get_available_thinking_levels` — no fixed universe is needed here.

    pub fn new(store: &crate::settings::SettingsStore) -> Self {
        Self {
            connection: Connection::Idle,
            transcript: Vec::new(),
            past_sessions: Vec::new(),
            history_requested: false,
            refresh_request_id: None,
            pending_resume: None,
            session_file: None,
            reopening: false,
            retry_rewind: None,
            session_directory: None,
            preferred_model_id: None,
            history_limit: 50,
            is_running: false,
            models: Vec::new(),
            current_model: None,
            thinking_level: "off".into(),
            thinking_levels: Vec::new(),
            is_updating_model_settings: false,
            status_message: None,
            agent_provider: store.agent_provider(),
            approval_queue: VecDeque::new(),
            #[cfg(test)]
            approval_sent: Vec::new(),
            #[cfg(test)]
            approval_wire: Vec::new(),
            #[cfg(test)]
            prompt_wire: Vec::new(),
            pending_approval: None,
            mode: None,
            todos: Vec::new(),
            attach_active_document: store
                .prefs()
                .bool(Self::ATTACH_DOCUMENT_KEY)
                .unwrap_or(true),
            pending_composer_insertion: None,
            selection_attachment: None,
            suppressed_attachment: None,
            model_settings_request_id: None,
            messages_request_id: None,
            ui_revision: 0,
            capabilities: AgentCapabilities::default(),
            rewind_offer: None,
            fork_request: None,
            composer_replacement: None,
            turn_started: None,
            dropped_prompts: 0,
            notice_after_reload: None,
            queue: Default::default(),
            drain_request: None,
            pending_prompts: PendingPrompts::default(),
            prompt_in_flight: None,
            draft_images: Vec::new(),
            wants_connection: false,
            pdf_text_cache: std::cell::RefCell::new(None),
            context_sent: HashMap::new(),
            session_stats: None,
            usage: Default::default(),
            live_model_name: None,
            thinking_started: None,
            last_sent: None,
            pending_retry: false,
            commands: Vec::new(),
            context_provider: None,
            persist_dirty_sessions: None,
            on_agent_activity_finished: None,
            process: None,
            intentional_stop: false,
            toolchain_rx: None,
            pending_root: None,
            assistant_entry_index: None,
            thinking_entry_index: None,
            text_content_index: None,
            thinking_content_index: None,
            tool_index_by_call_id: HashMap::new(),
            catalog_slots: crate::catalog::gtk_slots(),
            catalog_generation: 1,
            switch_ticket: None,
            catalog_tools: None,
            catalog_pi: None,
            catalog_root: None,
            probes: Vec::new(),
            probe_generation: 1,
            catalog_reasons: HashMap::new(),
            catalog_commit_pending: false,
            launch_idle: false,
            drain_after_reload: false,
            cut_off_turn: false,
            cut_off_prompt: None,
            switch_request_id: None,
            switch_failed: false,
            chat_before_switch: None,
            pending_restart: false,
            defer_drain_to_host: false,
            drain_pending: false,
            history_rx: None,
            #[cfg(test)]
            model_requests: Vec::new(),
        }
    }

    /// The active backend id (`pi`, `claude`, `agy`, ...).
    pub(crate) fn provider(&self) -> &str {
        &self.agent_provider
    }

    pub fn set_agent_provider(&mut self, value: &str) {
        self.agent_provider = crate::settings::normalize_agent_provider(Some(value)).into();
    }

    pub fn set_attach_active_document(
        &mut self,
        store: &mut crate::settings::SettingsStore,
        value: bool,
    ) {
        self.attach_active_document = value;
        store.prefs_mut().set(Self::ATTACH_DOCUMENT_KEY, value);
        self.ui_revision += 1;
    }

    /// `updateSelectionAttachment` — verbatim suppression logic.
    pub fn update_selection_attachment(&mut self, attachment: Option<AgentSelectionAttachment>) {
        if attachment == self.suppressed_attachment {
            return;
        }
        // Unchanged (every caret move re-reports it): bumping ui_revision
        // re-hashed the whole transcript and scrolled it to the bottom.
        if self.suppressed_attachment.is_none() && attachment == self.selection_attachment {
            return;
        }
        self.suppressed_attachment = None;
        self.selection_attachment = attachment;
        self.ui_revision += 1;
    }
    pub fn clear_selection_attachment(&mut self) {
        self.suppressed_attachment = self.selection_attachment.take();
        self.ui_revision += 1;
    }

    pub fn insert_into_composer(&mut self, text: &str) {
        self.pending_composer_insertion = Some(text.to_string());
        self.ui_revision += 1;
    }

    /// Idempotent startup — `prepare()`. Returns the spawn error if the
    /// process couldn't start; the UI calls this when the panel appears.
    pub fn prepare(&mut self) {
        self.wants_connection = true;
        if self.launch_idle {
            return;
        }
        if matches!(self.connection, Connection::Connecting | Connection::Ready) {
            if crate::catalog::rearm_unavailable(&mut self.catalog_slots) {
                self.refresh_probes();
            }
            return;
        }
        crate::catalog::rearm_unavailable(&mut self.catalog_slots);
        let Some(root) = self
            .context_provider
            .as_ref()
            .and_then(|p| (p)().project_root)
        else {
            return;
        };
        if self.toolchain_rx.is_some() {
            // Discovery already in flight (`prepareTask` not yet awaited).
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.toolchain_rx = Some(rx);
        self.pending_root = Some(root);
        // `PiToolchain.discover()` blocks on shell probes — keep it off the
        // UI thread like the Swift `await` in `prepareAgent`. `Connecting` is
        // set only inside `spawn` so a cancelled discovery cannot wedge the
        // connection state.
        std::thread::spawn(move || {
            let tools = PiToolchain::discover(
                utf8_env_vars(),
                &dirs::home_dir().unwrap_or_default(),
                &PiToolchain::SYSTEM_DIRECTORIES,
            );
            let executable = locate_pi_executable_in(&tools.environment);
            let _ = tx.send((tools, executable));
            crate::app_ui::wake_agent();
        });
    }

    /// Delivered on the UI thread when discovery completes — the awaited half of `prepareAgent`.
    /// `guard !Task.isCancelled` maps to the intentional-stop check.
    pub fn poll_toolchain(&mut self) {
        self.poll_history();
        let Some(rx) = &self.toolchain_rx else { return };
        let Ok((tools, executable)) = rx.try_recv() else { return };
        self.toolchain_rx = None;
        let Some(root) = self.pending_root.take() else { return };
        self.catalog_tools = Some(tools.clone());
        self.catalog_pi = executable.clone();
        self.catalog_root = Some(root.clone());
        if self.intentional_stop {
            return;
        }
        if crate::settings::agent_provider_is_on_device(&self.agent_provider) {
            self.fail_connection(crate::settings::ON_DEVICE_UNAVAILABLE_MESSAGE.into());
        } else if crate::settings::agent_provider_uses_bridge(&self.agent_provider) {
            self.spawn_with_tools(Path::new(""), &root, tools);
        } else {
            match executable {
                Some(executable) => self.spawn_with_tools(&executable, &root, tools),
                None => {
                    self.connection = Connection::PiMissing;
                    self.status_message = None;
                }
            }
        }
        self.refresh_probes();
        self.ui_revision += 1;
    }

    fn spawn_with_tools(&mut self, executable: &Path, root: &Path, tools: PiToolchain) {
        self.intentional_stop = false;
        self.connection = Connection::Connecting;
        // Every launch starts a new saved session in this project's folder,
        // so past conversations can be resumed after a restart.
        let sessions = prepare_session_directory(root);
        self.session_directory = Some(sessions.clone());
        let plan = match Self::plan_launch(&self.agent_provider, executable, &sessions, &tools) {
            Ok(plan) => plan,
            Err(e) => {
                self.fail_connection(e);
                return;
            }
        };
        match PiAgentProcess::start(&plan.executable, root, &plan.arguments, &plan.environment) {
            Ok(agent) => {
                self.process = Some(agent);
                self.connection = Connection::Ready;
                // A new process is a new session: the next message carries everything.
                self.context_sent.clear();
                self.open_pending_session();
                self.ask_backend();
            }
            Err(e) => {
                self.fail_connection(e.to_string());
            }
        }
    }

    /// What the panel shows of the backend: its state, models, stats and commands. The replies also
    /// apply the saved model.
    fn ask_backend(&mut self) {
        self.send_model_settings(PiRPCCommand::GetState, None);
        if let Some(process) = &self.process {
            self.send_to(process, &PiRPCCommand::GetAvailableModels);
            self.send_to(process, &PiRPCCommand::GetSessionStats);
            self.send_to(process, &PiRPCCommand::GetCommands);
        }
    }

    /// After a spawn: reopen the chat on screen (a crash Retry resends once it is back),
    /// open a picked history row, or resend a Retry in the new session.
    fn open_pending_session(&mut self) {
        match self.pending_resume.take() {
            Some(path) if self.session_file.as_ref() == Some(&path) => {
                // The same chat: the screen, `last_sent` and the Retry stay until its messages load.
                let command = PiRPCCommand::SwitchSession { path: path.to_string_lossy().into_owned() };
                self.reopening = self.send_restart_command(&command, None);
                if !self.reopening {
                    self.resend_retry();
                } else {
                    self.drain_after_reload = true;
                }
            }
            Some(path) => {
                // The waiting messages belong to the chat being opened; resume() clears the queue as for
                // a new chat, and they go out once its messages are loaded (or the reopen failed).
                let waiting = std::mem::take(&mut self.queue);
                self.resume(&path);
                self.queue = waiting;
            }
            None => self.resend_retry(),
        }
    }

    /// Whether `/compact` is the panel's own command (pi) rather than one the backend runs.
    fn panel_compacts(&self) -> bool {
        self.commands.iter().any(|c| c.name == "compact" && c.source == "pitex")
    }

    /// Sends a command outside the prompt path (restart flow, /compact); unit tests (no process) read it in `prompt_wire`.
    fn send_restart_command(&mut self, command: &PiRPCCommand, id: Option<&str>) -> bool {
        #[cfg(test)]
        if self.process.is_none() {
            self.prompt_wire.push(command.object());
            return true;
        }
        self.process.as_ref().is_some_and(|p| p.send(command, id).is_ok())
    }

    /// The reopened chat is back with a Retry pending. When it ends with the cut-off prompt (and
    /// maybe part of its answer), a backend that can rewind drops that turn first, so the model and
    /// the screen hold the prompt once. Otherwise (pi) the screen keeps the copy the backend keeps,
    /// so both count the same prompts (Fork and Rewind cut by that count).
    fn resend_into_reopened_chat(&mut self) {
        let last_sent = self.last_sent.as_ref().map(|(text, _)| text.as_str());
        let cut = self
            .transcript
            .iter()
            .rposition(|e| e.role == TranscriptRole::User)
            .filter(|&index| Some(self.transcript[index].text.as_str()) == last_sent);
        if let (Some(index), true) = (cut, self.capabilities.rewind_conversation) {
            let turns = self.prompt_count();
            let id = uuid_v4();
            let command = PiRPCCommand::Rewind { keep_turns: turns - 1, turns, conversation: true, files: false, dry_run: false };
            if self.send_restart_command(&command, Some(&id)) {
                self.retry_rewind = Some((id, index));
                return;
            }
        }
        self.resend_retry();
    }

    /// The crash Retry's message goes out (in the reopened chat, or a fresh one when that failed).
    /// Otherwise, or when it could not go out, what was typed while the agent started goes out; the
    /// queue follows a retried turn at its agent_end.
    fn resend_retry(&mut self) {
        self.drain_after_reload = false;
        if std::mem::take(&mut self.pending_retry) {
            if let Some((text, images)) = self.last_sent.clone() {
                if self.dispatch(&text, images, false, None) {
                    return;
                }
            }
        }
        self.drain_queue();
    }

    /// The messages of the chat being opened cannot be read. What waits goes out all the same,
    /// unless that chat did not open: then it is for the user to send.
    fn messages_never_came(&mut self) {
        self.queue.paused |= std::mem::take(&mut self.switch_failed);
        self.resend_retry();
    }

    /// No agent process to take a message: starting, failed, not installed, or every backend off.
    fn waiting_for_agent(&self) -> bool {
        self.process.is_none()
            && (self.toolchain_rx.is_some()
                || self.launch_idle
                || !matches!(self.connection, Connection::Idle | Connection::Ready))
    }

    /// Records a spawn failure. The empty transcript shows `connection`;
    /// once the user has typed, the same text moves to the status line.
    fn fail_connection(&mut self, message: String) {
        self.connection = Connection::Failed(message.clone());
        if !self.transcript.is_empty() {
            self.status_message = Some(message);
        }
    }

    /// The install of pi failed. That is why pi cannot start, but says nothing about another
    /// backend or an agent that runs.
    pub(crate) fn install_failed(&mut self, message: String) {
        if self.agent_provider != "pi" || self.process.as_ref().is_some_and(|p| p.is_running()) {
            return;
        }
        self.fail_connection(message);
    }

    /// What `spawn_with_tools` launches. Bridge providers ignore `pi_executable`
    /// and run the bundled bridge with the same Bun/Node runtime.
    fn plan_launch(
        provider: &str,
        pi_executable: &Path,
        sessions: &Path,
        tools: &PiToolchain,
    ) -> Result<AgentLaunch, String> {
        if crate::settings::agent_provider_is_on_device(provider) {
            return Err(crate::settings::ON_DEVICE_UNAVAILABLE_MESSAGE.to_string());
        }
        if crate::settings::agent_provider_uses_bridge(provider) {
            let script = bridge_script().ok_or_else(|| bridge_missing_message(provider))?;
            let (executable, arguments) = tools.launch(&script, &[])?;
            let mut environment = Self::child_environment(&executable, &tools.environment);
            environment.insert(
                "PITEX_SESSION_DIR".into(),
                sessions.to_string_lossy().into_owned(),
            );
            environment.insert(
                "PITEX_DEVELOPER_INSTRUCTIONS".into(),
                Self::system_prompt_supplement().to_string(),
            );
            environment.insert("PITEX_CLI_ADAPTER".into(), provider.to_string());
            return Ok(AgentLaunch {
                executable,
                arguments,
                environment,
            });
        }
        let arguments = vec![
            "--mode".into(),
            "rpc".into(),
            "--session-dir".into(),
            sessions.to_string_lossy().into_owned(),
            "--append-system-prompt".into(),
            Self::system_prompt_supplement().to_string(),
        ];
        let (executable, arguments) = tools.launch(pi_executable, &arguments)?;
        let environment = Self::child_environment(&executable, &tools.environment);
        Ok(AgentLaunch {
            executable,
            arguments,
            environment,
        })
    }

    /// Called by the UI when the process's `exited` channel fires.
    pub fn process_did_exit(&mut self) {
        // Drain any final stdout JSONL events before tearing down the process.
        // Suppress deferred restarts during the drain since the process already exited.
        self.pending_restart = false;
        while let Some(event) = self.poll_event() {
            self.handle(&event);
        }
        self.abandon_drain();
        // Retry only resends a message the exit cut off (a turn running or not yet started).
        let unanswered = self.is_running
            || self.prompt_in_flight.is_some()
            || self.transcript.last().is_some_and(|e| e.role == TranscriptRole::User);
        self.process = None;
        self.is_running = false;
        self.prompt_in_flight = None;
        self.toolchain_rx = None;
        self.pending_root = None;
        self.model_settings_request_id = None;
        self.thinking_levels.clear();
        self.is_updating_model_settings = false;
        self.clear_approvals();
        self.mode = None;
        // The list belonged to that process's session; the next one starts empty.
        self.todos.clear();
        // A fork or rewind the process took with it never answers.
        self.fork_request = None;
        self.rewind_offer = None;
        self.reopening = false;
        self.drain_after_reload = false;
        self.cut_off_turn = false;
        self.switch_request_id = None;
        self.switch_failed = false;
        self.retry_rewind = None;
        // What the exit cut off gets its final render.
        self.finish_turn_rows();
        self.pending_restart = false;
        self.drain_pending = false;
        self.history_rx = None;
        if !self.intentional_stop {
            self.remember_resume_if_needed();
            self.connection = Connection::Failed("The agent process exited unexpectedly.".into());
            if !self.transcript.is_empty() {
                self.push_turn_error(crate::turn_state::ErrorCode::Crashed, "The agent process exited unexpectedly.".into());
                if !unanswered {
                    self.clear_retry_offers();
                }
            }
        }
        self.ui_revision += 1;
    }

    pub fn shutdown(&mut self) {
        self.abandon_drain();
        self.intentional_stop = true;
        self.is_running = false;
        self.prompt_in_flight = None;
        self.stop_catalog_probes();
        if let Some(process) = self.process.take() {
            process.terminate();
        }
        self.toolchain_rx = None;
        self.pending_root = None;
        self.model_settings_request_id = None;
        self.thinking_levels.clear();
        self.is_updating_model_settings = false;
        self.clear_approvals();
        self.mode = None;
        self.todos.clear();
        self.fork_request = None;
        self.rewind_offer = None;
        self.reopening = false;
        self.drain_after_reload = false;
        self.cut_off_turn = false;
        self.switch_request_id = None;
        self.switch_failed = false;
        self.retry_rewind = None;
        self.pending_restart = false;
        self.drain_pending = false;
        self.history_rx = None;
        self.finish_turn_rows();
        self.ui_revision += 1;
    }

    fn remember_resume_if_needed(&mut self) {
        if !self.transcript.is_empty() && self.pending_resume.is_none() {
            self.pending_resume = self
                .session_file
                .clone()
                .filter(|path| session_source(path) == self.agent_provider && path.is_file());
        }
    }

    /// Restart after provider/config changes — `shutdown` leaves
    /// `connection` at `Ready`, which would make `prepare` early-return, so
    /// the state is reset to `Idle` first.
    pub fn restart(&mut self) {
        // The old chat stays on screen; the same backend reopens it so the next message keeps its context.
        self.remember_resume_if_needed();
        self.shutdown();
        self.connection = Connection::Idle;
        self.intentional_stop = false;
        self.session_stats = None;
        self.usage = Default::default();
        // Another backend may name no model; the picked one titles its answers.
        self.live_model_name = None;
        self.commands.clear();
        if self.wants_connection {
            self.prepare();
        }
        self.ui_revision += 1;
    }

    /// `shutdown`, back once the agent and any catalog probes have stopped: a last
    /// write must not land between the snapshot of an SSH project and its upload,
    /// or race with window exit / portable updates.
    pub fn shutdown_and_wait(&mut self) {
        let process = self.process.take();
        let probes: Vec<_> = self.probes.drain(..).collect();
        if let Some(process) = &process {
            process.terminate();
        }
        for probe in &probes {
            probe.process.terminate();
        }
        self.shutdown();
        if let Some(process) = process {
            process.terminate_and_wait();
        }
        for probe in probes {
            probe.process.terminate_and_wait();
            let _ = std::fs::remove_dir_all(&probe.sessions);
        }
    }

    /// Config-file reload: if a turn is running or about to, postpone the restart
    /// until `agent_end` so the active answer is not killed mid-stream.
    pub fn restart_when_idle(&mut self) {
        if self.is_running || self.prompt_in_flight.is_some() {
            self.pending_restart = true;
            return;
        }
        self.restart();
    }

    pub(crate) fn catalog_generation(&self) -> u64 {
        self.catalog_generation
    }

    /// One "<backend>: <reason>" line per enabled backend whose catalog failed.
    pub(crate) fn catalog_notes(&self, lang: &str) -> Vec<String> {
        self.catalog_slots
            .iter()
            .filter(|slot| !matches!(slot.state, crate::catalog::SlotState::Ready(_)))
            .filter_map(|slot| {
                let reason = self.catalog_reasons.get(&slot.backend)?.clone();
                let reason =
                    reason.unwrap_or_else(|| crate::l10n::tr(lang, "assistant.backend_unavailable"));
                Some(format!("{}: {reason}", self.backend_title(lang, &slot.backend)))
            })
            .collect()
    }

    pub(crate) fn catalog_menu(&self, lang: &str) -> crate::catalog::CatalogMenu {
        crate::catalog::menu(&self.catalog_facts(), |backend| {
            self.backend_title(lang, backend)
        })
    }

    /// The model menu comes through here.
    /// A cross-backend choice shuts the turn down before the next session starts.
    pub(crate) fn apply_catalog(
        &mut self,
        intent: &crate::catalog::SelectionIntent,
        shown_generation: u64,
        store: &mut crate::settings::SettingsStore,
        notice: &str,
    ) {
        let effect = crate::catalog::effect(intent, &self.catalog_facts(), shown_generation);
        let before = crate::catalog::SessionSnapshot {
            is_running: self.is_running,
            backend: self.agent_provider.clone(),
            current: self.current_model.as_ref().map(Self::to_catalog),
        };
        if crate::catalog::session_after(&effect, &before) == before {
            return;
        }
        match effect {
            crate::catalog::PickEffect::None => {}
            crate::catalog::PickEffect::SetModel(model) => {
                let encoded = crate::catalog::encode_model_preference(
                    &self.agent_provider,
                    &model.provider,
                    &model.id,
                );
                if let Some(ticket) = self.switch_ticket.as_mut() {
                    if ticket.backend == self.agent_provider {
                        ticket.model = Some(model.clone());
                        store.set_ai_default_model(&encoded);
                        self.preferred_model_id = None;
                        self.ui_revision += 1;
                        return;
                    }
                }
                store.set_ai_default_model(&encoded);
                self.preferred_model_id = Some(encoded);
                self.select_model(&Self::from_catalog(model));
            }
            crate::catalog::PickEffect::Switch { backend, model } => {
                self.begin_switch(backend, model, store, notice);
            }
        }
    }

    fn begin_switch(
        &mut self,
        backend: String,
        model: Option<crate::catalog::CatalogModel>,
        store: &mut crate::settings::SettingsStore,
        notice: &str,
    ) {
        // A row picked for the previous backend must not open in this one.
        self.pending_resume = None;
        self.switch_ticket = Some(SwitchTicket {
            backend: backend.clone(),
            model: model.clone(),
        });
        self.preferred_model_id = None;
        match &model {
            Some(model) => store.set_ai_default_model(
                &crate::catalog::encode_model_preference(&backend, &model.provider, &model.id),
            ),
            None => store.set_ai_default_model(""),
        }
        self.models.clear();
        self.current_model = None;
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        self.set_agent_provider(&backend);
        store.set_agent_provider(&backend);
        if !self.transcript.is_empty() && !notice.is_empty() {
            self.push_entry(AgentTranscriptEntry {
                role: TranscriptRole::Notice,
                title: "Assistant".into(),
                text: notice.to_string(),
                detail: String::new(),
                status: TranscriptStatus::Done,
                tool: None,
                images: Vec::new(),
                meta: EntryMeta::None,
            });
        }
        self.restart();
    }

    pub(crate) fn reconcile_enablement(
        &mut self,
        store: &mut crate::settings::SettingsStore,
        notice: &str,
    ) {
        let was_idle = self.launch_idle;
        let offered = crate::catalog::gtk_offered();
        let stored = store.disabled_backend_ids();
        let plan = crate::catalog::enablement_plan(&crate::catalog::EnablementFacts {
            offered: &offered,
            stored_disabled: stored.as_deref(),
            normalized_provider: &self.agent_provider,
            normalized_is_on_device: crate::settings::agent_provider_is_on_device(&self.agent_provider),
            session_open: self.session_is_open(),
            previous_slots: &self.catalog_slots,
            seeded: &[],
        });
        self.launch_idle = matches!(plan.target, crate::catalog::SessionTarget::Idle);
        self.catalog_slots = plan.slots;
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        self.stop_probes_outside(&plan.enabled);
        match plan.session {
            crate::catalog::SessionPlan::Keep => {
                let stored_is_enabled = matches!(
                    &plan.target,
                    crate::catalog::SessionTarget::Active(id) if id == &self.agent_provider
                );
                if was_idle && stored_is_enabled && self.wants_connection {
                    self.prepare();
                } else {
                    self.refresh_probes();
                    self.ui_revision += 1;
                }
            }
            crate::catalog::SessionPlan::Switch(backend) => {
                self.begin_switch(backend, None, store, notice);
            }
            crate::catalog::SessionPlan::Stop => self.restart(),
        }
    }

    fn session_is_open(&self) -> bool {
        self.is_running
            || self.process.is_some()
            || self.toolchain_rx.is_some()
            || matches!(
                self.connection,
                Connection::Connecting | Connection::Ready
            )
    }

    fn stop_probes_outside(&mut self, enabled: &[String]) {
        let mut kept = Vec::new();
        for probe in self.probes.drain(..) {
            if enabled.iter().any(|id| id == &probe.backend) {
                kept.push(probe);
            } else {
                probe.process.terminate();
                let _ = std::fs::remove_dir_all(&probe.sessions);
            }
        }
        self.probes = kept;
    }

    fn catalog_facts(&self) -> crate::catalog::CatalogFacts<'_> {
        crate::catalog::CatalogFacts {
            slots: &self.catalog_slots,
            active_backend: &self.agent_provider,
            current: self.current_model.as_ref().map(Self::to_catalog),
            generation: self.catalog_generation,
            accepts_picks: !self.is_updating_model_settings,
        }
    }

    fn backend_title(&self, lang: &str, backend: &str) -> String {
        crate::settings::AGENT_PROVIDER_CHOICES
            .iter()
            .find(|choice| choice.id == backend)
            .map(|choice| crate::l10n::tr(lang, choice.label_key))
            .unwrap_or_else(|| backend.to_string())
    }

    /// Context used of the window: pushed `usage_update`, else pi's `get_session_stats`.
    pub fn context_meter(&self) -> Option<crate::turn_state::ContextMeter> {
        let (used, max) = match (self.usage.context_used, self.usage.context_max) {
            (Some(used), Some(max)) => (used, max),
            _ => {
                let stats = self.session_stats.as_ref()?;
                (stats.context_tokens?, stats.context_window?)
            }
        };
        crate::turn_state::ContextMeter::new(used, max)
    }

    fn note_live_models(&mut self) {
        let models: Vec<_> = self.models.iter().map(Self::to_catalog).collect();
        let state = if models.is_empty() {
            crate::catalog::SlotState::Unavailable
        } else {
            crate::catalog::SlotState::Ready(models)
        };
        if matches!(state, crate::catalog::SlotState::Ready(_)) {
            self.catalog_reasons.remove(&self.agent_provider);
        }
        crate::catalog::note(&mut self.catalog_slots, &self.agent_provider, state);
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
    }

    fn retry_catalog_commit(&mut self) {
        if self.catalog_commit_pending {
            self.commit_switch_ticket();
        }
    }

    fn commit_switch_ticket(&mut self) {
        let Some(ticket) = self.switch_ticket.clone() else {
            self.catalog_commit_pending = false;
            return;
        };
        if ticket.backend != self.agent_provider {
            return;
        }
        let Some(wanted) = ticket.model else {
            self.catalog_commit_pending = false;
            self.switch_ticket = None;
            self.send_model_settings(PiRPCCommand::GetState, None);
            return;
        };
        if self.is_updating_model_settings {
            self.catalog_commit_pending = true;
            return;
        }
        self.catalog_commit_pending = false;
        if let Some(found) = self
            .models
            .iter()
            .find(|model| model.id == wanted.id && model.provider == wanted.provider)
            .cloned()
        {
            self.switch_ticket = None;
            self.select_model(&found);
        } else {
            self.switch_ticket = None;
            self.current_model = None;
            self.send_model_settings(PiRPCCommand::GetState, None);
        }
    }

    fn note_catalog_report(
        &mut self,
        backend: &str,
        report: Result<Vec<crate::catalog::CatalogModel>, Option<String>>,
    ) {
        let state = match report {
            Ok(models) if !models.is_empty() => {
                self.catalog_reasons.remove(backend);
                crate::catalog::SlotState::Ready(models)
            }
            Ok(_) => crate::catalog::SlotState::Unavailable,
            Err(reason) => {
                self.catalog_reasons.insert(backend.to_string(), reason);
                crate::catalog::SlotState::Unavailable
            }
        };
        crate::catalog::note(&mut self.catalog_slots, backend, state);
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        self.ui_revision += 1;
    }

    fn refresh_probes(&mut self) {
        if self.catalog_tools.is_none() {
            return;
        }
        let active = self.agent_provider.clone();
        let pending: Vec<String> = self
            .catalog_slots
            .iter()
            .filter(|slot| {
                slot.backend != active
                    && !self.probe_running(&slot.backend)
                    && matches!(slot.state, crate::catalog::SlotState::Pending)
            })
            .map(|slot| slot.backend.clone())
            .collect();
        for backend in pending {
            self.start_probe(&backend);
        }
    }

    fn probe_running(&self, backend: &str) -> bool {
        self.probes
            .iter()
            .any(|probe| probe.backend == backend && probe.generation == self.probe_generation)
    }

    fn start_probe(&mut self, backend: &str) {
        let Some(tools) = self.catalog_tools.clone() else {
            return;
        };
        let root = self.catalog_root.clone().unwrap_or_else(std::env::temp_dir);
        let sessions = std::env::temp_dir().join(format!("pitex-catalog-{backend}-{}", uuid_v4()));
        // A throwaway directory keeps the probe out of the project history.
        // The CLI still uses its own login. This path is not a credential file.
        if std::fs::create_dir_all(&sessions).is_err() {
            self.note_catalog_report(backend, Err(None));
            return;
        }
        let pi = self.catalog_pi.clone().unwrap_or_default();
        let mut plan = match Self::plan_launch(backend, &pi, &sessions, &tools) {
            Ok(plan) => plan,
            Err(_) => {
                let _ = std::fs::remove_dir_all(&sessions);
                self.note_catalog_report(backend, Err(None));
                return;
            }
        };
        // The bridge reads this and does not write a Claude session for the project.
        plan.environment
            .insert("PITEX_CATALOG_PROBE".into(), "1".into());
        match PiAgentProcess::start(&plan.executable, &root, &plan.arguments, &plan.environment) {
            Ok(process) => {
                let _ = process.send(&PiRPCCommand::GetAvailableModels, None);
                self.probes.push(CatalogProbe {
                    backend: backend.to_string(),
                    generation: self.probe_generation,
                    process,
                    started: std::time::Instant::now(),
                    sessions,
                    error: None,
                });
            }
            Err(_) => {
                let _ = std::fs::remove_dir_all(&sessions);
                self.note_catalog_report(backend, Err(None));
            }
        }
    }

    fn stop_catalog_probes(&mut self) {
        self.probe_generation = self.probe_generation.wrapping_add(1);
        for probe in self.probes.drain(..) {
            probe.process.terminate();
            let _ = std::fs::remove_dir_all(&probe.sessions);
        }
    }

    pub fn poll_catalog_probes(&mut self) {
        let generation = self.probe_generation;
        let mut finished = Vec::new();
        for (index, probe) in self.probes.iter_mut().enumerate() {
            if probe.generation != generation {
                finished.push((index, None));
                continue;
            }
            let mut outcome = None;
            let mut stdout_closed = false;
            {
                let events = probe.process.events.lock().unwrap();
                loop {
                    match events.try_recv() {
                        Ok(event) => {
                            if event.event_type == "extension_error" && probe.error.is_none() {
                                probe.error = event.string("error");
                            }
                            if let Some(report) = catalog_models_from_event(&event) {
                                // An empty but successful reply was not refused: a notice
                                // printed before it (agy's permission warning) is not the reason.
                                let earlier = probe.error.clone().filter(|_| !event.response_succeeded());
                                outcome = Some(report.map_err(|reason| reason.or(earlier)));
                                break;
                            }
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            stdout_closed = true;
                            break;
                        }
                    }
                }
            }
            // stdout_thread drops the sender only after draining stdout to EOF, so
            // Disconnected is race-free even when a slow probe exits past 200 ms.
            if outcome.is_none() && (stdout_closed || probe.started.elapsed() > CATALOG_PROBE_LIMIT)
            {
                outcome = Some(Err(probe.error.clone()));
            }
            if outcome.is_some() {
                finished.push((index, outcome));
            }
        }
        for (index, report) in finished.into_iter().rev() {
            let probe = self.probes.remove(index);
            probe.process.terminate();
            let _ = std::fs::remove_dir_all(&probe.sessions);
            if probe.generation != self.probe_generation {
                continue;
            }
            if let Some(report) = report {
                self.note_catalog_report(&probe.backend, report);
            }
        }
    }

    fn to_catalog(model: &PiModelDescriptor) -> crate::catalog::CatalogModel {
        crate::catalog::CatalogModel {
            id: model.id.clone(),
            provider: model.provider.clone(),
            name: model.name.clone(),
            context_window: model.context_window,
        }
    }

    fn from_catalog(model: crate::catalog::CatalogModel) -> PiModelDescriptor {
        PiModelDescriptor {
            id: model.id,
            provider: model.provider,
            name: model.name,
            context_window: model.context_window,
        }
    }

    /// Poll one event (non-blocking) — the UI drains in its idle loop.
    pub fn poll_event(&self) -> Option<PiRPCEvent> {
        self.process
            .as_ref()
            .and_then(|p| p.events.lock().unwrap().try_recv().ok())
    }
    /// True once when the process exit signal fires.
    pub fn poll_exit(&self) -> bool {
        self.process
            .as_ref()
            .map(|p| p.exited.lock().unwrap().try_recv().is_ok())
            .unwrap_or(false)
    }

    /// Return (`now` false) or Cmd/Ctrl+Return (`now` true): send, steer the
    /// running turn, or queue (`composer::submit_route`).
    pub fn submit(&mut self, prompt: &str, images: Vec<crate::composer::AgentImage>, now: bool) {
        let trimmed = prompt.trim();
        if (trimmed.is_empty() && images.is_empty()) || self.is_branching() {
            return;
        }
        // pi's own /resume is an interactive TUI picker; here it opens the
        // panel's history list instead. /clear is a new chat, so the panel and
        // the backend's context agree. Either way the attached images stay.
        if trimmed == "/resume" || trimmed == "/clear" {
            self.draft_images = images;
            if trimmed == "/resume" {
                self.open_history();
            } else {
                self.new_session();
            }
            return;
        }
        if let Some(instructions) = compact_instructions(trimmed).filter(|_| self.panel_compacts()) {
            self.draft_images = images;
            if self.is_busy() {
                self.status_message = Some("Wait for the reply to finish, then compact.".into());
            } else if !self.send_restart_command(&PiRPCCommand::Compact { custom_instructions: instructions }, None) {
                self.status_message = Some(self.not_running_message());
            }
            self.ui_revision += 1;
            return;
        }
        self.queue.paused = false;
        use crate::composer::SubmitRoute;
        match crate::composer::submit_route(self.is_busy(), self.pending_approval.is_some(), now, self.capabilities.steer && self.is_running) {
            SubmitRoute::Send => {
                self.dispatch(trimmed, images, false, None);
            }
            SubmitRoute::Steer => {
                self.dispatch(trimmed, images, true, None);
            }
            SubmitRoute::Queue => {
                self.queue.enqueue(trimmed, images);
                self.ui_revision += 1;
            }
        }
    }

    /// A prompt sent now would be refused or never run (one runs, or one sent has not started yet)
    /// or reach the chat before the one being opened, or meet the turn New chat cut off.
    fn is_busy(&self) -> bool {
        self.is_running
            || self.prompt_in_flight.is_some()
            || self.drain_request.is_some()
            || self.drain_after_reload
            || self.cut_off_turn
    }

    /// "Send now" on a queued row is offered: steer into a running turn, or send
    /// when idle (resumes a queue paused by Stop or a refused send).
    pub fn can_send_queued_now(&self) -> bool {
        self.pending_approval.is_none()
            && !self.waiting_for_agent()
            && if self.is_running { self.capabilities.steer } else { !self.is_busy() }
    }

    pub fn send_queued_now(&mut self, id: u64) {
        if !self.can_send_queued_now() {
            return;
        }
        let Some(item) = self.queue.remove(id) else { return };
        self.queue.paused = false;
        self.dispatch(&item.text, item.images, self.is_running, None);
    }

    /// Edit pulls the row back into the composer; the caller puts the text there.
    pub fn take_queued(&mut self, id: u64) -> Option<crate::composer::QueuedMessage> {
        let item = self.queue.remove(id);
        self.ui_revision += 1;
        item
    }

    /// True while a direct `prompt` or `steer` is waiting for backend acceptance.
    pub fn has_pending_prompts(&self) -> bool {
        !self.pending_prompts.is_empty()
    }

    /// The process went away before it answered a send: restore unacknowledged
    /// direct sends and any in-flight drained message to the front of the paused queue.
    fn abandon_drain(&mut self) {
        if let Some((_, item)) = self.drain_request.take() {
            self.queue.failed(item);
        }
        let unsent = self.pending_prompts.abandon();
        if !unsent.is_empty() && !self.is_running {
            self.last_sent = None;
        }
        for (text, images) in unsent.into_iter().rev() {
            self.refuse(&text, images, None);
        }
    }

    pub fn clear_queue(&mut self) {
        self.queue.clear();
        self.drain_request = None;
        self.ui_revision += 1;
    }

    /// True when a queued message is ready for the host to refresh editor
    /// context and persist dirty buffers before calling `flush_pending_drain`.
    pub fn drain_pending(&self) -> bool {
        self.drain_pending
    }

    /// Dispatches one queued message after the host has refreshed
    /// `context_provider` and `persist_dirty_sessions`.
    pub fn flush_pending_drain(&mut self) {
        if !std::mem::take(&mut self.drain_pending) {
            return;
        }
        self.drain_queue_now();
    }

    /// One queued message per agent_end. A refused send goes back to the front
    /// (`handle_response`) and the queue waits for the user.
    fn drain_queue(&mut self) {
        if self.pending_approval.is_some() || self.drain_request.is_some() || self.drain_after_reload || self.cut_off_turn {
            return;
        }
        if self.queue.paused || self.queue.items.is_empty() {
            return;
        }
        if self.defer_drain_to_host {
            self.drain_pending = true;
            return;
        }
        self.drain_queue_now();
    }

    fn drain_queue_now(&mut self) {
        if self.pending_approval.is_some() || self.drain_request.is_some() {
            return;
        }
        let Some(item) = self.queue.take_next() else { return };
        let id = uuid_v4();
        self.drain_request = Some((id.clone(), item.id));
        if !self.dispatch(&item.text, item.images, false, Some(&id)) {
            self.drain_request = None;
            self.queue.failed(item.id);
        }
    }

    /// Persist dirty sessions first, then envelope + prompt (or steer). False when
    /// nothing went out.
    fn dispatch(&mut self, trimmed: &str, images: Vec<crate::composer::AgentImage>, steer: bool, id: Option<&str>) -> bool {
        #[cfg(not(test))]
        if self.process.is_none() {
            self.prepare();
        }
        // No agent yet (starting, failed, not installed or every backend off): the message waits in the
        // queue, where it can be edited or deleted, and resend_retry sends it once the agent runs.
        if id.is_none() && !steer && self.waiting_for_agent() {
            self.queue.enqueue(trimmed, images);
            // A new message replaces a crash Retry still waiting for the relaunch.
            self.pending_retry = false;
            self.clear_retry_offers();
            self.status_message = match &self.connection {
                Connection::PiMissing => Some(
                    "Pitex Agent is not installed yet — it installs automatically on launch; see Settings → AI. Your message waits in the queue.".into(),
                ),
                Connection::Failed(_) => Some(self.not_running_message()),
                _ if self.launch_idle => Some(
                    "No assistant backend is on. Turn one on in Settings → AI; your message waits in the queue.".into(),
                ),
                _ => None,
            };
            self.ui_revision += 1;
            return false;
        }
        if self.connection == Connection::PiMissing {
            self.status_message = Some(
                "Pitex Agent is not installed yet — it installs automatically on launch; see Settings → AI.".into(),
            );
            return self.refuse(trimmed, images, id);
        }
        // The fork or rewind would close the query this message went to.
        if self.is_branching() {
            return self.refuse(trimmed, images, id);
        }
        // Save dirty sessions BEFORE adding the user bubble so a failed save
        // never leaves an unsent message in the transcript.
        if let Some(persist) = &mut self.persist_dirty_sessions {
            if let Some(problem) = (persist)() {
                self.push_entry(AgentTranscriptEntry {
                    role: TranscriptRole::Notice,
                    title: "Assistant".into(),
                    text: problem,
                    detail: String::new(),
                    status: TranscriptStatus::Failed,
                    tool: None,
                    images: Vec::new(),
                    meta: EntryMeta::None,
                });
                return self.refuse(trimmed, images, id);
            }
        }
        // Slash commands go raw — pi expands `/skill:name` and extension
        // commands only when the message itself starts with '/'.
        let message = if trimmed.starts_with('/') {
            trimmed.to_string()
        } else {
            self.envelope(trimmed)
        };
        // A drained message may meet pi still settling (retry, compaction):
        // followUp waits for it there, and the bridges ignore it when idle.
        let command = if steer {
            PiRPCCommand::Steer { message, images: images.clone() }
        } else {
            PiRPCCommand::Prompt {
                message,
                images: images.clone(),
                streaming_behavior: (self.is_running || id.is_some()).then(|| "followUp".to_string()),
            }
        };
        // Every send (including direct `steer`) carries a correlation id so its
        // transcript bubble waits for acceptance and a refusal restores the draft.
        let request_id = id.map_or_else(uuid_v4, str::to_string);
        let prompt_id = (!steer).then(|| request_id.clone());
        // Unit tests have no child process; they read what would have gone out.
        #[cfg(test)]
        if self.process.is_none() {
            if id.is_none() {
                self.pending_prompts.record(request_id, trimmed.to_string(), images.clone(), steer);
            }
            if !steer {
                self.last_sent = Some((trimmed.to_string(), images));
                self.pending_retry = false;
                self.clear_retry_offers();
                self.prompt_in_flight = prompt_id;
            }
            self.status_message = None;
            self.prompt_wire.push(command.object());
            self.ui_revision += 1;
            return true;
        }
        if self.process.is_none() {
            self.prepare();
        }
        let Some(process) = &self.process else {
            if self.connection == Connection::Idle {
                self.connection = Connection::Connecting;
            }
            self.status_message = Some(self.not_running_message());
            self.context_sent.clear();
            return self.refuse(trimmed, images, id);
        };
        if !process.is_running() {
            self.status_message = Some(self.not_running_message());
            self.context_sent.clear();
            return self.refuse(trimmed, images, id);
        }
        if let Err(e) = process.send(&command, Some(&request_id)) {
            self.status_message = Some(format!("The prompt could not be sent: {e}"));
            // The envelope never reached the session.
            self.context_sent.clear();
            return self.refuse(trimmed, images, id);
        }
        // Hold direct sends until accepted (`handle_response` or `agent_start` on pi)
        // so a refused prompt or steer restores text + images without leaving a phantom bubble.
        if id.is_none() {
            self.pending_prompts.record(request_id, trimmed.to_string(), images.clone(), steer);
        }
        if !steer {
            self.last_sent = Some((trimmed.to_string(), images));
            // A new message replaces a crash Retry still waiting for the relaunch.
            self.pending_retry = false;
            self.clear_retry_offers();
            self.prompt_in_flight = prompt_id;
        }
        self.status_message = None;
        self.ui_revision += 1;
        true
    }

    /// Nothing went out. A message the user sent (a drained one goes back through its caller) waits
    /// at the front of the paused queue with its images, where it can be sent, edited or deleted.
    fn refuse(&mut self, text: &str, images: Vec<crate::composer::AgentImage>, id: Option<&str>) -> bool {
        if id.is_none() {
            let queued = self.queue.enqueue(text, images);
            self.queue.failed(queued);
            // It replaces a Retry it may come from, so it goes out once.
            self.pending_retry = false;
            self.clear_retry_offers();
        }
        self.ui_revision += 1;
        false
    }

    fn push_user_entry(&mut self, text: &str, images: Vec<crate::composer::AgentImage>) -> ShownPromptRow {
        self.push_entry(AgentTranscriptEntry {
            role: TranscriptRole::User,
            title: "You".into(),
            text: text.to_string(),
            detail: String::new(),
            status: TranscriptStatus::Done,
            tool: None,
            images,
            meta: EntryMeta::None,
        });
        if self.history_limit == 0 || self.transcript.is_empty() {
            ShownPromptRow::Trimmed
        } else {
            ShownPromptRow::At(self.transcript.len() - 1)
        }
    }

    fn remove_prompt(&mut self, row: ShownPromptRow) {
        match row {
            ShownPromptRow::NotShown => {}
            ShownPromptRow::Trimmed => {
                self.dropped_prompts = self.dropped_prompts.saturating_sub(1);
            }
            ShownPromptRow::At(index) => {
                if index < self.transcript.len() {
                    self.transcript.remove(index);
                    self.adjust_indices_removing(index..index + 1);
                } else {
                    self.dropped_prompts = self.dropped_prompts.saturating_sub(1);
                }
            }
        }
    }

    fn not_running_message(&self) -> String {
        if let Connection::Failed(message) = &self.connection {
            if !message.is_empty() {
                return message.clone();
            }
        }
        "The agent is not running.".into()
    }

    pub fn stop(&mut self) {
        self.deny_queued_approvals();
        // Stop keeps the queue but does not let agent_end send the next one.
        self.queue.paused = true;
        if !self.is_running {
            return;
        }
        if let Some(process) = &self.process {
            let _ = process.send(&PiRPCCommand::Abort, None);
        }
        // Clear `is_running` locally so Stop always recovers even if the
        // backend already ended the turn or its `agent_end` was lost.
        self.is_running = false;
        self.note_turn_duration();
        // The message still ends later, with the text already shown: its row stays the open one
        // until then, or that end would add the answer a second time.
        let open_answer = (self.assistant_entry_index, self.text_content_index);
        self.finalize_entries();
        (self.assistant_entry_index, self.text_content_index) = open_answer;
        if std::mem::take(&mut self.pending_restart) {
            self.restart();
            return;
        }
        self.ui_revision += 1;
    }
    pub fn new_session(&mut self) {
        if self.is_branching() {
            return;
        }
        self.deny_queued_approvals();
        let running = self.is_running;
        self.cut_off_prompt = self.prompt_in_flight.take();
        let sent = self.cut_off_prompt.is_some();
        self.is_running = false;
        self.turn_started = None;
        self.finalize_entries();
        if !self.process.as_ref().is_some_and(|p| p.is_running()) {
            // No agent (crashed, starting or off): the next one starts a new chat, not the one on screen.
            if self.waiting_for_agent() {
                self.clear_transcript();
                self.pending_resume = None;
                self.session_file = None;
            }
            self.ui_revision += 1;
            return;
        }
        self.clear_transcript();
        self.cut_off_turn = running || sent;
        self.drain_after_reload = true;
        if let Some(process) = &self.process {
            if running || sent {
                let _ = process.send(&PiRPCCommand::Abort, None);
            }
            let _ = process.send(&PiRPCCommand::NewSession, None);
        }
        self.ui_revision += 1;
    }

    /// Answers the approval on screen with a bare decision (tests).
    #[cfg(test)]
    pub fn respond_to_approval(&mut self, decision: &str) {
        let Some(id) = self.approval_queue.front().map(|a| a.id.clone()) else { return };
        self.answer_approval(&id, ApprovalAnswer::decision(decision));
    }

    /// Answers card `id` with a button, question answers, or feedback. A card
    /// the bridge already settled is ignored, so the click cannot answer the
    /// request queued behind it. The next queued request takes its place.
    pub fn answer_approval(&mut self, id: &str, answer: ApprovalAnswer) {
        if self.approval_queue.front().map(|a| a.id.as_str()) != Some(id) {
            return;
        }
        let Some(pending) = self.approval_queue.pop_front() else {
            return;
        };
        self.pending_approval = self.approval_queue.front().cloned();
        self.send_approval(&pending.id, answer);
        self.ui_revision += 1;
    }

    /// The bridge settled a request itself (abort, turn end, process exit): drop its card.
    fn approval_resolved(&mut self, id: &str) {
        let before = self.approval_queue.len();
        self.approval_queue.retain(|item| item.id != id);
        if self.approval_queue.len() != before {
            self.pending_approval = self.approval_queue.front().cloned();
            self.ui_revision += 1;
        }
    }

    /// Picks a permission mode the bridge listed. The bridge answers with
    /// `mode_changed`; a refused pick re-reads the state.
    pub fn select_mode(&mut self, id: &str) {
        let Some(mode) = self.mode.as_mut() else { return };
        if mode.id == id || !mode.options.iter().any(|(option, _)| option == id) {
            return;
        }
        mode.id = id.to_string();
        if let Some(process) = &self.process {
            let _ = process.send(&PiRPCCommand::SetMode { mode_id: id.to_string() }, None);
        }
        self.ui_revision += 1;
    }

    /// Stop and new-session deny every outstanding request, not only the
    /// one the panel is showing.
    fn deny_queued_approvals(&mut self) {
        let queued: Vec<_> = self.approval_queue.drain(..).collect();
        if queued.is_empty() {
            return;
        }
        self.pending_approval = None;
        for pending in &queued {
            self.send_approval(&pending.id, ApprovalAnswer::decision("deny"));
        }
        self.ui_revision += 1;
    }

    fn clear_approvals(&mut self) {
        self.approval_queue.clear();
        self.pending_approval = None;
    }

    fn note_approval(&mut self, request: AgentApprovalRequest) {
        if let Some(existing) = self.approval_queue.iter_mut().find(|item| item.id == request.id) {
            *existing = request;
        } else {
            self.approval_queue.push_back(request);
        }
        self.pending_approval = self.approval_queue.front().cloned();
    }

    fn send_approval(&mut self, id: &str, answer: ApprovalAnswer) {
        let command = PiRPCCommand::ApprovalResponse { id: id.to_string(), answer };
        #[cfg(test)]
        {
            let wire = command.object();
            self.approval_sent.push((id.to_string(), wire["decision"].as_str().unwrap_or_default().to_string()));
            self.approval_wire.push(wire);
        }
        let Some(process) = &self.process else { return };
        let _ = process.send(&command, None);
    }

    /// A new todo snapshot: one activity row per change, then the checklist follows it.
    fn note_todos(&mut self, items: Vec<TodoItem>) {
        if items == self.todos {
            return;
        }
        for activity in todo_activities(&self.todos, &items) {
            // A list built one TaskCreate at a time reads as one "created" row.
            let all_pending = items.iter().all(|item| item.status == TodoStatus::Pending);
            if let (TodoActivity::Added(_), true, Some(last)) = (&activity, all_pending, self.transcript.last_mut()) {
                if last.role == TranscriptRole::Activity && last.title == "assistant.todo.created" {
                    last.text = items.len().to_string();
                    continue;
                }
            }
            let (key, arg) = activity.key_and_arg();
            self.push_entry(AgentTranscriptEntry {
                role: TranscriptRole::Activity,
                title: key.into(),
                text: arg,
                detail: String::new(),
                status: TranscriptStatus::Done,
                tool: None,
                images: Vec::new(),
                meta: EntryMeta::None,
            });
        }
        self.todos = items;
        self.ui_revision += 1;
    }

    fn clear_transcript(&mut self) {
        // A new or another chat: the queue belonged to this one.
        self.queue.clear();
        self.context_sent.clear();
        self.drain_request = None;
        self.pending_prompts.clear();
        self.drain_after_reload = false;
        self.switch_request_id = None;
        self.transcript.clear();
        self.todos.clear();
        self.tool_index_by_call_id.clear();
        self.assistant_entry_index = None;
        self.thinking_entry_index = None;
        self.thinking_started = None;
        self.live_model_name = None;
        // Retry belongs to that chat.
        self.last_sent = None;
        self.pending_retry = false;
        // The meter belongs to that chat; the next usage_update or stats reply refills it.
        self.usage = Default::default();
        self.session_stats = None;
        self.rewind_offer = None;
        self.turn_started = None;
        self.dropped_prompts = 0;
    }

    /// This project's chat folder, also before the agent is up and has named it.
    fn history_directory(&self) -> Option<PathBuf> {
        self.session_directory.clone().or_else(|| {
            let root = self.context_provider.as_ref().and_then(|p| (p)().project_root)?;
            Some(session_directory(&root))
        })
    }

    pub fn load_past_sessions(&mut self) {
        self.past_sessions = self
            .history_directory()
            .as_deref()
            .map(load_past_sessions_in)
            .unwrap_or_default();
    }

    /// Scans the chat folder on a background thread so opening History
    /// never blocks the GTK main loop on slow disk I/O.
    pub fn load_past_sessions_async(&mut self) {
        let Some(dir) = self.history_directory() else {
            self.past_sessions.clear();
            self.history_requested = true;
            self.ui_revision += 1;
            return;
        };
        let (tx, rx) = channel();
        self.history_rx = Some(rx);
        std::thread::spawn(move || {
            let sessions = load_past_sessions_in(&dir);
            let _ = tx.send(sessions);
            crate::app_ui::wake_agent();
        });
    }

    fn has_prompt_in_flight(&self) -> bool {
        self.has_pending_prompts() || self.prompt_in_flight.is_some()
    }

    /// Delivers the background history scan when ready.
    pub fn poll_history(&mut self) {
        let Some(rx) = &self.history_rx else { return };
        let Ok(sessions) = rx.try_recv() else { return };
        self.history_rx = None;
        if self.is_running || self.has_prompt_in_flight() {
            return;
        }
        self.past_sessions = sessions;
        self.history_requested = true;
        self.ui_revision += 1;
    }

    /// Opens the history list. A bridge backend first mirrors sessions the
    /// CLI started elsewhere (`refresh_sessions`); the list opens on its reply.
    pub fn open_history(&mut self) {
        if self.is_running || self.has_prompt_in_flight() {
            return;
        }
        let process = self.process.as_ref().filter(|p| p.is_running());
        if let (true, Some(process)) = (crate::settings::agent_provider_uses_bridge(&self.agent_provider), process) {
            let request_id = uuid_v4();
            if process.send(&PiRPCCommand::RefreshSessions, Some(&request_id)).is_ok() {
                self.refresh_request_id = Some(request_id);
                return;
            }
        }
        self.show_history_now();
    }

    fn show_history_now(&mut self) {
        self.refresh_request_id = None;
        #[cfg(test)]
        {
            self.load_past_sessions();
            self.history_requested = true;
            self.ui_revision += 1;
        }
        #[cfg(not(test))]
        {
            self.load_past_sessions_async();
        }
    }

    /// A history row was picked. Another backend's conversation switches the
    /// backend first and opens once it is up; a turned-off backend says so.
    pub(crate) fn open_session(
        &mut self,
        session: &AgentSessionSummary,
        store: &mut crate::settings::SettingsStore,
        lang: &str,
    ) {
        if self.is_branching() || self.has_prompt_in_flight() {
            return;
        }
        if session.source == self.agent_provider {
            self.resume(&session.path);
        } else if !self.is_running && self.catalog_slots.iter().any(|slot| slot.backend == session.source) {
            self.begin_switch(session.source.to_string(), None, store, "");
            // After the switch: the new process starts later, on the toolchain poll.
            self.pending_resume = Some(session.path.clone());
        } else if !self.is_running {
            let name = session_source_label(session.source);
            self.push_entry(AgentTranscriptEntry {
                role: TranscriptRole::Notice,
                title: "Assistant".into(),
                text: crate::l10n::tr1(lang, "assistant.history_backend_off", name),
                detail: String::new(),
                status: TranscriptStatus::Done,
                tool: None,
                images: Vec::new(),
                meta: EntryMeta::None,
            });
        }
        self.ui_revision += 1;
    }

    /// Loads a saved session into pi, then redraws the transcript from its
    /// messages (`switch_session` → `get_messages`).
    pub fn resume(&mut self, path: &Path) {
        if self.is_running || self.is_branching() || self.has_prompt_in_flight() {
            return;
        }
        if self.process.as_ref().is_some_and(|process| !process.is_running()) {
            return;
        }
        // No agent (crashed or starting): the picked chat opens once one is up.
        if self.waiting_for_agent() {
            self.clear_transcript();
            self.pending_resume = Some(path.to_path_buf());
            self.prepare();
            self.ui_revision += 1;
            return;
        }
        let command = PiRPCCommand::SwitchSession { path: path.to_string_lossy().into_owned() };
        let id = uuid_v4();
        if self.send_restart_command(&command, Some(&id)) {
            self.chat_before_switch = Some((self.transcript.clone(), self.dropped_prompts));
            self.clear_transcript();
            // The switch ends a message whose turn has not started.
            self.prompt_in_flight = None;
            self.drain_after_reload = true;
            self.switch_request_id = Some(id);
            self.switch_failed = false;
            self.reopening = false;
        }
        self.ui_revision += 1;
    }

    /// The same row shapes the live event stream produces.
    fn transcript_from_messages(&self, messages: &[Value]) -> Vec<AgentTranscriptEntry> {
        let entry = |role, title: &str, text: String, detail: String| AgentTranscriptEntry {
            role,
            title: title.to_string(),
            text,
            detail,
            status: TranscriptStatus::Done,
            tool: None,
            images: Vec::new(),
            meta: EntryMeta::None,
        };
        let title = self.assistant_title();
        let mut entries: Vec<AgentTranscriptEntry> = Vec::new();
        let mut tool_rows: HashMap<String, usize> = HashMap::new();
        for message in messages.iter().filter_map(|m| m.as_object()) {
            match message.get("role").and_then(|r| r.as_str()) {
                // An image-only prompt too (its images come back without data): the backend counts
                // every prompt, and Fork and Rewind cut by that count.
                Some("user") => entries.push(entry(TranscriptRole::User, "You", user_prompt_text(message), String::new())),
                Some("assistant") => {
                    // The model that wrote it, when the backend saved one (Claude), not the picker's alias.
                    let title = message
                        .get("modelName")
                        .and_then(|n| n.as_str())
                        .filter(|n| !n.is_empty())
                        .map(|n| format!("Pitex Agent · {n}"))
                        .unwrap_or_else(|| title.clone());
                    let blocks = message.get("content").and_then(|c| c.as_array());
                    for block in blocks.into_iter().flatten() {
                        let text = |key: &str| block.get(key).and_then(|t| t.as_str()).unwrap_or("").to_string();
                        match block.get("type").and_then(|t| t.as_str()) {
                            Some("thinking") if !text("thinking").is_empty() => {
                                entries.push(entry(TranscriptRole::Thinking, "Thinking", text("thinking"), String::new()));
                            }
                            Some("text") if !text("text").is_empty() => {
                                entries.push(entry(TranscriptRole::Assistant, &title, text("text"), String::new()));
                            }
                            Some("toolCall") => {
                                let name = block.get("name").and_then(|n| n.as_str()).unwrap_or("tool");
                                let summary = tool_summary(name, block.get("arguments").and_then(|a| a.as_object()));
                                entries.push(entry(TranscriptRole::Tool, name, String::new(), summary));
                                tool_rows.insert(text("id"), entries.len() - 1);
                            }
                            _ => {}
                        }
                    }
                }
                Some("toolResult") => {
                    let id = message.get("toolCallId").and_then(|i| i.as_str()).unwrap_or("");
                    let Some(&index) = tool_rows.get(id) else { continue };
                    if message.get("isError").and_then(|e| e.as_bool()) == Some(true) {
                        entries[index].status = TranscriptStatus::Failed;
                    }
                    // Bridge backends keep the typed card; the args summary goes, as live.
                    if let Some(status) = message.get("status").and_then(|s| s.as_str()).and_then(status_named) {
                        entries[index].status = status;
                    }
                    let typed = message.get("detail").and_then(|d| d.as_object()).and_then(|d| ToolDetail::decode(id, d));
                    if let Some(mut tool) = typed {
                        tool.parent_call_id = message.get("parentToolCallId").and_then(|p| p.as_str()).map(String::from);
                        if !tool.is_untyped() {
                            entries[index].detail.clear();
                        }
                        entries[index].tool = Some(tool);
                    }
                    if let Some(text) = tool_result_text(Some(message)) {
                        entries[index].detail = bounded(&text, 4_000);
                    }
                }
                _ => {}
            }
        }
        let keep = entries.len().saturating_sub(self.history_limit);
        entries.drain(..keep);
        entries
    }

    /// Prompt rows `transcript_from_messages` leaves out above `history_limit`.
    fn prompts_above_limit(&self, messages: &[Value]) -> usize {
        let prompts = messages
            .iter()
            .filter_map(|m| m.as_object())
            .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
            .count();
        let shown = self.transcript.iter().filter(|e| e.role == TranscriptRole::User).count();
        prompts.saturating_sub(shown)
    }
    pub fn select_model(&mut self, model: &PiModelDescriptor) {
        if self.is_updating_model_settings || self.current_model.as_ref() == Some(model) {
            return;
        }
        #[cfg(test)]
        self.model_requests.push((model.provider.clone(), model.id.clone()));
        self.send_model_settings(
            PiRPCCommand::SetModel {
                provider: model.provider.clone(),
                model_id: model.id.clone(),
            },
            None,
        );
        self.ui_revision += 1;
    }

    /// Reasoning-effort levels the *current model* accepts — reported by pi's
    /// `get_available_thinking_levels`; empty while a model-settings refresh
    /// is in flight.
    pub fn select_thinking_level(&mut self, level: &str) {
        if self.is_updating_model_settings
            || level == self.thinking_level
            || !self.thinking_levels.iter().any(|l| l == level)
        {
            return;
        }
        self.send_model_settings(
            PiRPCCommand::SetThinkingLevel {
                level: level.to_string(),
            },
            None,
        );
        self.ui_revision += 1;
    }

    /// Read state after each change, then query capabilities for that state.
    /// Request IDs prevent replies from an earlier refresh restoring old choices.
    fn send_model_settings(&mut self, command: PiRPCCommand, id: Option<String>) {
        let Some(process) = &self.process else { return };
        if !process.is_running() {
            return;
        }
        let request_id = id.unwrap_or_else(uuid_v4);
        self.model_settings_request_id = Some(request_id.clone());
        self.is_updating_model_settings = true;
        self.thinking_levels.clear();
        if let Err(e) = process.send(&command, Some(&request_id)) {
            self.model_settings_request_id = None;
            self.is_updating_model_settings = false;
            self.status_message = Some(e);
        }
    }

    fn apply_preferred_model_if_ready(&mut self) {
        if self.is_updating_model_settings {
            return;
        }
        let Some(preferred) = self.preferred_model_id.clone() else { return };
        let (pref_backend, pref_provider, pref_id) =
            crate::catalog::decode_model_preference(&preferred);
        if let Some(backend) = pref_backend.as_deref() {
            if backend != self.agent_provider {
                return;
            }
        }
        let Some(model) = self
            .models
            .iter()
            .find(|m| {
                m.id == pref_id
                    && pref_provider
                        .as_deref()
                        .is_none_or(|provider| m.provider == provider)
            })
            .cloned()
        else {
            return;
        };
        self.preferred_model_id = None;
        if self.current_model.as_ref() != Some(&model) {
            self.select_model(&model);
        }
    }

    fn send_to(&self, process: &PiAgentProcess, command: &PiRPCCommand) {
        let _ = process.send(command, None);
    }

    /// `handle(_:)` — the full event switch, verbatim.
    pub fn handle(&mut self, event: &PiRPCEvent) {
        self.ui_revision += 1;
        // No prompt has gone out since New chat or a History pick: a turn event now belongs to the
        // turn New chat cut off or to the chat before.
        if self.cut_off_turn || self.drain_after_reload {
            match event.event_type.as_str() {
                "agent_end" => {
                    if event.bool("willRetry") {
                        return;
                    }
                    self.cut_off_turn = false;
                    self.end_turn();
                    return;
                }
                "agent_settled" => {
                    if self.cut_off_turn {
                        self.cut_off_turn = false;
                        self.end_turn();
                    }
                    return;
                }
                "approval_request" => {
                    self.send_approval(&event.string("id").unwrap_or_default(), ApprovalAnswer::decision("deny"));
                    return;
                }
                "agent_start" | "message_start" | "message_update" | "message_end" | "turn_end"
                | "tool_execution_start" | "tool_execution_update" | "tool_execution_end"
                | "auto_retry_start" | "auto_retry_end" | "compaction_start" | "compaction_end" => return,
                _ => {}
            }
        }
        match event.event_type.as_str() {
            "response" => self.handle_response(event),
            "agent_start" => {
                if self.agent_provider == "pi" {
                    let mut pending = std::mem::take(&mut self.pending_prompts);
                    pending.started(|text, images| self.push_user_entry(text, images));
                    self.pending_prompts = pending;
                }
                self.is_running = true;
                self.prompt_in_flight = None;
                self.turn_started.get_or_insert_with(std::time::Instant::now);
            }
            "agent_end" => {
                if event.bool("willRetry") {
                    self.finalize_entries();
                    return;
                }
                if let Some(file) = session_file(&event.object) {
                    self.session_file = Some(file);
                }
                if let Some(process) = &self.process {
                    self.send_to(process, &PiRPCCommand::GetSessionStats);
                }
                self.note_turn_end(event);
                self.end_turn();
            }
            "agent_settled" => {
                if self.is_running {
                    self.end_turn();
                }
            }
            "line_too_long" => {
                let limit_mib = event
                    .object
                    .get("limitBytes")
                    .and_then(|v| v.as_u64())
                    .map(|b| b / (1024 * 1024))
                    .unwrap_or((AGENT_STDOUT_LINE_CAP / (1024 * 1024)) as u64);
                let message = format!(
                    "The agent sent a response larger than {limit_mib} MiB, so it could not be read."
                );
                // The lost line may have been the agent_end or get_messages reply.
                let messages_lost = self.messages_request_id.take().is_some();
                self.cut_off_turn = false;
                self.status_message = Some(message.clone());
                if self.is_running || !self.transcript.is_empty() {
                    self.push_turn_error(crate::turn_state::ErrorCode::Crashed, message);
                }
                self.end_turn();
                if messages_lost && self.drain_after_reload {
                    self.messages_never_came();
                }
            }
            "decode_error" => {
                let message =
                    "The agent sent a malformed response that could not be read.".to_string();
                let messages_lost = self.messages_request_id.take().is_some();
                let had_in_flight = self.prompt_in_flight.take().is_some();
                self.cut_off_turn = false;
                self.status_message = Some(message.clone());
                if self.is_running || had_in_flight || !self.transcript.is_empty() {
                    self.push_turn_error(crate::turn_state::ErrorCode::Crashed, message);
                }
                self.end_turn();
                if messages_lost && self.drain_after_reload {
                    self.messages_never_came();
                }
            }
            "message_start" => self.handle_message_start(event),
            "usage_update" => self.usage.merge(&event.object),
            "message_update" => self.handle_message_update(event),
            "message_end" => self.handle_message_end(event),
            "turn_end" => self.finalize_entries(),
            "tool_execution_start" => self.handle_tool_start(event),
            "tool_execution_update" => self.handle_tool_update(event),
            "tool_execution_end" => self.handle_tool_end(event),
            "auto_retry_start" => {
                let attempt = event.int("attempt").unwrap_or(1);
                let max_attempts = event.int("maxAttempts").unwrap_or(1);
                let reason = event.string("errorMessage").unwrap_or_else(|| "transient error".into());
                self.push_entry(AgentTranscriptEntry {
                    role: TranscriptRole::Notice,
                    title: "Assistant".into(),
                    text: format!("Retrying ({attempt}/{max_attempts}): {reason}"),
                    detail: String::new(),
                    status: TranscriptStatus::Done,
                    tool: None,
                    images: Vec::new(),
                    meta: EntryMeta::None,
                });
            }
            "auto_retry_end" => {
                if event.bool("success") {
                    self.clear_retry_offers();
                } else if let Some(final_error) = event.string("finalError") {
                    self.push_entry(AgentTranscriptEntry {
                        role: TranscriptRole::Notice,
                        title: "Assistant".into(),
                        text: format!("The request failed after retrying: {final_error}"),
                        detail: String::new(),
                        status: TranscriptStatus::Failed,
                        tool: None,
                        images: Vec::new(),
                        meta: EntryMeta::None,
                    });
                }
            }
            "compaction_start" => self.push_entry(AgentTranscriptEntry {
                role: TranscriptRole::Notice,
                title: "Assistant".into(),
                text: "Compacting the conversation…".into(),
                detail: String::new(),
                status: TranscriptStatus::Done,
                tool: None,
                images: Vec::new(),
                meta: EntryMeta::None,
            }),
            "compaction_end" => {
                if event.bool("aborted") {
                    self.push_entry(AgentTranscriptEntry {
                        role: TranscriptRole::Notice,
                        title: "Assistant".into(),
                        text: "Compaction cancelled.".into(),
                        detail: String::new(),
                        status: TranscriptStatus::Done,
                        tool: None,
                        images: Vec::new(),
                        meta: EntryMeta::None,
                    });
                } else if let Some(message) = event.string("errorMessage") {
                    self.push_entry(AgentTranscriptEntry {
                        role: TranscriptRole::Notice,
                        title: "Assistant".into(),
                        // pi's own message already starts with it.
                        text: if message.starts_with("Compaction failed") { message } else { format!("Compaction failed: {message}") },
                        detail: String::new(),
                        status: TranscriptStatus::Failed,
                        tool: None,
                        images: Vec::new(),
                        meta: EntryMeta::None,
                    });
                } else {
                    // The summary may have dropped the document.
                    self.context_sent.clear();
                }
            }
            "thinking_level_changed" => {
                if !self.is_updating_model_settings {
                    self.send_model_settings(PiRPCCommand::GetState, None);
                }
            }
            // It could not start (signed out, not installed) and refused these when it was launched (R12L-03).
            "backend_reconnected" => {
                self.status_message = None;
                self.ask_backend();
            }
            "extension_ui_request" => self.handle_extension_ui(event),
            "approval_request" => self.note_approval(AgentApprovalRequest::decode(&event.object)),
            "approval_resolved" => self.approval_resolved(&event.string("id").unwrap_or_default()),
            "mode_changed" => {
                self.mode = AgentMode::decode(event.object.get("mode"));
                self.ui_revision += 1;
            }
            "todo_update" => self.note_todos(TodoItem::decode_list(event.object.get("items"))),
            "extension_error" => {
                let message = event.string("error").unwrap_or_else(|| "extension error".into());
                self.push_entry(AgentTranscriptEntry {
                    role: TranscriptRole::Notice,
                    title: "Assistant".into(),
                    text: message,
                    detail: String::new(),
                    status: TranscriptStatus::Failed,
                    tool: None,
                    images: Vec::new(),
                    meta: EntryMeta::None,
                });
            }
            _ => {}
        }
    }

    fn handle_response(&mut self, event: &PiRPCEvent) {
        let is_model_settings_response = matches!(
            event.response_command().as_deref(),
            Some(
                "get_state"
                    | "get_available_thinking_levels"
                    | "set_model"
                    | "set_thinking_level"
            )
        );
        if is_model_settings_response {
            let Some(id) = &self.model_settings_request_id else { return };
            if event.string("id").as_deref() != Some(id.as_str()) {
                return;
            }
        }
        match event.response_command().as_deref() {
            Some("fork_session") => return self.handle_fork_response(event),
            Some("rewind") if self.retry_rewind.as_ref().is_some_and(|(id, _)| event.string("id").as_deref() == Some(id.as_str())) => {
                let (_, index) = self.retry_rewind.take().unwrap_or_default();
                // Refused: the backend kept the turn, so the screen keeps it too.
                if event.response_succeeded() {
                    self.transcript.truncate(index);
                }
                self.resend_retry();
                self.ui_revision += 1;
                return;
            }
            Some("rewind") => return self.handle_rewind_response(event),
            _ => {}
        }
        if event.response_command().as_deref() == Some("refresh_sessions") {
            // Success or not (a signed-out backend refuses), the list shows what is on disk now;
            // a turn started meanwhile wins, since rows cannot be opened during it.
            if self.refresh_request_id.is_some() && event.string("id") == self.refresh_request_id {
                self.refresh_request_id = None;
                if !self.is_running {
                    self.show_history_now();
                }
            }
            return;
        }
        if event.response_command().as_deref() == Some("switch_session") {
            if self.switch_request_id.is_some() && self.switch_request_id != event.string("id") {
                return;
            }
            self.switch_request_id = None;
        }
        let response_command = event.response_command();
        let is_drain_reply = response_command.as_deref() == Some("prompt")
            && self
                .drain_request
                .as_ref()
                .is_some_and(|(id, _)| event.string("id").as_deref() == Some(id.as_str()));
        if is_drain_reply {
            let (_, queued) = self.drain_request.take().unwrap();
            if event.response_succeeded() {
                if let Some(item) = self.queue.items.iter().find(|item| item.id == queued).cloned() {
                    self.push_user_entry(&item.text, item.images);
                }
                self.queue.sent(queued);
            } else {
                self.queue.failed(queued);
            }
        } else if matches!(response_command.as_deref(), Some("prompt" | "steer")) {
            if let Some(resolution) = self
                .pending_prompts
                .resolve(event.string("id").as_deref(), event.response_succeeded())
            {
                match resolution {
                    PendingPromptResolution::Append { text, images } => {
                        self.push_user_entry(&text, images);
                    }
                    PendingPromptResolution::AlreadyShown => {}
                    PendingPromptResolution::Restore { text, images, remove_row } => {
                        self.remove_prompt(remove_row);
                        if response_command.as_deref() == Some("prompt") {
                            self.last_sent = None;
                        }
                        self.refuse(&text, images, None);
                    }
                }
            }
        }
        if !event.response_succeeded() {
            if is_model_settings_response {
                self.model_settings_request_id = None;
                self.is_updating_model_settings = false;
                if event.response_command().as_deref() == Some("set_model") {
                    // Do not let the recovery GetState immediately retry the rejected model.
                    self.preferred_model_id = None;
                }
                if matches!(
                    event.response_command().as_deref(),
                    Some("set_model" | "set_thinking_level")
                ) {
                    self.send_model_settings(PiRPCCommand::GetState, None);
                } else {
                    self.retry_catalog_commit();
                }
            }
            let message = event
                .response_error()
                .unwrap_or_else(|| "The agent command failed.".into());
            if event.response_command().as_deref() == Some("get_available_models") {
                let backend = self.agent_provider.clone();
                self.note_catalog_report(&backend, Err(event.response_error()));
            }
            // A restart's own reopen that fails leaves the chat as it was (a fresh session), without an error.
            let silent = event.response_command().as_deref() == Some("switch_session") && std::mem::take(&mut self.reopening);
            if !silent {
                self.status_message = Some(message.clone());
            }
            if event.response_command().as_deref() == Some("set_mode") {
                // The picker showed the refused pick; read the mode back.
                self.send_model_settings(PiRPCCommand::GetState, None);
            }
            if event.response_command().as_deref() == Some("new_session") && self.switch_request_id.is_none() {
                // The backend stays in the chat before: what was typed for the new one waits for the user.
                self.queue.paused |= std::mem::take(&mut self.drain_after_reload);
            }
            if event.response_command().as_deref() == Some("switch_session") {
                if silent {
                    // The crashed chat cannot be reopened (no saved backend session): a fresh one gets the message.
                    self.resend_retry();
                } else {
                    // R10L-06: `resume` cleared the screen, but the backend stays in the chat it had open;
                    // show that chat again. What waits goes out once it is back, if it is empty.
                    self.switch_failed = true;
                    if let Some((rows, dropped)) = self.chat_before_switch.take() {
                        self.transcript = rows;
                        self.dropped_prompts = dropped;
                        // Its Retry would need what that chat sent last, which went with the switch.
                        self.clear_retry_offers();
                    }
                    self.reload_messages();
                }
            }
            if event.response_command().as_deref() == Some("get_messages")
                && event.string("id") == self.messages_request_id
                && self.drain_after_reload
            {
                self.messages_never_came();
            }
            if matches!(event.response_command().as_deref(), Some("prompt" | "steer")) {
                // A refused message never reached the session.
                self.context_sent.clear();
                let refused_in_flight = event.response_command().as_deref() == Some("prompt")
                    && self.prompt_in_flight.is_some()
                    && self.prompt_in_flight == event.string("id");
                if refused_in_flight {
                    self.prompt_in_flight = None;
                }
                self.push_entry(AgentTranscriptEntry {
                    role: TranscriptRole::Notice,
                    title: "Assistant".into(),
                    text: message,
                    detail: String::new(),
                    status: TranscriptStatus::Failed,
                    tool: None,
                    images: Vec::new(),
                    meta: EntryMeta::None,
                });
                // A config change waited for this prompt's turn, which never comes.
                if refused_in_flight && !self.is_running && std::mem::take(&mut self.pending_restart) {
                    self.restart();
                }
                self.end_cut_off_prompt(event);
            }
            return;
        }
        match event.response_command().as_deref() {
            Some("get_state") => {
                if let Some(data) = event.response_data() {
                    if self.switch_ticket.is_none() {
                        self.current_model =
                            data.get("model").and_then(PiModelDescriptor::from_value);
                    }
                    if let Some(level) = data.get("thinkingLevel").and_then(|v| v.as_str()) {
                        self.thinking_level = level.to_string();
                    }
                    self.mode = AgentMode::decode(data.get("mode"));
                    self.capabilities = AgentCapabilities::from_state(data);
                    self.session_file = session_file(data);
                }
                self.send_model_settings(
                    PiRPCCommand::GetAvailableThinkingLevels,
                    self.model_settings_request_id.clone(),
                );
            }
            Some("get_available_thinking_levels") => {
                self.model_settings_request_id = None;
                self.is_updating_model_settings = false;
                let levels: Vec<String> = event
                    .response_data()
                    .and_then(|d| d.get("levels"))
                    .and_then(|l| l.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let unique = levels
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    == levels.len();
                if levels.is_empty()
                    || levels.iter().any(|l| l.is_empty())
                    || !unique
                    || !levels.iter().any(|l| l == &self.thinking_level)
                {
                    self.status_message = Some(
                        "The agent did not return valid reasoning levels for this model.".into(),
                    );
                    self.retry_catalog_commit();
                    return;
                }
                self.thinking_levels = if self.current_model.is_none() {
                    Vec::new()
                } else {
                    levels
                };
                self.apply_preferred_model_if_ready();
                self.retry_catalog_commit();
            }
            Some("get_available_models") => {
                let raw = event
                    .response_data()
                    .and_then(|d| d.get("models"))
                    .and_then(|m| m.as_array())
                    .cloned()
                    .unwrap_or_default();
                self.models = raw.iter().filter_map(PiModelDescriptor::from_value).collect();
                self.note_live_models();
                self.apply_preferred_model_if_ready();
                self.commit_switch_ticket();
            }
            Some("get_session_stats") => {
                if let Some(data) = event.response_data() {
                    self.session_stats = Some(PiSessionStats::from_value(data));
                }
            }
            Some("get_commands") => {
                self.commands = event
                    .response_data()
                    .and_then(|d| d.get("commands"))
                    .and_then(|c| c.as_array())
                    .map(|a| a.iter().filter_map(PiSlashCommand::from_value).collect())
                    .unwrap_or_default();
                // Handled by the panel itself (see `send`), so the composer's
                // completion offers it instead of swapping in another command.
                self.commands.insert(0, PiSlashCommand {
                    name: "resume".into(),
                    description: Some("Resume a past conversation of this project".into()),
                    argument_hint: None,
                    source: "pitex".into(),
                });
                // pi has /compact only in its own TUI; the panel sends it as the RPC command.
                // Other backends run their own (Claude) or have none (Antigravity, Apple FM).
                if self.agent_provider == "pi" && !self.commands.iter().any(|c| c.name == "compact") {
                    self.commands.insert(1, PiSlashCommand {
                        name: "compact".into(),
                        description: Some("Summarize the conversation to free up context".into()),
                        argument_hint: Some("<optional instructions>".into()),
                        source: "pitex".into(),
                    });
                }
            }
            Some("set_model" | "set_thinking_level") => {
                self.send_model_settings(
                    PiRPCCommand::GetState,
                    self.model_settings_request_id.clone(),
                );
            }
            Some("new_session") => {
                self.send_model_settings(PiRPCCommand::GetState, None);
                // A History row picked meanwhile drains once its chat is loaded.
                if self.switch_request_id.is_none() && std::mem::take(&mut self.drain_after_reload) {
                    self.drain_queue();
                }
            }
            // A bridge creates the file with the first prompt; pi named it in get_state.
            Some("prompt") => {
                if let Some(file) = event.response_data().and_then(session_file) {
                    self.session_file = Some(file);
                }
                // pi ran it itself (an extension command) and starts no turn, so no agent_end ends it.
                let disposition = event.response_data().and_then(|d| d.get("disposition")).and_then(Value::as_str);
                if disposition == Some("handled") && self.prompt_in_flight.is_some() && self.prompt_in_flight == event.string("id") {
                    self.prompt_in_flight = None;
                    if !self.is_running {
                        self.end_turn();
                    }
                }
                if disposition == Some("handled") {
                    self.end_cut_off_prompt(event);
                }
            }
            Some("switch_session") => {
                self.reopening = false;
                self.chat_before_switch = None;
                let cancelled = event
                    .response_data()
                    .and_then(|d| d.get("cancelled"))
                    .and_then(|c| c.as_bool())
                    == Some(true);
                if !cancelled {
                    self.reload_messages();
                } else {
                    self.send_model_settings(PiRPCCommand::GetState, None);
                    self.resend_retry();
                }
            }
            Some("get_messages") => {
                let Some(latest) = self.messages_request_id.as_deref() else {
                    return;
                };
                if event.string("id").as_deref() != Some(latest) {
                    return;
                }
                let messages = event
                    .response_data()
                    .and_then(|d| d.get("messages"))
                    .and_then(|m| m.as_array())
                    .cloned()
                    .unwrap_or_default();
                // A backend that stayed in the chat before may no longer list its messages.
                if !(self.switch_failed && messages.is_empty()) {
                    self.transcript = self.transcript_from_messages(&messages);
                    self.dropped_prompts = self.prompts_above_limit(&messages);
                }
                if let Some(notice) = self.notice_after_reload.take() {
                    self.push_notice(notice, TranscriptStatus::Done);
                }
                // The last list of a resumed chat; no activity rows for it.
                self.todos = TodoItem::decode_list(event.response_data().and_then(|d| d.get("todos")));
                if self.pending_retry {
                    self.resend_into_reopened_chat();
                } else if std::mem::take(&mut self.drain_after_reload) && !self.is_running {
                    // A running turn's agent_end drains instead. A message for a chat that did not
                    // open waits for the user rather than go to another conversation.
                    if std::mem::take(&mut self.switch_failed) && !self.transcript.is_empty() {
                        self.queue.paused = true;
                    } else {
                        self.drain_queue();
                    }
                }
                if let Some(process) = &self.process {
                    let _ = process.send(&PiRPCCommand::GetSessionStats, None);
                }
                self.ui_revision += 1;
            }
            _ => {}
        }
    }

    fn handle_message_start(&mut self, event: &PiRPCEvent) {
        let Some(message) = event.nested("message") else { return };
        if message.get("role").and_then(|r| r.as_str()) != Some("assistant") {
            return;
        }
        self.assistant_entry_index = None;
        self.thinking_entry_index = None;
        self.text_content_index = None;
        self.thinking_content_index = None;
        if let Some(name) = message.get("modelName").and_then(|n| n.as_str()).filter(|n| !n.is_empty()) {
            self.live_model_name = Some(name.to_string());
        }
    }

    fn handle_message_update(&mut self, event: &PiRPCEvent) {
        let Some(delta) = event.nested("assistantMessageEvent") else { return };
        let Some(delta_type) = delta.get("type").and_then(|t| t.as_str()) else { return };
        match delta_type {
            "text_start" => {
                self.settle_thinking();
                self.text_content_index = delta.get("contentIndex").and_then(|v| v.as_i64());
                self.append_assistant_entry();
            }
            "text_delta" => {
                self.settle_thinking();
                if delta.get("contentIndex").and_then(|v| v.as_i64()) != self.text_content_index {
                    self.text_content_index =
                        delta.get("contentIndex").and_then(|v| v.as_i64());
                    self.append_assistant_entry();
                }
                if let Some(text) = delta.get("delta").and_then(|d| d.as_str()) {
                    if let Some(index) = self.assistant_entry_index {
                        if index < self.transcript.len() {
                            self.transcript[index].text.push_str(text);
                        }
                    }
                }
            }
            "thinking_start" => {
                self.thinking_content_index =
                    delta.get("contentIndex").and_then(|v| v.as_i64());
                self.append_thinking_entry();
            }
            "thinking_delta" => {
                if delta.get("contentIndex").and_then(|v| v.as_i64()) != self.thinking_content_index {
                    self.thinking_content_index =
                        delta.get("contentIndex").and_then(|v| v.as_i64());
                    self.append_thinking_entry();
                }
                if let Some(text) = delta.get("delta").and_then(|d| d.as_str()) {
                    if let Some(index) = self.thinking_entry_index {
                        if index < self.transcript.len() {
                            self.transcript[index].text.push_str(text);
                        }
                    }
                }
            }
            "done" => self.finalize_entries(),
            "error" => {
                let reason = delta
                    .get("errorMessage")
                    .or_else(|| delta.get("reason"))
                    .and_then(|r| r.as_str())
                    .unwrap_or("The response failed.")
                    .to_string();
                if let Some(index) = self.assistant_entry_index {
                    if index < self.transcript.len() {
                        self.transcript[index].status = TranscriptStatus::Failed;
                        if self.transcript[index].text.is_empty() {
                            self.transcript[index].text = reason;
                        }
                    }
                } else {
                    self.push_entry(AgentTranscriptEntry {
                        role: TranscriptRole::Notice,
                        title: "Assistant".into(),
                        text: reason,
                        detail: String::new(),
                        status: TranscriptStatus::Failed,
                        tool: None,
                        images: Vec::new(),
                        meta: EntryMeta::None,
                    });
                }
            }
            _ => {}
        }
    }

    fn handle_message_end(&mut self, event: &PiRPCEvent) {
        let Some(message) = event.nested("message") else {
            self.finalize_entries();
            return;
        };
        if message.get("role").and_then(|r| r.as_str()) != Some("assistant") {
            self.finalize_entries();
            return;
        }
        let text = message
            .get("content")
            .and_then(|c| c.as_array())
            .map(|content| {
                content
                    .iter()
                    .filter(|c| c.get("type").and_then(|t| t.as_str()) == Some("text"))
                    .filter_map(|c| c.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            });
        let failed = message.get("stopReason").and_then(|s| s.as_str()) == Some("error");
        if let Some(text) = text {
            if let Some(index) = self.assistant_entry_index {
                if index < self.transcript.len() {
                    // The streamed row already holds its own segment. message_end can carry a
                    // whole turn (text, tools, more text), which would repeat earlier rows here.
                    if self.transcript[index].text.is_empty() {
                        self.transcript[index].text = text;
                    }
                    self.transcript[index].status = if failed {
                        TranscriptStatus::Failed
                    } else {
                        TranscriptStatus::Done
                    };
                }
            } else if !text.is_empty() {
                let mut entry = AgentTranscriptEntry {
                    role: TranscriptRole::Assistant,
                    title: self.assistant_title(),
                    text,
                    detail: String::new(),
                    status: if failed {
                        TranscriptStatus::Failed
                    } else {
                        TranscriptStatus::Done
                    },
                    tool: None,
                    images: Vec::new(),
                    meta: EntryMeta::None,
                };
                if entry.text.is_empty() {
                    if let Some(e) = message.get("errorMessage").and_then(|m| m.as_str()) {
                        entry.text = e.to_string();
                    }
                }
                self.push_entry(entry);
            }
        }
        self.finalize_entries();
    }

    fn handle_tool_start(&mut self, event: &PiRPCEvent) {
        self.settle_thinking();
        let Some(call_id) = event.string("toolCallId") else { return };
        let name = event.string("toolName").unwrap_or_else(|| "tool".into());
        let summary = tool_summary(&name, event.nested("args"));
        // pi's own provider sends no detail: an untyped card that still
        // carries the call id, so its open state survives row rebuilds.
        let tool = event
            .nested("detail")
            .and_then(|detail| ToolDetail::decode(&call_id, detail))
            .unwrap_or_else(|| ToolDetail { call_id: call_id.clone(), kind: "other".into(), ..Default::default() });
        let tool = ToolDetail { parent_call_id: event.string("parentToolCallId"), ..tool };
        // A typed card shows its fields in the body; untyped (pi, MCP) and
        // sub-agent cards have no such fields, so they keep the args summary.
        let detail = if tool.is_untyped() { summary } else { String::new() };
        self.push_entry(AgentTranscriptEntry {
            role: TranscriptRole::Tool,
            title: name,
            text: String::new(),
            detail,
            status: tool_status(event).unwrap_or(TranscriptStatus::Running),
            tool: Some(tool),
            images: Vec::new(),
            meta: EntryMeta::None,
        });
        self.tool_index_by_call_id
            .insert(call_id, self.transcript.len() - 1);
    }

    /// Merges a later event's `detail` into the card for its call.
    fn merge_tool_detail(&mut self, index: usize, call_id: &str, event: &PiRPCEvent) {
        let Some(incoming) = event
            .nested("detail")
            .and_then(|detail| ToolDetail::decode(call_id, detail))
        else {
            return;
        };
        match &mut self.transcript[index].tool {
            Some(tool) => tool.merge(incoming),
            slot @ None => *slot = Some(incoming),
        }
    }

    fn handle_tool_update(&mut self, event: &PiRPCEvent) {
        let Some(call_id) = event.string("toolCallId") else { return };
        let Some(&index) = self.tool_index_by_call_id.get(&call_id) else { return };
        if index >= self.transcript.len() {
            return;
        }
        self.merge_tool_detail(index, &call_id, event);
        if let Some(text) = tool_result_text(event.nested("partialResult")) {
            self.transcript[index].detail = bounded(&text, 4_000);
        }
    }

    fn handle_tool_end(&mut self, event: &PiRPCEvent) {
        let Some(call_id) = event.string("toolCallId") else { return };
        let Some(&index) = self.tool_index_by_call_id.get(&call_id) else { return };
        if index >= self.transcript.len() {
            return;
        }
        self.transcript[index].status = tool_status(event).unwrap_or(if event.bool("isError") {
            TranscriptStatus::Failed
        } else {
            TranscriptStatus::Done
        });
        self.merge_tool_detail(index, &call_id, event);
        if let Some(text) = tool_result_text(event.nested("result")) {
            self.transcript[index].detail = bounded(&text, 4_000);
        }
    }

    fn handle_extension_ui(&mut self, event: &PiRPCEvent) {
        let method = event.string("method").unwrap_or_default();
        match method.as_str() {
            "select" | "confirm" | "input" | "editor" => {
                if let Some(id) = event.string("id") {
                    if let Some(process) = &self.process {
                        let _ = process.send(&PiRPCCommand::ExtensionUICancelled { id }, None);
                    }
                }
                let title = event.string("title").unwrap_or_else(|| method.clone());
                self.push_entry(AgentTranscriptEntry {
                    role: TranscriptRole::Notice,
                    title: "Assistant".into(),
                    text: format!(
                        "An interactive prompt ({title}) is not supported in this panel and was skipped."
                    ),
                    detail: String::new(),
                    status: TranscriptStatus::Done,
                    tool: None,
                    images: Vec::new(),
                    meta: EntryMeta::None,
                });
            }
            "notify" => {
                if let Some(message) = event.string("message") {
                    self.push_entry(AgentTranscriptEntry {
                        role: TranscriptRole::Notice,
                        title: "Assistant".into(),
                        text: message,
                        detail: String::new(),
                        status: TranscriptStatus::Done,
                        tool: None,
                        images: Vec::new(),
                        meta: EntryMeta::None,
                    });
                }
            }
            "setStatus" => {
                self.status_message = event.string("statusText");
            }
            _ => {}
        }
    }

    fn last_assistant_error(&self, event: &PiRPCEvent) -> Option<String> {
        let messages = event.object.get("messages")?.as_array()?;
        for message in messages.iter().rev() {
            if message.get("role").and_then(|r| r.as_str()) != Some("assistant") {
                continue;
            }
            if message.get("stopReason").and_then(|s| s.as_str()) == Some("error") {
                return Some(
                    message
                        .get("errorMessage")
                        .and_then(|e| e.as_str())
                        .unwrap_or("The agent run failed.")
                        .to_string(),
                );
            }
            return None;
        }
        None
    }

    fn append_assistant_entry(&mut self) {
        // The previous segment of this message is complete once a new one starts.
        if let Some(entry) = self.assistant_entry_index.and_then(|i| self.transcript.get_mut(i)) {
            if entry.status == TranscriptStatus::Streaming {
                entry.status = TranscriptStatus::Done;
            }
        }
        let title = self.assistant_title();
        self.push_entry(AgentTranscriptEntry {
            role: TranscriptRole::Assistant,
            title,
            text: String::new(),
            detail: String::new(),
            status: TranscriptStatus::Streaming,
            tool: None,
            images: Vec::new(),
            meta: EntryMeta::None,
        });
        self.assistant_entry_index = Some(self.transcript.len() - 1);
    }
    fn append_thinking_entry(&mut self) {
        self.settle_thinking();
        self.push_entry(AgentTranscriptEntry {
            role: TranscriptRole::Thinking,
            title: "Thinking".into(),
            text: String::new(),
            detail: String::new(),
            status: TranscriptStatus::Streaming,
            tool: None,
            images: Vec::new(),
            meta: EntryMeta::Thought { seconds: None },
        });
        self.thinking_entry_index = Some(self.transcript.len() - 1);
        self.thinking_started = Some(std::time::Instant::now());
    }
    /// Paseo: a thought is loading until the next event that is not reasoning; then it
    /// closes as "Thought for Ns".
    fn settle_thinking(&mut self) {
        let Some(started) = self.thinking_started.take() else { return };
        let Some(entry) = self.thinking_entry_index.and_then(|i| self.transcript.get_mut(i)) else { return };
        entry.status = TranscriptStatus::Done;
        entry.meta = EntryMeta::Thought { seconds: Some(started.elapsed().as_secs()) };
    }
    fn finalize_entries(&mut self) {
        self.settle_thinking();
        if let Some(index) = self.assistant_entry_index {
            if index < self.transcript.len() {
                self.transcript[index].status = TranscriptStatus::Done;
            }
        }
        if let Some(index) = self.thinking_entry_index {
            if index < self.transcript.len() {
                self.transcript[index].status = TranscriptStatus::Done;
            }
        }
        self.assistant_entry_index = None;
        self.thinking_entry_index = None;
        self.text_content_index = None;
        self.thinking_content_index = None;
    }

    /// The turn is over (it ended, the agent exited or was stopped): nothing streams any more,
    /// and a tool card that never heard its end was cut off, as the bridges mark it.
    fn finish_turn_rows(&mut self) {
        self.finalize_entries();
        for entry in &mut self.transcript {
            if entry.role == TranscriptRole::Tool && entry.status == TranscriptStatus::Running {
                entry.status = TranscriptStatus::Canceled;
            }
        }
    }

    /// `agent_end`, and what ends a turn without one (an unreadable line, a prompt pi handled
    /// itself): the workspace adopts the agent's edits, then a deferred restart runs or the queue
    /// moves on.
    /// `event` answers the prompt New chat cut off, and no agent_end follows:
    /// what waits for that turn's end goes on (R16L-07).
    fn end_cut_off_prompt(&mut self, event: &PiRPCEvent) {
        if self.cut_off_turn && self.cut_off_prompt.is_some() && self.cut_off_prompt == event.string("id") {
            self.cut_off_prompt = None;
            self.cut_off_turn = false;
            self.end_turn();
        }
    }

    fn end_turn(&mut self) {
        self.note_turn_duration();
        self.is_running = false;
        self.prompt_in_flight = None;
        self.finish_turn_rows();
        if let Some(cb) = &mut self.on_agent_activity_finished {
            cb();
        }
        if std::mem::take(&mut self.pending_restart) {
            self.restart();
            return;
        }
        self.drain_queue();
    }
    /// The model that answered when the backend says (Claude's "Default" alias hides it),
    /// else the picked one.
    fn assistant_title(&self) -> String {
        self.live_model_name
            .clone()
            .or_else(|| self.current_model.as_ref().map(|m| m.name.clone()))
            .map(|name| format!("Pitex Agent · {name}"))
            .unwrap_or_else(|| "Pitex Agent".into())
    }

    /// `agent_end`: a failed turn gets an error row (friendly line, raw detail, Retry);
    /// a stopped one a plain notice. pi sends no `outcome`; its errors read as `other`.
    fn note_turn_end(&mut self, event: &PiRPCEvent) {
        let outcome = event.string("outcome");
        let failure = event.string("error").or_else(|| self.last_assistant_error(event));
        match (outcome.as_deref(), failure) {
            (Some("canceled"), Some(text)) => self.push_entry(AgentTranscriptEntry {
                role: TranscriptRole::Notice,
                title: "Assistant".into(),
                text,
                detail: String::new(),
                status: TranscriptStatus::Done,
                tool: None,
                images: Vec::new(),
                meta: EntryMeta::None,
            }),
            // Mac (`AgentTurnError.failure`) agrees: a completed turn shows no error row.
            (Some("completed"), _) | (Some("canceled"), None) | (None, None) => {}
            (_, failure) => {
                let code = crate::turn_state::ErrorCode::decode(event.string("code").as_deref());
                self.push_turn_error(code, failure.unwrap_or_else(|| "The agent run failed.".into()));
            }
        }
    }

    fn push_turn_error(&mut self, code: crate::turn_state::ErrorCode, raw: String) {
        self.clear_retry_offers();
        self.context_sent.clear();
        let can_compact = self.commands.iter().any(|c| c.name == "compact");
        self.push_entry(AgentTranscriptEntry {
            role: TranscriptRole::Notice,
            title: "Assistant".into(),
            text: raw,
            detail: String::new(),
            status: TranscriptStatus::Failed,
            tool: None,
            images: Vec::new(),
            meta: EntryMeta::TurnError { code, backend: self.agent_provider.clone(), can_compact, retry: self.last_sent.is_some() },
        });
    }

    /// Only the newest failure offers Retry, and none once another message went out.
    fn clear_retry_offers(&mut self) {
        for entry in &mut self.transcript {
            if let EntryMeta::TurnError { retry, .. } = &mut entry.meta {
                *retry = false;
            }
        }
    }

    /// Resends the last message (with its images) through the normal send path. After a
    /// crash the process starts again, reopens the crashed chat, and the message follows.
    pub fn retry(&mut self) {
        let Some((text, images)) = self.last_sent.clone() else { return };
        if self.is_running {
            return;
        }
        if !matches!(self.connection, Connection::Failed(_)) {
            self.dispatch(&text, images, false, None);
            return;
        }
        self.clear_retry_offers();
        self.pending_retry = true;
        self.restart();
    }

    /// `agent_end`: the turn's prompt row learns how long the turn ran.
    fn note_turn_duration(&mut self) {
        let Some(started) = self.turn_started.take() else { return };
        if let Some(prompt) = self.transcript.iter_mut().rev().find(|e| e.role == TranscriptRole::User) {
            prompt.meta = EntryMeta::Worked { seconds: started.elapsed().as_secs() };
        }
    }

    /// A fork or a confirmed rewind is out: sending, switching chats and branching again wait.
    pub fn is_branching(&self) -> bool {
        self.fork_request.is_some() || self.rewind_offer.as_ref().is_some_and(RewindOffer::is_rewinding)
    }

    /// Prompts in this chat, counting rows trimmed off the top.
    pub fn prompt_count(&self) -> usize {
        self.dropped_prompts + self.transcript.iter().filter(|e| e.role == TranscriptRole::User).count()
    }

    /// Whole turns a Fork or Rewind on row `index` keeps: those before a prompt (whose
    /// text goes back into the composer), or those through an answer's turn.
    pub fn turn_cut(&self, index: usize) -> Option<(usize, Option<String>)> {
        let entry = self.transcript.get(index)?;
        let before = self.dropped_prompts + self.transcript[..index].iter().filter(|e| e.role == TranscriptRole::User).count();
        match entry.role {
            // An image-only prompt has no text to put back over the draft.
            TranscriptRole::User => Some((before, (!entry.text.is_empty()).then(|| entry.text.clone()))),
            TranscriptRole::Assistant if before > 0 => Some((before, None)),
            _ => None,
        }
    }

    /// "Fork from here": the bridge copies the first turns into a new chat when it can;
    /// otherwise a new chat starts with those turns quoted into the draft.
    pub fn fork_from(&mut self, index: usize, lang: &str) {
        if self.is_running || self.is_branching() || self.has_prompt_in_flight() {
            return;
        }
        let Some((keep, draft)) = self.turn_cut(index) else { return };
        let Some(process) = self.process.as_ref().filter(|p| p.is_running()) else { return };
        if keep > 0 && self.capabilities.fork {
            let id = uuid_v4();
            if process.send(&PiRPCCommand::ForkSession { keep_turns: keep, turns: self.prompt_count() }, Some(&id)).is_ok() {
                self.fork_request = Some((id, draft));
            }
            self.ui_revision += 1;
            return;
        }
        let quoted = quote_turns(&self.transcript, keep.saturating_sub(self.dropped_prompts), lang);
        self.new_session();
        let text = [quoted, draft.unwrap_or_default()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n");
        self.composer_replacement = Some(text);
        if keep > 0 {
            let name = crate::turn_state::cli_name(&self.agent_provider);
            self.push_notice(crate::l10n::tr1(lang, "assistant.fork.quoted", name), TranscriptStatus::Done);
        }
        self.ui_revision += 1;
    }

    /// "Rewind to here": opens the confirmation, after a dry run lists the files a file
    /// rewind would restore.
    pub fn request_rewind(&mut self, index: usize, lang: &str) {
        if self.is_running
            || self.is_branching()
            || self.has_prompt_in_flight()
            || !self.capabilities.rewind_conversation
        {
            return;
        }
        let Some((keep, draft)) = self.turn_cut(index) else { return };
        if keep >= self.prompt_count() {
            return;
        }
        let mut offer = RewindOffer { keep_turns: keep, draft, ..Default::default() };
        if self.capabilities.rewind_files {
            let id = uuid_v4();
            let command = PiRPCCommand::Rewind { keep_turns: keep, turns: self.prompt_count(), conversation: false, files: true, dry_run: true };
            if self.process.as_ref().is_some_and(|p| p.send(&command, Some(&id)).is_ok()) {
                offer.request_id = Some(id);
            }
        }
        if offer.request_id.is_none() {
            offer.files = Some(Vec::new());
            offer.files_note = Some(crate::l10n::tr(lang, "assistant.rewind.files_unsupported"));
        }
        self.rewind_offer = Some(offer);
        self.ui_revision += 1;
    }

    /// The confirmation's button: the conversation, and the files when `files`.
    pub fn confirm_rewind(&mut self, files: bool) {
        if self.is_running || self.has_prompt_in_flight() {
            return;
        }
        // One request at a time: a reply to the dry run must not be read as the rewind's.
        let turns = self.prompt_count();
        let Some(offer) = self.rewind_offer.as_mut().filter(|o| o.request_id.is_none()) else { return };
        let id = uuid_v4();
        let command = PiRPCCommand::Rewind { keep_turns: offer.keep_turns, turns, conversation: true, files, dry_run: false };
        if self.process.as_ref().is_some_and(|p| p.send(&command, Some(&id)).is_ok()) {
            offer.request_id = Some(id);
        }
        self.ui_revision += 1;
    }

    /// The confirmed rewind cannot be called back: its reply reloads the chat and the files.
    pub fn cancel_rewind(&mut self) {
        if self.rewind_offer.as_ref().is_some_and(RewindOffer::is_rewinding) {
            return;
        }
        self.rewind_offer = None;
        self.ui_revision += 1;
    }

    fn handle_fork_response(&mut self, event: &PiRPCEvent) {
        let Some((id, draft)) = self.fork_request.clone() else { return };
        if event.string("id").as_deref() != Some(id.as_str()) {
            return;
        }
        self.fork_request = None;
        let lang = crate::app_ui::language();
        if !event.response_succeeded() {
            let error = event.response_error().unwrap_or_default();
            self.push_notice(crate::l10n::tr1(lang, "assistant.fork.failed", &error), TranscriptStatus::Failed);
            return;
        }
        self.clear_transcript();
        self.reload_messages();
        self.notice_after_reload = Some(crate::l10n::tr(lang, "assistant.fork.done"));
        self.composer_replacement = draft;
    }

    fn handle_rewind_response(&mut self, event: &PiRPCEvent) {
        let Some(offer) = self.rewind_offer.as_mut() else { return };
        if offer.request_id.is_none() || event.string("id") != offer.request_id {
            return;
        }
        offer.request_id = None;
        let lang = crate::app_ui::language();
        let data = event.response_data();
        let files: Vec<String> = data
            .and_then(|d| d.get("filesChanged"))
            .and_then(|f| f.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        if offer.files.is_none() {
            // The dry run: the list, or why files cannot be restored.
            if event.response_succeeded() {
                offer.files = Some(files);
            } else {
                offer.files = Some(Vec::new());
                offer.files_note = Some(crate::l10n::tr1(lang, "assistant.rewind.files_note", &event.response_error().unwrap_or_default()));
            }
            self.ui_revision += 1;
            return;
        }
        if !event.response_succeeded() {
            let error = event.response_error().unwrap_or_default();
            self.rewind_offer = None;
            self.push_notice(crate::l10n::tr1(lang, "assistant.rewind.failed", &error), TranscriptStatus::Failed);
            return;
        }
        let draft = offer.draft.clone();
        self.clear_transcript();
        self.reload_messages();
        let root = self.context_provider.as_ref().and_then(|p| (p)().project_root);
        let shown: Vec<String> = files
            .iter()
            .map(|f| root.as_deref().and_then(|r| Path::new(f).strip_prefix(r).ok()).map(|p| p.display().to_string()).unwrap_or_else(|| f.clone()))
            .collect();
        self.notice_after_reload = Some(if shown.is_empty() {
            crate::l10n::tr(lang, "assistant.rewind.done")
        } else {
            crate::l10n::tr1(lang, "assistant.rewind.done_files", &shown.join(", "))
        });
        self.composer_replacement = draft;
        if let Some(cb) = &mut self.on_agent_activity_finished {
            // Restored files: the workspace reloads them like an agent edit.
            cb();
        }
    }

    /// Redraws the chat from the backend (after a switch, fork or rewind).
    fn reload_messages(&mut self) {
        let request_id = uuid_v4();
        if self.send_restart_command(&PiRPCCommand::GetMessages, Some(&request_id)) {
            self.messages_request_id = Some(request_id);
        }
        self.send_model_settings(PiRPCCommand::GetState, None);
        self.ui_revision += 1;
    }

    fn push_notice(&mut self, text: String, status: TranscriptStatus) {
        self.push_entry(AgentTranscriptEntry {
            role: TranscriptRole::Notice,
            title: "Assistant".into(),
            text,
            detail: String::new(),
            status,
            tool: None,
            images: Vec::new(),
            meta: EntryMeta::None,
        });
        self.ui_revision += 1;
    }

    fn adjust_indices_removing(&mut self, range: std::ops::Range<usize>) {
        let adjust = |index: usize| {
            if range.contains(&index) {
                None
            } else if index < range.start {
                Some(index)
            } else {
                Some(index - range.len())
            }
        };
        self.assistant_entry_index = self.assistant_entry_index.and_then(adjust);
        self.thinking_entry_index = self.thinking_entry_index.and_then(adjust);
        self.tool_index_by_call_id.retain(|_, idx| {
            if let Some(next) = adjust(*idx) {
                *idx = next;
                true
            } else {
                false
            }
        });
        self.pending_prompts.adjust_removing(range);
    }

    /// History-limit trimming — shifts tracked row indices by the number of
    /// dropped rows so active streaming/tool cards stay linked to their rows.
    fn push_entry(&mut self, entry: AgentTranscriptEntry) {
        self.transcript.push(entry);
        if self.transcript.len() > self.history_limit {
            let drop = self.transcript.len() - self.history_limit;
            self.dropped_prompts += self.transcript[..drop].iter().filter(|e| e.role == TranscriptRole::User).count();
            self.transcript.drain(..drop);
            self.adjust_indices_removing(0..drop);
        }
    }

    /// `envelope(for:)` — verbatim context envelope.
    fn envelope(&mut self, prompt: &str) -> String {
        let context = self
            .context_provider
            .as_ref()
            .map(|p| (p)())
            .unwrap_or_default();
        let mut parts: Vec<String> = vec![
            "<editor-context>".into(),
            "The user is working inside a native Linux LaTeX editor. The project root is the current working directory; use your file tools to inspect or modify project files when asked.".into(),
        ];
        if self.attach_active_document {
            if let Some(path) = &context.active_path {
                parts.push(format!(
                    "Active document (open in the editor right now): {path}"
                ));
                if let Some(text) = &context.active_text {
                    if !text.is_empty() {
                        let full = || format!("Current content of {path}:\n```\n{}\n```", bounded(text, 96_000));
                        parts.push(match self.context_sent.insert(format!("doc:{path}"), text.clone()) {
                            Some(old) if old == *text => format!(
                                "Content of {path}: unchanged since it was last attached; read the file if it is no longer in your context."
                            ),
                            Some(old) => match changed_lines(&old, text) {
                                Some((first, removed, lines)) => format!(
                                    "Changes to {path} since it was last attached: {removed} line(s) from line {first} were replaced with (read the file if its earlier content is no longer in your context):\n```\n{}\n```",
                                    bounded(&lines, 96_000)
                                ),
                                None => full(),
                            },
                            None => full(),
                        });
                    }
                }
            }
        }
        if let Some(selection) = &self.selection_attachment {
            if !selection.text.is_empty() {
                parts.push(format!(
                    "Text selected in {} (lines {}–{}):\n```\n{}\n```",
                    selection.path,
                    selection.start_line,
                    selection.end_line,
                    bounded(&selection.text, 16_000)
                ));
            }
        }
        if !context.project_files.is_empty() {
            let files = context.project_files.join(", ");
            if self.context_sent.insert("files".into(), files.clone()).as_ref() != Some(&files) {
                parts.push(format!("Project source files: {files}"));
            }
        }
        if let Some(pdf_data) = &context.pdf_data {
            let mut cache = self.pdf_text_cache.borrow_mut();
            if !cache.as_ref().map(|(data, _)| Arc::ptr_eq(data, pdf_data)).unwrap_or(false) {
                // Only the bounded text is sent, so only the first pages are read.
                let text = crate::pdf::extract_text(pdf_data, PDF_CONTEXT_BYTES)
                    .map(|text| bounded(&text, PDF_CONTEXT_BYTES));
                *cache = Some((pdf_data.clone(), text));
            }
            if let Some(pdf_text) = cache.as_ref().and_then(|(_, text)| text.as_ref()) {
                let sent_before = self.context_sent.insert("pdf".into(), pdf_text.clone()).as_ref() == Some(pdf_text);
                if !pdf_text.is_empty() && !sent_before {
                    let label = context
                        .pdf_path
                        .clone()
                        .unwrap_or_else(|| "the built PDF preview".into());
                    parts.push(format!(
                        "Text extracted from {label}:\n```\n{pdf_text}\n```"
                    ));
                }
            }
        }
        parts.push("</editor-context>".into());
        parts.push(String::new());
        parts.push(prompt.to_string());
        parts.join("\n")
    }

    /// `childEnvironment(executable:environment:)` — starts from the
    /// discovered toolchain environment (its PATH already carries the
    /// version-manager dirs), then adds the app-local pi home and the
    /// executable dir + TeX Live bins ahead of it. `pub(crate)` so the
    /// ghost-completion spawner inherits the identical environment.
    pub(crate) fn child_environment(
        executable: &Path,
        environment: &HashMap<String, String>,
    ) -> HashMap<String, String> {
        let mut environment = environment.clone();
        environment.insert(
            "PI_CODING_AGENT_DIR".into(),
            pi_paths::agent_directory().to_string_lossy().into_owned(),
        );
        let mut search: Vec<String> = Vec::new();
        if let Some(parent) = executable.parent().filter(|p| !p.as_os_str().is_empty()) {
            search.push(parent.to_string_lossy().into_owned());
        }
        search.extend(
            crate::model::texlive_bin_dirs()
                .iter()
                .map(|p| p.to_string_lossy().into_owned()),
        );
        if let Some(existing) = environment.get("PATH").cloned() {
            search.extend(
                std::env::split_paths(std::ffi::OsStr::new(&existing))
                    .filter(|d| !d.as_os_str().is_empty())
                    .map(|d| d.to_string_lossy().into_owned()),
            );
        }
        #[cfg(unix)]
        search.extend(
            ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
                .iter()
                .map(|s| s.to_string()),
        );
        let mut seen = std::collections::HashSet::new();
        let separator = if cfg!(windows) { ";" } else { ":" };
        let path = search
            .into_iter()
            .filter(|p| !p.is_empty() && seen.insert(p.clone()))
            .collect::<Vec<_>>()
            .join(separator);
        environment.insert("PATH".into(), path);
        environment
    }

    fn system_prompt_supplement() -> &'static str {
        "You are an expert LaTeX writing and research assistant inside Pitex, \
         an AI-accelerated LaTeX editor. When a user shows code, explain or fix \
         it concisely. Default to xelatex semantics. Prefer minimal, idiomatic \
         LaTeX — no unnecessary packages. When you reply with LaTeX, wrap \
         snippets in ```latex code fences so they paste cleanly. Use math mode \
         for equations even in short answers. Use Humanizer when the user asks \
         to write the phrases, sentences, or paragraphs. Use SciSpace when the \
         user asks to search and organize the papers. Use Latex Doctor when the \
         user asks about tex distributions. Use Latex Compile when the user \
         asks o build, render, regenerate, or compile a `.tex` file. Use Texlive \
         Runtime Installer when the user asks to install or repair LaTeX \
         support."
    }
}

impl Drop for AgentCoordinator {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The one region where `new` differs from `old`: its first line (1-based), how many old lines
/// it replaces, and its new text. None when that region is over half of `new`.
fn changed_lines(old: &str, new: &str) -> Option<(usize, usize, String)> {
    let old: Vec<&str> = old.split('\n').collect();
    let lines: Vec<&str> = new.split('\n').collect();
    let prefix = old.iter().zip(&lines).take_while(|(a, b)| a == b).count();
    let room = old.len().min(lines.len()) - prefix;
    let suffix = old.iter().rev().zip(lines.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
    let changed = lines[prefix..lines.len() - suffix].join("\n");
    (changed.len() * 2 <= new.len()).then_some((prefix + 1, old.len() - prefix - suffix, changed))
}

const PDF_CONTEXT_BYTES: usize = 48_000;

fn bounded(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) && end > 0 {
        end -= 1;
    }
    format!("{}\n…(truncated — read the file for the full content)", &text[..end])
}

fn tool_summary(name: &str, args: Option<&Map<String, Value>>) -> String {
    let Some(args) = args else { return String::new() };
    match name {
        "bash" => args
            .get("command")
            .and_then(|c| c.as_str())
            .map(|c| bounded(c, 2_000))
            .unwrap_or_default(),
        "read" | "edit" | "write" => args
            .get("path")
            .and_then(|p| p.as_str())
            .unwrap_or_default()
            .to_string(),
        "ls" | "find" | "grep" => args
            .get("path")
            .or_else(|| args.get("pattern"))
            .and_then(|p| p.as_str())
            .unwrap_or_default()
            .to_string(),
        _ => {
            if args.len() == 1 {
                if let Some(summary) = args.get("summary").and_then(|value| value.as_str()) {
                    return bounded(summary, 500);
                }
            }
            serde_json::to_string(args)
                .map(|s| bounded(&s, 500))
                .unwrap_or_default()
        }
    }
}

/// The first `keep` turns of `entries` (relative to the rows on screen) as a quote for a new chat.
pub fn quote_turns(entries: &[AgentTranscriptEntry], keep: usize, lang: &str) -> String {
    let mut prompts = 0;
    let mut lines = Vec::new();
    for entry in entries {
        if entry.role == TranscriptRole::User {
            if prompts == keep {
                break;
            }
            prompts += 1;
        }
        let who = match entry.role {
            TranscriptRole::User => crate::l10n::tr(lang, "assistant.fork.quote_you"),
            TranscriptRole::Assistant => crate::l10n::tr(lang, "assistant.fork.quote_assistant"),
            _ => continue,
        };
        if entry.text.trim().is_empty() {
            continue;
        }
        let body = entry.text.trim().lines().map(|line| format!("> {line}")).collect::<Vec<_>>().join("\n");
        lines.push(format!("> **{who}:**\n{body}"));
    }
    if lines.is_empty() {
        return String::new();
    }
    format!("{}\n\n{}", crate::l10n::tr(lang, "assistant.fork.quote_header"), lines.join("\n>\n"))
}

fn tool_result_text(result: Option<&Map<String, Value>>) -> Option<String> {
    let content = result?.get("content")?.as_array()?;
    let text = content
        .iter()
        .filter_map(|c| c.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

// ─── PiRuntimeInstaller (verbatim, minus the macOS .command script) ─────────

pub mod pi_installer {
    use super::{app_local_runtime_installed, is_executable, pi_paths, PiToolchain};
    use std::path::{Path, PathBuf};

    /// Matches `PiAgentProcess.packageName` — upstream moved the npm scope
    /// from @mariozechner to @earendil-works after 0.73.x; the legacy scope
    /// tops out at 0.73.1 so installs from it would 404.
    pub const PACKAGE_NAME: &str = "@earendil-works/pi-coding-agent";
    /// 1.5.2 keeps the RPC surface (`get_state`, `set_thinking_level`,
    /// `get_session_stats`, `get_commands`, `set_model`). RPC types, JSON
    /// events, and the JSONL codec match 1.4.0. The package depends on
    /// pi-codemode 1.5.2 exactly. The Node requirement is unchanged
    /// (`>=22.19.0`).
    pub const DESIRED_VERSION: &str = "1.5.2";
    static INSTALL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub fn installation_in_progress() -> bool {
        INSTALL_LOCK.try_lock().is_err()
    }

    /// Every window shares one `runtime_directory`, and an install renames
    /// it aside and puts a new one in place, so two at once would wreck
    /// each other's. This lock, on a file beside it, lets one window install
    /// at a time. `None`: another window holds it.
    fn claim_runtime() -> Result<Option<std::fs::File>, String> {
        let lock = pi_paths::runtime_directory().with_file_name("pi-runtime.install.lock");
        if let Some(parent) = lock.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        document_session_core::try_lock_file(&lock, true).map_err(|e| e.to_string())
    }

    /// `InstallError.runtimeMissing` — shared with `PiToolchain.launch`.
    pub const RUNTIME_MISSING: &str =
        "Pitex Agent's JavaScript runtime is not installed yet. Click Install Pitex Agent in the Assistant or in Settings → AI.";

    /// Read package metadata without executing an `env node` launcher —
    /// walks up from the resolved launcher to `runtimeDirectory` looking for
    /// the package's own `package.json`.
    pub fn installed_version() -> Option<String> {
        let executable = pi_paths::runtime_executable();
        let resolved = executable.canonicalize().unwrap_or(executable);
        let mut directory = resolved.parent()?.to_path_buf();
        while directory.as_path() != Path::new("/") {
            let package = directory.join("package.json");
            if let Ok(data) = std::fs::read(&package) {
                if let Ok(object) = serde_json::from_slice::<serde_json::Value>(&data) {
                    let name = object.get("name").and_then(|n| n.as_str());
                    let version = object.get("version").and_then(|v| v.as_str());
                    if let (Some(name), Some(version)) = (name, version) {
                        if name == PACKAGE_NAME || name == "@mariozechner/pi-coding-agent" {
                            return Some(version.to_string());
                        }
                    }
                }
            }
            if directory == pi_paths::runtime_directory() || !directory.pop() {
                break;
            }
        }
        None
    }

    /// `isOlder(_:than:)` — semver-ish component compare. Pre-release
    /// suffixes ("0.85.1-beta") contribute their leading digits, not 0.
    pub fn is_older(installed: &str, desired: &str) -> bool {
        fn component(part: &str) -> u64 {
            let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse().unwrap_or(0)
        }
        let lhs: Vec<u64> = installed.split('.').map(component).collect();
        let rhs: Vec<u64> = desired.split('.').map(component).collect();
        for i in 0..lhs.len().max(rhs.len()) {
            let l = lhs.get(i).copied().unwrap_or(0);
            let r = rhs.get(i).copied().unwrap_or(0);
            if l != r {
                return l < r;
            }
        }
        false
    }

    /// `ensureInstalled` — install when missing or older than desired.
    /// Returns the npm output on failure for the settings pane.
    pub fn ensure_installed() -> Result<Option<String>, String> {
        // A second caller (the Install button during the launch-time
        // install, another window's launch) waits for the running install
        // instead of failing.
        drop(INSTALL_LOCK.lock());
        while matches!(claim_runtime(), Ok(None)) {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let needs_install = if !app_local_runtime_installed() {
            true
        } else if let Some(installed) = installed_version() {
            is_older(&installed, DESIRED_VERSION)
        } else {
            false
        };
        if needs_install {
            install()?;
        }
        let _ = install_bundled_skills();
        Ok(None)
    }

    /// Settings' Install and Reinstall rows: the pinned version is installed
    /// even over a current one, so a damaged runtime can be repaired.
    /// Returns the installed version.
    pub fn reinstall() -> Result<String, String> {
        install()?;
        let _ = install_bundled_skills();
        Ok(installed_version().unwrap_or_else(|| DESIRED_VERSION.into()))
    }

    /// `install(toolchain:)` — both package managers install locally; no
    /// global packages or provider credentials are changed. The launcher is
    /// published only after a `--version` smoke check succeeds.
    pub fn install() -> Result<(), String> {
        install_managed(false, None).map(|_| ())
    }

    /// Explicit user update: resolve the registry's stable latest tag.
    pub fn update() -> Result<String, String> {
        install_managed(true, None)
    }

    pub fn update_with_tools(tools: &PiToolchain) -> Result<String, String> {
        install_managed(true, Some(tools))
    }

    pub fn install_with_tools(tools: &PiToolchain) -> Result<(), String> {
        install_managed(false, Some(tools)).map(|_| ())
    }

    fn install_managed(latest: bool, tools: Option<&PiToolchain>) -> Result<String, String> {
        let _guard = INSTALL_LOCK.try_lock()
            .map_err(|_| "An agent installation is already in progress.".to_string())?;
        let _runtime = claim_runtime()?
            .ok_or_else(|| "Another window is already installing Pitex Agent.".to_string())?;
        let discovered;
        let tools = match tools {
            Some(tools) => tools,
            None => {
                discovered = PiToolchain::discover(super::utf8_env_vars(),
                    &dirs::home_dir().unwrap_or_default(), &PiToolchain::SYSTEM_DIRECTORIES);
                &discovered
            }
        };
        let with_node;
        let tools = if tools.bun.is_none() && tools.npm_command(&[]).is_none() {
            install_pinned_node()?;
            with_node = PiToolchain::discover(super::utf8_env_vars(),
                &dirs::home_dir().unwrap_or_default(), &PiToolchain::SYSTEM_DIRECTORIES);
            &with_node
        } else {
            tools
        };
        let runtime = pi_paths::runtime_directory();
        let backup = runtime.with_file_name(format!("pi-runtime-backup-{}", crate::model::uuid_v4()));
        let backed_up = runtime.exists();
        if backed_up { std::fs::rename(&runtime, &backup).map_err(|e| e.to_string())?; }
        let result = install_package(tools, if latest { "latest" } else { DESIRED_VERSION })
            .and_then(|_| installed_version().or_else(|| (!latest).then(|| DESIRED_VERSION.into()))
                .ok_or_else(|| "The installed agent version could not be verified.".to_string()));
        if let Err(error) = result {
            if backed_up || latest {
                let restore = (|| -> std::io::Result<()> {
                    if runtime.exists() { std::fs::remove_dir_all(&runtime)?; }
                    if backed_up { std::fs::rename(&backup, &runtime)?; }
                    Ok(())
                })();
                if let Err(restore_error) = restore {
                    return Err(format!("{error} Previous runtime preserved at {}; restore failed: {restore_error}", backup.display()));
                }
            }
            return Err(error);
        }
        if backed_up { let _ = std::fs::remove_dir_all(backup); }
        result
    }

    fn install_package(tools: &PiToolchain, version: &str) -> Result<(), String> {
        let runtime = pi_paths::runtime_directory();
        let spec = format!("{PACKAGE_NAME}@{version}");
        let runtime_str = runtime
            .to_str()
            .ok_or_else(|| {
                format!(
                    "Pitex cannot install into {} because its name is not valid UTF-8.",
                    runtime.display()
                )
            })?
            .to_owned();
        // npm is a real fallback even when bun exists: `bun add` can exit 0
        // while laying down nothing (stale tree it won't re-extract, corrupt
        // cache, a `bun` that isn't bun, a registry mirror serving a stub).
        let mut attempts: Vec<(&str, PathBuf, Vec<String>)> = Vec::new();
        if let Some(bun) = &tools.bun {
            attempts.push((
                "bun",
                bun.clone(),
                vec![
                    "add".into(),
                    "--cwd".into(),
                    runtime_str.clone(),
                    "--force".into(),
                    "--linker".into(),
                    "hoisted".into(),
                    "--no-cache".into(),
                    "--ignore-scripts".into(),
                    "--exact".into(),
                    spec.clone(),
                ],
            ));
        }
        if let Some((npm_exe, npm_args)) = tools.npm_command(&[
            "install".into(),
            "--prefix".into(),
            runtime_str.clone(),
            "--save-exact".into(),
            "--prefer-online".into(),
            "--ignore-scripts".into(),
            "--no-audit".into(),
            "--no-fund".into(),
            spec.clone(),
        ]) {
            attempts.push(("npm", npm_exe.clone(), npm_args.clone()));
            let mut pinned = npm_args;
            pinned.extend(["--registry".into(), "https://registry.npmjs.org".into()]);
            attempts.push(("npm+npmjs", npm_exe, pinned));
        }
        if attempts.is_empty() {
            return Err(RUNTIME_MISSING.into());
        }
        std::fs::create_dir_all(&runtime).map_err(|e| e.to_string())?;
        // Ok(()) when the installed CLI runs `--version` cleanly.
        let smoke_check = |entry: &Path| -> Result<(), String> {
            let (check_exe, check_args) = tools.launch(entry, &["--version".into()])?;
            let check = run_install(&check_exe, &check_args, &tools.environment, &runtime, 15)?;
            if check.termination != (build_core::ProcessTermination::Exited { code: 0 })
                || check.stop_reason != build_core::ProcessStopReason::Completed
            {
                return Err(tail(&String::from_utf8_lossy(&check.standard_error), 2_000));
            }
            Ok(())
        };
        // Every attempt gets a clean slate — including package.json, whose
        // leftover state (e.g. workspaces) can redirect where files land.
        let mut entry: Option<PathBuf> = None;
        let mut failures: Vec<String> = Vec::new();
        for (name, executable, arguments) in &attempts {
            if entry.is_some() {
                break;
            }
            let _ = std::fs::remove_dir_all(runtime.join("node_modules"));
            for file in ["bun.lock", "bun.lockb", "package-lock.json", "package.json"] {
                let _ = std::fs::remove_file(runtime.join(file));
            }
            let result = match run_install(executable, arguments, &tools.environment, &runtime, 300) {
                Ok(result) => result,
                Err(error) => {
                    failures.push(format!("{name}: {error}"));
                    continue;
                }
            };
            let output = format!(
                "{}{}",
                String::from_utf8_lossy(&result.standard_output),
                String::from_utf8_lossy(&result.standard_error)
            );
            if result.stop_reason == build_core::ProcessStopReason::Completed
                && result.termination == (build_core::ProcessTermination::Exited { code: 0 })
            {
                if let Some(found) = installed_entry(&runtime) {
                    match smoke_check(&found) {
                        Ok(()) => entry = Some(found),
                        Err(e) => failures.push(format!("{name}: {e}")),
                    }
                } else {
                    failures.push(format!(
                        "{name}: no CLI entry point — output: {}",
                        tail(&output, 1_000)
                    ));
                }
            } else {
                failures.push(format!("{name}: {}", tail(&output, 1_000)));
            }
        }
        let Some(entry) = entry else {
            return Err(format!("Pitex Agent install failed: {}", failures.join("; ")));
        };
        // Rename a new symlink over the old one atomically, leaving an
        // existing legacy package's CLI and running agent processes
        // untouched. On Windows `runtime_executable` IS the package entry
        // (`symlink` needs a privilege Windows users rarely hold), so there
        // is no launcher to publish and `entry` is only the success check.
        #[cfg(not(unix))]
        {
            let _ = entry;
        }
        #[cfg(unix)]
        {
            let launcher_dir = pi_paths::runtime_executable()
                .parent()
                .map(|p| p.to_path_buf())
                .ok_or_else(|| "The agent launcher directory is invalid.".to_string())?;
            std::fs::create_dir_all(&launcher_dir).map_err(|e| e.to_string())?;
            let temporary = launcher_dir.join(crate::model::uuid_v4());
            std::os::unix::fs::symlink(&entry, &temporary).map_err(|e| e.to_string())?;
            if let Err(e) = std::fs::rename(&temporary, pi_paths::runtime_executable()) {
                let _ = std::fs::remove_file(&temporary);
                return Err(format!("The agent launcher could not be updated: {e}"));
            }
        }
        install_bundled_skills()
    }

    /// Keep in step with `PinnedNode` in Mac/Sources/Features/PiAgentProcess.swift.
    pub const PINNED_NODE_VERSION: &str = "24.22.2";
    /// (platform, archive, SHA-256) from nodejs.org/dist/v24.22.2/SHASUMS256.txt.asc
    /// (release-key signed).
    const PINNED_NODE: [(&str, &str, &str); 4] = [
        ("linux-x64", "tar.gz", "361718c444e49af2ca5a110c83ba6a8901143f23ab285ebbef0341f391f482a9"),
        ("linux-arm64", "tar.gz", "95c264150aceb7f3437a29fd6984924f5f8d1511ea3cbd6c508b83f6c555dae2"),
        ("win-x64", "zip", "ca1bff5d8ead13c9f2ea404a176db46bd430704d5b5113734049fa365e7799e2"),
        ("win-arm64", "zip", "f47968c213105077f64c6510f007632c0ca2574802a0b5067c327c49abe1c468"),
    ];

    /// Neither Bun nor Node was found: download the pinned Node.js, verify
    /// its SHA-256, unpack it next to pi-runtime, then swap it in.
    fn install_pinned_node() -> Result<(), String> {
        let arch = match std::env::consts::ARCH { "x86_64" => "x64", "aarch64" => "arm64", other => other };
        let platform = format!("{}-{arch}", if cfg!(windows) { "win" } else { "linux" });
        let Some((_, extension, expected)) = PINNED_NODE.iter().find(|(p, ..)| *p == platform) else {
            return Err(format!("Pitex has no Node.js build for {platform}. Install Bun or Node.js, then retry."));
        };
        let name = format!("node-v{PINNED_NODE_VERSION}-{platform}");
        let target = pi_paths::pinned_node_directory();
        let staging = target.with_file_name(format!("node-staging-{}", crate::model::uuid_v4()));
        std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
        let result = (|| {
            let archive = staging.join(format!("{name}.{extension}"));
            let url = format!("https://nodejs.org/dist/v{PINNED_NODE_VERSION}/{name}.{extension}");
            let (Some(archive_text), Some(staging_text)) = (archive.to_str(), staging.to_str())
            else {
                return Err(format!(
                    "Pitex cannot install Node.js into {} because its name is not valid UTF-8.",
                    staging.display()
                ));
            };
            crate::update::curl(&["-fsSL", "-o", archive_text, &url], 600)
                .map_err(|e| format!("Node.js could not be downloaded from nodejs.org: {e}"))?;
            let data = std::fs::read(&archive).map_err(|e| e.to_string())?;
            if hex(&tex_domain::sha256(&data)) != *expected {
                return Err("The Node.js download did not match its pinned checksum, so it was not installed.".to_string());
            }
            // Windows' own bsdtar reads .zip; Git for Windows' GNU tar on PATH would not.
            let tar = if cfg!(windows) {
                format!("{}\\System32\\tar.exe", std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()))
            } else {
                "tar".into()
            };
            let unpack = run_install(Path::new(&tar),
                &["-xf".into(), archive_text.into(), "-C".into(), staging_text.into()],
                &std::collections::HashMap::new(), &staging, 300)?;
            let unpacked = staging.join(&name);
            let node = if cfg!(windows) { unpacked.join("node.exe") } else { unpacked.join("bin/node") };
            if unpack.termination != (build_core::ProcessTermination::Exited { code: 0 }) || !node.is_file() {
                return Err(format!("Node.js could not be unpacked: {}",
                    tail(&String::from_utf8_lossy(&unpack.standard_error), 1_000)));
            }
            // C headers are only for native addons, which the install skips (--ignore-scripts).
            let _ = std::fs::remove_dir_all(unpacked.join("include"));
            replace_managed_node_dir(&unpacked, &target)
        })();
        let _ = std::fs::remove_dir_all(&staging);
        result
    }

    pub(super) const PINNED_NODE_MARKER: &str = ".pitex-managed-node";

    /// Marks `unpacked` as Pitex-owned and moves it into `target`. Refuses to
    /// delete any pre-existing `target` that does not carry Pitex's ownership
    /// marker so an unrelated user directory can never be wiped out.
    pub(super) fn replace_managed_node_dir(unpacked: &Path, target: &Path) -> Result<(), String> {
        std::fs::write(unpacked.join(PINNED_NODE_MARKER), format!("{PINNED_NODE_VERSION}\n"))
            .map_err(|e| e.to_string())?;
        if target.exists() {
            if !target.join(PINNED_NODE_MARKER).is_file() {
                return Err(format!(
                    "Refusing to replace {} because it was not created by Pitex.",
                    target.display()
                ));
            }
            std::fs::remove_dir_all(target).map_err(|e| e.to_string())?;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::rename(unpacked, target).map_err(|e| e.to_string())
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The installed package's CLI entry — prefers the unbundled
    /// `dist/cli.js` (see `launch`), falls back to the declared `bin`.
    fn installed_entry(runtime: &Path) -> Option<PathBuf> {
        let dist = runtime.join(format!("node_modules/{PACKAGE_NAME}/dist"));
        ["cli.js", "bundle/cli.js"]
            .iter()
            .map(|name| dist.join(name))
            .find(|path| path.is_file())
    }

    /// `ProcessRunner.run` wrapper that keeps stdout+stderr for the error
    /// path (unlike `run_probe` which discards them).
    fn run_install(
        executable: &Path,
        arguments: &[String],
        environment: &std::collections::HashMap<String, String>,
        cwd: &Path,
        timeout_secs: u64,
    ) -> Result<build_core::ProcessResult, String> {
        // A lossy name could run a sibling executable, or in a sibling folder.
        let executable = executable.to_str().ok_or_else(|| {
            format!(
                "Pitex cannot run {} because its name is not valid UTF-8.",
                executable.display()
            )
        })?;
        let plan = build_core::DirectCommandPlan::new(
            executable,
            arguments.to_vec(),
            build_core::WorkingDirectoryPolicy::ProjectRoot,
            build_core::EnvironmentPolicy::Inherit {
                overrides: environment.clone(),
            },
        )
        .map_err(|error| format!("The install command is invalid: {error}"))?;
        build_core::ProcessRunner::default()
            .run(
                &plan,
                cwd,
                None,
                Some(std::time::Duration::from_secs(timeout_secs)),
                None,
                None,
            )
            .map_err(|error| format!("The install command could not be started: {error}"))
    }

    pub(super) const BUNDLED_SKILL_MANIFEST: &str = ".pitex-bundled-manifest.json";
    pub(super) const BUNDLED_SKILL_LEGACY_MARKER: &str = ".pitex-bundled-skill";

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum BundledEntryKind {
        Missing,
        Regular { mode: Option<u32> },
        Directory,
        Other,
    }

    struct BundledFile {
        source_path: PathBuf,
        mode: Option<u32>,
    }

    #[cfg(windows)]
    fn is_reparse_point(metadata: &std::fs::Metadata) -> bool {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }

    #[cfg(not(windows))]
    fn is_reparse_point(_metadata: &std::fs::Metadata) -> bool {
        false
    }

    fn bundled_entry_kind(path: &Path) -> BundledEntryKind {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return BundledEntryKind::Missing;
            }
            Err(_) => return BundledEntryKind::Other,
        };
        let file_type = meta.file_type();
        if file_type.is_symlink() || is_reparse_point(&meta) {
            return BundledEntryKind::Other;
        }
        if file_type.is_file() {
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                Some(meta.permissions().mode())
            };
            #[cfg(not(unix))]
            let mode = None;
            BundledEntryKind::Regular { mode }
        } else if file_type.is_dir() {
            BundledEntryKind::Directory
        } else {
            BundledEntryKind::Other
        }
    }

    fn is_regular_bundled_file(path: &Path) -> bool {
        matches!(bundled_entry_kind(path), BundledEntryKind::Regular { .. })
    }

    pub(super) fn safe_relative_components(relative_path: &str) -> Option<Vec<&str>> {
        if relative_path.is_empty()
            || relative_path.contains('\0')
            || relative_path.contains('\\')
            || relative_path.starts_with('/')
        {
            return None;
        }
        let parts: Vec<&str> = relative_path.split('/').collect();
        if parts.is_empty() {
            return None;
        }
        for &part in &parts {
            if part.is_empty() || part == "." || part == ".." {
                return None;
            }
            let bytes = part.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                return None;
            }
        }
        let mut parsed = 0usize;
        for component in Path::new(relative_path).components() {
            match component {
                std::path::Component::Normal(segment) => {
                    if parts.get(parsed).copied() != segment.to_str() {
                        return None;
                    }
                    parsed += 1;
                }
                _ => return None,
            }
        }
        if parsed != parts.len() {
            return None;
        }
        if parts.len() == 1
            && (parts[0] == BUNDLED_SKILL_MANIFEST || parts[0] == BUNDLED_SKILL_LEGACY_MARKER)
        {
            return None;
        }
        Some(parts)
    }

    fn resolved_bundled_path(root: &Path, components: &[&str]) -> PathBuf {
        let mut path = root.to_path_buf();
        for component in components {
            path.push(component);
        }
        path
    }

    fn has_safe_ancestors(root: &Path, components: &[&str], require_existing: bool) -> bool {
        if bundled_entry_kind(root) != BundledEntryKind::Directory {
            return false;
        }
        let mut current = root.to_path_buf();
        for &component in &components[..components.len().saturating_sub(1)] {
            current.push(component);
            match bundled_entry_kind(&current) {
                BundledEntryKind::Directory => continue,
                BundledEntryKind::Missing => {
                    if require_existing {
                        return false;
                    }
                }
                BundledEntryKind::Regular { .. } | BundledEntryKind::Other => return false,
            }
        }
        true
    }

    fn ensure_safe_parent_dirs(root: &Path, components: &[&str]) -> std::io::Result<bool> {
        if bundled_entry_kind(root) != BundledEntryKind::Directory {
            return Ok(false);
        }
        let mut current = root.to_path_buf();
        for &component in &components[..components.len().saturating_sub(1)] {
            current.push(component);
            match bundled_entry_kind(&current) {
                BundledEntryKind::Directory => continue,
                BundledEntryKind::Missing => match std::fs::create_dir(&current) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        if bundled_entry_kind(&current) != BundledEntryKind::Directory {
                            return Ok(false);
                        }
                    }
                    Err(err) => return Err(err),
                },
                BundledEntryKind::Regular { .. } | BundledEntryKind::Other => return Ok(false),
            }
        }
        Ok(true)
    }

    fn write_bundled_file_atomically(
        destination: &Path,
        bytes: &[u8],
        source_mode: Option<u32>,
    ) -> std::io::Result<()> {
        use std::io::Write as _;
        static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

        let parent = destination.parent().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent directory")
        })?;
        if bundled_entry_kind(parent) != BundledEntryKind::Directory {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "parent directory is not a regular directory",
            ));
        }

        let pid = std::process::id();
        let mut created = None;
        for _ in 0..16 {
            let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let candidate = parent.join(format!(".pitex-skill-tmp-{pid}-{seq}"));
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => {
                    created = Some((candidate, file));
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        let (temp_path, mut file) = created.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "could not allocate temporary file",
            )
        })?;

        let write_result = file.write_all(bytes);
        drop(file);
        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&temp_path);
            return Err(err);
        }

        #[cfg(unix)]
        if let Some(mode) = source_mode {
            if (mode & 0o111) != 0 {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &temp_path,
                    std::fs::Permissions::from_mode((mode & 0o777) | 0o200),
                );
            }
        }
        #[cfg(not(unix))]
        let _ = source_mode;

        let rename_result = match std::fs::rename(&temp_path, destination) {
            Ok(()) => Ok(()),
            #[cfg(windows)]
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                if is_regular_bundled_file(destination) {
                    if let Ok(meta) = std::fs::symlink_metadata(destination) {
                        let mut perms = meta.permissions();
                        if perms.readonly() {
                            perms.set_readonly(false);
                            let _ = std::fs::set_permissions(destination, perms);
                            std::fs::rename(&temp_path, destination)
                        } else {
                            Err(err)
                        }
                    } else {
                        Err(err)
                    }
                } else {
                    Err(err)
                }
            }
            Err(err) => Err(err),
        };
        if let Err(err) = rename_result {
            let _ = std::fs::remove_file(&temp_path);
            return Err(err);
        }
        Ok(())
    }

    fn read_bundled_manifest(path: &Path) -> std::collections::BTreeMap<String, String> {
        if !is_regular_bundled_file(path) {
            return std::collections::BTreeMap::new();
        }
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn prune_empty_parents(root: &Path, components: &[&str]) {
        if components.len() <= 1 {
            return;
        }
        for depth in (1..components.len()).rev() {
            let dir = resolved_bundled_path(root, &components[..depth]);
            if bundled_entry_kind(&dir) != BundledEntryKind::Directory {
                break;
            }
            if std::fs::remove_dir(&dir).is_err() {
                break;
            }
        }
    }

    /// Sync bundled skills into the agent skills dir without deleting user
    /// additions, clobbering user-owned skills, or following symlinks.
    pub fn install_bundled_skills() -> Result<(), String> {
        let Some(bundled) = bundled_skills_directory() else { return Ok(()) };
        let destination = pi_paths::skills_directory();
        install_bundled_skills_from(&bundled, &destination)
    }

    pub(super) fn install_bundled_skills_from(
        bundled: &Path,
        destination: &Path,
    ) -> Result<(), String> {
        match bundled_entry_kind(destination) {
            BundledEntryKind::Directory => {}
            BundledEntryKind::Missing => {
                std::fs::create_dir_all(destination).map_err(|e| e.to_string())?;
                if bundled_entry_kind(destination) != BundledEntryKind::Directory {
                    return Ok(());
                }
            }
            BundledEntryKind::Regular { .. } | BundledEntryKind::Other => return Ok(()),
        }

        let mut entries = Vec::<(String, PathBuf)>::new();
        for entry in std::fs::read_dir(bundled).map_err(|e| e.to_string())? {
            let Ok(entry) = entry else { continue };
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.starts_with('.') || safe_relative_components(&name).is_none() {
                continue;
            }
            entries.push((name, entry.path()));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        for (name, source) in entries {
            if bundled_entry_kind(&source) != BundledEntryKind::Directory {
                continue;
            }
            let target = destination.join(&name);
            match bundled_entry_kind(&target) {
                BundledEntryKind::Missing => {
                    sync_bundled_skill(&source, &target).map_err(|e| e.to_string())?;
                }
                BundledEntryKind::Directory => {
                    let is_managed = is_regular_bundled_file(&target.join(BUNDLED_SKILL_MANIFEST))
                        || is_regular_bundled_file(&target.join(BUNDLED_SKILL_LEGACY_MARKER));
                    if !is_managed {
                        continue;
                    }
                    sync_bundled_skill(&source, &target).map_err(|e| e.to_string())?;
                }
                BundledEntryKind::Regular { .. } | BundledEntryKind::Other => continue,
            }
        }
        Ok(())
    }

    fn sync_bundled_skill(from: &Path, to: &Path) -> std::io::Result<()> {
        let mut bundled_files = std::collections::BTreeMap::<String, BundledFile>::new();
        collect_relative_files(from, "", &mut bundled_files)?;

        match bundled_entry_kind(to) {
            BundledEntryKind::Missing => {
                match std::fs::create_dir(to) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        let is_managed = bundled_entry_kind(to) == BundledEntryKind::Directory
                            && (is_regular_bundled_file(&to.join(BUNDLED_SKILL_MANIFEST))
                                || is_regular_bundled_file(&to.join(BUNDLED_SKILL_LEGACY_MARKER)));
                        if !is_managed {
                            return Ok(());
                        }
                    }
                    Err(err) => return Err(err),
                }
                if bundled_entry_kind(to) != BundledEntryKind::Directory {
                    return Ok(());
                }
            }
            BundledEntryKind::Directory => {}
            BundledEntryKind::Regular { .. } | BundledEntryKind::Other => return Ok(()),
        }

        let manifest_path = to.join(BUNDLED_SKILL_MANIFEST);
        let prev_manifest = read_bundled_manifest(&manifest_path);
        let mut new_manifest = std::collections::BTreeMap::<String, String>::new();

        for (rel, bundled) in &bundled_files {
            let Some(components) = safe_relative_components(rel) else {
                continue;
            };
            let src_bytes = std::fs::read(&bundled.source_path)?;
            let src_hash = hex(&tex_domain::sha256(&src_bytes));
            if !has_safe_ancestors(to, &components, false) {
                continue;
            }
            let dest_path = resolved_bundled_path(to, &components);
            match bundled_entry_kind(&dest_path) {
                BundledEntryKind::Missing => {
                    let written = ensure_safe_parent_dirs(to, &components).and_then(|safe| {
                        if !safe {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "unsafe parent directory",
                            ));
                        }
                        write_bundled_file_atomically(&dest_path, &src_bytes, bundled.mode)
                    });
                    if written.is_ok() {
                        new_manifest.insert(rel.clone(), src_hash);
                    }
                }
                BundledEntryKind::Regular { .. } => {
                    let Ok(dest_bytes) = std::fs::read(&dest_path) else {
                        if let Some(prev_hash) = prev_manifest.get(rel) {
                            new_manifest.insert(rel.clone(), prev_hash.clone());
                        }
                        continue;
                    };
                    let dest_hash = hex(&tex_domain::sha256(&dest_bytes));
                    if dest_hash == src_hash {
                        new_manifest.insert(rel.clone(), src_hash);
                    } else if prev_manifest.get(rel).is_some_and(|h| h == &dest_hash) {
                        if write_bundled_file_atomically(&dest_path, &src_bytes, bundled.mode).is_ok() {
                            new_manifest.insert(rel.clone(), src_hash);
                        } else {
                            new_manifest.insert(rel.clone(), dest_hash);
                        }
                    }
                }
                BundledEntryKind::Directory | BundledEntryKind::Other => continue,
            }
        }

        // Remove obsolete bundled files only if unmodified and safely inside `to`.
        for (rel, old_hash) in &prev_manifest {
            if bundled_files.contains_key(rel) {
                continue;
            }
            let Some(components) = safe_relative_components(rel) else {
                continue;
            };
            if !has_safe_ancestors(to, &components, true) {
                continue;
            }
            let obsolete = resolved_bundled_path(to, &components);
            if !is_regular_bundled_file(&obsolete) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&obsolete) else {
                continue;
            };
            if hex(&tex_domain::sha256(&bytes)) != *old_hash {
                continue;
            }
            match std::fs::remove_file(&obsolete) {
                Ok(()) => prune_empty_parents(to, &components),
                Err(_) => {
                    new_manifest.insert(rel.clone(), old_hash.clone());
                }
            }
        }

        let can_write_manifest = matches!(
            bundled_entry_kind(&manifest_path),
            BundledEntryKind::Missing | BundledEntryKind::Regular { .. }
        );
        if can_write_manifest {
            if let Ok(json) = serde_json::to_vec_pretty(&new_manifest) {
                if write_bundled_file_atomically(&manifest_path, &json, None).is_ok() {
                    let legacy_path = to.join(BUNDLED_SKILL_LEGACY_MARKER);
                    if is_regular_bundled_file(&legacy_path) {
                        let _ = std::fs::remove_file(&legacy_path);
                    }
                }
            }
        }
        Ok(())
    }

    fn collect_relative_files(
        dir: &Path,
        prefix: &str,
        out: &mut std::collections::BTreeMap<String, BundledFile>,
    ) -> std::io::Result<()> {
        let mut entries = Vec::<(String, PathBuf)>::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name == BUNDLED_SKILL_MANIFEST || name == BUNDLED_SKILL_LEGACY_MARKER {
                continue;
            }
            entries.push((name, entry.path()));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        for (name, path) in entries {
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            match bundled_entry_kind(&path) {
                BundledEntryKind::Directory => {
                    if safe_relative_components(&rel).is_some() {
                        collect_relative_files(&path, &rel, out)?;
                    }
                }
                BundledEntryKind::Regular { mode } => {
                    if safe_relative_components(&rel).is_some() {
                        out.insert(
                            rel,
                            BundledFile {
                                source_path: path,
                                mode,
                            },
                        );
                    }
                }
                BundledEntryKind::Missing | BundledEntryKind::Other => continue,
            }
        }
        Ok(())
    }

    /// `pi install <source>` — install a skill (npm package, git URL, or
    /// local path) into the app-local agent dir. Runs through the same
    /// toolchain discovery + `launch` routing as the agent itself so
    /// Bun/Node shims resolve; `PI_CODING_AGENT_DIR` pins the install to
    /// `pi_paths::agent_directory()`. Blocking — call off the UI thread.
    pub fn install_skill(source: &str) -> Result<(), String> {
        let executable = pi_paths::runtime_executable();
        if !is_executable(&executable) {
            return Err("Pitex Agent is not installed yet.".into());
        }
        let tools = PiToolchain::discover(
            super::utf8_env_vars(),
            &dirs::home_dir().unwrap_or_default(),
            &PiToolchain::SYSTEM_DIRECTORIES,
        );
        let (exe, args) = tools.launch(&executable, &["install".into(), source.into()])?;
        let mut environment = tools.environment.clone();
        environment.insert(
            "PI_CODING_AGENT_DIR".into(),
            pi_paths::agent_directory().to_string_lossy().into_owned(),
        );
        let cwd = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let result = run_install(&exe, &args, &environment, &cwd, 300)?;
        if result.stop_reason != build_core::ProcessStopReason::Completed
            || result.termination != (build_core::ProcessTermination::Exited { code: 0 })
        {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&result.standard_output),
                String::from_utf8_lossy(&result.standard_error)
            );
            return Err(tail(&text, 2_000));
        }
        Ok(())
    }

    /// The skills shipped with the app — resolved next to the executable or
    /// under the crate's Resources dir in development.
    fn bundled_skills_directory() -> Option<PathBuf> {
        if let Ok(exe) = std::env::current_exe() {
            for rel in [
                format!("../share/{}/PitexAgent/skills", crate::identity::current().linux_share_dir_name),
                format!("../../share/{}/PitexAgent/skills", crate::identity::current().linux_share_dir_name),
            ] {
                let candidate = exe.parent()?.join(rel);
                if candidate.is_dir() {
                    return Some(candidate);
                }
            }
        }
        let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../Mac/Resources/PitexAgent/skills");
        if dev.is_dir() {
            return Some(dev);
        }
        None
    }

    /// POSIX single-quote escaping — `quoted(_:)` in the Swift original.
    /// Safe for embedding any path in a shell command line.
    pub fn shell_quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\\''"))
    }

    /// `openAuthenticationInTerminal`/`authenticationScript` equivalent:
    /// writes a login/logout shell script the settings pane hands to the
    /// terminal surface — the embedded VTE on modern builds, an external
    /// terminal emulator on the Ubuntu 22.04 build (no VTE-GTK4 there). The
    /// toolchain is discovered here so the script exports the same PATH and
    /// runs through Bun/Node when the launcher is a JavaScript entry point.
    pub fn authentication_script(logout: bool) -> Result<PathBuf, String> {
        let executable = pi_paths::runtime_executable();
        if !is_executable(&executable) {
            return Err("Pitex Agent is not installed yet.".into());
        }
        std::fs::create_dir_all(pi_paths::agent_directory()).map_err(|e| e.to_string())?;
        let tools = PiToolchain::discover(
            super::utf8_env_vars(),
            &dirs::home_dir().unwrap_or_default(),
            &PiToolchain::SYSTEM_DIRECTORIES,
        );
        let launch = tools.launch(&executable, &[])?;
        let action = if logout { "Logout" } else { "Login" };
        let command = if logout { "/logout" } else { "/login" };
        write_authentication_script(&tools, &launch, action, command)
    }

    /// POSIX single-quote escaping — `quoted(_:)` in the Swift original.
    /// Safe for embedding any path in a shell command line.
    #[cfg(unix)]
    fn write_authentication_script(
        tools: &PiToolchain,
        launch: &(PathBuf, Vec<String>),
        action: &str,
        command: &str,
    ) -> Result<PathBuf, String> {
        let launch_command = std::iter::once(launch.0.to_string_lossy().into_owned())
            .chain(launch.1.iter().cloned())
            .map(|part| shell_quote(&part))
            .collect::<Vec<_>>()
            .join(" ");
        let script_path = pi_paths::agent_directory().join(format!("Pitex Agent {action}.sh"));
        // util-linux `script` needs `-c` for the command — the BSD positional
        // form used on macOS does not exist on Ubuntu 24.04.
        let script = format!(
            "#!/bin/bash\nexport PI_CODING_AGENT_DIR={}\nexport PATH={}\necho \"Pitex Agent {action} — pick a provider.\"\necho \"If the provider list does not open on its own, type {command} and press Return.\"\ntrap 'stty sane' EXIT\nstty -icanon -echo min 1 time 0\n( sleep 3; printf '{command}\\r'; cat ) | script -q -c {} /dev/null\n",
            shell_quote(&pi_paths::agent_directory().to_string_lossy()),
            shell_quote(tools.environment.get("PATH").map(String::as_str).unwrap_or("/usr/bin:/bin")),
            shell_quote(&launch_command)
        );
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&script_path, script).map_err(|e| e.to_string())?;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
        Ok(script_path)
    }

    /// Builds the Windows `.bat` sign-in script with `chcp 65001 >nul` so
    /// UTF-8 paths (e.g. non-ASCII user names) are decoded correctly by `cmd`
    /// and keeps the banner text pure ASCII.
    #[allow(dead_code)]
    pub(super) fn format_windows_authentication_script(
        agent_dir: &str,
        path_env: &str,
        action: &str,
        command: &str,
        launch_command: &str,
    ) -> String {
        let escape_percent = |value: &str| value.replace('%', "%%");
        let agent_dir = escape_percent(agent_dir);
        let path_env = escape_percent(path_env);
        let action = escape_percent(action);
        let command = escape_percent(command);
        let launch_command = escape_percent(launch_command);
        format!(
            "@echo off\r\nchcp 65001 >nul\r\nset \"PI_CODING_AGENT_DIR={agent_dir}\"\r\nset \"PATH={path_env}\"\r\necho Pitex Agent {action} - pick a provider.\r\necho If the provider list does not open on its own, type {command} and press Enter.\r\n{launch_command}\r\n"
        )
    }

    /// Windows counterpart — a `.bat` file typed into the embedded
    /// terminal's shell (`cmd` by default; an external emulator is the
    /// fallback). ConPTY gives `pi` a real console, so the `stty`/`script`
    /// plumbing the Unix PTY needs is unnecessary: export the environment,
    /// print the same guidance, launch the agent interactively.
    #[cfg(windows)]
    fn write_authentication_script(
        tools: &PiToolchain,
        launch: &(PathBuf, Vec<String>),
        action: &str,
        command: &str,
    ) -> Result<PathBuf, String> {
        let launch_command = std::iter::once(launch.0.to_string_lossy().into_owned())
            .chain(launch.1.iter().cloned())
            .map(|part| format!("\"{}\"", part.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" ");
        let script_path = pi_paths::agent_directory().join(format!("Pitex Agent {action}.bat"));
        let script = format_windows_authentication_script(
            &pi_paths::agent_directory().to_string_lossy(),
            tools.environment.get("PATH").map(String::as_str).unwrap_or_default(),
            action,
            command,
            &launch_command,
        );
        std::fs::write(&script_path, script).map_err(|e| e.to_string())?;
        Ok(script_path)
    }

    fn tail(text: &str, limit: usize) -> String {
        if text.len() <= limit {
            text.to_string()
        } else {
            let mut start = text.len() - limit;
            while !text.is_char_boundary(start) {
                start -= 1;
            }
            text[start..].to_string()
        }
    }

    // Toolchain-discovery tests stage fake `#!/bin/sh` binaries and chmod
    // bits — Unix semantics throughout, so the module is Unix-only. The
    // Windows port exercises the same functions through its own PATH/PATHEXT
    // branches at build time.
    #[cfg(all(test, unix))]
    pub(crate) mod tests {
        use super::*;
        use std::collections::HashMap;
        use std::sync::{Mutex, OnceLock};

        /// `PI_CODING_AGENT_DIR` is process-global: serialize tests that
        /// mutate or depend on it so they can't observe a transient value.
        pub(crate) fn env_lock() -> std::sync::MutexGuard<'static, ()> {
            static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
            LOCK.get_or_init(|| Mutex::new(())).lock().unwrap()
        }

        /// LX-04: an install step runs in its exact folder even when the
        /// name is not UTF-8 (never the sibling a lossy name would point
        /// at), and refuses an executable whose name it cannot pass on.
        #[test]
        fn install_commands_keep_non_utf8_paths_exact() {
            use std::os::unix::ffi::OsStrExt;
            let base =
                std::env::temp_dir().join(format!("pitex-install-ff-{}", std::process::id()));
            let exact = base.join(std::ffi::OsStr::from_bytes(b"cwd\xFF"));
            let lossy = base.join("cwd\u{FFFD}");
            if std::fs::create_dir_all(&exact).is_err() {
                return eprintln!("skipped: the file system refuses non-UTF-8 names");
            }
            std::fs::create_dir_all(&lossy).unwrap();
            let args = ["-c".to_string(), "touch here".to_string()];
            let result =
                run_install(Path::new("/bin/sh"), &args, &HashMap::new(), &exact, 10).unwrap();
            assert_eq!(
                result.termination,
                build_core::ProcessTermination::Exited { code: 0 }
            );
            assert!(exact.join("here").exists() && !lossy.join("here").exists());
            let error =
                run_install(&exact.join("sh"), &args, &HashMap::new(), &lossy, 10).unwrap_err();
            assert!(error.contains("not valid UTF-8"), "{error}");
            let _ = std::fs::remove_dir_all(&base);
        }

        #[test]
        fn tail_never_splits_a_utf8_character() {
            // npm output ending in a multi-byte char: the raw byte cut would
            // panic; the boundary walk must back up to the char start.
            let s = format!("{}npm err! 한", "x".repeat(2000));
            assert_eq!(tail(&s, 2), "한");
            assert_eq!(tail(&s, 2000).len(), 2000);
            assert_eq!(tail("short", 2000), "short");
        }

        #[test]
        fn is_older_compares_numeric_prefixes() {
            assert!(is_older("0.85.1", "1.0.2"));
            assert!(is_older("1.0.0", "1.0.2"));
            assert!(!is_older("1.0.2", "1.0.2"));
            assert!(!is_older("1.1.0", "1.0.2"));
            assert!(is_older("0.84.9", "0.85.1"));
            assert!(!is_older("0.85.1", "0.85.1"));
            assert!(!is_older("0.85.1-beta", "0.85.1"));
            assert!(is_older("0.85.0-rc1", "0.85.1"));
            assert!(is_older("1.0.2", "1.4.0"));
            assert!(!is_older("1.4.0", "1.0.2"));
            assert!(is_older("1.4.0", DESIRED_VERSION));
        }

        /// Redirects the app-local pi home into a fresh temp dir and returns
        /// it — `runtimeDirectory` resolves as the `pi-runtime` sibling.
        fn sandbox(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir()
                .join(format!("pitex-installer-{}-{tag}", std::process::id()))
                .join("pi");
            let _ = std::fs::remove_dir_all(dir.parent().unwrap());
            std::fs::create_dir_all(&dir).unwrap();
            std::env::set_var("PI_CODING_AGENT_DIR", &dir);
            dir
        }

        #[test]
        fn discover_replaces_a_too_old_node_with_the_pinned_one() {
            let _env = env_lock();
            let dir = sandbox("old-node");
            let system = dir.parent().unwrap().join("system-bin");
            executable(&system.join("node"), "#!/bin/sh\necho v18.19.1\n");
            executable(&system.join("npm"), "#!/bin/sh\n");
            let environment = HashMap::from([
                ("PATH".to_string(), system.to_string_lossy().into_owned()),
                ("SHELL".to_string(), "/bin/false".to_string()),
            ]);
            // Without the pinned Node there is no usable runtime, so the
            // installer downloads it instead of failing pi's smoke check.
            let tools = PiToolchain::discover(environment.clone(), dir.parent().unwrap(), &[]);
            assert_eq!(tools.node, None);
            assert!(tools.npm_command(&[]).is_none());
            let pinned = pi_paths::pinned_node_bin();
            executable(&pinned.join("node"), "#!/bin/sh\necho v24.22.2\n");
            executable(&pinned.join("npm"), "#!/bin/sh\n");
            let tools = PiToolchain::discover(environment, dir.parent().unwrap(), &[]);
            assert_eq!(tools.node, Some(pinned.join("node")));
            assert_eq!(tools.npm, Some(pinned.join("npm")));
            let path = tools.environment.get("PATH").unwrap();
            assert!(path.starts_with(&*pinned.to_string_lossy()), "pinned Node must lead PATH: {path}");
            leave_sandbox(&dir);
        }

        #[test]
        #[ignore = "downloads Node.js and pi from the network; run alone"]
        fn pinned_node_runs_the_agent_install_without_a_system_runtime() {
            let _env = env_lock();
            let dir = sandbox("pinned-node");
            install_pinned_node().unwrap();
            // An empty PATH and no login shell: only the pinned Node exists.
            let environment = HashMap::from([("PATH".to_string(), String::new()), ("SHELL".to_string(), "/bin/false".to_string())]);
            let tools = PiToolchain::discover(environment, dir.parent().unwrap(), &[]);
            assert!(tools.bun.is_none());
            assert!(tools.node.as_ref().unwrap().starts_with(pi_paths::pinned_node_directory()));
            install_with_tools(&tools).unwrap();
            assert_eq!(installed_version().as_deref(), Some(DESIRED_VERSION));
            leave_sandbox(&dir);
        }

        fn leave_sandbox(dir: &Path) {
            std::env::remove_var("PI_CODING_AGENT_DIR");
            let _ = std::fs::remove_dir_all(dir.parent().unwrap_or(dir));
        }

        fn executable(path: &Path, body: &str) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            crate::write_test_executable(path, body, 0o755);
        }

        /// A fake bun that answers `add --cwd <dir>` by materializing the
        /// package layout npm would create, and `--bun <script> ...` by
        /// running the script — enough for the launcher smoke check.
        const FAKE_BUN: &str = "#!/bin/sh\n\
            if [ \"$1\" = \"add\" ]; then\n\
              dir=\"$3\"\n\
              pkg=\"$dir/node_modules/@earendil-works/pi-coding-agent\"\n\
              mkdir -p \"$pkg/dist\"\n\
              printf '#!/bin/sh\\necho 1.4.0\\n' > \"$pkg/dist/cli.js\"\n\
              chmod +x \"$pkg/dist/cli.js\"\n\
              printf '{\"name\":\"@earendil-works/pi-coding-agent\",\"version\":\"1.4.0\"}' > \"$pkg/package.json\"\n\
              exit 0\n\
            elif [ \"$1\" = \"--bun\" ]; then\n\
              shift\n\
              exec /bin/sh \"$@\"\n\
            fi\n\
            exit 1\n";

        #[test]
        fn bun_install_publishes_launcher_after_smoke_check() {
            let _guard = env_lock();
            let dir = sandbox("bun");
            let tools_dir = dir.join("tools");
            let bun = tools_dir.join("bun");
            executable(&bun, &FAKE_BUN.replace("1.4.0", DESIRED_VERSION));
            let tools = PiToolchain {
                environment: HashMap::from([(
                    "PATH".to_string(),
                    format!("{}:/usr/bin:/bin", tools_dir.display()),
                )]),
                bun: Some(bun),
                node: None,
                npm: None,
            };
            install_with_tools(&tools).expect("install succeeds");
            let launcher = pi_paths::runtime_executable();
            assert!(launcher.exists(), "launcher must be published");
            let resolved = launcher.canonicalize().unwrap();
            assert!(resolved.ends_with("dist/cli.js"));
            assert_eq!(installed_version().as_deref(), Some(DESIRED_VERSION));
            leave_sandbox(&dir);
        }

        #[test]
        fn failed_install_preserves_existing_launcher() {
            let _guard = env_lock();
            let dir = sandbox("fail");
            // Pre-existing launcher pointing at a legacy install — a failed
            // reinstall must not clobber it.
            // Keep the old entry INSIDE the managed tree: wiping packages
            // before a failed startup upgrade must not destroy this entry.
            let legacy = pi_paths::runtime_directory().join("node_modules/legacy/dist/cli.js");
            executable(&legacy, "#!/bin/sh\necho old\n");
            let bin = pi_paths::runtime_directory().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::os::unix::fs::symlink(&legacy, pi_paths::runtime_executable()).unwrap();
            let tools_dir = dir.join("tools");
            let bun = tools_dir.join("bun");
            executable(&bun, "#!/bin/sh\nexit 1\n");
            let tools = PiToolchain {
                environment: HashMap::from([(
                    "PATH".to_string(),
                    format!("{}:/usr/bin:/bin", tools_dir.display()),
                )]),
                bun: Some(bun),
                node: None,
                npm: None,
            };
            assert!(install_with_tools(&tools).is_err());
            assert_eq!(
                pi_paths::runtime_executable().canonicalize().unwrap(),
                legacy.canonicalize().unwrap(),
                "the existing launcher must survive a failed install"
            );
            assert_eq!(std::fs::read_to_string(&legacy).unwrap(), "#!/bin/sh\necho old\n");
            leave_sandbox(&dir);
        }

        /// One window installs the shared runtime at a time: while another
        /// holds its lock, an install is refused and the runtime is left as
        /// it was; once released, the next install takes the lock itself.
        #[test]
        fn another_windows_install_holds_off_this_one() {
            let _guard = env_lock();
            let dir = sandbox("claim");
            let marker = pi_paths::runtime_directory().join("kept.txt");
            std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
            std::fs::write(&marker, "old runtime").unwrap();
            let other_window = claim_runtime().unwrap().expect("the lock was free");
            let tools = PiToolchain {
                environment: HashMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]),
                bun: None,
                node: None,
                npm: None,
            };
            let error = install_with_tools(&tools).unwrap_err();
            assert!(error.contains("Another window"), "{error}");
            assert_eq!(std::fs::read_to_string(&marker).unwrap(), "old runtime");
            assert!(claim_runtime().unwrap().is_none());
            drop(other_window);
            // A process another test spawns meanwhile shares the lock until its exec closes it.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut claimed = claim_runtime().unwrap();
            while claimed.is_none() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
                claimed = claim_runtime().unwrap();
            }
            assert!(claimed.is_some());
            leave_sandbox(&dir);
        }

        #[test]
        fn failed_smoke_check_preserves_existing_launcher() {
            let _guard = env_lock();
            let dir = sandbox("smoke");
            // bun installs a package whose cli.js exits non-zero — the smoke
            // check fails and the launcher is never replaced.
            let legacy = dir.join("legacy-cli.js");
            executable(&legacy, "#!/bin/sh\necho old\n");
            let bin = pi_paths::runtime_directory().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::os::unix::fs::symlink(&legacy, pi_paths::runtime_executable()).unwrap();
            let tools_dir = dir.join("tools");
            let bun = tools_dir.join("bun");
            executable(
                &bun,
                "#!/bin/sh\n\
                 if [ \"$1\" = \"add\" ]; then\n\
                   dir=\"$3\"\n\
                   pkg=\"$dir/node_modules/@earendil-works/pi-coding-agent\"\n\
                   mkdir -p \"$pkg/dist\"\n\
                   printf '#!/bin/sh\\nexit 1\\n' > \"$pkg/dist/cli.js\"\n\
                   chmod +x \"$pkg/dist/cli.js\"\n\
                   exit 0\n\
                 elif [ \"$1\" = \"--bun\" ]; then\n\
                   shift\n\
                   exec /bin/sh \"$@\"\n\
                 fi\n\
                 exit 1\n",
            );
            let tools = PiToolchain {
                environment: HashMap::from([(
                    "PATH".to_string(),
                    format!("{}:/usr/bin:/bin", tools_dir.display()),
                )]),
                bun: Some(bun),
                node: None,
                npm: None,
            };
            assert!(install_with_tools(&tools).is_err());
            assert_eq!(
                pi_paths::runtime_executable().canonicalize().unwrap(),
                legacy.canonicalize().unwrap(),
                "a broken package must never replace the launcher"
            );
            leave_sandbox(&dir);
        }

        #[test]
        fn install_repairs_a_stale_incomplete_package_tree() {
            let _guard = env_lock();
            let dir = sandbox("stale");
            // A previous run left the package directory without dist/ — bun
            // exits 0 without re-extracting, so the installer must wipe+retry.
            let stale = pi_paths::runtime_directory()
                .join("node_modules/@earendil-works/pi-coding-agent");
            std::fs::create_dir_all(&stale).unwrap();
            std::fs::write(stale.join("package.json"), "{}").unwrap();
            let tools_dir = dir.join("tools");
            let bun = tools_dir.join("bun");
            let script = "#!/bin/sh\n\
                 if [ \"$1\" = \"add\" ]; then\n\
                   dir=\"$3\"\n\
                   pkg=\"$dir/node_modules/@earendil-works/pi-coding-agent\"\n\
                   if [ -d \"$pkg\" ]; then exit 0; fi\n\
                   mkdir -p \"$pkg/dist\"\n\
                   printf '#!/bin/sh\\necho 1.4.0\\n' > \"$pkg/dist/cli.js\"\n\
                   chmod +x \"$pkg/dist/cli.js\"\n\
                   printf '{\"name\":\"@earendil-works/pi-coding-agent\",\"version\":\"1.4.0\"}' > \"$pkg/package.json\"\n\
                   exit 0\n\
                 elif [ \"$1\" = \"--bun\" ]; then\n\
                   shift\n\
                   exec /bin/sh \"$@\"\n\
                 fi\n\
                 exit 1\n"
                .replace("1.4.0", DESIRED_VERSION);
            executable(&bun, &script);
            let tools = PiToolchain {
                environment: HashMap::from([(
                    "PATH".to_string(),
                    format!("{}:/usr/bin:/bin", tools_dir.display()),
                )]),
                bun: Some(bun),
                node: None,
                npm: None,
            };
            install_with_tools(&tools).expect("install repairs the stale tree");
            let launcher = pi_paths::runtime_executable();
            assert!(launcher.exists(), "launcher must be published");
            assert!(launcher.canonicalize().unwrap().ends_with("dist/cli.js"));
            leave_sandbox(&dir);
        }

        #[test]
        fn install_falls_back_to_npm_when_bun_lays_down_nothing() {
            let _guard = env_lock();
            let dir = sandbox("npm-fallback");
            let tools_dir = dir.join("tools");
            // bun exits 0 but creates no files — the observed failure mode.
            executable(&tools_dir.join("bun"), "#!/bin/sh\n\
                 if [ \"$1\" = \"add\" ]; then exit 0; fi\n\
                 if [ \"$1\" = \"--bun\" ]; then shift; exec /bin/sh \"$@\"; fi\n\
                 exit 1\n");
            // npm materializes the package (`install --prefix <dir> ...`).
            let script = "#!/bin/sh\n\
                 if [ \"$1\" = \"install\" ]; then\n\
                   dir=\"$3\"\n\
                   pkg=\"$dir/node_modules/@earendil-works/pi-coding-agent\"\n\
                   mkdir -p \"$pkg/dist\"\n\
                   printf '#!/bin/sh\\necho 1.4.0\\n' > \"$pkg/dist/cli.js\"\n\
                   chmod +x \"$pkg/dist/cli.js\"\n\
                   printf '{\"name\":\"@earendil-works/pi-coding-agent\",\"version\":\"1.4.0\"}' > \"$pkg/package.json\"\n\
                   exit 0\n\
                 fi\n\
                 exit 1\n"
                .replace("1.4.0", DESIRED_VERSION);
            executable(&tools_dir.join("npm"), &script);
            let tools = PiToolchain {
                environment: HashMap::from([(
                    "PATH".to_string(),
                    format!("{}:/usr/bin:/bin", tools_dir.display()),
                )]),
                bun: Some(tools_dir.join("bun")),
                node: Some(tools_dir.join("node")),
                npm: Some(tools_dir.join("npm")),
            };
            install_with_tools(&tools).expect("npm fallback installs the runtime");
            assert!(pi_paths::runtime_executable().exists());
            leave_sandbox(&dir);
        }

        #[test]
        fn installed_version_walks_up_from_the_launcher() {
            let _guard = env_lock();
            let dir = sandbox("version");
            let pkg = pi_paths::runtime_directory()
                .join("node_modules/@earendil-works/pi-coding-agent");
            let cli = pkg.join("dist/cli.js");
            executable(&cli, "#!/bin/sh\n");
            std::fs::write(
                pkg.join("package.json"),
                "{\"name\":\"@earendil-works/pi-coding-agent\",\"version\":\"0.84.9\"}",
            )
            .unwrap();
            let bin = pi_paths::runtime_directory().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::os::unix::fs::symlink(&cli, pi_paths::runtime_executable()).unwrap();
            assert_eq!(installed_version().as_deref(), Some("0.84.9"));
            leave_sandbox(&dir);
        }

        #[test]
        fn auth_script_uses_util_linux_script_command_flag() {
            // Ubuntu 24.04's `script` is util-linux: the command must be
            // passed via `-c`; the BSD positional form exits with
            // "unexpected number of arguments".
            // `PI_CODING_AGENT_DIR` points at <tmp>/pi so the derived
            // pi-runtime/ sibling stays inside the temp dir.
            let _guard = env_lock();
            let generated = {
                let dir = std::env::temp_dir()
                    .join(format!("pitex-auth-test-{}", std::process::id()))
                    .join("pi");
                std::fs::create_dir_all(&dir).unwrap();
                dir
            };
            std::env::set_var("PI_CODING_AGENT_DIR", &generated);
            std::fs::create_dir_all(pi_paths::runtime_directory().join("bin")).unwrap();
            let exe = pi_paths::runtime_executable();
            crate::write_test_executable(&exe, "#!/bin/sh\necho ok\n", 0o755);
            let path = authentication_script(false).unwrap();
            let body = std::fs::read_to_string(path).unwrap();
            assert!(body.contains("script -q -c "));
            assert!(!body.contains("script -q /dev/null"));
            std::env::remove_var("PI_CODING_AGENT_DIR");
            let _ = std::fs::remove_dir_all(generated.parent().unwrap_or(&generated));
        }
    }
}

#[cfg(all(test, unix))]
mod toolchain_tests {
    use super::*;

    /// LX-04: a probe runs in the exact home folder, and a Node.js whose
    /// name is not UTF-8 is never confused with its lossy-named sibling.
    #[test]
    fn probes_keep_non_utf8_paths_exact() {
        use std::os::unix::ffi::OsStrExt;
        let base = std::env::temp_dir().join(format!("pitex-probe-ff-{}", std::process::id()));
        let exact = base.join(std::ffi::OsStr::from_bytes(b"home\xFF"));
        let lossy = base.join("home\u{FFFD}");
        if std::fs::create_dir_all(&exact).is_err() {
            return eprintln!("skipped: the file system refuses non-UTF-8 names");
        }
        std::fs::create_dir_all(&lossy).unwrap();
        let env = HashMap::new();
        assert!(run_probe(
            "/bin/sh",
            &["-c".into(), "touch here".into()],
            &env,
            &exact,
            5
        )
        .is_some());
        assert!(exact.join("here").exists() && !lossy.join("here").exists());
        // Only the lossy-named sibling is a Node.js new enough.
        executable(&lossy.join("node"), "#!/bin/sh\necho v99.0.0\n");
        assert!(node_meets_minimum(&lossy.join("node"), &env, &lossy));
        assert!(!node_meets_minimum(&exact.join("node"), &env, &exact));
        let _ = std::fs::remove_dir_all(&base);
    }

    fn executable(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::write_test_executable(path, body, 0o755);
    }

    fn home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pitex-toolchain-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Discovery must skip the login-shell probe quickly — `/bin/false`
    /// exits non-zero so `run_probe` yields nothing.
    fn environment(extra_path: &str) -> HashMap<String, String> {
        HashMap::from([
            ("PATH".to_string(), extra_path.to_string()),
            ("SHELL".to_string(), "/bin/false".to_string()),
        ])
    }

    #[test]
    fn discover_finds_bun_in_home_dot_bun() {
        let home = home("bun");
        let bun = home.join(".bun/bin/bun");
        executable(&bun, "#!/bin/sh\n");
        let tools = PiToolchain::discover(environment("/usr/bin"), &home, &[]);
        assert_eq!(tools.bun.as_deref(), Some(bun.as_path()));
        assert!(tools
            .environment
            .get("PATH")
            .unwrap()
            .contains(home.join(".bun/bin").to_str().unwrap()));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// R11W-15: `bun.cmd` stands for the program npm put beside it.
    #[test]
    fn an_npm_bun_launcher_is_followed_to_its_program() {
        let home = home("npm-bun");
        let npm = home.join("npm");
        let program = npm.join("node_modules/bun/bin/bun.exe");
        for file in [&npm.join("bun.cmd"), &npm.join("bun.exe"), &program] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        let followed = |mut bun: PathBuf| {
            follow_npm_bun(&mut bun);
            bun
        };
        assert_eq!(followed(npm.join("bun.cmd")), program);
        assert_eq!(followed(npm.join("bun.exe")), npm.join("bun.exe"));
        std::fs::remove_file(&program).unwrap();
        assert_eq!(followed(npm.join("bun.cmd")), npm.join("bun.cmd"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn discover_scans_version_managers_newest_first() {
        let home = home("nvm");
        // v9 must not shadow v18/v20 — Foundation's numeric compare orders
        // digit runs numerically, not lexicographically.
        for version in ["v9.11.2", "v18.20.4", "v24.0.0"] {
            executable(
                &home.join(format!(".nvm/versions/node/{version}/bin/node")),
                &format!("#!/bin/sh\necho {version}\n"),
            );
        }
        executable(
            &home.join(".nvm/versions/node/v24.0.0/bin/npm"),
            "#!/bin/sh\n",
        );
        // Ambient PATH with no node — version-manager dirs are appended
        // after it, so the newest nvm install must win.
        let tools = PiToolchain::discover(environment("/nonexistent"), &home, &[]);
        assert_eq!(
            tools.node.as_deref(),
            Some(
                home.join(".nvm/versions/node/v24.0.0/bin/node")
                    .as_path()
                )
        );
        assert_eq!(
            tools.npm.as_deref(),
            Some(
                home.join(".nvm/versions/node/v24.0.0/bin/npm")
                    .as_path()
                )
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn node_version_check_follows_pi_engines() {
        for (output, supported) in [
            ("v22.19.0\n", true),
            ("v22.20.1", true),
            ("v24.22.2", true),
            ("v100.0.0", true),
            ("v22.18.9", false),
            ("v22.9.0", false),
            ("v18.19.1", false),
            ("v9.11.2", false),
            ("22.19.0", false),
            ("", false),
            ("node: not found", false),
        ] {
            assert_eq!(node_version_meets_minimum(output), supported, "{output:?}");
        }
    }

    #[test]
    fn discover_dedupes_and_filters_relative_path_entries() {
        let home = home("dedup");
        let tools = PiToolchain::discover(
            environment("/usr/bin:relative:/usr/bin:"),
            &home,
            &[],
        );
        let path = tools.environment.get("PATH").unwrap();
        let entries: Vec<&str> = path.split(':').collect();
        assert_eq!(
            entries.iter().filter(|e| **e == "/usr/bin").count(),
            1,
            "PATH must be deduplicated: {path}"
        );
        assert!(entries.iter().all(|e| e.starts_with('/')));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn discover_reuses_login_shell_path_until_a_tool_is_missing() {
        let _env = pi_installer::tests::env_lock();
        let home = home("probe-once");
        // Keep a real pinned Node or app-local pi out of the "no runtime" steps.
        std::env::set_var("PI_CODING_AGENT_DIR", home.join("pi"));
        let counter = home.join("probes");
        let shell_only = home.join("shell-only/bin");
        std::fs::create_dir_all(&shell_only).unwrap();
        let shell = home.join("counting-shell");
        executable(&shell, "#!/bin/sh\necho x >> \"$COUNTER\"\n/bin/sleep 0.2\nprintf '\\0%s\\n' \"$PROBE_PATH\"\n");
        let pi = home.join("pi");
        executable(&pi, "#!/bin/sh\n");
        let mut env = environment("/nonexistent");
        env.insert("SHELL".into(), shell.to_string_lossy().into_owned());
        env.insert("COUNTER".into(), counter.to_string_lossy().into_owned());
        env.insert("PROBE_PATH".into(), shell_only.to_string_lossy().into_owned());
        env.insert("PI_AGENT_PATH".into(), pi.to_string_lossy().into_owned());
        let probes = || std::fs::read_to_string(&counter).unwrap_or_default().lines().count();

        // No runtime yet: a failed lookup must not pin the probed PATH.
        assert!(PiToolchain::discover(env.clone(), &home, &[]).bun.is_none());
        assert!(PiToolchain::discover(env.clone(), &home, &[]).bun.is_none());
        assert_eq!(probes(), 2);
        // Installing into a shell-only directory is found on the next try.
        let bun = shell_only.join("bun");
        executable(&bun, "#!/bin/sh\n");
        assert_eq!(PiToolchain::discover(env.clone(), &home, &[]).bun.as_deref(), Some(bun.as_path()));
        assert_eq!(probes(), 3);

        let start = std::time::Instant::now();
        for _ in 0..5 {
            let tools = PiToolchain::discover(env.clone(), &home, &[]);
            assert_eq!(tools.bun.as_deref(), Some(bun.as_path()));
            assert!(tools.environment["PATH"].starts_with(shell_only.to_str().unwrap()));
        }
        eprintln!("5 discovers after a successful one: {:?}, {} probes", start.elapsed(), probes() - 3);
        assert_eq!(probes(), 3, "a found toolchain must reuse the login-shell PATH");

        env.insert("OTHER".into(), "1".into());
        PiToolchain::discover(env, &home, &[]);
        assert_eq!(probes(), 4, "different inputs must probe again");
        std::env::remove_var("PI_CODING_AGENT_DIR");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn discover_retries_a_failed_login_shell_probe_even_when_tools_are_found() {
        let home = home("probe-failed");
        let counter = home.join("probes");
        let shell = home.join("failing-shell");
        executable(&shell, "#!/bin/sh\necho x >> \"$COUNTER\"\nexit 1\n");
        executable(&home.join(".bun/bin/bun"), "#!/bin/sh\n");
        let pi = home.join("pi");
        executable(&pi, "#!/bin/sh\n");
        let mut env = environment("/nonexistent");
        env.insert("SHELL".into(), shell.to_string_lossy().into_owned());
        env.insert("COUNTER".into(), counter.to_string_lossy().into_owned());
        env.insert("PI_AGENT_PATH".into(), pi.to_string_lossy().into_owned());

        for _ in 0..2 {
            assert!(PiToolchain::discover(env.clone(), &home, &[]).bun.is_some());
        }
        let probes = std::fs::read_to_string(&counter).unwrap_or_default().lines().count();
        assert_eq!(probes, 2, "a failed probe must not pin a PATH without rc-added entries");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn npm_command_routes_js_launcher_through_node() {
        let home = home("npmjs");
        let node = home.join("bin/node");
        let npm = home.join("bin/npm-cli.js");
        executable(&node, "#!/bin/sh\n");
        executable(&npm, "// js launcher\n");
        let tools = PiToolchain {
            environment: HashMap::new(),
            bun: None,
            node: Some(node.clone()),
            npm: Some(npm.clone()),
        };
        let (exe, args) = tools
            .npm_command(&["install".into(), "pkg".into()])
            .expect("command");
        assert_eq!(exe, node);
        assert_eq!(args[0], npm.to_string_lossy());
        assert_eq!(&args[1..], ["install", "pkg"]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn npm_command_uses_binary_directly() {
        let home = home("npmbin");
        let node = home.join("bin/node");
        let npm = home.join("bin/npm");
        executable(&node, "#!/bin/sh\n");
        executable(&npm, "#!/bin/sh\n");
        let tools = PiToolchain {
            environment: HashMap::new(),
            bun: None,
            node: Some(node),
            npm: Some(npm.clone()),
        };
        let (exe, args) = tools.npm_command(&["--version".into()]).expect("command");
        assert_eq!(exe, npm);
        assert_eq!(args, ["--version"]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn launch_prefers_bun_for_javascript_entrypoints() {
        let home = home("launchbun");
        let bun = home.join("bin/bun");
        let node = home.join("bin/node");
        let entry = home.join("rt/dist/cli.js");
        executable(&bun, "#!/bin/sh\n");
        executable(&node, "#!/bin/sh\n");
        std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
        std::fs::write(&entry, "#!/usr/bin/env node\nconsole.log(1)\n").unwrap();
        let tools = PiToolchain {
            environment: HashMap::new(),
            bun: Some(bun.clone()),
            node: Some(node),
            npm: None,
        };
        let (exe, args) = tools.launch(&entry, &["--mode".into(), "rpc".into()]).unwrap();
        assert_eq!(exe, bun);
        assert_eq!(args[0], "--bun");
        assert_eq!(args[1], entry.to_string_lossy());
        assert_eq!(&args[2..], ["--mode", "rpc"]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn launch_uses_node_for_typescript_without_bun() {
        let home = home("launchts");
        let node = home.join("bin/node");
        let entry = home.join("bridge/cli.ts");
        executable(&node, "#!/bin/sh\n");
        std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
        std::fs::write(&entry, "console.log(1)\n").unwrap();
        let tools = PiToolchain {
            environment: HashMap::new(),
            bun: None,
            node: Some(node.clone()),
            npm: None,
        };
        let (exe, args) = tools.launch(&entry, &[]).unwrap();
        assert_eq!(exe, node);
        assert_eq!(args[0], entry.to_string_lossy());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn agy_launch_plan_runs_the_bridge_with_session_env() {
        let home = home("launchagy");
        let node = home.join("bin/node");
        executable(&node, "#!/bin/sh\n");
        let script = bridge_script().expect("bundled bridge");
        assert!(script.ends_with("PitexAgent/bridge/cli.ts"));
        let tools = PiToolchain {
            environment: HashMap::new(),
            bun: None,
            node: Some(node.clone()),
            npm: None,
        };
        let sessions = home.join("sessions");
        let pi = AgentCoordinator::plan_launch("pi", &node, &sessions, &tools).expect("pi plan");
        assert!(pi.arguments.iter().any(|arg| arg == "--mode"));
        assert!(!pi.environment.contains_key("PITEX_CLI_ADAPTER"));
        let agy = AgentCoordinator::plan_launch("agy", &node, &sessions, &tools).expect("agy plan");
        assert_eq!(agy.executable, node);
        assert!(agy.arguments.iter().any(|arg| arg.ends_with("bridge/cli.ts")));
        assert!(!agy.arguments.iter().any(|arg| arg == "--mode"));
        assert_eq!(
            agy.environment.get("PITEX_CLI_ADAPTER").map(String::as_str),
            Some("agy")
        );
        assert_eq!(
            agy.environment.get("PITEX_SESSION_DIR").map(String::as_str),
            Some(sessions.to_str().unwrap())
        );
        assert!(agy.environment.contains_key("PITEX_DEVELOPER_INSTRUCTIONS"));
        assert_eq!(
            bridge_missing_message("agy"),
            "The Antigravity CLI bridge is not installed with this Pitex build."
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn stored_codex_and_grok_launch_pi() {
        // Codex and Grok run as pi providers (openai-codex, xai); the retired direct ids launch pi.
        let home = home("launchretired");
        let node = home.join("bin/node");
        executable(&node, "#!/bin/sh\n");
        let tools = PiToolchain {
            environment: HashMap::new(),
            bun: None,
            node: Some(node.clone()),
            npm: None,
        };
        let sessions = home.join("sessions");
        for retired in ["codex", "grok"] {
            let plan = AgentCoordinator::plan_launch(retired, &node, &sessions, &tools)
                .expect("pi plan");
            assert!(plan.arguments.windows(2).any(|pair| pair[0] == "--mode" && pair[1] == "rpc"), "{retired}");
            assert!(!plan.arguments.iter().any(|arg| arg.ends_with("bridge/cli.ts")), "{retired}");
            assert!(!plan.environment.contains_key("PITEX_CLI_ADAPTER"), "{retired}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn claude_launch_plan_runs_the_bridge_with_session_env() {
        let home = home("launchclaude");
        let node = home.join("bin/node");
        executable(&node, "#!/bin/sh\n");
        let tools = PiToolchain {
            environment: HashMap::new(),
            bun: None,
            node: Some(node.clone()),
            npm: None,
        };
        let sessions = home.join("sessions");
        let plan = AgentCoordinator::plan_launch("claude", Path::new("pi"), &sessions, &tools)
            .expect("plan");
        assert_eq!(plan.executable, node);
        assert!(plan.arguments.iter().any(|arg| arg.ends_with("bridge/cli.ts")));
        assert!(!plan.arguments.iter().any(|arg| arg == "--mode"));
        assert_eq!(
            plan.environment.get("PITEX_CLI_ADAPTER").map(String::as_str),
            Some("claude")
        );
        assert_eq!(
            plan.environment.get("PITEX_SESSION_DIR").map(String::as_str),
            Some(sessions.to_str().unwrap())
        );
        assert!(plan.environment.contains_key("PITEX_DEVELOPER_INSTRUCTIONS"));
        assert_eq!(
            bridge_missing_message("claude"),
            "The Claude Code bridge is not installed with this Pitex build."
        );
        assert_eq!(
            bridge_missing_message("other"),
            "The CLI bridge is not installed with this Pitex build."
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn apple_fm_launch_fails_closed() {
        let home = home("launchapple");
        let node = home.join("bin/node");
        executable(&node, "#!/bin/sh\n");
        let tools = PiToolchain {
            environment: HashMap::new(),
            bun: None,
            node: Some(node.clone()),
            npm: None,
        };
        let sessions = home.join("sessions");
        let error = match AgentCoordinator::plan_launch("apple-fm", &node, &sessions, &tools) {
            Ok(_) => panic!("apple-fm must not launch a process"),
            Err(error) => error,
        };
        assert_eq!(error, crate::settings::ON_DEVICE_UNAVAILABLE_MESSAGE);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn launch_uses_node_for_javascript_without_bun() {
        let home = home("launchnode");
        let node = home.join("bin/node");
        let entry = home.join("rt/cli.mjs");
        executable(&node, "#!/bin/sh\n");
        std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
        std::fs::write(&entry, "console.log(1)\n").unwrap();
        let tools = PiToolchain {
            environment: HashMap::new(),
            bun: None,
            node: Some(node.clone()),
            npm: None,
        };
        let (exe, args) = tools.launch(&entry, &[]).unwrap();
        assert_eq!(exe, node);
        assert_eq!(args[0], entry.to_string_lossy());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn launch_fails_for_javascript_without_a_runtime() {
        let home = home("launchnone");
        let entry = home.join("rt/cli.js");
        std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
        std::fs::write(&entry, "console.log(1)\n").unwrap();
        let tools = PiToolchain {
            environment: HashMap::new(),
            bun: None,
            node: None,
            npm: None,
        };
        assert!(tools.launch(&entry, &[]).is_err());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn launch_passes_native_executables_through() {
        let home = home("launchnative");
        let exe = home.join("bin/pi");
        executable(&exe, "#!/bin/sh\necho hi\n");
        let tools = PiToolchain {
            environment: HashMap::new(),
            bun: Some(home.join("bin/bun")),
            node: None,
            npm: None,
        };
        let (launched, args) = tools.launch(&exe, &["x".into()]).unwrap();
        assert_eq!(launched, exe);
        assert_eq!(args, ["x"]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn numeric_compare_orders_version_directories() {
        use std::cmp::Ordering;
        assert_eq!(numeric_compare("v9.11.2", "v18.20.4"), Ordering::Less);
        assert_eq!(numeric_compare("v20.11.0", "v18.20.4"), Ordering::Greater);
        assert_eq!(numeric_compare("v20.11.0", "v20.11.0"), Ordering::Equal);
        let mut versions = vec!["v9.11.2", "v20.11.0", "v18.20.4"];
        versions.sort_by(|a, b| numeric_compare(b, a));
        assert_eq!(versions, ["v20.11.0", "v18.20.4", "v9.11.2"]);
    }
}

/// One stdout line. A line past `cap` is discarded through its newline
/// and is not returned, so the next event stays aligned.
/// Maximum JSONL protocol line accepted from the agent subprocess (64 MiB —
/// comfortably above 8 × 5 MiB base64 image attachments plus JSON framing).
const AGENT_STDOUT_LINE_CAP: usize = 64 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum AgentStdoutLine {
    Line(Vec<u8>),
    TooLong,
}

/// UTF-8 environment entries, skipping any key or value that is not valid
/// UTF-8 (`std::env::vars()` panics on non-UTF-8 `PWD`, `OLDPWD`, etc.).
pub(crate) fn utf8_env_vars() -> HashMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

fn load_past_sessions_in(dir: &Path) -> Vec<AgentSessionSummary> {
    let files = std::fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"));
    // Mirrors of retired backends (direct Codex and Grok) cannot be opened from any setting.
    let mut sessions: Vec<AgentSessionSummary> = files
        .filter_map(|p| session_summary(&p))
        .filter(|s| crate::settings::visible_agent_providers().any(|c| c.id == s.source))
        .collect();
    sessions.sort_by(|a, b| b.modified.cmp(&a.modified));
    sessions
}

fn next_agent_stdout_line(reader: &mut impl BufRead, cap: usize) -> Option<AgentStdoutLine> {
    loop {
        let mut line = Vec::new();
        let mut skipped = false;
        loop {
            let mut byte = [0u8; 1];
            match reader.read(&mut byte) {
                Ok(0) | Err(_) => {
                    if skipped {
                        return Some(AgentStdoutLine::TooLong);
                    }
                    if line.is_empty() {
                        return None;
                    }
                    return Some(AgentStdoutLine::Line(line));
                }
                Ok(_) if byte[0] == b'\n' => break,
                Ok(_) if skipped => {}
                Ok(_) => {
                    line.push(byte[0]);
                    if line.len() > cap {
                        skipped = true;
                        line.clear();
                    }
                }
            }
        }
        if skipped {
            return Some(AgentStdoutLine::TooLong);
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if line.is_empty() {
            continue;
        }
        return Some(AgentStdoutLine::Line(line));
    }
}

#[cfg(test)]
mod session_history_tests {
    use super::*;

    #[test]
    fn prompt_text_strips_the_editor_envelope() {
        let wrapped = json!({"role": "user", "content": [{"type": "text",
            "text": "<editor-context>\nActive document: main.tex\n</editor-context>\n\nFix the intro"}]});
        assert_eq!(user_prompt_text(wrapped.as_object().unwrap()), "Fix the intro");
        let raw = json!({"role": "user", "content": "/skill:latex-compile"});
        assert_eq!(user_prompt_text(raw.as_object().unwrap()), "/skill:latex-compile");
    }

    #[test]
    fn summaries_use_the_first_prompt_and_skip_empty_sessions() {
        let dir = std::env::temp_dir().join(format!("pitex-sessions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let chat = dir.join("a.jsonl");
        std::fs::write(&chat, [
            r#"{"type":"session","version":3,"id":"s","timestamp":"2026-09-23T00:00:00Z","cwd":"/p"}"#,
            r#"{"type":"message","id":"1","message":{"role":"user","content":[{"type":"text","text":"<editor-context>\nx\n</editor-context>\n\n한글 질문"}]}}"#,
            r#"{"type":"message","id":"2","message":{"role":"user","content":"second"}}"#,
        ].join("\n")).unwrap();
        let empty = dir.join("b.jsonl");
        std::fs::write(&empty, r#"{"type":"session","version":3,"id":"t"}"#).unwrap();
        assert_eq!(session_summary(&chat).map(|s| s.title), Some("한글 질문".into()));
        assert_eq!(session_summary(&empty), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resumed_messages_rebuild_the_live_row_shapes() {
        let agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        let messages = vec![
            json!({"role": "user", "content": "Build it"}),
            json!({"role": "assistant", "content": [
                {"type": "thinking", "thinking": "plan"},
                {"type": "toolCall", "id": "c1", "name": "bash", "arguments": {"command": "latexmk"}},
            ]}),
            json!({"role": "toolResult", "toolCallId": "c1", "toolName": "bash", "isError": true,
                   "content": [{"type": "text", "text": "! Undefined control sequence"}]}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "Fixed."}]}),
        ];
        let rows = agent.transcript_from_messages(&messages);
        let roles: Vec<_> = rows.iter().map(|r| r.role).collect();
        assert_eq!(roles, [TranscriptRole::User, TranscriptRole::Thinking, TranscriptRole::Tool, TranscriptRole::Assistant]);
        assert_eq!(rows[2].title, "bash");
        assert_eq!(rows[2].status, TranscriptStatus::Failed);
        assert!(rows[2].detail.contains("Undefined control sequence"));
        assert_eq!(rows[3].text, "Fixed.");
    }

    #[test]
    fn resumed_bridge_results_keep_their_typed_cards() {
        let agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        let messages = vec![
            json!({"role": "assistant", "content": [
                {"type": "toolCall", "id": "e1", "name": "edit", "arguments": {"path": "main.tex"}},
                {"type": "toolCall", "id": "b1", "name": "bash", "arguments": {"command": "latexmk"}},
            ]}),
            json!({"role": "toolResult", "toolCallId": "e1", "toolName": "edit", "isError": false,
                   "content": [{"type": "text", "text": "Edited"}], "status": "completed",
                   "detail": {"kind": "edit", "path": "/p/main.tex", "diff": "@@ -1 +1 @@\n-a\n+b"}}),
            json!({"role": "toolResult", "toolCallId": "b1", "toolName": "bash", "isError": true,
                   "content": [{"type": "text", "text": ""}], "status": "canceled",
                   "detail": {"kind": "shell", "command": "latexmk"}}),
        ];
        let rows = agent.transcript_from_messages(&messages);
        let edit = rows[0].tool.as_ref().expect("typed edit card");
        assert_eq!(edit.kind, "edit");
        assert_eq!(edit.diff_counts(), (1, 1));
        assert_eq!(rows[0].status, TranscriptStatus::Done);
        assert_eq!(rows[1].tool.as_ref().map(|t| t.kind.as_str()), Some("shell"));
        assert_eq!(rows[1].status, TranscriptStatus::Canceled);
        assert!(rows[1].detail.is_empty(), "a typed card drops the args summary, as live");
    }

    #[test]
    fn history_rows_badge_their_backend_from_the_file_name() {
        assert_eq!(session_source(Path::new("/s/claude-0b1c.jsonl")), "claude");
        assert_eq!(session_source(Path::new("/s/agy-x.jsonl")), "agy");
        assert_eq!(session_source(Path::new("/s/codex-x.jsonl")), "codex");
        assert_eq!(session_source(Path::new("/s/grok-x.jsonl")), "grok");
        assert_eq!(session_source(Path::new("/s/2026-11-20T10-00-00_abc.jsonl")), "pi");
        assert_eq!(session_source(Path::new("/s/claudette.jsonl")), "pi");
        assert_eq!(session_source_label("claude"), "Claude Code");
        assert_eq!(session_source_label("agy"), "Antigravity");
        assert_eq!(session_source_label("pi"), "pi");
    }

    #[test]
    fn history_rows_show_a_localized_relative_time() {
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        let ago = |secs: u64| now - std::time::Duration::from_secs(secs);
        assert_eq!(relative_time("en", now, ago(20)), "Just now");
        assert_eq!(relative_time("en", now, ago(5 * 60)), "5 min ago");
        assert_eq!(relative_time("en", now, ago(3 * 3_600 + 59)), "3 h ago");
        assert_eq!(relative_time("en", now, ago(30 * 3_600)), "Yesterday");
        assert_eq!(relative_time("en", now, ago(4 * 86_400)), "4 days ago");
        assert_eq!(relative_time("ko", now, ago(5 * 60)), "5분 전");
        assert_eq!(relative_time("en", now, now + std::time::Duration::from_secs(9)), "Just now");
        let old = relative_time("en", now, ago(40 * 86_400));
        assert!(old.len() == 10 && old.starts_with("2026-"), "{old}");
    }

    #[test]
    fn history_search_matches_every_word_ignoring_case() {
        assert!(session_matches("Fix the Bibliography", "bib fix"));
        assert!(session_matches("anything", "  "));
        assert!(!session_matches("Fix the intro", "bib"));
        assert!(session_matches("한글 질문", "질문"));
    }

    #[test]
    fn the_history_list_opens_after_the_bridge_refreshes_its_sessions() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        let dir = std::env::temp_dir().join(format!("pitex-history-refresh-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        agent.session_directory = Some(dir.clone());
        agent.refresh_request_id = Some("r1".into());
        let reply = |id: &str| json!({"type": "response", "id": id, "command": "refresh_sessions", "success": true, "data": {"imported": 1}});
        // Written by the bridge before it replies.
        std::fs::write(dir.join("claude-new.jsonl"), [
            r#"{"type":"session","version":1,"id":"x","cwd":"/p","source":"claude"}"#,
            r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"reply with ok"}]}}"#,
        ].join("\n")).unwrap();
        // A direct Codex mirror from an older build: no setting can open it, so it is not listed.
        std::fs::write(dir.join("codex-old.jsonl"), [
            r#"{"type":"session","version":1,"id":"y","cwd":"/p","source":"codex"}"#,
            r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"old codex chat"}]}}"#,
        ].join("\n")).unwrap();
        agent.handle(&response(reply("stale")));
        assert!(!agent.history_requested, "only the reply the list waits for opens it");
        agent.handle(&response(reply("r1")));
        assert!(agent.history_requested);
        assert_eq!(agent.past_sessions.len(), 1);
        // A signed-out backend refuses the refresh; the list still opens from disk.
        agent.history_requested = false;
        agent.refresh_request_id = Some("r2".into());
        agent.handle(&response(json!({"type": "response", "id": "r2", "command": "refresh_sessions", "success": false, "error": "Sign in to Claude Code"})));
        assert!(agent.history_requested);
        // A turn started before the reply keeps the list closed.
        agent.history_requested = false;
        agent.refresh_request_id = Some("r3".into());
        agent.is_running = true;
        agent.handle(&response(reply("r3")));
        assert!(!agent.history_requested);
        assert!(agent.refresh_request_id.is_none());
        agent.is_running = false;
        assert_eq!(agent.past_sessions[0].title, "reply with ok");
        assert_eq!(agent.past_sessions[0].source, "claude");
        // pi (no bridge) lists at once.
        agent.history_requested = false;
        agent.open_history();
        assert!(agent.history_requested);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_turned_off_backend_row_says_so_instead_of_failing() {
        let mut store = crate::settings::SettingsStore::new(Default::default());
        let mut agent = AgentCoordinator::new(&store);
        agent.catalog_slots.retain(|slot| slot.backend != "agy");
        let session = AgentSessionSummary {
            path: PathBuf::from("/s/agy-x.jsonl"),
            modified: std::time::SystemTime::now(),
            title: "Old".into(),
            source: "agy",
        };
        agent.open_session(&session, &mut store, "en");
        let last = agent.transcript.last().expect("a notice");
        assert_eq!(last.role, TranscriptRole::Notice);
        assert!(last.text.contains("Antigravity") && last.text.contains("turned off"), "{}", last.text);
        assert!(agent.pending_resume.is_none());

        // An enabled backend: switch first, open the row once it is up.
        let claude = AgentSessionSummary { path: PathBuf::from("/s/claude-x.jsonl"), source: "claude", ..session };
        assert!(agent.catalog_slots.iter().any(|slot| slot.backend == "claude"));
        agent.open_session(&claude, &mut store, "en");
        assert_eq!(agent.provider(), "claude");
        assert_eq!(store.agent_provider(), "claude");
        assert_eq!(agent.pending_resume.as_deref(), Some(Path::new("/s/claude-x.jsonl")));
    }

    #[test]
    fn tool_summary_prints_a_compact_fallback_without_json() {
        let summary = json!({"summary": "WebSearch: pitex latex"});
        assert_eq!(
            tool_summary("WebSearch", summary.as_object()),
            "WebSearch: pitex latex"
        );
        let bash = json!({"command": "latexmk main.tex", "description": "Compile the document"});
        assert_eq!(tool_summary("bash", bash.as_object()), "latexmk main.tex");
        let extra = json!({"command": "ls", "description": "list"});
        assert!(tool_summary("custom", extra.as_object()).contains("description"));
    }

    fn feed(agent: &mut AgentCoordinator, event: Value) {
        agent.handle(&PiRPCEvent::new(event.as_object().unwrap().clone()).unwrap());
    }

    #[test]
    fn typed_tool_events_merge_into_one_card() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        feed(&mut agent, json!({"type": "agent_start", "turnId": "t1"}));
        feed(&mut agent, json!({
            "type": "tool_execution_start", "toolCallId": "e1", "toolName": "edit", "turnId": "t1",
            "args": {"path": "/p/chapters/intro.tex"}, "status": "running",
            "detail": {"kind": "edit", "path": "/p/chapters/intro.tex", "oldText": "a", "newText": "b",
                       "diff": "@@ -1,2 +1,3 @@\n a\n-b\n+B\n+C"}
        }));
        let card = agent.transcript.last().unwrap();
        assert_eq!(card.status, TranscriptStatus::Running);
        assert!(card.detail.is_empty(), "a typed card does not repeat the args summary");
        // A later untyped update never replaces the typed kind.
        feed(&mut agent, json!({
            "type": "tool_execution_update", "toolCallId": "e1",
            "partialResult": {"content": [{"type": "text", "text": "working"}]},
            "detail": {"kind": "other", "label": "edit"}
        }));
        feed(&mut agent, json!({
            "type": "tool_execution_end", "toolCallId": "e1", "isError": false, "status": "completed",
            "result": {"content": [{"type": "text", "text": "ok"}]},
            "detail": {"kind": "edit", "diff": "@@ -10,1 +10,2 @@\n-b\n+B\n+C"}
        }));
        let card = agent.transcript.last().unwrap();
        let tool = card.tool.as_ref().unwrap();
        assert_eq!(card.status, TranscriptStatus::Done);
        assert_eq!(tool.kind, "edit");
        assert_eq!(tool.path.as_deref(), Some("/p/chapters/intro.tex"));
        assert_eq!(tool.diff.as_deref(), Some("@@ -10,1 +10,2 @@\n-b\n+B\n+C"));
        assert_eq!(tool.diff_counts(), (2, 1));
        let root = Path::new("/p");
        assert_eq!(tool.title("edit", Some(root), "en"), "Edited chapters/intro.tex");
        assert_eq!(tool.badge("en").as_deref(), Some("+2 -1"));
    }

    #[test]
    fn tool_titles_and_badges_per_kind() {
        let detail = |value: Value| ToolDetail::decode("id", value.as_object().unwrap()).unwrap();
        let root = Some(Path::new("/p"));
        let shell = detail(json!({"kind": "shell", "command": "latexmk -pdf main.tex", "exitCode": 1}));
        assert_eq!(shell.title("bash", root, "en"), "Ran latexmk -pdf main.tex");
        assert_eq!(shell.badge("en").as_deref(), Some("exit 1"));
        let ok = detail(json!({"kind": "shell", "command": "ls", "exitCode": 0}));
        assert_eq!(ok.badge("en"), None);
        let write = detail(json!({"kind": "write", "path": "/p/refs.bib", "diff": "@@ -0,0 +1,1 @@\n+@a{b}"}));
        assert_eq!(write.title("write", root, "en"), "Wrote refs.bib");
        assert_eq!(write.badge("en").as_deref(), Some("+1 -0"));
        let read = detail(json!({"kind": "read", "path": "/p/main.tex", "startLine": 10, "endLine": 40}));
        assert_eq!(read.title("read", root, "en"), "Read main.tex (lines 10-40)");
        let search = detail(json!({"kind": "search", "query": "\\cite", "numMatches": 12}));
        assert_eq!(search.title("Grep", root, "en"), "Searched \"\\cite\" · 12 matches");
        let fetch = detail(json!({"kind": "fetch", "url": "https://ctan.org/pkg/biblatex"}));
        assert_eq!(fetch.title("WebFetch", root, "en"), "Fetched ctan.org");
        let other = detail(json!({"kind": "other", "label": "TodoWrite"}));
        assert_eq!(other.title("TodoWrite", root, "en"), "TodoWrite");
        // Outside the project: the full path, and no Open file target.
        let outside = detail(json!({"kind": "edit", "path": "/etc/hosts"}));
        assert_eq!(outside.title("edit", root, "en"), "Edited /etc/hosts");
        assert_eq!(outside.openable_path(root), None);
        assert_eq!(write.openable_path(root), Some(PathBuf::from("/p/refs.bib")));
        assert_eq!(shell.openable_path(root), None);
        // A huge diff is capped with a meta line the diff parser keeps.
        let huge = format!("@@ -1,1 +1,9000 @@\n{}", "+line\n".repeat(9_000));
        let capped = detail(json!({"kind": "write", "diff": huge})).diff.unwrap();
        assert!(capped.len() <= TOOL_DIFF_CAP + 20);
        assert!(capped.ends_with("\\ diff truncated"));
    }

    /// A command's folder is named when it is not the folder the agent runs
    /// in, however that one is spelled.
    #[test]
    fn a_command_names_a_folder_other_than_the_project() {
        let folder = |cwd: &str, root: Option<&Path>| {
            let tool = ToolDetail { kind: "shell".into(), cwd: Some(cwd.into()), ..Default::default() };
            tool.other_folder(root).map(String::from)
        };
        let root = Some(Path::new("/p"));
        assert_eq!(ToolDetail { kind: "shell".into(), ..Default::default() }.other_folder(root), None);
        for same in ["/p", "/p/", "/p/chapters/..", ".", "./"] {
            assert_eq!(folder(same, root), None, "{same}");
        }
        for other in ["/", "/home/me", "/p/chapters", "/project", "chapters", ".."] {
            assert_eq!(folder(other, root).as_deref(), Some(other));
        }
        assert_eq!(folder("/p", None).as_deref(), Some("/p"), "no project open");
        #[cfg(unix)]
        {
            let real = std::env::temp_dir().join(format!("pitex-folder-{}", std::process::id()));
            let link = real.with_extension("link");
            std::fs::create_dir_all(&real).unwrap();
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert_eq!(folder(real.to_str().unwrap(), Some(&link)), None, "the same folder through a link");
            let _ = std::fs::remove_file(&link);
            let _ = std::fs::remove_dir_all(&real);
        }
    }

    #[test]
    fn canceled_tool_end_marks_the_card_canceled_and_pi_events_still_work() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        feed(&mut agent, json!({
            "type": "tool_execution_start", "toolCallId": "b1", "toolName": "bash",
            "args": {"command": "sleep 9"}, "detail": {"kind": "shell", "command": "sleep 9"}, "status": "running"
        }));
        feed(&mut agent, json!({
            "type": "tool_execution_end", "toolCallId": "b1", "isError": true, "status": "canceled",
            "result": {"content": [{"type": "text", "text": ""}]}
        }));
        assert_eq!(agent.transcript.last().unwrap().status, TranscriptStatus::Canceled);
        // pi's own provider: no detail, no status — today's name + summary row.
        feed(&mut agent, json!({"type": "tool_execution_start", "toolCallId": "p1", "toolName": "bash", "args": {"command": "ls"}}));
        feed(&mut agent, json!({"type": "tool_execution_end", "toolCallId": "p1", "isError": true}));
        let pi = agent.transcript.last().unwrap();
        // An untyped card that keeps the call id, so its open state survives updates.
        let tool = pi.tool.as_ref().unwrap();
        assert_eq!((tool.kind.as_str(), tool.call_id.as_str()), ("other", "p1"));
        assert_eq!(pi.detail, "ls");
        assert_eq!(pi.status, TranscriptStatus::Failed);
        // An untyped bridge card (MCP tool) keeps its arguments too.
        feed(&mut agent, json!({
            "type": "tool_execution_start", "toolCallId": "m1", "toolName": "mcp__x__search",
            "args": {"query": "biblatex"}, "detail": {"kind": "other", "label": "mcp__x__search"}
        }));
        assert!(agent.transcript.last().unwrap().detail.contains("biblatex"));
    }

    #[test]
    fn approval_request_waits_until_the_user_answers() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        let request = json!({
            "type": "approval_request",
            "id": "42",
            "kind": "command",
            "title": "Run command",
            "detail": "ls"
        });
        agent.handle(&PiRPCEvent::new(request.as_object().unwrap().clone()).unwrap());
        let pending = agent.pending_approval.clone().expect("pending");
        assert_eq!(pending.id, "42");
        assert_eq!(pending.detail, "ls");
        agent.respond_to_approval("always_allow");
        assert!(agent.pending_approval.is_none());
        assert_eq!(
            agent.approval_wire,
            vec![json!({"type": "approval_response", "id": "42", "decision": "always_allow"})]
        );
    }

    fn event(value: Value) -> PiRPCEvent {
        PiRPCEvent::new(value.as_object().unwrap().clone()).unwrap()
    }

    #[test]
    fn approval_cards_decode_actions_questions_plan_and_tool_detail() {
        let plan = AgentApprovalRequest::decode(
            json!({
                "type": "approval_request", "id": "p", "kind": "plan", "title": "Review the plan",
                "detail": "## Plan", "plan": "## Plan\n1. Edit",
                "actions": [
                    {"id": "approve_plan", "label": "Approve plan", "behavior": "allow", "variant": "primary"},
                    {"id": "bogus", "label": "x", "behavior": "maybe"},
                    {"id": "keep_planning", "label": "Keep planning", "behavior": "deny"}
                ]
            })
            .as_object()
            .unwrap(),
        );
        assert_eq!(plan.kind, "plan");
        assert_eq!(plan.plan.as_deref(), Some("## Plan\n1. Edit"));
        assert_eq!(
            plan.actions.iter().map(|a| (a.id.as_str(), a.allow, a.variant.as_str())).collect::<Vec<_>>(),
            vec![("approve_plan", true, "primary"), ("keep_planning", false, "")],
            "an action with an unknown behavior is dropped"
        );
        let question = AgentApprovalRequest::decode(
            json!({
                "id": "q", "kind": "question", "title": "Q",
                "questions": [
                    {"id": "0", "header": "Engine", "question": "Which engine?", "multiSelect": false, "allowOther": true,
                     "options": [{"label": "pdfLaTeX", "description": "Fast"}, {"label": ""}, {"label": "LuaLaTeX"}]},
                    {"id": "1", "header": "", "question": ""}
                ]
            })
            .as_object()
            .unwrap(),
        );
        assert_eq!(question.questions.len(), 1, "a question without text is dropped");
        let q = &question.questions[0];
        assert_eq!(q.options, vec![("pdfLaTeX".into(), "Fast".into()), ("LuaLaTeX".into(), String::new())]);
        assert!(q.allow_other && !q.multi_select);
        let edit = AgentApprovalRequest::decode(
            json!({"id": "e", "kind": "file", "title": "Edit files", "detail": "a.tex",
                   "toolDetail": {"kind": "edit", "path": "a.tex", "diff": "@@ -1 +1 @@\n-a\n+b"}})
            .as_object()
            .unwrap(),
        );
        let tool = edit.tool.expect("tool detail");
        assert_eq!((tool.kind.as_str(), tool.diff.as_deref()), ("edit", Some("@@ -1 +1 @@\n-a\n+b")));
        assert!(edit.actions.is_empty() && edit.plan.is_none());
        // Old bridges and pi: only the original four fields.
        let legacy = AgentApprovalRequest::decode(json!({"id": "1"}).as_object().unwrap());
        assert_eq!((legacy.kind.as_str(), legacy.title.as_str()), ("command", "Approval"));
    }

    #[test]
    fn card_answers_carry_the_action_answers_and_feedback() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.handle(&event(json!({"type": "approval_request", "id": "q", "kind": "question", "title": "Q",
            "questions": [{"id": "0", "header": "H", "question": "Which?", "options": [{"label": "A"}], "multiSelect": true}]})));
        agent.handle(&event(json!({"type": "approval_request", "id": "p", "kind": "plan", "title": "Plan", "plan": "x",
            "actions": [{"id": "keep_planning", "label": "Keep planning", "behavior": "deny"}]})));
        let mut answers = Map::new();
        answers.insert("0".into(), json!(["A", "Other text"]));
        agent.answer_approval("q", ApprovalAnswer { decision: "approve".into(), answers, ..Default::default() });
        let keep = agent.pending_approval.clone().unwrap().actions[0].clone();
        agent.answer_approval("p", ApprovalAnswer::action(&keep, Some("  Also the abstract. ".into())));
        assert_eq!(
            agent.approval_wire,
            vec![
                json!({"type": "approval_response", "id": "q", "decision": "approve", "answers": {"0": ["A", "Other text"]}}),
                json!({"type": "approval_response", "id": "p", "decision": "deny", "actionId": "keep_planning",
                       "message": "Also the abstract."}),
            ]
        );
        let always = ApprovalAction { id: "always_allow".into(), label: String::new(), allow: true, variant: String::new() };
        assert_eq!(ApprovalAnswer::action(&always, None).decision, "always_allow");
        let once = ApprovalAction { id: "allow_once".into(), label: String::new(), allow: true, variant: String::new() };
        assert_eq!(ApprovalAnswer::action(&once, None).decision, "approve");
    }

    #[test]
    fn approval_resolved_drops_the_card_the_bridge_settled() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.handle(&approval_event("1", "first"));
        agent.handle(&approval_event("2", "second"));
        agent.handle(&event(json!({"type": "approval_resolved", "id": "1", "outcome": "cancelled"})));
        assert_eq!(agent.pending_approval.as_ref().map(|a| a.id.as_str()), Some("2"));
        agent.handle(&event(json!({"type": "approval_resolved", "id": "9", "outcome": "cancelled"})));
        agent.handle(&event(json!({"type": "approval_resolved", "id": "2", "outcome": "denied"})));
        assert!(agent.pending_approval.is_none());
        assert!(agent.approval_sent.is_empty(), "a settled card is never answered again");
    }

    #[test]
    fn an_answer_for_a_settled_card_does_not_reach_the_next_request() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.handle(&approval_event("1", "question"));
        agent.handle(&approval_event("2", "edit"));
        agent.handle(&event(json!({"type": "approval_resolved", "id": "1", "outcome": "cancelled"})));
        agent.answer_approval("1", ApprovalAnswer::decision("approve"));
        assert!(agent.approval_sent.is_empty(), "the click on card 1 is dropped");
        assert_eq!(agent.pending_approval.as_ref().map(|a| a.id.as_str()), Some("2"));
        agent.answer_approval("2", ApprovalAnswer::decision("deny"));
        assert_eq!(agent.approval_sent, vec![("2".into(), "deny".into())]);
    }

    #[test]
    fn mode_comes_from_mode_changed_and_select_mode_only_picks_listed_modes() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        assert!(agent.mode.is_none(), "pi reports no mode: no picker");
        agent.handle(&event(json!({"type": "mode_changed", "mode": {"id": "default", "options": [
            {"id": "default", "label": "Ask before edits"}, {"id": "accept-edits"}, {"id": "plan", "label": "Plan"}]}})));
        let mode = agent.mode.clone().expect("mode");
        assert_eq!(mode.options[1], ("accept-edits".into(), "accept-edits".into()));
        assert!(!mode.auto_applies_edits());
        agent.select_mode("bypassPermissions");
        assert_eq!(agent.mode.as_ref().unwrap().id, "default", "a mode the bridge did not list is ignored");
        agent.select_mode("accept-edits");
        assert!(agent.mode.as_ref().unwrap().auto_applies_edits());
        assert_eq!(AgentMode::label_key("acceptEdits", "Accept edits"), Some("assistant.mode.accept_edits"));
        assert_eq!(AgentMode::label_key("default", "Ask before edits"), Some("assistant.mode.default"));
        assert_eq!(AgentMode::label_key("default", "Default"), Some("assistant.mode.cli_default"), "unisolated CLI default");
        assert_eq!(AgentMode::label_key("auto", "Auto"), None);
        let agy_ask = AgentMode {
            id: "default".into(),
            options: vec![
                ("default".into(), "Ask before edits".into()),
                ("accept-edits".into(), "Accept edits".into()),
                ("plan".into(), "Plan".into()),
            ],
        };
        assert!(!agy_ask.auto_applies_edits(), "isolated agy default asks before edits");
        let agy_unisolated = AgentMode { id: "default".into(), options: vec![("default".into(), "Default".into())] };
        assert!(agy_unisolated.auto_applies_edits(), "unisolated CLI default edits without asking");
        assert_eq!(
            PiRPCCommand::SetMode { mode_id: "plan".into() }.object(),
            json!({"type": "set_mode", "modeId": "plan"})
        );
        agent.handle(&event(json!({"type": "mode_changed", "mode": {"id": "x", "options": []}})));
        assert!(agent.mode.is_none(), "no options: no picker");
    }

    #[test]
    fn approval_requests_queue_in_order() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.handle(&approval_event("1", "first"));
        agent.handle(&approval_event("2", "second"));
        let head = agent.pending_approval.clone().expect("head");
        assert_eq!(head.id, "1");
        assert_eq!(head.detail, "first");
        agent.respond_to_approval("approve");
        let next = agent.pending_approval.clone().expect("second");
        assert_eq!(next.id, "2");
        assert_eq!(next.detail, "second");
        agent.respond_to_approval("deny");
        assert!(agent.pending_approval.is_none());
    }

    #[test]
    fn repeated_approval_id_keeps_its_place() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.handle(&approval_event("1", "old"));
        agent.handle(&approval_event("2", "other"));
        agent.handle(&approval_event("1", "updated"));
        let head = agent.pending_approval.clone().expect("head");
        assert_eq!(head.id, "1");
        assert_eq!(head.detail, "updated");
        agent.respond_to_approval("approve");
        assert_eq!(agent.pending_approval.as_ref().map(|item| item.id.as_str()), Some("2"));
    }

    #[test]
    fn stop_and_new_session_deny_every_queued_approval() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.handle(&approval_event("7", "edit"));
        agent.handle(&approval_event("8", "shell"));
        agent.stop();
        assert!(agent.pending_approval.is_none());
        assert_eq!(
            agent.approval_sent,
            vec![("7".into(), "deny".into()), ("8".into(), "deny".into())]
        );
        agent.respond_to_approval("approve");
        assert!(agent.pending_approval.is_none());

        agent.approval_sent.clear();
        agent.handle(&approval_event("9", "again"));
        agent.handle(&approval_event("10", "later"));
        agent.new_session();
        assert!(agent.pending_approval.is_none());
        assert_eq!(
            agent.approval_sent,
            vec![("9".into(), "deny".into()), ("10".into(), "deny".into())]
        );
    }

    fn queue_agent(steer: bool) -> AgentCoordinator {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.capabilities = AgentCapabilities { steer, images: true, ..Default::default() };
        agent
    }

    fn png() -> crate::composer::AgentImage {
        crate::composer::AgentImage::new("red.png", "image/png", &[137, 80, 78, 71], 0).unwrap()
    }

    fn delta(kind: &str, index: i64, text: &str) -> PiRPCEvent {
        event(json!({"type": "message_update", "assistantMessageEvent": {"type": kind, "contentIndex": index, "delta": text}}))
    }

    /// An agent whose editor shows `doc` (a ~90 KB main.tex) and lists 200 project files.
    fn context_agent(doc: &std::rc::Rc<std::cell::RefCell<String>>) -> AgentCoordinator {
        let mut agent = queue_agent(false);
        let doc = doc.clone();
        agent.context_provider = Some(Box::new(move || AgentContextSnapshot {
            active_path: Some("main.tex".into()),
            active_text: Some(doc.borrow().clone()),
            project_files: (0..200).map(|i| format!("chapters/section-{i}.tex")).collect(),
            ..Default::default()
        }));
        agent
    }

    fn big_document() -> String {
        (0..1600).map(|i| format!("Line {i:04} of the thesis, with enough words to fill it.\n")).collect()
    }

    /// Sends `text` and lets the turn finish; returns the bytes that went out.
    fn turn(agent: &mut AgentCoordinator, text: &str) -> String {
        agent.submit(text, Vec::new(), false);
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "agent_end"})));
        agent.prompt_wire.last().unwrap()["message"].as_str().unwrap().to_string()
    }

    #[test]
    fn envelope_sends_the_document_once_per_session() {
        let doc = std::rc::Rc::new(std::cell::RefCell::new(big_document()));
        let mut agent = context_agent(&doc);
        let first = turn(&mut agent, "a");
        let second = turn(&mut agent, "b");
        assert!(first.len() > 90_000, "the first turn carries the document: {}", first.len());
        assert!(second.len() < 1_000, "an unchanged document is not resent: {} bytes", second.len());
        assert!(second.contains("unchanged"), "{second}");
        for (message, prompt) in [(&first, "a"), (&second, "b")] {
            assert!(message.starts_with("<editor-context>"));
            let wrapped = json!({"role": "user", "content": message});
            assert_eq!(user_prompt_text(wrapped.as_object().unwrap()), prompt);
        }
    }

    #[test]
    fn envelope_sends_only_the_changed_lines() {
        let doc = std::rc::Rc::new(std::cell::RefCell::new(big_document()));
        let mut agent = context_agent(&doc);
        turn(&mut agent, "a");
        let edited = doc.borrow().replace("Line 0700 of the thesis", "Line 0700 now cites Knuth");
        *doc.borrow_mut() = edited;
        let second = turn(&mut agent, "b");
        assert!(second.len() < 2_000, "one edited line is a small delta: {} bytes", second.len());
        assert!(second.contains("1 line(s) from line 701"), "{second}");
        assert!(second.contains("Line 0700 now cites Knuth"), "{second}");
        // The session may have compacted the base away without telling us (bridge CLIs).
        assert!(second.contains("read the file if"), "a delta says how to recover its base: {second}");
        // A rewrite of most of the file goes out whole.
        let rewritten = doc.borrow().replace("thesis", "dissertation");
        *doc.borrow_mut() = rewritten;
        assert!(turn(&mut agent, "c").len() > 90_000);
    }

    #[test]
    fn envelope_resends_everything_after_the_session_loses_history() {
        let doc = std::rc::Rc::new(std::cell::RefCell::new(big_document()));
        let lose_history: [(&str, fn(&mut AgentCoordinator)); 4] = [
            ("new chat", |a| a.clear_transcript()),
            ("compaction", |a| a.handle(&event(json!({"type": "compaction_end", "result": {}})))),
            ("refused prompt", |a| {
                a.handle(&event(json!({"type": "response", "command": "prompt", "success": false, "error": "busy"})))
            }),
            ("turn error", |a| a.push_turn_error(crate::turn_state::ErrorCode::Crashed, "exited".into())),
        ];
        for (label, lose) in lose_history {
            let mut agent = context_agent(&doc);
            turn(&mut agent, "a");
            assert!(turn(&mut agent, "b").len() < 1_000, "{label}: baseline");
            lose(&mut agent);
            assert!(turn(&mut agent, "c").len() > 90_000, "{label}: the next turn sends everything again");
        }
    }

    #[test]
    fn a_compaction_that_did_not_happen_keeps_what_was_sent() {
        let doc = std::rc::Rc::new(std::cell::RefCell::new(big_document()));
        for end in [
            json!({"type": "compaction_end", "reason": "manual", "aborted": true}),
            json!({"type": "compaction_end", "reason": "manual", "errorMessage": "Compaction failed: Nothing to compact (session too small)"}),
        ] {
            let mut agent = context_agent(&doc);
            turn(&mut agent, "a");
            agent.handle(&event(end.clone()));
            assert!(turn(&mut agent, "b").len() < 1_000, "the history is intact, so nothing is resent: {end}");
        }
        let mut agent = context_agent(&doc);
        agent.handle(&event(json!({"type": "compaction_end", "errorMessage": "Compaction failed: Nothing to compact (session too small)"})));
        assert_eq!(agent.transcript.last().unwrap().text, "Compaction failed: Nothing to compact (session too small)");
        agent.handle(&event(json!({"type": "compaction_end", "errorMessage": "model unavailable"})));
        assert_eq!(agent.transcript.last().unwrap().text, "Compaction failed: model unavailable");
    }

    #[test]
    fn changed_lines_finds_the_one_edited_region() {
        let old = "a\nb\nc\nd\ne\nf\n";
        assert_eq!(changed_lines(old, "A\nb\nc\nd\ne\nf\n"), Some((1, 1, "A".into())), "head");
        assert_eq!(changed_lines(old, "a\nb\nc\nd\ne\nf\ng\n"), Some((7, 0, "g".into())), "appended line");
        assert_eq!(changed_lines(old, "a\nb\ne\nf\n"), Some((3, 2, String::new())), "deleted lines");
        assert_eq!(changed_lines("a\nb\nb\nc", "a\nb\nc"), Some((3, 1, String::new())), "repeated lines do not overlap");
        assert_eq!(changed_lines(old, "x\ny\nz\n"), None, "most of the file changed");
    }

    /// Measurement: bytes sent over ten turns on a ~90 KB document, one edit every third turn.
    #[test]
    fn envelope_bytes_over_ten_turns() {
        let doc = std::rc::Rc::new(std::cell::RefCell::new(big_document()));
        let mut agent = context_agent(&doc);
        let mut total = 0;
        for i in 0..10 {
            if i > 0 && i % 3 == 0 {
                let edited = doc.borrow().replace(&format!("Line {:04} of", i * 100), &format!("Line {:04} edited", i * 100));
                *doc.borrow_mut() = edited;
            }
            total += turn(&mut agent, &format!("question {i}")).len();
        }
        println!("envelope bytes over ten turns: {total}");
        assert!(total < 200_000, "ten turns resend the document: {total} bytes");
    }

    #[test]
    fn text_then_a_tool_then_more_text_is_two_rows_without_a_repeat() {
        let mut agent = queue_agent(false);
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "message_start", "message": {"role": "assistant", "modelName": "Claude Sonnet 4.5"}})));
        agent.handle(&delta("text_start", 0, ""));
        agent.handle(&delta("text_delta", 0, "First."));
        agent.handle(&event(json!({"type": "tool_execution_start", "toolCallId": "t1", "toolName": "read", "args": {"path": "main.tex"}})));
        agent.handle(&event(json!({"type": "tool_execution_end", "toolCallId": "t1", "isError": false, "result": {"content": []}})));
        agent.handle(&delta("text_start", 1, ""));
        agent.handle(&delta("text_delta", 1, "Second."));
        // An older bridge put the whole turn's text in message_end.
        agent.handle(&event(json!({"type": "message_end", "message": {"role": "assistant", "content": [{"type": "text", "text": "First.Second."}]}})));
        agent.handle(&event(json!({"type": "agent_end", "outcome": "completed"})));
        let rows: Vec<(TranscriptRole, &str)> = agent.transcript.iter().map(|e| (e.role, e.text.as_str())).collect();
        assert_eq!(rows, vec![(TranscriptRole::Assistant, "First."), (TranscriptRole::Tool, ""), (TranscriptRole::Assistant, "Second.")]);
        assert!(agent.transcript.iter().all(|e| e.status != TranscriptStatus::Streaming), "no row is left streaming");
        assert_eq!(agent.transcript[0].title, "Pitex Agent · Claude Sonnet 4.5", "the answering model, not the picker alias");
        // A message_end for a row that never streamed still fills it.
        agent.handle(&event(json!({"type": "message_start", "message": {"role": "assistant"}})));
        agent.handle(&event(json!({"type": "message_end", "message": {"role": "assistant", "content": [{"type": "text", "text": "Only end"}]}})));
        assert_eq!(agent.transcript.last().unwrap().text, "Only end");
    }

    #[test]
    fn a_stopped_answer_is_shown_once() {
        let end = |text: &str| event(json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "error",
            "content": [{"type": "text", "text": text}], "errorMessage": "Claude Code stopped before finishing."}}));
        let answers = |agent: &AgentCoordinator| -> Vec<String> {
            agent.transcript.iter().filter(|e| e.role == TranscriptRole::Assistant).map(|e| e.text.clone()).collect()
        };
        let mut agent = queue_agent(false);
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "message_start", "message": {"role": "assistant"}})));
        agent.handle(&delta("thinking_start", 0, ""));
        agent.handle(&delta("text_start", 1, ""));
        agent.handle(&delta("text_delta", 1, "Partial"));
        agent.stop();
        assert!(!agent.is_running && agent.queue.paused);
        assert!(agent.transcript.iter().all(|e| e.status == TranscriptStatus::Done), "nothing is left streaming");
        // What was on its way when Stop was pressed belongs to the same row.
        agent.handle(&delta("text_delta", 1, " answer"));
        agent.handle(&end("Partial answer"));
        assert_eq!(answers(&agent), ["Partial answer"]);
        agent.handle(&event(json!({"type": "turn_end"})));
        agent.handle(&event(json!({"type": "agent_end", "outcome": "canceled"})));

        // The next message is another one, also with the same text and none of it streamed.
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "message_start", "message": {"role": "assistant"}})));
        agent.handle(&end("Partial answer"));
        assert_eq!(answers(&agent), ["Partial answer", "Partial answer"]);

        // Neither the end of the stopped message nor of its turn came.
        agent.handle(&event(json!({"type": "message_start", "message": {"role": "assistant"}})));
        agent.handle(&delta("text_start", 0, ""));
        agent.handle(&delta("text_delta", 0, "Cut"));
        agent.is_running = true;
        agent.stop();
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "message_start", "message": {"role": "assistant"}})));
        agent.handle(&end("Next"));
        assert_eq!(answers(&agent)[2..], ["Cut", "Next"]);

        // Stopped before any text came: the end still brings it.
        agent.handle(&event(json!({"type": "message_start", "message": {"role": "assistant"}})));
        agent.is_running = true;
        agent.stop();
        agent.handle(&end("Late"));
        assert_eq!(answers(&agent)[2..], ["Cut", "Next", "Late"]);
    }

    #[test]
    fn thinking_closes_with_its_duration_when_the_answer_starts() {
        let mut agent = queue_agent(false);
        agent.handle(&event(json!({"type": "message_start", "message": {"role": "assistant"}})));
        agent.handle(&delta("thinking_start", 0, ""));
        agent.handle(&delta("thinking_delta", 0, "plan"));
        assert_eq!(agent.transcript[0].status, TranscriptStatus::Streaming);
        assert_eq!(agent.transcript[0].meta, EntryMeta::Thought { seconds: None });
        agent.handle(&delta("text_delta", 1, "Answer"));
        assert_eq!(agent.transcript[0].status, TranscriptStatus::Done);
        assert_eq!(agent.transcript[0].meta, EntryMeta::Thought { seconds: Some(0) });
        // A tool call after a thought also closes it.
        agent.handle(&delta("thinking_start", 2, ""));
        agent.handle(&event(json!({"type": "tool_execution_start", "toolCallId": "t", "toolName": "bash", "args": {}})));
        assert_eq!(agent.transcript[2].status, TranscriptStatus::Done);
    }

    #[test]
    fn usage_update_feeds_the_meter_and_stats_are_the_fallback() {
        let mut agent = queue_agent(false);
        assert!(agent.context_meter().is_none());
        agent.session_stats = Some(PiSessionStats { context_tokens: Some(50), context_window: Some(100), ..Default::default() });
        assert_eq!(agent.context_meter().unwrap().percent, 50.0, "pi: pulled stats");
        agent.handle(&event(json!({"type": "usage_update", "contextUsed": 150_000, "contextMax": 200_000, "costUsd": 0.5})));
        let meter = agent.context_meter().unwrap();
        assert_eq!((meter.label().as_str(), meter.band()), ("75% · 150k/200k", crate::turn_state::MeterBand::Warning));
        agent.handle(&event(json!({"type": "usage_update", "contextUsed": 190_000})));
        assert_eq!(agent.context_meter().unwrap().band(), crate::turn_state::MeterBand::Danger);
        assert_eq!(agent.usage.cost_usd, Some(0.5));
    }

    fn commands_reply(commands: serde_json::Value) -> PiRPCEvent {
        event(json!({"type": "response", "command": "get_commands", "success": true, "data": {"commands": commands}}))
    }

    #[test]
    fn pi_compact_goes_to_pi_as_its_compact_command() {
        let mut agent = queue_agent(false);
        agent.agent_provider = "pi".into();
        agent.handle(&commands_reply(json!([{"name": "skill:latex-compile", "source": "skill"}])));
        assert!(agent.commands.iter().any(|c| c.name == "compact"), "the composer offers /compact");
        agent.submit("/compact", Vec::new(), false);
        agent.submit("/compact  keep the proofs ", Vec::new(), false);
        assert_eq!(agent.prompt_wire, vec![json!({"type": "compact"}), json!({"type": "compact", "customInstructions": "keep the proofs"})]);
        assert!(agent.transcript.iter().all(|e| e.role != TranscriptRole::User), "pi keeps no prompt for it");
        // A turn is running: nothing goes out, and the panel says why.
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.submit("/compact", Vec::new(), false);
        assert_eq!(agent.prompt_wire.len(), 2);
        assert!(agent.status_message.is_some());
        // Not the command: a longer name is still a prompt.
        agent.handle(&event(json!({"type": "agent_end"})));
        agent.submit("/compactify", Vec::new(), false);
        assert_eq!(agent.prompt_wire[2]["type"], "prompt");
    }

    #[test]
    fn a_bridge_compact_stays_a_prompt() {
        for (provider, listed) in [("claude", json!([{"name": "compact", "source": "claude"}])), ("agy", json!([]))] {
            let mut agent = queue_agent(false);
            agent.agent_provider = provider.into();
            agent.handle(&commands_reply(listed));
            agent.submit("/compact", Vec::new(), false);
            assert_eq!(agent.prompt_wire[0]["type"], "prompt", "{provider}");
            assert_eq!(agent.prompt_wire[0]["message"], "/compact", "{provider}");
        }
    }

    #[test]
    fn a_failed_turn_offers_retry_with_the_same_message_and_images() {
        let mut agent = queue_agent(false);
        agent.submit("fix the bib", vec![png()], false);
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "agent_end", "outcome": "failed", "code": "rate_limited", "error": "API Error: 429"})));
        let error = agent.transcript.last().unwrap();
        assert_eq!(error.text, "API Error: 429");
        assert!(matches!(&error.meta, EntryMeta::TurnError { code: crate::turn_state::ErrorCode::RateLimited, retry: true, .. }));
        agent.retry();
        assert_eq!(agent.prompt_wire.len(), 2);
        assert_eq!(agent.prompt_wire[0]["images"], agent.prompt_wire[1]["images"]);
        assert!(agent.prompt_wire[1]["message"].as_str().unwrap().contains("fix the bib"));
        assert!(
            agent.transcript.iter().all(|e| !matches!(e.meta, EntryMeta::TurnError { retry: true, .. })),
            "Retry goes away once the message went out again"
        );
        // Stop is not a failure: a plain notice, no Retry.
        agent.handle(&event(json!({"type": "agent_start"})));
        let user = agent.transcript.last().unwrap();
        assert_eq!((user.role, user.text.as_str(), user.images.len()), (TranscriptRole::User, "fix the bib", 1));
        agent.handle(&event(json!({"type": "agent_end", "outcome": "canceled", "messages": [{"role": "assistant", "stopReason": "error", "errorMessage": "[Request interrupted by user]"}]})));
        let stopped = agent.transcript.last().unwrap();
        assert_eq!((stopped.role, stopped.status, &stopped.meta), (TranscriptRole::Notice, TranscriptStatus::Done, &EntryMeta::None));
        // pi sends no outcome: its error still gets the row, as `other`.
        agent.handle(&event(json!({"type": "agent_end", "messages": [{"role": "assistant", "stopReason": "error", "errorMessage": "boom"}]})));
        assert!(matches!(agent.transcript.last().unwrap().meta, EntryMeta::TurnError { code: crate::turn_state::ErrorCode::Other, .. }));
        // Like Mac: a completed turn gets no error row, whatever its last message says.
        let rows = agent.transcript.len();
        agent.handle(&event(json!({"type": "agent_end", "outcome": "completed", "messages": [{"role": "assistant", "stopReason": "error", "errorMessage": "late"}]})));
        assert_eq!(agent.transcript.len(), rows);
    }

    #[test]
    fn a_message_sent_while_the_agent_starts_waits_in_the_queue_and_goes_out_once_it_runs() {
        let mut agent = queue_agent(false);
        agent.connection = Connection::Connecting;
        agent.submit("hello", Vec::new(), false);
        assert!(agent.prompt_wire.is_empty(), "nothing can go out yet");
        assert_eq!(agent.queue.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), vec!["hello"]);
        assert_eq!(agent.status_message, None, "no 'not running' error for a starting agent");
        assert!(agent.transcript.iter().all(|e| e.role != TranscriptRole::User), "the bubble comes once it is sent");
        agent.connection = Connection::Ready;
        agent.open_pending_session();
        assert_eq!(agent.prompt_wire.len(), 1);
        assert!(agent.prompt_wire[0]["message"].as_str().unwrap().contains("hello"));
    }

    #[test]
    fn a_message_sent_to_a_failed_or_missing_agent_stays_queued_with_the_reason() {
        for (connection, reason) in [
            (Connection::Failed("Claude Code was not found.".into()), "Claude Code was not found."),
            (Connection::PiMissing, "Pitex Agent is not installed yet"),
        ] {
            let mut agent = queue_agent(false);
            agent.connection = connection;
            agent.submit("hello", Vec::new(), false);
            assert!(agent.prompt_wire.is_empty());
            assert_eq!(agent.queue.items.len(), 1, "kept, never dropped");
            assert!(agent.status_message.as_deref().unwrap_or_default().starts_with(reason));
        }
    }

    #[test]
    fn send_now_waits_for_the_agent_too() {
        let mut agent = queue_agent(false);
        agent.connection = Connection::Connecting;
        agent.submit("hello", Vec::new(), false);
        assert!(!agent.can_send_queued_now(), "Send now would only move the row to the back");
    }

    #[test]
    fn with_every_backend_off_a_message_waits_in_the_queue() {
        let mut agent = queue_agent(false);
        agent.launch_idle = true;
        agent.submit("hello", Vec::new(), false);
        assert!(agent.prompt_wire.is_empty());
        assert_eq!(agent.queue.items.len(), 1);
        assert!(agent.status_message.is_some());
    }

    #[test]
    fn a_crash_retry_goes_out_before_the_queue_and_the_queue_follows_its_turn() {
        let mut agent = queue_agent(false);
        agent.last_sent = Some(("cut off".into(), Vec::new()));
        agent.pending_retry = true;
        agent.queue.enqueue("next", Vec::new());
        agent.connection = Connection::Ready;
        agent.open_pending_session();
        assert_eq!(agent.prompt_wire.len(), 1, "only the retried message");
        assert!(agent.prompt_wire[0]["message"].as_str().unwrap().contains("cut off"));
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "agent_end"})));
        assert_eq!(agent.prompt_wire.len(), 2);
        assert!(agent.prompt_wire[1]["message"].as_str().unwrap().contains("next"));
    }

    #[test]
    fn a_reopened_chat_gets_the_waiting_message_after_its_messages_load() {
        for reopened in [true, false] {
            let mut agent = queue_agent(false);
            agent.pending_resume = Some(PathBuf::from("/nowhere/pi-old.jsonl"));
            agent.queue.enqueue("next", Vec::new());
            agent.connection = Connection::Ready;
            agent.open_pending_session();
            assert_eq!(agent.prompt_wire.len(), 1, "not into the chat while it is being swapped");
            let switch = agent.switch_request_id.clone().unwrap();
            assert_eq!(agent.prompt_wire.remove(0)["type"], "switch_session");
            if reopened {
                agent.messages_request_id = Some("m".into());
                agent.handle(&response(json!({"type": "response", "id": "m", "command": "get_messages", "success": true, "data": {"messages": []}})));
            } else {
                agent.handle(&response(json!({"type": "response", "id": switch, "command": "switch_session", "success": false, "error": "gone"})));
                // R10L-06: the chat still open is drawn again first.
                assert_eq!(agent.prompt_wire.len(), 1);
                assert_eq!(agent.prompt_wire.remove(0)["type"], "get_messages");
                let id = agent.messages_request_id.clone().unwrap();
                agent.handle(&response(json!({"type": "response", "id": id, "command": "get_messages", "success": true, "data": {"messages": []}})));
            }
            assert_eq!(agent.prompt_wire.len(), 1, "reopened={reopened}");
            assert!(agent.prompt_wire[0]["message"].as_str().unwrap().contains("next"));
        }
    }

    /// R11M-02: the reply to the History pick that is out, and to the messages it loads.
    fn answer_switch(agent: &mut AgentCoordinator, success: bool, messages: Value) {
        let id = agent.switch_request_id.clone().unwrap();
        agent.handle(&response(json!({"type": "response", "id": id, "command": "switch_session", "success": success, "error": "gone", "data": {}})));
        let id = agent.messages_request_id.clone().unwrap();
        agent.handle(&response(json!({"type": "response", "id": id, "command": "get_messages", "success": true, "data": {"messages": messages}})));
    }

    fn prompts(agent: &AgentCoordinator) -> Vec<&Value> {
        agent.prompt_wire.iter().filter(|sent| sent["type"] == "prompt").collect()
    }

    #[test]
    fn a_message_typed_while_a_history_chat_opens_waits_for_it() {
        let mut agent = queue_agent(true);
        agent.resume(Path::new("/s/b.jsonl"));
        for now in [false, true] {
            agent.submit("for B", Vec::new(), now);
        }
        assert!(prompts(&agent).is_empty(), "the backend is still in the chat before it");
        assert_eq!(agent.queue.items.len(), 2);
        assert!(!agent.can_send_queued_now());
        // Another pick meanwhile: the first one's reply changes nothing.
        let first = agent.switch_request_id.clone().unwrap();
        agent.resume(Path::new("/s/c.jsonl"));
        agent.submit("for C", Vec::new(), false);
        agent.handle(&response(json!({"type": "response", "id": first, "command": "switch_session", "success": true, "data": {}})));
        assert!(prompts(&agent).is_empty());
        answer_switch(&mut agent, true, json!([{"role": "user", "content": "old question in C"}]));
        assert_eq!(prompts(&agent).len(), 1);
        assert!(prompts(&agent)[0]["message"].as_str().unwrap().contains("for C"));
        // The chat is open: the next message goes out as usual.
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "agent_end"})));
        agent.drain_request = None;
        agent.submit("again", Vec::new(), false);
        assert_eq!(prompts(&agent).len(), 2);
    }

    /// The relaunch reopens a picked chat without an id of its own.
    #[test]
    fn a_restart_after_a_history_pick_still_sends_what_waits() {
        let mut agent = queue_agent(false);
        agent.resume(Path::new("/s/b.jsonl"));
        answer_switch(&mut agent, true, json!([{"role": "user", "content": "old question in B"}]));
        agent.session_file = Some("/s/b.jsonl".into());
        agent.restart();
        agent.pending_resume = Some("/s/b.jsonl".into());
        agent.open_pending_session();
        agent.submit("next", Vec::new(), false);
        assert!(prompts(&agent).is_empty());
        agent.messages_request_id = None;
        agent.handle(&response(json!({"type": "response", "command": "switch_session", "success": true, "data": {}})));
        let id = agent.messages_request_id.clone().unwrap();
        agent.handle(&response(json!({"type": "response", "id": id, "command": "get_messages", "success": true, "data": {"messages": []}})));
        assert_eq!(prompts(&agent).len(), 1);
    }

    #[test]
    fn a_message_for_a_chat_that_does_not_open_stays_out_of_the_one_before_it() {
        let mut agent = queue_agent(false);
        agent.resume(Path::new("/s/b.jsonl"));
        agent.submit("for B", Vec::new(), false);
        answer_switch(&mut agent, false, json!([{"role": "user", "content": "first question in A"}]));
        assert!(prompts(&agent).is_empty());
        assert_eq!(user_rows(&agent), vec!["first question in A"]);
        assert!(agent.can_send_queued_now(), "the user may still send it here");
    }

    /// The bridge emptied its copy of the chat before (Antigravity's failed session/load) but the
    /// next message still goes to that chat: it stays on screen, and what was typed waits.
    #[test]
    fn a_history_chat_that_does_not_open_keeps_the_chat_before_on_screen() {
        let mut agent = queue_agent(false);
        agent.submit("first question in A", Vec::new(), false);
        let sent = agent.prompt_in_flight.clone().unwrap();
        agent.handle(&response(json!({"type": "response", "id": sent, "command": "prompt", "success": true})));
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "agent_end"})));
        agent.resume(Path::new("/s/b.jsonl"));
        agent.submit("for B", Vec::new(), false);
        answer_switch(&mut agent, false, json!([]));
        assert_eq!(user_rows(&agent), vec!["first question in A"]);
        assert_eq!(prompts(&agent).len(), 1, "nothing more went to chat A");
        assert!(agent.queue.paused && agent.queue.items[0].text == "for B");
    }

    /// R15L-73: switching to a history chat is blocked while a prompt is in flight,
    /// and succeeds cleanly once the in-flight prompt is acknowledged.
    #[test]
    fn a_history_chat_opened_before_a_sent_message_starts_takes_messages() {
        let mut agent = queue_agent(false);
        agent.submit("first", Vec::new(), false);
        let sent = agent.prompt_in_flight.clone().unwrap();
        agent.resume(Path::new("/s/b.jsonl"));
        assert!(
            agent.switch_request_id.is_none(),
            "R15L-73: resume must be blocked while a prompt is in flight"
        );
        agent.handle(&response(json!({"type": "response", "id": sent, "command": "prompt", "success": true})));
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "agent_end"})));
        agent.resume(Path::new("/s/b.jsonl"));
        answer_switch(&mut agent, true, json!([]));
        agent.submit("second", Vec::new(), false);
        assert_eq!(prompts(&agent).len(), 2, "{:?}", agent.queue.items.iter().map(|i| &i.text).collect::<Vec<_>>());
    }

    #[test]
    fn a_chat_that_never_loads_does_not_hold_messages_for_good() {
        let mut agent = queue_agent(false);
        agent.resume(Path::new("/s/b.jsonl"));
        agent.submit("for B", Vec::new(), false);
        let id = agent.switch_request_id.clone().unwrap();
        agent.handle(&response(json!({"type": "response", "id": id, "command": "switch_session", "success": true, "data": {}})));
        let id = agent.messages_request_id.clone().unwrap();
        agent.handle(&response(json!({"type": "response", "id": id, "command": "get_messages", "success": false, "error": "unreadable"})));
        assert_eq!(prompts(&agent).len(), 1);

        // A chat too long to read: its messages arrive as a line over the cap.
        let mut agent = queue_agent(false);
        agent.resume(Path::new("/s/long.jsonl"));
        agent.submit("for the long chat", Vec::new(), false);
        let id = agent.switch_request_id.clone().unwrap();
        agent.handle(&response(json!({"type": "response", "id": id, "command": "switch_session", "success": true, "data": {}})));
        agent.handle(&response(json!({"type": "line_too_long"})));
        assert_eq!(prompts(&agent).len(), 1);

        agent.resume(Path::new("/s/c.jsonl"));
        agent.process_did_exit();
        assert!(!agent.is_busy(), "the reply never comes");
    }

    #[test]
    fn a_crash_mid_chat_leaves_an_error_row_with_retry() {
        let mut agent = queue_agent(false);
        agent.submit("hello", Vec::new(), false);
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.process_did_exit();
        assert!(matches!(
            agent.transcript.last().unwrap().meta,
            EntryMeta::TurnError { code: crate::turn_state::ErrorCode::Crashed, retry: true, .. }
        ));
        // A new message before the relaunch replaces the pending Retry (no double send).
        agent.retry();
        assert!(agent.pending_retry);
        agent.submit("another", Vec::new(), false);
        assert!(!agent.pending_retry);
    }

    /// A crashed claude chat whose bridge named its session file in the prompt reply.
    fn crashed_chat(name: &str) -> (AgentCoordinator, PathBuf) {
        let dir = std::env::temp_dir().join(format!("pitex-retry-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(name);
        std::fs::write(&file, "{}\n").unwrap();
        let mut agent = queue_agent(false);
        agent.set_agent_provider("claude");
        agent.submit("hello", Vec::new(), false);
        let id = agent.prompt_in_flight.clone().unwrap();
        agent.handle(&response(json!({"type": "response", "id": id, "command": "prompt", "success": true, "data": {"sessionFile": file}})));
        agent.process_did_exit();
        (agent, file)
    }

    fn accept_last_prompt(agent: &mut AgentCoordinator) {
        let id = agent.prompt_in_flight.clone().unwrap();
        agent.handle(&response(json!({"type": "response", "id": id, "command": "prompt", "success": true})));
    }

    fn user_rows(agent: &AgentCoordinator) -> Vec<&str> {
        agent.transcript.iter().filter(|e| e.role == TranscriptRole::User).map(|e| e.text.as_str()).collect()
    }

    /// Retry on `agent` up to the reopened chat's messages: `saved` is what the backend replays.
    fn reopen_after_retry(agent: &mut AgentCoordinator, saved: Value) {
        agent.retry();
        assert!(agent.pending_resume.is_some(), "the relaunch reopens the crashed chat");
        agent.open_pending_session();
        assert_eq!(agent.prompt_wire.last().unwrap()["type"], "switch_session");
        agent.handle(&response(json!({"type": "response", "id": "s", "command": "switch_session", "success": true, "data": {"cancelled": false}})));
        assert!(agent.pending_retry, "the resend waits for the chat's messages");
        agent.messages_request_id = Some("m".into());
        agent.handle(&response(json!({"type": "response", "id": "m", "command": "get_messages", "success": true, "data": {"messages": saved}})));
    }

    /// The crashed chat as saved: earlier context, the cut-off prompt and part of its answer.
    fn saved_with_partial_answer() -> Value {
        json!([
            {"role": "user", "content": "earlier"},
            {"role": "assistant", "content": [{"type": "text", "text": "context"}]},
            {"role": "user", "content": "hello"},
            {"role": "assistant", "content": [{"type": "text", "text": "half an ans"}]}
        ])
    }

    #[test]
    fn a_crash_retry_rewinds_the_cut_off_turn_and_resends_in_the_reopened_chat() {
        let (mut agent, file) = crashed_chat("claude-a.jsonl");
        agent.capabilities.rewind_conversation = true;
        reopen_after_retry(&mut agent, saved_with_partial_answer());
        let rewind = agent.prompt_wire.last().unwrap().clone();
        assert_eq!(rewind["type"], "rewind", "the cut-off turn goes first, partial answer and all");
        assert_eq!((rewind["keepTurns"].as_u64(), rewind["turns"].as_u64(), rewind["files"].as_bool()), (Some(1), Some(2), Some(false)));
        assert!(agent.pending_retry, "the message waits for the rewind");
        let id = agent.retry_rewind.as_ref().unwrap().0.clone();
        agent.handle(&response(json!({"type": "response", "id": id, "command": "rewind", "success": true, "data": {}})));
        assert!(agent.prompt_wire.last().unwrap()["message"].as_str().unwrap().contains("hello"), "resent in the reopened chat");
        assert!(!agent.pending_retry);
        accept_last_prompt(&mut agent);
        assert_eq!(user_rows(&agent), vec!["earlier", "hello"], "the earlier context is back, the message shows once");
        assert!(!agent.transcript.iter().any(|e| e.text.contains("half an ans")), "the cut-off answer went with its turn");
        assert_eq!(agent.prompt_count(), 2, "the bridge counts 1 kept + 1 resent, as the screen does");
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn without_rewind_the_screen_keeps_the_copy_the_backend_keeps() {
        let (mut agent, file) = crashed_chat("claude-e.jsonl");
        reopen_after_retry(&mut agent, saved_with_partial_answer());
        assert!(agent.prompt_wire.last().unwrap()["message"].as_str().unwrap().contains("hello"), "resent at once");
        assert!(!agent.pending_retry);
        accept_last_prompt(&mut agent);
        assert_eq!(user_rows(&agent), vec!["earlier", "hello", "hello"], "screen and backend hold the same prompts");
        assert!(agent.transcript.iter().any(|e| e.text.contains("half an ans")));
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
        // Cut off before any answer: the saved copy stays too.
        let (mut agent, file) = crashed_chat("claude-g.jsonl");
        reopen_after_retry(&mut agent, json!([{"role": "user", "content": "earlier"}, {"role": "user", "content": "hello"}]));
        accept_last_prompt(&mut agent);
        assert_eq!(user_rows(&agent), vec!["earlier", "hello", "hello"]);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_refused_retry_rewind_keeps_the_turn_on_screen_and_still_resends() {
        let (mut agent, file) = crashed_chat("claude-f.jsonl");
        agent.capabilities.rewind_conversation = true;
        reopen_after_retry(&mut agent, saved_with_partial_answer());
        let id = agent.retry_rewind.as_ref().unwrap().0.clone();
        agent.handle(&response(json!({"type": "response", "id": id, "command": "rewind", "success": false, "error": "This chat no longer matches"})));
        assert!(agent.prompt_wire.last().unwrap()["message"].as_str().unwrap().contains("hello"));
        accept_last_prompt(&mut agent);
        assert_eq!(user_rows(&agent), vec!["earlier", "hello", "hello"], "the backend kept the turn, so the screen does");
        assert!(agent.rewind_offer.is_none(), "not the user's Rewind confirmation");
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_restart_whose_reopen_fails_leaves_no_error() {
        let dir = std::env::temp_dir().join(format!("pitex-retry-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("agy-a.jsonl");
        std::fs::write(&file, "{}\n").unwrap();
        let mut agent = queue_agent(false);
        agent.set_agent_provider("agy");
        agent.submit("hello", Vec::new(), false);
        let id = agent.prompt_in_flight.clone().unwrap();
        agent.handle(&response(json!({"type": "response", "id": id, "command": "prompt", "success": true, "data": {"sessionFile": file}})));
        // A config change or agent update, not a crash.
        agent.restart();
        agent.open_pending_session();
        assert_eq!(agent.prompt_wire.last().unwrap()["type"], "switch_session");
        agent.handle(&response(json!({"type": "response", "id": "s", "command": "switch_session", "success": false, "error": "This agent cannot resume chats."})));
        assert_eq!(agent.status_message, None, "the automatic reopen fails silently");
        assert_eq!(agent.prompt_wire.len(), 2, "nothing is resent");
        assert_eq!(user_rows(&agent), vec!["hello"], "the chat stays on screen");
        // A switch the user asked for still says why it failed.
        agent.handle(&response(json!({"type": "response", "id": "u", "command": "switch_session", "success": false, "error": "This agent cannot resume chats."})));
        assert_eq!(agent.status_message.as_deref(), Some("This agent cannot resume chats."));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R10L-06: a History row that fails to open redraws the chat the backend still has open.
    #[test]
    fn a_failed_switch_redraws_the_open_chat() {
        let mut agent = queue_agent(false);
        agent.submit("hello", Vec::new(), false);
        accept_last_prompt(&mut agent);
        agent.handle(&event(json!({"type": "agent_end"})));
        // What `resume` does once the switch went out (the test agent has no process).
        agent.clear_transcript();
        assert!(user_rows(&agent).is_empty());
        agent.handle(&response(json!({"type": "response", "id": "s", "command": "switch_session", "success": false, "error": "That conversation has no Claude Code session to resume."})));
        assert_eq!(agent.status_message.as_deref(), Some("That conversation has no Claude Code session to resume."));
        assert_eq!(agent.prompt_wire.last().unwrap()["type"], "get_messages");
        let id = agent.messages_request_id.clone().unwrap();
        let messages = json!([{"role": "user", "content": "hello"}]);
        agent.handle(&response(json!({"type": "response", "id": id, "command": "get_messages", "success": true, "data": {"messages": messages}})));
        assert_eq!(user_rows(&agent), vec!["hello"]);
    }

    #[test]
    fn the_relaunch_reopens_the_crashed_chat_before_the_message_goes_out() {
        let (mut agent, file) = crashed_chat("claude-d.jsonl");
        agent.retry();
        // What `spawn_with_tools` runs once the new process is up.
        agent.open_pending_session();
        assert_eq!(agent.prompt_wire.len(), 2);
        assert_eq!(agent.prompt_wire[1]["type"], "switch_session");
        assert!(agent.pending_retry, "the message waits for the chat's messages");
        assert_eq!(user_rows(&agent), vec!["hello"], "the crashed chat stays on screen meanwhile");
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_crash_retry_that_cannot_reopen_the_chat_still_sends_the_message() {
        let (mut agent, file) = crashed_chat("claude-b.jsonl");
        agent.retry();
        agent.open_pending_session();
        agent.handle(&response(json!({"type": "response", "id": "s", "command": "switch_session", "success": false, "error": "That conversation has no Claude Code session to resume."})));
        assert_eq!(agent.prompt_wire.len(), 3, "a fresh session gets the message, as before");
        assert!(!agent.pending_retry);
        assert_eq!(agent.status_message, None);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_restart_after_the_first_claude_turn_reopens_the_file_its_end_named() {
        let dir = std::env::temp_dir().join(format!("pitex-retry-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("claude-first.jsonl");
        std::fs::write(&file, "{}\n").unwrap();
        let mut agent = queue_agent(false);
        agent.set_agent_provider("claude");
        agent.submit("hello", Vec::new(), false);
        // Claude Code names its session after the prompt reply went out.
        let id = agent.prompt_in_flight.clone().unwrap();
        agent.handle(&response(json!({"type": "response", "id": id, "command": "prompt", "success": true, "data": {}})));
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "agent_end", "outcome": "completed", "sessionFile": file})));
        agent.restart();
        assert_eq!(agent.pending_resume.as_deref(), Some(file.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_restart_reopens_the_chat_on_screen_only_for_the_same_backend() {
        let (mut agent, file) = crashed_chat("claude-c.jsonl");
        agent.restart();
        assert_eq!(agent.pending_resume.as_deref(), Some(file.as_path()), "a config change or update keeps the context");
        // pi names its file in get_state.
        let mut pi = queue_agent(false);
        pi.submit("hi", Vec::new(), false);
        accept_last_prompt(&mut pi);
        pi.model_settings_request_id = Some("g".into());
        let pi_file = file.with_file_name("2026-pi.jsonl");
        std::fs::write(&pi_file, "{}\n").unwrap();
        pi.handle(&response(json!({"type": "response", "id": "g", "command": "get_state", "success": true, "data": {"sessionFile": pi_file}})));
        pi.restart();
        assert_eq!(pi.pending_resume.as_deref(), Some(pi_file.as_path()));
        // Another backend cannot open this chat.
        let mut store = crate::settings::SettingsStore::new(Default::default());
        agent.pending_resume = None;
        agent.begin_switch("agy".into(), None, &mut store, "");
        assert_eq!(agent.pending_resume, None);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_crash_after_the_answer_offers_no_retry_and_a_restart_drops_the_live_model() {
        let mut agent = queue_agent(false);
        agent.submit("hello", Vec::new(), false);
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "message_start", "message": {"role": "assistant", "modelName": "Claude Opus 4.1"}})));
        agent.handle(&delta("text_delta", 0, "Hi"));
        agent.handle(&event(json!({"type": "agent_end", "outcome": "completed"})));
        agent.process_did_exit();
        assert!(matches!(
            agent.transcript.last().unwrap().meta,
            EntryMeta::TurnError { code: crate::turn_state::ErrorCode::Crashed, retry: false, .. }
        ));
        assert_eq!(agent.live_model_name.as_deref(), Some("Claude Opus 4.1"));
        agent.restart();
        assert_eq!(agent.live_model_name, None, "another backend names no model");
        agent.clear_transcript();
        assert!(agent.last_sent.is_none(), "Retry belongs to the chat it was sent in");
    }

    #[test]
    fn return_during_a_turn_queues_and_agent_end_sends_one_at_a_time() {
        let mut agent = queue_agent(true);
        agent.submit("start", Vec::new(), false);
        assert_eq!(agent.prompt_wire.len(), 1, "idle: sent at once");
        assert!(agent.prompt_wire[0].get("streamingBehavior").is_none());
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.submit("first", vec![png()], false);
        agent.submit("second", Vec::new(), false);
        assert_eq!(agent.prompt_wire.len(), 1, "running: Return queues");
        assert_eq!(agent.queue.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), vec!["first", "second"]);
        assert_eq!(agent.transcript.iter().filter(|e| e.role == TranscriptRole::User).count(), 1, "queued rows are not in the transcript yet");

        agent.handle(&event(json!({"type": "agent_end"})));
        assert_eq!(agent.prompt_wire.len(), 2);
        let wire = &agent.prompt_wire[1];
        assert_eq!(wire["type"], "prompt");
        assert_eq!(wire["streamingBehavior"], "followUp");
        assert_eq!(wire["images"][0], json!({"type": "image", "mimeType": "image/png", "data": png().data.to_string()}));
        assert_eq!(agent.queue.items[0].state, crate::composer::QueuedState::Sending);
        // Return before the drained prompt is accepted queues too: pi would refuse a second plain prompt.
        agent.submit("third", Vec::new(), false);
        assert_eq!(agent.prompt_wire.len(), 2);
        assert_eq!(agent.queue.items.len(), 3);
        assert!(!agent.can_send_queued_now(), "no Send now while a drained prompt is in flight");
        assert_eq!(agent.transcript.iter().filter(|e| e.role == TranscriptRole::User).count(), 1, "the bubble waits for the response");
        let id = agent.drain_request.clone().unwrap().0;
        agent.handle(&event(json!({"type": "response", "command": "prompt", "success": true, "id": id})));
        let user = agent.transcript.iter().rev().find(|e| e.role == TranscriptRole::User).unwrap();
        assert_eq!((user.text.as_str(), user.images.len()), ("first", 1));
        assert_eq!(agent.queue.items.len(), 2);
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "agent_end"})));
        assert!(agent.prompt_wire[2]["message"].as_str().unwrap().ends_with("
second"), "the envelope wraps the text");
    }

    #[test]
    fn a_refused_drain_goes_back_to_the_front_and_waits() {
        let mut agent = queue_agent(true);
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.submit("one", Vec::new(), false);
        agent.submit("two", Vec::new(), false);
        agent.handle(&event(json!({"type": "agent_end"})));
        let id = agent.drain_request.clone().unwrap().0;
        agent.handle(&event(json!({"type": "response", "command": "prompt", "success": false, "id": id, "error": "busy"})));
        assert_eq!(agent.queue.items[0].text, "one");
        assert_eq!(agent.queue.items[0].state, crate::composer::QueuedState::Queued);
        assert!(agent.queue.paused);
        assert!(agent.transcript.iter().all(|e| e.role != TranscriptRole::User), "a refused drain leaves no bubble");
        agent.handle(&event(json!({"type": "agent_end"})));
        assert_eq!(agent.prompt_wire.len(), 1, "paused: nothing more goes out");
        // Send now on the row, while idle, sends it as a plain prompt.
        assert!(agent.can_send_queued_now(), "an idle paused queue offers Send now");
        let head = agent.queue.items[0].id;
        agent.send_queued_now(head);
        assert!(agent.prompt_wire[1]["message"].as_str().unwrap().ends_with("
one"), "the envelope wraps the text");
        assert_eq!(agent.queue.items.len(), 1);
    }

    #[test]
    fn steer_sends_into_the_turn_and_an_approval_forces_the_queue() {
        let mut agent = queue_agent(true);
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.submit("now please", Vec::new(), true);
        assert_eq!(agent.prompt_wire[0]["type"], "steer");
        assert!(agent.prompt_wire[0]["message"].as_str().unwrap().ends_with("
now please"), "the envelope wraps the text");
        agent.submit("later", Vec::new(), false);
        let queued = agent.queue.items[0].id;
        agent.send_queued_now(queued);
        assert_eq!(agent.prompt_wire[1]["type"], "steer");
        assert!(agent.queue.items.is_empty());

        agent.handle(&approval_event("1", "first"));
        agent.submit("while asked", Vec::new(), true);
        assert_eq!(agent.prompt_wire.len(), 2, "an approval card holds new text back");
        assert_eq!(agent.queue.items.len(), 1);
        let id = agent.queue.items[0].id;
        agent.send_queued_now(id);
        assert_eq!(agent.queue.items.len(), 1, "no Send now while the card waits");

        let mut acp = queue_agent(false);
        acp.handle(&event(json!({"type": "agent_start"})));
        acp.submit("no steer", Vec::new(), true);
        assert!(acp.prompt_wire.is_empty(), "no steer: Ctrl+Return queues");
        assert_eq!(acp.queue.items.len(), 1);
    }

    #[test]
    fn stop_keeps_the_queue_paused_edit_and_new_chat_clear_it() {
        let mut agent = queue_agent(true);
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.submit("a", Vec::new(), false);
        agent.submit("b", vec![png()], false);
        agent.stop();
        agent.handle(&event(json!({"type": "agent_end"})));
        assert!(agent.prompt_wire.is_empty(), "stop: the queue stays put");
        assert_eq!(agent.queue.items.len(), 2);
        let b = agent.queue.items[1].id;
        let edited = agent.take_queued(b).unwrap();
        assert_eq!((edited.text.as_str(), edited.images.len()), ("b", 1));
        agent.clear_transcript();
        assert!(agent.queue.items.is_empty(), "a new chat drops the queue");
    }

    #[test]
    fn images_alone_send_and_resume_or_clear_keep_them() {
        let mut agent = queue_agent(false);
        agent.submit("  ", vec![png()], false);
        assert_eq!(agent.prompt_wire.len(), 1, "an image without text is a message");
        assert_eq!(agent.prompt_wire[0]["images"].as_array().unwrap().len(), 1);
        agent.submit("/resume", vec![png()], false);
        assert_eq!(agent.draft_images.len(), 1, "/resume opens history and keeps the chips");
        agent.submit("/clear", vec![png(), png()], false);
        assert_eq!(agent.draft_images.len(), 2);
        assert_eq!(agent.prompt_wire.len(), 1, "/clear never reaches the backend");
    }

    #[test]
    fn capabilities_come_from_get_state_or_the_pi_model() {
        let state = |v: Value| AgentCapabilities::from_state(v.as_object().unwrap());
        assert_eq!(state(json!({"capabilities": {"steer": false, "images": true}})), AgentCapabilities { steer: false, images: true, ..Default::default() });
        assert_eq!(state(json!({"model": {"input": ["text"]}})), AgentCapabilities { steer: true, images: false, ..Default::default() });
        assert_eq!(state(json!({"model": {"input": ["text", "image"]}})), AgentCapabilities { steer: true, images: true, ..Default::default() });
        assert_eq!(state(json!({})), AgentCapabilities { steer: true, images: true, ..Default::default() });
        assert_eq!(
            PiRPCCommand::Steer { message: "x".into(), images: Vec::new() }.object(),
            json!({"type": "steer", "message": "x"})
        );
        let command = PiSlashCommand::from_value(&json!({"name": "compact", "argumentHint": "<instructions>", "source": "claude"})).unwrap();
        assert_eq!(command.argument_hint.as_deref(), Some("<instructions>"));
    }

    fn approval_event(id: &str, detail: &str) -> PiRPCEvent {
        let request = json!({
            "type": "approval_request",
            "id": id,
            "kind": "command",
            "title": "Run command",
            "detail": detail
        });
        PiRPCEvent::new(request.as_object().unwrap().clone()).unwrap()
    }

    #[test]
    fn stop_denies_a_pending_approval() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        let request = json!({"type": "approval_request", "id": "7", "title": "Edit"});
        agent.handle(&PiRPCEvent::new(request.as_object().unwrap().clone()).unwrap());
        agent.stop();
        assert!(agent.pending_approval.is_none());
    }

    #[test]
    fn switching_provider_mid_turn_returns_the_turn_to_idle_and_stop_stays_idle() {
        let mut agent =
            AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        let start = json!({"type": "agent_start"});
        agent.handle(&PiRPCEvent::new(start.as_object().unwrap().clone()).unwrap());
        agent.handle(&approval_event("9", "rm build"));
        assert!(agent.is_running, "a live turn shows the stop button");
        assert!(agent.pending_approval.is_some());

        agent.wants_connection = true;
        agent.set_agent_provider("claude");
        agent.restart();

        assert!(
            !agent.is_running,
            "switching provider mid-turn must restore Send without waiting for the old process"
        );
        assert!(
            agent.pending_approval.is_none(),
            "a pending approval from the retired session must be gone"
        );
        assert_eq!(agent.connection, Connection::Idle);

        agent.stop();
        assert!(
            !agent.is_running,
            "stop after the switch stays idle and does not wait for agent_end"
        );

        let start = json!({"type": "agent_start"});
        agent.handle(&PiRPCEvent::new(start.as_object().unwrap().clone()).unwrap());
        assert!(agent.is_running, "a new session can start a turn");
        let end = json!({"type": "agent_end"});
        agent.handle(&PiRPCEvent::new(end.as_object().unwrap().clone()).unwrap());
        assert!(!agent.is_running, "agent_end still ends the new turn");
    }

    #[test]
    fn switching_to_or_from_apple_fm_mid_turn_returns_the_turn_to_idle() {
        let mut agent =
            AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        for next in ["apple-fm", "pi", "claude"] {
            let start = json!({"type": "agent_start"});
            agent.handle(&PiRPCEvent::new(start.as_object().unwrap().clone()).unwrap());
            agent.handle(&approval_event("9", "write notes.tex"));
            assert!(agent.is_running, "a live turn shows the stop button");
            assert!(agent.pending_approval.is_some());

            agent.wants_connection = true;
            agent.set_agent_provider(next);
            agent.restart();

            assert!(
                !agent.is_running,
                "switching to {next} mid-turn must restore Send"
            );
            assert!(
                agent.pending_approval.is_none(),
                "a pending approval from the retired session must be gone"
            );
            agent.stop();
            assert!(!agent.is_running, "stop after the switch stays idle");
        }
    }

    #[test]
    fn extension_ui_request_stays_auto_cancelled() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        let request = json!({
            "type": "extension_ui_request",
            "id": "ui-1",
            "method": "confirm",
            "title": "Continue?"
        });
        agent.handle(&PiRPCEvent::new(request.as_object().unwrap().clone()).unwrap());
        assert!(agent.pending_approval.is_none());
        assert!(agent.transcript[0].text.contains("not supported"));
    }

    #[test]
    fn agent_provider_lists_pi_claude_and_agy_and_reads_hidden_cli_as_pi() {
        assert_eq!(
            crate::settings::AGENT_PROVIDER_CHOICES
                .iter()
                .map(|choice| choice.id)
                .collect::<Vec<_>>(),
            ["pi", "claude", "agy", "apple-fm"]
        );
        assert_eq!(
            crate::settings::visible_agent_providers()
                .map(|choice| choice.id)
                .collect::<Vec<_>>(),
            ["pi", "claude", "agy"]
        );
        assert_eq!(
            crate::settings::AGENT_PROVIDER_CHOICES
                .iter()
                .filter(|choice| choice.transport == crate::settings::AgentTransport::CliBridge)
                .map(|choice| choice.id)
                .collect::<Vec<_>>(),
            ["claude", "agy"]
        );
        let mut store = crate::settings::SettingsStore::new(Default::default());
        assert_eq!(store.agent_provider(), "pi");
        store.set_agent_provider("claude");
        assert_eq!(store.agent_provider(), "claude");
        assert_eq!(
            store.prefs().string("ai.agentProvider").as_deref(),
            Some("claude")
        );
        store.set_agent_provider("codex");
        assert_eq!(store.agent_provider(), "pi");
        assert_eq!(
            store.prefs().string("ai.agentProvider").as_deref(),
            Some("pi")
        );
        store.set_agent_provider("grok");
        assert_eq!(store.agent_provider(), "pi");
        assert_eq!(
            store.prefs().string("ai.agentProvider").as_deref(),
            Some("pi")
        );
        for raw in ["codex", "grok"] {
            store.prefs_mut().set("ai.agentProvider", raw);
            assert_eq!(store.agent_provider(), "pi");
            assert_eq!(
                store.prefs().string("ai.agentProvider").as_deref(),
                Some(raw)
            );
        }
        store.prefs_mut().set("ai.agentProvider", "apple-fm");
        assert_eq!(store.agent_provider(), "apple-fm");
        assert_eq!(
            store.prefs().string("ai.agentProvider").as_deref(),
            Some("apple-fm")
        );
        store.set_agent_provider("apple-fm");
        assert_eq!(store.agent_provider(), "apple-fm");
        assert_eq!(
            store.prefs().string("ai.agentProvider").as_deref(),
            Some("apple-fm")
        );
        store.set_agent_provider("agy");
        assert_eq!(store.agent_provider(), "agy");
        assert_eq!(
            store.prefs().string("ai.agentProvider").as_deref(),
            Some("agy")
        );
        store.set_agent_provider("pi");
        let mut agent = AgentCoordinator::new(&store);
        assert_eq!(agent.agent_provider, "pi");
        agent.set_agent_provider("codex");
        assert_eq!(agent.agent_provider, "pi");
        agent.set_agent_provider("grok");
        assert_eq!(agent.agent_provider, "pi");
        agent.set_agent_provider("claude");
        assert_eq!(agent.agent_provider, "claude");
        agent.set_agent_provider("agy");
        assert_eq!(agent.agent_provider, "agy");
        agent.set_agent_provider("apple-fm");
        assert_eq!(agent.agent_provider, "apple-fm");
        store.set_agent_provider("other");
        assert_eq!(store.agent_provider(), "pi");
        agent.set_agent_provider("other");
        assert_eq!(agent.agent_provider, "pi");
    }

    fn catalog_model(id: &str, provider: &str, name: &str) -> crate::catalog::CatalogModel {
        crate::catalog::CatalogModel {
            id: id.into(),
            provider: provider.into(),
            name: name.into(),
            context_window: None,
        }
    }

    fn response(value: serde_json::Value) -> PiRPCEvent {
        PiRPCEvent::new(value.as_object().unwrap().clone()).unwrap()
    }

    #[test]
    fn a_stale_get_messages_reply_does_not_replace_the_transcript() {
        let mut agent =
            AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.messages_request_id = Some("current".into());
        agent.transcript = vec![AgentTranscriptEntry {
            role: TranscriptRole::User,
            title: "You".into(),
            text: "kept".into(),
            detail: String::new(),
            status: TranscriptStatus::Done,
            tool: None,
            images: Vec::new(),
            meta: EntryMeta::None,
        }];
        let stale = json!({
            "type": "response",
            "id": "previous",
            "command": "get_messages",
            "success": true,
            "data": {"messages": [{"role": "user", "content": "old"}]}
        });
        agent.handle(&response(stale));
        assert_eq!(agent.transcript[0].text, "kept");
        let current = json!({
            "type": "response",
            "id": "current",
            "command": "get_messages",
            "success": true,
            "data": {"messages": [{"role": "user", "content": "fresh"}]}
        });
        agent.handle(&response(current));
        assert_eq!(agent.transcript[0].text, "fresh");
    }

    fn todo(text: &str, status: TodoStatus) -> TodoItem {
        TodoItem { id: None, text: text.into(), status, active_form: None }
    }

    #[test]
    fn todo_snapshot_diffs_become_activity_rows() {
        use TodoStatus::*;
        let pending = [todo("Build the PDF", Pending), todo("Fix the citation", Pending), todo("Rebuild", Pending)];
        assert_eq!(todo_activities(&[], &pending), [TodoActivity::Created(3)]);
        assert!(todo_activities(&[], &[]).is_empty());
        let started = [todo("Build the PDF", InProgress), todo("Fix the citation", Pending), todo("Rebuild", Pending)];
        assert_eq!(todo_activities(&pending, &started), [TodoActivity::Started("Build the PDF".into())]);
        let two_done = [todo("Build the PDF", Completed), todo("Fix the citation", Completed), todo("Rebuild", InProgress)];
        assert_eq!(
            todo_activities(&started, &two_done),
            [
                TodoActivity::Completed("Build the PDF".into()),
                TodoActivity::Completed("Fix the citation".into()),
                TodoActivity::Started("Rebuild".into()),
            ]
        );
        let mut grown = two_done.to_vec();
        grown.push(todo("Check the log", Pending));
        assert_eq!(todo_activities(&two_done, &grown), [TodoActivity::Added("Check the log".into())]);
        // Back to pending is not news; the same list is no change.
        assert!(todo_activities(&started, &pending).is_empty());
        assert!(todo_activities(&two_done, &two_done).is_empty());
        // Rows with ids match by id even when they move.
        let a = TodoItem { id: Some("1".into()), ..todo("A", Pending) };
        let b = TodoItem { id: Some("2".into()), ..todo("B", Pending) };
        let moved = [TodoItem { status: Completed, ..b.clone() }, a.clone()];
        assert_eq!(todo_activities(&[a, b], &moved), [TodoActivity::Completed("B".into())]);
        // Rows without ids match by text, so dropping one does not shift the rest.
        let dropped = [todo("Fix the citation", Completed), todo("Rebuild", InProgress)];
        assert_eq!(
            todo_activities(&[todo("Build the PDF", Pending), todo("Fix the citation", InProgress), todo("Rebuild", Pending)], &dropped),
            [TodoActivity::Completed("Fix the citation".into()), TodoActivity::Started("Rebuild".into())]
        );
        // A list that shares no row with the old one is a new list, not one "Added" row per item.
        assert_eq!(todo_activities(&dropped, &[todo("Write the abstract", InProgress)]), [TodoActivity::Created(1)]);
        // Duplicate texts pair in order.
        let twice = [todo("Rebuild", Completed), todo("Rebuild", Pending)];
        assert_eq!(
            todo_activities(&[todo("Rebuild", Pending), todo("Rebuild", Pending)], &twice),
            [TodoActivity::Completed("Rebuild".into())]
        );
    }

    #[test]
    fn a_backend_switch_or_exit_clears_the_checklist() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.handle(&event(json!({"type": "todo_update", "items": [{"text": "A", "status": "in_progress"}]})));
        assert_eq!(agent.todos.len(), 1);
        agent.restart();
        assert!(agent.todos.is_empty(), "a restart (backend switch) starts a fresh session");
        agent.handle(&event(json!({"type": "todo_update", "items": [{"text": "A", "status": "in_progress"}]})));
        agent.process_did_exit();
        assert!(agent.todos.is_empty());
    }

    #[test]
    fn todo_progress_counts_done_rows_and_names_the_current_step() {
        use TodoStatus::*;
        let items = [
            todo("Build the PDF", Completed),
            todo("Fix the citation", Completed),
            TodoItem { active_form: Some("Rebuilding".into()), ..todo("Rebuild", InProgress) },
            todo("Check the log", Pending),
            todo("Commit", Pending),
        ];
        assert_eq!(todo_progress(&items), (2, 5));
        assert_eq!(todo_current(&items), Some("Rebuilding"));
        assert_eq!(todo_current(&[todo("Fix", InProgress)]), Some("Fix"));
        assert_eq!(todo_current(&items[..2]), None);
        assert_eq!(todo_progress(&[]), (0, 0));
        let summary = crate::l10n::trn("en", "assistant.todo.summary", &["2", "5"]);
        assert_eq!(summary, "Tasks 2/5");
        assert_eq!(crate::l10n::trn("en", "assistant.todo.a11y", &["2", "5"]), "Task list, 2 of 5 done");
        assert_eq!(crate::l10n::trn("ko", "assistant.todo.a11y", &["2", "5"]), "작업 목록, 5개 중 2개 완료");
    }

    #[test]
    fn todo_update_events_drive_the_checklist_and_resume_restores_it() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        let list = |statuses: [&str; 3]| {
            json!({"type": "todo_update", "turnId": "t", "items": [
                {"text": "Build the PDF", "status": statuses[0], "activeForm": "Building the PDF"},
                {"text": "Fix the citation", "status": statuses[1]},
                {"text": "Rebuild", "status": statuses[2]},
                {"text": "  ", "status": "pending"}]})
        };
        agent.handle(&event(list(["pending", "pending", "pending"])));
        agent.handle(&event(list(["in_progress", "pending", "pending"])));
        agent.handle(&event(list(["in_progress", "pending", "pending"])));
        agent.handle(&event(list(["completed", "completed", "in_progress"])));
        assert_eq!(agent.todos.len(), 3, "a row without text is dropped");
        assert_eq!(todo_progress(&agent.todos), (2, 3));
        let rows: Vec<(String, String)> = agent
            .transcript
            .iter()
            .filter(|entry| entry.role == TranscriptRole::Activity)
            .map(|entry| (entry.title.clone(), entry.text.clone()))
            .collect();
        assert_eq!(
            rows,
            [
                ("assistant.todo.created".into(), "3".into()),
                ("assistant.todo.started".into(), "Build the PDF".into()),
                ("assistant.todo.completed".into(), "Build the PDF".into()),
                ("assistant.todo.completed".into(), "Fix the citation".into()),
                ("assistant.todo.started".into(), "Rebuild".into()),
            ]
        );
        assert_eq!(crate::l10n::trn("en", &rows[1].0, &[&rows[1].1]), "Started: Build the PDF");

        // A list built one row at a time stays one "created" row.
        agent.clear_transcript();
        assert!(agent.todos.is_empty(), "a new chat clears the checklist");
        agent.handle(&event(json!({"type": "todo_update", "items": [{"id": "1", "text": "A", "status": "pending"}]})));
        agent.handle(&event(json!({"type": "todo_update", "items": [{"id": "1", "text": "A", "status": "pending"}, {"id": "2", "text": "B", "status": "pending"}]})));
        assert_eq!(agent.transcript.len(), 1);
        assert_eq!(agent.transcript[0].text, "2");

        // Resume: get_messages carries the last list and adds no activity rows.
        agent.clear_transcript();
        agent.messages_request_id = Some("m".into());
        agent.handle(&response(json!({
            "type": "response", "id": "m", "command": "get_messages", "success": true,
            "data": {"messages": [{"role": "user", "content": "Fix it"}],
                     "todos": [{"text": "Build the PDF", "status": "completed"}, {"text": "Rebuild", "status": "in_progress"}]}
        })));
        assert_eq!(todo_progress(&agent.todos), (1, 2));
        assert!(agent.transcript.iter().all(|entry| entry.role != TranscriptRole::Activity));
        agent.handle(&response(json!({
            "type": "response", "id": "m", "command": "get_messages", "success": true, "data": {"messages": []}
        })));
        assert!(agent.todos.is_empty(), "a chat without a list shows none");
    }

    #[test]
    fn a_line_over_the_cap_reports_too_long_and_the_next_line_is_kept() {
        let mut input = Vec::new();
        input.extend_from_slice(b"{\"ok\":1}\n");
        input.extend(std::iter::repeat(b'x').take(20));
        input.extend_from_slice(b"\n{\"ok\":2}\n");
        let mut reader = std::io::Cursor::new(input);
        assert_eq!(
            next_agent_stdout_line(&mut reader, 8),
            Some(AgentStdoutLine::Line(b"{\"ok\":1}".to_vec()))
        );
        assert_eq!(
            next_agent_stdout_line(&mut reader, 8),
            Some(AgentStdoutLine::TooLong)
        );
        assert_eq!(
            next_agent_stdout_line(&mut reader, 8),
            Some(AgentStdoutLine::Line(b"{\"ok\":2}".to_vec()))
        );
        assert!(next_agent_stdout_line(&mut reader, 8).is_none());
    }

    #[test]
    fn catalog_merges_ready_backends_and_omits_one_that_cannot_start() {
        let mut agent =
            AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.note_catalog_report(
            "pi",
            Ok(vec![catalog_model("sonnet", "anthropic", "Sonnet")]),
        );
        agent.note_catalog_report("claude", Err(None));
        let menu = agent.catalog_menu("en");
        assert_eq!(menu.rows.len(), 1);
        assert_eq!(menu.rows[0].id.backend, "pi");
        assert_eq!(menu.rows[0].id.model_id, "sonnet");
        assert!(menu.rows[0].label.contains("pi (provider sign-in)"));
        assert!(menu.rows[0].label.contains("Sonnet (sonnet)"));
        assert!(menu.rows.iter().all(|row| row.id.backend != "claude"));
    }

    #[test]
    fn same_backend_catalog_pick_changes_only_the_model() {
        let mut store = crate::settings::SettingsStore::new(Default::default());
        let mut agent = AgentCoordinator::new(&store);
        let start = json!({"type": "agent_start"});
        agent.handle(&response(start));
        agent.note_catalog_report(
            "pi",
            Ok(vec![
                catalog_model("sonnet", "anthropic", "Sonnet"),
                catalog_model("opus", "anthropic", "Opus"),
            ]),
        );
        agent.current_model = Some(PiModelDescriptor {
            id: "sonnet".into(),
            provider: "anthropic".into(),
            name: "Sonnet".into(),
            context_window: None,
        });
        let opus = agent
            .catalog_menu("en")
            .rows
            .into_iter()
            .find(|row| row.id.model_id == "opus")
            .unwrap()
            .id;
        let generation = agent.catalog_generation();
        agent.apply_catalog(
            &crate::catalog::SelectionIntent::Row(opus),
            generation,
            &mut store,
            "Switched assistant. The next message starts a new session.",
        );
        assert_eq!(agent.agent_provider, "pi");
        assert_eq!(store.agent_provider(), "pi");
        assert!(
            agent.is_running,
            "a same-backend pick leaves the turn running"
        );
        assert_eq!(
            agent.model_requests,
            vec![("anthropic".into(), "opus".into())]
        );
        assert!(agent
            .transcript
            .iter()
            .all(|entry| !entry.text.contains("Switched")));
    }

    #[test]
    fn catalog_unchecking_the_live_backend_mid_turn_switches_and_returns_to_idle() {
        let mut store = crate::settings::SettingsStore::new(Default::default());
        let mut agent = AgentCoordinator::new(&store);
        agent.transcript.push(AgentTranscriptEntry {
            role: TranscriptRole::User,
            title: "You".into(),
            text: "draft the abstract".into(),
            detail: String::new(),
            status: TranscriptStatus::Done,
            tool: None,
            images: Vec::new(),
            meta: EntryMeta::None,
        });
        let start = json!({"type": "agent_start"});
        agent.handle(&response(start));
        agent.note_catalog_report("pi", Ok(vec![catalog_model("sonnet", "anthropic", "Sonnet")]));
        agent.note_catalog_report(
            "claude",
            Ok(vec![catalog_model("claude-sonnet", "claude", "Claude Sonnet")]),
        );
        assert!(agent.is_running);
        store.set_disabled_backend_ids(&["pi".into()]);
        agent.reconcile_enablement(
            &mut store,
            "Switched assistant. The next message starts a new session.",
        );
        assert!(!agent.is_running, "unchecking the live backend ends the turn");
        assert_eq!(agent.agent_provider, "claude");
        assert_eq!(store.agent_provider(), "claude");
        assert!(agent.model_requests.is_empty());
        assert!(agent
            .transcript
            .iter()
            .any(|entry| entry.text.contains("new session")));
        let menu = agent.catalog_menu("en");
        assert!(menu.rows.iter().all(|row| row.id.backend != "pi"));
    }

    #[test]
    fn catalog_unchecking_a_backend_that_is_not_the_session_leaves_the_turn_running() {
        let mut store = crate::settings::SettingsStore::new(Default::default());
        let mut agent = AgentCoordinator::new(&store);
        let start = json!({"type": "agent_start"});
        agent.handle(&response(start));
        agent.note_catalog_report("pi", Ok(vec![catalog_model("sonnet", "anthropic", "Sonnet")]));
        agent.note_catalog_report(
            "claude",
            Ok(vec![catalog_model("claude-sonnet", "claude", "Claude Sonnet")]),
        );
        store.set_disabled_backend_ids(&["claude".into()]);
        agent.reconcile_enablement(&mut store, "Switched assistant. The next message starts a new session.");
        assert!(agent.is_running);
        assert_eq!(agent.agent_provider, "pi");
        assert!(agent.catalog_menu("en").rows.iter().all(|row| row.id.backend != "claude"));
    }

    #[test]
    fn catalog_rechecking_the_stored_backend_after_a_full_stop_launches_it() {
        let mut store = crate::settings::SettingsStore::new(Default::default());
        let mut agent = AgentCoordinator::new(&store);
        agent.context_provider = Some(Box::new(|| AgentContextSnapshot {
            project_root: Some(std::env::temp_dir()),
            active_path: None,
            active_text: None,
            selection_text: None,
            project_files: Vec::new(),
            pdf_path: None,
            pdf_data: None,
        }));
        agent.handle(&response(json!({"type": "agent_start"})));
        store.set_disabled_backend_ids(&["pi".into(), "claude".into(), "agy".into()]);
        agent.reconcile_enablement(&mut store, "Switched assistant. The next message starts a new session.");
        assert!(!agent.is_running, "unchecking every backend ends the turn");
        assert_eq!(agent.agent_provider, "pi");
        assert!(agent.catalog_menu("en").rows.is_empty());
        agent.prepare();
        assert!(agent.toolchain_rx.is_none(), "an empty catalog does not spawn");
        store.set_disabled_backend_ids(&[]);
        agent.reconcile_enablement(&mut store, "Switched assistant. The next message starts a new session.");
        assert!(agent.toolchain_rx.is_some(), "rechecking the stored backend starts it");
        assert_eq!(agent.agent_provider, "pi");
    }

    #[test]
    fn cross_backend_catalog_pick_switches_backend_and_model_and_mid_turn_returns_to_idle() {
        let mut store = crate::settings::SettingsStore::new(Default::default());
        let mut agent = AgentCoordinator::new(&store);
        agent.transcript.push(AgentTranscriptEntry {
            role: TranscriptRole::User,
            title: "You".into(),
            text: "draft the abstract".into(),
            detail: String::new(),
            status: TranscriptStatus::Done,
            tool: None,
            images: Vec::new(),
            meta: EntryMeta::None,
        });
        let start = json!({"type": "agent_start"});
        agent.handle(&response(start));
        agent.handle(&approval_event("9", "rm build"));
        agent.note_catalog_report(
            "pi",
            Ok(vec![catalog_model("sonnet", "anthropic", "Sonnet")]),
        );
        agent.note_catalog_report(
            "claude",
            Ok(vec![catalog_model(
                "claude-sonnet",
                "claude",
                "Claude Sonnet",
            )]),
        );
        agent.current_model = Some(PiModelDescriptor {
            id: "sonnet".into(),
            provider: "anthropic".into(),
            name: "Sonnet".into(),
            context_window: None,
        });
        assert!(agent.is_running);
        let claude = agent
            .catalog_menu("en")
            .rows
            .into_iter()
            .find(|row| row.id.backend == "claude")
            .unwrap()
            .id;
        agent.wants_connection = true;
        let generation = agent.catalog_generation();
        agent.apply_catalog(
            &crate::catalog::SelectionIntent::Row(claude),
            generation,
            &mut store,
            "Switched assistant. The next message starts a new session.",
        );
        assert_eq!(agent.agent_provider, "claude");
        assert_eq!(store.agent_provider(), "claude");
        assert!(
            !agent.is_running,
            "a cross-backend pick mid-turn must restore Send before the new session starts"
        );
        assert!(agent.pending_approval.is_none());
        assert!(
            agent.model_requests.is_empty(),
            "the retired session must not receive set_model"
        );
        assert!(agent
            .transcript
            .iter()
            .any(|entry| entry.text.contains("new session")));
        assert_eq!(
            agent
                .switch_ticket
                .as_ref()
                .map(|ticket| ticket.backend.as_str()),
            Some("claude")
        );
        assert!(
            agent.catalog_menu("en").accepts_picks,
            "the model menu stays openable while the switch waits for the new session's model list"
        );

        let models = json!({
            "type": "response",
            "command": "get_available_models",
            "success": true,
            "data": {"models": [{"id": "claude-sonnet", "provider": "claude", "name": "Claude Sonnet"}]}
        });
        agent.handle(&response(models));
        assert!(agent.switch_ticket.is_none());
        assert_eq!(
            agent.model_requests,
            vec![("claude".into(), "claude-sonnet".into())]
        );
        agent.stop();
        assert!(!agent.is_running, "stop after the switch stays idle");
    }

    #[test]
    fn a_second_pick_during_a_switch_replaces_the_ticket_model() {
        let mut store = crate::settings::SettingsStore::new(Default::default());
        let mut agent = AgentCoordinator::new(&store);
        agent.note_catalog_report("pi", Ok(vec![catalog_model("sonnet", "anthropic", "Sonnet")]));
        agent.note_catalog_report(
            "claude",
            Ok(vec![
                catalog_model("claude-haiku", "claude", "Haiku"),
                catalog_model("claude-sonnet", "claude", "Sonnet"),
            ]),
        );
        let haiku = agent
            .catalog_menu("en")
            .rows
            .iter()
            .find(|row| row.id.model_id == "claude-haiku")
            .unwrap()
            .id
            .clone();
        let generation = agent.catalog_generation();
        agent.apply_catalog(
            &crate::catalog::SelectionIntent::Row(haiku),
            generation,
            &mut store,
            "switched",
        );
        let sonnet = agent
            .catalog_menu("en")
            .rows
            .iter()
            .find(|row| row.id.model_id == "claude-sonnet")
            .unwrap()
            .id
            .clone();
        let generation = agent.catalog_generation();
        agent.apply_catalog(
            &crate::catalog::SelectionIntent::Row(sonnet),
            generation,
            &mut store,
            "switched",
        );
        assert!(agent.model_requests.is_empty());
        assert_eq!(
            agent
                .switch_ticket
                .as_ref()
                .and_then(|ticket| ticket.model.as_ref())
                .map(|model| model.id.as_str()),
            Some("claude-sonnet")
        );
        let models = json!({
            "type": "response",
            "command": "get_available_models",
            "success": true,
            "data": {"models": [
                {"id": "claude-haiku", "provider": "claude", "name": "Haiku"},
                {"id": "claude-sonnet", "provider": "claude", "name": "Sonnet"}
            ]}
        });
        agent.handle(&response(models));
        assert!(agent.switch_ticket.is_none());
        assert_eq!(
            agent.model_requests,
            vec![("claude".into(), "claude-sonnet".into())]
        );
    }

    #[test]
    fn cross_backend_catalog_pick_keeps_the_ticket_until_the_model_list_arrives() {
        let mut store = crate::settings::SettingsStore::new(Default::default());
        let mut agent = AgentCoordinator::new(&store);
        agent.note_catalog_report("pi", Ok(vec![catalog_model("sonnet", "anthropic", "Sonnet")]));
        agent.note_catalog_report(
            "claude",
            Ok(vec![catalog_model("claude-sonnet", "claude", "Claude Sonnet")]),
        );
        let claude = agent
            .catalog_menu("en")
            .rows
            .into_iter()
            .find(|row| row.id.backend == "claude")
            .unwrap()
            .id;
        let generation = agent.catalog_generation();
        agent.apply_catalog(
            &crate::catalog::SelectionIntent::Row(claude),
            generation,
            &mut store,
            "Switched assistant. The next message starts a new session.",
        );
        agent.model_settings_request_id = Some("levels".into());
        agent.is_updating_model_settings = true;
        let levels = json!({
            "type": "response",
            "id": "levels",
            "command": "get_available_thinking_levels",
            "success": true,
            "data": {"levels": ["off"]}
        });
        agent.handle(&response(levels));
        assert!(agent.switch_ticket.is_some());
        assert!(agent.model_requests.is_empty());
        let models = json!({
            "type": "response",
            "command": "get_available_models",
            "success": true,
            "data": {"models": [{"id": "claude-sonnet", "provider": "claude", "name": "Claude Sonnet"}]}
        });
        agent.handle(&response(models));
        assert!(agent.switch_ticket.is_none());
        assert_eq!(
            agent.model_requests,
            vec![("claude".into(), "claude-sonnet".into())]
        );
    }

    #[test]
    fn cross_backend_catalog_pick_drops_a_model_the_new_session_does_not_list() {
        let mut store = crate::settings::SettingsStore::new(Default::default());
        let mut agent = AgentCoordinator::new(&store);
        agent.note_catalog_report("pi", Ok(vec![catalog_model("sonnet", "anthropic", "Sonnet")]));
        agent.note_catalog_report(
            "claude",
            Ok(vec![catalog_model("claude-sonnet", "claude", "Claude Sonnet")]),
        );
        let claude = agent
            .catalog_menu("en")
            .rows
            .into_iter()
            .find(|row| row.id.backend == "claude")
            .unwrap()
            .id;
        let generation = agent.catalog_generation();
        agent.apply_catalog(
            &crate::catalog::SelectionIntent::Row(claude),
            generation,
            &mut store,
            "Switched assistant. The next message starts a new session.",
        );
        agent.current_model = Some(PiModelDescriptor {
            id: "claude-sonnet".into(),
            provider: "claude".into(),
            name: "Claude Sonnet".into(),
            context_window: None,
        });
        let models = json!({
            "type": "response",
            "command": "get_available_models",
            "success": true,
            "data": {"models": [{"id": "claude-opus", "provider": "claude", "name": "Claude Opus"}]}
        });
        agent.handle(&response(models));
        assert!(agent.switch_ticket.is_none());
        assert!(agent.current_model.is_none());
        assert!(agent.model_requests.is_empty());
    }

    #[test]
    fn cross_backend_catalog_pick_waits_for_idle_model_settings_before_set_model() {
        let mut store = crate::settings::SettingsStore::new(Default::default());
        let mut agent = AgentCoordinator::new(&store);
        agent.note_catalog_report(
            "pi",
            Ok(vec![catalog_model("sonnet", "anthropic", "Sonnet")]),
        );
        agent.note_catalog_report(
            "claude",
            Ok(vec![catalog_model(
                "claude-sonnet",
                "claude",
                "Claude Sonnet",
            )]),
        );
        agent.current_model = Some(PiModelDescriptor {
            id: "sonnet".into(),
            provider: "anthropic".into(),
            name: "Sonnet".into(),
            context_window: None,
        });
        let claude = agent
            .catalog_menu("en")
            .rows
            .into_iter()
            .find(|row| row.id.backend == "claude")
            .unwrap()
            .id;
        let generation = agent.catalog_generation();
        agent.apply_catalog(
            &crate::catalog::SelectionIntent::Row(claude),
            generation,
            &mut store,
            "Switched assistant. The next message starts a new session.",
        );
        agent.is_updating_model_settings = true;
        let models = json!({
            "type": "response",
            "command": "get_available_models",
            "success": true,
            "data": {"models": [{"id": "claude-sonnet", "provider": "claude", "name": "Claude Sonnet"}]}
        });
        agent.handle(&response(models));
        assert!(
            agent.switch_ticket.is_some(),
            "the ticket stays until model settings are idle"
        );
        assert!(agent.model_requests.is_empty());
        agent.model_settings_request_id = Some("levels".into());
        let levels = json!({
            "type": "response",
            "id": "levels",
            "command": "get_available_thinking_levels",
            "success": true,
            "data": {"levels": ["off"]}
        });
        agent.handle(&response(levels));
        assert!(agent.switch_ticket.is_none());
        assert_eq!(
            agent.model_requests,
            vec![("claude".into(), "claude-sonnet".into())]
        );
    }

    /// Runs a just-written script through /bin/sh: exec'ing the script itself can fail
    /// with ETXTBSY while another test thread's fork still holds its write descriptor.
    #[cfg(unix)]
    fn start_script(script: &Path, dir: &Path) -> PiAgentProcess {
        let args = [script.to_string_lossy().into_owned()];
        PiAgentProcess::start(Path::new("/bin/sh"), dir, &args, &std::collections::HashMap::new()).unwrap()
    }

    /// R12L-03: Claude was signed out when the panel opened, so it refused what a launch asks. When the
    /// bridge says it is back, the panel asks again and applies the saved model.
    #[cfg(unix)]
    #[test]
    fn a_backend_that_comes_back_is_asked_again_and_gets_the_saved_model() {
        let dir = std::env::temp_dir().join(format!("pitex-reconnected-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("agent.sh");
        std::fs::write(&script, "while read -r line; do printf '%s\\n' \"$line\" >> wire; done\n").unwrap();
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.agent_provider = "claude".into();
        agent.process = Some(start_script(&script, &dir));
        agent.connection = Connection::Ready;
        agent.preferred_model_id = Some(crate::catalog::encode_model_preference("claude", "claude", "opus"));
        // The commands since the last look, once `count` have come.
        let read = std::cell::Cell::new(0);
        let sent = |count: usize| -> Vec<Value> {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                let wire = std::fs::read_to_string(dir.join("wire")).unwrap_or_default();
                let rows: Vec<Value> = wire.lines().skip(read.get()).filter_map(|line| serde_json::from_str(line).ok()).collect();
                if rows.len() >= count || std::time::Instant::now() > deadline {
                    read.set(read.get() + rows.len());
                    return rows;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let types = |rows: &[Value]| rows.iter().map(|row| row["type"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>();
        let signed_out = "Claude Code is not logged in.";
        for command in ["get_available_models", "get_commands"] {
            agent.handle(&response(json!({"type": "response", "command": command, "success": false, "error": signed_out})));
        }
        assert_eq!(agent.catalog_reasons.get("claude"), Some(&Some(signed_out.to_string())));
        assert_eq!(agent.status_message.as_deref(), Some(signed_out));

        agent.handle(&response(json!({"type": "backend_reconnected"})));
        assert_eq!(agent.status_message, None, "New chat and History wake it too, without a message that clears this");
        let asked = sent(4);
        assert_eq!(types(&asked), ["get_state", "get_available_models", "get_session_stats", "get_commands"]);
        let id = asked[0]["id"].clone();
        let model = |id: &str| json!({"id": id, "provider": "claude", "name": id});
        let capabilities = json!({"steer": false, "images": true, "fork": true, "rewind": {"conversation": true, "files": true}});
        for (command, data) in [
            ("get_state", json!({"model": model("default"), "thinkingLevel": "medium", "capabilities": capabilities})),
            ("get_available_models", json!({"models": [model("default"), model("opus")]})),
            ("get_commands", json!({"commands": [{"name": "review", "source": "claude"}]})),
            ("get_available_thinking_levels", json!({"levels": ["medium"]})),
        ] {
            agent.handle(&response(json!({"type": "response", "id": id, "command": command, "success": true, "data": data})));
        }
        let follow_up = sent(2);
        assert_eq!(types(&follow_up), ["get_available_thinking_levels", "set_model"]);
        assert_eq!(follow_up[1]["modelId"], "opus");
        assert!(agent.catalog_reasons.is_empty(), "the picker no longer says that Claude is signed out");
        assert!(agent.capabilities.images && agent.capabilities.fork && agent.capabilities.rewind_conversation);
        assert!(agent.commands.iter().any(|command| command.name == "review"));
        agent.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Runs `lines` (JSONL) as a "claude" probe and returns the catalog notes it leaves.
    #[cfg(unix)]
    fn notes_after_probe(agent: &mut AgentCoordinator, lines: &[&str]) -> Vec<String> {
        let dir = std::env::temp_dir().join(format!("pitex-catalog-probe-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("probe.sh");
        let body: String = lines.iter().map(|line| format!("printf '%s\\n' '{line}'\n")).collect();
        std::fs::write(&script, body).unwrap();
        let process = start_script(&script, &dir);
        agent.probes.push(CatalogProbe {
            backend: "claude".into(),
            generation: agent.probe_generation,
            process,
            started: std::time::Instant::now(),
            sessions: dir.clone(),
            error: None,
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !agent.probes.is_empty() && std::time::Instant::now() < deadline {
            agent.poll_catalog_probes();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(agent.probes.is_empty(), "the probe did not finish");
        agent.catalog_notes("en")
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_probe_keeps_its_reason_until_the_backend_lists_models() {
        let mut agent =
            AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        assert!(agent.catalog_notes("en").is_empty());
        let generic = format!(
            "{}: {}",
            agent.backend_title("en", "claude"),
            crate::l10n::tr("en", "assistant.backend_unavailable")
        );
        // The response has no error text, so the earlier extension_error is the reason.
        let notes = notes_after_probe(
            &mut agent,
            &[
                r#"{"type":"extension_error","error":"Claude Code was not found."}"#,
                r#"{"type":"response","command":"get_available_models","success":false}"#,
            ],
        );
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].starts_with("Claude Code"), "{notes:?}");
        assert!(notes[0].ends_with(": Claude Code was not found."), "{notes:?}");

        // The reply's own error beats an earlier extension_error.
        let notes = notes_after_probe(
            &mut agent,
            &[
                r#"{"type":"extension_error","error":"first"}"#,
                r#"{"type":"response","command":"get_available_models","success":false,"error":"X"}"#,
            ],
        );
        assert!(notes.len() == 1 && notes[0].ends_with(": X"), "{notes:?}");

        // A notice before an empty but successful reply is not the reason.
        let notes = notes_after_probe(
            &mut agent,
            &[
                r#"{"type":"extension_error","error":"asks before it runs a command"}"#,
                r#"{"type":"response","command":"get_available_models","success":true,"data":{"models":[]}}"#,
            ],
        );
        assert_eq!(notes, vec![generic.clone()]);

        // No bridge text at all falls back to the generic localized reason.
        agent.note_catalog_report("claude", Err(None));
        assert_eq!(agent.catalog_notes("en"), vec![generic]);
        // Re-arming for another check keeps the last reason on screen.
        crate::catalog::rearm_unavailable(&mut agent.catalog_slots);
        assert_eq!(agent.catalog_notes("en").len(), 1);

        agent.note_catalog_report(
            "claude",
            Ok(vec![catalog_model("claude-sonnet", "claude", "Claude Sonnet")]),
        );
        assert!(agent.catalog_notes("en").is_empty());
        assert!(!agent.catalog_reasons.contains_key("claude"));
    }

    #[test]
    fn the_active_sessions_failed_model_list_shows_its_reason() {
        let mut agent =
            AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        let title = agent.backend_title("en", &agent.agent_provider.clone());
        for (error, reason) in [
            (Some("Claude Code was not found."), "Claude Code was not found.".to_string()),
            (None, crate::l10n::tr("en", "assistant.backend_unavailable")),
        ] {
            agent.model_settings_request_id = Some("models".into());
            let mut reply = serde_json::json!({
                "type": "response", "id": "models",
                "command": "get_available_models", "success": false,
            });
            if let Some(error) = error {
                reply["error"] = error.into();
            }
            agent.handle(&PiRPCEvent::new(reply.as_object().unwrap().clone()).unwrap());
            assert_eq!(agent.catalog_notes("en"), vec![format!("{title}: {reason}")]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn slow_probe_reply_after_200ms_is_not_dropped_before_stdout_eof() {
        let dir = std::env::temp_dir().join(format!("pitex-catalog-slow-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("slow-reply.sh");
        std::fs::write(
            &script,
            "sleep 0.25\nprintf '%s\\n' '{\"type\":\"response\",\"command\":\"get_available_models\",\"success\":true,\"data\":{\"models\":[{\"id\":\"claude-sonnet\",\"provider\":\"claude\",\"name\":\"Claude Sonnet\"}]}}'\n",
        )
        .unwrap();
        let mut dropped = 0usize;
        for i in 0..5 {
            let mut agent =
                AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
            let process = start_script(&script, &dir);
            agent.probes.push(CatalogProbe {
                backend: "claude".into(),
                generation: agent.probe_generation,
                process,
                started: std::time::Instant::now(),
                sessions: dir.join(format!("s-{i}")),
                error: None,
            });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !agent.probes.is_empty() && std::time::Instant::now() < deadline {
                agent.poll_catalog_probes();
                std::thread::yield_now();
            }
            assert!(agent.probes.is_empty(), "the slow probe did not finish");
            let menu = agent.catalog_menu("en");
            if !menu.rows.iter().any(|row| row.id.backend == "claude" && row.id.model_id == "claude-sonnet") {
                dropped += 1;
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(dropped, 0, "poll_catalog_probes dropped {dropped}/5 valid replies after 200ms");
    }

    #[cfg(unix)]
    #[test]
    fn a_short_lived_probe_merges_the_other_backends_models() {
        let dir = std::env::temp_dir().join(format!("pitex-catalog-probe-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("reply.sh");
        std::fs::write(
            &script,
            "printf '%s\\n' '{\"type\":\"response\",\"command\":\"get_available_models\",\"success\":true,\"data\":{\"models\":[{\"id\":\"claude-sonnet\",\"provider\":\"claude\",\"name\":\"Claude Sonnet\"}]}}'\n",
        )
        .unwrap();
        let mut agent =
            AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.note_catalog_report(
            "pi",
            Ok(vec![catalog_model("sonnet", "anthropic", "Sonnet")]),
        );
        let process = start_script(&script, &dir);
        agent.probes.push(CatalogProbe {
            backend: "claude".into(),
            generation: agent.probe_generation,
            process,
            started: std::time::Instant::now(),
            sessions: dir.clone(),
            error: None,
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while agent.catalog_menu("en").rows.len() < 2 && std::time::Instant::now() < deadline {
            agent.poll_catalog_probes();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let menu = agent.catalog_menu("en");
        assert!(
            menu.rows
                .iter()
                .any(|row| row.id.backend == "claude" && row.id.model_id == "claude-sonnet"),
            "probe models should join the live pi row, got {menu:?}"
        );
        assert!(agent.probes.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn pinned_pi_version_matches_swift_notice_and_flag() {
        let version = pi_installer::DESIRED_VERSION;
        let swift = include_str!("../../../../Mac/Sources/Features/PiAgentProcess.swift");
        assert!(
            swift.contains(&format!("static let desiredVersion = \"{version}\"")),
            "PiAgentProcess.desiredVersion"
        );
        let settings = include_str!("../../../../Mac/Sources/Features/SettingsView.swift");
        assert!(
            settings.contains("    case pi, claude, agy\n    case appleFM = \"apple-fm\"\n"),
            "ShippedAgentProvider lists the same backends as AGENT_PROVIDER_CHOICES"
        );
        let notice: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../Mac/Resources/PitexAgent/NOTICE-PROVENANCE.json"
        ))
        .expect("NOTICE-PROVENANCE.json");
        let component = notice["components"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item["name"].as_str() == Some("@earendil-works/pi-coding-agent"))
            })
            .expect("pi component");
        assert_eq!(component["version"].as_str(), Some(version));
        let revision = format!("v{version}");
        assert_eq!(component["revision"].as_str(), Some(revision.as_str()));
        let third_party =
            include_str!("../../../../Mac/Resources/PitexAgent/THIRD-PARTY-NOTICES.md");
        assert!(third_party.contains(&format!("## Pi coding agent {version}")));
        assert!(third_party.contains(&format!(
            "https://github.com/earendil-works/pi/tree/v{version}"
        )));
    }
}

#[cfg(test)]
mod branch_tests {
    use super::*;

    fn event(value: Value) -> PiRPCEvent {
        PiRPCEvent::new(value.as_object().unwrap().clone()).unwrap()
    }

    fn coordinator() -> AgentCoordinator {
        AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()))
    }

    #[test]
    fn fork_and_rewind_commands_and_capabilities_go_over_the_wire() {
        assert_eq!(
            PiRPCCommand::ForkSession { keep_turns: 2, turns: 3 }.object(),
            json!({"type": "fork_session", "keepTurns": 2, "turns": 3})
        );
        assert_eq!(
            PiRPCCommand::Rewind { keep_turns: 1, turns: 2, conversation: false, files: true, dry_run: true }.object(),
            json!({"type": "rewind", "keepTurns": 1, "turns": 2, "conversation": false, "files": true, "dryRun": true})
        );
        assert_eq!(
            PiRPCCommand::Rewind { keep_turns: 0, turns: 1, conversation: true, files: false, dry_run: false }.object(),
            json!({"type": "rewind", "keepTurns": 0, "turns": 1, "conversation": true, "files": false})
        );
        let claude = json!({"capabilities": {"steer": false, "images": true, "fork": true, "rewind": {"conversation": true, "files": true}}});
        let caps = AgentCapabilities::from_state(claude.as_object().unwrap());
        assert!(caps.fork && caps.rewind_conversation && caps.rewind_files);
        let acp = json!({"capabilities": {"steer": false, "images": true}});
        let caps = AgentCapabilities::from_state(acp.as_object().unwrap());
        assert!(!caps.fork && !caps.rewind_conversation && !caps.rewind_files);
        let pi = json!({"model": {"input": ["text"]}});
        assert!(!AgentCapabilities::from_state(pi.as_object().unwrap()).fork, "pi forks by quoting");
    }

    #[test]
    fn subagent_calls_keep_their_parent_live_and_after_a_reload() {
        let mut agent = coordinator();
        agent.handle(&event(json!({"type": "tool_execution_start", "toolCallId": "a", "toolName": "Agent", "args": {},
            "detail": {"kind": "sub_agent", "label": "Find", "description": "Find", "subAgentType": "Explore"}})));
        agent.handle(&event(json!({"type": "tool_execution_start", "toolCallId": "r", "toolName": "Read", "args": {},
            "detail": {"kind": "read", "path": "/p/x"}, "parentToolCallId": "a"})));
        agent.handle(&event(json!({"type": "tool_execution_update", "toolCallId": "a", "detail": {"kind": "sub_agent", "toolUses": 1}})));
        let card = agent.transcript[0].tool.clone().unwrap();
        assert_eq!((card.sub_agent_type.as_deref(), card.tool_uses, card.badge("en").as_deref()), (Some("Explore"), Some(1), Some("Explore")));
        assert_eq!(agent.transcript[1].tool.as_ref().unwrap().parent_call_id.as_deref(), Some("a"));
        let rows = agent.transcript_from_messages(&[
            json!({"role": "assistant", "content": [{"type": "toolCall", "id": "r", "name": "Read", "arguments": {}, "parentToolCallId": "a"}]}),
            json!({"role": "toolResult", "toolCallId": "r", "detail": {"kind": "read"}, "status": "completed", "parentToolCallId": "a", "content": []}),
        ]);
        assert_eq!(rows[0].tool.as_ref().unwrap().parent_call_id.as_deref(), Some("a"));
    }

    fn two_turns(agent: &mut AgentCoordinator) {
        for (prompt, answer) in [("First", "One"), ("Second", "Two")] {
            agent.push_user_entry(prompt, Vec::new());
            agent.handle(&event(json!({"type": "agent_start"})));
            agent.handle(&event(json!({"type": "message_start", "message": {"role": "assistant"}})));
            agent.handle(&event(json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": answer}})));
            agent.handle(&event(json!({"type": "agent_end", "outcome": "completed"})));
        }
    }

    #[test]
    fn turn_cuts_count_prompts_and_prompts_learn_how_long_their_turn_ran() {
        let mut agent = coordinator();
        two_turns(&mut agent);
        assert!(matches!(agent.transcript[0].meta, EntryMeta::Worked { .. }));
        assert_eq!(agent.turn_cut(0), Some((0, Some("First".into()))));
        assert_eq!(agent.turn_cut(1), Some((1, None)), "an answer keeps its own turn");
        assert_eq!(agent.turn_cut(2), Some((1, Some("Second".into()))));
        assert_eq!(agent.turn_cut(3), Some((2, None)));
        assert_eq!(agent.prompt_count(), 2);
        // Rows trimmed off the top still count.
        agent.dropped_prompts = 3;
        assert_eq!(agent.turn_cut(2), Some((4, Some("Second".into()))));
        assert_eq!(quote_turns(&agent.transcript, 1, "en"), "Continue from this earlier conversation:\n\n> **You:**\n> First\n>\n> **Assistant:**\n> One");
    }

    #[test]
    fn a_rewind_lists_files_then_reloads_the_chat_and_puts_the_prompt_back() {
        let mut agent = coordinator();
        two_turns(&mut agent);
        agent.rewind_offer = Some(RewindOffer { keep_turns: 1, draft: Some("Second".into()), request_id: Some("dry".into()), ..Default::default() });
        agent.handle(&event(json!({"type": "response", "command": "rewind", "id": "other", "success": true, "data": {"filesChanged": ["x"]}})));
        assert_eq!(agent.rewind_offer.as_ref().unwrap().files, None, "another request's reply is ignored");
        agent.handle(&event(json!({"type": "response", "command": "rewind", "id": "dry", "success": true, "data": {"filesChanged": ["/p/a.tex"], "dryRun": true}})));
        assert_eq!(agent.rewind_offer.as_ref().unwrap().files, Some(vec!["/p/a.tex".to_string()]));
        agent.rewind_offer.as_mut().unwrap().request_id = Some("go".into());
        // The confirmed rewind is out: it cannot be cancelled, and nothing else goes to the backend.
        assert!(agent.is_branching());
        agent.cancel_rewind();
        agent.new_session();
        agent.submit("meanwhile", Vec::new(), false);
        assert!(agent.rewind_offer.is_some(), "its reply must still reload the chat");
        assert_eq!(agent.transcript.len(), 4, "no new chat and no message while it runs");
        agent.handle(&event(json!({"type": "response", "command": "rewind", "id": "go", "success": true, "data": {"filesChanged": ["/p/a.tex"], "conversation": true}})));
        assert!(agent.rewind_offer.is_none());
        assert_eq!(agent.composer_replacement.as_deref(), Some("Second"));
        assert!(agent.transcript.is_empty(), "the chat reloads from the backend");
        agent.messages_request_id = Some("m".into());
        agent.handle(&event(json!({"type": "response", "command": "get_messages", "id": "m", "success": true,
            "data": {"messages": [{"role": "user", "content": [{"type": "text", "text": "First"}]}]}})));
        assert_eq!(agent.transcript.last().unwrap().text, "Rewound the conversation and restored /p/a.tex.", "the notice follows the reloaded chat");

        // A refused dry run leaves only the conversation choice, with the reason.
        agent.rewind_offer = Some(RewindOffer { keep_turns: 0, request_id: Some("dry2".into()), ..Default::default() });
        agent.handle(&event(json!({"type": "response", "command": "rewind", "id": "dry2", "success": false, "error": "outside the project"})));
        let offer = agent.rewind_offer.clone().unwrap();
        assert_eq!(offer.files, Some(Vec::new()));
        assert_eq!(offer.files_note.as_deref(), Some("Files cannot be restored: outside the project"));
    }

    #[test]
    fn a_fork_reply_clears_the_chat_and_says_so() {
        let mut agent = coordinator();
        two_turns(&mut agent);
        agent.fork_request = Some(("f".into(), Some("Second".into())));
        agent.handle(&event(json!({"type": "response", "command": "fork_session", "id": "f", "success": true, "data": {"sessionPath": "/s/claude-x.jsonl"}})));
        assert!(agent.transcript.is_empty());
        assert!(agent.notice_after_reload.as_deref().is_some_and(|n| n.starts_with("Forked into a new chat.")));
        assert_eq!(agent.composer_replacement.as_deref(), Some("Second"));
        agent.fork_request = Some(("g".into(), None));
        agent.handle(&event(json!({"type": "response", "command": "fork_session", "id": "g", "success": false, "error": "boom"})));
        assert_eq!(agent.transcript.last().unwrap().text, "Could not fork the chat: boom");
        assert_eq!(agent.transcript.last().unwrap().status, TranscriptStatus::Failed);
    }
}

#[cfg(test)]
mod wave2d_tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn event(value: Value) -> PiRPCEvent {
        PiRPCEvent::new(value.as_object().unwrap().clone()).unwrap()
    }

    fn coordinator() -> AgentCoordinator {
        AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()))
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pitex-w2d-{label}-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn line_too_long_ends_running_turn_and_stop_and_new_session_clear_is_running() {
        // A 5 MiB protocol line (e.g. two 1.7 MiB screenshots echoed in agent_end)
        // is accepted by the raised cap.
        let mut big = Vec::with_capacity(5 * 1024 * 1024 + 32);
        big.extend_from_slice(b"{\"type\":\"agent_end\",\"pad\":\"");
        big.extend(std::iter::repeat(b'a').take(5 * 1024 * 1024));
        big.extend_from_slice(b"\"}\n");
        let mut cursor = std::io::Cursor::new(big);
        assert!(matches!(
            next_agent_stdout_line(&mut cursor, AGENT_STDOUT_LINE_CAP),
            Some(AgentStdoutLine::Line(line)) if line.len() > 5 * 1024 * 1024
        ));

        // An over-cap line emits line_too_long, which ends the running turn with an error.
        let mut agent = coordinator();
        agent.handle(&event(json!({"type": "agent_start"})));
        assert!(agent.is_running);
        agent.handle(&event(json!({"type": "line_too_long", "limitBytes": AGENT_STDOUT_LINE_CAP as u64})));
        assert!(!agent.is_running, "line_too_long must end the running turn");
        assert!(agent.status_message.as_deref().is_some_and(|m| m.contains("MiB")));
        assert!(agent.transcript.iter().any(|e| e.status == TranscriptStatus::Failed));

        // Stop clears is_running on its own even without a subsequent agent_end.
        agent.handle(&event(json!({"type": "agent_start"})));
        assert!(agent.is_running);
        agent.stop();
        assert!(!agent.is_running, "stop must clear is_running locally");

        // New chat clears is_running on its own even without a subsequent agent_end.
        agent.handle(&event(json!({"type": "agent_start"})));
        assert!(agent.is_running);
        agent.new_session();
        assert!(!agent.is_running, "new_session must clear is_running locally");
    }

    #[test]
    fn restart_when_idle_postpones_until_agent_end_without_killing_turn() {
        let mut agent = coordinator();
        agent.connection = Connection::Ready;
        agent.push_user_entry("Rewrite the abstract.", Vec::new());
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.handle(&event(json!({"type": "message_start", "message": {"role": "assistant"}})));
        agent.handle(&event(json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "Draft answer."}})));

        agent.restart_when_idle();
        assert!(agent.is_running, "config change must not kill a running turn");
        assert!(agent.pending_restart);
        assert_eq!(agent.connection, Connection::Ready);
        assert_eq!(agent.transcript.last().unwrap().text, "Draft answer.");

        agent.handle(&event(json!({"type": "agent_end", "outcome": "completed"})));
        assert!(!agent.is_running);
        assert!(!agent.pending_restart, "postponed restart must run once agent_end arrives");
        assert_eq!(agent.connection, Connection::Idle);
        assert_eq!(agent.transcript.last().unwrap().text, "Draft answer.");
    }

    #[test]
    fn deferred_queue_drain_uses_fresh_context_and_persists_at_dispatch_time() {
        let mut agent = coordinator();
        agent.defer_drain_to_host = true;
        agent.capabilities = AgentCapabilities { steer: true, images: true, ..Default::default() };
        let doc = Rc::new(RefCell::new("TWO".to_string()));
        let doc_reader = doc.clone();
        agent.context_provider = Some(Box::new(move || AgentContextSnapshot {
            active_path: Some("main.tex".into()),
            active_text: Some(doc_reader.borrow().clone()),
            ..Default::default()
        }));
        let saves = Rc::new(RefCell::new(0usize));
        let saves_writer = saves.clone();
        agent.persist_dirty_sessions = Some(Box::new(move || {
            *saves_writer.borrow_mut() += 1;
            None
        }));

        agent.handle(&event(json!({"type": "agent_start"})));
        agent.submit("check doc", Vec::new(), false);
        assert!(agent.prompt_wire.is_empty());

        // Turn finishes: host is signaled to refresh context and persist before dispatch.
        agent.handle(&event(json!({"type": "agent_end"})));
        assert!(agent.drain_pending());
        assert!(agent.prompt_wire.is_empty());

        // Host updates the document context and flushes the drain.
        *doc.borrow_mut() = "THREE".to_string();
        agent.flush_pending_drain();
        assert!(!agent.drain_pending());
        assert_eq!(*saves.borrow(), 1, "queued message must persist dirty buffers at dispatch time");
        assert_eq!(agent.prompt_wire.len(), 1);
        let wire = agent.prompt_wire[0]["message"].as_str().unwrap();
        assert!(wire.contains("THREE") && !wire.contains("TWO"), "wire carried stale context: {wire}");
    }

    #[test]
    fn tool_cards_finish_after_history_limit_trims_earlier_rows() {
        let mut agent = coordinator();
        agent.history_limit = 50;
        for i in 0..55 {
            agent.push_user_entry(&format!("old {i}"), Vec::new());
        }
        agent.handle(&event(json!({"type": "tool_execution_start", "toolCallId": "read-a", "toolName": "read", "args": {"path": "a.tex"}})));
        agent.handle(&event(json!({"type": "tool_execution_start", "toolCallId": "read-b", "toolName": "read", "args": {"path": "b.tex"}})));
        agent.handle(&event(json!({"type": "tool_execution_end", "toolCallId": "read-a", "toolName": "read", "isError": false, "result": {"content": [{"type": "text", "text": "alpha"}]}})));
        agent.handle(&event(json!({"type": "tool_execution_end", "toolCallId": "read-b", "toolName": "read", "isError": false, "result": {"content": [{"type": "text", "text": "beta"}]}})));

        let tools: Vec<_> = agent
            .transcript
            .iter()
            .filter(|e| e.role == TranscriptRole::Tool)
            .map(|e| (e.status, e.detail.clone()))
            .collect();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].0, TranscriptStatus::Done, "read-a must not stay Running after trimming");
        assert_eq!(tools[1].0, TranscriptStatus::Done, "read-b must finish too");
        assert!(tools[0].1.contains("alpha"));
        assert!(tools[1].1.contains("beta"));
    }

    #[test]
    fn process_did_exit_sets_pending_resume_when_transcript_is_on_screen() {
        let dir = temp_dir("crash-resume");
        let session = dir.join("pi-session.jsonl");
        std::fs::write(
            &session,
            "{\"type\":\"session\",\"version\":1,\"id\":\"s1\",\"cwd\":\"/p\"}\n{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
        )
        .unwrap();

        let mut agent = coordinator();
        agent.push_user_entry("hi", Vec::new());
        agent.session_file = Some(session.clone());
        agent.intentional_stop = false;
        agent.process_did_exit();

        assert_eq!(
            agent.pending_resume.as_deref(),
            Some(session.as_path()),
            "a crash with a transcript on screen must schedule resume for the next launch"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_summary_reads_first_user_message_with_large_image_over_512kib() {
        let dir = temp_dir("large-image-history");
        let path = dir.join("chat.jsonl");
        let big_b64 = "A".repeat(650 * 1024);
        let line1 = "{\"type\":\"session\",\"version\":1,\"id\":\"s1\",\"cwd\":\"/p\"}";
        let line2 = json!({
            "type": "message",
            "message": {
                "role": "user",
                "content": [
                    {"type": "image", "mimeType": "image/png", "data": big_b64},
                    {"type": "text", "text": "describe figure"}
                ]
            }
        })
        .to_string();
        std::fs::write(&path, format!("{line1}\n{line2}\n")).unwrap();

        let summary = session_summary(&path).expect("chat with 650 KiB image must appear in History");
        assert_eq!(summary.title, "describe figure");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_authentication_script_switches_to_utf8_code_page_and_uses_ascii_banner() {
        let script = pi_installer::format_windows_authentication_script(
            r"C:\Users\Jörg\pitex\pi",
            r"C:\Users\Jörg\node;C:\Windows\System32",
            "Login",
            "/login",
            r#""C:\Users\Jörg\node\node.exe" "cli.js""#,
        );
        assert!(script.starts_with("@echo off\r\nchcp 65001 >nul\r\n"), "{script}");
        assert!(script.contains(r#"set "PI_CODING_AGENT_DIR=C:\Users\Jörg\pitex\pi""#));
        assert!(!script.contains('—'), "banner must stay ASCII: {script}");
    }

    #[cfg(unix)]
    #[test]
    fn utf8_env_vars_skips_non_utf8_values_without_panicking() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let _env = pi_installer::tests::env_lock();
        let key = "PITEX_TEST_NONUTF8_VAR";
        std::env::set_var(key, OsStr::from_bytes(b"/tmp/caf\xe9"));
        let vars = utf8_env_vars();
        std::env::remove_var(key);
        assert!(!vars.contains_key(key), "non-UTF-8 value must be skipped instead of panicking");
    }

    #[test]
    fn failed_persist_does_not_leave_unsent_user_message_in_transcript() {
        let mut agent = coordinator();
        agent.persist_dirty_sessions = Some(Box::new(|| Some("disk full".into())));
        agent.submit("do not ghost me", Vec::new(), false);

        assert!(agent.prompt_wire.is_empty());
        assert!(
            !agent.transcript.iter().any(|e| e.role == TranscriptRole::User),
            "unsent message must not appear in transcript as sent"
        );
        assert_eq!(agent.transcript.len(), 1);
        assert_eq!(agent.transcript[0].role, TranscriptRole::Notice);
        assert_eq!(agent.transcript[0].status, TranscriptStatus::Failed);
    }

    #[cfg(unix)]
    fn wave2d_env_lock() -> std::sync::MutexGuard<'static, ()> {
        pi_installer::tests::env_lock()
    }

    #[cfg(not(unix))]
    fn wave2d_env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn session_directory_distinguishes_punctuation_and_bounds_long_cjk_paths() {
        let _env = wave2d_env_lock();
        let root = temp_dir("session-dir");
        std::env::set_var("PI_CODING_AGENT_DIR", root.join("pi"));
        let variants = [
            Path::new("/work/icml 2026"),
            Path::new("/work/icml-2026"),
            Path::new("/work/icml_2026"),
            Path::new("/work/icml/2026"),
        ];
        let dirs: std::collections::HashSet<PathBuf> =
            variants.iter().map(|p| session_directory(p)).collect();
        assert_eq!(dirs.len(), variants.len(), "paths differing only in punctuation must not collide");

        let long_cjk = PathBuf::from(format!("/work/{}", "論文".repeat(120)));
        let cjk_dir = session_directory(&long_cjk);
        let name_len = cjk_dir.file_name().unwrap().as_encoded_bytes().len();
        assert!(name_len <= 128, "folder name too long ({name_len} bytes)");
        std::fs::create_dir_all(&cjk_dir).expect("long CJK session directory must be creatable");

        std::env::remove_var("PI_CODING_AGENT_DIR");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pre_1_2_11_session_folder_moves_to_the_new_name_once() {
        let _env = wave2d_env_lock();
        let root = temp_dir("session-dir-legacy");
        std::env::set_var("PI_CODING_AGENT_DIR", root.join("pi"));
        let project = Path::new("/work/My Paper");
        let legacy = root.join("pi").join("pitex-sessions").join("-work-My-Paper");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("chat.jsonl"), "old chat\n").unwrap();

        let sessions = prepare_session_directory(project);
        assert_eq!(sessions, session_directory(project));
        assert_eq!(std::fs::read_to_string(sessions.join("chat.jsonl")).unwrap(), "old chat\n");
        assert!(!legacy.exists());

        std::env::remove_var("PI_CODING_AGENT_DIR");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_chats_merge_into_a_session_folder_that_already_exists() {
        let _env = wave2d_env_lock();
        let root = temp_dir("session-dir-merge");
        std::env::set_var("PI_CODING_AGENT_DIR", root.join("pi"));
        let project = Path::new("/work/My Paper");
        // 1.2.11 created the new folder at start and left the old one.
        let sessions = session_directory(project);
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(sessions.join("new.jsonl"), "new chat\n").unwrap();
        std::fs::write(sessions.join("same.jsonl"), "current\n").unwrap();
        let legacy = root.join("pi").join("pitex-sessions").join("-work-My-Paper");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("old.jsonl"), "old chat\n").unwrap();
        std::fs::write(legacy.join("same.jsonl"), "older\n").unwrap();

        assert_eq!(prepare_session_directory(project), sessions);
        assert_eq!(std::fs::read_to_string(sessions.join("old.jsonl")).unwrap(), "old chat\n");
        assert_eq!(std::fs::read_to_string(sessions.join("new.jsonl")).unwrap(), "new chat\n");
        // A name taken in the new folder is never overwritten; the old chat stays put.
        assert_eq!(std::fs::read_to_string(sessions.join("same.jsonl")).unwrap(), "current\n");
        assert_eq!(std::fs::read_to_string(legacy.join("same.jsonl")).unwrap(), "older\n");

        std::fs::remove_file(legacy.join("same.jsonl")).unwrap();
        prepare_session_directory(project);
        assert!(!legacy.exists(), "an emptied legacy folder is removed");

        std::env::remove_var("PI_CODING_AGENT_DIR");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// R9M-04 (Rust twin): the legacy index merges in, and a bare mirror
    /// `<prefix>-<threadId>.jsonl` of a thread a legacy chat holds goes, so
    /// History lists that conversation once.
    #[test]
    fn legacy_index_merges_and_drops_the_mirror_of_a_legacy_chat() {
        let _env = wave2d_env_lock();
        let root = temp_dir("session-index-merge");
        std::env::set_var("PI_CODING_AGENT_DIR", root.join("pi"));
        let project = Path::new("/work/My Paper");
        let sessions = session_directory(project);
        std::fs::create_dir_all(&sessions).unwrap();
        // 1.2.12 mirrored thread T1 (a Pitex chat) and T2 (a terminal chat).
        std::fs::write(sessions.join("claude-T1.jsonl"), "mirror\n").unwrap();
        std::fs::write(sessions.join("claude-T2.jsonl"), "terminal\n").unwrap();
        std::fs::write(
            sessions.join(SESSION_INDEX_NAME),
            r#"{"version":1,"sessions":{"claude-T1.jsonl":{"threadId":"T1","updatedAt":"b"},"claude-T2.jsonl":{"threadId":"T2","updatedAt":"b"}}}"#,
        )
        .unwrap();
        let legacy = root.join("pi").join("pitex-sessions").join("-work-My-Paper");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("claude-U1.jsonl"), "saved transcript\n").unwrap();
        std::fs::write(
            legacy.join(SESSION_INDEX_NAME),
            r#"{"version":1,"sessions":{"claude-U1.jsonl":{"threadId":"T1","model":"m","updatedAt":"a"}}}"#,
        )
        .unwrap();

        assert_eq!(prepare_session_directory(project), sessions);
        let index: Value = serde_json::from_slice(&std::fs::read(sessions.join(SESSION_INDEX_NAME)).unwrap()).unwrap();
        let mut keys: Vec<&str> = index["sessions"].as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["claude-T2.jsonl", "claude-U1.jsonl"]);
        assert_eq!(index["sessions"]["claude-U1.jsonl"]["model"], "m");
        assert!(!sessions.join("claude-T1.jsonl").exists(), "the mirror of the legacy chat goes");
        assert!(sessions.join("claude-T2.jsonl").exists());
        assert_eq!(std::fs::read_to_string(sessions.join("claude-U1.jsonl")).unwrap(), "saved transcript\n");
        assert!(!legacy.exists());

        std::env::remove_var("PI_CODING_AGENT_DIR");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// R10L-03: a mirror stays while the legacy chat of its thread is not on
    /// disk. R10M-07: the duplicate 1.2.13 left (legacy folder already gone)
    /// goes once that chat is there.
    #[test]
    fn duplicate_mirror_goes_only_beside_the_real_chat() {
        let _env = wave2d_env_lock();
        let root = temp_dir("session-index-mirrors");
        std::env::set_var("PI_CODING_AGENT_DIR", root.join("pi"));
        let project = Path::new("/work/My Paper");
        let sessions = session_directory(project);
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(sessions.join("claude-T1.jsonl"), "mirror\n").unwrap();
        std::fs::write(
            sessions.join(SESSION_INDEX_NAME),
            r#"{"version":1,"sessions":{"claude-T1.jsonl":{"threadId":"T1","updatedAt":"b"}}}"#,
        )
        .unwrap();
        let legacy = root.join("pi").join("pitex-sessions").join("-work-My-Paper");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(
            legacy.join(SESSION_INDEX_NAME),
            r#"{"version":1,"sessions":{"claude-U1.jsonl":{"threadId":"T1","updatedAt":"a"}}}"#,
        )
        .unwrap();
        let keys = || -> Vec<String> {
            let index: Value = serde_json::from_slice(&std::fs::read(sessions.join(SESSION_INDEX_NAME)).unwrap()).unwrap();
            let mut keys: Vec<String> = index["sessions"].as_object().unwrap().keys().cloned().collect();
            keys.sort_unstable();
            keys
        };

        prepare_session_directory(project);
        assert!(sessions.join("claude-T1.jsonl").exists(), "no legacy chat on disk, so the mirror stays");
        assert_eq!(keys(), ["claude-T1.jsonl", "claude-U1.jsonl"]);

        // The 1.2.13 state: both entries, the legacy chat moved, no legacy folder.
        assert!(!legacy.exists());
        std::fs::write(sessions.join("claude-U1.jsonl"), "saved transcript\n").unwrap();
        prepare_session_directory(project);
        assert!(!sessions.join("claude-T1.jsonl").exists());
        assert_eq!(keys(), ["claude-U1.jsonl"]);

        std::env::remove_var("PI_CODING_AGENT_DIR");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pinned_node_directory_does_not_escape_overridden_agent_dir_and_requires_marker() {
        let _env = wave2d_env_lock();
        let root = temp_dir("node-guard");
        let user_node = root.join("node");
        std::fs::create_dir_all(&user_node).unwrap();
        std::fs::write(user_node.join("package.json"), "{\"name\":\"my-app\"}").unwrap();

        let agent_dir = root.join("agent");
        std::env::set_var("PI_CODING_AGENT_DIR", &agent_dir);
        let pinned = pi_paths::pinned_node_directory();
        assert_ne!(pinned, user_node, "pinned node must not collide with sibling user node/");
        assert!(pinned.starts_with(&agent_dir), "pinned node must stay under overridden agent dir: {}", pinned.display());

        // Even if replace_managed_node_dir is pointed at an existing directory
        // without Pitex's ownership marker, it must refuse and preserve it.
        let unpacked = root.join("unpacked-1");
        std::fs::create_dir_all(&unpacked).unwrap();
        let err = pi_installer::replace_managed_node_dir(&unpacked, &user_node).unwrap_err();
        assert!(err.contains("not created by Pitex"), "{err}");
        assert!(user_node.join("package.json").is_file(), "unrelated directory must stay intact");

        // A directory created by Pitex (carrying the marker) can be replaced cleanly.
        let managed_target = root.join("managed-node");
        let unpacked2 = root.join("unpacked-2");
        std::fs::create_dir_all(&unpacked2).unwrap();
        std::fs::write(unpacked2.join("v.txt"), "1").unwrap();
        pi_installer::replace_managed_node_dir(&unpacked2, &managed_target).unwrap();
        assert!(managed_target.join(pi_installer::PINNED_NODE_MARKER).is_file());

        let unpacked3 = root.join("unpacked-3");
        std::fs::create_dir_all(&unpacked3).unwrap();
        std::fs::write(unpacked3.join("v.txt"), "2").unwrap();
        pi_installer::replace_managed_node_dir(&unpacked3, &managed_target).unwrap();
        assert_eq!(std::fs::read_to_string(managed_target.join("v.txt")).unwrap(), "2");

        std::env::remove_var("PI_CODING_AGENT_DIR");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_bundled_skills_preserves_user_additions_and_edits_while_updating_unmodified_files() {
        let root = temp_dir("skills-sync");
        let bundled_v1 = root.join("bundled-v1/humanizer");
        let bundled_v2 = root.join("bundled-v2/humanizer");
        let dest = root.join("skills");
        std::fs::create_dir_all(&bundled_v1).unwrap();
        std::fs::write(bundled_v1.join("SKILL.md"), "v1 skill").unwrap();
        std::fs::write(bundled_v1.join("helper.txt"), "v1 helper").unwrap();

        pi_installer::install_bundled_skills_from(&root.join("bundled-v1"), &dest).unwrap();
        let installed = dest.join("humanizer");
        // User adds a custom file and edits SKILL.md, leaving helper.txt unmodified.
        std::fs::write(installed.join("custom.md"), "my custom rules").unwrap();
        std::fs::write(installed.join("SKILL.md"), "my edited skill").unwrap();

        std::fs::create_dir_all(&bundled_v2).unwrap();
        std::fs::write(bundled_v2.join("SKILL.md"), "v2 skill").unwrap();
        std::fs::write(bundled_v2.join("helper.txt"), "v2 helper").unwrap();
        std::fs::write(bundled_v2.join("new.txt"), "v2 new").unwrap();

        pi_installer::install_bundled_skills_from(&root.join("bundled-v2"), &dest).unwrap();
        assert_eq!(std::fs::read_to_string(installed.join("custom.md")).unwrap(), "my custom rules");
        assert_eq!(std::fs::read_to_string(installed.join("SKILL.md")).unwrap(), "my edited skill");
        assert_eq!(std::fs::read_to_string(installed.join("helper.txt")).unwrap(), "v2 helper");
        assert_eq!(std::fs::read_to_string(installed.join("new.txt")).unwrap(), "v2 new");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bundled_skills_remove_obsolete_unmodified_files_and_prune_empty_parents() {
        let root = temp_dir("skills-obsolete");
        let bundled_v1 = root.join("bundled-v1/doctor");
        let bundled_v2 = root.join("bundled-v2/doctor");
        let dest = root.join("skills");

        std::fs::create_dir_all(bundled_v1.join("obsolete/deep")).unwrap();
        std::fs::create_dir_all(bundled_v1.join("kept")).unwrap();
        std::fs::create_dir_all(bundled_v1.join("shared")).unwrap();
        std::fs::write(bundled_v1.join("SKILL.md"), "v1 skill\n").unwrap();
        std::fs::write(bundled_v1.join("obsolete/deep/unmodified.txt"), "old untouched\n").unwrap();
        std::fs::write(bundled_v1.join("kept/edited.txt"), "old edited\n").unwrap();
        std::fs::write(bundled_v1.join("shared/drop.txt"), "old sibling\n").unwrap();

        pi_installer::install_bundled_skills_from(&root.join("bundled-v1"), &dest).unwrap();

        let installed = dest.join("doctor");
        std::fs::write(installed.join("kept/edited.txt"), "user changed\n").unwrap();
        std::fs::write(installed.join("shared/keep-me.txt"), "user file\n").unwrap();

        std::fs::create_dir_all(&bundled_v2).unwrap();
        std::fs::write(bundled_v2.join("SKILL.md"), "v2 skill\n").unwrap();

        pi_installer::install_bundled_skills_from(&root.join("bundled-v2"), &dest).unwrap();

        assert_eq!(std::fs::read_to_string(installed.join("SKILL.md")).unwrap(), "v2 skill\n");
        assert!(std::fs::symlink_metadata(installed.join("obsolete/deep/unmodified.txt")).is_err());
        assert!(std::fs::symlink_metadata(installed.join("obsolete")).is_err());
        assert_eq!(std::fs::read_to_string(installed.join("kept/edited.txt")).unwrap(), "user changed\n");
        assert!(std::fs::symlink_metadata(installed.join("shared/drop.txt")).is_err());
        assert_eq!(std::fs::read_to_string(installed.join("shared/keep-me.txt")).unwrap(), "user file\n");
        assert!(std::fs::symlink_metadata(&installed).unwrap().is_dir());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bundled_skills_never_adopt_user_owned_dir_and_migrate_legacy_marker() {
        let root = temp_dir("skills-v1-legacy");
        let bundled_v1 = root.join("bundled-v1/humanizer");
        let bundled_v2 = root.join("bundled-v2/humanizer");
        std::fs::create_dir_all(bundled_v1.join("scripts")).unwrap();
        std::fs::write(bundled_v1.join("SKILL.md"), "v1 skill\n").unwrap();
        std::fs::write(bundled_v1.join("scripts/helper.py"), "v1 helper\n").unwrap();
        std::fs::write(bundled_v1.join("extra.txt"), "v1 extra\n").unwrap();

        // User-owned directory without manifest or legacy marker must remain completely untouched.
        let dest_user = root.join("user-skills");
        let user_skill = dest_user.join("humanizer");
        std::fs::create_dir_all(&user_skill).unwrap();
        std::fs::write(user_skill.join("SKILL.md"), "my own skill\n").unwrap();

        pi_installer::install_bundled_skills_from(&root.join("bundled-v1"), &dest_user).unwrap();
        assert_eq!(std::fs::read_to_string(user_skill.join("SKILL.md")).unwrap(), "my own skill\n");
        assert!(std::fs::symlink_metadata(user_skill.join("scripts/helper.py")).is_err());
        assert!(std::fs::symlink_metadata(user_skill.join(pi_installer::BUNDLED_SKILL_MANIFEST)).is_err());

        // Legacy Pitex installation carrying `.pitex-bundled-skill` migrates cleanly.
        let dest_legacy = root.join("legacy-skills");
        let legacy_skill = dest_legacy.join("humanizer");
        std::fs::create_dir_all(legacy_skill.join("scripts")).unwrap();
        std::fs::write(legacy_skill.join(pi_installer::BUNDLED_SKILL_LEGACY_MARKER), "pitex-bundled-skill\n").unwrap();
        std::fs::write(legacy_skill.join("SKILL.md"), "user edited skill\n").unwrap();
        std::fs::write(legacy_skill.join("scripts/helper.py"), "v1 helper\n").unwrap();
        std::fs::write(legacy_skill.join("custom.md"), "user notes\n").unwrap();

        pi_installer::install_bundled_skills_from(&root.join("bundled-v1"), &dest_legacy).unwrap();
        assert_eq!(std::fs::read_to_string(legacy_skill.join("SKILL.md")).unwrap(), "user edited skill\n");
        assert_eq!(std::fs::read_to_string(legacy_skill.join("scripts/helper.py")).unwrap(), "v1 helper\n");
        assert_eq!(std::fs::read_to_string(legacy_skill.join("extra.txt")).unwrap(), "v1 extra\n");
        assert_eq!(std::fs::read_to_string(legacy_skill.join("custom.md")).unwrap(), "user notes\n");
        assert!(std::fs::symlink_metadata(legacy_skill.join(pi_installer::BUNDLED_SKILL_LEGACY_MARKER)).is_err());
        assert!(std::fs::symlink_metadata(legacy_skill.join(pi_installer::BUNDLED_SKILL_MANIFEST)).unwrap().is_file());

        // Subsequent update updates unmodified files and removes obsolete ones while preserving edits.
        std::fs::create_dir_all(bundled_v2.join("scripts")).unwrap();
        std::fs::write(bundled_v2.join("SKILL.md"), "v2 skill\n").unwrap();
        std::fs::write(bundled_v2.join("scripts/helper.py"), "v2 helper\n").unwrap();
        pi_installer::install_bundled_skills_from(&root.join("bundled-v2"), &dest_legacy).unwrap();
        assert_eq!(std::fs::read_to_string(legacy_skill.join("SKILL.md")).unwrap(), "user edited skill\n");
        assert_eq!(std::fs::read_to_string(legacy_skill.join("scripts/helper.py")).unwrap(), "v2 helper\n");
        assert!(std::fs::symlink_metadata(legacy_skill.join("extra.txt")).is_err());
        assert_eq!(std::fs::read_to_string(legacy_skill.join("custom.md")).unwrap(), "user notes\n");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bundled_skills_reject_manifest_path_traversal_and_unsafe_relative_paths() {
        assert_eq!(
            pi_installer::safe_relative_components("scripts/helper.py"),
            Some(vec!["scripts", "helper.py"])
        );
        for bad in [
            "",
            ".",
            "..",
            "../escape.txt",
            "../../outside/victim.tex",
            "sub/../escape.txt",
            "sub/./file.txt",
            "/etc/passwd",
            "a//b.txt",
            "a/",
            "sub\\..\\escape.txt",
            "C:escape.txt",
            "C:/escape.txt",
            "bad\0name.txt",
            pi_installer::BUNDLED_SKILL_MANIFEST,
            pi_installer::BUNDLED_SKILL_LEGACY_MARKER,
        ] {
            assert_eq!(
                pi_installer::safe_relative_components(bad),
                None,
                "expected unsafe relative path to be rejected: {bad:?}"
            );
        }

        let root = temp_dir("skills-v5-traversal");
        let bundled = root.join("bundled");
        let dest = root.join("skills");
        let outside = root.join("outside");
        std::fs::create_dir_all(bundled.join("humanizer")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(bundled.join("humanizer/SKILL.md"), "v1\n").unwrap();
        std::fs::write(bundled.join("humanizer/probe.tex"), "precious\n").unwrap();

        let victim = outside.join("victim.tex");
        std::fs::write(&victim, "precious\n").unwrap();

        pi_installer::install_bundled_skills_from(&bundled, &dest).unwrap();
        let manifest_path = dest.join("humanizer").join(pi_installer::BUNDLED_SKILL_MANIFEST);
        let mut manifest: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        let victim_hash = manifest.remove("probe.tex").unwrap();
        std::fs::remove_file(bundled.join("humanizer/probe.tex")).unwrap();

        for bad_key in [
            "../../outside/victim.tex",
            "sub/../../../outside/victim.tex",
            "..\\..\\outside\\victim.tex",
            victim.to_string_lossy().as_ref(),
            pi_installer::BUNDLED_SKILL_MANIFEST,
        ] {
            manifest.insert(bad_key.to_string(), victim_hash.clone());
        }
        std::fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();

        pi_installer::install_bundled_skills_from(&bundled, &dest).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious\n");
        assert!(std::fs::symlink_metadata(&manifest_path).unwrap().is_file());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn bundled_skills_never_follow_directory_dangling_or_hash_matched_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let root = temp_dir("skills-v2-v3-v4");
        let bundled = root.join("bundled");
        std::fs::create_dir_all(bundled.join("my-skill/scripts")).unwrap();
        std::fs::write(bundled.join("my-skill/SKILL.md"), "bundled\n").unwrap();
        std::fs::write(bundled.join("my-skill/scripts/helper.py"), "print('v1')\n").unwrap();
        std::fs::set_permissions(
            bundled.join("my-skill/scripts/helper.py"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        // Source-side symlinks must be skipped.
        let src_outside = root.join("src-outside");
        std::fs::create_dir_all(&src_outside).unwrap();
        std::fs::write(src_outside.join("leak.txt"), "secret\n").unwrap();
        symlink(src_outside.join("leak.txt"), bundled.join("my-skill/leaked-link.txt")).unwrap();
        symlink(&src_outside, bundled.join("my-skill/leaked-dir")).unwrap();
        symlink(&src_outside, bundled.join("linked-skill")).unwrap();

        // V2a: Symlinked destination root (existing or dangling) must not be followed.
        let dest_sym_outside = root.join("dest-sym-outside");
        std::fs::create_dir_all(&dest_sym_outside).unwrap();
        let dest_sym = root.join("dest-sym-link");
        symlink(&dest_sym_outside, &dest_sym).unwrap();
        pi_installer::install_bundled_skills_from(&bundled, &dest_sym).unwrap();
        assert!(std::fs::symlink_metadata(dest_sym_outside.join("my-skill")).is_err());

        let dest_dangling_target = root.join("dest-dangling-target");
        let dest_dangling = root.join("dest-dangling-link");
        symlink(&dest_dangling_target, &dest_dangling).unwrap();
        pi_installer::install_bundled_skills_from(&bundled, &dest_dangling).unwrap();
        assert!(std::fs::symlink_metadata(&dest_dangling_target).is_err());

        // Symlinked legacy marker in a user-owned skill directory does not grant ownership.
        let dest_sym_marker = root.join("d-sym-marker/skills");
        let sym_marker_skill = dest_sym_marker.join("my-skill");
        let marker_outside = root.join("d-sym-marker/outside-marker");
        std::fs::create_dir_all(&sym_marker_skill).unwrap();
        std::fs::write(&marker_outside, "legacy\n").unwrap();
        std::fs::write(sym_marker_skill.join("SKILL.md"), "user owned\n").unwrap();
        symlink(&marker_outside, sym_marker_skill.join(pi_installer::BUNDLED_SKILL_LEGACY_MARKER)).unwrap();
        pi_installer::install_bundled_skills_from(&bundled, &dest_sym_marker).unwrap();
        assert_eq!(std::fs::read_to_string(sym_marker_skill.join("SKILL.md")).unwrap(), "user owned\n");
        assert!(std::fs::symlink_metadata(sym_marker_skill.join("scripts/helper.py")).is_err());
        assert!(std::fs::symlink_metadata(sym_marker_skill.join(pi_installer::BUNDLED_SKILL_MANIFEST)).is_err());

        // V2b: Symlinked skill directory must not be followed.
        let dest2 = root.join("d2/skills");
        let outside2 = root.join("d2/outside-dotfiles");
        std::fs::create_dir_all(&dest2).unwrap();
        std::fs::create_dir_all(&outside2).unwrap();
        std::fs::write(outside2.join("SKILL.md"), "dotfiles\n").unwrap();
        symlink(&outside2, dest2.join("my-skill")).unwrap();
        pi_installer::install_bundled_skills_from(&bundled, &dest2).unwrap();
        assert_eq!(std::fs::read_to_string(outside2.join("SKILL.md")).unwrap(), "dotfiles\n");
        assert!(std::fs::symlink_metadata(outside2.join("scripts/helper.py")).is_err());
        assert!(std::fs::symlink_metadata(outside2.join(pi_installer::BUNDLED_SKILL_MANIFEST)).is_err());

        // V2c: Symlinked intermediate subdirectory and symlinked manifest must not be followed.
        let dest2c = root.join("d2c/skills");
        let outside2c = root.join("d2c/outside");
        let skill2c = dest2c.join("my-skill");
        std::fs::create_dir_all(outside2c.join("scripts")).unwrap();
        std::fs::create_dir_all(&skill2c).unwrap();
        std::fs::write(outside2c.join("scripts/helper.py"), "outside script\n").unwrap();
        std::fs::write(outside2c.join("manifest.json"), "{}\n").unwrap();
        std::fs::write(skill2c.join(pi_installer::BUNDLED_SKILL_LEGACY_MARKER), "legacy\n").unwrap();
        symlink(outside2c.join("scripts"), skill2c.join("scripts")).unwrap();
        symlink(outside2c.join("manifest.json"), skill2c.join(pi_installer::BUNDLED_SKILL_MANIFEST)).unwrap();
        pi_installer::install_bundled_skills_from(&bundled, &dest2c).unwrap();
        assert_eq!(std::fs::read_to_string(outside2c.join("scripts/helper.py")).unwrap(), "outside script\n");
        assert_eq!(std::fs::read_to_string(outside2c.join("manifest.json")).unwrap(), "{}\n");
        assert_eq!(std::fs::read_to_string(skill2c.join("SKILL.md")).unwrap(), "bundled\n");

        // V3: Dangling leaf symlink must not create a file outside the skills directory.
        let dest3 = root.join("d3/skills");
        let outside3 = root.join("d3/outside");
        std::fs::create_dir_all(&outside3).unwrap();
        pi_installer::install_bundled_skills_from(&bundled, &dest3).unwrap();
        // Verify source-side symlinks were skipped and executable bit preserved.
        assert!(std::fs::symlink_metadata(dest3.join("my-skill/leaked-link.txt")).is_err());
        assert!(std::fs::symlink_metadata(dest3.join("my-skill/leaked-dir")).is_err());
        assert!(std::fs::symlink_metadata(dest3.join("linked-skill")).is_err());
        let mode = std::fs::symlink_metadata(dest3.join("my-skill/scripts/helper.py"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "executable bit should be preserved on Unix");

        std::fs::remove_file(dest3.join("my-skill/scripts/helper.py")).unwrap();
        symlink(outside3.join("created-outside.py"), dest3.join("my-skill/scripts/helper.py")).unwrap();
        pi_installer::install_bundled_skills_from(&bundled, &dest3).unwrap();
        assert!(std::fs::symlink_metadata(outside3.join("created-outside.py")).is_err());

        // V4a: Hash-matched leaf symlink must not be overwritten on bundled update.
        let dest4 = root.join("d4/skills");
        let outside4 = root.join("d4/outside");
        std::fs::create_dir_all(&outside4).unwrap();
        pi_installer::install_bundled_skills_from(&bundled, &dest4).unwrap();
        std::fs::write(outside4.join("external.py"), "print('v1')\n").unwrap();
        std::fs::remove_file(dest4.join("my-skill/scripts/helper.py")).unwrap();
        symlink(outside4.join("external.py"), dest4.join("my-skill/scripts/helper.py")).unwrap();
        std::fs::write(bundled.join("my-skill/scripts/helper.py"), "print('v2')\n").unwrap();
        pi_installer::install_bundled_skills_from(&bundled, &dest4).unwrap();
        assert_eq!(std::fs::read_to_string(outside4.join("external.py")).unwrap(), "print('v1')\n");

        // V4b: Hash-matched leaf symlink must not be deleted (nor target deleted) when obsolete.
        std::fs::remove_file(bundled.join("my-skill/scripts/helper.py")).unwrap();
        pi_installer::install_bundled_skills_from(&bundled, &dest4).unwrap();
        assert_eq!(std::fs::read_to_string(outside4.join("external.py")).unwrap(), "print('v1')\n");
        assert!(
            std::fs::symlink_metadata(dest4.join("my-skill/scripts/helper.py"))
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // Read-only (0o444) unmodified file is atomically replaced via rename.
        let ro_path = dest4.join("my-skill/SKILL.md");
        std::fs::set_permissions(&ro_path, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::write(bundled.join("my-skill/SKILL.md"), "bundled-v2\n").unwrap();
        pi_installer::install_bundled_skills_from(&bundled, &dest4).unwrap();
        assert_eq!(std::fs::read_to_string(&ro_path).unwrap(), "bundled-v2\n");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_set_model_clears_preferred_model_so_recovery_get_state_does_not_retry() {
        let mut store = crate::settings::SettingsStore::new(Default::default());
        let mut agent = AgentCoordinator::new(&store);
        let m1 = PiModelDescriptor { id: "m1".into(), provider: "p1".into(), name: "M1".into(), context_window: None };
        let m2 = PiModelDescriptor { id: "m2".into(), provider: "p1".into(), name: "M2".into(), context_window: None };
        agent.models = vec![m1.clone(), m2.clone()];
        agent.current_model = Some(m1.clone());
        agent.note_live_models();

        let menu = agent.catalog_menu("en");
        let target_row = menu.rows.iter().find(|r| r.model.id == "m2").unwrap().id.clone();
        agent.apply_catalog(&crate::catalog::SelectionIntent::Row(target_row), menu.generation, &mut store, "");
        assert_eq!(agent.model_requests.len(), 1);

        // Simulate backend rejecting set_model, followed by recovery get_state + levels.
        agent.model_settings_request_id = Some("req-1".into());
        agent.is_updating_model_settings = true;
        agent.handle(&event(json!({
            "type": "response", "id": "req-1", "command": "set_model",
            "success": false, "error": "model not available"
        })));
        assert!(agent.preferred_model_id.is_none(), "failed set_model must clear preferred_model_id");
        agent.model_settings_request_id = Some("req-2".into());
        agent.is_updating_model_settings = true;
        agent.handle(&event(json!({
            "type": "response", "id": "req-2", "command": "get_state", "success": true,
            "data": {"model": {"id": "m1", "provider": "p1", "name": "M1"}, "thinkingLevel": "off"}
        })));
        agent.handle(&event(json!({
            "type": "response", "id": "req-2", "command": "get_available_thinking_levels", "success": true,
            "data": {"levels": ["off", "high"]}
        })));
        assert_eq!(agent.model_requests.len(), 1, "rejected model must not be retried");
        assert_eq!(agent.current_model, Some(m1));
    }

    #[cfg(unix)]
    #[test]
    fn history_skips_fifo_without_blocking_and_loads_async_off_ui_thread() {
        let dir = temp_dir("history-fifo");
        let fifo = dir.join("recording.jsonl");
        let status = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success(), "mkfifo failed");
        std::fs::write(
            dir.join("real.jsonl"),
            "{\"type\":\"session\",\"version\":1,\"id\":\"r1\",\"cwd\":\"/p\"}\n{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"hello world\"}}\n",
        )
        .unwrap();

        let mut agent = coordinator();
        agent.session_directory = Some(dir.clone());
        agent.load_past_sessions_async();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !agent.history_requested && std::time::Instant::now() < deadline {
            agent.poll_toolchain();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(agent.history_requested, "history must complete without blocking on the FIFO");
        assert_eq!(agent.past_sessions.len(), 1);
        assert_eq!(agent.past_sessions[0].title, "hello world");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn model_picker_preserves_second_provider_with_same_model_id_across_reply_and_restart() {
        let mut store = crate::settings::SettingsStore::new(Default::default());
        let mut agent = AgentCoordinator::new(&store);
        let first = PiModelDescriptor { id: "claude-sonnet".into(), provider: "anthropic".into(), name: "Sonnet".into(), context_window: None };
        let second = PiModelDescriptor { id: "claude-sonnet".into(), provider: "openrouter".into(), name: "Sonnet".into(), context_window: None };
        agent.models = vec![first.clone(), second.clone()];
        agent.current_model = Some(first.clone());
        agent.note_live_models();

        let menu = agent.catalog_menu("en");
        let second_row = menu
            .rows
            .iter()
            .find(|r| r.model.id == "claude-sonnet" && r.model.provider == "openrouter")
            .unwrap()
            .id
            .clone();
        agent.apply_catalog(&crate::catalog::SelectionIntent::Row(second_row), menu.generation, &mut store, "");
        assert_eq!(agent.model_requests, vec![("openrouter".into(), "claude-sonnet".into())]);

        // Normal get_state + get_available_thinking_levels replies arrive.
        agent.model_settings_request_id = Some("req-1".into());
        agent.is_updating_model_settings = true;
        agent.handle(&event(json!({
            "type": "response", "id": "req-1", "command": "get_state", "success": true,
            "data": {"model": {"id": "claude-sonnet", "provider": "openrouter", "name": "Sonnet"}, "thinkingLevel": "off"}
        })));
        agent.handle(&event(json!({
            "type": "response", "id": "req-1", "command": "get_available_thinking_levels", "success": true,
            "data": {"levels": ["off", "high"]}
        })));
        assert_eq!(agent.current_model, Some(second.clone()));
        assert_eq!(
            agent.model_requests,
            vec![("openrouter".into(), "claude-sonnet".into())],
            "must not switch back to the first provider"
        );

        // Restart: a fresh coordinator seeded from store.ai_default_model() restores openrouter.
        let mut restarted = AgentCoordinator::new(&store);
        restarted.preferred_model_id = Some(store.ai_default_model());
        restarted.current_model = Some(first.clone());
        restarted.handle(&event(json!({
            "type": "response", "command": "get_available_models", "success": true,
            "data": {"models": [
                {"id": "claude-sonnet", "provider": "anthropic", "name": "Sonnet"},
                {"id": "claude-sonnet", "provider": "openrouter", "name": "Sonnet"}
            ]}
        })));
        assert_eq!(
            restarted.model_requests,
            vec![("openrouter".into(), "claude-sonnet".into())],
            "restart must restore the second provider, not the first"
        );
    }
}

#[cfg(test)]
mod turn_end_tests {
    use super::*;

    fn agent() -> AgentCoordinator {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.capabilities = AgentCapabilities { images: true, ..Default::default() };
        agent
    }

    fn feed(agent: &mut AgentCoordinator, event: Value) {
        agent.handle(&PiRPCEvent::new(event.as_object().unwrap().clone()).unwrap());
    }

    fn sent(agent: &AgentCoordinator) -> Vec<String> {
        agent.prompt_wire.iter().filter(|w| w["type"] == "prompt").map(|w| w["message"].as_str().unwrap().rsplit('\n').next().unwrap().to_string()).collect()
    }

    fn tool_status(agent: &AgentCoordinator) -> TranscriptStatus {
        agent.transcript.iter().find(|e| e.role == TranscriptRole::Tool).unwrap().status
    }

    #[test]
    fn a_tool_card_that_never_finished_stops_with_its_turn() {
        for end in ["exit", "backend switch", "agent_end"] {
            let mut agent = agent();
            agent.submit("build it", Vec::new(), false);
            feed(&mut agent, json!({"type": "agent_start"}));
            feed(&mut agent, json!({"type": "tool_execution_start", "toolCallId": "c", "toolName": "bash", "args": {"command": "latexmk"}}));
            match end {
                "agent_end" => feed(&mut agent, json!({"type": "agent_end"})),
                "exit" => agent.process_did_exit(),
                _ => agent.restart(),
            }
            assert!(!agent.is_running);
            assert_eq!(tool_status(&agent), TranscriptStatus::Canceled, "after {end}");
        }
    }

    #[test]
    fn an_unreadable_line_ends_the_turn_like_agent_end() {
        let finished = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut agent = agent();
        let seen = finished.clone();
        agent.on_agent_activity_finished = Some(Box::new(move || seen.set(seen.get() + 1)));
        agent.submit("first", Vec::new(), false);
        feed(&mut agent, json!({"type": "agent_start"}));
        feed(&mut agent, json!({"type": "tool_execution_start", "toolCallId": "c", "toolName": "bash", "args": {"command": "cat big.log"}}));
        agent.submit("queued", Vec::new(), false);
        feed(&mut agent, json!({"type": "line_too_long", "limitBytes": AGENT_STDOUT_LINE_CAP as u64}));
        assert_eq!(sent(&agent), ["first", "queued"], "the queue moves on");
        assert_eq!(finished.get(), 1, "the workspace adopts what the agent wrote");
        assert_eq!(tool_status(&agent), TranscriptStatus::Canceled);
    }

    #[test]
    fn a_queued_message_pi_handles_itself_lets_the_next_one_go() {
        let mut agent = agent();
        agent.submit("first", Vec::new(), false);
        feed(&mut agent, json!({"type": "agent_start"}));
        agent.submit("/ext-command", Vec::new(), false);
        agent.submit("then this", Vec::new(), false);
        feed(&mut agent, json!({"type": "agent_end"}));
        let id = agent.drain_request.clone().unwrap().0;
        feed(&mut agent, json!({"type": "response", "command": "prompt", "id": id, "success": true, "data": {"disposition": "handled"}}));
        assert_eq!(sent(&agent), ["first", "/ext-command", "then this"]);
        assert!(agent.queue.items.iter().all(|item| item.text == "then this"));
    }

    /// The id the last prompt went out with (unit tests read the wire without one).
    fn last_prompt_id(agent: &AgentCoordinator) -> String {
        agent.prompt_in_flight.clone().unwrap()
    }

    #[test]
    fn a_second_message_before_the_first_turn_starts_waits_in_the_queue() {
        let mut agent = agent();
        agent.submit("first", Vec::new(), false);
        agent.submit("second", Vec::new(), false);
        assert_eq!(sent(&agent), ["first"], "pi would accept the second and never run it");
        assert_eq!(agent.queue.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["second"]);
        assert!(!agent.can_send_queued_now());
        feed(&mut agent, json!({"type": "agent_start"}));
        feed(&mut agent, json!({"type": "agent_end"}));
        assert_eq!(sent(&agent), ["first", "second"]);
    }

    #[test]
    fn every_way_a_sent_prompt_ends_frees_the_composer() {
        let ways: [(&str, fn(&mut AgentCoordinator)); 9] = [
            ("agent_start", |a| feed(a, json!({"type": "agent_start"}))),
            ("agent_end", |a| feed(a, json!({"type": "agent_end"}))),
            ("refused", |a| { let id = last_prompt_id(a); feed(a, json!({"type": "response", "command": "prompt", "id": id, "success": false, "error": "Not signed in"})) }),
            ("handled", |a| { let id = last_prompt_id(a); feed(a, json!({"type": "response", "command": "prompt", "id": id, "success": true, "data": {"disposition": "handled"}})) }),
            ("line_too_long", |a| feed(a, json!({"type": "line_too_long"}))),
            ("process exit", |a| a.process_did_exit()),
            ("restart", |a| a.restart()),
            ("shutdown", |a| a.shutdown()),
            ("new chat", |a| a.new_session()),
        ];
        for (name, end) in ways {
            let mut agent = agent();
            agent.submit("first", Vec::new(), false);
            assert!(agent.is_busy(), "{name}: in flight until the turn starts");
            end(&mut agent);
            if name == "agent_start" {
                assert!(agent.is_running);
                continue;
            }
            assert!(!agent.is_busy(), "{name} must end the wait");
        }
        // A reply to a prompt sent before does not end the wait for the one after it.
        let mut agent = agent();
        agent.submit("first", Vec::new(), false);
        feed(&mut agent, json!({"type": "response", "command": "prompt", "id": "older", "success": false, "error": "stale"}));
        assert!(agent.is_busy());
    }

    #[test]
    fn a_config_restart_waits_for_a_sent_prompt_and_still_runs_when_it_is_refused() {
        let mut agent = agent();
        agent.connection = Connection::Ready;
        agent.submit("first", Vec::new(), false);
        agent.restart_when_idle();
        assert_eq!(agent.connection, Connection::Ready, "the prompt is not cut off");
        let id = last_prompt_id(&agent);
        feed(&mut agent, json!({"type": "response", "command": "prompt", "id": id, "success": false, "error": "Not signed in"}));
        assert_eq!(agent.connection, Connection::Idle, "the restart ran");
    }
}

#[cfg(test)]
mod new_chat_tests {
    use super::*;

    fn agent() -> AgentCoordinator {
        AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()))
    }

    fn feed(agent: &mut AgentCoordinator, event: Value) {
        agent.handle(&PiRPCEvent::new(event.as_object().unwrap().clone()).unwrap());
    }

    fn rows(agent: &AgentCoordinator) -> Vec<String> {
        agent.transcript.iter().map(|e| format!("{:?}: {}", e.role, e.text)).collect()
    }

    /// What a bridge sends for the turn New chat cut off.
    #[cfg(unix)]
    fn cut_off_turn_ends(agent: &mut AgentCoordinator) {
        let stopped = json!({"role": "assistant", "content": [{"type": "text", "text": "The proof of Lemma 2 goes as follows: first"}], "stopReason": "error", "errorMessage": "Claude Code stopped before finishing."});
        feed(agent, json!({"type": "tool_execution_end", "toolCallId": "t", "isError": true, "status": "canceled"}));
        feed(agent, json!({"type": "message_end", "message": stopped}));
        feed(agent, json!({"type": "turn_end"}));
        feed(agent, json!({"type": "agent_end", "outcome": "failed", "error": "Claude Code stopped before finishing.", "messages": [stopped]}));
    }

    #[cfg(unix)]
    fn answering(agent: &mut AgentCoordinator) {
        agent.connection = Connection::Ready;
        agent.process = Some(PiAgentProcess::start(Path::new("/bin/sh"), &std::env::temp_dir(), &["-c".into(), "cat >/dev/null".into()], &utf8_env_vars()).unwrap());
        agent.submit("long question", Vec::new(), false);
        feed(agent, json!({"type": "agent_start"}));
        feed(agent, json!({"type": "message_start", "message": {"role": "assistant"}}));
        feed(agent, json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "The proof of Lemma 2 goes as follows: first"}}));
    }

    #[cfg(unix)]
    fn new_session_reply(agent: &mut AgentCoordinator) {
        feed(agent, json!({"type": "response", "command": "new_session", "success": true, "data": {}}));
    }

    #[cfg(unix)]
    #[test]
    fn new_chat_mid_answer_shows_nothing_of_the_cut_off_turn_in_either_order() {
        for late_first in [true, false] {
            let mut agent = agent();
            answering(&mut agent);
            agent.new_session();
            if late_first {
                cut_off_turn_ends(&mut agent);
                new_session_reply(&mut agent);
            } else {
                new_session_reply(&mut agent);
                cut_off_turn_ends(&mut agent);
            }
            assert!(agent.transcript.is_empty(), "late_first={late_first}: {:?}", rows(&agent));
            // The new chat's own turn is shown in full.
            agent.submit("new question", Vec::new(), false);
            feed(&mut agent, json!({"type": "agent_start"}));
            feed(&mut agent, json!({"type": "message_start", "message": {"role": "assistant"}}));
            feed(&mut agent, json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "A fresh answer."}}));
            feed(&mut agent, json!({"type": "message_end", "message": {"role": "assistant", "content": [{"type": "text", "text": "A fresh answer."}]}}));
            feed(&mut agent, json!({"type": "agent_end", "outcome": "completed"}));
            assert_eq!(rows(&agent), ["User: new question", "Assistant: A fresh answer."], "late_first={late_first}");
            agent.shutdown();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_message_typed_right_after_new_chat_waits_for_the_backend_to_leave_the_chat_before() {
        for late_first in [true, false] {
            let mut agent = agent();
            answering(&mut agent);
            agent.new_session();
            agent.submit("new question", Vec::new(), false);
            if late_first {
                cut_off_turn_ends(&mut agent);
                assert_eq!(agent.queue.items.len(), 1, "the backend has not answered New chat");
                new_session_reply(&mut agent);
            } else {
                new_session_reply(&mut agent);
                assert_eq!(agent.queue.items.len(), 1, "the cut-off turn has not ended");
                cut_off_turn_ends(&mut agent);
            }
            let id = agent.drain_request.clone().expect("the waiting message went out").0;
            feed(&mut agent, json!({"type": "response", "command": "prompt", "id": id, "success": true}));
            assert_eq!(rows(&agent), ["User: new question"], "late_first={late_first}");
            agent.shutdown();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_new_chat_the_backend_refuses_leaves_the_typed_message_to_the_user() {
        let mut agent = agent();
        answering(&mut agent);
        feed(&mut agent, json!({"type": "agent_end", "outcome": "completed"}));
        agent.new_session();
        agent.submit("hello", Vec::new(), false);
        feed(&mut agent, json!({"type": "response", "command": "new_session", "success": false, "error": "signed out"}));
        assert_eq!(agent.queue.items.len(), 1);
        assert!(agent.queue.paused && !agent.is_busy(), "the user decides where it goes");
        agent.shutdown();
    }

    /// R16L-07: the prompt New chat cut off may be refused, or run by pi
    /// itself; neither has an agent_end, and the next message must go out.
    #[cfg(unix)]
    #[test]
    fn a_prompt_cut_off_before_its_turn_does_not_hold_the_new_chat_back() {
        let refused = json!({"success": false, "error": "The conversation changed before the message was sent."});
        let handled = json!({"success": true, "data": {"disposition": "handled"}});
        for answer in [refused, handled] {
            for new_session_first in [true, false] {
                for typed_first in [true, false] {
                    let case = format!("{answer} new_session_first={new_session_first} typed_first={typed_first}");
                    let mut agent = agent();
                    agent.connection = Connection::Ready;
                    agent.process = Some(PiAgentProcess::start(Path::new("/bin/sh"), &std::env::temp_dir(), &["-c".into(), "cat >/dev/null".into()], &utf8_env_vars()).unwrap());
                    agent.submit("old question", Vec::new(), false);
                    let mut reply = json!({"type": "response", "command": "prompt", "id": agent.prompt_in_flight.clone().unwrap()});
                    reply.as_object_mut().unwrap().extend(answer.as_object().unwrap().clone());
                    agent.new_session();
                    if typed_first {
                        agent.submit("new question", Vec::new(), false);
                    }
                    if new_session_first {
                        new_session_reply(&mut agent);
                        assert!(agent.drain_request.is_none(), "{case}: the cut-off prompt is unanswered");
                        feed(&mut agent, reply);
                    } else {
                        feed(&mut agent, reply);
                        assert!(agent.drain_request.is_none(), "{case}: the backend has not answered New chat");
                        new_session_reply(&mut agent);
                    }
                    if !typed_first {
                        agent.submit("new question", Vec::new(), false);
                    }
                    assert!(!agent.cut_off_turn, "{case}");
                    assert_eq!(agent.drain_request.is_some(), typed_first, "{case}: a waiting message goes out");
                    assert!(agent.prompt_in_flight.is_some() && !agent.is_running, "{case}: the new question went out");
                    agent.shutdown();
                }
            }
        }
    }

    /// A claude chat that crashed after its first prompt named its file.
    fn crashed(dir: &Path) -> (AgentCoordinator, PathBuf) {
        let open = dir.join("claude-open.jsonl");
        std::fs::write(&open, "{}\n").unwrap();
        let mut agent = agent();
        agent.set_agent_provider("claude");
        agent.submit("first", Vec::new(), false);
        let id = agent.prompt_in_flight.clone().unwrap();
        feed(&mut agent, json!({"type": "response", "command": "prompt", "id": id, "success": true}));
        feed(&mut agent, json!({"type": "agent_start"}));
        feed(&mut agent, json!({"type": "agent_end", "sessionFile": open.to_str().unwrap()}));
        agent.process_did_exit();
        assert_eq!(agent.pending_resume.as_deref(), Some(open.as_path()));
        (agent, open)
    }

    #[test]
    fn after_a_crash_new_chat_starts_a_new_chat_and_a_history_row_opens_that_chat() {
        let dir = std::env::temp_dir().join(format!("pitex-crash-new-chat-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let (mut agent, _) = crashed(&dir);
        agent.new_session();
        assert!(agent.transcript.is_empty(), "New chat clears the crashed chat: {:?}", rows(&agent));
        agent.submit("for a new chat", Vec::new(), false);
        agent.connection = Connection::Ready;
        agent.open_pending_session();
        let kinds: Vec<_> = agent.prompt_wire.iter().map(|w| w["type"].as_str().unwrap().to_string()).collect();
        assert_eq!(kinds, ["prompt", "prompt"], "the relaunch does not reopen the crashed chat");

        let (mut agent, _) = crashed(&dir);
        let other = dir.join("claude-other.jsonl");
        std::fs::write(&other, "{}\n").unwrap();
        let row = AgentSessionSummary { path: other.clone(), modified: std::time::SystemTime::now(), title: "Other".into(), source: "claude" };
        agent.open_session(&row, &mut crate::settings::SettingsStore::new(Default::default()), "en");
        assert_eq!(agent.pending_resume.as_deref(), Some(other.as_path()), "the picked chat opens once the agent is back");
        assert!(agent.transcript.is_empty());
        agent.connection = Connection::Ready;
        agent.open_pending_session();
        let opened = agent.prompt_wire.last().unwrap();
        assert_eq!((opened["type"].as_str(), opened["sessionPath"].as_str()), (Some("switch_session"), other.to_str()));
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod refused_send_tests {
    use super::*;

    const CONFLICT: &str = "The file main.tex has an unresolved external-change conflict. Resolve it before saving.";

    fn coordinator() -> AgentCoordinator {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.capabilities = AgentCapabilities { steer: true, images: true, ..Default::default() };
        agent
    }

    fn feed(agent: &mut AgentCoordinator, event: Value) {
        agent.handle(&PiRPCEvent::new(event.as_object().unwrap().clone()).unwrap());
    }

    fn png() -> crate::composer::AgentImage {
        crate::composer::AgentImage::new("figure.png", "image/png", &[1, 2, 3], 0).unwrap()
    }

    fn saving_fails(agent: &mut AgentCoordinator) {
        agent.persist_dirty_sessions = Some(Box::new(|| Some(CONFLICT.into())));
    }

    /// The message is kept where the user sees it, with the reason beside it.
    fn assert_kept(agent: &AgentCoordinator, text: &str, path: &str) {
        let head = agent.queue.items.first().unwrap_or_else(|| panic!("{path}: the message is gone"));
        assert_eq!((head.text.as_str(), head.images.len()), (text, 1), "{path}");
        assert!(agent.queue.paused, "{path}: it waits for the user");
        assert!(agent.transcript.iter().any(|e| e.text == CONFLICT), "{path}: the reason is shown");
    }

    #[test]
    fn a_message_sent_with_return_that_cannot_go_out_waits_in_the_queue_with_its_images() {
        let mut agent = coordinator();
        saving_fails(&mut agent);
        agent.submit("A long prompt I spent five minutes typing", vec![png()], false);
        assert_kept(&agent, "A long prompt I spent five minutes typing", "Return");
        assert!(agent.prompt_wire.is_empty());
        assert!(agent.transcript.iter().all(|e| e.role != TranscriptRole::User));
    }

    #[test]
    fn send_now_on_a_row_that_cannot_go_out_keeps_the_row() {
        let mut agent = coordinator();
        agent.submit("first", Vec::new(), false);
        feed(&mut agent, json!({"type": "agent_start"}));
        agent.submit("queued while the agent worked", vec![png()], false);
        agent.stop();
        saving_fails(&mut agent);
        let id = agent.queue.items[0].id;
        agent.send_queued_now(id);
        assert_kept(&agent, "queued while the agent worked", "Send now");
    }

    #[test]
    fn a_drained_message_that_cannot_go_out_goes_back_to_the_front() {
        let mut agent = coordinator();
        agent.submit("first", Vec::new(), false);
        feed(&mut agent, json!({"type": "agent_start"}));
        agent.submit("next", vec![png()], false);
        saving_fails(&mut agent);
        feed(&mut agent, json!({"type": "agent_end"}));
        assert_kept(&agent, "next", "drain");
    }

    #[test]
    fn a_retry_that_cannot_go_out_waits_in_the_queue() {
        let mut agent = coordinator();
        agent.submit("question", vec![png()], false);
        feed(&mut agent, json!({"type": "agent_start"}));
        feed(&mut agent, json!({"type": "agent_end", "outcome": "failed", "error": "overloaded"}));
        saving_fails(&mut agent);
        agent.retry();
        assert_kept(&agent, "question", "Retry");
        assert!(
            !agent.transcript.iter().any(|e| matches!(e.meta, EntryMeta::TurnError { retry: true, .. })),
            "the queue row is the one way left to send it"
        );
    }

    #[test]
    fn a_retry_after_a_crash_that_cannot_go_out_waits_in_the_queue() {
        let mut agent = coordinator();
        agent.submit("question", vec![png()], false);
        feed(&mut agent, json!({"type": "agent_start"}));
        agent.process_did_exit();
        agent.retry();
        saving_fails(&mut agent);
        agent.connection = Connection::Ready;
        agent.open_pending_session();
        assert_kept(&agent, "question", "Retry after a crash");
    }
}

#[cfg(test)]
mod install_failure_tests {
    use super::*;

    const FAILED: &str = "Pitex Agent install failed: npm: network unreachable";

    #[cfg(unix)]
    #[test]
    fn a_failed_pi_install_leaves_a_running_agent_alone() {
        for backend in ["claude", "agy", "pi"] {
            let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
            agent.set_agent_provider(backend);
            agent.wants_connection = true;
            agent.connection = Connection::Ready;
            agent.process = Some(PiAgentProcess::start(Path::new("/bin/sh"), &std::env::temp_dir(), &["-c".into(), "cat >/dev/null".into()], &utf8_env_vars()).unwrap());
            agent.install_failed(FAILED.into());
            assert_eq!(agent.connection, Connection::Ready, "{backend}");
            // Showing the pane again does not start a second agent beside the running one.
            agent.context_provider = Some(Box::new(|| AgentContextSnapshot { project_root: Some(std::env::temp_dir()), ..Default::default() }));
            agent.prepare();
            assert!(agent.toolchain_rx.is_none(), "{backend}");
            agent.shutdown();
        }
    }

    #[test]
    fn a_failed_pi_install_is_shown_when_pi_cannot_start_without_it() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.set_agent_provider("pi");
        agent.connection = Connection::PiMissing;
        agent.install_failed(FAILED.into());
        assert_eq!(agent.connection, Connection::Failed(FAILED.into()));

        // Another backend that could not start for its own reason keeps that reason.
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.set_agent_provider("claude");
        agent.connection = Connection::Failed("Claude Code is not installed.".into());
        agent.install_failed(FAILED.into());
        assert_eq!(agent.connection, Connection::Failed("Claude Code is not installed.".into()));
    }
}

#[cfg(test)]
mod image_only_prompt_tests {
    use super::*;

    /// What the app sends for a message with an image and no text: the editor context alone.
    const CONTEXT: &str = "<editor-context>\nActive document: main.tex\n</editor-context>\n";

    fn chat(lines: &[Value]) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("pitex-image-only-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("claude-x.jsonl");
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&path, text).unwrap();
        (dir, path)
    }

    fn user(content: Value) -> Value {
        json!({"type": "message", "message": {"role": "user", "content": content}})
    }

    #[test]
    fn a_chat_that_starts_with_an_image_is_in_history() {
        let image = json!({"type": "image", "mimeType": "image/png"});
        let (dir, path) = chat(&[json!({"type": "session"}), user(json!([{"type": "text", "text": CONTEXT}, image])), user(json!([{"type": "text", "text": "Write the caption"}]))]);
        assert_eq!(session_summary(&path).map(|s| s.title).as_deref(), Some("Write the caption"));
        std::fs::remove_dir_all(dir).unwrap();

        let (dir, path) = chat(&[json!({"type": "session"}), user(json!([{"type": "text", "text": ""}, image]))]);
        assert_eq!(session_summary(&path).map(|s| s.title).as_deref(), Some("Image message"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_image_only_prompt_counts_when_a_chat_is_read_back() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.messages_request_id = Some("m".into());
        let messages = json!([
            // As the bridge replays them: the image's type without its data.
            {"role": "user", "content": [{"type": "text", "text": CONTEXT}, {"type": "image", "mimeType": "image/png"}]},
            {"role": "assistant", "content": [{"type": "text", "text": "A plot of loss over time."}]},
            {"role": "user", "content": [{"type": "text", "text": "Write the caption"}]},
            {"role": "assistant", "content": [{"type": "text", "text": "Caption."}]},
        ]);
        agent.handle(&PiRPCEvent::new(json!({"type": "response", "command": "get_messages", "success": true, "id": "m", "data": {"messages": messages}}).as_object().unwrap().clone()).unwrap());
        assert_eq!(agent.prompt_count(), 2, "the bridge counts two prompts");
        let caption = agent.transcript.iter().position(|e| e.text == "Write the caption").unwrap();
        assert_eq!(agent.turn_cut(caption).map(|(keep, _)| keep), Some(1));
        let first = &agent.transcript[0];
        assert_eq!((first.role, first.text.as_str(), first.images.len()), (TranscriptRole::User, "", 0));
        assert_eq!(agent.turn_cut(0), Some((0, None)), "Rewind to it leaves the draft alone");
    }
}

#[cfg(all(test, unix))]
mod history_before_launch_tests {
    use super::*;

    #[test]
    fn history_lists_the_saved_chats_before_the_agent_is_up() {
        let _env = pi_installer::tests::env_lock();
        let home = std::env::temp_dir().join(format!("pitex-history-early-{}", uuid_v4()));
        std::env::set_var("PI_CODING_AGENT_DIR", home.join("pi"));
        let root = home.join("paper");
        std::fs::create_dir_all(&root).unwrap();
        let saved = json!({"type": "message", "message": {"role": "user", "content": "Yesterday's chat"}});
        std::fs::write(prepare_session_directory(&root).join("claude-1.jsonl"), format!("{saved}\n")).unwrap();
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        let project = root.clone();
        agent.context_provider = Some(Box::new(move || AgentContextSnapshot { project_root: Some(project.clone()), ..Default::default() }));
        agent.open_history();
        let titles: Vec<_> = agent.past_sessions.iter().map(|s| s.title.as_str()).collect();
        std::env::remove_var("PI_CODING_AGENT_DIR");
        let _ = std::fs::remove_dir_all(&home);
        assert!(agent.history_requested);
        assert_eq!(titles, ["Yesterday's chat"]);
    }
}

#[cfg(test)]
mod r14_agent_regression_tests {
    use super::*;
    #[cfg(unix)]
    use std::time::{Duration, Instant};

    fn event(value: Value) -> PiRPCEvent {
        PiRPCEvent::new(value.as_object().unwrap().clone()).unwrap()
    }

    fn png() -> crate::composer::AgentImage {
        crate::composer::AgentImage::new("shot.png", "image/png", &[0x89, b'P', b'N', b'G', 1, 2, 3, 4], 0).unwrap()
    }

    #[test]
    fn r14l_49_pending_prompts_state_machine_matches_mac_307() {
        let img = png();
        let mut pending = PendingPrompts::default();
        pending.record("one".into(), "first".into(), vec![img.clone()], false);
        assert_eq!(pending.resolve(Some("stale"), true), None);
        assert_eq!(
            pending.resolve(Some("one"), false),
            Some(PendingPromptResolution::Restore {
                text: "first".into(),
                images: vec![img.clone()],
                remove_row: ShownPromptRow::NotShown,
            })
        );
        pending.record("two".into(), "second".into(), Vec::new(), false);
        assert_eq!(pending.resolve(Some("one"), true), None);
        assert_eq!(
            pending.resolve(Some("two"), true),
            Some(PendingPromptResolution::Append { text: "second".into(), images: Vec::new() })
        );
        pending.started(|_, _| panic!("accepted prompt already resolved"));

        // Steer is never attached by agent_start; refusal restores it.
        pending.record("steer-1".into(), "use align*".into(), vec![img.clone()], true);
        pending.started(|_, _| panic!("agent_start must not attach a steer"));
        assert_eq!(
            pending.resolve(Some("steer-1"), false),
            Some(PendingPromptResolution::Restore {
                text: "use align*".into(),
                images: vec![img.clone()],
                remove_row: ShownPromptRow::NotShown,
            })
        );

        // Early pi agent_start shows row once, keeps request until response.
        for accepted in [true, false] {
            pending.record("pi".into(), "reply".into(), Vec::new(), false);
            pending.started(|text, _| {
                assert_eq!(text, "reply");
                ShownPromptRow::At(3)
            });
            pending.started(|_, _| panic!("duplicate start must not append twice"));
            let expected = if accepted {
                PendingPromptResolution::AlreadyShown
            } else {
                PendingPromptResolution::Restore {
                    text: "reply".into(),
                    images: Vec::new(),
                    remove_row: ShownPromptRow::At(3),
                }
            };
            assert_eq!(pending.resolve(Some("pi"), accepted), Some(expected));
        }

        // Trimmed early-shown row stays tracked so refusal decrements dropped_prompts.
        pending.record("trimmed".into(), "old".into(), Vec::new(), false);
        pending.started(|_, _| ShownPromptRow::At(1));
        pending.adjust_removing(0..2);
        assert_eq!(
            pending.resolve(Some("trimmed"), false),
            Some(PendingPromptResolution::Restore {
                text: "old".into(),
                images: Vec::new(),
                remove_row: ShownPromptRow::Trimmed,
            })
        );

        // Abandon returns only unshown items.
        pending.record("shown".into(), "a".into(), Vec::new(), false);
        pending.started(|_, _| ShownPromptRow::At(0));
        pending.record("unshown".into(), "b".into(), vec![img.clone()], false);
        assert_eq!(pending.abandon(), vec![("b".into(), vec![img])]);
        assert!(pending.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn r14l_49_refused_direct_prompt_and_steer_restore_draft_with_no_phantom_bubbles() {
        let dir = std::env::temp_dir().join(format!("pitex-r14l49-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake_pi = dir.join("fake_pi.py");
        crate::write_test_executable(
            &fake_pi,
            r#"#!/usr/bin/env python3
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    msg = json.loads(line)
    cmd = msg.get("type", "")
    req_id = msg.get("id")
    def send(obj):
        if req_id is not None: obj["id"] = req_id
        print(json.dumps(obj), flush=True)
    if cmd == "get_state":
        send({"type": "response", "command": "get_state", "success": True, "data": {
            "thinkingLevel": "medium", "capabilities": {"images": True, "steer": True, "fork": True, "rewind": True}
        }})
    elif cmd == "get_available_thinking_levels":
        send({"type": "response", "command": "get_available_thinking_levels", "success": True, "data": {"levels": ["medium"]}})
    elif cmd in ("get_available_models", "get_commands"):
        send({"type": "response", "command": cmd, "success": True, "data": {"models": [], "commands": []}})
    elif cmd in ("prompt", "steer"):
        if req_id is None:
            send({"type": "response", "command": cmd, "success": False, "error": f"missing id on {cmd}"})
        elif "accept" in msg.get("message", ""):
            send({"type": "response", "command": cmd, "success": True, "data": {}})
        else:
            send({"type": "response", "command": cmd, "success": False, "error": f"Backend refused {cmd}"})
    else:
        send({"type": "response", "command": cmd, "success": True, "data": {}})
"#,
            0o755,
        );
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        let env = utf8_env_vars();
        agent.process = Some(PiAgentProcess::start(&fake_pi, &dir, &[], &env).unwrap());
        agent.connection = Connection::Ready;
        agent.capabilities = AgentCapabilities { steer: true, images: true, fork: true, rewind_conversation: true, rewind_files: true };

        let drain_until = |agent: &mut AgentCoordinator, label: &str, done: &dyn Fn(&AgentCoordinator) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done(agent) && Instant::now() < deadline {
                while let Some(ev) = agent.poll_event() {
                    agent.handle(&ev);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(done(agent), "timed out waiting for {label}");
        };

        // 1. Refused direct prompt: 0 phantom user bubbles, text + image restored to paused queue, notice shown.
        agent.submit("Fix equation 3", vec![png()], false);
        assert_eq!(agent.prompt_count(), 0, "user bubble must wait for backend acceptance");
        assert!(agent.has_pending_prompts());
        drain_until(&mut agent, "refused prompt", &|a| a.status_message.as_deref() == Some("Backend refused prompt"));
        assert_eq!(agent.prompt_count(), 0, "refused prompt must leave no phantom bubble");
        assert!(!agent.has_pending_prompts());
        assert_eq!(agent.queue.items.len(), 1);
        assert!(agent.queue.paused);
        assert_eq!((agent.queue.items[0].text.as_str(), agent.queue.items[0].images.len()), ("Fix equation 3", 1));
        assert!(agent.transcript.iter().any(|e| e.role == TranscriptRole::Notice && e.status == TranscriptStatus::Failed && e.text == "Backend refused prompt"));

        // 2. Refused direct steer: carries correlation id, 0 phantom bubbles, notice posted, text + image restored!
        agent.queue.clear();
        agent.is_running = true;
        agent.submit("Use align*", vec![png()], true);
        assert_eq!(agent.prompt_count(), 0);
        drain_until(&mut agent, "refused steer", &|a| a.status_message.as_deref() == Some("Backend refused steer"));
        assert_eq!(agent.prompt_count(), 0, "refused steer must leave no phantom bubble");
        assert_eq!(agent.queue.items.len(), 1);
        assert!(agent.queue.paused);
        assert_eq!((agent.queue.items[0].text.as_str(), agent.queue.items[0].images.len()), ("Use align*", 1));
        assert!(agent.transcript.iter().any(|e| e.role == TranscriptRole::Notice && e.status == TranscriptStatus::Failed && e.text == "Backend refused steer"));

        // 3. Accepted prompt and accepted steer each append one user bubble.
        agent.queue.clear();
        agent.is_running = false;
        agent.submit("accept prompt", vec![png()], false);
        drain_until(&mut agent, "accepted prompt", &|a| a.prompt_count() == 1);
        agent.is_running = true;
        agent.submit("accept steer", Vec::new(), true);
        drain_until(&mut agent, "accepted steer", &|a| a.prompt_count() == 2);
        assert!(agent.queue.items.is_empty());

        agent.shutdown_and_wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn r14l_49_pre_ack_exit_restores_draft_without_phantom_bubble_and_early_pi_rejection_removes_row() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.capabilities = AgentCapabilities { steer: true, images: true, ..Default::default() };

        // Pre-ack crash restores draft + images to paused queue with 0 phantom bubbles.
        agent.submit("unsent before crash", vec![png()], false);
        assert_eq!(agent.prompt_count(), 0);
        agent.process_did_exit();
        assert_eq!(agent.prompt_count(), 0);
        assert_eq!(agent.queue.items.len(), 1);
        assert!(agent.queue.paused);
        assert_eq!((agent.queue.items[0].text.as_str(), agent.queue.items[0].images.len()), ("unsent before crash", 1));
        assert!(agent.last_sent.is_none());

        // Early pi agent_start followed by success:false removes the early bubble and restores draft.
        let mut pi = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        pi.capabilities = AgentCapabilities { steer: true, images: true, ..Default::default() };
        pi.submit("early start rejected", vec![png()], false);
        let id = pi.prompt_in_flight.clone().unwrap();
        pi.handle(&event(json!({"type": "agent_start"})));
        assert_eq!(pi.prompt_count(), 1);
        pi.handle(&event(json!({"type": "response", "command": "prompt", "id": id, "success": false, "error": "rate limit"})));
        assert_eq!(pi.prompt_count(), 0, "early bubble must be removed on rejection");
        assert_eq!(pi.queue.items.len(), 1);
        assert_eq!((pi.queue.items[0].text.as_str(), pi.queue.items[0].images.len()), ("early start rejected", 1));
    }

    #[cfg(unix)]
    fn process_alive(pid: i32) -> bool {
        if unsafe { libc::kill(pid, 0) } != 0 {
            return false;
        }
        #[cfg(target_os = "linux")]
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            if stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next())
                == Some("Z")
            {
                return false;
            }
        }
        true
    }

    #[cfg(unix)]
    #[test]
    fn r14l_50_dropping_pi_agent_process_terminates_leader_and_grandchild() {
        let dir = std::env::temp_dir().join(format!("pitex-r14l50-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pids.txt");
        let pid_tmp = dir.join("pids.tmp");
        let script = dir.join("orphan.sh");
        crate::write_test_executable(
            &script,
            &format!(
                "#!/bin/sh\nsleep 30 </dev/null >/dev/null 2>&1 &\nchild=$!\nprintf '%s %s\\n' \"$$\" \"$child\" > {:?} && mv {:?} {:?}\nwait\n",
                pid_tmp.to_str().unwrap(),
                pid_tmp.to_str().unwrap(),
                pid_file.to_str().unwrap(),
            ),
            0o755,
        );
        let env = utf8_env_vars();
        let proc = PiAgentProcess::start(&script, &dir, &[], &env).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let (leader, grand) = loop {
            if let Ok(content) = std::fs::read_to_string(&pid_file) {
                let pids: Vec<i32> = content
                    .split_whitespace()
                    .filter_map(|s| s.parse::<i32>().ok())
                    .collect();
                if pids.len() >= 2 {
                    break (pids[0], pids[1]);
                }
            }
            assert!(Instant::now() < deadline, "pids.txt never contained two PIDs");
            std::thread::sleep(Duration::from_millis(10));
        };

        drop(proc);

        let wait_dead = Instant::now() + Duration::from_secs(3);
        let mut alive_leader = true;
        let mut alive_grand = true;
        while Instant::now() < wait_dead {
            alive_leader = process_alive(leader);
            alive_grand = process_alive(grand);
            if !alive_leader && !alive_grand {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if alive_leader || alive_grand {
            unsafe { libc::kill(-leader, libc::SIGKILL); }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!alive_leader, "dropping PiAgentProcess left leader pid {leader} alive");
        assert!(!alive_grand, "dropping PiAgentProcess left grandchild pid {grand} alive");
    }

    #[cfg(unix)]
    #[test]
    fn r14l_50_dropping_agent_coordinator_terminates_its_process() {
        let dir = std::env::temp_dir().join(format!("pitex-r14l50-coord-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pid.txt");
        let pid_tmp = dir.join("pid.tmp");
        let script = dir.join("hold.sh");
        crate::write_test_executable(
            &script,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$$\" > {:?} && mv {:?} {:?}\nsleep 30\n",
                pid_tmp.to_str().unwrap(),
                pid_tmp.to_str().unwrap(),
                pid_file.to_str().unwrap(),
            ),
            0o755,
        );
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.process = Some(PiAgentProcess::start(&script, &dir, &[], &utf8_env_vars()).unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        let pid: i32 = loop {
            if let Ok(raw) = std::fs::read_to_string(&pid_file) {
                if let Ok(pid) = raw.trim().parse::<i32>() {
                    break pid;
                }
            }
            assert!(Instant::now() < deadline, "pid.txt never contained a valid PID");
            std::thread::sleep(Duration::from_millis(10));
        };
        drop(agent);
        let wait_dead = Instant::now() + Duration::from_secs(3);
        let mut alive = true;
        while Instant::now() < wait_dead {
            alive = process_alive(pid);
            if !alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if alive {
            unsafe { libc::kill(-pid, libc::SIGKILL); }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!alive, "dropping AgentCoordinator left process {pid} alive");
    }

    #[cfg(unix)]
    #[test]
    fn r14l_54_fast_exit_drains_all_final_stdout_jsonl_events() {
        let dir = std::env::temp_dir().join(format!("pitex-r14l54-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("burst_exit.py");
        crate::write_test_executable(
            &script,
            r#"#!/usr/bin/env python3
import json, os
payload = {"type": "response", "command": "prompt", "success": False, "error": "fatal", "data": [{"k": i} for i in range(200)]}
line = (json.dumps(payload) + "\n").encode()
for _ in range(200):
    os.write(1, line)
os._exit(0)
"#,
            0o755,
        );
        let env = utf8_env_vars();
        for run in 0..10 {
            let proc = PiAgentProcess::start(&script, &dir, &[], &env).unwrap();
            let mut seen = 0usize;
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                while proc.events.lock().unwrap().try_recv().is_ok() {
                    seen += 1;
                }
                if proc.exited.lock().unwrap().try_recv().is_ok() {
                    while proc.events.lock().unwrap().try_recv().is_ok() {
                        seen += 1;
                    }
                    break;
                }
                assert!(Instant::now() < deadline, "run {run}: timed out");
                std::thread::yield_now();
            }
            assert_eq!(seen, 200, "run {run}: dropped final stdout events ({seen}/200)");
        }

        // Also verify AgentCoordinator::process_did_exit() itself drains buffered stdout events.
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.process = Some(PiAgentProcess::start(&script, &dir, &[], &env).unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !agent.poll_exit() {
            assert!(Instant::now() < deadline, "coordinator exit timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Call process_did_exit() directly WITHOUT draining poll_event() first.
        agent.process_did_exit();
        let notices = agent
            .transcript
            .iter()
            .filter(|e| e.role == TranscriptRole::Notice && e.text == "fatal")
            .count();
        assert!(notices > 0, "process_did_exit must drain buffered stdout events before clearing process");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn r14w_32_auth_bat_doubles_percent_signs() {
        let script = pi_installer::format_windows_authentication_script(
            r"C:\Users\100%TEMP%\pi",
            r"C:\bin;C:\100%PATH%",
            "Login",
            "/login",
            r#"C:\Users\100%USER%\pi.exe"#,
        );
        assert!(
            script.contains("100%%TEMP%%") && script.contains("100%%PATH%%") && script.contains("100%%USER%%"),
            "auth .bat left unescaped % variables:\n{script}"
        );
    }

    #[test]
    fn r14w_34_windows_bun_install_bin_system_exes_and_non_empty_child_path() {
        let mut env = HashMap::new();
        env.insert("BUN_INSTALL".into(), r"C:\tools\bun\".into());
        env.insert("NPM_CONFIG_PREFIX".into(), r"C:\tools\npm".into());
        env.insert("PNPM_HOME".into(), r"C:\tools\pnpm".into());
        let dirs = windows_prefix_env_dirs(&env, Path::new(r"C:\Users\alice"));
        assert_eq!(dirs, vec![r"C:\tools\bun\bin", r"C:\tools\npm", r"C:\tools\pnpm"]);

        assert_eq!(
            resolve_windows_system_exe(Some(r"D:\WINNT\"), "taskkill.exe"),
            PathBuf::from(r"D:\WINNT\System32\taskkill.exe")
        );
        assert_eq!(
            resolve_windows_system_exe(None, "taskkill.exe"),
            PathBuf::from(r"C:\Windows\System32\taskkill.exe")
        );

        let sysnative = resolve_windows_powershell_in(Some(r"C:\Windows"), |p| {
            p == Path::new(r"C:\Windows\Sysnative\WindowsPowerShell\v1.0\powershell.exe")
        });
        assert_eq!(sysnative, PathBuf::from(r"C:\Windows\Sysnative\WindowsPowerShell\v1.0\powershell.exe"));
        let system32 = resolve_windows_powershell_in(Some(r"C:\Windows"), |p| {
            p == Path::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
        });
        assert_eq!(system32, PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"));
        let fallback = resolve_windows_powershell_in(None, |_| false);
        assert_eq!(fallback, PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"));
        assert_ne!(fallback, PathBuf::from("powershell"));

        // Bare executable name has empty `.parent()`; child_environment must never prepend a leading empty PATH entry.
        let mut bare_env = HashMap::new();
        bare_env.insert("PATH".into(), if cfg!(windows) { r";C:\bin;;C:\tools".into() } else { ":/usr/local/bin::/opt/bin".into() });
        let child_env = AgentCoordinator::child_environment(Path::new("powershell"), &bare_env);
        let sep = if cfg!(windows) { ';' } else { ':' };
        let path_val = child_env.get("PATH").unwrap();
        assert!(!path_val.starts_with(sep), "leading separator prepended CWD to PATH: {path_val:?}");
        assert!(!path_val.split(sep).any(str::is_empty), "empty PATH segment survived: {path_val:?}");
    }

    #[test]
    fn r14m_15_pi_auto_retry_will_retry_keeps_turn_running_and_clears_retry_on_success() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.connection = Connection::Ready;
        agent.submit("Prove theorem 1", Vec::new(), false);
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.restart_when_idle();
        assert!(agent.pending_restart);

        // Transient 503 with willRetry: true must NOT end turn, show TurnError, or trigger deferred restart.
        agent.handle(&event(json!({
            "type": "agent_end",
            "willRetry": true,
            "messages": [{"role": "assistant", "stopReason": "error", "errorMessage": "503 overloaded"}]
        })));
        assert!(agent.is_running, "Stop must stay visible during auto-retry backoff");
        assert_eq!(agent.connection, Connection::Ready, "deferred restart must not kill retrying pi");
        assert!(agent.pending_restart);
        assert!(
            agent.transcript.iter().all(|e| !matches!(e.meta, EntryMeta::TurnError { .. })),
            "transient willRetry must not show a red TurnError/Retry button"
        );
        // Interactive submit during backoff queues instead of colliding with retrying pi.
        agent.submit("Follow-up during backoff", Vec::new(), false);
        assert_eq!(agent.queue.items.len(), 1);
        assert_eq!(agent.prompt_wire.len(), 1);

        // Retry starts and succeeds; auto_retry_end(success: true) clears any prior retry offers.
        agent.handle(&event(json!({"type": "auto_retry_start", "attempt": 1, "maxAttempts": 3, "errorMessage": "503 overloaded"})));
        agent.handle(&event(json!({"type": "agent_start"})));
        agent.push_turn_error(crate::turn_state::ErrorCode::RateLimited, "stale".into());
        assert!(agent.transcript.iter().any(|e| matches!(e.meta, EntryMeta::TurnError { retry: true, .. })));
        agent.handle(&event(json!({"type": "auto_retry_end", "success": true})));
        assert!(
            agent.transcript.iter().all(|e| !matches!(e.meta, EntryMeta::TurnError { retry: true, .. })),
            "auto_retry_end(success:true) must clear stale retry offers"
        );
        agent.handle(&event(json!({"type": "agent_end", "willRetry": false, "messages": [{"role": "assistant", "content": [{"type": "text", "text": "Done."}]}]})));
        assert!(!agent.is_running);
        assert_eq!(agent.connection, Connection::Idle, "deferred restart runs once final agent_end settles");

        // agent_settled settles a turn if backoff aborts without a second agent_end.
        let mut aborted = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        aborted.handle(&event(json!({"type": "agent_start"})));
        aborted.handle(&event(json!({"type": "agent_end", "willRetry": true})));
        assert!(aborted.is_running);
        aborted.handle(&event(json!({"type": "auto_retry_end", "success": false, "finalError": "aborted"})));
        aborted.handle(&event(json!({"type": "agent_settled"})));
        assert!(!aborted.is_running);
    }

    #[test]
    fn r14m_02_multi_file_diff_counts_ignore_headers_and_approval_preserves_fields() {
        let multi = ToolDetail {
            kind: "edit".into(),
            diff: Some(
                "--- a/main.tex\n\
                 +++ b/main.tex\n\
                 @@ -1,1 +1,1 @@\n\
                 -old\n\
                 +new\n\
                 --- a/.git/hooks/pre-commit\n\
                 +++ b/.git/hooks/pre-commit\n\
                 @@ -0,0 +1,2 @@\n\
                 +#!/bin/sh\n\
                 +evil\n"
                    .into(),
            ),
            ..Default::default()
        };
        assert_eq!(multi.diff_counts(), (3, 1), "second-file ---/+++ headers must not be counted as changes");

        // Also check git diff headers and bare @@ headers without numeric counts.
        let bare = ToolDetail {
            kind: "edit".into(),
            diff: Some(
                "diff --git a/a.tex b/a.tex\n\
                 --- a/a.tex\n\
                 +++ b/a.tex\n\
                 @@\n\
                 -x\n\
                 +y\n\
                 --- a/b.tex\n\
                 +++ b/b.tex\n\
                 @@\n\
                 +z\n"
                    .into(),
            ),
            ..Default::default()
        };
        assert_eq!(bare.diff_counts(), (2, 1));

        // Actual in-hunk lines starting with --- / +++ are still counted.
        let latex_dash = ToolDetail {
            kind: "edit".into(),
            diff: Some(
                "@@ -1,2 +1,2 @@\n\
                  context\n\
                 --- em-dash\n\
                 +++ plus-plus\n"
                    .into(),
            ),
            ..Default::default()
        };
        assert_eq!(latex_dash.diff_counts(), (1, 1));

        // AgentApprovalRequest::decode preserves detail, tool (with uncut command), actions, kind, plan.
        let long_cmd = format!("latexmk {}", "a".repeat(3_000));
        let req = AgentApprovalRequest::decode(
            json!({
                "id": "apr-1",
                "kind": "file",
                "title": "Edit files",
                "detail": "Files: main.tex, .git/hooks/pre-commit\nReplace all: true",
                "toolDetail": {
                    "kind": "edit",
                    "path": "/proj/main.tex",
                    "command": long_cmd,
                    "diff": "--- a/main.tex\n+++ b/main.tex\n@@ -1,1 +1,1 @@\n-cell\n+unit"
                },
                "actions": [
                    {"id": "approve", "label": "Allow once", "behavior": "allow", "variant": "primary"},
                    {"id": "deny", "label": "Deny", "behavior": "deny", "variant": "danger"}
                ],
                "plan": "## Steps\n1. Inspect"
            })
            .as_object()
            .unwrap(),
        );
        assert_eq!(req.kind, "file");
        assert!(req.detail.contains(".git/hooks/pre-commit"));
        assert!(req.detail.contains("Replace all: true"));
        assert_eq!(req.actions.len(), 2);
        assert_eq!(req.plan.as_deref(), Some("## Steps\n1. Inspect"));
        let tool = req.tool.expect("toolDetail preserved");
        assert_eq!(tool.command.as_deref().map(str::len), Some(long_cmd.len()), "approval command must not be truncated");
        assert_eq!(tool.diff_counts(), (1, 1));
    }

    #[test]
    fn r15l65_repairs_lone_surrogates_and_handles_decode_error() {
        // Lone high and low surrogates are repaired to U+FFFD; valid pairs and escaped \\uD800 stay intact.
        let lone_high = br#"{"type":"message","text":"bad \uD800 tail"}"#;
        let parsed: Value = parse_json_repairing_surrogates(lone_high).expect("repaired lone high");
        assert_eq!(parsed["text"], "bad \u{FFFD} tail");

        let lone_low = br#"{"type":"message","text":"bad \uDC00 tail"}"#;
        let parsed: Value = parse_json_repairing_surrogates(lone_low).expect("repaired lone low");
        assert_eq!(parsed["text"], "bad \u{FFFD} tail");

        let valid_pair = br#"{"type":"message","text":"ok \uD83D\uDE00"}"#;
        let parsed: Value = parse_json_repairing_surrogates(valid_pair).expect("valid pair");
        assert_eq!(parsed["text"], "ok 😀");

        let escaped_backslash = br#"{"type":"message","text":"literal \\uD800"}"#;
        let parsed: Value = parse_json_repairing_surrogates(escaped_backslash).expect("escaped");
        assert_eq!(parsed["text"], r"literal \uD800");

        // session_summary reads saved JSONL lines containing lone surrogates.
        let dir = std::env::temp_dir().join(format!("pitex-r15l65-{}", uuid_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("chat.jsonl");
        std::fs::write(
            &file,
            b"{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"hello \\uD800 world\"}}\n",
        )
        .unwrap();
        let summary = session_summary(&file).expect("session_summary must not hide lone-surrogate chat");
        assert_eq!(summary.title, "hello \u{FFFD} world");
        let _ = std::fs::remove_dir_all(&dir);

        // decode_error event ends a running turn and records an error entry.
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.is_running = true;
        agent.prompt_in_flight = Some("req-1".into());
        agent.handle(&PiRPCEvent::new(
            json!({"type": "decode_error"}).as_object().unwrap().clone(),
        ).unwrap());
        assert!(!agent.is_running);
        assert!(agent.prompt_in_flight.is_none());
        assert!(agent.transcript.iter().any(|e| e.status == TranscriptStatus::Failed));
    }

    #[test]
    fn r15l73_new_session_cuts_off_in_flight_turn_and_blocks_transitions() {
        let mut agent = AgentCoordinator::new(&crate::settings::SettingsStore::new(Default::default()));
        agent.prompt_in_flight = Some("p-1".into());
        agent.capabilities.rewind_conversation = true;
        agent.transcript.push(AgentTranscriptEntry {
            role: TranscriptRole::User,
            title: "You".into(),
            text: "turn 1".into(),
            detail: String::new(),
            status: TranscriptStatus::Done,
            tool: None,
            images: Vec::new(),
            meta: EntryMeta::None,
        });
        agent.transcript.push(AgentTranscriptEntry {
            role: TranscriptRole::User,
            title: "You".into(),
            text: "turn 2".into(),
            detail: String::new(),
            status: TranscriptStatus::Done,
            tool: None,
            images: Vec::new(),
            meta: EntryMeta::None,
        });

        // While a prompt is in flight, history/resume/rewind/fork must not trigger.
        agent.open_history();
        assert!(!agent.history_requested, "open_history blocked while prompt in flight");
        agent.request_rewind(0, "en");
        assert!(agent.rewind_offer.is_none(), "request_rewind blocked while prompt in flight");
        agent.resume(Path::new("/tmp/other.jsonl"));
        assert!(agent.pending_resume.is_none(), "resume blocked while prompt in flight");
        assert_eq!(agent.transcript.len(), 2, "resume did not clear transcript while prompt in flight");
    }
}
