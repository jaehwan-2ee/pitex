import AppPorts
import AppShell
import BuildFeature
import EditorFeature
import EditorMacAdapter
import MacPlatform
import PDFFeature
import ProjectFeature
import SettingsFeature
import XCTest

final class ArchitectureTests: XCTestCase {
    private func assertPortable<T: Sendable>(_: T.Type) {}

    func testFeatureStateSurfacesAreSendableAndPortable() {
        assertPortable(ProjectFeatureState.self)
        assertPortable(EditorPresentationSnapshot.self)
        assertPortable(BuildFeatureState.self)
        assertPortable(PDFFeatureState.self)
        assertPortable(SettingsState.self)
    }

    func testPersistedSettingsKeysExcludeSecretUpdaterAndDistributionSemantics() {
        let prohibitedFragments = [
            "apikey", "api_key", "secret", "updater", "updatechannel",
            "distribution", "releasechannel",
        ]

        for key in SettingsKey.allCases {
            let normalized = key.rawValue.lowercased()
            XCTAssertFalse(
                prohibitedFragments.contains(where: normalized.contains),
                "Persisted settings key must remain a non-secret, portable preference: \(key.rawValue)"
            )
        }
    }

    #if os(Linux)
    @MainActor
    func testAppShellConstructionFailsWhenItsPlatformIsUnavailable() async {
        do {
            _ = try await AppShell.make(documentSession: ArchitectureDocumentSession())
            XCTFail("AppShell must not manufacture a fake platform environment")
        } catch let error as AppShellError {
            XCTAssertEqual(
                error,
                .platformUnavailable(required: "macOS 15 or later", detected: "non-macOS")
            )
        } catch {
            XCTFail("Unexpected construction error: \(error)")
        }
    }
    #endif

    #if !os(macOS)
    /// Off macOS every adapter entry point throws `.unavailable`; none pretends
    /// to succeed.
    @MainActor
    func testNonMacOSAdaptersThrowUnavailable() async {
        let url = URL(fileURLWithPath: "/tmp/pitex-non-macos")
        let broker = MacFileCapabilityBroker()
        let executor = MacProcessExecutor()
        let opener = MacWorkspaceOpener()
        let logger = MacApplicationLogger(subsystem: "app.pitex.desktop", category: "test")
        let calls: [(String, @MainActor () async throws -> Void)] = [
            ("EditorMacAdapter.make", { _ = try await EditorMacAdapter.make(session: ArchitectureDocumentSession()) }),
            ("issueCapability", { _ = try await broker.issueCapability(for: url, access: .readOnly) }),
            ("beginAccess", { _ = try await broker.beginAccess(to: FileCapability(bookmark: Data([1]), access: .readOnly)) }),
            ("endAccess", { try await broker.endAccess(FileAccessLease(id: UUID(), url: url, access: .readOnly)) }),
            ("execute", { _ = try await executor.execute(ProcessRequest(id: UUID(), executable: URL(fileURLWithPath: "/bin/true"))) }),
            ("terminate", { try await executor.terminate(id: UUID()) }),
            ("openDocument", { try opener.openDocument(at: url) }),
            ("revealInFinder", { try opener.revealInFinder([url]) }),
            ("log", { try logger.log(LogRecord(level: .info, message: "x")) }),
        ]
        for (name, call) in calls {
            do {
                try await call()
                XCTFail("\(name) returned instead of throwing .unavailable")
            } catch let PlatformPortError.unavailable(_, platform) {
                XCTAssertEqual(platform, "non-macOS", name)
            } catch {
                XCTFail("\(name) threw \(error)")
            }
        }
    }
    #endif
}

private actor ArchitectureDocumentSession: DocumentSessionPort {
    func snapshot() async -> AppPorts.DocumentSnapshot {
        AppPorts.DocumentSnapshot(revision: 0, text: "")
    }

    func submit(_ mutation: AppPorts.DocumentMutation) async throws -> AppPorts.DocumentMutationResult {
        .rejected(current: await snapshot())
    }
}
