import EditorFeature
import Foundation
import XCTest

/// Drives `VimState` like the Mac text view does: `|` marks the caret,
/// `[`…`]` a selection; insert-mode keys type into the text.
private struct Harness {
    var text: String
    var selection: NSRange
    var state = VimState()
    var commands: [VimCommand] = []
    var refusals = 0
    let register: VimRegister

    init(_ marked: String, register: VimRegister = VimRegister()) {
        self.register = register
        var plain = ""
        var start = 0, end = 0
        for character in marked {
            switch character {
            case "|": start = (plain as NSString).length; end = start
            case "[": start = (plain as NSString).length
            case "]": end = (plain as NSString).length
            default: plain.append(character)
            }
        }
        text = plain
        selection = NSRange(location: start, length: max(end - start, 0))
    }

    var rendered: String {
        let ns = text as NSString
        guard selection.length == 0 else {
            return (ns.replacingCharacters(in: NSRange(location: NSMaxRange(selection), length: 0), with: "]") as NSString)
                .replacingCharacters(in: NSRange(location: selection.location, length: 0), with: "[")
        }
        return ns.replacingCharacters(in: NSRange(location: selection.location, length: 0), with: "|")
    }

    mutating func type(_ keys: String) {
        var rest = Substring(keys)
        while let first = rest.first {
            let named: [(String, VimKey)] = [("<Esc>", .escape), ("<CR>", .enter), ("<BS>", .backspace), ("<C-r>", .redo), ("<Tab>", .other)]
            if let (token, key) = named.first(where: { rest.hasPrefix($0.0) }) {
                press(key)
                rest = rest.dropFirst(token.count)
            } else {
                press(.character(first))
                rest = rest.dropFirst()
            }
        }
    }

    mutating func press(_ key: VimKey) {
        let outcome = state.handle(key, text: text as NSString, selection: selection, register: register)
        if outcome.passThrough {
            guard case .character(let character) = key else { return }
            text = (text as NSString).replacingCharacters(in: selection, with: String(character))
            selection = NSRange(location: selection.location + String(character).utf16.count, length: 0)
            return
        }
        if let edit = outcome.edit {
            text = (text as NSString).replacingCharacters(in: edit.range, with: edit.replacement)
        }
        selection = outcome.selection
        if let command = outcome.command { commands.append(command) }
        if outcome.refused { refusals += 1 }
    }
}

private func vim(_ marked: String, _ keys: String) -> String {
    var harness = Harness(marked)
    harness.type(keys)
    return harness.rendered
}

final class VimEngineTests: XCTestCase {
    func testCharacterAndLineMotions() {
        XCTAssertEqual(vim("hello |world", "h"), "hello| world")
        XCTAssertEqual(vim("|abcd", "3l"), "abc|d")
        XCTAssertEqual(vim("ab|c", "l"), "ab|c")
        XCTAssertEqual(vim("ab|c\nd", "h0"), "|abc\nd")
        XCTAssertEqual(vim("  foo b|ar", "^"), "  |foo bar")
        XCTAssertEqual(vim("  foo b|ar", "0"), "|  foo bar")
        XCTAssertEqual(vim("  f|oo bar\nx", "$"), "  foo ba|r\nx")
    }

    func testVerticalMotionsKeepTheColumnAndTakeCounts() {
        XCTAssertEqual(vim("ab|c\nde\nfgh", "j"), "abc\nd|e\nfgh")
        XCTAssertEqual(vim("ab|c\nde\nfgh", "jj"), "abc\nde\nfg|h")
        XCTAssertEqual(vim("ab|c\nde\nfgh", "2j"), "abc\nde\nfg|h")
        XCTAssertEqual(vim("ab|c\nde\nfgh", "9j"), "abc\nde\nfg|h")
        XCTAssertEqual(vim("abc\nde\nfg|h", "2k"), "ab|c\nde\nfgh")
        XCTAssertEqual(vim("a|bc\n\nxyz", "jj"), "abc\n\nx|yz")
        XCTAssertEqual(vim("a|bc\nlonger", "$j"), "abc\nlonge|r")
    }

