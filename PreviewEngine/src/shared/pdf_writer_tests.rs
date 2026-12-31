// Pitex-authored PDF writer regression checks: small documents in, the finished file out (AGPL-3.0-or-later).
use super::*;

type Files = BTreeMap<&'static str, Vec<u8>>;

unsafe extern "C" fn load(files: *mut ::core::ffi::c_void, name: *const ::core::ffi::c_char, _: xdv_res_kind) -> *mut tbuf {
    extern "C" {
        fn tbuf_from_copy(data: *const ::core::ffi::c_void, len: size_t) -> *mut tbuf;
    }
    let name = std::ffi::CStr::from_ptr(name).to_str().unwrap();
    match (*files.cast::<Files>()).get(name) {
        Some(data) => tbuf_from_copy(data.as_ptr().cast(), data.len() as size_t),
        None => std::ptr::null_mut(),
    }
}
fn special(text: &str) -> Vec<u8> {
    [&[242], &(text.len() as u32).to_be_bytes()[..], text.as_bytes()].concat()
}
/// Selects the TeX font `name` at 10pt as font `k`.
fn font(k: u8, name: &str) -> Vec<u8> {
    let size = 655360u32.to_be_bytes();
    [&[243, k, 0, 0, 0, 0], &size[..], &size, &[0, name.len() as u8], name.as_bytes(), &[171 + k]].concat()
}
/// The PDF of these pages with streams as they are, and the warnings.
fn written(mag: u32, pages: &[Vec<Vec<u8>>], mut files: Files) -> (String, String) {
    extern "C" {
        fn xdv_index_new() -> *mut xdv_index;
        fn xdv_index_free(x: *mut xdv_index);
        fn xdv_index_update(x: *mut xdv_index, data: *const u8, len: size_t);
    }
    let mut xdv = [&[247, 7], &25400000u32.to_be_bytes()[..], &473628672u32.to_be_bytes(), &mag.to_be_bytes(), &[0]].concat();
    for page in pages {
        xdv.push(139);
        xdv.extend([0; 40]);
        xdv.extend((-1i32).to_be_bytes());
        xdv.extend(special("pdf:pitexoutput 1 4 0"));
        xdv.extend(page.concat());
        xdv.push(140);
    }
    unsafe {
        let index = xdv_index_new();
        xdv_index_update(index, xdv.as_ptr(), xdv.len());
        let writer = xdv2pdf_new(xdv_resolver { env: std::ptr::from_mut(&mut files).cast(), load: Some(load) });
        let range = xdv_range { data: xdv.as_ptr(), len: xdv.len(), index, first: 0, count: pages.len() as _ };
        let [mut pdf, mut warnings] = [(); 2].map(|_| pbuf { data: std::ptr::null_mut(), len: 0, cap: 0 });
        assert_eq!(xdv2pdf_write(writer, &range, 1, &mut pdf, &mut warnings), 0);
        let result = [&pdf, &warnings].map(|b| match b.len {
            0 => String::new(),
            len => std::slice::from_raw_parts(b.data, len).iter().map(|&b| b as char).collect(),
        });
        pbuf_free(&raw mut pdf);
        pbuf_free(&raw mut warnings);
        xdv2pdf_free(writer);
        xdv_index_free(index);
        result.into()
    }
}
/// The object that follows `key` as a reference.
fn object<'a>(pdf: &'a str, key: &str) -> &'a str {
    let at = pdf.find(&format!("{key} ")).unwrap_or_else(|| panic!("no {key} in {pdf}")) + key.len() + 1;
    let number = pdf[at..].split(' ').next().unwrap();
    let body = pdf.split_once(&format!("\n{number} 0 obj")).unwrap_or_else(|| panic!("{key} {number} in {pdf}")).1;
    body.split("endobj").next().unwrap()
}

#[test]
fn a_resource_category_has_its_own_entries_and_those_of_an_object() {
    for category in ["ColorSpace", "Pattern", "ExtGState", "Shading"] {
        let own = special(&format!("pdf:put @resources <</{category} <</Own [/Own]/Both [/Page]>>>>"));
        let named = special(&format!("pdf:put @resources <</{category} @many>>"));
        // The document may write the object after the page that uses it.
        let late = special("pdf:put @many <</Late [/Late]/Both [/Object]>>");
        let first = vec![special("pdf:obj @many <</First [/First]>>"), named, own];
        let (pdf, _) = written(1000, &[first, vec![late]], Files::new());
        let entries = object(&pdf, &format!("/{category}"));
        assert_eq!(pdf.matches(&format!("/{category} ")).count(), 1, "the pages share their resources: {pdf}");
        for entry in ["/Own [/Own]", "/First [/First]", "/Late [/Late]", "/Both [/Page]"] {
            assert_eq!(entries.matches(entry).count(), 1, "{category} {entry}: {entries}");
        }
        assert!(!entries.contains("/Object"), "{entries}");
    }
    // One object alone stays the one that the document wrote.
    let page = vec![special("pdf:obj @many <</First [/First]>>"), special("pdf:put @resources <</ColorSpace @many>>")];
    assert!(object(&written(1000, &[page], Files::new()).0, "/ColorSpace").contains("/First [/First]"));
}

