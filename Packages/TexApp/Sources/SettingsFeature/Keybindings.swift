/// A menu shortcut as stored in `pitex.pref.keybindings.macos`: `cmd+shift+b`,
/// modifiers in the order cmd, ctrl, opt, shift, then a lowercase character
/// or a named key (`left`, `return`, `f8`).
public struct KeyShortcut: Hashable, Sendable {
    public struct Modifiers: OptionSet, Hashable, Sendable {
        public let rawValue: Int
        public init(rawValue: Int) { self.rawValue = rawValue }
        public static let command = Self(rawValue: 1)
        public static let control = Self(rawValue: 2)
        public static let option = Self(rawValue: 4)
        public static let shift = Self(rawValue: 8)
    }

    public let modifiers: Modifiers
    public let key: String

    /// Stored name and menu symbol, in storage order.
    private static let modifierNames: [(Modifiers, String, String)] = [
        (.command, "cmd", "⌘"), (.control, "ctrl", "⌃"), (.option, "opt", "⌥"), (.shift, "shift", "⇧"),
    ]
    /// Keys that are not a printable character: stored name, the
    /// NSMenuItem key-equivalent scalar, menu symbol.
    private static let namedKeys: [(name: String, scalar: UInt32, symbol: String)] = {
        var keys: [(name: String, scalar: UInt32, symbol: String)] = [
            ("return", 0x0D, "↩"), ("tab", 0x09, "⇥"), ("space", 0x20, "Space"), ("delete", 0x7F, "⌫"),
            ("escape", 0x1B, "⎋"), ("forwarddelete", 0xF728, "⌦"), ("up", 0xF700, "↑"), ("down", 0xF701, "↓"),
            ("left", 0xF702, "←"), ("right", 0xF703, "→"), ("home", 0xF729, "↖"), ("end", 0xF72B, "↘"),
            ("pageup", 0xF72C, "⇞"), ("pagedown", 0xF72D, "⇟"),
        ]
        keys += (1...20).map { (name: "f\($0)", scalar: 0xF703 + UInt32($0), symbol: "F\($0)") }
        return keys
    }()

    /// Anything but a function key needs ⌘, ⌃ or ⌥, so plain typing never
    /// triggers a command.
    public init?(modifiers: Modifiers, key: String) {
        let normalized: String
        if key.count == 1, let scalar = key.unicodeScalars.first?.value {
            if scalar == 0x19 {
                normalized = "tab"
            } else if let named = Self.namedKeys.first(where: { $0.scalar == scalar }) {
                normalized = named.name
            } else if scalar < 0x20 || scalar == 0x7F || (0xF700...0xF8FF).contains(scalar) {
                return nil
            } else {
                normalized = key.lowercased()
            }
        } else {
            normalized = key.lowercased()
        }
        let function = normalized.count > 1 && normalized.hasPrefix("f") && Int(normalized.dropFirst()) != nil
        guard normalized.count == 1 || Self.namedKeys.contains(where: { $0.name == normalized }),
              function || !modifiers.isDisjoint(with: [.command, .control, .option]) else { return nil }
        self.modifiers = modifiers
        self.key = normalized
    }

    /// A key press; `character` is the key's unmodified character, a
    /// function-key scalar for the special keys.
    public init?(modifiers: Modifiers, character: Character) {
        self.init(modifiers: modifiers, key: String(character))
    }

    /// Parses stored text; nil for anything malformed.
    public init?(_ text: String) {
        // The key itself may be "+": "cmd++".
        let plusKey = text.hasSuffix("+") && (text == "+" || text.hasSuffix("++"))
        var parts = (plusKey ? String(text.dropLast(2)) : text)
            .split(separator: "+", omittingEmptySubsequences: false).map { $0.lowercased() }
        if text == "+" { parts = [] }
        guard let key = plusKey ? "+" : parts.popLast() else { return nil }
        var modifiers: Modifiers = []
        for part in parts {
            guard let modifier = Self.modifierNames.first(where: { $0.1 == part })?.0 else { return nil }
            modifiers.insert(modifier)
        }
        self.init(modifiers: modifiers, key: key)
    }

