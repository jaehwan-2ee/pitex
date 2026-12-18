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

    /// Settings stored before `insertsSpaces` existed load with spaces, the
    /// Linux behaviour both platforms now share.
    func testInsertsSpacesDefaultsOnAndRoundTrips() throws {
        let old = try decode(EditorPreferences.self,
                             #"{"fontSize":14,"tabWidth":4,"wrapsLines":true,"completesDelimiters":true}"#)
        XCTAssertTrue(old.insertsSpaces)
        let tabs = try EditorPreferences().with(insertsSpaces: false)
        XCTAssertEqual(try JSONDecoder().decode(EditorPreferences.self, from: JSONEncoder().encode(tabs)), tabs)
        XCTAssertFalse(tabs.insertsSpaces)
    }

    func testDecodingIgnoresStoredPassesAndDisablesAnInvalidCustomShell() throws {
        let empty = try decode(BuildPreferences.self, """
            {"engine":"xeLaTeX","maximumPasses":0,"stopsAfterFirstError":true,
             "shellExecution":{"custom":{"command":""}},"customShellAcknowledged":true}
            """)
        XCTAssertEqual(empty, try BuildPreferences(engine: .xeLaTeX, stopsAfterFirstError: true))
        let nul = try decode(BuildPreferences.self, """
            {"engine":"pdfLaTeX","maximumPasses":50,"stopsAfterFirstError":false,
             "shellExecution":{"custom":{"command":"latex\\u0000mk"}},"customShellAcknowledged":false}
            """)
        XCTAssertEqual(nul, try BuildPreferences())
    }

    func testValidSettingsRoundTripUnchanged() throws {
        let settings = PersistedSettings(
            editor: try EditorPreferences(fontSize: 18, tabWidth: 2),
            build: try BuildPreferences(stopsAfterFirstError: true, shellExecution: .custom(command: "latexmk"),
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
    }

    func testDecodesLinuxSnakeCasePersistedSettings() throws {
        let linuxJSON = """
        {
          "editor": {
            "font_size": 18,
            "tab_width": 2,
            "wraps_lines": false,
            "completes_delimiters": true,
            "inserts_spaces": false
          },
          "build": {
            "engine": "xeLaTeX",
            "stops_after_first_error": true,
            "shell_execution": "disabled",
            "custom_shell_acknowledged": false
          },
          "pdf": {
            "auto_reload_after_build": false,
            "highlights_sync_location": true,
            "page_layout": "twoUp"
          },
          "diagnostics_consent": {
            "evidence_logging": "granted",
            "debug_logging": "notGranted"
          },
          "project": {
            "restores_last_project": true,
            "autosaves_documents": false,
            "root_file_behavior": "useLastSuccessful"
          }
        }
        """
        let decoded = try decode(PersistedSettings.self, linuxJSON)
        XCTAssertEqual(decoded.editor.fontSize, 18)
        XCTAssertEqual(decoded.editor.tabWidth, 2)
        XCTAssertFalse(decoded.editor.wrapsLines)
        XCTAssertFalse(decoded.editor.insertsSpaces)
        XCTAssertEqual(decoded.build.engine, .xeLaTeX)
        XCTAssertTrue(decoded.build.stopsAfterFirstError)
        XCTAssertEqual(decoded.build.shellExecution, .disabled)
        XCTAssertEqual(decoded.pdf.pageLayout, .twoUp)
        XCTAssertEqual(decoded.diagnosticsConsent.evidenceLogging, .granted)
        XCTAssertEqual(decoded.project.rootFileBehavior, .useLastSuccessful)

        // Encoding back preserves macOS canonical camelCase and {"disabled":{}}.
        let reencoded = try JSONEncoder().encode(decoded)
        let text = String(data: reencoded, encoding: .utf8) ?? ""
        XCTAssertTrue(text.contains("\"disabled\":{}"))
        XCTAssertEqual(try JSONDecoder().decode(PersistedSettings.self, from: reencoded), decoded)
    }

    func testBackupExportImportRoundTripsDataValuedKeysIncludingSSHConnections() throws {
        let settingsData = try JSONEncoder().encode(PersistedSettings(
            editor: try EditorPreferences(fontSize: 16, tabWidth: 2)
        ))
        let sshJSON = #"[{"id":"11111111-1111-1111-1111-111111111111","name":"Lab server","destination":"lab.example.com","user":null}]"#
        let domain: [String: Any] = [
            SettingsBackupCodec.settingsKey: settingsData,
            SettingsBackupCodec.sshConnectionsKey: Data(sshJSON.utf8),
            "pitex.pref.editor.vimMode": true,
            "ai.secretToken": "excluded",
        ]

        let exported = try SettingsBackupCodec.export(domain: domain)
        let plan = try SettingsBackupCodec.prepareImport(exported)

        XCTAssertTrue(plan.skippedKeys.isEmpty)
        XCTAssertNil(plan.values["ai.secretToken"])
        XCTAssertEqual(plan.values["pitex.pref.editor.vimMode"] as? Bool, true)
        XCTAssertNotNil(plan.values[SettingsBackupCodec.settingsKey] as? Data)
        let importedSSH = try XCTUnwrap(plan.values[SettingsBackupCodec.sshConnectionsKey] as? Data)
        let decodedSSH = try JSONSerialization.jsonObject(with: importedSSH) as? [[String: Any]]
        XCTAssertEqual(decodedSSH?.count, 1)
        XCTAssertEqual(decodedSSH?.first?["name"] as? String, "Lab server")
    }

    func testBackupImportSkipsUnrecognizedForeignSettingsBlobWithoutRejectingPortableKeys() throws {
        let foreignBackup = """
        {
          "format": "pitex-settings",
          "version": 1,
          "preferences": {
            "dev.pitex.settings": {"future_schema_v99": true},
            "pitex.pref.editor.vimMode": true,
            "pitex.pref.editor.autoSave": true
          }
        }
        """
        let plan = try SettingsBackupCodec.prepareImport(Data(foreignBackup.utf8))
        XCTAssertEqual(plan.skippedKeys, [SettingsBackupCodec.settingsKey])
        XCTAssertNil(plan.values[SettingsBackupCodec.settingsKey])
        XCTAssertEqual(plan.values["pitex.pref.editor.vimMode"] as? Bool, true)
        XCTAssertEqual(plan.values["pitex.pref.editor.autoSave"] as? Bool, true)
    }

    func testBackupImportRejectsNestedNullsBeforeWriting() {
        let payloads = [
            #"{"preferences":{"pitex.pref.example":[null]}}"#,
            #"{"preferences":{"pitex.pref.example":{"nested":[1,null]}}}"#,
            #"{"preferences":{"pitex.pref.editor.vimMode":true,"pitex.pref.bad":[null]}}"#,
        ]
        for payload in payloads {
            XCTAssertThrowsError(try SettingsBackupCodec.prepareImport(Data(payload.utf8))) { error in
                guard case SettingsBackupError.invalidPreferenceValue = error else {
                    return XCTFail("Expected invalidPreferenceValue, got \(error)")
                }
            }
        }
    }

    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        try JSONDecoder().decode(type, from: Data(json.utf8))
    }
}
