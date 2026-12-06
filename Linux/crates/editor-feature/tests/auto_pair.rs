//! Runs the shared `Fixtures/editor/auto-pair.json` cases so the Rust and
//! Swift editors pair delimiters the same way.

use editor_feature::auto_pair::{self, PairAction};
use serde_json::Value;
use std::path::PathBuf;

/// Text before the selection, the selection, and the text after it.
fn split(marked: &str) -> (String, String, String) {
    if let Some(caret) = marked.find('‸') {
        return (marked[..caret].into(), String::new(), marked[caret + '‸'.len_utf8()..].into());
    }
    let open = marked.find('«').unwrap();
    let close = marked.find('»').unwrap();
    (
        marked[..open].into(),
        marked[open + '«'.len_utf8()..close].into(),
        marked[close + '»'.len_utf8()..].into(),
    )
}

fn apply(before: &str, selected: &str, after: &str, action: PairAction) -> String {
    match action {
        PairAction::Surround { open, close } => {
            let marked = if selected.is_empty() { "‸".to_string() } else { format!("«{selected}»") };
            format!("{before}{open}{marked}{close}{after}")
        }
        PairAction::TypeOver => {
            let mut rest = after.chars();
            let skipped = rest.next().unwrap();
            format!("{before}{selected}{skipped}‸{}", rest.as_str())
        }
        PairAction::TypeOverEscaped => {
            let mut kept = before.to_string();
            kept.pop();
            format!("{kept}{}‸{}", &after[..2], &after[2..])
        }
        PairAction::DeletePair { after: count } => {
            let mut kept = before.to_string();
            kept.pop();
            format!("{kept}‸{}", after.chars().skip(count).collect::<String>())
        }
    }
}

#[test]
fn shared_auto_pair_cases() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../Fixtures/editor/auto-pair.json");
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let (before, selected, after) = split(case["before"].as_str().unwrap());
        let action = match case["input"].as_str().unwrap() {
            "backspace" => auto_pair::backspace(&before, &after),
            typed => {
                let mut chars = typed.chars();
                let ch = chars.next().unwrap();
                assert!(chars.next().is_none(), "{name}: input is one character");
                auto_pair::typed(&before, &selected, &after, ch)
            }
        };
        let got = action.map(|action| apply(&before, &selected, &after, action));
        assert_eq!(got.as_deref(), case["expected"].as_str(), "{name}");
    }
}