    public var text: String {
        (Self.modifierNames.filter { modifiers.contains($0.0) }.map(\.1) + [key]).joined(separator: "+")
    }

    /// The menu label, ⌃⌥⇧⌘ order: `⇧⌘B`.
    public var symbols: String {
        let order: [Modifiers] = [.control, .option, .shift, .command]
        let prefix = order.filter(modifiers.contains).compactMap { modifier in
            Self.modifierNames.first { $0.0 == modifier }?.2
        }
        return prefix.joined() + (Self.namedKeys.first { $0.name == key }?.symbol ?? key.uppercased())
    }

    /// The NSMenuItem key equivalent.
    public var character: Character {
        guard let named = Self.namedKeys.first(where: { $0.name == key }),
              let scalar = Unicode.Scalar(named.scalar) else { return Character(key) }
        return Character(scalar)
    }
}

/// One app command the user can rebind; `id` is its GTK action name.
public struct KeyCommand: Sendable {
    public let id: String
    public let titleKey: String
    public let defaultShortcut: KeyShortcut?

    init(_ id: String, _ titleKey: String, _ defaultShortcut: String) {
        self.id = id
        self.titleKey = titleKey
        self.defaultShortcut = KeyShortcut(defaultShortcut)
    }
}

/// The defaults overlaid with the user's overrides (id → shortcut text,
/// `""` = unbound). Linux and Windows keep the same rules in
/// `pitex-shell/src/keybindings.rs`.
public struct Keymap: Equatable, Sendable {
    public static let preferenceKey = "pitex.pref.keybindings.macos"

    /// Every app-menu command with a shortcut, in menu order. A new command
    /// is one row here and one in `keybindings.rs`.
    public static let commands: [KeyCommand] = [
        KeyCommand("newdoc", "command.new", "cmd+n"),
        KeyCommand("open", "command.open", "cmd+o"),
        KeyCommand("quickopen", "command.quick_open", "cmd+p"),
        KeyCommand("pintarget", "command.pin_build_target", "cmd+shift+p"),
        KeyCommand("gotosymbol", "command.go_to_symbol", "cmd+shift+o"),
        KeyCommand("close", "command.close", "cmd+w"),
        KeyCommand("closeproject", "command.close_project", "cmd+shift+w"),
        KeyCommand("nexttab", "command.next_tab", "cmd+shift+]"),
        KeyCommand("previoustab", "command.previous_tab", "cmd+shift+["),
        KeyCommand("reopentab", "command.reopen_closed_tab", "cmd+shift+t"),
        KeyCommand("save", "editor.save", "cmd+s"),
        KeyCommand("saveas", "command.save_as", "cmd+shift+s"),
        KeyCommand("saveall", "command.save_all", "cmd+opt+s"),
        KeyCommand("comment", "command.toggle_comment", "cmd+/"),
        KeyCommand("addnextoccurrence", "command.add_next_occurrence", "cmd+d"),
        KeyCommand("selectalloccurrences", "command.select_all_occurrences", "cmd+shift+l"),
        KeyCommand("sendsel", "command.send_selection_ai", "cmd+shift+a"),
        KeyCommand("build", "command.build", "cmd+b"),
        KeyCommand("cancelbuild", "command.cancel_build", "cmd+."),
        KeyCommand("runcustom", "command.run_custom", "cmd+ctrl+b"),
        KeyCommand("syncforward", "command.sync_forward", "cmd+shift+j"),
        KeyCommand("nextissue", "command.next_issue", "cmd+'"),
        KeyCommand("previousissue", "command.previous_issue", "cmd+shift+'"),
        KeyCommand("exactequation", "command.exact_equation_preview", "cmd+opt+e"),
        KeyCommand("inspector", "command.toggle_inspector", "cmd+opt+p"),
        KeyCommand("bottompanel", "command.toggle_bottom", "cmd+shift+y"),
        KeyCommand("sidebar", "command.toggle_sidebar", "cmd+t"),
        KeyCommand("foldall", "command.fold_all", "cmd+opt+shift+left"),
        KeyCommand("unfoldall", "command.unfold_all", "cmd+opt+shift+right"),
        KeyCommand("spliteditor", "command.split_editor", "cmd+\\"),
        KeyCommand("find", "editor.find", "cmd+f"),
        KeyCommand("projectfind", "command.find_in_project", "cmd+shift+f"),
        KeyCommand("settings", "command.settings", "cmd+,"),
    ]

