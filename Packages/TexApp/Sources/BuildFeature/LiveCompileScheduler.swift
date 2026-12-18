import Foundation

/// `LiveCompileScheduler` — the pure, deterministic state machine behind
/// live auto compile. No threads, timers or sleeps: the caller owns the
/// clock and feeds millisecond timestamps in. Every event returns the
/// ``LiveRequest``s the caller must perform (start/cancel); nothing else
/// happens inside.
///
/// Integration contract:
///
/// - `noteEdit(nowMs:)` on every real source mutation (also during IME
///   composition). A bounded debounce prevents endless postponement.
/// - `poll(nowMs:composing:)` when the caller's debounce timer fires (arm it
///   for `pendingDeadline`) and whenever work may have been freed (it is
///   idempotent).
/// - `requestManual(target:)` when the user starts a manual build, with
///   the main it was asked for: the run builds that main, whatever the
///   target is by the time it launches.
/// - `completed(token:nowMs:composing:)` exactly once for every started
///   run — including runs that never launched a process — so the slot is
///   released and queued work can dispatch.
/// - `invalidate()` on workspace switch/close or build-target/command
///   changes; `setEnabled(false)` on the toggle. Both retire only live
///   work — an active manual run keeps ownership.
///
/// Ordinary edits coalesce behind the active build; its intermediate result
/// may publish before the pending revision catches up. A live completion is
/// ``LiveCompletion/superseded(_:)`` only after cancellation or context invalidation:
/// the UI clears busy state but must not publish its artifact, log, issues or
/// SyncTeX binding. A token that is not active is ``LiveCompletion/stale``.
public struct LiveCompileScheduler: Equatable, Sendable {
    /// Default idle debounce (matches `liveCompileDelayMilliseconds`).
    public static let defaultDelayMs: UInt64 = 700
    /// Settings clamp bounds — callers clamp before `setDelay`.
    public static let minDelayMs: UInt64 = 200
    public static let maxDelayMs: UInt64 = 10_000
    /// Remote workspaces never debounce shorter than this — the upload and
    /// device round-trip dominate anything smaller. Low power uses it too.
    public static let remoteMinDelayMs: UInt64 = 1_500

    /// The delay to apply: on low power (battery saver, thermal pressure)
    /// previews never run more often than `remoteMinDelayMs`.
    public static func effectiveDelayMs(configured: UInt64, lowPower: Bool) -> UInt64 {
        lowPower ? max(configured, remoteMinDelayMs) : configured
    }

    public private(set) var enabled: Bool
    public private(set) var delayMs: UInt64
    /// Bumped by `invalidate()`/toggle-off; older-generation work is dead.
    private var generation: UInt64
    private var nextId: UInt64
    /// First pending edit; every context invalidation clears it.
    private var pending: UInt64?
    private var activeRun: ActiveRun?
    /// A manual build asked for while a live run still holds the slot.
    private var queuedManual: Bool
    /// The main the queued manual build was asked for.
    private var queuedManualTarget: URL?

    private struct ActiveRun: Equatable, Sendable {
        var token: LiveRunToken
        /// A cancel request was already emitted — never emit another.
        var cancelRequested: Bool
    }

    public init() {
        enabled = false
        delayMs = Self.defaultDelayMs
        generation = 0
        nextId = 0
        pending = nil
        activeRun = nil
        queuedManual = false
        queuedManualTarget = nil
    }

    /// Coalescing deadline, one delay from the first pending edit.
    public var pendingDeadline: UInt64? {
        pending.map { $0.saturatingAdd(delayMs) }
    }

    /// The run currently holding the slot.
    public var active: LiveRunToken? {
        activeRun?.token
    }

    /// True while a live build owns the slot (also when cancelling).
    public var liveActive: Bool {
        activeRun?.token.kind == .live
    }

    /// True while a manual build owns the slot.
    public var manualActive: Bool {
        activeRun?.token.kind == .manual
    }

    /// Edits or a queued manual wait behind the active run.
    public var hasPendingWork: Bool {
        pending != nil || queuedManual
    }

