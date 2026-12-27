import AppKit
import Foundation
import TexDomain

/// Self-update — checks GitHub Releases, downloads the macOS DMG, replaces
/// the installed app, and relaunches. Mirrors the Rust `update` module used
/// by the Linux and Windows shells: same release feed, same version compare,
/// same auto-install preference key.
///
/// Install path selection:
/// - Homebrew-cask installs (this copy is `/Applications/Pitex.app` *and*
///   a Caskroom cellar for `pitex` exists) go through `brew upgrade
///   --cask` so brew keeps tracking the version it owns.
/// - Manual/DMG installs replace the running bundle in place, wherever it
///   lives. When that needs admin rights the mounted DMG is opened for a
///   drag install.
@MainActor
final class UpdateChecker: ObservableObject {
    static let shared = UpdateChecker()

    enum Phase {
        case idle, checking, upToDate, available, downloading, installing
        case installed, manual, failed
    }

    @Published private(set) var phase: Phase = .idle
    @Published private(set) var detail = ""
    @Published private(set) var availableTag: String?
    private var pendingAsset: ReleaseAsset?
    private var activeTask: Task<Void, Never>?
    private var activeMountPoint: URL?
    private var activeStagedBundle: URL?
    private let processTracker = ProcessTracker()

    struct ReleaseAsset {
        let name: String
        let url: URL
    }

    /// The signed bundle identifier — read from the running bundle; stable
    /// resolves to `app.pitex.desktop` and nightly to `app.pitex.desktop.nightly`.
    private static let bundleIdentifier = AppIdentity.current.bundleIdentifier
    static var updatesDirectory: URL {
        FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("\(bundleIdentifier)/updates", isDirectory: true)
    }
    /// The release already opened for a drag install, so later launches do not download it again.
    private static let manualTagKey = "pitex.update.manualTag"

