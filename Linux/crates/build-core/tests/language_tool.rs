use build_core::language_tool::{
    annotation_json, check, endpoint_url, language_code, parse_response, LanguageToolFailure,
};
use build_core::BuildIssueSeverity;
use std::io::{Read, Write};
use std::net::TcpListener;

#[test]
fn annotation_reconstructs_source_byte_for_byte() {
    let source = "\\documentclass{article}\n\\begin{document}\nHello \\textbf{wrld} and $x+y$.\n\\end{document}\n";
    let h = source.find("Hello ").unwrap();
    let w = source.find("wrld").unwrap();
    let ranges = vec![h..h + 6, w..w + 4];
    let json = annotation_json(source, &ranges);
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    let items = parsed["annotation"].as_array().unwrap();
    let reconstructed: String = items
        .iter()
        .map(|v| v.get("text").or_else(|| v.get("markup")).unwrap().as_str().unwrap())
        .collect();
    assert_eq!(reconstructed, source);
}

/// The items `annotation_json` sends for the prose of `source`, and what
/// LanguageTool checks: the text, and each markup as it interprets it.
fn checked(source: &str) -> (Vec<serde_json::Value>, String) {
    use language_core::{DeterministicTeXLexer, ProseText, TeXDialect};
    let ranges: Vec<_> = ProseText::ranges(&DeterministicTeXLexer::tokenize(source, TeXDialect::Latex), source)
        .iter()
        .map(|r| r.utf8_offset as usize..r.end_utf8_offset() as usize)
        .collect();
    let json: serde_json::Value = serde_json::from_str(&annotation_json(source, &ranges)).unwrap();
    let items = json["annotation"].as_array().unwrap().clone();
    let read = items.iter().filter_map(|v| v.get("text").or_else(|| v.get("interpretAs"))?.as_str()).collect();
    (items, read)
}

#[test]
fn annotation_sends_the_words_of_a_paragraph_as_one_text() {
    let source = "\\begin{document}\r\nThis are a 😀 simple \\emph{very short} test,\r\nwith $x$ math.\r\n\r\nNext % note\r\n\r\npara.\r\n\\end{document}\r\n";
    let (items, read) = checked(source);
    let reconstructed: String =
        items.iter().filter_map(|v| v.get("text").or_else(|| v.get("markup"))?.as_str()).collect();
    assert_eq!(reconstructed, source);
    assert_eq!(read, "This are a 😀 simple very short test,\r\nwith math.\r\n\r\nNext\n\npara.");
}

/// No space before the full stop or comma after math or a citation, which
/// LanguageTool would report in most sentences of a paper.
#[test]
fn a_sentence_that_ends_in_math_or_a_citation_keeps_its_punctuation() {
    assert_eq!(checked("We prove it for all $x$.\n").1, "We prove it for all.");
    assert_eq!(checked("This was shown in \\cite{knuth}, and later.\n").1, "This was shown in, and later.");
}

#[test]
fn parse_response_maps_utf16_offsets_and_suggestions() {
    let source = "First line\nSecond 한글 wrld.\n";
    let wrld_byte = source.find("wrld").unwrap();
    let wrld_utf16 = source[..wrld_byte].encode_utf16().count();
    let payload = serde_json::json!({
        "matches": [{
            "message": "Possible spelling mistake found.",
            "offset": wrld_utf16,
            "length": 4,
            "replacements": [{"value": "world"}, {"value": "wild"}, {"value": "weld"}, {"value": "extra"}]
        }]
    })
    .to_string();
    let issues = parse_response(payload.as_bytes(), source, "main.tex").unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].severity, BuildIssueSeverity::Warning);
    assert_eq!(issues[0].file.as_deref(), Some("main.tex"));
    assert_eq!(issues[0].line, Some(2));
    assert_eq!(issues[0].column, Some(10));
    assert_eq!(issues[0].message, "LanguageTool: Possible spelling mistake found. → world, wild, weld");
}