#[test]
fn a_spot_colour_uses_a_space_of_the_page_only() {
    let space = special("pdf:put @resources <</ColorSpace <</Blue [/Separation/Blue/DeviceGray 9 0 R]>>>>");
    let rule = || [&[137], &655360u32.to_be_bytes()[..], &655360u32.to_be_bytes()].concat();
    let page = |name: &str| vec![
        space.clone(), special("color push rgb 1 0 0"), special(&format!("color push spot {name} 0.5")), rule(),
        special("color pop"), special("color pop"),
    ];
    let (pdf, warnings) = written(1000, &[page("Blue")], Files::new());
    assert!(pdf.contains("/Blue cs 0.5 scn /Blue CS 0.5 SCN"), "{pdf}");
    assert_eq!(warnings, "");
    // What an unknown space paints would not be seen at all.
    let (pdf, warnings) = written(1000, &[page("Green")], Files::new());
    assert!(!pdf.contains("/Green") && pdf.contains("1 0 0 rg"), "{pdf}");
    assert!(warnings.contains("Green"), "{warnings}");
}

#[test]
fn a_colour_pair_paints_areas_and_lines() {
    for (spec, ops) in [
        ("[0 1 0] [1 0 0]", Some("0 1 0 rg 1 0 0 RG")),
        ("[0 .5 0]", Some("0 0.5 0 rg 0 0.5 0 RG")),
        ("0.5 [0 0 1]", Some("0.5 g 0 0 1 RG")),
        ("[1 0 0 0] [.5]", Some("1 0 0 0 k 0.5 G")),
        ("rgb 1 0 0", Some("1 0 0 rg 1 0 0 RG")),
        ("Red [0 0 1]", Some("0 1 1 0 k 0 0 1 RG")),
        ("", None),
    ] {
        let found = unsafe {
            let bytes = spec.as_bytes().as_ptr_range();
            let ops = fill_and_line_ops(bytes.start.cast(), bytes.end.cast());
            let text = (!ops.is_null()).then(|| std::ffi::CStr::from_ptr(ops).to_str().unwrap().split_whitespace().collect::<Vec<_>>().join(" "));
            free(ops.cast());
            text
        };
        assert_eq!(found.as_deref(), ops, "{spec}");
    }
}

#[test]
fn the_configured_paper_is_the_one_of_xdvipdfmx() {
    let paper = |files: &[(&str, &str)]| {
        let (width, height) = configured_paper(&|name| files.iter().find(|(n, _)| *n == name).map(|(_, text)| text.to_string()));
        (width.round(), height.round())
    };
    let main = |text| paper(&[("dvipdfmx.cfg", text), ("paper.cfg", "p letter\n")]);
    assert_eq!(paper(&[]), (595., 842.));
    assert_eq!(main("% p legal\nz 9\np letter % US\n"), (612., 792.));
    assert_eq!(main("p a4\ni paper.cfg\n"), (612., 792.));
    assert_eq!(main("i paper.cfg\np a5\nl\n"), (595., 420.));
    assert_eq!(main("p 100.4pt,50.8mm"), (100., 144.));
    assert_eq!(main("p \"5in, 7in\""), (360., 504.));
    assert_eq!(main("p nonsense\np -1,5\np a99\np\n"), (595., 842.));
    assert_eq!(main("i dvipdfmx.cfg\ni gone.cfg\np b5"), (499., 709.));
}

#[test]
fn magnification_scales_raw_operators_and_boxes_too() {
    let page = || vec![
        special("pdf:literal 1 2 30 40 re f"),
        special("pdf:ann width 100bp height 50bp <</Type/Annot/Subtype/Square>>"),
    ];
    let size = |pdf: &str| {
        let rect = pdf.split_once("/Rect").unwrap().1.split_once('[').unwrap().1.split(']').next().unwrap();
        let r = rect.split_whitespace().map(|n| n.parse::<f64>().unwrap()).collect::<Vec<_>>();
        ((r[2] - r[0]).round(), (r[3] - r[1]).round())
    };
    let (pdf, _) = written(2000, &[page()], Files::new());
    let content = pdf.split_once("30 40 re f").unwrap().0.rsplit_once("stream\n").unwrap().1;
    assert!(content.contains("2 0 0 2 0 0 cm"), "{content}");
    assert_eq!(size(&pdf), (200., 100.));
    let (pdf, _) = written(1000, &[page()], Files::new());
    let content = pdf.split_once("30 40 re f").unwrap().0.rsplit_once("stream\n").unwrap().1;
    assert!(!content.contains("2 0 0 2"), "{content}");
    assert_eq!(size(&pdf), (100., 50.));
}