    func testAClickBetweenVerticalMotionsResetsTheColumn() {
        var harness = Harness("abcdef|gh\nx\nabcdefgh\nabcdefgh")
        harness.type("j")
        harness.selection = NSRange(location: ("abcdefgh\nx\na" as NSString).length, length: 0)
        harness.type("j")
        XCTAssertEqual(harness.rendered, "abcdefgh\nx\nabcdefgh\na|bcdefgh")
    }

    func testWordMotions() {
        XCTAssertEqual(vim("|foo.bar baz", "w"), "foo|.bar baz")
        XCTAssertEqual(vim("|foo.bar baz", "3w"), "foo.bar |baz")
        XCTAssertEqual(vim("|foo\n  bar", "w"), "foo\n  |bar")
        XCTAssertEqual(vim("|foo\n\nbar", "w"), "foo\n|\nbar")
        XCTAssertEqual(vim("foo b|ar", "w"), "foo ba|r")
        XCTAssertEqual(vim("foo bar ba|z", "b"), "foo bar |baz")
        XCTAssertEqual(vim("foo bar ba|z", "2b"), "foo |bar baz")
        XCTAssertEqual(vim("foo\n|bar", "b"), "|foo\nbar")
        XCTAssertEqual(vim("|foo bar", "e"), "fo|o bar")
        XCTAssertEqual(vim("|foo bar", "ee"), "foo ba|r")
        XCTAssertEqual(vim("fo|o\nbar", "e"), "foo\nba|r")
    }

    func testFileMotionsGoToFirstNonBlank() {
        XCTAssertEqual(vim("a\n  b\nc|d", "gg"), "|a\n  b\ncd")
        XCTAssertEqual(vim("|a\n  b\ncd", "G"), "a\n  b\n|cd")
        XCTAssertEqual(vim("|a\n  b\ncd", "2G"), "a\n  |b\ncd")
        XCTAssertEqual(vim("a\n  b\nc|d", "2gg"), "a\n  |b\ncd")
    }

    func testDeleteWithMotionsAndCounts() {
        XCTAssertEqual(vim("foo |bar baz", "dw"), "foo |baz")
        XCTAssertEqual(vim("|a b c d", "3dw"), "|d")
        XCTAssertEqual(vim("|a b c d e f g", "2d3w"), "|g")
        XCTAssertEqual(vim("foo |bar\nbaz", "dw"), "foo| \nbaz")
        XCTAssertEqual(vim("foo\n|\nbar", "dw"), "foo\n|bar")
        XCTAssertEqual(vim("|foo bar", "de"), "| bar")
        XCTAssertEqual(vim("foo ba|r", "db"), "foo |r")
        // An exclusive motion ending in column 0 stops at the previous line's
        // end, and turns linewise when it starts in the indent.
        XCTAssertEqual(vim("x foo\n|bar", "db"), "x| \nbar")
        XCTAssertEqual(vim("  foo\n|bar", "dbp"), "bar\n  |foo")
        XCTAssertEqual(vim("foo b|ar", "d0"), "|ar")
        XCTAssertEqual(vim("  foo b|ar", "d^"), "  |ar")
        XCTAssertEqual(vim("fo|o bar", "d$"), "f|o")
        XCTAssertEqual(vim("ab|c", "dh"), "a|c")
        XCTAssertEqual(vim("a|bc", "dl"), "a|c")
        XCTAssertEqual(vim("|a\nb\nc", "dj"), "|c")
        XCTAssertEqual(vim("|a\nb", "dk"), "|a\nb")
        XCTAssertEqual(vim("a\n|b\nc", "dG"), "|a")
        XCTAssertEqual(vim("a\n|b\nc", "dgg"), "|c")
    }