    /// May events/results stamped with `token` be applied to the UI now?
    /// For a live run: only while it owns the current context. Ordinary edits
    /// queue a follow-up; a manual request or invalidation cancels the live run
    /// and rejects its streaming events. A manual run's results are accepted
    /// while it is active even across `invalidate()`/`setEnabled(false)`
    /// generation bumps — manual work keeps ownership of its results.
    /// The caller separately guards workspace identity for asynchronous
    /// SyncTeX results landing after completion.
    public func acceptsActiveResult(_ token: LiveRunToken) -> Bool {
        guard let active = activeRun, active.token == token else { return false }
        switch token.kind {
        case .manual:
            return true
        case .live:
            return !active.cancelRequested && token.generation == generation
        }
    }

    /// Toggle. Off retires live work: pending edits drop, the generation
    /// moves and only a live run is asked to cancel — a running manual
    /// build keeps ownership and an explicitly queued manual survives
    /// (only `invalidate()` drops it). On does not schedule anything; the
    /// next edit does.
    @discardableResult
    public mutating func setEnabled(_ enabled: Bool) -> [LiveRequest] {
        guard self.enabled != enabled else { return [] }
        self.enabled = enabled
        return enabled ? [] : retireLiveWork()
    }

    /// New debounce delay (already clamped by the caller). A pending edit
    /// re-derives its deadline from its edit timestamp, so shortening the
    /// delay fires earlier rather than sliding a new full delay.
    public mutating func setDelay(_ delayMs: UInt64) {
        self.delayMs = delayMs
    }

    /// Workspace switch/close or target/command change: retire all live
    /// work. Pending edits are dropped; an active manual run keeps ownership.
    /// Pass `clearQueuedManual: false` for in-project tab/target switches so
    /// an explicit manual request (which already captured its target) is not
    /// silently dropped.
    @discardableResult
    public mutating func invalidate(clearQueuedManual: Bool = true) -> [LiveRequest] {
        let requests = retireLiveWork()
        if clearQueuedManual {
            queuedManual = false
            queuedManualTarget = nil
        }
        return requests
    }

    /// A real source edit: queue the newest revision without interrupting
    /// useful work. Both live and manual builds finish before the follow-up.
    @discardableResult
    public mutating func noteEdit(nowMs: UInt64) -> [LiveRequest] {
        guard enabled else { return [] }
        if pending == nil {
            pending = nowMs
        }
        return []
    }

    /// The user asked for a manual build of `target` (nil: none resolved,
    /// the run resolves it at launch). Manual work covers the current
    /// source, so any pending live edit is consumed; a running live build
    /// is cancelled and the manual run queues behind it — never overlaps.
    /// A newer request replaces a queued one, target included.
    @discardableResult
    public mutating func requestManual(target: URL?) -> [LiveRequest] {
        pending = nil
        queuedManual = true
        queuedManualTarget = target
        var requests: [LiveRequest] = []
        cancelActiveLive(&requests)
        dispatchManual(&requests)
        return requests
    }

    /// Timer poll: emit the pending live start once its deadline passed,
    /// the slot is free and no IME composition is in progress. Emits at
    /// most one start per poll.
    @discardableResult
    public mutating func poll(nowMs: UInt64, composing: Bool) -> [LiveRequest] {
        var requests: [LiveRequest] = []
        dispatch(nowMs: nowMs, composing: composing, into: &requests)
        return requests
    }

    /// A started run finished (any lifecycle, including never-launched).
    /// Frees the slot and dispatches whatever queued behind it — a queued
    /// manual first, then a live edit whose deadline already elapsed (no
    /// second debounce wait after a cancelled run).
    @discardableResult
    public mutating func completed(
        token: LiveRunToken,
        nowMs: UInt64,
        composing: Bool
    ) -> (status: LiveCompletion, requests: [LiveRequest]) {
        let status: LiveCompletion
        if let active = activeRun, active.token == token {
            let superseded: Bool
            switch token.kind {
            case .live:
                superseded = active.cancelRequested
                    || token.generation != generation
            case .manual:
                // A manual result may display even with newer input
                // pending — the pending live run then builds latest.
                superseded = false
            }
            activeRun = nil
            status = superseded ? .superseded(token) : .current(token)
        } else {
            // An obsolete completion changes nothing — in particular it
            // must not dispatch a due pending edit (the caller's timer
            // owns that).
            return (.stale, [])
        }
        var requests: [LiveRequest] = []
        dispatch(nowMs: nowMs, composing: composing, into: &requests)
        return (status, requests)
    }

