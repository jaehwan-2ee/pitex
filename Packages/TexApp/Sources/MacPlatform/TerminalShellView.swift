import AppPorts
import Foundation

#if os(macOS)
import AppKit
import SwiftTerm
import SwiftUI

/// Shared handle the workspace uses to own the live embedded terminal across
/// console tab switches and push status output or commands into it.
@MainActor
public final class TerminalSession: ObservableObject {
    private var terminalView: LocalProcessTerminalView?
    private weak var hostContainer: NSView?
    private lazy var processDelegate = ProcessDelegate(session: self)

    private var pendingCommands: [String] = []
    private static let maxPendingCommands = 4
    private var pendingDirectory: URL?
    private var projectDirectory: URL?
    /// The project root the running shell was started for.
    private var shellProject: URL?
    private var currentDirectory: URL?
    private var respawnPolicy = TerminalRespawnPolicy()

    private var font = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
    private var foregroundColor = NSColor.textColor
    private var backgroundColor = NSColor.textBackgroundColor

    public init() {
        TerminalPathResolver.warmLocalHostNames()
    }

    /// True while the owned terminal view has a live running shell process.
    public internal(set) var isRunning = false

    private var shell: String {
        ProcessInfo.processInfo.environment["SHELL"] ?? "/bin/zsh"
    }

    /// Displays raw text (ANSI sequences allowed) in the terminal buffer —
    /// used for app-generated notices such as build/clean status lines.
    public func feed(_ text: String) {
        terminalView?.terminal.feed(text: text)
    }

    /// Sends a command line to the shell. If the terminal has never been
    /// mounted yet, keeps a bounded queue for initial mount. If the shell
    /// exited and stopped auto-respawning, restarts it on demand instead of
    /// silently accumulating commands.
    public func send(_ command: String) {
        if let terminalView, isRunning {
            terminalView.send(txt: command + "\r")
            return
        }
        if let terminalView {
            respawnPolicy.resetForExplicitAction()
            startShell(in: terminalView, directory: currentDirectory ?? projectDirectory)
            if isRunning {
                terminalView.send(txt: command + "\r")
            } else {
                terminalView.terminal.feed(
                    text: "\r\n\u{001B}[90m(shell is not running; command not sent)\u{001B}[0m\r\n"
                )
            }
            return
        }
        if pendingCommands.count >= Self.maxPendingCommands {
            pendingCommands.removeFirst(pendingCommands.count - Self.maxPendingCommands + 1)
        }
        pendingCommands.append(command)
    }

    /// Opens a fresh shell rooted at `directory` without injecting `cd`
    /// keystrokes into whatever program or partial prompt owns the terminal.
    public func openDirectory(_ directory: URL) {
        if hostContainer != nil || terminalView != nil {
            respawnPolicy.resetForExplicitAction()
            replaceTerminalView(startingIn: directory)
        } else {
            pendingDirectory = directory
        }
    }

    fileprivate func mount(
        in container: NSView,
        directory: URL?,
        font: NSFont,
        foregroundColor: NSColor,
        backgroundColor: NSColor
    ) {
        self.hostContainer = container
        self.font = font
        self.foregroundColor = foregroundColor
        self.backgroundColor = backgroundColor
        adoptProjectDirectory(directory)

        let view: LocalProcessTerminalView
        if let existing = terminalView {
            view = existing
            applyAppearance(to: view)
        } else {
            view = makeTerminalView(frame: container.bounds)
            terminalView = view
            let initial = pendingDirectory ?? directory
            pendingDirectory = nil
            startShell(in: view, directory: initial)
        }
        attach(view, to: container)
    }

    fileprivate func updateAppearance(
        font: NSFont,
        foregroundColor: NSColor,
        backgroundColor: NSColor
    ) {
        self.font = font
        self.foregroundColor = foregroundColor
        self.backgroundColor = backgroundColor
        if let terminalView {
            applyAppearance(to: terminalView)
        }
    }

    /// Records the active project directory for initial launch and future
    /// respawns without injecting `cd` keystrokes into a running shell.
    fileprivate func syncProjectDirectory(_ directory: URL?) {
        adoptProjectDirectory(directory)
        if terminalView == nil, let hostContainer, directory != nil {
            mount(in: hostContainer, directory: directory, font: font,
                  foregroundColor: foregroundColor, backgroundColor: backgroundColor)
        }
    }

