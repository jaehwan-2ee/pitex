//! Exercise the real update modules using temporary bundles and fake installers.
//! No installed app, Homebrew tap, or system package is modified.
use pitex_native_tools::{python_json, repo_root, run_checked, TempDir};
use std::{error::Error, fs, process::Command, time::Duration};

const SWIFT_CHECK: &str = r####"
import AppKit

@main struct Check {
    @MainActor static func main() async throws {
        let root = URL(fileURLWithPath: CommandLine.arguments[1])
        let files = FileManager.default
        let checker = UpdateChecker()
        let app = root.appendingPathComponent("Pitex.app")
        func sign(_ path: URL) throws {
            let codesign = Process()
            codesign.executableURL = URL(fileURLWithPath: "/usr/bin/codesign")
            codesign.arguments = ["--force", "--deep", "--sign", "-", path.path]
            try codesign.run()
            codesign.waitUntilExit()
            precondition(codesign.terminationStatus == 0)
        }
        func bundle(_ path: URL, _ version: String, executable: Bool = true) throws {
            try files.createDirectory(at: path.appendingPathComponent("Contents/MacOS"), withIntermediateDirectories: true)
            let plist = ["CFBundleIdentifier": "app.pitex.desktop", "CFBundleShortVersionString": version,
                         "CFBundleExecutable": "Pitex"]
            try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
                .write(to: path.appendingPathComponent("Contents/Info.plist"))
            guard executable else { return }
            try files.copyItem(atPath: "/usr/bin/true", toPath: path.appendingPathComponent("Contents/MacOS/Pitex").path)
            try sign(path)
        }
        func installed() throws -> String {
            let data = try Data(contentsOf: app.appendingPathComponent("Contents/Info.plist"))
            let info = try PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any]
            return info?["CFBundleShortVersionString"] as? String ?? ""
        }
        func brew(_ body: String) throws -> String {
            let script = root.appendingPathComponent("brew")
            try ("#!/bin/sh\nset -eu\ncd -- \"$(dirname -- \"$0\")\"\nprintf '%s\\n' \"$*\" >> calls\n" + body)
                .write(to: script, atomically: true, encoding: .utf8)
            try files.setAttributes([.posixPermissions: 0o755], ofItemAtPath: script.path)
            try? files.removeItem(at: root.appendingPathComponent("calls"))
            return script.path
        }
        try bundle(app, "1.1.3")
        // Prime Foundation's cached bundle data before the on-disk update.
        _ = Bundle(url: app)?.infoDictionary
        let noop = try brew("exit 0\n")
        do {
            try await checker.brewUpgrade(noop, bundle: app, tag: "v1.1.4")
            preconditionFailure("A successful no-op must not request a restart")
        } catch { precondition(error.localizedDescription.contains("was not installed")) }
        let calls = try String(contentsOf: root.appendingPathComponent("calls"), encoding: .utf8)
        precondition(calls == "update\nupgrade --cask pitex\n")
        print("PASS stale Homebrew tap: exit 0 does not mean installed")

        for command in ["update", "upgrade"] {
            let failed = try brew("if [ \"$1\" = \"\(command)\" ]; then echo 'test failure' >&2; exit 9; fi\n")
            do {
                try await checker.brewUpgrade(failed, bundle: app, tag: "v1.1.4")
                preconditionFailure("Failed brew command must not succeed")
            } catch { precondition(error.localizedDescription.contains("test failure")) }
            if command == "update" {
                let calls = try String(contentsOf: root.appendingPathComponent("calls"), encoding: .utf8)
                precondition(calls == "update\n")
            }
        }
        print("PASS brew refresh/upgrade errors are surfaced")

        let broken = try brew("if [ \"$1\" = upgrade ]; then /usr/bin/plutil -replace CFBundleShortVersionString -string 1.1.4 Pitex.app/Contents/Info.plist; fi\n")
        do {
            try await checker.brewUpgrade(broken, bundle: app, tag: "v1.1.4")
            preconditionFailure("An upgrade that breaks the signature must not request a restart")
        } catch { precondition(error is UpdateBundle.Failure, "\(error)") }
        try files.removeItem(at: app)
        try bundle(app, "1.1.3")
        print("PASS Homebrew upgrade whose files no longer match their signature is refused")

