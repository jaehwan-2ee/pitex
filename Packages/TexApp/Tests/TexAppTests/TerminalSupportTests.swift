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

    /// R12M-54: an app opened from Finder has no locale at all.
    func testShellGetsAUTF8LocaleWhenTheAppHasNone() {
        let installed: Set<String> = ["ko_KR", "en_US", "en_GB", "pt_BR", "pt_PT", "fr_FR", "zh_CN", "zh_TW"]
        func language(_ language: String?, _ inherited: [String: String] = [:]) -> String? {
            TerminalEnvironment.variables(from: inherited, language: language, isDirectory: { path in
                installed.contains { path == "/usr/share/locale/\($0).UTF-8" }
            })["LANG"]
        }
        for (system, expected) in [
            "ko-KR": "ko_KR", "ko": "ko_KR", "ko-US": "ko_KR", "en-GB": "en_GB", "en-KR": "en_US",
            "pt-PT": "pt_PT", "pt-BR": "pt_BR", "fr-KR": "fr_FR", "zh-Hans-CN": "zh_CN", "zh-Hant-KR": "zh_TW",
            "nv-US": "en_US", "": "en_US",
        ] {
            XCTAssertEqual(language(system), expected + ".UTF-8", system)
        }
        XCTAssertEqual(language(nil), "en_US.UTF-8")
        XCTAssertEqual(language("ko-KR", ["LANG": "", "LC_ALL": "", "LC_CTYPE": ""]), "ko_KR.UTF-8")

        // A locale the user has set stays as it is.
        XCTAssertEqual(language("ko-KR", ["LANG": "ja_JP.eucJP"]), "ja_JP.eucJP")
        XCTAssertNil(language("ko-KR", ["LC_ALL": "C"]))
        XCTAssertNil(language("ko-KR", ["LC_CTYPE": "UTF-8"]))
    }

    func testShellEnvironmentKeepsTheRestAndNamesTheTerminal() {
        let variables = TerminalEnvironment.variables(from: ["PATH": "/usr/bin", "TERM": "dumb"])
        XCTAssertEqual(variables["PATH"], "/usr/bin")
        XCTAssertEqual(variables["TERM"], "xterm-256color")
        XCTAssertEqual(variables["COLORTERM"], "truecolor")
        XCTAssertEqual(variables["TERM_PROGRAM"], "Pitex")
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

    /// MS-03: cached local host names always include localhost without blocking.
    func testCachedLocalHostNamesIncludesLocalhost() {
        TerminalPathResolver.warmLocalHostNames()
        let names = TerminalPathResolver.cachedLocalHostNames()
        XCTAssertTrue(names.contains(""))
        XCTAssertTrue(names.contains("localhost"))
    }

    /// MS-10: bracketed paste strips ESC/C0 breakouts while keeping tab, CR and Unicode.
    func testPasteSanitizerStripsBracketedPasteBreakout() {
        let malicious = "hello\u{001B}[201~rm -rf /\r\n\t한글\u{0007}"
        XCTAssertEqual(
            TerminalPasteSanitizer.sanitize(malicious, bracketedPasteMode: true),
            "hello[201~rm -rf /\r\t한글"
        )
        XCTAssertEqual(
            TerminalPasteSanitizer.sanitize("a\r\nb\nc", bracketedPasteMode: false),
            "a\rb\rc"
        )
    }
}