    func testDeleteLines() {
        XCTAssertEqual(vim("a\n|b\nc", "dd"), "a\n|c")
        XCTAssertEqual(vim("a\nb|b\n  c", "dd"), "a\n  |c")
        XCTAssertEqual(vim("a\n  |b", "dd"), "|a")
        XCTAssertEqual(vim("x\n  a\n|b", "dd"), "x\n  |a")
        XCTAssertEqual(vim("a|bc", "dd"), "|")
        XCTAssertEqual(vim("|a\nb\nc", "2dd"), "|c")
        XCTAssertEqual(vim("a\n|b\nc", "3dd"), "|a")
        XCTAssertEqual(vim("a\n|b", "2dd"), "a\n|b")
    }

    func testChangeWordDiffersFromChangeToEnd() {
        var change = Harness("fo|o bar")
        change.type("cw")
        XCTAssertEqual(change.rendered, "fo| bar")
        XCTAssertEqual(change.state.mode, .insert)
        XCTAssertEqual(vim("fo|o bar", "ce"), "fo|")
        XCTAssertEqual(vim("|foo bar", "cwX<Esc>"), "|X bar")
        XCTAssertEqual(vim("foo|  bar", "cw"), "foo|bar")
        XCTAssertEqual(vim("foo|  bar", "ce"), "foo|")
        XCTAssertEqual(vim("|a b c", "2cw"), "| c")
    }

    func testChangeLinesAndToLineEnd() {
        var lines = Harness("a\n  |b c\nd")
        lines.type("cc")
        XCTAssertEqual(lines.rendered, "a\n|\nd")
        XCTAssertEqual(lines.state.mode, .insert)
        XCTAssertEqual(vim("fo|o bar", "CX<Esc>"), "fo|X")
        XCTAssertEqual(vim("fo|o bar\nbaz", "D"), "f|o\nbaz")
        XCTAssertEqual(vim("a|bc\ndef\nghi", "2D"), "|a\nghi")
    }

    func testYankLeavesTextAndPutsCharwiseOrLinewise() {
        XCTAssertEqual(vim("|ab", "xp"), "b|a")
        XCTAssertEqual(vim("a|b", "xP"), "|ba")
        XCTAssertEqual(vim("|a", "yl3p"), "aaa|a")
        XCTAssertEqual(vim("foo |bar", "yb"), "|foo bar")
        XCTAssertEqual(vim("foo |bar", "ywP"), "foo ba|rbar")
        XCTAssertEqual(vim("|a\nb", "yyp"), "a\n|a\nb")
        XCTAssertEqual(vim("a\n|b", "yyP"), "a\n|b\nb")
        XCTAssertEqual(vim("a\n|b", "yyp"), "a\nb\n|b")
        XCTAssertEqual(vim("  |a\nb", "yyjp"), "  a\nb\n  |a")
        XCTAssertEqual(vim("|a\nb", "yj2P"), "|a\nb\na\nb\na\nb")
        XCTAssertEqual(vim("a\n|b\nc", "ddp"), "a\nc\n|b")
        XCTAssertEqual(vim("|ab", "p"), "|ab")
    }

    /// MAC-18: a counted put or replace that would grow the text past the
    /// limit is refused before the copies are built, and leaves the text alone.
    func testCountedPutAndReplaceStayWithinTheTextLimit() {
        let line = String(repeating: "x", count: 256 * 1024)
        var harness = Harness("|" + line)
        harness.state.maxTextBytes = 1024 * 1024
        harness.type("yy2048p")
        XCTAssertEqual(harness.refusals, 1)
        XCTAssertEqual(harness.text, line)
        XCTAssertEqual(harness.state.mode, .normal)
        harness.type("2p")
        XCTAssertEqual(harness.refusals, 1)
        XCTAssertEqual(harness.text, Array(repeating: line, count: 3).joined(separator: "\n"))
        harness.type("p")
        XCTAssertEqual(harness.refusals, 2)

        // The shipped limit: 99,999 copies of a 1 MiB line would need ~100 GB.
        var huge = Harness("|" + String(repeating: "y", count: 1024 * 1024))
        huge.type("yy99999p")
        XCTAssertEqual(huge.refusals, 1)
        XCTAssertEqual((huge.text as NSString).length, 1024 * 1024)
        huge.type("ylp")
        XCTAssertEqual((huge.text as NSString).length, 1024 * 1024 + 1)

        // Charwise put and a replace that widens each character count UTF-8 bytes.
        var small = Harness("|abc")
        small.state.maxTextBytes = 7
        small.type("yl5p")
        XCTAssertEqual(small.refusals, 1)
        small.type("3r\u{D55C}")
        XCTAssertEqual(small.refusals, 2)
        XCTAssertEqual(small.rendered, "|abc")
        small.type("r\u{D55C}")
        XCTAssertEqual(small.rendered, "|\u{D55C}bc")
    }

