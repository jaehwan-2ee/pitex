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
fn colours_deeper_than_the_stack_are_written_whole() {
    let page = (100..170).map(|i| special(&format!("color push gray 0.{i}"))).collect();
    let (pdf, _) = written(1000, &[page], Files::new());
    for i in 100..170 {
        let gray = format!("0.{i}").trim_end_matches('0').to_string();
        assert!(pdf.contains(&format!("{gray} g {gray} G")), "{gray}: {pdf:?}");
    }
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
fn a_papersize_stays_and_a_later_pagesize_is_of_its_page() {
    let pagesize = |width| special(&format!("pdf:pagesize width {width}bp height 90bp"));
    let papersize = |width| special(&format!("papersize={width}bp,90bp"));
    let widths = |pages: &[Vec<Vec<u8>>]| {
        let (pdf, _) = written(1000, pages, Files::new());
        pdf.split("/MediaBox").skip(1).map(|text| text.split_whitespace().nth(2).unwrap().parse::<f64>().unwrap() as i32).collect::<Vec<_>>()
    };
    assert_eq!(widths(&[vec![pagesize(50)], vec![], vec![papersize(60)], vec![], vec![pagesize(70)], vec![]]), [50, 50, 60, 60, 70, 60]);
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

/// A TrueType font of two squares, `A` (glyph 1) and `odd` (glyph 2), and the metrics that TeX has for the codes 65 and 66.
fn own_font() -> Files {
    let words = |v: &[i32]| v.iter().flat_map(|n| (*n as u16).to_be_bytes()).collect::<Vec<u8>>();
    let longs = |v: &[u32]| v.iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<u8>>();
    let glyph = [words(&[1, 0, 0, 500, 500, 3, 0]), vec![1; 4], words(&[0, 500, 0, -500, 0, 0, 500, 0])].concat();
    let end = glyph.len() as u32;
    let tables = [
        (b"cmap", [words(&[0, 1, 3, 10]), longs(&[12]), words(&[12, 0]), longs(&[28, 0, 1, 65, 65, 1])].concat()),
        (b"glyf", glyph.repeat(2)),
        (b"head", [longs(&[0x10000, 0x10000, 0, 0x5F0F3CF5]), words(&[0, 1000]), vec![0; 16], words(&[0, 0, 500, 500, 0, 8, 2, 1, 0])].concat()),
        (b"hhea", [longs(&[0x10000]), words(&[900, -300, 0, 600, 0, 0, 500, 1, 0, 0, 0, 0, 0, 0, 0, 3])].concat()),
        (b"hmtx", words(&[600, 0, 600, 0, 600, 0])),
        (b"loca", longs(&[0, 0, end, 2 * end])),
        (b"maxp", [longs(&[0x10000]), words(&[3, 4, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0])].concat()),
        (b"name", [words(&[0, 1, 18, 1, 0, 0, 6, 3, 0]), b"Own".to_vec()].concat()),
        (b"post", [longs(&[0x20000]), vec![0; 28], words(&[3, 0, 36, 258]), b"\x03odd".to_vec()].concat()),
    ];
    let mut font = [longs(&[0x10000]), words(&[tables.len() as i32, 0, 0, 0])].concat();
    let mut at = (font.len() + 16 * tables.len()) as u32;
    for (tag, data) in &tables {
        font.extend([tag.to_vec(), longs(&[0, at, data.len() as u32])].concat());
        at += data.len().next_multiple_of(4) as u32;
    }
    for (_, mut data) in tables {
        data.resize(data.len().next_multiple_of(4), 0);
        font.extend(data);
    }
    // The widths are 0, 0.25 and 0.5 of the size.
    let metrics = [
        words(&[16, 2, 65, 66, 3, 1, 1, 1, 0, 0, 0, 0]), longs(&[0, 10 << 20, 1 << 24, 2 << 24, 0, 1 << 18, 1 << 19, 0, 0, 0]),
    ].concat();
    Files::from([
        ("own.ttf", font),
        ("own", metrics.clone()),
        ("other", metrics),
        ("own.enc", format!("/Own [{} /A /odd {}] def", "/.notdef ".repeat(65), "/.notdef ".repeat(189)).into_bytes()),
        ("pdftex.map", b"own Own <own.enc <own.ttf\nother Other <own.enc <gone.ttf\n".to_vec()),
    ])
}

#[test]
fn a_truetype_font_of_the_font_map_is_embedded_with_the_widths_of_tex() {
    let (pdf, warnings) = written(1000, &[vec![font(0, "own"), vec![65, 66]]], own_font());
    assert!(pdf.contains("/FontFile2 "), "{pdf}");
    let content = pdf.split_once("BT").unwrap().1.split_once("ET").unwrap().0;
    assert!(content.contains("<0001") && content.contains("0002"), "{content}");
    let widths = pdf.split_once("/W").unwrap().1.split_once("]]").unwrap().0;
    assert!(widths.contains("250") && widths.contains("500") && !widths.contains("600"), "{widths}");
    assert!(pdf.contains("<0001><0041>"), "the text can be copied: {pdf}");
    assert_eq!(warnings, "");
    // A font file that is not there leaves out its glyphs, and says so.
    let (pdf, warnings) = written(1000, &[vec![font(1, "other"), vec![65]]], own_font());
    assert!(pdf.contains("%%EOF") && !pdf.contains("/FontFile"), "{pdf}");
    assert!(warnings.contains("gone.ttf"), "{warnings}");
}

#[test]
fn text_that_clips_is_one_text_object() {
    // A word with its characters, as XeTeX writes it, and a word space of pdfTeX.
    let word = [&[254, 0, 1, 0, 65], &(1i32 << 18).to_be_bytes()[..], &[0, 1], &[0; 8], &[0, 1]].concat();
    let page = |mode: &str| vec![
        font(0, "own"), special(&format!("pdf:code q {mode} Tr")), word.clone(), special("pitex:fake-space"), word.clone(),
        special("pdf:code 0 0 9 9 re f Q"), word.clone(), special("pitex:fake-space"), word.clone(),
    ];
    let objects = |mode: &str| {
        let (pdf, _) = written(1000, &[page(mode)], own_font());
        let (clipped, behind) = pdf.split_once(&format!("{mode} Tr")).unwrap().1.split_once("0 0 9 9 re f").unwrap();
        let count = |text: &str| text.split_whitespace().filter(|word| *word == "ET").count();
        (count(clipped), count(behind.split("endstream").next().unwrap()), pdf.matches("/ActualText").count())
    };
    let (plain, behind, spans) = objects("0");
    assert!(plain > 1 && spans == 4, "the words and the space are copied one by one");
    for mode in ["4", "5", "7"] {
        assert_eq!(objects(mode), (1, behind, 2), "{mode} Tr");
    }
}

#[test]
fn a_link_of_xetex_is_as_high_as_its_font() {
    let glyph = [&[254, 0, 1, 0, 65], &(1i32 << 18).to_be_bytes()[..], &[0, 1], &[0; 8], &[0, 1]].concat();
    let native = [&[252, 0, 0, 0, 1], &655360u32.to_be_bytes()[..], &[0, 0, 7], b"own.ttf", &0u32.to_be_bytes(), &[172]].concat();
    let (pdf, _) = written(1000, &[vec![native, special("pdf:bann <</Type/Annot/Subtype/Link>>"), glyph, special("pdf:eann")]], own_font());
    let rect = pdf.split_once("/Rect [").unwrap().1.split_once(']').unwrap().0.split(' ').map(|n| n.parse::<f64>().unwrap()).collect::<Vec<_>>();
    // 0.9 above and 0.3 below the baseline, for 10pt.
    assert!((rect[3] - rect[1] - 12. * 72. / 72.27).abs() < 0.01, "{rect:?}");
}

/// A Type 1 font whose own order gives code 1 to the glyph `first`.
fn type1(first: &str) -> [Vec<u8>; 3] {
    let crypt = |data: &[u8], mut key: u16| -> Vec<u8> {
        let mut byte = |b: &u8| {
            let c = b ^ (key >> 8) as u8;
            key = (c as u16).wrapping_add(key).wrapping_mul(52845).wrapping_add(22719);
            c
        };
        data.iter().map(&mut byte).collect()
    };
    let clear = format!("%!PS-AdobeFont-1.0: Fig\n11 dict begin\n/FontName /Fig def\n/PaintType 0 def\n/FontType 1 def\n/FontMatrix [0.001 0 0 0.001 0 0] readonly def\n/Encoding 256 array\n0 1 255 {{1 index exch /.notdef put}} for\ndup 1 /{first} put\nreadonly def\n/FontBBox {{0 0 500 500}} readonly def\ncurrentdict end\ncurrentfile eexec\n");
    let mut private = b"\0\0\0\0dup /Private 8 dict dup begin\n/RD {string currentfile exch readstring pop} executeonly def\n/ND {def} def\n/NP {put} def\n/BlueValues [] def\n/lenIV 4 def\n2 index /CharStrings 3 dict dup begin\n".to_vec();
    for name in [".notdef", "alpha", "beta"] {
        let code = crypt(&[0, 0, 0, 0, 139, 248, 136, 13, 14], 4330);
        private.extend(format!("/{name} {} RD ", code.len()).bytes());
        private.extend(code);
        private.extend(b" ND\n");
    }
    private.extend(b"end\nend\nreadonly put\ndup /FontName get exch definefont pop\nmark currentfile closefile\n");
    [clear.into_bytes(), crypt(&private, 55665), format!("{}\ncleartomark\n", "0".repeat(64)).into_bytes()]
}
#[test]
fn a_figure_keeps_the_order_of_its_font() {
    // The installed font has another glyph at code 1 than the one in the figure.
    let figure = |encoding: &str| {
        let parts = type1("beta");
        let mut objects = [
            "<</Type/Catalog/Pages 2 0 R>>".into(),
            "<</Type/Pages/Kids[3 0 R]/Count 1>>".into(),
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 90 90]/Contents 4 0 R/Resources<</Font<</F 5 0 R>>>>>>".into(),
            "<</Length 29>>\nstream\nBT /F 9 Tf 9 9 Td <01> Tj ET \nendstream".into(),
            format!("<</Type/Font/Subtype/Type1/BaseFont/ABCDEF+Fig/FirstChar 1/LastChar 1/Widths[500]/FontDescriptor 6 0 R{encoding}>>"),
            "<</Type/FontDescriptor/FontName/ABCDEF+Fig/Flags 4/FontBBox[0 0 500 500]/ItalicAngle 0/Ascent 500/Descent 0/CapHeight 500/StemV 50/CharSet( /beta /alpha)/FontFile 7 0 R>>".into(),
        ].map(String::into_bytes).to_vec();
        let head = format!("<</Length {}/Length1 {}/Length2 {}/Length3 {}>>\nstream\n", parts.concat().len(), parts[0].len(), parts[1].len(), parts[2].len());
        objects.push([head.as_bytes(), &parts.concat(), b"\nendstream"].concat());
        let (mut file, mut table) = (b"%PDF-1.5\n".to_vec(), format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1));
        for (index, body) in objects.iter().enumerate() {
            table += &format!("{:010} 00000 n \n", file.len());
            file.extend([format!("{} 0 obj\n", index + 1).as_bytes(), body, b"\nendobj\n"].concat());
        }
        let start = file.len();
        file.extend(format!("{table}trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n", objects.len() + 1).bytes());
        file
    };
    let installed = type1("alpha");
    let pfb = installed.iter().zip([1u8, 2, 1]).flat_map(|(part, kind)| [&[128, kind], &(part.len() as u32).to_le_bytes()[..], part].concat()).chain([128, 3]).collect::<Vec<u8>>();
    let document = |encoding: &str, pdftex: i32| {
        let files = Files::from([("fig.pdf", figure(encoding)), ("fig.pfb", pfb.clone()), ("pdftex.map", b"fig Fig <fig.pfb\n".to_vec())]);
        let page = vec![special(&format!("pdf:pitexorigin 0 0 {pdftex}")), special("pdf:image (fig.pdf)")];
        written(1000, &[page.clone(), page], files).0
    };
    let pdf = document("", 1);
    let font = object(&pdf, "/F");
    assert!(font.contains("/Differences[ 1/beta]"), "{font}");
    assert!(font.contains("/BaseFont/Fig"), "{font}");
    // A figure that names its glyphs is as it was.
    let pdf = document("/Encoding<</Type/Encoding/Differences[1/alpha]>>", 1);
    assert_eq!(object(&pdf, "/F").matches("alpha").count(), 1);
    assert!(!object(&pdf, "/F").contains("beta"));
    // The encoding that cairo names may lack the glyphs. XeLaTeX shows them all the same, pdfLaTeX does not.
    for (pdftex, name) in [(1, "/BaseFont/Fig"), (0, "/BaseFont/ABCDEF+Fig")] {
        let pdf = document("/Encoding/WinAnsiEncoding", pdftex);
        assert!(object(&pdf, "/F").replace(' ', "").contains(name), "{pdf}");
    }
}

