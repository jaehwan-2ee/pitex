// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
// Original PDF inclusion policy and compatible mapped-Type1 font substitution.
use super::*;
use std::collections::BTreeMap;
#[derive(Default)]
pub struct Policy {
    pub fatal: bool,
    /// The document is pdfLaTeX's.
    pub pdftex: bool,
    pub page_groups: BTreeMap<i32, usize>,
    font_programs: BTreeMap<String, i32>,
}
unsafe fn warning(c: *mut conv_ctx, key: &str, message: &str) {
    let key = std::ffi::CString::new(key).unwrap();
    let message = std::ffi::CString::new(message).unwrap();
    warn_once(c, key.as_ptr(), b"%s\0".as_ptr().cast(), message.as_ptr());
}
pub unsafe fn version(
    c: *mut conv_ctx,
    doc: *mut pr_doc,
    file: *const ::core::ffi::c_char,
) -> bool {
    let source = pr_version(doc);
    let requested = (*(*c).document).backend.requested_version;
    if source <= requested {
        return true;
    }
    let legacy = (*(*c).document)
        .backend
        .integer("pdfoptionpdfinclusionerrorlevel");
    let level = if legacy != 0 {
        legacy
    } else {
        (*(*c).document).backend.integer("pdfinclusionerrorlevel")
    };
    let filename = std::ffi::CStr::from_ptr(file).to_string_lossy();
    if level >= 0 {
        warning(
            c,
            &format!("pdf-version-{filename}"),
            &format!(
                "PDF inclusion: {} has PDF version {}.{}, newer than requested {}.{}",
                filename,
                source / 10,
                source % 10,
                requested / 10,
                requested % 10
            ),
        );
    }
    if level > 0 {
        (*(*c).document).inclusion.fatal = true;
        false
    } else {
        true
    }
}
pub unsafe fn used(c: *mut conv_ctx, image: *mut cached_image, page: i32, box_kind: i32) {
    if image.is_null() || !(*image).pdf || (*image).doc.is_null() {
        return;
    }
    let mut info = pr_page_info {
        box_0: [0.; 4],
        rotate: 0,
        page: std::ptr::null_mut(),
        resources: std::ptr::null_mut(),
    };
    if !pr_page(
        (*image).doc,
        pr_normalize_page((*image).doc, page) - 1,
        if box_kind != 0 {
            box_kind
        } else {
            PR_BOX_CROP as i32
        },
        &mut info,
    ) {
        return;
    }
    if pr_get((*image).doc, info.page, b"Group\0".as_ptr().cast()).is_null() {
        return;
    }
    let current = (*c).this_page;
    let count = (*(*c).document)
        .inclusion
        .page_groups
        .entry(current)
        .or_default();
    *count += 1;
    if *count > 1
        && (*(*c).document)
            .backend
            .integer("pdfsuppresswarningpagegroup")
            <= 0
    {
        warning(
            c,
            &format!("pdf-page-group-{current}"),
            "PDF inclusion: multiple page groups on one page; imported Form groups remain isolated",
        );
    }
}
unsafe fn name(doc: *mut pr_doc, dict: *mut pr_obj, key: &'static [u8]) -> Option<String> {
    let value = pr_get(doc, dict, key.as_ptr().cast());
    if value.is_null() || (*value).type_0 != PR_NAME {
        return None;
    }
    Some(
        String::from_utf8_lossy(std::slice::from_raw_parts(
            (*value).u.str_0.s.cast::<u8>(),
            (*value).u.str_0.len,
        ))
        .into_owned(),
    )
}
unsafe fn font_dictionary(
    imp: *mut pdfw_import,
    out: *mut pbuf,
    source: *mut pr_obj,
    skip: &[&str],
) {
    if source.is_null() || (*source).type_0 != PR_DICT {
        return;
    }
    for index in 0..(*source).u.dict.n {
        let key = *(*source).u.dict.keys.add(index as usize);
        let key_text = std::ffi::CStr::from_ptr(key).to_string_lossy();
        if skip.iter().any(|item| *item == key_text) {
            continue;
        }
        pdfw_name(out, key);
        pbuf_putc(out, b' ' as i32);
        pdfw_import_value(imp, out, *(*source).u.dict.vals.add(index as usize));
        pbuf_putc(out, b'\n' as i32);
    }
}
/// Whether a font dictionary names an encoding for all codes, and the names it gives for single ones.
unsafe fn encoding(doc: *mut pr_doc, font: *mut pr_obj) -> (bool, Vec<(usize, String)>) {
    let encoding = pr_get(doc, font, b"Encoding\0".as_ptr().cast());
    if encoding.is_null() || (*encoding).type_0 != PR_DICT {
        return (!encoding.is_null() && (*encoding).type_0 == PR_NAME, Vec::new());
    }
    let list = pr_get(doc, encoding, b"Differences\0".as_ptr().cast());
    let (mut names, mut code) = (Vec::new(), 0);
    if !list.is_null() && (*list).type_0 == PR_ARRAY {
        for i in 0..(*list).u.arr.n as usize {
            let item = pr_resolve(doc, *(*list).u.arr.items.add(i));
            if item.is_null() {
                continue;
            }
            if (*item).type_0 == PR_INT {
                code = (*item).u.i;
            } else if (*item).type_0 == PR_NAME {
                if (0..256).contains(&code) {
                    let name = std::slice::from_raw_parts((*item).u.str_0.s.cast::<u8>(), (*item).u.str_0.len);
                    names.push((code as usize, String::from_utf8_lossy(name).into_owned()));
                }
                code = code.saturating_add(1);
            }
        }
    }
    (name(doc, encoding, b"BaseEncoding\0").is_some(), names)
}
unsafe fn embedded_program(doc: *mut pr_doc, descriptor: *mut pr_obj) -> Option<*mut pr_obj> {
    [&b"FontFile\0"[..], b"FontFile3\0"]
        .into_iter()
        .map(|key| pr_get(doc, descriptor, key.as_ptr().cast()))
        .find(|file| !file.is_null() && (**file).type_0 == PR_STREAM)
}
unsafe fn embedded_encoding(doc: *mut pr_doc, descriptor: *mut pr_obj) -> Option<Vec<Option<String>>> {
    let mut data = pbuf { data: std::ptr::null_mut(), len: 0, cap: 0 };
    let decoded = pr_stream_decode(doc, embedded_program(doc, descriptor)?, &raw mut data) && data.len > 0;
    let codes = decoded.then(|| font_subset::program_encoding(std::slice::from_raw_parts(data.data, data.len))).flatten();
    pbuf_free(&raw mut data);
    codes
}
pub unsafe fn fonts(
    c: *mut conv_ctx,
    doc: *mut pr_doc,
    resources: *mut pr_obj,
    imp: *mut pdfw_import,
) {
    if (*(*c).document).backend.integer("pdfinclusioncopyfonts") > 0 {
        return;
    }
    let fonts = pr_get(doc, resources, b"Font\0".as_ptr().cast());
    if fonts.is_null() || (*fonts).type_0 != PR_DICT {
        return;
    }
    for index in 0..(*fonts).u.dict.n {
        let reference = *(*fonts).u.dict.vals.add(index as usize);
        if reference.is_null() || (*reference).type_0 != PR_REF {
            continue;
        }
        let source = pr_resolve(doc, reference);
        if name(doc, source, b"Subtype\0").as_deref() != Some("Type1") {
            continue;
        }
        let Some(base) = name(doc, source, b"BaseFont\0") else {
            continue;
        };
        let canonical = if base.len() > 7
            && base.as_bytes()[6] == b'+'
            && base.as_bytes()[..6].iter().all(u8::is_ascii_uppercase)
        {
            &base[7..]
        } else {
            &base
        };
        let Ok(psname) = std::ffi::CString::new(canonical) else {
            continue;
        };
        let map = font_map_ps_lookup((*(*c).w).fonts, psname.as_ptr());
        if map.is_null() || (*map).fontfile.is_null() {
            continue;
        }
        let file = std::ffi::CStr::from_ptr((*map).fontfile)
            .to_string_lossy()
            .into_owned();
        if (*map).slant.abs() > 1e-9
            || ((*map).extend - 1.).abs() > 1e-9
            || [".ttf", ".otf", ".ttc"]
                .iter()
                .any(|extension| file.to_ascii_lowercase().ends_with(extension))
        {
            continue;
        }

        let local = font_type1((*(*c).w).fonts, (*map).fontfile, (*c).warnings);
        if local.is_null() || !(*local).ok {
            continue;
        }
        let descriptor = pr_get(doc, source, b"FontDescriptor\0".as_ptr().cast());
        if descriptor.is_null() || (*descriptor).type_0 != PR_DICT {
            continue;
        }
        // Codes without a name mean the order of the embedded program, and the installed one may have another.
        let (named, differences) = encoding(doc, source);
        // Figures of cairo name an encoding that their fonts do not have; viewers then take the order of the
        // embedded program. pdfTeX loses these glyphs, xdvipdfmx does not.
        if named && !(*(*c).document).inclusion.pdftex {
            continue;
        }
        let codes = if named { None } else { embedded_encoding(doc, descriptor) };
        if codes.is_none() && !named && differences.is_empty() && embedded_program(doc, descriptor).is_some() {
            continue;
        }
        // Embed only the glyphs the included page lists in its CharSet.
        let charset = pr_get(doc, descriptor, b"CharSet\0".as_ptr().cast());
        let charset = (!charset.is_null() && (*charset).type_0 == PR_STRING)
            .then(|| std::slice::from_raw_parts((*charset).u.str_0.s.cast::<u8>(), (*charset).u.str_0.len));
        let key = format!("{file}\0{}", String::from_utf8_lossy(charset.unwrap_or_default()));
        let program = if let Some(object) = (*(*c).document).inclusion.font_programs.get(&key) {
            *object
        } else {
            let object = pdfw_alloc((*c).pw);
            let data = std::slice::from_raw_parts((*local).data, (*local).len1 + (*local).len2 + (*local).len3);
            let (clear, rest) = data.split_at((*local).len1);
            let (binary, trailer) = rest.split_at((*local).len2);
            let subset = charset.and_then(|names| {
                font_subset::subset_type1(binary, &names.split(|&b| b == b'/' || b.is_ascii_whitespace()).filter(|n| !n.is_empty()).collect())
            });
            let binary = subset.as_deref().unwrap_or(binary);
            let dict = std::ffi::CString::new(format!(
                "/Length1 {}/Length2 {}/Length3 {}",
                clear.len(),
                binary.len(),
                trailer.len()
            ))
            .unwrap();
            let program = [clear, binary, trailer].concat();
            pdfw_stream(
                (*c).pw,
                object,
                dict.as_ptr(),
                program.as_ptr().cast(),
                program.len(),
                true,
            );
            (*(*c).document)
                .inclusion
                .font_programs
                .insert(key, object);
            object
        };
        let output_descriptor = pdfw_alloc((*c).pw);
        pdfw_begin((*c).pw, output_descriptor);
        let out = pdfw_out((*c).pw);
        pbuf_puts(out, b"<<\0".as_ptr().cast());
        font_dictionary(
            imp,
            out,
            descriptor,
            &["FontFile", "FontFile2", "FontFile3", "FontName"],
        );
        pbuf_puts(out, b"/FontName\0".as_ptr().cast());
        pdfw_name(out, (*local).fontname.as_ptr());
        pbuf_printf(out, b"/FontFile %d 0 R>>\0".as_ptr().cast(), program);
        pdfw_end((*c).pw);
        let output_font = pdfw_alloc((*c).pw);
        pdfw_begin((*c).pw, output_font);
        pbuf_puts(out, b"<<\0".as_ptr().cast());
        let replaced: &[&str] = if codes.is_some() { &["BaseFont", "FontDescriptor", "Encoding"] } else { &["BaseFont", "FontDescriptor"] };
        font_dictionary(imp, out, source, replaced);
        if let Some(mut codes) = codes {
            for (code, name) in differences {
                codes[code] = Some(name);
            }
            pbuf_puts(out, b"/Encoding<</Type/Encoding/Differences[\0".as_ptr().cast());
            for (code, name) in codes.into_iter().enumerate() {
                let Some(name) = name.and_then(|name| std::ffi::CString::new(name).ok()) else { continue };
                pbuf_printf(out, b" %d\0".as_ptr().cast(), code as ::core::ffi::c_int);
                pdfw_name(out, name.as_ptr());
            }
            pbuf_puts(out, b"]>>\0".as_ptr().cast());
        }
        pbuf_puts(out, b"/BaseFont\0".as_ptr().cast());
        pdfw_name(out, (*local).fontname.as_ptr());
        pbuf_printf(
            out,
            b"/FontDescriptor %d 0 R>>\0".as_ptr().cast(),
            output_descriptor,
        );
        pdfw_end((*c).pw);
        pdfw_import_redirect(imp, (*reference).u.ref_0.num, output_font);
    }
}
/// Where `pdf:image` draws an XObject, as dvipdfmx's `scale_to_fit`: the part
/// that `bbox` selects (in the image's bp, or the page's user space) fills the
/// width and height. Returns the matrix applied before the reference point and
/// that part as a rectangle in the XObject's space, for `clip`.
pub unsafe fn image_placement(
    pdf: bool,
    natural: [f64; 4],
    bbox: Option<[f64; 4]>,
    width: f64,
    height: f64,
    matrix: Option<mat>,
) -> (mat, [f64; 4]) {
    let bbox = bbox.filter(|b| b[2] > b[0] && b[3] > b[1]);
    let part = bbox.unwrap_or(natural);
    let (pw, ph) = (part[2] - part[0], part[3] - part[1]);
    let (sx, sy) = if matrix.is_none() && width > 0. && height > 0. {
        (width / pw, height / ph)
    } else if matrix.is_none() && width > 0. {
        (width / pw, width / pw)
    } else if matrix.is_none() && height > 0. {
        (height / ph, height / ph)
    } else if !pdf && bbox.is_some() {
        // Without a size, dvipdfmx draws the whole raster at the bbox's size.
        (pw / natural[2], ph / natural[3])
    } else {
        (1., 1.)
    };
    // With a matrix and no bbox, a PDF page keeps its own origin.
    let origin = if matrix.is_some() && bbox.is_none() { [0., 0.] } else { [part[0], part[1]] };
    let mut place = mat_mul(
        mat_translate(-origin[0], -origin[1]),
        mat { a: sx, b: 0., c: 0., d: sy, e: 0., f: 0. },
    );
    if let Some(m) = matrix {
        place = mat_mul(place, m);
    }
    if pdf {
        return (place, part);
    }
    // A raster image is drawn in the unit square.
    let (w, h) = (natural[2], natural[3]);
    (
        mat_mul(mat { a: w, b: 0., c: 0., d: h, e: 0., f: 0. }, place),
        [part[0] / w, part[1] / h, part[2] / w, part[3] / h],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn point(m: mat, x: f64, y: f64) -> [f64; 2] {
        [x * m.a + y * m.c + m.e, x * m.b + y * m.d + m.f]
    }
    fn near(a: [f64; 2], b: [f64; 2]) -> bool {
        (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9
    }
    #[test]
    fn a_jfif_header_hides_the_exif_resolution() {
        let segment = |marker: u8, body: &[u8]| {
            [&[0xff, marker], &(body.len() as u16 + 2).to_be_bytes()[..], body].concat()
        };
        let jfif = |unit: u8, x: u8, y: u8| {
            segment(0xe0, &[b"JFIF\0\x01\x01".as_slice(), &[unit, 0, x, 0, y, 0, 0]].concat())
        };
        // Big-endian TIFF with XResolution = YResolution = 300 per inch.
        let exif = segment(0xe1, b"Exif\0\0MM\0*\0\0\0\x08\0\x02\x01\x1a\0\x05\0\0\0\x01\0\0\0\x26\x01\x1b\0\x05\0\0\0\x01\0\0\0\x26\0\0\0\0\0\0\x01\x2c\0\0\0\x01");
        let jpeg = |segments: &[&[u8]]| {
            let frame = segment(0xc0, &[8, 0, 40, 0, 60, 1, 1, 0x11, 0]);
            [&[0xff, 0xd8], segments.concat().as_slice(), &frame].concat()
        };
        let dpi = |segments: &[&[u8]]| unsafe {
            let file = jpeg(segments);
            let mut info: crate::shared_imginfo::pitex_img_info = std::mem::zeroed();
            assert_eq!(crate::shared_imginfo::pitex_img_info_read(file.as_ptr(), file.len(), &mut info), 0);
            assert_eq!((info.width, info.height), (60, 40));
            (info.xdpi, info.ydpi)
        };
        assert_eq!(dpi(&[&exif]), (300., 300.));
        assert_eq!(dpi(&[&jfif(1, 150, 150), &exif]), (150., 150.));
        // Without a unit the header gives no resolution, only the default.
        assert_eq!(dpi(&[&jfif(0, 1, 1), &exif]), (72., 72.));
        assert_eq!(dpi(&[&jfif(0, 1, 2)]), (72., 72.));
        // pdfTeX cuts dots per centimetre to whole dots per inch; XeTeX does not.
        let density = |body: &[u8], pdftex: bool| unsafe {
            let file = jpeg(&[body]);
            let mut info: crate::shared_imginfo::pitex_img_info = std::mem::zeroed();
            (info.xdpi, info.ydpi) = (72., 72.);
            assert_eq!(crate::shared_imginfo::jpeg_info(file.as_ptr(), file.len(), &mut info, pdftex), 0);
            (info.xdpi, info.ydpi)
        };
        assert_eq!(density(&jfif(2, 118, 79), true), (299., 200.));
        assert_eq!(density(&jfif(2, 118, 79), false), (118. * 2.54, 79. * 2.54));
        assert_eq!(density(&jfif(1, 150, 96), true), (150., 96.));
        // The same TIFF with a unit, and tenths / 10 dots.
        let resolution = |unit: u8, tenths: u16| {
            segment(0xe1, &[
                b"Exif\0\0MM\0*\0\0\0\x08\0\x03\x01\x1a\0\x05\0\0\0\x01\0\0\0\x32\x01\x1b\0\x05\0\0\0\x01\0\0\0\x32\x01\x28\0\x03\0\0\0\x01\0".as_slice(),
                &[unit, 0, 0, 0, 0, 0, 0, 0, 0], &tenths.to_be_bytes(), &[0, 0, 0, 10],
            ].concat())
        };
        // It cuts the EXIF value first: 118.9 per cm is 118, and 299.72 is 299.
        assert_eq!(density(&resolution(3, 1189), true), (299., 299.));
        assert_eq!(density(&resolution(2, 3009), true), (300., 300.));
        assert_eq!(density(&resolution(2, 3009), false), (300.9, 300.9));
        // Less than one dot is no density.
        assert_eq!(density(&resolution(2, 5), true), (72., 72.));
    }
    /// Imports the resources of page 1 of a PDF made of `objects` (3 is the page) and
    /// returns the new objects.
    unsafe fn imported(objects: &[&str]) -> String {
        let mut file = String::from("%PDF-1.5\n");
        let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for (index, body) in objects.iter().enumerate() {
            table += &format!("{:010} 00000 n \n", file.len());
            file += &format!("{} 0 obj\n{body}\nendobj\n", index + 1);
        }
        let start = file.len();
        file += &format!("{table}trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n", objects.len() + 1);
        let doc = pr_open(file.as_ptr(), file.len());
        let mut info: pr_page_info = std::mem::zeroed();
        assert!(pr_page(doc, 0, PR_BOX_CROP as i32, &mut info));
        let mut out: pbuf = std::mem::zeroed();
        let mut resources: pbuf = std::mem::zeroed();
        let writer = pdfw_new(&raw mut out);
        let imp = pdfw_import_begin(writer, doc);
        pdfw_import_value(imp, &raw mut resources, info.resources);
        pdfw_import_end(imp);
        let text = [&resources, &out].map(|b| String::from_utf8_lossy(std::slice::from_raw_parts(b.data, b.len)).into_owned());
        pbuf_free(&raw mut resources);
        pbuf_free(&raw mut out);
        pdfw_free(writer);
        pr_close(doc);
        text.concat()
    }
    #[test]
    fn resources_may_have_the_names_of_page_entries() {
        for name in ["B", "Parent", "Metadata", "Thumb", "Annots", "PieceInfo", "StructParents"] {
            let fonts = format!("<</{name} 5 0 R>>");
            let glyphs = format!("<</{name} 6 0 R>>");
            let page = |fonts: &str| format!(
                "<</Type/Page/Parent 2 0 R/MediaBox[0 0 9 9]/Resources<</Font {fonts}/ExtGState<</{name}<</LW 7>>>>>>>>");
            for (font_map, glyph_map) in [("4 0 R", "7 0 R"), (fonts.as_str(), glyphs.as_str())] {
                let text = unsafe { imported(&[
                    "<</Type/Catalog/Pages 2 0 R>>",
                    "<</Type/Pages/Kids[3 0 R]/Count 1>>",
                    &page(font_map),
                    &fonts,
                    &format!("<</Type/Font/Subtype/Type3/CharProcs {glyph_map}>>"),
                    "<</Length 6>>\nstream\n(mark)\nendstream",
                    &glyphs,
                ]) };
                assert!(text.contains(&format!("/{name} <</LW 7>>")), "{text}");
                assert_eq!(text.matches(&format!("/{name} ")).count(), 3, "{text}");
                assert!(text.contains("/Subtype /Type3") && text.contains("(mark)"), "{text}");
            }
        }
    }
    #[test]
    fn importing_resources_does_not_reach_the_page_tree() {
        // A form and an optional-content dictionary that lead to pages, and a page met on the way.
        let text = unsafe { imported(&[
            "<</Type/Catalog/Pages 2 0 R>>",
            "<</Type/Pages/Kids[3 0 R 6 0 R]/Count 2>>",
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 9 9]/Resources<</Parent 2 0 R/XObject<</X 4 0 R>>/Properties<</P 5 0 R>>>>>>",
            "<</Type/XObject/Subtype/Form/BBox[0 0 9 9]/StructParents 1/PieceInfo<</Page 6 0 R>>/Metadata 7 0 R/Length 0>>\nstream\n\nendstream",
            "<</Type/OCG/Name(layer)/Parent 2 0 R/Page 3 0 R>>",
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 9 9]/Second true>>",
            "<</Length 3>>\nstream\nXMP\nendstream",
        ]) };
        assert!(text.contains("(layer)") || text.contains("<6C61796572>"), "{text}");
        for absent in ["/Parent", "/Pages", "/Kids", "/Second", "/PieceInfo", "/StructParents", "XMP"] {
            assert!(!text.contains(absent), "{absent}: {text}");
        }
    }
    #[test]
    fn a_name_map_does_not_lead_to_the_page_tree() {
        // `Parent` is a name here, and so is copied, but not what it leads to.
        for map in ["<</Parent 2 0 R/G<</LW 7>>>>", "2 0 R", "3 0 R"] {
            let text = unsafe { imported(&[
                "<</Type/Catalog/Pages 2 0 R>>",
                "<</Type/Pages/Kids[3 0 R 4 0 R]/Count 2>>",
                &format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 9 9]/Resources<</ExtGState {map}>>>>"),
                "<</Type/Page/Parent 2 0 R/MediaBox[0 0 9 9]/Second true>>",
            ]) };
            assert_eq!(text.contains("/G <</LW 7>>"), map.contains("/G"), "{text}");
            assert!(!text.contains("/Kids") && !text.contains("/Second"), "{map}: {text}");
        }
    }
    #[test]
    fn image_bbox_selects_the_part_that_fills_the_size() {
        unsafe {
            // A 120 x 80 bp raster trimmed to 20 15 115 70, then 190 bp wide.
            let (m, r) = image_placement(false, [0., 0., 120., 80.], Some([20., 15., 115., 70.]), 190., 0., None);
            assert!(near(point(m, r[0], r[1]), [0., 0.]));
            assert!(near(point(m, r[2], r[3]), [190., 110.]));
            assert!(near(point(m, 0., 0.), [-40., -30.]));
            // No size: like dvipdfmx, the whole raster gets the part's size.
            let (m, r) = image_placement(false, [0., 0., 120., 80.], Some([20., 15., 115., 70.]), 0., 0., None);
            assert!(near(point(m, r[0], r[1]), [0., 0.]));
            assert!(near(point(m, 1., 1.), [95. * 100. / 120., 55. * 65. / 80.]));
            // A PDF page with its box at 100 100 and a bbox in its user space.
            let (m, r) = image_placement(true, [100., 100., 300., 200.], Some([150., 120., 250., 170.]), 50., 0., None);
            assert_eq!(r, [150., 120., 250., 170.]);
            assert!(near(point(m, 150., 120.), [0., 0.]));
            assert!(near(point(m, 250., 170.), [50., 25.]));
            // Without a bbox the whole image fills the size, as before.
            let (m, r) = image_placement(false, [0., 0., 120., 80.], None, 60., 0., None);
            assert_eq!(r, [0., 0., 1., 1.]);
            assert!(near(point(m, 1., 1.), [60., 40.]));
            let (m, _) = image_placement(true, [100., 100., 300., 200.], None, 0., 50., None);
            assert!(near(point(m, 100., 100.), [0., 0.]));
            assert!(near(point(m, 300., 200.), [100., 50.]));
        }
    }
}
