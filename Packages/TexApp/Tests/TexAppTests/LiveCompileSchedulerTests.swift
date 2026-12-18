import BuildFeature
import Foundation
import XCTest

final class LiveCompileSchedulerTests: XCTestCase {
    private func makeEnabled() -> LiveCompileScheduler {
        var scheduler = LiveCompileScheduler()
        scheduler.setEnabled(true)
        return scheduler
    }

    private func liveStart(
        _ requests: [LiveRequest],
        file: StaticString = #filePath,
        line: UInt = #line
    ) -> LiveRunToken {
        guard requests.count == 1, case let .startLive(token, _) = requests[0] else {
            XCTFail("expected one StartLive, got \(requests)", file: file, line: line)
            return LiveRunToken(id: 0, kind: .live, generation: 0)
        }
        return token
    }

    private func manualStart(
        _ requests: [LiveRequest],
        file: StaticString = #filePath,
        line: UInt = #line
    ) -> LiveRunToken {
        guard requests.count == 1, case let .startManual(token) = requests[0] else {
            XCTFail("expected one StartManual, got \(requests)", file: file, line: line)
            return LiveRunToken(id: 0, kind: .manual, generation: 0)
        }
        return token
    }

    func testDisabledIgnoresEditsAndPoll() {
        var scheduler = LiveCompileScheduler()
        XCTAssertTrue(scheduler.noteEdit(nowMs: 0).isEmpty)
        XCTAssertTrue(scheduler.poll(nowMs: 10_000, composing: false).isEmpty)
        XCTAssertNil(scheduler.pendingDeadline)
    }