    var currentVersion: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0.0.0"
    }

    // MARK: - check

    func check() async {
        guard phase != .checking && phase != .downloading && phase != .installing else { return }
        // Invalidate any previously cached offer before starting a new check so
        // a failed recheck never leaves a stale release installable.
        availableTag = nil
        pendingAsset = nil
        phase = .checking
        detail = ""
        do {
            let (tag, asset) = try await latestRelease()
            if UpdateBundle.isNewer(tag: tag, than: currentVersion) {
                availableTag = tag
                pendingAsset = asset
                phase = .available
                detail = String(format: String(localized: "settings.updates.available"), tag)
            } else {
                availableTag = nil
                pendingAsset = nil
                phase = .upToDate
                detail = String(localized: "settings.updates.up_to_date")
            }
        } catch where Task.isCancelled || UpdateBundle.isCancellation(error) {
            phase = .idle
            detail = ""
        } catch {
            availableTag = nil
            pendingAsset = nil
            phase = .failed
            detail = String(format: String(localized: "settings.updates.failed"), error.localizedDescription)
        }
    }

    // MARK: - install

    func downloadAndInstall() async {
        guard phase != .checking && phase != .downloading && phase != .installing,
              let asset = pendingAsset, let tag = availableTag else { return }
        let task = Task { @MainActor in
            do {
                try await self.install(tag: tag, asset: asset)
            } catch where Task.isCancelled || UpdateBundle.isCancellation(error) {
                self.phase = self.availableTag != nil ? .available : .idle
                self.detail = "Update cancelled."
            } catch {
                self.phase = .failed
                self.detail = String(format: String(localized: "settings.updates.failed"), error.localizedDescription)
            }
        }
        activeTask = task
        await task.value
        if activeTask == task { activeTask = nil }
    }

    /// Cancels an in-flight download or install and terminates its subprocesses.
    func cancel() {
        activeTask?.cancel()
        processTracker.terminateAll()
    }

    /// Synchronous, non-blocking cleanup for `applicationWillTerminate`: cancels
    /// any in-flight verification/install, deletes the hidden staged bundle, and
    /// spawns a detached force-detach for any mounted update DMG.
    func cleanupForQuit() {
        activeTask?.cancel()
        activeTask = nil
        processTracker.terminateAll()
        if let staged = activeStagedBundle {
            activeStagedBundle = nil
            try? FileManager.default.removeItem(at: staged)
        }
        if let mount = activeMountPoint {
            activeMountPoint = nil
            let detach = Process()
            detach.executableURL = URL(fileURLWithPath: "/usr/bin/hdiutil")
            detach.arguments = ["detach", "-force", "-quiet", mount.path]
            detach.standardInput = FileHandle.nullDevice
            try? detach.run()
        }
    }

    /// Sweeps abandoned hidden staged bundles and mounted update directories
    /// left behind if a previous run terminated mid-install.
    func sweepAbandonedStages(
        appDirectory: URL = Bundle.main.bundleURL.deletingLastPathComponent(),
        tempDirectory: URL = FileManager.default.temporaryDirectory,
        updatesDirectory: URL = UpdateChecker.updatesDirectory
    ) {
        let stagePrefix = ".\(AppIdentity.current.tempPrefix)-update-"
        let mountPrefix = "\(AppIdentity.current.tempPrefix)-update-"
        let initialStagePath = activeStagedBundle?.resolvingSymlinksInPath().path
        let initialMountPath = activeMountPoint?.resolvingSymlinksInPath().path
        let launchedAt = Date()
        Task.detached(priority: .utility) { [weak self] in
            let files = FileManager.default
            // Only sweep items from earlier runs; anything created or active after
            // this launch started belongs to the current install.
            if let entries = try? files.contentsOfDirectory(
                at: updatesDirectory, includingPropertiesForKeys: [.contentModificationDateKey]
            ) {
                for entry in entries where UpdateBundle.isAbandoned(entry, before: launchedAt) {
                    try? files.removeItem(at: entry)
                }
            }
            if let entries = try? files.contentsOfDirectory(
                at: appDirectory, includingPropertiesForKeys: [.contentModificationDateKey]
            ) {
                for entry in entries where entry.lastPathComponent.hasPrefix(stagePrefix)
                    && entry.pathExtension == "app"
                    && UpdateBundle.isAbandoned(entry, before: launchedAt) {
                    let activeStagePath: String? = await MainActor.run {
                        guard let self else { return initialStagePath }
                        return self.activeStagedBundle?.resolvingSymlinksInPath().path
                    }
                    let resolved = entry.resolvingSymlinksInPath().path
                    guard entry.path != activeStagePath && resolved != activeStagePath else { continue }
                    try? files.removeItem(at: entry)
                }
            }
            if let entries = try? files.contentsOfDirectory(
                at: tempDirectory, includingPropertiesForKeys: [.contentModificationDateKey]
            ) {
                for entry in entries where entry.lastPathComponent.hasPrefix(mountPrefix)
                    && UpdateBundle.isAbandoned(entry, before: launchedAt) {
                    let activeMountPath: String? = await MainActor.run {
                        guard let self else { return initialMountPath }
                        return self.activeMountPoint?.resolvingSymlinksInPath().path
                    }
                    let resolved = entry.resolvingSymlinksInPath().path
                    guard entry.path != activeMountPath && resolved != activeMountPath else { continue }
                    _ = try? await Self.run(
                        "/usr/bin/hdiutil",
                        ["detach", "-force", "-quiet", entry.path],
                        timeout: .seconds(10)
                    )
                    try? files.removeItem(at: entry)
                }
            }
        }
    }

    /// The launch-time auto pass used by `PitexAppDelegate` when
    /// `pitex.pref.update.autoInstall` is on — silent unless something needs
    /// the user (manual drag install, failure is left quiet vs nagging).
    func autoUpdate() async {
        guard phase != .checking && phase != .downloading && phase != .installing
            && phase != .installed else { return }
        // Claim the phase so a Settings check cannot run beside this install.
        phase = .checking
        let task = Task { @MainActor in
            do {
                let (tag, asset) = try await self.latestRelease()
                guard UpdateBundle.isNewer(tag: tag, than: self.currentVersion),
                      UserDefaults.standard.string(forKey: Self.manualTagKey) != tag else {
                    self.phase = .idle
                    return
                }
                self.availableTag = tag
                self.pendingAsset = asset
                try await self.install(tag: tag, asset: asset)
            } catch {
                // Auto-update failures stay silent; the manual check in Settings
                // surfaces the same error on demand.
                if self.phase == .checking || self.phase == .downloading || self.phase == .installing {
                    self.phase = .idle
                    self.detail = ""
                }
            }
        }
        activeTask = task
        await task.value
        if activeTask == task { activeTask = nil }
    }

    // MARK: - release lookup

    private func latestRelease() async throws -> (tag: String, asset: ReleaseAsset) {
        var request = URLRequest(url: AppIdentity.current.releaseAPI, timeoutInterval: 20)
        request.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
        request.setValue("pitex-update", forHTTPHeaderField: "User-Agent")
        let (data, response) = try await URLSession.shared.data(for: request)
        guard (response as? HTTPURLResponse)?.statusCode == 200 else {
            throw NSError(domain: "PitexUpdate", code: 1,
                          userInfo: [NSLocalizedDescriptionKey: "Release lookup failed"])
        }
        guard let json = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              let assets = json["assets"] as? [[String: Any]]
        else {
            throw NSError(domain: "PitexUpdate", code: 2,
                          userInfo: [NSLocalizedDescriptionKey: "Bad release response"])
        }
        let tag: String
        if AppIdentity.current.isNightly {
            tag = try await nightlyManifest(in: assets)
        } else {
            guard let t = json["tag_name"] as? String else {
                throw NSError(domain: "PitexUpdate", code: 2,
                              userInfo: [NSLocalizedDescriptionKey: "Bad release response"])
            }
            tag = t
        }
        for asset in assets {
            if let name = asset["name"] as? String, AppIdentity.current.matchesReleaseAsset(name, version: tag),
               !name.contains("/"), !name.contains(".."),
               let raw = asset["browser_download_url"] as? String,
               let url = URL(string: raw), url.scheme?.lowercased() == "https" {
                return (tag, ReleaseAsset(name: name, url: url))
            }
        }
        throw NSError(domain: "PitexUpdate", code: 3,
                      userInfo: [NSLocalizedDescriptionKey: "No macOS asset in the latest release"])
    }

    private func nightlyManifest(in assets: [[String: Any]]) async throws -> String {
        guard let manifestAsset = assets.first(where: {
            ($0["name"] as? String) == "nightly.json"
        }),
        let raw = manifestAsset["browser_download_url"] as? String,
        let url = URL(string: raw), url.scheme?.lowercased() == "https" else {
            throw NSError(domain: "PitexUpdate", code: 3,
                          userInfo: [NSLocalizedDescriptionKey: "No nightly manifest in the release"])
        }
        var request = URLRequest(url: url, timeoutInterval: 20)
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        request.setValue("pitex-update", forHTTPHeaderField: "User-Agent")
        let (data, response) = try await URLSession.shared.data(for: request, delegate: Self.httpsRedirectDelegate)
        guard (response as? HTTPURLResponse)?.statusCode == 200,
              response.url?.scheme?.lowercased() == "https",
              let json = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              let version = json["version"] as? String else {
            throw NSError(domain: "PitexUpdate", code: 2,
                          userInfo: [NSLocalizedDescriptionKey: "Bad nightly manifest"])
        }
        return version
    }

    private final class HTTPSOnlyRedirectDelegate: NSObject, URLSessionTaskDelegate, Sendable {
        func urlSession(
            _ session: URLSession,
            task: URLSessionTask,
            willPerformHTTPRedirection response: HTTPURLResponse,
            newRequest request: URLRequest,
            completionHandler: @escaping @Sendable (URLRequest?) -> Void
        ) {
            completionHandler(request.url?.scheme?.lowercased() == "https" ? request : nil)
        }
    }

    private static let httpsRedirectDelegate = HTTPSOnlyRedirectDelegate()

    // MARK: - download / install

    private func install(tag: String, asset: ReleaseAsset) async throws {
        if isBrewManaged {
            phase = .installing
            detail = String(localized: "settings.updates.installing")
            guard let brew = ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"]
                .first(where: { FileManager.default.isExecutableFile(atPath: $0) }) else {
                throw NSError(domain: "PitexUpdate", code: 7,
                              userInfo: [NSLocalizedDescriptionKey: "Homebrew could not be found."])
            }
            try await brewUpgrade(brew, bundle: Bundle.main.bundleURL, tag: tag)
        } else {
            phase = .downloading
            detail = String(localized: "settings.updates.downloading")
            let dmg = try await download(asset)
            try await installFromDMG(dmg, tag: tag)
            guard phase != .manual else { return }
        }
        pendingAsset = nil
        availableTag = nil
        phase = .installed
        detail = String(localized: "settings.updates.installed")
        try relaunch()
    }

    private func download(_ asset: ReleaseAsset) async throws -> URL {
        guard asset.url.scheme?.lowercased() == "https" else {
            throw NSError(domain: "PitexUpdate", code: 4,
                          userInfo: [NSLocalizedDescriptionKey: "Update download requires HTTPS"])
        }
        let (tmp, response) = try await URLSession.shared.download(from: asset.url, delegate: Self.httpsRedirectDelegate)
        guard (response as? HTTPURLResponse)?.statusCode == 200,
              response.url?.scheme?.lowercased() == "https" else {
            try? FileManager.default.removeItem(at: tmp)
            throw NSError(domain: "PitexUpdate", code: 4,
                          userInfo: [NSLocalizedDescriptionKey: "Download failed"])
        }
        let dir = Self.updatesDirectory
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let safeName = URL(fileURLWithPath: asset.name).lastPathComponent
        let dest = dir.appendingPathComponent("\(UUID().uuidString)-\(safeName)")
        try? FileManager.default.removeItem(at: dest)
        try FileManager.default.moveItem(at: tmp, to: dest)
        return dest
    }

    /// Homebrew owns the app only when this running copy is the cask's
    /// `/Applications/Pitex.app` *and* a Caskroom cellar exists — a stray
    /// DMG copy next to a brew install must not route through `brew`.
    private var isBrewManaged: Bool {
        guard Bundle.main.bundleURL.path == "/Applications/\(AppIdentity.current.appName).app" else { return false }
        let cask = AppIdentity.current.brewCaskName
        return ["/opt/homebrew/Caskroom/\(cask)", "/usr/local/Caskroom/\(cask)"]
            .contains { FileManager.default.fileExists(atPath: $0) }
    }

    func brewUpgrade(_ brew: String, bundle: URL, tag: String) async throws {
        // Automatic refresh is throttled (or disabled). A stale tap makes
        // `brew upgrade` exit successfully without changing the app.
        let log = FileManager.default.temporaryDirectory.appendingPathComponent("\(AppIdentity.current.tempPrefix)-brew-\(UUID().uuidString).log")
        FileManager.default.createFile(atPath: log.path, contents: nil)
        let output = try FileHandle(forWritingTo: log)
        defer {
            try? output.close()
            try? FileManager.default.removeItem(at: log)
        }
        for arguments in [["update"], ["upgrade", "--cask", AppIdentity.current.brewCaskName]] {
            let status = try await Self.run(
                brew, arguments, output: output, timeout: .seconds(300), tracker: processTracker
            )
            guard status == 0 else {
                let message = (try? String(contentsOf: log, encoding: .utf8)) ?? ""
                throw NSError(domain: "PitexUpdate", code: Int(status), userInfo: [
                    NSLocalizedDescriptionKey: "brew \(arguments.joined(separator: " ")) failed.\n\(message.suffix(4000))"
                ])
            }
        }
        // Read the plist from disk: Bundle caches the running version.
        try await verifyInstalledBundle(bundle, tag: tag)
    }

    /// Throws unless `bundle` is `tag` or newer, has its executable, and
    /// its code signature seals every file, so a relaunch can run it.
    func verifyInstalledBundle(_ bundle: URL, tag: String) async throws {
        try UpdateBundle.verify(bundle, identifier: Self.bundleIdentifier, tag: tag)
        let status: Int32
        do {
            status = try await Self.run(
                "/usr/bin/codesign",
                ["--verify", "--deep", "--strict", bundle.path],
                timeout: .seconds(60),
                tracker: processTracker
            )
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            let reason = error.localizedDescription.trimmingCharacters(in: CharacterSet(charactersIn: "."))
            throw UpdateBundle.Failure.incomplete("its code signature could not be verified (\(reason))")
        }
        guard status == 0 else {
            throw UpdateBundle.Failure.incomplete("its code signature is missing or does not match its files")
        }
    }

    /// Mount the DMG, replace the running bundle wherever it lives, detach.
    /// Non-admin installs fall back to opening the DMG for a manual drag.
    private func installFromDMG(_ dmg: URL, tag: String) async throws {
        phase = .installing
        detail = String(localized: "settings.updates.installing")
        let mount = URL(fileURLWithPath: NSTemporaryDirectory(), isDirectory: true)
            .appendingPathComponent("\(AppIdentity.current.tempPrefix)-update-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: mount, withIntermediateDirectories: true)
        activeMountPoint = mount
        var keepDMGForManual = false

        func detachMount() async {
            let removeDMG = !keepDMGForManual
            await Task.detached(priority: .utility) {
                let status = (try? await Self.run(
                    "/usr/bin/hdiutil", ["detach", "-quiet", mount.path], timeout: .seconds(15)
                )) ?? -1
                if status != 0 {
                    _ = try? await Self.run(
                        "/usr/bin/hdiutil", ["detach", "-force", "-quiet", mount.path], timeout: .seconds(10)
                    )
                }
                try? FileManager.default.removeItem(at: mount)
                if removeDMG {
                    try? FileManager.default.removeItem(at: dmg)
                }
            }.value
            if activeMountPoint == mount { activeMountPoint = nil }
        }

        do {
            let attach = try await Self.run(
                "/usr/bin/hdiutil",
                ["attach", "-nobrowse", "-readonly", "-mountpoint", mount.path, dmg.path],
                timeout: .seconds(60),
                tracker: processTracker
            )
            guard attach == 0 else {
                throw NSError(domain: "PitexUpdate", code: 6,
                              userInfo: [NSLocalizedDescriptionKey: "Could not mount the downloaded image"])
            }
            let source = mount.appendingPathComponent("\(AppIdentity.current.appName).app", isDirectory: true)
            guard FileManager.default.fileExists(atPath: source.path) else {
                throw NSError(domain: "PitexUpdate", code: 5,
                              userInfo: [NSLocalizedDescriptionKey: "The downloaded image has no \(AppIdentity.current.appName).app"])
            }
            do {
                try await replaceBundle(at: Bundle.main.bundleURL, with: source, tag: tag)
            } catch where UpdateBundle.isWritePermissionError(error) {
                try Task.checkCancellation()
                // /Applications needs admin (or volume is read-only) — hand the verified image to the user.
                keepDMGForManual = true
                UserDefaults.standard.set(tag, forKey: Self.manualTagKey)
                NSWorkspace.shared.open(dmg)
                phase = .manual
                detail = String(localized: "settings.updates.manual")
            }
            await detachMount()
        } catch {
            await detachMount()
            throw error
        }
    }

    /// Replaces the app at `destination` with `source` only after `source`
    /// and a staged copy beside `destination` both pass `verifyInstalledBundle`:
    /// an unverified release never writes to `destination`'s directory, and a
    /// failed copy or incomplete release leaves the installed version untouched.
    func replaceBundle(at destination: URL, with source: URL, tag: String) async throws {
        // Verify the mounted/source bundle before touching the destination directory
        // so an unverified or tampered DMG never triggers a write-permission fallback.
        try await verifyInstalledBundle(source, tag: tag)
        if let installedVersion = UpdateBundle.installedVersion(at: destination),
           !UpdateBundle.isNewer(tag: tag, than: installedVersion) {
            throw UpdateBundle.Failure.alreadyInstalled(installed: installedVersion, attempted: tag)
        }
        try Task.checkCancellation()

        let staged = destination.deletingLastPathComponent()
            .appendingPathComponent(".\(AppIdentity.current.tempPrefix)-update-\(UUID().uuidString).app")
        activeStagedBundle = staged
        // The copy out of the compressed image and the cleanup are slow: keep them off the main actor.
        func removeStaged() async {
            if activeStagedBundle == staged { activeStagedBundle = nil }
            await Task.detached(priority: .utility) { try? FileManager.default.removeItem(at: staged) }.value
        }
        do {
            try await Task.detached(priority: .userInitiated) {
                try FileManager.default.copyItem(at: source, to: staged)
                // Touch mtime so DMG mtime preservation does not trip isAbandoned(before: launchedAt).
                try? FileManager.default.setAttributes([.modificationDate: Date()], ofItemAtPath: staged.path)
            }.value
            try Task.checkCancellation()
            try await verifyInstalledBundle(staged, tag: tag)
            // Recheck the on-disk destination version immediately before replacing
            // so a slower installer can never downgrade a newer version installed meanwhile.
            if let installedVersion = UpdateBundle.installedVersion(at: destination),
               !UpdateBundle.isNewer(tag: tag, than: installedVersion) {
                throw UpdateBundle.Failure.alreadyInstalled(installed: installedVersion, attempted: tag)
            }
            _ = try FileManager.default.replaceItemAt(destination, withItemAt: staged, options: .usingNewMetadataOnly)
        } catch {
            await removeStaged()
            throw error
        }
        await removeStaged()
    }

    /// Exit so the new build runs. The relaunch is only asked for here:
    /// it starts once the quit really goes through (`UpdateRelaunch`).
    private func relaunch() throws {
        UpdateRelaunch.requested = true
        NSApp.quitFromRunLoop()
    }

    // MARK: - process helpers

    private final class ProcessTracker: @unchecked Sendable {
        private let lock = NSLock()
        private var running: [ObjectIdentifier: Process] = [:]

        func add(_ process: Process) {
            lock.lock()
            running[ObjectIdentifier(process)] = process
            lock.unlock()
        }

        func remove(_ process: Process) {
            lock.lock()
            running.removeValue(forKey: ObjectIdentifier(process))
            lock.unlock()
        }

        func terminateAll() {
            lock.lock()
            let processes = Array(running.values)
            lock.unlock()
            for process in processes where process.isRunning {
                process.terminate()
            }
        }
    }

    private struct UncheckedProcessBox: @unchecked Sendable {
        let process: Process
    }

    private static func run(
        _ launchPath: String,
        _ arguments: [String],
        output: FileHandle? = nil,
        timeout: Duration = .seconds(120),
        tracker: ProcessTracker? = nil
    ) async throws -> Int32 {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: launchPath)
        process.arguments = arguments
        process.standardInput = FileHandle.nullDevice
        if let output {
            process.standardOutput = output
            process.standardError = output
        }
        let box = UncheckedProcessBox(process: process)

        final class ResumeGate: @unchecked Sendable {
            private let lock = NSLock()
            private var resumed = false
            private var cancelled = false

            func tryAcquire() -> Bool {
                lock.lock()
                defer { lock.unlock() }
                guard !resumed else { return false }
                resumed = true
                return true
            }

            func markCancelled() {
                lock.lock()
                cancelled = true
                lock.unlock()
            }

            var isCancelled: Bool {
                lock.lock()
                defer { lock.unlock() }
                return cancelled
            }
        }
        let gate = ResumeGate()

        @Sendable func killProcess() {
            let p = box.process
            guard p.isRunning else { return }
            p.terminate()
            let pid = p.processIdentifier
            if pid > 0 {
                DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 2) {
                    if box.process.isRunning {
                        _ = kill(pid, SIGKILL)
                    }
                }
            }
        }

        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                let timeoutTask = Task.detached(priority: .utility) {
                    do {
                        try await Task.sleep(for: timeout)
                    } catch {
                        return
                    }
                    guard gate.tryAcquire() else { return }
                    killProcess()
                    tracker?.remove(box.process)
                    let name = URL(fileURLWithPath: launchPath).lastPathComponent
                    continuation.resume(throwing: NSError(
                        domain: "PitexUpdate",
                        code: 8,
                        userInfo: [NSLocalizedDescriptionKey: "Update timed out while running \(name)."]
                    ))
                }

                process.terminationHandler = { p in
                    timeoutTask.cancel()
                    tracker?.remove(p)
                    guard gate.tryAcquire() else { return }
                    if gate.isCancelled {
                        continuation.resume(throwing: CancellationError())
                    } else {
                        continuation.resume(returning: p.terminationStatus)
                    }
                }
                do {
                    tracker?.add(process)
                    try process.run()
                    if Task.isCancelled || gate.isCancelled {
                        timeoutTask.cancel()
                        killProcess()
                        tracker?.remove(process)
                        if gate.tryAcquire() {
                            continuation.resume(throwing: CancellationError())
                        }
                    }
                } catch {
                    timeoutTask.cancel()
                    tracker?.remove(process)
                    if gate.tryAcquire() {
                        continuation.resume(throwing: error)
                    }
                }
            }
        } onCancel: {
            gate.markCancelled()
            killProcess()
        }
    }
}

