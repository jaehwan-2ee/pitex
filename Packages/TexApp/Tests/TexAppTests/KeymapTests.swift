import EditorMacAdapter
import SettingsFeature
import XCTest

final class KeymapTests: XCTestCase {
    private func shortcut(_ text: String) -> KeyShortcut { KeyShortcut(text)! }

    func testShortcutTextRoundTripsInCanonicalOrder() {
        XCTAssertEqual(KeyShortcut("shift+cmd+B")?.text, "cmd+shift+b")
        XCTAssertEqual(KeyShortcut("opt+ctrl+cmd+left")?.text, "cmd+ctrl+opt+left")
        XCTAssertEqual(KeyShortcut("cmd++")?.text, "cmd++")
        XCTAssertEqual(KeyShortcut("F8")?.text, "f8")
        XCTAssertEqual(KeyShortcut("cmd+'")?.text, "cmd+'")
    }

    /// Plain typing must never fire a command: only function keys stand alone.
    func testShortcutRejectsMalformedAndUnmodifiedKeys() {
        for text in ["", "b", "shift+b", "cmd+", "cmd+bb", "hyper+b", "cmd+nosuchkey", "garbage"] {
            XCTAssertNil(KeyShortcut(text), text)
        }
    }

    func testShortcutFromKeyPress() {
        XCTAssertEqual(KeyShortcut(modifiers: [.command, .shift], character: "B")?.text, "cmd+shift+b")
        XCTAssertEqual(KeyShortcut(modifiers: [.option, .command], character: "\u{F702}")?.text, "cmd+opt+left")
        XCTAssertEqual(KeyShortcut(modifiers: [], character: "\u{F70B}")?.text, "f8")
        XCTAssertEqual(KeyShortcut(modifiers: [.control], character: "\r")?.text, "ctrl+return")
        XCTAssertNil(KeyShortcut(modifiers: [.shift], character: "a"))
    }

    func testShortcutSymbolsUseMenuOrderAndKeyEquivalent() {
        XCTAssertEqual(shortcut("cmd+shift+b").symbols, "⇧⌘B")
        XCTAssertEqual(shortcut("cmd+ctrl+opt+left").symbols, "⌃⌥⌘←")
        XCTAssertEqual(shortcut("f8").symbols, "F8")
        XCTAssertEqual(shortcut("cmd+left").character, "\u{F702}")
        XCTAssertEqual(shortcut("cmd+,").character, ",")
    }

    func testDefaultsApplyWithoutOverrides() {
        let keymap = Keymap()
        XCTAssertEqual(keymap.shortcut(for: "build"), shortcut("cmd+b"))
        XCTAssertEqual(keymap.shortcut(for: "runcustom"), shortcut("cmd+ctrl+b"))
        XCTAssertFalse(keymap.isOverridden("build"))
        XCTAssertEqual(keymap.overrides, [:])
    }

    func testOverridesReplaceDefaultsAndEmptyUnbinds() {
        let keymap = Keymap(overrides: ["build": "opt+cmd+k", "save": ""])
        XCTAssertEqual(keymap.shortcut(for: "build"), shortcut("cmd+opt+k"))
        XCTAssertNil(keymap.shortcut(for: "save"))
        XCTAssertTrue(keymap.isOverridden("save"))
        XCTAssertEqual(keymap.shortcut(for: "open"), shortcut("cmd+o"))
        XCTAssertEqual(keymap.overrides, ["build": "cmd+opt+k", "save": ""])
    }

    func testUnknownIdsAndUnparsableShortcutsFallBackToDefaults() {
        let keymap = Keymap(overrides: ["nosuchcommand": "cmd+q", "open": "garbage", "close": "w"])
        XCTAssertEqual(keymap.shortcut(for: "open"), shortcut("cmd+o"))
        XCTAssertEqual(keymap.shortcut(for: "close"), shortcut("cmd+w"))
        XCTAssertEqual(keymap.overrides, [:])
    }