        let success = try brew("if [ \"$1\" = upgrade ]; then /usr/bin/plutil -replace CFBundleShortVersionString -string 1.1.4 Pitex.app/Contents/Info.plist && /usr/bin/codesign --force --deep --sign - Pitex.app; fi\n")
        try await checker.brewUpgrade(success, bundle: app, tag: "v1.1.4")
        try await checker.verifyInstalledBundle(app, tag: "v1.1.4")
        print("PASS installed version is read from disk after upgrade")

        // A sealed marker: an unsealed file in the bundle root would fail `codesign --verify --strict` by itself.
        let obsolete = app.appendingPathComponent("Contents/Resources/obsolete")
        try files.createDirectory(at: obsolete.deletingLastPathComponent(), withIntermediateDirectories: true)
        try "old-only".write(to: obsolete, atomically: true, encoding: .utf8)
        try sign(app)
        let plistOnly = root.appendingPathComponent("PlistOnly.app")
        try bundle(plistOnly, "1.1.5", executable: false)
        let tampered = root.appendingPathComponent("Tampered.app")
        try bundle(tampered, "1.1.5")
        try Data([0xCF, 0xFA, 0xED, 0xFE, 0]).write(to: tampered.appendingPathComponent("Contents/MacOS/Pitex"))
        let unsigned = root.appendingPathComponent("Unsigned.app")
        try bundle(unsigned, "1.1.5")
        try "added".write(to: unsigned.appendingPathComponent("Contents/added"), atomically: true, encoding: .utf8)
        for invalid in [plistOnly, tampered, unsigned] {
            do {
                try await checker.replaceBundle(at: app, with: invalid, tag: "v1.1.5")
                preconditionFailure("\(invalid.lastPathComponent) must not replace the installed app")
            } catch { precondition(error is UpdateBundle.Failure, "\(invalid.lastPathComponent): \(error)") }
            let version = try installed()
            precondition(version == "1.1.4")
            precondition(files.fileExists(atPath: obsolete.path))
            try await checker.verifyInstalledBundle(app, tag: "v1.1.4")
        }
        let leftovers = try files.contentsOfDirectory(atPath: root.path).filter { $0.contains("-update-") }
        precondition(leftovers.isEmpty, "\(leftovers)")
        print("PASS incomplete, tampered or unsealed releases leave the installed app intact")

        let replacement = root.appendingPathComponent("New.app")
        try bundle(replacement, "1.1.5")
        try await checker.replaceBundle(at: app, with: replacement, tag: "v1.1.5")
        try await checker.verifyInstalledBundle(app, tag: "v1.1.5")
        precondition(!files.fileExists(atPath: obsolete.path))
        do {
            try await checker.replaceBundle(at: app, with: root.appendingPathComponent("Missing.app"), tag: "v1.1.6")
            preconditionFailure("Missing source must fail")
        } catch { try await checker.verifyInstalledBundle(app, tag: "v1.1.5") }
        print("PASS bundle replacement and preservation after copy failure")
    }
}
"####;

/// Runs on every platform with a Swift compiler: the Foundation-only
/// verifier from the end of UpdateSupport.swift against fabricated bundles.
const VERIFIER_CHECK: &str = r####"
import Foundation

