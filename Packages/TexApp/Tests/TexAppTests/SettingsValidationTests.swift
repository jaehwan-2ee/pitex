import Foundation
import SettingsFeature
import XCTest

final class SettingsValidationTests: XCTestCase {
    /// A stored or imported blob with one out-of-range field used to decode
    /// unchecked, and the next unrelated toggle trapped in SettingsView's try!.
    func testDecodingClampsOutOfRangeEditorPreferences() throws {
        let low = try decode(EditorPreferences.self,
                             #"{"fontSize":0,"tabWidth":0,"wrapsLines":false,"completesDelimiters":true}"#)
        XCTAssertEqual(low, try EditorPreferences(fontSize: 8, tabWidth: 1, wrapsLines: false))
        let high = try decode(EditorPreferences.self,
                              #"{"fontSize":200,"tabWidth":99,"wrapsLines":true,"completesDelimiters":false}"#)
        XCTAssertEqual(high, try EditorPreferences(fontSize: 72, tabWidth: 16, completesDelimiters: false))
    }

    func testDecodingClampsPassesAndDisablesAnInvalidCustomShell() throws {
        let empty = try decode(BuildPreferences.self, """
            {"engine":"xeLaTeX","maximumPasses":0,"stopsAfterFirstError":true,
             "shellExecution":{"custom":{"command":""}},"customShellAcknowledged":true}
            """)
        XCTAssertEqual(empty, try BuildPreferences(engine: .xeLaTeX, maximumPasses: 1, stopsAfterFirstError: true))
        let nul = try decode(BuildPreferences.self, """
            {"engine":"pdfLaTeX","maximumPasses":50,"stopsAfterFirstError":false,
             "shellExecution":{"custom":{"command":"latex\\u0000mk"}},"customShellAcknowledged":false}
            """)
        XCTAssertEqual(nul, try BuildPreferences(maximumPasses: 10))
    }

    func testValidSettingsRoundTripUnchanged() throws {
        let settings = PersistedSettings(
            editor: try EditorPreferences(fontSize: 18, tabWidth: 2),
            build: try BuildPreferences(maximumPasses: 5, shellExecution: .custom(command: "latexmk"),
                                        customShellAcknowledged: true)
        )
        let data = try JSONEncoder().encode(settings)
        XCTAssertEqual(try JSONDecoder().decode(PersistedSettings.self, from: data), settings)
    }

    func testWithReplacesOnlyTheGivenFieldsAndStillValidates() throws {
        let editor = try EditorPreferences(fontSize: 18, tabWidth: 2)
        XCTAssertEqual(try editor.with(wrapsLines: false),
                       try EditorPreferences(fontSize: 18, tabWidth: 2, wrapsLines: false))
        XCTAssertThrowsError(try editor.with(tabWidth: 0)) { error in
            XCTAssertEqual(error as? SettingsValidationError, .editorTabWidthOutOfRange)
        }

        let build = try BuildPreferences(engine: .luaLaTeX, shellExecution: .custom(command: "latexmk"))
        XCTAssertEqual(try build.with(stopsAfterFirstError: true),
                       try BuildPreferences(engine: .luaLaTeX, stopsAfterFirstError: true,
                                            shellExecution: .custom(command: "latexmk")))
        XCTAssertTrue(try build.with(customShellAcknowledged: true).customShellAcknowledged)
        XCTAssertThrowsError(try build.with(maximumPasses: 11)) { error in
            XCTAssertEqual(error as? SettingsValidationError, .buildPassLimitOutOfRange)
        }
    }

    /// SettingsView and BuildSupport are macOS-only; this keeps the trap sites
    /// from coming back even though Linux cannot compile them.
    func testMacSettingsPathsHaveNoForceTry() throws {
        for path in ["Mac/Sources/Features/SettingsView.swift", "Mac/Sources/Features/BuildSupport.swift"] {
            let source = try String(contentsOf: repositoryRoot.appendingPathComponent(path), encoding: .utf8)
            XCTAssertFalse(source.contains("try!"), path)
        }
    }

    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        try JSONDecoder().decode(type, from: Data(json.utf8))
    }

    private var repositoryRoot: URL {
        var url = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return url
    }
}