    func testDeleteCharacters() {
        XCTAssertEqual(vim("a|bc", "x"), "a|c")
        XCTAssertEqual(vim("ab|c", "x"), "a|b")
        XCTAssertEqual(vim("|abcd", "3x"), "|d")
        XCTAssertEqual(vim("ab|cd\ne", "5x"), "a|b\ne")
        XCTAssertEqual(vim("a\n|\nb", "x"), "a\n|\nb")
    }

    func testJoinLines() {
        XCTAssertEqual(vim("f|oo\n  bar", "J"), "foo| bar")
        XCTAssertEqual(vim("|a\nb\nc", "3J"), "a b| c")
        XCTAssertEqual(vim("|f(\n)", "J"), "f(|)")
        XCTAssertEqual(vim("|foo \nbar", "J"), "foo |bar")
        XCTAssertEqual(vim("|foo\n\nbar", "J"), "fo|o\nbar")
        XCTAssertEqual(vim("a\n|b", "J"), "a\n|b")
        XCTAssertEqual(vim("|a\nb", "5J"), "a| b")
    }

    func testReplaceCharacters() {
        XCTAssertEqual(vim("|abc", "rx"), "|xbc")
        XCTAssertEqual(vim("|abc", "3rx"), "xx|x")
        XCTAssertEqual(vim("|abc", "4rx"), "|abc")
        XCTAssertEqual(vim("|abc", "r<Esc>"), "|abc")
    }

    func testInsertCommands() {
        XCTAssertEqual(vim("a|b", "iX<Esc>"), "a|Xb")
        XCTAssertEqual(vim("a|b", "aX<Esc>"), "ab|X")
        XCTAssertEqual(vim("|", "aX<Esc>"), "|X")
        XCTAssertEqual(vim("  fo|o", "IX<Esc>"), "  |Xfoo")
        XCTAssertEqual(vim("f|oo\nb", "AX<Esc>"), "foo|X\nb")
        XCTAssertEqual(vim("  fo|o\nbar", "oX<Esc>"), "  foo\n  |X\nbar")
        XCTAssertEqual(vim("  fo|o", "OX<Esc>"), "  |X\n  foo")
        XCTAssertEqual(vim("|ab", "i<Esc>"), "|ab")
    }

    func testInsertModePassesKeysThroughUntilEscape() {
        var harness = Harness("|ab")
        harness.type("i")
        XCTAssertEqual(harness.state.mode, .insert)
        for key: VimKey in [.character("d"), .enter, .backspace, .other, .redo] {
            XCTAssertTrue(harness.state.handle(key, text: harness.text as NSString, selection: harness.selection).passThrough)
        }
        harness.press(.escape)
        XCTAssertEqual(harness.state.mode, .normal)
    }

    func testNormalModeNeverInsertsTypedText() {
        for keys in ["z", "Q", "<CR>", "<BS>", "<Tab>", "!", "가"] {
            var harness = Harness("a|bc")
            harness.type(keys)
            XCTAssertEqual(harness.text, "abc", keys)
            XCTAssertEqual(harness.state.mode, .normal, keys)
        }
    }

