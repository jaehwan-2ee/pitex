import Foundation

public enum SettingsBackupError: LocalizedError, Equatable, Sendable {
    case notASettingsFile
    case invalidPreferenceValue(key: String)

    public var errorDescription: String? {
        switch self {
        case .notASettingsFile:
            "Not a settings file"
        case let .invalidPreferenceValue(key):
            "Invalid value for setting '\(key)' in backup"
        }
    }
}

public struct SettingsBackupImportPlan {
    public let values: [String: Any]
    public let skippedKeys: [String]

    public init(values: [String: Any], skippedKeys: [String]) {
        self.values = values
        self.skippedKeys = skippedKeys
    }
}

/// Pure Foundation codec for settings backup export and import.
/// Shared by `SettingsBackup` in the Mac app and unit tests.
public enum SettingsBackupCodec {
    public static let settingsKey = "dev.pitex.settings"
    public static let sshConnectionsKey = "pitex.pref.ssh.connections"

    /// Preference keys stored as JSON-encoded `Data` in `UserDefaults` on macOS
    /// and exported as embedded JSON arrays/objects so backups stay portable.
    public static let jsonDataKeys: Set<String> = [
        settingsKey,
        sshConnectionsKey,
    ]

    private static let includedPrefixes = [
        "dev.pitex.", "pitex.pref.", "appearance.", "project.", "customShellExecutable",
    ]
    private static let excludedPrefixes = ["ai.", "pitex.pref.workspace."]

    public static func includes(_ key: String) -> Bool {
        includedPrefixes.contains { key.hasPrefix($0) }
            && !excludedPrefixes.contains { key.hasPrefix($0) }
    }

    /// Recursively verifies that `value` can be stored in `UserDefaults`
    /// without raising an Objective-C `NSInvalidArgumentException`.
    /// Rejects `NSNull` at any nesting depth as well as non-property-list types.
    public static func isValidPropertyListValue(_ value: Any) -> Bool {
        if value is NSNull { return false }
        if let array = value as? [Any] {
            return array.allSatisfy { isValidPropertyListValue($0) }
        }
        if let dict = value as? [String: Any] {
            return dict.values.allSatisfy { isValidPropertyListValue($0) }
        }
        if value is String || value is Data || value is Date || value is Bool || value is Int || value is Double || value is NSNumber {
            if let number = value as? Double, !number.isFinite { return false }
            return PropertyListSerialization.propertyList(value, isValidFor: .binary)
        }
        return false
    }

    /// Exports filtered keys from a `UserDefaults` domain dictionary into the
    /// portable `{format, version, preferences}` JSON envelope.
    public static func export(domain: [String: Any]) throws -> Data {
        var preferences: [String: Any] = [:]
        for (key, value) in domain where includes(key) {
            if let data = value as? Data,
               let object = try? JSONSerialization.jsonObject(with: data) {
                preferences[key] = object
            } else if JSONSerialization.isValidJSONObject([key: value]) {
                preferences[key] = value
            }
        }
        return try JSONSerialization.data(
            withJSONObject: [
                "format": "pitex-settings",
                "version": 1,
                "preferences": preferences,
            ],
            options: [.prettyPrinted, .sortedKeys]
        )
    }

    /// Validates and prepares every included key from a backup file before any
    /// key is written to `UserDefaults`.
    ///
    /// - `dev.pitex.settings`: decoded via `PersistedSettings` (accepting both
    ///   macOS camelCase and Linux/Windows snake_case schemas) and re-encoded
    ///   as canonical JSON `Data`. If the blob is from an unrecognized schema,
    ///   only that key is skipped and reported in `skippedKeys`.
    /// - Other `jsonDataKeys` (such as `pitex.pref.ssh.connections`): serialized
    ///   back to JSON `Data` so `UserDefaults.data(forKey:)` reads them intact.
    /// - All other keys: validated recursively as property-list values so nested
    ///   `null`s or non-plist values return a normal Swift error instead of
    ///   crashing `UserDefaults.set`.
    public static func prepareImport(
        _ data: Data,
        jsonDataKeys: Set<String> = Self.jsonDataKeys,
        validateJSONData: ((String, Data) -> Bool)? = nil
    ) throws -> SettingsBackupImportPlan {
        let object = try JSONSerialization.jsonObject(with: data)
        guard let root = object as? [String: Any] else {
            throw SettingsBackupError.notASettingsFile
        }
        let preferences = (root["preferences"] as? [String: Any]) ?? root

        var values: [String: Any] = [:]
        var skippedKeys: [String] = []

        for (key, value) in preferences.sorted(by: { $0.key < $1.key }) where includes(key) {
            if value is NSNull { continue }

            if key == settingsKey {
                guard value is [String: Any],
                      JSONSerialization.isValidJSONObject(value),
                      let rawBlob = try? JSONSerialization.data(withJSONObject: value),
                      let decoded = try? JSONDecoder().decode(PersistedSettings.self, from: rawBlob),
                      let canonical = try? JSONEncoder().encode(decoded) else {
                    skippedKeys.append(key)
                    continue
                }
                values[key] = canonical
                continue
            }

            if jsonDataKeys.contains(key) {
                guard JSONSerialization.isValidJSONObject(value),
                      let encoded = try? JSONSerialization.data(withJSONObject: value) else {
                    throw SettingsBackupError.invalidPreferenceValue(key: key)
                }
                if let validateJSONData, !validateJSONData(key, encoded) {
                    throw SettingsBackupError.invalidPreferenceValue(key: key)
                }
                values[key] = encoded
                continue
            }

            guard isValidPropertyListValue(value) else {
                throw SettingsBackupError.invalidPreferenceValue(key: key)
            }
            values[key] = value
        }

        return SettingsBackupImportPlan(values: values, skippedKeys: skippedKeys)
    }
}
