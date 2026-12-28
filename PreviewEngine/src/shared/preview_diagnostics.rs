// Pitex-authored preview diagnostics. Copyright (c) 2026 Pitex contributors.
// SPDX-License-Identifier: AGPL-3.0-or-later
pub fn excerpt(bytes:&[u8])->String {
    let text=String::from_utf8_lossy(bytes);
    if text.len()<=4096{return text.into_owned();}
    const TAIL:&str="\n[truncated; see driver.log]";
    let mut length=4096-TAIL.len();while !text.is_char_boundary(length){length-=1;}
    format!("{}{TAIL}",&text[..length])
}
/// The rest of a LaTeX message, given the log after its first line: the lines
/// `(package)      text` that `\MessageBreak` starts, up to one without text.
pub fn message_continuation(log:&[u8])->String {
    let mut message=String::new();
    for line in log.split(|&byte|byte==b'\n').skip(1) {
        let line=String::from_utf8_lossy(line);
        let Some((name,text))=line.strip_prefix('(').and_then(|line|line.split_once(")  ")) else {break;};
        if name.contains(['(','/'])||text.trim().is_empty(){break;}
        message.push(' ');message.push_str(text.trim());
    }
    message
}
/// Whether an AUX file names a BibTeX database of its own.
pub fn names_bibliography(aux:&[u8])->bool {
    aux.split(|&byte|byte==b'\n').any(|line|line.starts_with(b"\\bibdata{"))
}
/// Whether a BBL file that TeX wrote itself has entries.
pub fn holds_references(bbl:&[u8])->bool {
    bbl.windows(8).any(|text|text==b"\\bibitem")
}
/// The warning for bibliographies that need a BibTeX run the preview does not make.
pub fn unserved_bibliographies(mut jobs:Vec<String>)->Option<String> {
    if jobs.is_empty(){return None;}
    jobs.sort();
    let files=jobs.iter().map(|job|format!("{job}.bbl")).collect::<Vec<_>>().join(", ");
    Some(format!("The preview builds only the main bibliography; citations and lists from {files} stay empty until a full build has written these files"))
}
#[cfg(test)]mod tests {use super::*;
    #[test]fn unserved_bibliographies_are_named_in_one_warning(){
        assert!(names_bibliography(b"\\relax \n\\citation{c}\n\\bibdata{refs}\n"));
        assert!(!names_bibliography(b"\\relax \n\\citation{c}\n"));
        assert!(holds_references(b"\\begin{thebibliography}{1}\n\\bibitem{c} C.\n"));
        assert!(!holds_references(b"% written by bibtopic\n"));
        assert_eq!(unserved_bibliographies(Vec::new()),None);
        let warning=unserved_bibliographies(vec!["two".into(),"ch/one".into()]).unwrap();
        assert!(warning.contains("from ch/one.bbl, two.bbl stay empty"),"{warning}");
        assert!(!warning.contains('\n'));
    }
    #[test]fn a_wrapped_package_error_keeps_its_whole_reason(){
        assert_eq!(message_continuation(b"\n(fontspec)                      LuaTeX.\n(fontspec)                      \n(fontspec)                      You must change\n")," LuaTeX.");
        assert_eq!(message_continuation(b"\n\nSee the LaTeX manual\n"),"");
        assert_eq!(message_continuation(b"\n(/tmp/a.tex)  (b.tex\n"),"");
    }
    #[test]fn unicode_warnings_remain_json_strings(){let message="가".repeat(1400);let result=excerpt(message.as_bytes());assert!(result.len()<=4096);assert!(result.ends_with("[truncated; see driver.log]"));assert!(result.starts_with("가가"));assert_eq!(excerpt(b"invalid \xff diagnostic"),"invalid � diagnostic");}
}