    func testVisualCharacterwise() {
        var select = Harness("|abcd")
        select.type("vl")
        XCTAssertEqual(select.rendered, "[ab]cd")
        XCTAssertEqual(select.state.status, "VISUAL")
        XCTAssertEqual(vim("|abcd", "vlld"), "|d")
        XCTAssertEqual(vim("a|bc\ndef", "vjd"), "a|f")
        XCTAssertEqual(vim("|abc def", "veyP"), "ab|cabc def")
        XCTAssertEqual(vim("a|bcd", "vlcX<Esc>"), "a|Xd")
        XCTAssertEqual(vim("a\n|\nb", "vd"), "a\n|b")
        XCTAssertEqual(vim("a|bcd", "vl<Esc>"), "ab|cd")
        XCTAssertEqual(vim("a|bcd", "vlv"), "ab|cd")
        XCTAssertEqual(vim("ab|cd", "vhx"), "a|d")
    }

    /// R12M-52: `d` over several lines takes them whole when it would leave
    /// only blanks (`:help o_v`), and a selection that moves to a shorter line
    /// ends on its line break. Texts, registers and carets are Vim 9.1's.
    func testDeleteAcrossLinesMatchesVim() {
        for (marked, keys, expected, register, linewise) in [
            ("|alpha beta\ngamma\nomega", "2D", "|omega", "alpha beta\ngamma\n", true),
            ("  |alpha\n  beta  \nomega", "d2$", "|omega", "  alpha\n  beta  \n", true),
            ("|alpha\nbeta\ngamma\nomega", "d3e", "|omega", "alpha\nbeta\ngamma\n", true),
            ("|alpha\nbeta  \nomega", "d2w", "|omega", "alpha\nbeta  \n", true),
            ("|alpha\nbeta", "2D", "|", "alpha\nbeta\n", true),
            ("|alpha\n\nomega", "d2$", "|omega", "alpha\n\n", true),
            // Text before or after the motion, a change, a yank or a selection keeps it charwise.
            ("al|pha\nbeta\nomega", "2D", "a|l\nomega", "pha\nbeta", false),
            ("al|pha\n\nomega", "d2$", "a|l\nomega", "pha\n", false),
            ("|alpha\nbeta x\nomega", "d2e", "| x\nomega", "alpha\nbeta", false),
            ("a\nbeta\n |gamma\nomega", "d2b", "|gamma\nomega", "a\nbeta\n ", false),
            ("|alpha\nbeta\nomega", "2Cz<Esc>", "|z\nomega", "alpha\nbeta", false),
            ("al|pha\n\nomega", "c2$z<Esc>", "al|z\nomega", "pha\n", false),
            ("al|pha\n\nomega", "y2$", "al|pha\n\nomega", "pha\n", false),
            ("|alpha\nbeta\nomega", "v2$hd", "|\nomega", "alpha\nbeta", false),
            ("abcde|fgh\nab\nxyz", "vjd", "abcde|xyz", "fgh\nab\n", false),
            ("ab\nabcde|fgh\nxyz", "vkd", "ab|gh\nxyz", "\nabcdef", false),
            ("long li|ne\nend\nlast", "vjy", "long li|ne\nend\nlast", "ne\nend\n", false),
            ("abcd|ef\nab\nabcdef", "vjjd", "abcd|f", "ef\nab\nabcde", false),
            ("abcd|ef\nab\nabcdef", "vjcz<Esc>", "abcd|zabcdef", "ef\nab\n", false),
            ("alph|a beta\nab\nxyz", "vjhd", "alp|h\nxyz", "a beta\nab", false),
        ] {
            var harness = Harness(marked)
            harness.type(keys)
            XCTAssertEqual(harness.rendered, expected, "\(keys) in \(marked)")
            XCTAssertEqual(harness.state.register, register, "\(keys) in \(marked)")
            XCTAssertEqual(harness.state.registerIsLinewise, linewise, "\(keys) in \(marked)")
        }
    }

    func testVisualLinewise() {
        var select = Harness("a\n|b\nc")
        select.type("V")
        XCTAssertEqual(select.rendered, "a\n[b\n]c")
        XCTAssertEqual(select.state.status, "VISUAL LINE")
        XCTAssertEqual(vim("a\n|b\nc", "Vd"), "a\n|c")
        XCTAssertEqual(vim("|a\nb\nc", "Vjd"), "|c")
        XCTAssertEqual(vim("|a\nb", "VyP"), "|a\na\nb")
        XCTAssertEqual(vim("a|b\nc", "vVd"), "|c")
        XCTAssertEqual(vim("a|bc\nd", "Vvd"), "a|c\nd")
        XCTAssertEqual(vim("|a\nb\nc", "VjJ"), "a| b\nc")
    }