extension NSApplication {
    /// Quit from code. The run loop does not drain the main queue inside a main-queue job, so
    /// terminate called from a Task would wait forever for applicationShouldTerminate's reply.
    func quitFromRunLoop() {
        RunLoop.main.perform { MainActor.assumeIsolated { NSApp.terminate(nil) } }
    }
}

/// The relaunch after an update, tied to the quit that installs it. A
/// cancelled quit (unsaved changes) drops it, so a later ordinary quit does
/// not reopen the app; a successful quit starts it however long the saves
/// before it took.
@MainActor
enum UpdateRelaunch {
    static var requested = false

    /// `applicationWillTerminate`: the quit is certain. A detached helper
    /// waits for this process to leave, then opens the freshly installed
    /// bundle — `open` on the bundle path reuses the same Dock icon, so no
    /// second instance appears.
    static func startIfRequested() {
        guard requested else { return }
        requested = false
        let bundle = Bundle.main.bundleURL.path
            .replacingOccurrences(of: "'", with: "'\\''")
        let script = """
            while kill -0 \(getpid()) 2>/dev/null; do sleep 0.2; done
            open '\(bundle)'
            """
        let helper = Process()
        helper.executableURL = URL(fileURLWithPath: "/bin/sh")
        helper.arguments = ["-c", script]
        try? helper.run()
    }
}