#[test]
fn parse_response_converts_utf16_offset_after_emoji_to_char_column() {
    let source = "😀 teh\nSecond 🚀 wrld.\n";
    let teh_utf16 = source[..source.find("teh").unwrap()].encode_utf16().count();
    let wrld_utf16 = source[..source.find("wrld").unwrap()].encode_utf16().count();
    assert_eq!(teh_utf16, 3);
    let payload = serde_json::json!({
        "matches": [
            { "message": "Typo.", "offset": teh_utf16, "length": 3, "replacements": [] },
            { "message": "Typo.", "offset": wrld_utf16, "length": 4, "replacements": [] }
        ]
    })
    .to_string();

    let issues = parse_response(payload.as_bytes(), source, "main.tex").unwrap();
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0].line, Some(1));
    assert_eq!(issues[0].column, Some(2));
    assert_eq!(issues[0].underline_range("😀 teh"), Some(2..5));

    assert_eq!(issues[1].line, Some(2));
    assert_eq!(issues[1].column, Some(9));
    assert_eq!(issues[1].underline_range("Second 🚀 wrld."), Some(9..14));
}

#[test]
fn issue_lines_count_lone_carriage_returns_like_tex() {
    for source in ["a\rb\nc wrld\n", "a\r\nb\r\nc wrld", "a\r\rc wrld"] {
        let offset = source.find("wrld").unwrap();
        let payload = serde_json::json!({ "matches": [{ "message": "m", "offset": offset, "length": 4 }] }).to_string();
        let issues = parse_response(payload.as_bytes(), source, "cr.tex").unwrap();
        assert_eq!((issues[0].line, issues[0].column), (Some(3), Some(2)), "{source:?}");
        assert_eq!(build_core::language_tool::line_and_column(offset, source), (3, 2), "{source:?}");
    }
}

#[test]
fn parse_response_matches_line_and_column_across_edge_cases_and_large_doc() {
    let edge_source = "😀 teh\nSecond line\n";
    let edge_offsets = [0usize, 1, 2, 3, 6, 7, 19, 999];
    let edge_matches: Vec<_> = edge_offsets
        .iter()
        .map(|&offset| serde_json::json!({ "message": "m", "offset": offset, "length": 1 }))
        .collect();
    let edge_payload = serde_json::json!({ "matches": edge_matches }).to_string();
    let edge_issues = parse_response(edge_payload.as_bytes(), edge_source, "edge.tex").unwrap();
    for (&offset, issue) in edge_offsets.iter().zip(&edge_issues) {
        let (line, col) = build_core::language_tool::line_and_column(offset, edge_source);
        assert_eq!((issue.line, issue.column), (Some(line), Some(col)), "offset {offset}");
    }

    let line = format!("{}\n", "a".repeat(79));
    let large_source = line.repeat(5000);
    let total_utf16 = large_source.len(); // ASCII
    let large_matches: Vec<_> = (0..400)
        .map(|i| serde_json::json!({ "message": "Typo", "offset": (i * total_utf16) / 400 + 5, "length": 4 }))
        .collect();
    let large_payload = serde_json::json!({ "matches": large_matches }).to_string();
    let large_issues = parse_response(large_payload.as_bytes(), &large_source, "large.tex").unwrap();
    assert_eq!(large_issues.len(), 400);
    assert_eq!((large_issues[0].line, large_issues[0].column), (Some(1), Some(5)));
    assert_eq!((large_issues[399].line, large_issues[399].column), (Some(4988), Some(45)));
}

#[test]
fn endpoint_and_language_code_validation() {
    assert_eq!(language_code(""), "auto");
    assert_eq!(language_code("en_US"), "en-US");
    assert_eq!(endpoint_url("http://localhost:8081/").unwrap(), "http://localhost:8081/v2/check");
    assert!(matches!(endpoint_url("ftp://example.com"), Err(LanguageToolFailure::InvalidUrl(_))));
    assert!(matches!(endpoint_url(""), Err(LanguageToolFailure::InvalidUrl(_))));
}

#[test]
fn check_posts_to_local_http_stub_via_curl() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let source = "Hello wrld.\n";
    let offset = source.find("wrld").unwrap();
    let response_body = serde_json::json!({
        "matches": [{
            "message": "Possible typo.",
            "offset": offset,
            "length": 4,
            "replacements": [{"value": "world"}]
        }]
    })
    .to_string();

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        stream.write_all(reply.as_bytes()).unwrap();
        req
    });

    let issues = check(
        &format!("http://127.0.0.1:{port}"),
        "auto",
        source,
        &[0..source.len()],
        "main.tex",
    )
    .unwrap();
    let req = server.join().unwrap();
    assert!(req.starts_with("POST /v2/check "), "{req}");
    assert!(req.contains("language=auto&data="), "{req}");
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].line, Some(1));
    assert_eq!(issues[0].column, Some(6));
    assert_eq!(issues[0].message, "LanguageTool: Possible typo. → world");
}