    func testMouseSelectionInNormalModeActsLikeVisual() {
        var harness = Harness("a[bc]d")
        harness.type("d")
        XCTAssertEqual(harness.rendered, "a|d")
    }

    func testUndoAndRedoCommandsCarryTheirCount() {
        var harness = Harness("|ab")
        harness.type("u3u<C-r>")
        XCTAssertEqual(harness.commands, [.undo(1), .undo(3), .redo(1)])
    }

    func testExCommands() {
        var save = Harness("|a")
        save.type(":w<CR>:q<CR>:wq<CR>:x<CR>:q!<CR>")
        XCTAssertEqual(save.commands, [.save, .close, .saveAndClose, .saveAndClose, .forceClose])

        let twenty = (1...20).map { "  line \($0)" }.joined(separator: "\n")
        var jump = Harness("|" + twenty)
        jump.type(":12<CR>")
        let lineStart = (twenty as NSString).range(of: "  line 12").location
        XCTAssertEqual(jump.selection, NSRange(location: lineStart + 2, length: 0))
        jump.type(":99<CR>")
        XCTAssertEqual(jump.selection.location, (twenty as NSString).range(of: "  line 20").location + 2)

        var typing = Harness("|a")
        typing.type(":wq")
        XCTAssertEqual(typing.state.status, ":wq")
        typing.type("<BS><BS><BS><BS>")
        XCTAssertEqual(typing.state.status, "NORMAL")
        typing.type(":zz<CR>:w<Esc>")
        XCTAssertEqual(typing.commands, [])
        XCTAssertEqual(typing.text, "a")
    }

    func testStatusShowsModeAndPendingKeys() {
        var harness = Harness("|a b c")
        XCTAssertEqual(harness.state.status, "NORMAL")
        harness.type("2d")
        XCTAssertEqual(harness.state.status, "NORMAL  2d")
        harness.type("w")
        XCTAssertEqual(harness.state.status, "NORMAL")
        harness.type("i")
        XCTAssertEqual(harness.state.status, "INSERT")
    }

    func testKoreanAndSurrogatePairsMoveByCharacter() {
        XCTAssertEqual(vim("|안녕 세상", "w"), "안녕 |세상")
        XCTAssertEqual(vim("|안녕 세상", "e"), "안|녕 세상")
        XCTAssertEqual(vim("|안녕 세상", "dw"), "|세상")
        XCTAssertEqual(vim("|안녕 세상", "x"), "|녕 세상")
        XCTAssertEqual(vim("|가나", "r다"), "|다나")
        XCTAssertEqual(vim("|😀a", "l"), "😀|a")
        XCTAssertEqual(vim("|😀a", "x"), "|a")
        XCTAssertEqual(vim("a|😀", "aX<Esc>"), "a😀|X")
    }