@main struct Check {
    static func main() throws {
        let root = URL(fileURLWithPath: CommandLine.arguments[1])
        let files = FileManager.default
        let machO: [UInt8] = [0xCF, 0xFA, 0xED, 0xFE, 0x0C, 0, 0, 1]
        var serial = 0
        func bundle(
            identifier: String = "app.pitex.desktop", version: String = "1.2.9",
            executable: String? = "Pitex", contents: [UInt8]? = nil, mode: Int = 0o755
        ) throws -> URL {
            serial += 1
            let app = root.appendingPathComponent("\(serial) Pitex é.app")
            try files.createDirectory(at: app.appendingPathComponent("Contents/MacOS"), withIntermediateDirectories: true)
            var plist = ["CFBundleIdentifier": identifier, "CFBundleShortVersionString": version]
            plist["CFBundleExecutable"] = executable
            try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
                .write(to: app.appendingPathComponent("Contents/Info.plist"))
            if let executable, let contents {
                let file = app.appendingPathComponent("Contents/MacOS").appendingPathComponent(executable)
                try Data(contents).write(to: file)
                try files.setAttributes([.posixPermissions: mode], ofItemAtPath: file.path)
            }
            return app
        }
        func expect(_ label: String, _ app: URL, tag: String = "v1.2.9", incomplete: Bool) {
            do {
                try UpdateBundle.verify(app, identifier: "app.pitex.desktop", tag: tag)
                preconditionFailure("\(label) was accepted")
            } catch UpdateBundle.Failure.incomplete {
                precondition(incomplete, "\(label) was refused as incomplete")
            } catch UpdateBundle.Failure.notInstalled {
                precondition(!incomplete, "\(label) was refused as not installed")
            } catch {
                preconditionFailure("\(label): \(error)")
            }
            print("PASS \(label) is refused")
        }

        try UpdateBundle.verify(try bundle(contents: machO), identifier: "app.pitex.desktop", tag: "v1.2.9")
        try UpdateBundle.verify(try bundle(contents: machO), identifier: "app.pitex.desktop", tag: "v1.2.8")
        try UpdateBundle.verify(
            try bundle(executable: "Pítex 한글", contents: [0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 2]),
            identifier: "app.pitex.desktop", tag: "v1.2.9")
        print("PASS a complete thin or universal bundle is accepted")

        expect("plist-only bundle", try bundle(), incomplete: true)
        expect("bundle naming no executable", try bundle(executable: nil), incomplete: true)
        expect("empty executable name", try bundle(executable: "", contents: nil), incomplete: true)
        expect("executable name leaving MacOS", try bundle(executable: "../Info.plist"), incomplete: true)
        expect("executable name '..'", try bundle(executable: ".."), incomplete: true)
        expect("empty executable", try bundle(contents: []), incomplete: true)
        expect("shell script executable", try bundle(contents: Array("#!/bin/sh\n".utf8)), incomplete: true)
        expect("truncated Mach-O header", try bundle(contents: [0xCF, 0xFA]), incomplete: true)
        expect("executable without the executable bit", try bundle(contents: machO, mode: 0o644), incomplete: true)

        let folder = try bundle()
        try files.createDirectory(
            at: folder.appendingPathComponent("Contents/MacOS/Pitex"), withIntermediateDirectories: true)
        expect("folder named as the executable", folder, incomplete: true)

        let outside = root.appendingPathComponent("outside")
        try files.createDirectory(at: outside, withIntermediateDirectories: true)
        try Data(machO).write(to: outside.appendingPathComponent("Pitex"))
        try files.setAttributes([.posixPermissions: 0o755], ofItemAtPath: outside.appendingPathComponent("Pitex").path)
        let linkedExecutable = try bundle()
        try files.createSymbolicLink(
            at: linkedExecutable.appendingPathComponent("Contents/MacOS/Pitex"),
            withDestinationURL: outside.appendingPathComponent("Pitex"))
        expect("executable linked outside the bundle", linkedExecutable, incomplete: true)
        let linkedFolder = try bundle()
        try files.removeItem(at: linkedFolder.appendingPathComponent("Contents/MacOS"))
        try files.createSymbolicLink(at: linkedFolder.appendingPathComponent("Contents/MacOS"), withDestinationURL: outside)
        expect("MacOS folder linked outside the bundle", linkedFolder, incomplete: true)

        expect("another app's bundle", try bundle(identifier: "app.pitex.desktop.nightly", contents: machO), incomplete: false)
        expect("older version", try bundle(version: "1.2.8", contents: machO), incomplete: false)
        precondition(UpdateBundle.isNewer(tag: "v1.10.0", than: "1.9.9") && !UpdateBundle.isNewer(tag: "v1.2", than: "1.2.0"))
        print("PASS version compare")
    }
}
"####;

fn main() {
    pitex_native_tools::exit_on_error(check());
}