    func testContinuousEditsAreBoundedButNeverBypassIME() {
        for delay in [LiveCompileScheduler.minDelayMs, LiveCompileScheduler.defaultDelayMs,
                      LiveCompileScheduler.remoteMinDelayMs, LiveCompileScheduler.maxDelayMs] {
            var scheduler = makeEnabled()
            scheduler.setDelay(delay)
            scheduler.noteEdit(nowMs: 0)
            for now in stride(from: UInt64(100), through: delay * 2, by: 100) {
                XCTAssertTrue(scheduler.noteEdit(nowMs: now).isEmpty)
                XCTAssertTrue(scheduler.poll(nowMs: now, composing: true).isEmpty)
            }
            let token = liveStart(scheduler.poll(nowMs: delay * 2, composing: false))
            XCTAssertEqual(scheduler.active, token)
            XCTAssertTrue(scheduler.poll(nowMs: delay * 4, composing: false).isEmpty)
            let (status, requests) = scheduler.completed(token: token, nowMs: delay * 4, composing: false)
            XCTAssertEqual(status, .current(token))
            XCTAssertTrue(requests.isEmpty)
        }
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: .max - 100)
        XCTAssertEqual(scheduler.pendingDeadline, .max)
        XCTAssertTrue(scheduler.poll(nowMs: .max - 1, composing: false).isEmpty)
        _ = liveStart(scheduler.poll(nowMs: .max, composing: false))
    }

    func testLowPowerFloorsTheDebounce() {
        XCTAssertEqual(LiveCompileScheduler.effectiveDelayMs(configured: 700, lowPower: false), 700)
        XCTAssertEqual(LiveCompileScheduler.effectiveDelayMs(configured: 700, lowPower: true), 1_500)
        XCTAssertEqual(LiveCompileScheduler.effectiveDelayMs(configured: 16, lowPower: true), 1_500)
        XCTAssertEqual(LiveCompileScheduler.effectiveDelayMs(configured: 5_000, lowPower: true), 5_000)
        var scheduler = makeEnabled()
        scheduler.setDelay(LiveCompileScheduler.effectiveDelayMs(configured: 700, lowPower: true))
        scheduler.noteEdit(nowMs: 0)
        XCTAssertEqual(scheduler.pendingDeadline, 1_500)
        XCTAssertTrue(scheduler.poll(nowMs: 700, composing: false).isEmpty)
        _ = liveStart(scheduler.poll(nowMs: 1_500, composing: false))
    }

    func testComposingHoldsTheDeadlineUntilLifted() {
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 0)
        XCTAssertTrue(scheduler.poll(nowMs: 700, composing: true).isEmpty)
        let token = liveStart(scheduler.poll(nowMs: 700, composing: false))
        XCTAssertTrue(scheduler.liveActive)
        XCTAssertEqual(scheduler.active, token)
    }

    func testEditsKeepLiveAndManualRunsActive() {
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 0)
        let live = liveStart(scheduler.poll(nowMs: 700, composing: false))
        XCTAssertTrue(scheduler.noteEdit(nowMs: 800).isEmpty)
        XCTAssertTrue(scheduler.noteEdit(nowMs: 810).isEmpty)
        XCTAssertEqual(scheduler.active, live)
        XCTAssertTrue(scheduler.acceptsActiveResult(live))
        // Manual active: an edit just stays pending.
        var scheduler2 = makeEnabled()
        let manual = manualStart(scheduler2.requestManual(target: nil))
        XCTAssertTrue(scheduler2.noteEdit(nowMs: 0).isEmpty)
        XCTAssertEqual(scheduler2.active, manual)
        XCTAssertEqual(scheduler2.pendingDeadline, 700)
    }

    func testIntermediateResultPublishesThenLatestPendingRunCatchesUpWithoutOverlap() throws {
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 0)
        let first = liveStart(scheduler.poll(nowMs: 700, composing: false))
        XCTAssertTrue(scheduler.noteEdit(nowMs: 800).isEmpty)
        XCTAssertTrue(scheduler.noteEdit(nowMs: 900).isEmpty)
        let deadline = try XCTUnwrap(scheduler.pendingDeadline)
        // New edits queue one follow-up without taking the active run's slot.
        XCTAssertTrue(scheduler.poll(nowMs: deadline, composing: false).isEmpty)
        XCTAssertEqual(scheduler.active, first)
        XCTAssertTrue(scheduler.acceptsActiveResult(first))
        let (status, requests) = scheduler.completed(token: first, nowMs: deadline, composing: false)
        XCTAssertEqual(status, .current(first))
        let second = liveStart(requests)
        XCTAssertNotEqual(first, second)
        XCTAssertEqual(scheduler.active, second)
        XCTAssertFalse(scheduler.acceptsActiveResult(first))
        XCTAssertTrue(scheduler.acceptsActiveResult(second))
        XCTAssertNil(scheduler.pendingDeadline)
        XCTAssertTrue(scheduler.poll(nowMs: deadline + 100, composing: false).isEmpty)
        let (status2, requests2) = scheduler.completed(token: second, nowMs: deadline + 200, composing: false)
        XCTAssertEqual(status2, .current(second))
        XCTAssertTrue(requests2.isEmpty)
        XCTAssertNil(scheduler.active)
        XCTAssertTrue(scheduler.poll(nowMs: deadline + 1_000, composing: false).isEmpty)
    }

    func testIntermediateCompletionKeepsPendingDeadline() {
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 0)
        let live = liveStart(scheduler.poll(nowMs: 700, composing: false))
        scheduler.noteEdit(nowMs: 900)
        let (status, requests) = scheduler.completed(token: live, nowMs: 1_000, composing: false)
        XCTAssertEqual(status, .current(live))
        XCTAssertTrue(requests.isEmpty)
        XCTAssertNil(scheduler.active)
        XCTAssertEqual(scheduler.pendingDeadline, 1_600)
        XCTAssertTrue(scheduler.poll(nowMs: 1_599, composing: false).isEmpty)
        let next = liveStart(scheduler.poll(nowMs: 1_600, composing: false))
        let (status2, _) = scheduler.completed(token: next, nowMs: 2_000, composing: false)
        XCTAssertEqual(status2, .current(next))
    }

    func testManualTakesPriorityAndPendingEditsFollow() {
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 0)
        let live = liveStart(scheduler.poll(nowMs: 700, composing: false))
        let requests = scheduler.requestManual(target: nil)
        // Pending edit consumed by the manual request; the live run is
        // cancelled but the manual run must NOT start while it still
        // holds the slot — builds never overlap.
        XCTAssertNil(scheduler.pendingDeadline)
        XCTAssertEqual(requests, [.cancel(token: live)])
        XCTAssertEqual(scheduler.active, live)
        // The cancelled live run finishes: superseded, manual dispatches.
        let (status, requests2) = scheduler.completed(token: live, nowMs: 1_000, composing: false)
        XCTAssertEqual(status, .superseded(live))
        let manual = manualStart(requests2)
        XCTAssertTrue(scheduler.manualActive)
        // Edits during the manual run stay pending; the manual result
        // still publishes, then the newest source compiles immediately.
        scheduler.noteEdit(nowMs: 1_100)
        let (status2, requests3) = scheduler.completed(token: manual, nowMs: 2_000, composing: false)
        XCTAssertEqual(status2, .current(manual))
        let next = liveStart(requests3)
        let (status3, _) = scheduler.completed(token: next, nowMs: 2_500, composing: false)
        XCTAssertEqual(status3, .current(next))
    }

    func testStaleCompletionCannotFinishTheNewerRun() {
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 0)
        let first = liveStart(scheduler.poll(nowMs: 700, composing: false))
        scheduler.noteEdit(nowMs: 800)
        let (_, requests) = scheduler.completed(token: first, nowMs: 1_600, composing: false)
        let second = liveStart(requests)
        // A duplicate completion for the old run changes nothing.
        let (status, requests2) = scheduler.completed(token: first, nowMs: 1_700, composing: false)
        XCTAssertEqual(status, .stale)
        XCTAssertTrue(requests2.isEmpty)
        XCTAssertEqual(scheduler.active, second)
    }

    func testStaleCompletionNeverDispatchesPendingWork() {
        // No run is active but an edit's deadline has passed; a stray
        // completion echoing an unknown token must not launch the build —
        // only the caller's timer (poll) may.
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 0)
        let stray = LiveRunToken(id: 99, kind: .live, generation: 0)
        let (status, requests) = scheduler.completed(token: stray, nowMs: 10_000, composing: false)
        XCTAssertEqual(status, .stale)
        XCTAssertTrue(requests.isEmpty)
        XCTAssertEqual(scheduler.pendingDeadline, 700)
        XCTAssertNil(scheduler.active)
    }

    func testAcceptsActiveResultGuardsStreamingEvents() {
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 0)
        let live = liveStart(scheduler.poll(nowMs: 700, composing: false))
        XCTAssertTrue(scheduler.acceptsActiveResult(live))
        // Newer edits keep this run's streamed output and intermediate result.
        scheduler.noteEdit(nowMs: 800)
        XCTAssertTrue(scheduler.acceptsActiveResult(live))
        let (status, requests) = scheduler.completed(token: live, nowMs: 1_000, composing: false)
        XCTAssertEqual(status, .current(live))
        XCTAssertFalse(scheduler.acceptsActiveResult(live))
        XCTAssertTrue(requests.isEmpty)
        // The next live run accepts again.
        let next = liveStart(scheduler.poll(nowMs: 1_500, composing: false))
        XCTAssertTrue(scheduler.acceptsActiveResult(next))
        // A manual request supersedes it; the manual token accepts while
        // active even with pending live work queued behind it.
        XCTAssertEqual(scheduler.requestManual(target: nil), [.cancel(token: next)])
        XCTAssertFalse(scheduler.acceptsActiveResult(next))
        let (_, requests2) = scheduler.completed(token: next, nowMs: 1_600, composing: false)
        let manual = manualStart(requests2)
        scheduler.noteEdit(nowMs: 1_700)
        XCTAssertTrue(scheduler.acceptsActiveResult(manual))
        // Unknown/wrong-identity tokens never accept.
        let stray = LiveRunToken(id: 77, kind: .manual, generation: 0)
        XCTAssertFalse(scheduler.acceptsActiveResult(stray))
        let wrongGeneration = LiveRunToken(id: manual.id, kind: manual.kind, generation: manual.generation + 1)
        XCTAssertFalse(scheduler.acceptsActiveResult(wrongGeneration))
    }

    func testToggleOffInvalidatesAndCancelsOnlyLive() {
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 0)
        let live = liveStart(scheduler.poll(nowMs: 700, composing: false))
        XCTAssertEqual(scheduler.setEnabled(false), [.cancel(token: live)])
        XCTAssertFalse(scheduler.acceptsActiveResult(live))
        XCTAssertNil(scheduler.pendingDeadline)
        XCTAssertTrue(scheduler.noteEdit(nowMs: 1_000).isEmpty)
        // The cancelled run lands after the toggle: older generation →
        // superseded, nothing restarts while disabled.
        let (status, requests) = scheduler.completed(token: live, nowMs: 1_200, composing: false)
        XCTAssertEqual(status, .superseded(live))
        XCTAssertTrue(requests.isEmpty)
        XCTAssertTrue(scheduler.poll(nowMs: 10_000, composing: false).isEmpty)
        // A manual run survives a toggle-off — its logs/results stay
        // accepted despite the generation bump.
        var scheduler2 = makeEnabled()
        let manual = manualStart(scheduler2.requestManual(target: nil))
        XCTAssertTrue(scheduler2.setEnabled(false).isEmpty)
        XCTAssertTrue(scheduler2.acceptsActiveResult(manual))
        let (status2, _) = scheduler2.completed(token: manual, nowMs: 5_000, composing: false)
        XCTAssertEqual(status2, .current(manual))
    }

    func testToggleOffRetainsQueuedManualBehindCancellingLive() {
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 0)
        let live = liveStart(scheduler.poll(nowMs: 700, composing: false))
        XCTAssertEqual(scheduler.requestManual(target: nil), [.cancel(token: live)])
        // Toggle off while the live cancel is in flight: the explicit
        // manual request is not live work and must survive — only
        // invalidate() drops it.
        XCTAssertTrue(scheduler.setEnabled(false).isEmpty)
        XCTAssertTrue(scheduler.hasPendingWork)
        let (status, requests) = scheduler.completed(token: live, nowMs: 2_000, composing: false)
        XCTAssertEqual(status, .superseded(live))
        let manual = manualStart(requests)
        XCTAssertTrue(scheduler.manualActive)
        XCTAssertTrue(scheduler.acceptsActiveResult(manual))
        let (status2, requests2) = scheduler.completed(token: manual, nowMs: 5_000, composing: false)
        XCTAssertEqual(status2, .current(manual))
        XCTAssertTrue(requests2.isEmpty)
    }

    func testInvalidateCancelsAndRejectsActiveLiveResult() {
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 0)
        let live = liveStart(scheduler.poll(nowMs: 700, composing: false))
        scheduler.noteEdit(nowMs: 800)
        XCTAssertEqual(scheduler.invalidate(), [.cancel(token: live)])
        XCTAssertFalse(scheduler.acceptsActiveResult(live))
        XCTAssertNil(scheduler.pendingDeadline)
        XCTAssertTrue(scheduler.poll(nowMs: 2_000, composing: false).isEmpty)
        let (status, requests) = scheduler.completed(token: live, nowMs: 2_000, composing: false)
        XCTAssertEqual(status, .superseded(live))
        XCTAssertTrue(requests.isEmpty)
        XCTAssertNil(scheduler.active)
    }

    func testInvalidateClearsQueuedManualAndPending() {
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 0)
        let live = liveStart(scheduler.poll(nowMs: 700, composing: false))
        scheduler.requestManual(target: nil)
        // Invalidate while the live cancellation is in flight: the queued
        // manual belonged to the old context and must not start.
        XCTAssertTrue(scheduler.invalidate().isEmpty) // live already cancel-requested
        let (status, requests) = scheduler.completed(token: live, nowMs: 2_000, composing: false)
        XCTAssertEqual(status, .superseded(live))
        XCTAssertTrue(requests.isEmpty)
        XCTAssertNil(scheduler.active)
    }

    func testDelayChangeRecomputesFromEditTime() {
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 1_000)
        XCTAssertEqual(scheduler.pendingDeadline, 1_700)
        scheduler.setDelay(300)
        XCTAssertEqual(scheduler.pendingDeadline, 1_300)
        scheduler.setDelay(5_000)
        XCTAssertEqual(scheduler.pendingDeadline, 6_000)
    }

    func testManualCompletionPublishesAndPendingLiveStarts() {
        var scheduler = makeEnabled()
        let manual = manualStart(scheduler.requestManual(target: nil))
        // Edits during the manual run stay pending.
        scheduler.noteEdit(nowMs: 100)
        let (status, requests) = scheduler.completed(token: manual, nowMs: 900, composing: false)
        XCTAssertEqual(status, .current(manual))
        // Deadline (800) already elapsed → live starts immediately.
        let live = liveStart(requests)
        let (status2, _) = scheduler.completed(token: live, nowMs: 2_000, composing: false)
        XCTAssertEqual(status2, .current(live))
    }

    /// MAC-26: a manual run carries the main it was asked for, through a
    /// queue behind a live run and across a target change that retires
    /// live work, so it never builds whatever main is current at launch.
    func testManualRunKeepsTheMainItWasAskedFor() {
        let a = URL(fileURLWithPath: "/project/a.tex"), b = URL(fileURLWithPath: "/project/b.tex")
        var scheduler = makeEnabled()
        let manual = manualStart(scheduler.requestManual(target: a))
        XCTAssertEqual(manual.target, a)
        // Activating B retires live work only; the manual run keeps A.
        XCTAssertTrue(scheduler.invalidate().isEmpty)
        XCTAssertTrue(scheduler.acceptsActiveResult(manual))
        XCTAssertEqual(scheduler.active?.target, a)

        // Queued behind a live run: the newest request's main wins.
        var queued = makeEnabled()
        queued.noteEdit(nowMs: 0)
        let live = liveStart(queued.poll(nowMs: 700, composing: false))
        XCTAssertNil(live.target)
        XCTAssertEqual(queued.requestManual(target: a), [.cancel(token: live)])
        XCTAssertEqual(queued.requestManual(target: b), [])
        let next = manualStart(queued.completed(token: live, nowMs: 800, composing: false).requests)
        XCTAssertEqual(next.target, b)
        // A later request without a target does not inherit the old one.
        _ = queued.completed(token: next, nowMs: 900, composing: false)
        XCTAssertNil(manualStart(queued.requestManual(target: nil)).target)
    }

    /// A queued manual dropped by a target change leaves no main behind
    /// for the next request.
    func testInvalidateDropsQueuedManualTarget() {
        let a = URL(fileURLWithPath: "/project/a.tex")
        var scheduler = makeEnabled()
        scheduler.noteEdit(nowMs: 0)
        let live = liveStart(scheduler.poll(nowMs: 700, composing: false))
        scheduler.requestManual(target: a)
        scheduler.invalidate()
        XCTAssertTrue(scheduler.completed(token: live, nowMs: 800, composing: false).requests.isEmpty)
        XCTAssertNil(manualStart(scheduler.requestManual(target: nil)).target)
    }

    func testInvalidatePreservingQueuedManualKeepsCapturedTargetAcrossTabSwitch() {
        let a = URL(fileURLWithPath: "/project/a.tex")
        var scheduler = makeEnabled()
        let first = manualStart(scheduler.requestManual(target: a))
        // Queue a second manual build of A while the first is still active.
        XCTAssertTrue(scheduler.requestManual(target: a).isEmpty)
        XCTAssertTrue(scheduler.hasPendingWork)
        // An in-project tab switch retires live work without dropping the explicit manual request.
        XCTAssertTrue(scheduler.invalidate(clearQueuedManual: false).isEmpty)
        XCTAssertTrue(scheduler.hasPendingWork)
        let (status, requests) = scheduler.completed(token: first, nowMs: 1_000, composing: false)
        XCTAssertEqual(status, .current(first))
        let second = manualStart(requests)
        XCTAssertEqual(second.target, a)
    }
}