// MARK: - staged bundle verification
// Foundation only: Tools/Native/src/bin/check-updates.rs compiles this part
// on Linux as well.

/// The checks a downloaded or upgraded bundle passes before it replaces
/// the installed app or the app quits to relaunch it.
enum UpdateBundle {
    enum Failure: LocalizedError {
        case notInstalled(tag: String)
        case incomplete(String)
        case alreadyInstalled(installed: String, attempted: String)

        var errorDescription: String? {
            switch self {
            case .notInstalled(let tag):
                "\(tag) was not installed. The Homebrew cask or downloaded app may not be updated yet. Try again later."
            case .incomplete(let reason):
                "The downloaded app is incomplete: \(reason). Try again later."
            case let .alreadyInstalled(installed, attempted):
                "Installed version \(installed) is already up to date with \(attempted)."
            }
        }
    }

    /// Reads `CFBundleShortVersionString` directly from disk (bypassing Foundation's
    /// cached `Bundle.infoDictionary`).
    static func installedVersion(at bundle: URL) -> String? {
        guard let data = try? Data(contentsOf: bundle.appendingPathComponent("Contents/Info.plist")),
              let info = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any] else {
            return nil
        }
        return info["CFBundleShortVersionString"] as? String
    }

    /// `v1.0.3` vs `1.0.2` — numeric component compare, same rule as the
    /// Rust `version_newer`.
    static func isNewer(tag: String, than current: String) -> Bool {
        func parts(_ s: String) -> [Int] {
            s.trimmingCharacters(in: CharacterSet(charactersIn: "vV"))
                .split(separator: ".")
                .map { Int($0.prefix(while: { $0.isNumber })) ?? 0 }
        }
        let (new, old) = (parts(tag), parts(current))
        for i in 0..<max(new.count, old.count) {
            let n = i < new.count ? new[i] : 0
            let o = i < old.count ? old[i] : 0
            if n != o { return n > o }
        }
        return false
    }

    /// Returns true when `error` represents task or URLSession cancellation.
    static func isCancellation(_ error: Error) -> Bool {
        if error is CancellationError { return true }
        let nsError = error as NSError
        return nsError.domain == NSURLErrorDomain && nsError.code == NSURLErrorCancelled
    }

    /// Returns true only when `entry`'s on-disk modification date is readable and
    /// strictly earlier than `launchedAt`, so files created during this run are
    /// never swept as abandoned leftovers.
    static func isAbandoned(_ entry: URL, before launchedAt: Date) -> Bool {
        guard let modified = (try? entry.resourceValues(forKeys: [.contentModificationDateKey]))?
            .contentModificationDate else { return false }
        return modified < launchedAt
    }

    /// Returns true only when `error` indicates a destination write-permission
    /// or read-only volume failure (`EACCES`, `EPERM`, `EROFS`,
    /// `CocoaError.fileWriteNoPermission`, or `CocoaError.fileWriteVolumeReadOnly`).
    static func isWritePermissionError(_ error: Error) -> Bool {
        var current: Error? = error
        for _ in 0..<4 {
            guard let err = current else { return false }
            if err is Failure || err is CancellationError { return false }
            let nsError = err as NSError
            if nsError.domain == NSCocoaErrorDomain {
                switch nsError.code {
                case CocoaError.fileWriteNoPermission.rawValue,
                     CocoaError.fileWriteVolumeReadOnly.rawValue:
                    return true
                case CocoaError.fileWriteUnknown.rawValue:
                    current = nsError.userInfo[NSUnderlyingErrorKey] as? Error
                    continue
                default:
                    // Other Cocoa errors (such as fileReadNoPermission wrapping EACCES
                    // or fileWriteOutOfSpace) are not destination write-permission errors.
                    return false
                }
            }
            if nsError.domain == NSPOSIXErrorDomain {
                switch Int32(nsError.code) {
                case EACCES, EPERM, EROFS:
                    return true
                default:
                    return false
                }
            }
            current = nsError.userInfo[NSUnderlyingErrorKey] as? Error
        }
        return false
    }

    /// Throws unless `bundle` is `identifier` at `tag` or newer and its
    /// `CFBundleExecutable` is an executable Mach-O file inside it.
    static func verify(_ bundle: URL, identifier: String, tag: String) throws {
        // Strip trailing slashes so `lstat` inspects the bundle entry itself
        // rather than following a symlinked `.app` root.
        var bundlePath = bundle.path
        while bundlePath.count > 1 && bundlePath.hasSuffix("/") {
            bundlePath.removeLast()
        }
        func requireType(_ path: String, _ type: mode_t, missing: String, wrongType: String) throws {
            var entry = stat()
            guard lstat(path, &entry) == 0 else { throw Failure.incomplete(missing) }
            guard entry.st_mode & S_IFMT == type else { throw Failure.incomplete(wrongType) }
        }
        try requireType(
            bundlePath, S_IFDIR,
            missing: "the app bundle is missing",
            wrongType: "the app bundle is not a directory"
        )
        let contentsPath = bundlePath + "/Contents"
        try requireType(
            contentsPath, S_IFDIR,
            missing: "Contents is missing",
            wrongType: "Contents is not a directory inside the app"
        )
        let plistPath = contentsPath + "/Info.plist"
        try requireType(
            plistPath, S_IFREG,
            missing: "Contents/Info.plist is missing",
            wrongType: "Contents/Info.plist is not a file inside the app"
        )
        let info: [String: Any]
        do {
            let data = try Data(contentsOf: URL(fileURLWithPath: plistPath))
            guard let dict = try PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any] else {
                throw Failure.incomplete("Contents/Info.plist is not a valid property list")
            }
            info = dict
        } catch let failure as Failure {
            throw failure
        } catch {
            throw Failure.incomplete("Contents/Info.plist could not be read")
        }
        guard info["CFBundleIdentifier"] as? String == identifier,
              let version = info["CFBundleShortVersionString"] as? String,
              !isNewer(tag: tag, than: version) else {
            throw Failure.notInstalled(tag: tag)
        }
        guard let name = info["CFBundleExecutable"] as? String,
              !name.isEmpty, name != ".", name != "..", !name.contains("/"), !name.contains("\0") else {
            throw Failure.incomplete("it names no executable")
        }
        // No link on the way: the executable must ship inside the bundle.
        var path = contentsPath
        for (component, type) in [("MacOS", S_IFDIR), (name, S_IFREG)] {
            path += "/" + component
            try requireType(
                path, type,
                missing: "Contents/MacOS/\(name) is missing",
                wrongType: "Contents/MacOS/\(name) is not a file inside the app"
            )
        }
        guard access(path, X_OK) == 0,
              let handle = FileHandle(forReadingAtPath: path) else {
            throw Failure.incomplete("Contents/MacOS/\(name) cannot be run")
        }
        defer { try? handle.close() }
        let magic = try? handle.read(upToCount: 4)
        let machOMagic: Set<[UInt8]> = [
            [0xCF, 0xFA, 0xED, 0xFE], [0xCE, 0xFA, 0xED, 0xFE], [0xCA, 0xFE, 0xBA, 0xBE], [0xCA, 0xFE, 0xBA, 0xBF],
        ]
        guard let magic, machOMagic.contains(Array(magic)) else {
            throw Failure.incomplete("Contents/MacOS/\(name) is not a Mac program")
        }
    }
}