    /// Shared tail of `setEnabled(false)`/`invalidate()`: bump the
    /// generation, drop pending edits and ask an active live run to
    /// cancel. Keeps `queuedManual` — `invalidate()` drops it afterwards
    /// because a queued manual belonged to the old context, while
    /// toggle-off must not eat the user's explicit build request.
    private mutating func retireLiveWork() -> [LiveRequest] {
        generation += 1
        pending = nil
        var requests: [LiveRequest] = []
        cancelActiveLive(&requests)
        return requests
    }

    private mutating func mint(kind: LiveRunKind, target: URL? = nil) -> LiveRunToken {
        nextId += 1
        return LiveRunToken(id: nextId, kind: kind, generation: generation, target: target)
    }

    private mutating func cancelActiveLive(_ requests: inout [LiveRequest]) {
        guard let active = activeRun,
              active.token.kind == .live,
              !active.cancelRequested
        else { return }
        activeRun?.cancelRequested = true
        requests.append(.cancel(token: active.token))
    }

    private mutating func dispatchManual(_ requests: inout [LiveRequest]) {
        guard activeRun == nil, queuedManual else { return }
        queuedManual = false
        let token = mint(kind: .manual, target: queuedManualTarget)
        queuedManualTarget = nil
        activeRun = ActiveRun(token: token, cancelRequested: false)
        requests.append(.startManual(token: token))
    }

    private mutating func dispatch(
        nowMs: UInt64,
        composing: Bool,
        into requests: inout [LiveRequest]
    ) {
        guard activeRun == nil else { return }
        if queuedManual {
            dispatchManual(&requests)
            return
        }
        guard let deadline = pendingDeadline,
              enabled,
              !composing,
              nowMs >= deadline
        else { return }
        pending = nil
        let token = mint(kind: .live)
        activeRun = ActiveRun(token: token, cancelRequested: false)
        requests.append(.startLive(token: token, deadlineMs: deadline))
    }
}

/// The two owners of the single build slot.
public enum LiveRunKind: Hashable, Sendable {
    case live
    case manual
}

/// Identity of one started run; completions echo it back verbatim.
public struct LiveRunToken: Hashable, Sendable, CustomStringConvertible {
    /// Unique per scheduler — ordering is never inferred from it.
    public let id: UInt64
    public let kind: LiveRunKind
    /// `invalidate()` generation at start; a lower one is obsolete.
    public let generation: UInt64
    /// The main a manual run was asked for; nil for live runs, which build
    /// the current target and are retired when it changes.
    public let target: URL?

    public init(id: UInt64, kind: LiveRunKind, generation: UInt64, target: URL? = nil) {
        self.id = id
        self.kind = kind
        self.generation = generation
        self.target = target
    }

    public var description: String {
        let name = kind == .live ? "live" : "manual"
        return "\(name)-\(id)-g\(generation)"
    }
}

/// What the scheduler asks the caller to perform.
public enum LiveRequest: Equatable, Sendable {
    /// Start a live build covering the newest pending edit.
    /// `deadlineMs` echoes the debounce deadline that fired.
    case startLive(token: LiveRunToken, deadlineMs: UInt64)
    /// Start the requested manual build.
    case startManual(token: LiveRunToken)
    /// Cancel the in-flight run — always a live one; the scheduler never
    /// cancels manual work.
    case cancel(token: LiveRunToken)
}

/// How `completed` classified the finishing run.
public enum LiveCompletion: Equatable, Sendable {
    /// The finishing run owns this context — publish even with edits pending.
    case current(LiveRunToken)
    /// Cancelled or invalidated: clear busy state, suppress its artifacts.
    case superseded(LiveRunToken)
    /// Not the active run — an obsolete or unknown completion. Nothing
    /// changed; the newer active run keeps its slot.
    case stale
}

private extension UInt64 {
    func saturatingAdd(_ other: UInt64) -> UInt64 {
        let (sum, overflow) = addingReportingOverflow(other)
        return overflow ? .max : sum
    }
}