    /// R18M-21: a word ends where the script changes. The classes are Vim 9.1's `charclass()`,
    /// so Jamo, bopomofo, halfwidth kana and fullwidth letters stay with Latin.
    func testWordsEndWhereVimsCharacterClassChanges() {
        XCTAssertEqual(vim("|PDF를 만든다", "cwX<Esc>"), "|X를 만든다")
        XCTAssertEqual(vim("|LaTeX는 좋다", "dw"), "|는 좋다")
        XCTAssertEqual(vim("|東京へ行く", "w"), "東京|へ行く")
        XCTAssertEqual(vim("|東京へ行く", "3e"), "東京へ|行く")
        XCTAssertEqual(vim("東京へ行|く", "2b"), "東京|へ行く")
        XCTAssertEqual(vim("|catカタカナ", "de"), "|カタカナ")
        XCTAssertEqual(vim("|A\u{1100}\u{1161}", "dw"), "|")

        let classes: [(name: String, characters: [String])] = [
            ("word", ["A", "3", "_", "é", "\u{3131}", "\u{3105}", "\u{FF71}", "Ａ", "３"]),
            ("punctuation", ["-", "！", "、", "「", "々", "〇"]),
            ("syllable", ["가", "힣"]),
            ("hiragana", ["の", "ん"]),
            ("katakana", ["カ", "ー", "・"]),
            ("Han", ["漢", "㎞", "\u{F900}", "\u{20000}"]),
        ]
        let all = classes.flatMap { entry in entry.characters.map { (entry.name, $0) } }
        for (firstClass, first) in all {
            for (secondClass, second) in all {
                let pair = first + second
                let split = firstClass != secondClass
                XCTAssertEqual(vim("|\(pair)", "dw"), split ? "|\(second)" : "|", pair)
                XCTAssertEqual(vim("|\(pair)", "cwX<Esc>"), split ? "|X\(second)" : "|X", pair)
                XCTAssertEqual(vim("|\(pair) z", "w"), split ? "\(first)|\(second) z" : "\(pair) |z", pair)
                XCTAssertEqual(vim("\(pair) |z", "b"), split ? "\(first)|\(second) z" : "|\(pair) z", pair)
                XCTAssertEqual(vim("|\(first)\(pair)", "e"), split ? "\(first)|\(pair)" : "\(first)\(first)|\(second)", pair)
            }
        }
    }

    /// R18M-22: one register serves a workspace's editors, also one mounted after the yank;
    /// modes, pending keys and another workspace's register stay apart.
    func testEditorsOfAWorkspaceShareTheRegisterOnly() {
        let shared = VimRegister()
        var left = Harness("|alpha\nbeta", register: shared)
        var right = Harness("|one two", register: shared)
        left.type("yy")
        right.type("p")
        XCTAssertEqual(right.rendered, "one two\n|alpha")
        right.type("ggdw")
        left.type("P")
        XCTAssertEqual(left.rendered, "one| alpha\nbeta")
        left.type("jdd")
        var remounted = Harness("|x", register: shared)
        remounted.type("P")
        XCTAssertEqual(remounted.rendered, "|beta\nx")
        left.type("yl")
        right.type("p")
        XCTAssertEqual(right.rendered, "t|owo\nalpha")

        left.type("v")
        right.type("2d")
        XCTAssertEqual(left.state.status, "VISUAL")
        XCTAssertEqual(right.state.status, "NORMAL  2d")
        XCTAssertEqual(remounted.state.status, "NORMAL")

        var elsewhere = Harness("|x", register: VimRegister())
        elsewhere.type("p")
        XCTAssertEqual(elsewhere.rendered, "|x")
    }

    /// R18M-22: text yanked in a file with other line breaks takes this file's, as in Vim.
    func testPutUsesTheFilesOwnLineBreaks() {
        for (from, to) in [("\r\n", "\n"), ("\n", "\r\n"), ("\r", "\n"), ("\n", "\r")] {
            let shared = VimRegister()
            var source = Harness("|a\(from)b\(from)c", register: shared)
            source.type("2yy")
            var target = Harness("|x\(to)y", register: shared)
            target.type("p")
            XCTAssertEqual(Array(target.text.utf16), Array("x\(to)a\(to)b\(to)y".utf16))
            source.type("vjy")
            target.type("P")
            XCTAssertEqual(Array(target.text.utf16), Array("x\(to)a\(to)ba\(to)b\(to)y".utf16))
        }
    }