fn check() -> Result<(), Box<dyn Error>> {
    let repo = repo_root()?;
    let args: Vec<_> = std::env::args_os().collect();
    let directory = TempDir::new("pitex updates 한글 ' ")?;
    let root = directory.path();
    let swiftc = if cfg!(target_os = "macos") {
        Some(vec!["xcrun", "swiftc"])
    } else if Command::new("swiftc")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        Some(vec!["swiftc"])
    } else {
        None
    };
    if !args.iter().any(|arg| arg == "--rust-only") {
        match &swiftc {
            Some(swiftc) => {
                let update_src =
                    fs::read_to_string(repo.join("Mac/Sources/Features/UpdateSupport.swift"))?;
                let marker = "// MARK: - staged bundle verification";
                let verifier = &update_src[update_src
                    .find(marker)
                    .ok_or("UpdateSupport.swift has no staged bundle verification section")?..];
                let check = root.join("verifier");
                fs::create_dir(&check)?;
                fs::write(check.join("Check.swift"), VERIFIER_CHECK)?;
                fs::write(
                    check.join("UpdateBundle.swift"),
                    format!("import Foundation\n{verifier}"),
                )?;
                let fixtures = check.join("fixtures");
                fs::create_dir(&fixtures)?;
                run_checked(
                    Command::new(swiftc[0])
                        .args(&swiftc[1..])
                        .args([
                            "-parse-as-library",
                            "-swift-version",
                            "6",
                            "-module-cache-path",
                        ])
                        .arg(check.join("swift-cache"))
                        .arg(check.join("Check.swift"))
                        .arg(check.join("UpdateBundle.swift"))
                        .arg("-o")
                        .arg(check.join("check")),
                    None,
                )?;
                run_checked(
                    Command::new(check.join("check")).arg(&fixtures),
                    Some(Duration::from_secs(60)),
                )?;
            }
            None => println!("SKIP staged bundle verifier: no Swift compiler"),
        }
    }
    if cfg!(target_os = "macos") && !args.iter().any(|arg| arg == "--rust-only") {
        let source = root.join("Check.swift");
        fs::write(&source, SWIFT_CHECK)?;
        let update_support = root.join("UpdateSupport.swift");
        let update_src = fs::read_to_string(repo.join("Mac/Sources/Features/UpdateSupport.swift"))?
            .replace("import TexDomain\n", "");
        fs::write(&update_support, update_src)?;
        let executable = root.join("check");
        run_checked(
            Command::new("xcrun")
                .args([
                    "swiftc",
                    "-parse-as-library",
                    "-swift-version",
                    "6",
                    "-module-cache-path",
                ])
                .arg(root.join("swift-cache"))
                .arg(&source)
                .arg(&update_support)
                .arg(repo.join("Packages/TexCore/Sources/TexDomain/AppIdentity.swift"))
                .arg("-o")
                .arg(&executable),
            None,
        )?;
        run_checked(
            Command::new(&executable).arg(root),
            Some(Duration::from_secs(60)),
        )?;
    }
    if !args.iter().any(|arg| arg == "--swift-only") {
        // update.rs takes its cross-window install lock from the session core.
        fs::write(
            root.join("Cargo.toml"),
            format!(
                r#"[package]
name = "pitex-update-check"
version = "0.0.0"
edition = "2021"
[dependencies]
serde_json = "1"
dirs = "5"
document-session-core = {{ path = {} }}
"#,
                python_json(
                    &repo
                        .join("Linux/crates/document-session-core")
                        .to_string_lossy()
                        .into_owned()
                        .into()
                )
            ),
        )?;
        fs::create_dir(root.join("src"))?;
        let source = format!(
            "{}{}{}{}{}",
            r#"#![allow(dead_code)]
#[cfg(test)]
static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
mod compat {
    pub fn run_in_external_terminal(_: &str, _: Option<&std::path::Path>) -> bool { false }
}
mod model {
    pub fn uuid_v4() -> String {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        format!("{}-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}
#[path = "#,
            python_json(
                &repo
                    .join("Linux/crates/app-ports/src/identity.rs")
                    .to_string_lossy()
                    .into_owned()
                    .into()
            ),
            r#"]
mod identity;
#[path = "#,
            python_json(
                &repo
                    .join("Linux/crates/pitex-shell/src/update.rs")
                    .to_string_lossy()
                    .into_owned()
                    .into()
            ),
            r#"]
mod update;
"#
        );
        fs::write(root.join("src/lib.rs"), source)?;
        run_checked(
            Command::new("cargo")
                .args(["test", "--manifest-path"])
                .arg(root.join("Cargo.toml")),
            None,
        )?;
    }
    directory.close()?;
    Ok(())
}