    /// The workspace model reports project open and close here, so a command
    /// sent before the Terminal tab mounts never reaches the previous
    /// project's shell. Closing also drops the commands queued for it.
    public func setProject(_ directory: URL?) {
        if directory == nil {
            pendingCommands.removeAll()
            pendingDirectory = nil
        }
        adoptProjectDirectory(directory)
    }

    /// A shell belongs to its project: closing the project ends it, and
    /// another project root starts a fresh one there, so a command sent next
    /// never runs in the old project or its SSH session.
    private func adoptProjectDirectory(_ directory: URL?) {
        guard directory != projectDirectory else { return }
        projectDirectory = directory
        guard let old = terminalView, let shellProject, directory != shellProject else { return }
        if let directory {
            respawnPolicy.resetForExplicitAction()
            replaceTerminalView(startingIn: directory)
        } else {
            Self.end(old)
            terminalView = nil
            isRunning = false
            self.shellProject = nil
        }
    }

    /// Ends a dropped view's shell and reaps it off the main thread. Closing
    /// the pty hangs the shell up; one still alive after 2 s gets SIGKILL.
    private static func end(_ view: LocalProcessTerminalView) {
        view.processDelegate = nil
        view.removeFromSuperview()
        let pid = view.process.shellPid
        view.terminate()
        guard pid > 0 else { return }
        DispatchQueue.global(qos: .utility).async {
            var status: Int32 = 0
            for _ in 0..<20 {
                if waitpid(pid, &status, WNOHANG) != 0 { return }
                usleep(100_000)
            }
            kill(pid, SIGKILL)
            waitpid(pid, &status, 0)
        }
    }

    fileprivate func unmount(from container: NSView) {
        if hostContainer === container {
            hostContainer = nil
        }
        if let terminalView, terminalView.superview === container {
            terminalView.removeFromSuperview()
        }
    }

    private func makeTerminalView(frame: NSRect) -> LocalProcessTerminalView {
        let initialFrame = frame.isEmpty ? NSRect(x: 0, y: 0, width: 480, height: 160) : frame
        let view = SanitizingLocalProcessTerminalView(
            frame: initialFrame,
            font: font,
            options: TerminalOptions()
        )
        applyAppearance(to: view)
        view.processDelegate = processDelegate
        return view
    }

    private func applyAppearance(to view: LocalProcessTerminalView) {
        if view.nativeForegroundColor != foregroundColor {
            view.nativeForegroundColor = foregroundColor
        }
        if view.nativeBackgroundColor != backgroundColor {
            view.nativeBackgroundColor = backgroundColor
        }
        if view.font != font {
            view.font = font
        }
    }

    private func attach(_ view: LocalProcessTerminalView, to container: NSView) {
        if view.superview !== container {
            view.removeFromSuperview()
            view.frame = container.bounds
            view.autoresizingMask = [.width, .height]
            container.addSubview(view)
        }
    }

    private func replaceTerminalView(startingIn directory: URL) {
        if let old = terminalView {
            Self.end(old)
        }
        isRunning = false
        let frame = hostContainer?.bounds ?? NSRect(x: 0, y: 0, width: 480, height: 160)
        let fresh = makeTerminalView(frame: frame)
        terminalView = fresh
        if let hostContainer {
            attach(fresh, to: hostContainer)
        }
        pendingDirectory = nil
        startShell(in: fresh, directory: directory)
    }

    private func startShell(in view: LocalProcessTerminalView, directory: URL?) {
        let resolvedDirectory = TerminalPathResolver.resolveOSC7Directory(
            directory?.path,
            fallback: projectDirectory,
            localHostNames: TerminalPathResolver.cachedLocalHostNames()
        )
        currentDirectory = resolvedDirectory
        shellProject = projectDirectory
        let environment = TerminalEnvironment.variables(from: ProcessInfo.processInfo.environment)
        respawnPolicy.recordStart(at: ProcessInfo.processInfo.systemUptime)
        view.startProcess(
            executable: shell,
            args: ["-l"],
            environment: environment.map { "\($0.key)=\($0.value)" },
            currentDirectory: resolvedDirectory?.path
        )
        isRunning = true
        drainPending(into: view)
    }

    private func drainPending(into view: LocalProcessTerminalView) {
        let queued = pendingCommands
        pendingCommands.removeAll()
        for command in queued {
            view.send(txt: command + "\r")
        }
    }

    private func handleDirectoryUpdate(_ raw: String?, from source: TerminalView) {
        guard source === terminalView else { return }
        currentDirectory = TerminalPathResolver.resolveOSC7Directory(
            raw,
            fallback: currentDirectory ?? projectDirectory,
            localHostNames: TerminalPathResolver.cachedLocalHostNames()
        )
    }

