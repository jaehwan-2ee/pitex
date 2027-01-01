// Original Pitex font-resource and text-extraction services (ISO 32000).
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use std::collections::{BTreeMap, BTreeSet};
#[derive(Default)]
pub struct State {
    pub bitmaps: bitmap_fonts::State,
    pub table: *mut font_table,
    attributes: BTreeMap<i32, String>,
    included: BTreeMap<i32, BTreeSet<u32>>,
    objects: BTreeMap<i32, i32>,
    no_unicode: BTreeSet<i32>,
    pub letterspace: BTreeMap<i32, f64>,
    interword: bool,
    space_object: i32,
    last_glyph: Option<(f64, f64, f64)>,
    fallback: String,
    namespace: String,
    /// The glyph of each character code of the TeX fonts whose map line names a TrueType or OpenType file,
    /// by slot and by PDF font. They are written like the fonts of XeTeX, which glyph numbers address.
    encoded_slots: BTreeMap<usize, [u16; 256]>,
    encoded: BTreeMap<i32, [u16; 256]>,
}
unsafe fn append(out: *mut pbuf, text: &str) {
    pbuf_append(out, text.as_ptr().cast(), text.len());
}
pub unsafe fn resource(c: *mut conv_ctx, font: i32) -> String {
    let source = (*(*c).pfonts.offset(font as isize)).font_id;
    let prefix = if source < 0 {
        format!("V{}", -source)
    } else {
        format!("F{}", source + 1)
    };
    if (*(*c).document).backend.integer("pdfuniqueresname") > 0 {
        format!("{prefix}{}", namespace(c))
    } else {
        prefix
    }
}
pub unsafe fn namespace(c: *mut conv_ctx) -> String {
    let state = &mut *(*c).font_output;
    if state.namespace.is_empty() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        state.namespace = format!("P{:X}{:X}", std::process::id(), stamp);
    }
    state.namespace.clone()
}
pub unsafe fn allow_unicode(c: *mut conv_ctx, p: *mut pdf_font) -> bool {
    // Without it nobody could tell the characters: such a font has no encoding with glyph names.
    if (*(*c).font_output).encoded.contains_key(&(*p).obj) {
        return true;
    }
    (*(*c).document).backend.integer("pdfgentounicode") > 0
        && !(*(*c).font_output).no_unicode.contains(&(*p).font_id)
}
pub unsafe fn object(c: *mut conv_ctx, id: i32) -> i32 {
    (*(*c).font_output)
        .objects
        .get(&id)
        .copied()
        .unwrap_or_else(|| pdfw_alloc((*c).pw))
}
pub unsafe fn attributes(c: *mut conv_ctx, p: *mut pdf_font, out: *mut pbuf) {
    let Some(text) = (*(*c).font_output).attributes.get(&(*p).font_id).cloned() else {
        return;
    };
    let text = pdf_document::pdftex_references(&text);
    let rendered = subst_names(c, text.as_ptr().cast(), text.len(), 0., 0.);
    let text = std::ffi::CStr::from_ptr(rendered).to_string_lossy();
    let text = text.trim().strip_prefix("<<").unwrap_or(&text).trim();
    let text = text.strip_suffix(">>").unwrap_or(text).trim();
    append(out, text);
    free(rendered.cast());
}
/// Prepares a TeX font whose map line names a TrueType or OpenType file. False for other files, and for one
/// that cannot be read.
pub unsafe fn setup_encoded(c: *mut conv_ctx, s: *mut font_slot) -> bool {
    let map = &*(*s).map;
    let name = std::ffi::CStr::from_ptr(map.fontfile).to_bytes().to_ascii_lowercase();
    if ![b".ttf", b".otf", b".ttc"].iter().any(|end| name.ends_with(*end)) || !(*(*s).tfm).ok {
        return false;
    }
    let face = font_native((*(*c).w).fonts, map.fontfile, 0, (*c).warnings);
    if !(*face).ok {
        return false;
    }
    let encoding = if map.encfile.is_null() { std::ptr::null_mut() } else { font_enc((*(*c).w).fonts, map.encfile) };
    let encoding = encoding.as_ref().filter(|encoding| encoding.ok);
    let program = std::slice::from_raw_parts((*face).sfnt, (*face).sfnt_len);
    let Some(glyphs) = font_subset::encoded_glyphs(program, encoding, &(*(*c).document).backend) else {
        return false;
    };
    (*s).nf = face;
    (*s).enc = encoding.map_or(std::ptr::null_mut(), |encoding| std::ptr::from_ref(encoding).cast_mut());
    (*s).extend = if map.extend > 0. { map.extend } else { 1. };
    (*s).slant = map.slant;
    (*s).kind = FS_NATIVE;
    (*(*c).font_output).encoded_slots.insert(s as usize, glyphs);
    true
}
pub unsafe fn draw_encoded(c: *mut conv_ctx, s: *mut font_slot, code: usize, h: f64, v: f64) {
    if (*s).tfm.is_null() || !(*(*s).tfm).exists[code] {
        return;
    }
    let Some(glyph) = (*(*c).font_output).encoded_slots.get(&(s as usize)).map(|glyphs| glyphs[code]) else {
        return;
    };
    let index = pdf_font_for(c, s);
    let font = (*c).pfonts.offset(index as isize);
    if (glyph as i32) < (*font).nused {
        *(*font).used.offset(glyph as isize) = 1;
    }
    let width = glyph_width(c, font, glyph as i32);
    let (x, y) = (X(c, h + (*s).letterspace / 2.), Y(c, v));
    emit_glyph(c, index, (*s).size * (*c).conv, (*s).extend * (*c).expansion, (*s).slant, x, y, glyph.to_be_bytes().as_ptr(), 2, width);
}
/// The width of a glyph in thousandths: TeX's own for a font of the font map.
pub unsafe fn glyph_width(c: *mut conv_ctx, p: *mut pdf_font, glyph: i32) -> f64 {
    if let Some(glyphs) = (*(*c).font_output).encoded.get(&(*p).obj) {
        let tfm = &*(*p).tfm;
        if let Some(code) = (0..256).find(|&code| glyphs[code] as i32 == glyph && tfm.exists[code]) {
            return tfm.width[code] as f64 / 1048.576;
        }
    }
    native_advance((*p).nf, glyph) as f64 * 1000. / (*(*p).nf).units_per_em as f64
}
/// How far links reach above and below the baseline of text, for a size of 1. xdvipdfmx takes it from the font.
pub unsafe fn extent(p: &pdf_font) -> (f64, f64) {
    if !p.native || !p.tfm.is_null() {
        return (0.8, 0.2);
    }
    ((*p.nf).ascent / 1000., -(*p.nf).descent / 1000.)
}
/// Writes the characters of a font of the font map, by the names of its encoding. False for other fonts.
pub unsafe fn encoded_unicode(c: *mut conv_ctx, p: *mut pdf_font, object: i32) -> bool {
    let Some(glyphs) = (*(*c).font_output).encoded.get(&(*p).obj) else {
        return false;
    };
    let mut mappings = BTreeMap::new();
    for (code, &glyph) in glyphs.iter().enumerate().filter(|(_, glyph)| **glyph != 0) {
        if glyph as i32 >= (*p).nused || *(*p).used.offset(glyph as isize) == 0 {
            continue;
        }
        let name = (*p).enc.as_ref().map(|encoding| encoding.glyph[code]).filter(|name| !name.is_null());
        let named = name.and_then(|name| backend_options::glyph_unicode(&std::ffi::CStr::from_ptr(name).to_string_lossy(), &(*(*c).document).backend));
        let own = || char::from_u32(*(*(*p).nf).to_unicode.offset(glyph as isize)).filter(|character| *character != '\0');
        let value = named.or_else(|| Some(own()?.encode_utf16(&mut [0; 2]).iter().map(|unit| format!("{unit:04X}")).collect()));
        if let Some(value) = value {
            mappings.entry(glyph as usize).or_insert(value);
        }
    }
    backend_options::write_unicode(c, object, 4, &mappings.into_iter().collect::<Vec<_>>());
    true
}
pub unsafe fn mark_included(c: *mut conv_ctx, s: *mut font_slot, p: *mut pdf_font) {
    if let Some(glyphs) = (*(*c).font_output).encoded_slots.get(&(s as usize)).filter(|_| (*s).kind == FS_NATIVE && !(*s).tfm.is_null()) {
        (*(*c).font_output).encoded.insert((*p).obj, *glyphs);
    }
    let Some(included) = (*(*c).font_output).included.get(&(*s).k) else {
        return;
    };
    for character in included {
        if let Some(glyphs) = (*(*c).font_output).encoded.get(&(*p).obj) {
            let glyph = glyphs.get(*character as usize).copied().unwrap_or(0);
            if (glyph as i32) < (*p).nused {
                *(*p).used.offset(glyph as isize) = 1;
            }
        } else if (*p).native {
            for glyph in 0..(*p).nused {
                if *(*(*p).nf).to_unicode.offset(glyph as isize) == *character {
                    *(*p).used.offset(glyph as isize) = 1;
                }
            }
        } else if *character < 256 {
            *(*p).used.offset(*character as isize) = 1;
        }
    }
}
pub unsafe fn special(c: *mut conv_ctx, text: &str, x: f64, y: f64) -> bool {
    let Some(tail) = text.strip_prefix("pitex:") else {
        return false;
    };
    let (command, tail) = tail.split_once(' ').unwrap_or((tail, ""));
    match command {
        "font-letterspace" => {
            let mut fields = tail.split_whitespace();
            if let (Some(id), Some(delta), Some(size)) = (
                fields.next().and_then(|s| s.parse::<i32>().ok()),
                fields.next().and_then(|s| s.parse::<f64>().ok()),
                fields.next().and_then(|s| s.parse::<f64>().ok()),
            ) {
                (*(*c).font_output).letterspace.insert(id, delta);
                let slot = table_find((*(*c).font_output).table, id);
                if !slot.is_null() {
                    (*slot).letterspace = delta;
                }
            }
        }
        "font-attribute" => {
            if let Some((id, body)) = tail.split_once(' ') {
                if let Ok(id) = id.parse() {
                    (*(*c).font_output).attributes.insert(id, body.to_string());
                }
            }
        }
        "font-include" => {
            let mut fields = tail.split_whitespace();
            if let Some(id) = fields.next().and_then(|s| s.parse::<i32>().ok()) {
                let characters = (*(*c).font_output).included.entry(id).or_default();
                characters.extend(fields.filter_map(|s| s.parse::<u32>().ok()));
            }
        }
        "font-resource" => {
            if let Some((id, name)) = tail.split_once(' ') {
                if let Ok(id) = id.parse::<i32>() {
                    let name = name.trim();
                    let named = named_get(c, name.as_ptr().cast(), name.len(), true);
                    let object = (*named).obj;
                    (*named).written = true;
                    (*(*c).font_output).objects.insert(id, object);
                }
            }
        }
        "font-no-unicode" => {
            if let Ok(id) = tail.trim().parse() {
                (*(*c).font_output).no_unicode.insert(id);
            }
        }
        "interword-space" => {
            (*(*c).font_output).interword = tail.trim() == "on";
        }
        "fake-space" => {
            fake_space(c, x, y);
        }
        "space-font" => {
            (*(*c).font_output).fallback = tail.trim().to_owned();
        }
        _ => return false,
    }
    // Font-include/font-resource may be the only use of a font; force its PDF
    // dictionary and widths/CMap entries without adding anything to the page.
    if matches!(command, "font-include" | "font-resource") {
        if let Some(id) = tail
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<i32>().ok())
        {
            let slot = table_find((*(*c).font_output).table, id);
            if !slot.is_null() && matches!((*slot).kind, FS_TYPE1 | FS_NATIVE | FS_BITMAP) {
                let index = pdf_font_for(c, slot);
                let font = (*c).pfonts.offset(index as isize);
                mark_included(c, slot, font);
            }
        }
    }
    true
}
pub unsafe fn before_glyph(c: *mut conv_ctx, x: f64, y: f64, size: f64, width: f64) {
    let previous = (*(*c).font_output).last_glyph;
    if (*(*c).font_output).interword {
        if let Some((end, baseline, _)) = previous {
            if (y - baseline).abs() < size * 0.1 && x - end > size * 0.1 && x - end < size * 3. {
                fake_space(c, end, y);
            }
        }
    }
    (*(*c).font_output).last_glyph = Some((x + width, y, size));
}
pub unsafe fn new_page(c: *mut conv_ctx) {
    (*(*c).font_output).last_glyph = None;
}
unsafe fn ensure_space_font(c: *mut conv_ctx) -> i32 {
    if (*(*c).font_output).space_object > 0 {
        return (*(*c).font_output).space_object;
    }
    let object = pdfw_alloc((*c).pw);
    let glyph = pdfw_alloc((*c).pw);
    let unicode = pdfw_alloc((*c).pw);
    pdfw_stream(
        (*c).pw,
        glyph,
        std::ptr::null(),
        b"333 0 d0\n".as_ptr().cast(),
        9,
        false,
    );
    let cmap=b"/CIDInit/ProcSet findresource begin 12 dict begin begincmap /CIDSystemInfo<</Registry(Pitex)/Ordering(UCS)/Supplement 0>>def /CMapName/PitexSpace def /CMapType 2 def 1 begincodespacerange <00><FF> endcodespacerange 1 beginbfchar <20><0020> endbfchar endcmap CMapName currentdict/CMap defineresource pop end end\n";
    pdfw_stream(
        (*c).pw,
        unicode,
        std::ptr::null(),
        cmap.as_ptr().cast(),
        cmap.len(),
        true,
    );
    pdfw_begin((*c).pw, object);
    let dictionary=format!("<</Type/Font/Subtype/Type3/Name/PitexSpace/FontBBox[0 0 0 0]/FontMatrix[.001 0 0 .001 0 0]/CharProcs<</space {glyph} 0 R>>/Encoding<</Type/Encoding/Differences[32/space]>>/FirstChar 32/LastChar 32/Widths[333]/Resources<<>>/ToUnicode {unicode} 0 R>>");
    append(pdfw_out((*c).pw), &dictionary);
    pdfw_end((*c).pw);
    (*(*c).font_output).space_object = object;
    object
}
pub unsafe fn fake_space(c: *mut conv_ctx, x: f64, y: f64) {
    if !(*c).render || pdf_document::Document::text_clips(c) {
        return;
    }
    let fallback = (*(*c).font_output).fallback.clone();
    let mut resource = "PitexSpace".to_string();
    if !fallback.is_empty() {
        if let Ok(name) = std::ffi::CString::new(fallback) {
            let mut slot = table_find((*(*c).font_output).table, -1_000_000);
            if slot.is_null() {
                slot = new_slot(-1_000_000);
                (*slot).is_virtual = true;
                (*slot).name = strdup(name.as_ptr());
                (*slot).size = 65536.;
                setup_tfm_slot(c, slot);
                table_add((*(*c).font_output).table, slot);
            }
            if matches!((*slot).kind, FS_TYPE1 | FS_BITMAP) && (*(*slot).tfm).exists[32] {
                let index = pdf_font_for(c, slot);
                let font = (*c).pfonts.offset(index as isize);
                *(*font).used.offset(32) = 1;
                resource = self::resource(c, index);
            }
        }
    }
    if resource == "PitexSpace" {
        ensure_space_font(c);
    }
    text_end(c);
    let mode = pdf_document::Document::text_mode(c);
    let out = &raw mut (*cur(c)).content;
    append(
        out,
        &format!("BT /{resource} 1 Tf 3 Tr 1 0 0 1 {x:.6} {y:.6} Tm ( ) Tj {mode} Tr ET\n"),
    );
}
pub unsafe fn write_extra_resources(c: *mut conv_ctx, out: *mut pbuf) {
    let object = (*(*c).font_output).space_object;
    if object > 0 {
        append(out, &format!("/PitexSpace {object} 0 R"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_space_with_nul_fallback_font_does_not_panic() {
        unsafe {
            let mut pdf_out = pbuf {
                data: std::ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let pw = pdfw_new(&raw mut pdf_out);
            let mut ctx: conv_ctx = std::mem::zeroed();
            ctx.pw = pw;
            ctx.render = true;
            ctx.ntargets = 1;
            ctx.font_output = Box::into_raw(Box::new(State::default()));

            assert!(special(&raw mut ctx, "pitex:space-font foo\0bar", 0., 0.));
            fake_space(&raw mut ctx, 12., 34.);

            let content = std::slice::from_raw_parts(
                ctx.targets[0].content.data,
                ctx.targets[0].content.len,
            );
            let text = std::str::from_utf8(content).unwrap();
            assert!(text.contains("/PitexSpace 1 Tf"), "{text}");
            assert!((*ctx.font_output).space_object > 0);

            pbuf_free(&raw mut ctx.targets[0].content);
            drop(Box::from_raw(ctx.font_output));
            pdfw_free(pw);
            pbuf_free(&raw mut pdf_out);
        }
    }

    #[test]
    fn fake_space_restores_active_text_rendering_mode() {
        unsafe {
            let mut pdf_out = pbuf {
                data: std::ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let pw = pdfw_new(&raw mut pdf_out);
            let mut ctx: conv_ctx = std::mem::zeroed();
            ctx.pw = pw;
            ctx.render = true;
            ctx.ntargets = 1;
            ctx.font_output = Box::into_raw(Box::new(State::default()));
            ctx.document = Box::into_raw(Box::new(pdf_document::Document::default()));

            let raw = |ctx: &mut conv_ctx, s: &str| {
                pdf_document::Document::track_raw(ctx, s.as_ptr().cast(), s.len());
            };
            let take = |ctx: &mut conv_ctx| -> String {
                let slice = std::slice::from_raw_parts(
                    ctx.targets[0].content.data,
                    ctx.targets[0].content.len,
                );
                let out = std::str::from_utf8(slice).unwrap().to_string();
                ctx.targets[0].content.len = 0;
                out
            };

            // Outlined (2 Tr) and invisible (3 Tr) modes are restored after fake space.
            raw(&mut ctx, "q 2 Tr 1 w 1 0 0 RG");
            fake_space(&raw mut ctx, 10., 20.);
            let outlined = take(&mut ctx);
            assert!(outlined.contains("3 Tr 1 0 0 1 10.000000 20.000000 Tm ( ) Tj 2 Tr ET"), "{outlined}");

            raw(&mut ctx, "3 Tr");
            fake_space(&raw mut ctx, 12., 20.);
            let invisible = take(&mut ctx);
            assert!(invisible.contains("3 Tr 1 0 0 1 12.000000 20.000000 Tm ( ) Tj 3 Tr ET"), "{invisible}");

            // Clip modes 4..=7 suppress fake_space completely.
            raw(&mut ctx, "7 Tr");
            fake_space(&raw mut ctx, 14., 20.);
            assert!(take(&mut ctx).is_empty());

            // Restoring graphics state returns to 0 Tr.
            raw(&mut ctx, "Q");
            fake_space(&raw mut ctx, 16., 20.);
            let normal = take(&mut ctx);
            assert!(normal.contains("( ) Tj 0 Tr ET"), "{normal}");

            pbuf_free(&raw mut ctx.targets[0].content);
            drop(Box::from_raw(ctx.document));
            drop(Box::from_raw(ctx.font_output));
            pdfw_free(pw);
            pbuf_free(&raw mut pdf_out);
        }
    }
}