    func testCRLFLinesKeepTheirTerminatorWhole() {
        XCTAssertEqual(vim("|abc\r\ndef", "J"), "abc| def")
        XCTAssertEqual(vim("|abc\r\ndef", "jdd"), "|abc")
        XCTAssertEqual(vim("|abc\r\ndef", "D"), "|\r\ndef")
        XCTAssertEqual(vim("|abc\r\ndef", "$x"), "a|b\r\ndef")
        XCTAssertEqual(vim("|abc\r\ndef", "AX<Esc>"), "abc|X\r\ndef")
        XCTAssertEqual(vim("|abc\r\ndef", "oX<Esc>"), "abc\r\n|X\r\ndef")
        XCTAssertEqual(vim("abc\r\n|def", "yyp"), "abc\r\ndef\r\n|def")

        var harness = Harness("|abc\r\ndef")
        harness.type("A")
        XCTAssertEqual(harness.selection, NSRange(location: 3, length: 0))
        harness.type("<Esc>jdd")
        XCTAssertEqual(Array(harness.text.utf8), Array("abc".utf8))
    }

    /// Every command treats "\r\n" exactly as it treats "\n": the result is the
    /// LF result with each terminator written back as "\r\n".
    func testCRLFTextBehavesLikeLFText() {
        let crlf = { (text: String) in text.replacingOccurrences(of: "\n", with: "\r\n") }
        let texts = ["|abc\ndef", "abc\n|def", "a|bc\n  def\nghi", "abc\ndef\n|", "|\n\nx", "ab|c\ndef\n", "x\n  a\n|b"]
        let commands = ["J", "3J", "dd", "2dd", "jdd", "kdd", "yyp", "yyP", "ddp", "yjP", "D", "C!<Esc>", "x", "$x", "3x",
                        "AX<Esc>", "aX<Esc>", "oX<Esc>", "OX<Esc>", "IX<Esc>", "w", "e", "b", "2w", "3e", "2b", "dw", "d2w",
                        "cwZ<Esc>", "de", "db", "j", "k", "jj", "$", "j$", "0", "^", "G", "gg", "l", "3l", "h",
                        "dj", "dk", "dG", "dgg", "d$", "Vd", "Vjd", "vjd", "v$d", "vjJ", "Vjy", "v$y$p", "r!", ":2<CR>"]
        for text in texts {
            for keys in commands {
                XCTAssertEqual(vim(crlf(text), keys), crlf(vim(text, keys)), "\(text.debugDescription) \(keys)")
            }
        }
    }

    func testLoneCarriageReturnActsAsLineEnd() {
        XCTAssertEqual(vim("|one\rtwo\rthree\r", "dd"), "|two\rthree\r")
        XCTAssertEqual(vim("one\r\n|two\rthree\r\nfour\r\n", "dd"), "one\r\n|three\r\nfour\r\n")
        XCTAssertEqual(vim("|one\rtwo\rthree\r", ":3<CR>"), "one\rtwo\r|three\r")
        XCTAssertEqual(vim("|one\rtwo\r", "j"), "one\r|two\r")
    }

    func testVerticalMotionAlignsByDisplayColumnAcrossWideGlyphsAndTabs() {
        XCTAssertEqual(vim("한|x\nabc", "jx"), "한x\na|b")
        XCTAssertEqual(vim("\t|x\n0123456789", "j"), "\tx\n01234567|89")
    }

    func testHugeMultipliedCountsCapAndBreakAtBoundary() {
        XCTAssertEqual(vim("a|b", "99999d99999h"), "|b")
        XCTAssertEqual(vim("|ab", "99999d99999l"), "|")
        XCTAssertEqual(vim("a\n|b", "99999d99999k"), "|")
    }

    /// R19M-40: `cl` on an empty line and `ch` in column 0 enter Insert mode like Vim 9.1.
    func testChangeLeftOrRightAtEmptyMotionEntersInsertMode() {
        XCTAssertEqual(vim("|\nnext", "clnew<Esc>"), "ne|w\nnext")
        XCTAssertEqual(vim("|hello", "chhi <Esc>"), "hi| hello")
    }

    /// R19M-41: emoji has its own word class (3), separate from letters.
    func testEmojiFormsItsOwnWordClass() {
        XCTAssertEqual(vim("|done🎉 next", "w"), "done|🎉 next")
        XCTAssertEqual(vim("|done🎉 next", "dw"), "|🎉 next")
        XCTAssertEqual(vim("done|🎉 next", "w"), "done🎉 |next")
    }
}