#[test]
fn colours_do_not_pass_between_a_page_and_its_forms() {
    let stack = |text: &str| special(&format!("pdfcolorstack 0 {text}"));
    let form = |id: u8, content: Vec<Vec<u8>>| {
        let begin = special(&format!("pdf:bxobj @pitexform{id} width 10pt height 10pt depth 0pt"));
        [vec![begin], content, vec![special("pdf:exobj << >>")]].concat()
    };
    // XDV has a form in front of its page. The first one leaves its color on the stack.
    let page = [
        form(1, vec![stack("push (1 0 0 rg)")]),
        form(2, vec![stack("push (0 1 0 rg)"), stack("pop"), stack("pop")]),
        vec![stack("push (0 0 1 rg)"), special("pdf:uxobj @pitexform1"), stack("pop")],
    ].concat();
    let (pdf, warnings) = written(1000, &[page.clone(), page], Files::new());
    assert_eq!(warnings, "");
    let streams: Vec<Vec<&str>> = pdf.split("\nstream\n").skip(1).map(|stream| {
        let content = stream.split("endstream").next().unwrap();
        content.lines().filter(|line| line.contains("rg") || line.ends_with('G')).collect()
    }).filter(|colors: &Vec<&str>| !colors.is_empty()).collect();
    let [first, second, page] = [vec!["1 0 0 rg"], vec!["0 1 0 rg", "1 0 0 rg", "0 g 0 G"], vec!["0 g 0 G", "0 0 1 rg", "0 g 0 G"]];
    assert_eq!(streams, [&first, &second, &page, &first, &second, &page].map(Clone::clone));
}
