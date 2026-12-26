import AppPorts
import Foundation
import XCTest

/// R14M-03: lone UTF-16 surrogate escapes in raw JSONL lines are repaired to `\uFFFD`
/// before `JSONSerialization`, while truly malformed JSON object frames surface as `.failed`.
final class AgentJSONTests: XCTestCase {
    func testLoneHighAndLowSurrogatesDecodeToReplacementCharacter() throws {
        let raw = Data(#"{"type":"todo_update","items":[{"content":"split emoji \ud83d","status":"pending"},{"content":"trailing \udc00 and \uDfFf","status":"completed"}]}"#.utf8)
        let decoded = try XCTUnwrap(AgentJSON.decodeObject(raw))
        XCTAssertEqual(decoded["type"] as? String, "todo_update")
        let items = try XCTUnwrap(decoded["items"] as? [[String: Any]])
        XCTAssertEqual(items[0]["content"] as? String, "split emoji \u{FFFD}")
        XCTAssertEqual(items[1]["content"] as? String, "trailing \u{FFFD} and \u{FFFD}")
    }

    func testValidSurrogatePairsAndNonSurrogateEscapesStayIntact() throws {
        let raw = Data(#"{"emoji":"\ud83d\ude00","minPair":"\uD800\uDC00","maxPair":"\uDBFF\uDFFF","bmpLow":"\uD7FF","bmpHigh":"\uE000","ascii":"\u0041"}"#.utf8)
        XCTAssertEqual(AgentJSON.repairUnpairedSurrogates(raw), raw, "well-formed JSON needs no mutation")
        let decoded = try XCTUnwrap(AgentJSON.decodeObject(raw))
        XCTAssertEqual(decoded["emoji"] as? String, "😀")
        XCTAssertEqual(decoded["minPair"] as? String, "\u{10000}")
        XCTAssertEqual(decoded["maxPair"] as? String, "\u{10FFFF}")
        XCTAssertEqual(decoded["bmpLow"] as? String, "\u{D7FF}")
        XCTAssertEqual(decoded["bmpHigh"] as? String, "\u{E000}")
        XCTAssertEqual(decoded["ascii"] as? String, "A")
    }

    func testLoneHighBeforeValidPairAndReversedSurrogates() throws {
        let raw = Data(#"{"beforePair":"\ud83d\ud83d\ude00","reversed":"\ude00\ud83d","highThenAscii":"\ud83d\u0041","twoHighs":"\ud83d\ud83e"}"#.utf8)
        let decoded = try XCTUnwrap(AgentJSON.decodeObject(raw))
        XCTAssertEqual(decoded["beforePair"] as? String, "\u{FFFD}😀")
        XCTAssertEqual(decoded["reversed"] as? String, "\u{FFFD}\u{FFFD}")
        XCTAssertEqual(decoded["highThenAscii"] as? String, "\u{FFFD}A")
        XCTAssertEqual(decoded["twoHighs"] as? String, "\u{FFFD}\u{FFFD}")
    }

    func testEscapedBackslashesAndQuotesAreRespected() throws {
        let raw = Data(#"{"literal":"\\ud83d","escapedThenLone":"\\\ud83d","afterQuote":"\"\ud83d","\ud83d":"key"}"#.utf8)
        let decoded = try XCTUnwrap(AgentJSON.decodeObject(raw))
        XCTAssertEqual(decoded["literal"] as? String, #"\ud83d"#)
        XCTAssertEqual(decoded["escapedThenLone"] as? String, "\\\u{FFFD}")
        XCTAssertEqual(decoded["afterQuote"] as? String, "\"\u{FFFD}")
        XCTAssertEqual(decoded["\u{FFFD}"] as? String, "key")
    }

    func testSliceWithNonZeroStartIndexRepairsCleanly() throws {
        let padded = Data(#"prefix{"type":"agent_end","text":"\ud83d"}suffix"#.utf8)
        let slice = padded[6 ..< (padded.count - 6)]
        let decoded = try XCTUnwrap(AgentJSON.decodeObject(slice))
        XCTAssertEqual(decoded["type"] as? String, "agent_end")
        XCTAssertEqual(decoded["text"] as? String, "\u{FFFD}")
    }

    func testDecodeLineDistinguishesValidNoiseAndMalformedJSONFrames() {
        switch AgentJSON.decodeLine(Data(#"  {"type":"response","command":"get_messages","text":"\ud83d"}"#.utf8)) {
        case .object(let object):
            XCTAssertEqual(object["command"] as? String, "get_messages")
            XCTAssertEqual(object["text"] as? String, "\u{FFFD}")
        default:
            XCTFail("expected repaired JSON object to decode")
        }

        if case .ignored = AgentJSON.decodeLine(Data("   \t ".utf8)) {} else {
            XCTFail("whitespace line should be ignored")
        }
        if case .ignored = AgentJSON.decodeLine(Data("(node:123) ExperimentalWarning: foo".utf8)) {} else {
            XCTFail("non-JSON stdout noise should be ignored")
        }

        for malformed in [
            #"{"type":"agent_end","truncated"#,
            #"{"type":"agent_end","bad":"\u12"}"#,
            #"{"type":"agent_end","bad":"\"#,
            #"{"type":"agent_end", broken}"#,
        ] {
            if case .failed(let message) = AgentJSON.decodeLine(Data(malformed.utf8)) {
                XCTAssertFalse(message.isEmpty)
            } else {
                XCTFail("corrupted JSON frame must surface .failed: \(malformed)")
            }
        }
    }

    func testSessionTitleSurvivesLoneSurrogateInSavedJSONL() {
        let head = #"{"type":"message","message":{"role":"user","content":"Fix \ud83d equation"}}"#
        XCTAssertEqual(AgentSessionHistory.sessionTitle(fromJSONLHead: head), "Fix \u{FFFD} equation")
    }
}