    /// Menu shortcuts that are not in the table (title key, shortcut): the
    /// Mac menu keeps them, so a binding may not take one.
    public static let fixedShortcuts: [(titleKey: String, shortcut: KeyShortcut)] = [
        ("command.toggle_fold", "cmd+opt+["), ("command.format_document", "opt+shift+f"),
        ("command.go_to_line", "cmd+l"), ("command.go_to_definition", "f12"), ("command.rename_label", "f2"),
        ("command.format_bold", "cmd+shift+b"), ("command.format_italic", "cmd+shift+i"),
        ("command.format_emphasis", "cmd+shift+e"), ("command.format_inline_math", "cmd+shift+m"),
        ("command.focus_next_pane", "f6"), ("command.focus_previous_pane", "shift+f6"),
    ].map { ($0.0, KeyShortcut($0.1)!) }

    /// The title key of the fixed menu command that owns `shortcut`.
    public static func fixedCommand(holding shortcut: KeyShortcut) -> String? {
        fixedShortcuts.first { $0.shortcut == shortcut }?.titleKey
    }

    /// What to persist: only the commands that differ from their defaults.
    public private(set) var overrides: [String: String] = [:]

    /// Overrides for unknown ids, text that does not parse, and overrides
    /// that match the command's default fall back to the defaults.
    public init(overrides: [String: String] = [:]) {
        for (id, text) in overrides {
            guard let command = Self.command(id) else { continue }
            if text.isEmpty {
                if command.defaultShortcut != nil {
                    self.overrides[id] = ""
                }
            } else if let shortcut = KeyShortcut(text), shortcut != command.defaultShortcut {
                self.overrides[id] = shortcut.text
            }
        }
    }

    public func shortcut(for id: String) -> KeyShortcut? {
        guard let text = overrides[id] else { return Self.command(id)?.defaultShortcut }
        return KeyShortcut(text)
    }

    public func isOverridden(_ id: String) -> Bool { overrides[id] != nil }

    /// Binds `shortcut` to `id` alone. Returns the commands that held it;
    /// they become unbound.
    @discardableResult
    public mutating func assign(_ shortcut: KeyShortcut, to id: String) -> [String] {
        let displaced = take(shortcut, keeping: id)
        set(id, shortcut)
        return displaced
    }

    public mutating func unbind(_ id: String) { set(id, nil) }

    /// Restores `id`'s default. Returns the commands that held it; they
    /// become unbound.
    @discardableResult
    public mutating func reset(_ id: String) -> [String] {
        let displaced = Self.command(id)?.defaultShortcut.map { take($0, keeping: id) } ?? []
        overrides[id] = nil
        return displaced
    }

    public mutating func resetAll() { overrides = [:] }

    private static func command(_ id: String) -> KeyCommand? { commands.first { $0.id == id } }

    private mutating func take(_ shortcut: KeyShortcut, keeping id: String) -> [String] {
        let holders = Self.commands.map(\.id).filter { $0 != id && self.shortcut(for: $0) == shortcut }
        for holder in holders { unbind(holder) }
        return holders
    }

    /// An override equal to the default is no override.
    private mutating func set(_ id: String, _ shortcut: KeyShortcut?) {
        overrides[id] = shortcut == Self.command(id)?.defaultShortcut ? nil : shortcut?.text ?? ""
    }
}