    func testAssigningATakenShortcutMovesItAndUnbindsTheHolder() {
        var keymap = Keymap()
        XCTAssertEqual(keymap.assign(shortcut("cmd+b"), to: "save"), ["build"])
        XCTAssertEqual(keymap.shortcut(for: "save"), shortcut("cmd+b"))
        XCTAssertNil(keymap.shortcut(for: "build"))
        XCTAssertEqual(keymap.assign(shortcut("cmd+opt+k"), to: "open"), [])
    }

    func testAssigningTheDefaultBackClearsTheOverride() {
        var keymap = Keymap(overrides: ["build": "cmd+opt+k"])
        keymap.assign(shortcut("cmd+b"), to: "build")
        XCTAssertFalse(keymap.isOverridden("build"))
        XCTAssertEqual(keymap.overrides, [:])
    }

    func testUnbindThenResetRestoresTheDefault() {
        var keymap = Keymap()
        keymap.unbind("find")
        XCTAssertNil(keymap.shortcut(for: "find"))
        XCTAssertEqual(keymap.overrides, ["find": ""])
        XCTAssertEqual(keymap.reset("find"), [])
        XCTAssertEqual(keymap.shortcut(for: "find"), shortcut("cmd+f"))
    }

    func testResetTakesTheDefaultBackFromItsNewHolder() {
        var keymap = Keymap()
        keymap.assign(shortcut("cmd+b"), to: "save")
        XCTAssertEqual(keymap.reset("build"), ["save"])
        XCTAssertEqual(keymap.shortcut(for: "build"), shortcut("cmd+b"))
        XCTAssertNil(keymap.shortcut(for: "save"))
    }

    func testResetAllDropsEveryOverride() {
        var keymap = Keymap(overrides: ["build": "cmd+opt+k", "save": ""])
        keymap.resetAll()
        XCTAssertEqual(keymap, Keymap())
        XCTAssertEqual(keymap.shortcut(for: "save"), shortcut("cmd+s"))
    }

    /// Every default parses, and Reset All never produces a conflict.
    func testCommandIdsAndDefaultsAreUniqueAndValid() {
        let ids = Keymap.commands.map(\.id)
        XCTAssertEqual(Set(ids).count, ids.count)
        let defaults = Keymap.commands.map(\.defaultShortcut)
        XCTAssertFalse(defaults.contains(nil))
        XCTAssertEqual(Set(defaults).count, defaults.count)
    }

    /// A menu shortcut that used to be fixed, such as ⌘L, is a conflict like any other.
    func testBindingAFormerlyFixedMenuShortcutDisplacesItsCommand() {
        var keymap = Keymap()
        XCTAssertEqual(keymap.assign(shortcut("cmd+l"), to: "build"), ["gotoline"])
        XCTAssertNil(keymap.shortcut(for: "gotoline"))
        XCTAssertEqual(keymap.assign(shortcut("cmd+shift+b"), to: "save"), ["command.format_bold"])
    }

    /// Every Format menu entry with a letter has a keymap row under its title.
    func testFormatMenuShortcutsLiveInTheKeymap() {
        let ids = Set(Keymap.commands.map(\.id))
        for command in SurroundCommand.format where command.key != nil {
            XCTAssertTrue(ids.contains(command.title), command.title)
        }
    }

    /// Every E command with a default shortcut lives in `Keymap.commands`.
    func testEveryDefaultShortcutCommandIsInTable() {
        let ids = Set(Keymap.commands.map(\.id))
        for required in ["foldall", "unfoldall", "addnextoccurrence", "selectalloccurrences", "spliteditor",
                         "togglefold", "formatdocument", "gotoline", "gotodefinition", "renamelabel",
                         "focusnextpane", "focuspreviouspane"] {
            XCTAssertTrue(ids.contains(required), "Missing keybinding row for \(required)")
        }
    }
}
