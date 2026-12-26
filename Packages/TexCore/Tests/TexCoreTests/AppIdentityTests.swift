import Foundation
import TexDomain
import XCTest

final class AppIdentityTests: XCTestCase {
    func testStableDefaults() {
        XCTAssertEqual(AppIdentity.stable.appName, "Pitex")
        XCTAssertEqual(AppIdentity.stable.appFolderName, "Pitex")
        XCTAssertEqual(AppIdentity.stable.tempPrefix, "pitex")
        XCTAssertEqual(AppIdentity.stable.brewCaskName, "pitex")
        XCTAssertFalse(AppIdentity.stable.isNightly)
        XCTAssertEqual(
            AppIdentity.stable.releaseAPI.absoluteString,
            "https://api.github.com/repos/jaehwan-2ee/pitex/releases/latest"
        )
    }

    func testNightlyDefaults() {
        XCTAssertEqual(AppIdentity.nightly.appName, "Pitex Nightly")
        XCTAssertEqual(AppIdentity.nightly.appFolderName, "Pitex Nightly")
        XCTAssertEqual(AppIdentity.nightly.tempPrefix, "pitex-nightly")
        XCTAssertEqual(AppIdentity.nightly.brewCaskName, "pitex@nightly")
        XCTAssertTrue(AppIdentity.nightly.isNightly)
        XCTAssertEqual(
            AppIdentity.nightly.releaseAPI.absoluteString,
            "https://api.github.com/repos/jaehwan-2ee/pitex/releases/tags/nightly"
        )
    }

    func testNightlyImageMatchesOnlyTheManifestVersion() {
        let version = "1.2.18-nightly.202612260400"
        let current = "Pitex-Nightly-\(version)-macos-arm64.dmg"
        let stale = "Pitex-Nightly-1.2.18-nightly.202612250400-macos-arm64.dmg"
        let other = "Backup-\(version)-macos-arm64.dmg"
        for names in [[stale, other, current], [current, stale], [stale, other]] {
            let matches = names.filter { AppIdentity.nightly.matchesReleaseAsset($0, version: version) }
            XCTAssertEqual(matches, names.contains(current) ? [current] : [])
        }
        XCTAssertTrue(AppIdentity.stable.matchesReleaseAsset("Pitex-1.2.17-macos-arm64.dmg", version: "v1.2.17"))
    }
}