    private func handleProcessTerminated(source: TerminalView) {
        guard source === terminalView, let view = terminalView else { return }
        isRunning = false
        source.terminal.feed(text: "\r\n\u{001B}[90m(shell exited)\u{001B}[0m\r\n")
        guard respawnPolicy.shouldAutoRespawn(terminatedAt: ProcessInfo.processInfo.systemUptime) else {
            return
        }
        startShell(in: view, directory: currentDirectory ?? projectDirectory)
    }

    @MainActor
    private final class ProcessDelegate: NSObject, LocalProcessTerminalViewDelegate {
        private weak var session: TerminalSession?

        init(session: TerminalSession) {
            self.session = session
        }

        nonisolated func sizeChanged(
            source: LocalProcessTerminalView, newCols: Int, newRows: Int
        ) {}

        nonisolated func setTerminalTitle(
            source: LocalProcessTerminalView, title: String
        ) {}

        nonisolated func hostCurrentDirectoryUpdate(
            source: TerminalView, directory: String?
        ) {
            TerminalPathResolver.warmLocalHostNames()
            Task { @MainActor [weak self] in
                self?.session?.handleDirectoryUpdate(directory, from: source)
            }
        }

        nonisolated func processTerminated(source: TerminalView, exitCode: Int32?) {
            Task { @MainActor [weak self] in
                self?.session?.handleProcessTerminated(source: source)
            }
        }
    }
}

/// Interactive terminal backed by SwiftTerm. Mounts the `TerminalSession`'s
/// owned `LocalProcessTerminalView` inside a lightweight host view so
/// switching console tabs preserves the live shell and scrollback.
public struct TerminalShellView: NSViewRepresentable {
    let workingDirectory: URL?
    let session: TerminalSession
    let font: NSFont
    let foregroundColor: NSColor
    let backgroundColor: NSColor

    public init(
        workingDirectory: URL?,
        session: TerminalSession,
        font: NSFont = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular),
        foregroundColor: NSColor = .textColor,
        backgroundColor: NSColor = .textBackgroundColor
    ) {
        self.workingDirectory = workingDirectory
        self.session = session
        self.font = font
        self.foregroundColor = foregroundColor
        self.backgroundColor = backgroundColor
    }

    public func makeNSView(context: Context) -> NSView {
        let container = NSView(frame: NSRect(x: 0, y: 0, width: 480, height: 160))
        context.coordinator.session = session
        session.mount(
            in: container,
            directory: workingDirectory,
            font: font,
            foregroundColor: foregroundColor,
            backgroundColor: backgroundColor
        )
        return container
    }

    public func updateNSView(_ container: NSView, context: Context) {
        if context.coordinator.session !== session {
            context.coordinator.session?.unmount(from: container)
            context.coordinator.session = session
            session.mount(
                in: container,
                directory: workingDirectory,
                font: font,
                foregroundColor: foregroundColor,
                backgroundColor: backgroundColor
            )
            return
        }
        session.updateAppearance(
            font: font,
            foregroundColor: foregroundColor,
            backgroundColor: backgroundColor
        )
        session.syncProjectDirectory(workingDirectory)
    }

    public static func dismantleNSView(_ container: NSView, coordinator: Coordinator) {
        coordinator.session?.unmount(from: container)
    }

    public func makeCoordinator() -> Coordinator { Coordinator() }

    @MainActor
    public final class Coordinator {
        var session: TerminalSession?
    }
}

/// Sanitizes pasted clipboard text before sending to the PTY so an embedded
/// `ESC [201~` (or other C0 control) cannot break out of bracketed-paste mode.
@MainActor
private final class SanitizingLocalProcessTerminalView: LocalProcessTerminalView {
    private static let bracketedPasteStart: [UInt8] = [0x1b, 0x5b, 0x32, 0x30, 0x30, 0x7e]
    private static let bracketedPasteEnd: [UInt8] = [0x1b, 0x5b, 0x32, 0x30, 0x31, 0x7e]

    override func paste(_ sender: Any) {
        guard let raw = NSPasteboard.general.string(forType: .string), !raw.isEmpty else {
            return
        }
        let bracketed = terminal.bracketedPasteMode
        let sanitized = TerminalPasteSanitizer.sanitize(raw, bracketedPasteMode: bracketed)
        if bracketed {
            send(data: Self.bracketedPasteStart[...])
            send(txt: sanitized)
            send(data: Self.bracketedPasteEnd[...])
        } else {
            send(txt: sanitized)
        }
    }
}
#endif
