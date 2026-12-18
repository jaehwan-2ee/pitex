import Foundation
import MacPlatform
import XCTest

final class TerminalSupportTests: XCTestCase {
    private let fallback = URL(fileURLWithPath: "/tmp/project", isDirectory: true)
    private let localHosts: Set<String> = ["", "localhost", "workstation.local", "workstation"]

    func testOSC7ResolvesLocalFileURLAndPercentEncoding() {
        let existing: Set<String> = ["/Users/me", "/Users/me/My Project"]
        let resolvedHost = TerminalPathResolver.resolveOSC7Directory(
            "file://workstation.local/Users/me",
            fallback: fallback,
            localHostNames: localHosts,
            isDirectory: { existing.contains($0) }
        )
        XCTAssertEqual(resolvedHost?.path, "/Users/me")

        let resolvedEncoded = TerminalPathResolver.resolveOSC7Directory(
            "file:///Users/me/My%20Project",
            fallback: fallback,
            localHostNames: localHosts,
            isDirectory: { existing.contains($0) }
        )
        XCTAssertEqual(resolvedEncoded?.path, "/Users/me/My Project")
    }

    func testOSC7RejectsRemoteHostNonFileSchemeAndMissingDirectory() {
        let existing: Set<String> = ["/Users/me"]
        XCTAssertEqual(
            TerminalPathResolver.resolveOSC7Directory(
                "file://remote-server.example.com/Users/me",
                fallback: fallback,
                localHostNames: localHosts,
                isDirectory: { existing.contains($0) }
            )?.path,
            fallback.path
        )
        XCTAssertEqual(
            TerminalPathResolver.resolveOSC7Directory(
                "file://localhost/missing/dir",
                fallback: fallback,
                localHostNames: localHosts,
                isDirectory: { existing.contains($0) }
            )?.path,
            fallback.path
        )
        XCTAssertEqual(
            TerminalPathResolver.resolveOSC7Directory(
                "https://example.com/Users/me",
                fallback: fallback,
                localHostNames: localHosts,
                isDirectory: { existing.contains($0) }
            )?.path,
            fallback.path
        )
    }

    func testRespawnPolicyResetsAfterCleanRunAndStopsRapidCrashLoop() {
        var policy = TerminalRespawnPolicy(cleanRunThreshold: 2.0)

        // Repeated user `exit` after clean runs always respawns.
        policy.recordStart(at: 10.0)
        XCTAssertTrue(policy.shouldAutoRespawn(terminatedAt: 15.0))
        policy.recordStart(at: 15.0)
        XCTAssertTrue(policy.shouldAutoRespawn(terminatedAt: 20.0))

        // Rapid crashes retry once, then stop to avoid an infinite loop.
        policy.recordStart(at: 20.0)
        XCTAssertTrue(policy.shouldAutoRespawn(terminatedAt: 20.1))
        policy.recordStart(at: 20.1)
        XCTAssertFalse(policy.shouldAutoRespawn(terminatedAt: 20.2))

        // Explicit user command/action resets the guard.
        policy.resetForExplicitAction()
        policy.recordStart(at: 25.0)
        XCTAssertTrue(policy.shouldAutoRespawn(terminatedAt: 25.1))
    }
}
