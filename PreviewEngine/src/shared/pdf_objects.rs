// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
// Original PDF 1.5 object-stream and cross-reference-stream writer.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
fn cstring_no_nul(s: String) -> std::ffi::CString {
    std::ffi::CString::new(s).unwrap_or_else(|e| {
        let bytes: Vec<u8> = e.into_vec().into_iter().filter(|&b| b != 0).collect();
        // SAFETY: all interior NUL bytes were removed above.
        unsafe { std::ffi::CString::from_vec_unchecked(bytes) }
    })
}
#[derive(Clone, Copy)]
struct Record {
    start: usize,
    body: usize,
    end: usize,
    stream: bool,
}
#[derive(Default)]
pub struct ObjectStreams {
    level: i32,
    active: Option<(i32, Record)>,
    objects: BTreeMap<i32, Record>,
    imported: BTreeSet<i32>,
    repacking: bool,
}
impl ObjectStreams {
    pub unsafe fn begin(w: *mut pdfw, object: i32, start: usize, body: usize) {
        let state = &mut *(*w).object_streams;
        if !state.repacking {
            state.active = Some((
                object,
                Record {
                    start,
                    body,
                    end: body,
                    stream: false,
                },
            ));
        }
    }
    pub unsafe fn stream(w: *mut pdfw) {
        let state = &mut *(*w).object_streams;
        if let Some((_, record)) = &mut state.active {
            record.stream = true;
        }
    }
    pub unsafe fn end(w: *mut pdfw, end: usize) {
        let state = &mut *(*w).object_streams;
        if state.repacking {
            return;
        }
        if let Some((object, mut record)) = state.active.take() {
            record.end = end;
            state.objects.insert(object, record);
        }
    }
    pub unsafe fn imported(w: *mut pdfw, object: i32) {
        (*(*w).object_streams).imported.insert(object);
    }
    pub unsafe fn configure(w: *mut pdfw, level: i32) {
        (*(*w).object_streams).level = level.clamp(0, 3);
    }
    pub unsafe fn finish(w: *mut pdfw, root: i32, info: i32) -> bool {
        let state = &mut *(*w).object_streams;
        if state.level == 0 || (*w).requested_version < 15 {
            return false;
        }
        let original = std::slice::from_raw_parts((*(*w).out).data, (*(*w).out).len).to_vec();
        let selected = state
            .objects
            .iter()
            .filter_map(|(object, record)| {
                if record.stream
                    || record.end <= record.body
                    || record.end - record.body > 65536
                    || (state.level < 3 && *object == info)
                    || (state.level == 1 && state.imported.contains(object))
                {
                    return None;
                }
                // Objects explicitly written as streams by an import or special
                // remain standalone, including non-Flate-encoded streams.
                let body = &original[record.body..record.end];
                if body.windows(8).any(|p| p == b"\nstream\n") {
                    return None;
                }
                Some(*object)
            })
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return false;
        }
        let records = state.objects.clone();
        state.repacking = true;
        let selected_set = selected.iter().copied().collect::<BTreeSet<_>>();
        let first = records
            .values()
            .map(|r| r.start)
            .min()
            .unwrap_or(original.len());
        let mut rewritten = original[..first].to_vec();
        let mut ordered = records.iter().map(|(id, r)| (*id, *r)).collect::<Vec<_>>();
        ordered.sort_by_key(|(_, r)| r.start);
        for (object, record) in &ordered {
            *(*w).offsets.add(*object as usize) = 0;
            if !selected_set.contains(object) {
                *(*w).offsets.add(*object as usize) = rewritten.len();
                rewritten.extend_from_slice(&original[record.start..record.end]);
            }
        }
        (*(*w).out).len = 0;
        pbuf_append((*w).out, rewritten.as_ptr().cast(), rewritten.len());
        let mut compressed = BTreeMap::<i32, (i32, u32)>::new();
        for group in selected.chunks(100) {
            let object = pdfw_alloc(w);
            let mut header = String::new();
            let mut bodies = Vec::new();
            for (index, id) in group.iter().enumerate() {
                header.push_str(&format!("{id} {} ", bodies.len()));
                let record = records[id];
                let body_end = record.end - b"\nendobj\n".len();
                bodies.extend_from_slice(&original[record.body..body_end]);
                bodies.push(b'\n');
                compressed.insert(*id, (object, index as u32));
            }
            let first = header.len();
            let mut data = header.into_bytes();
            data.extend_from_slice(&bodies);
            let dict = cstring_no_nul(format!("/Type/ObjStm/N {}/First {first}", group.len()));
            pdfw_stream(
                w,
                object,
                dict.as_ptr(),
                data.as_ptr().cast(),
                data.len(),
                true,
            );
        }
        let xref_object = pdfw_alloc(w);
        let xref = (*(*w).out).len;
        *(*w).offsets.add(xref_object as usize) = xref;
        let mut entries = Vec::with_capacity((*w).count as usize * 13);
        for id in 0..(*w).count {
            let (kind, field, generation) = if id == 0 {
                (0u8, 0u64, 65535u32)
            } else if let Some((stream, index)) = compressed.get(&id) {
                (2, *stream as u64, *index)
            } else {
                let offset = *(*w).offsets.add(id as usize);
                if offset == 0 {
                    (0, 0, 0)
                } else {
                    (1, offset as u64, 0)
                }
            };
            entries.push(kind);
            entries.extend_from_slice(&field.to_be_bytes());
            entries.extend_from_slice(&generation.to_be_bytes());
        }
        let mut dict = format!("/Type/XRef/Size {}/W[1 8 4]/Root {root} 0 R", (*w).count);
        if info > 0 {
            dict.push_str(&format!("/Info {info} 0 R"));
        }
        if (*w).trailer.len > 0 {
            dict.push(' ');
            dict.push_str(&String::from_utf8_lossy(std::slice::from_raw_parts(
                (*w).trailer.data,
                (*w).trailer.len,
            )));
        }
        let dict = cstring_no_nul(dict);
        pdfw_stream(
            w,
            xref_object,
            dict.as_ptr(),
            entries.as_ptr().cast(),
            entries.len(),
            true,
        );
        pbuf_printf(
            (*w).out,
            b"startxref\n%zu\n%%%%EOF\n\0".as_ptr().cast(),
            xref,
        );
        (*w).minimum_version = (*w).minimum_version.max(15);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" {
        fn pr_open(data: *const u8, len: size_t) -> *mut pr_doc;
        fn pr_close(d: *mut pr_doc);
        fn pr_page_count(d: *mut pr_doc) -> ::core::ffi::c_int;
        fn pr_get(
            d: *mut pr_doc,
            dict: *mut pr_obj,
            key: *const ::core::ffi::c_char,
        ) -> *mut pr_obj;
    }

    unsafe fn build_link_pdf(level: i32, version: i32) -> (Vec<u8>, i32, Vec<i32>) {
        let mut out = pbuf {
            data: std::ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let w = pdfw_new(&raw mut out);
        (*w).requested_version = version;
        pdfw_object_compression(w, level);

        let root = pdfw_alloc(w);
        let pages = pdfw_alloc(w);
        let info = pdfw_alloc(w);
        let page = pdfw_alloc(w);

        let mut annots = Vec::with_capacity(150);
        for i in 0..150 {
            let id = pdfw_alloc(w);
            annots.push(id);
            pdfw_begin(w, id);
            let body = std::ffi::CString::new(format!(
                "<</Type/Annot/Subtype/Link/Rect[10 {0} 90 {1}]/Border[0 0 0]/A<</S/URI/URI(https://example.org/link/{i})>>>>",
                10 + i * 2,
                22 + i * 2
            ))
            .unwrap();
            pbuf_puts((*w).out, body.as_ptr());
            pdfw_end(w);
        }

        let refs = annots
            .iter()
            .map(|id| format!("{id} 0 R"))
            .collect::<Vec<_>>()
            .join(" ");
        pdfw_begin(w, page);
        let page_body = std::ffi::CString::new(format!(
            "<</Type/Page/Parent {pages} 0 R/MediaBox[0 0 612 792]/Annots[{refs}]>>"
        ))
        .unwrap();
        pbuf_puts((*w).out, page_body.as_ptr());
        pdfw_end(w);

        pdfw_begin(w, pages);
        let pages_body =
            std::ffi::CString::new(format!("<</Type/Pages/Count 1/Kids[{page} 0 R]>>")).unwrap();
        pbuf_puts((*w).out, pages_body.as_ptr());
        pdfw_end(w);

        pdfw_begin(w, info);
        pbuf_puts(
            (*w).out,
            b"<</Producer(Pitex embedded editing preview)>>\0"
                .as_ptr()
                .cast(),
        );
        pdfw_end(w);

        pdfw_begin(w, root);
        let root_body =
            std::ffi::CString::new(format!("<</Type/Catalog/Pages {pages} 0 R>>")).unwrap();
        pbuf_puts((*w).out, root_body.as_ptr());
        pdfw_end(w);

        pdfw_finish(w, root, info);
        let bytes = std::slice::from_raw_parts(out.data, out.len).to_vec();
        pdfw_free(w);
        pbuf_free(&raw mut out);
        (bytes, page, annots)
    }

    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn pdfw_object_compression_packs_indirect_objects_and_shrinks_pdf() {
        unsafe {
            let (plain, _, _) = build_link_pdf(0, 15);
            let (packed, page_id, annot_ids) = build_link_pdf(3, 15);
            let (pdf14, _, _) = build_link_pdf(3, 14);

            assert!(!contains_subslice(&plain, b"/Type/ObjStm"));
            assert!(!contains_subslice(&plain, b"/Type/XRef"));
            assert!(
                contains_subslice(&packed, b"/Type/ObjStm"),
                "pdfw_end must record objects so level 3 emits /Type/ObjStm (plain={}B, packed={}B)",
                plain.len(),
                packed.len()
            );
            assert!(
                contains_subslice(&packed, b"/Type/XRef"),
                "pdfw_end must record objects so level 3 emits /Type/XRef"
            );
            assert!(
                packed.len() * 100 < plain.len() * 60,
                "object stream packing must materially shrink 150-link PDF: plain={}B packed={}B",
                plain.len(),
                packed.len()
            );
            assert!(!contains_subslice(&pdf14, b"/Type/ObjStm"));

            let doc = pr_open(packed.as_ptr(), packed.len());
            assert!(!doc.is_null(), "packed PDF must parse with pr_open");
            assert_eq!(pr_page_count(doc), 1);
            let page_obj = pr_load(doc, page_id);
            assert!(!page_obj.is_null());
            let annots_obj = pr_get(doc, page_obj, b"Annots\0".as_ptr().cast());
            assert!(!annots_obj.is_null());
            assert_eq!((*annots_obj).type_0, PR_ARRAY);
            assert_eq!((*annots_obj).u.arr.n, 150);
            for &id in &[annot_ids[0], annot_ids[149]] {
                let annot = pr_load(doc, id);
                assert!(!annot.is_null());
                let subtype = pr_get(doc, annot, b"Subtype\0".as_ptr().cast());
                assert!(!subtype.is_null());
                assert_eq!((*subtype).type_0, PR_NAME);
                assert_eq!(
                    std::ffi::CStr::from_ptr((*subtype).u.str_0.s).to_bytes(),
                    b"Link"
                );
            }
            pr_close(doc);
        }
    }

    #[test]
    fn pdfw_object_compression_handles_embedded_nul_in_trailer_without_panicking() {
        unsafe {
            let mut out = pbuf {
                data: std::ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let w = pdfw_new(&raw mut out);
            (*w).requested_version = 15;
            pdfw_object_compression(w, 2);

            let root = pdfw_alloc(w);
            let pages = pdfw_alloc(w);
            let page = pdfw_alloc(w);
            pdfw_begin(w, page);
            let body = cstring_no_nul(format!(
                "<</Type/Page/Parent {pages} 0 R/MediaBox[0 0 612 792]>>"
            ));
            pbuf_puts((*w).out, body.as_ptr());
            pdfw_end(w);
            pdfw_begin(w, pages);
            let body = cstring_no_nul(format!("<</Type/Pages/Count 1/Kids[{page} 0 R]>>"));
            pbuf_puts((*w).out, body.as_ptr());
            pdfw_end(w);
            pdfw_begin(w, root);
            let body = cstring_no_nul(format!("<</Type/Catalog/Pages {pages} 0 R>>"));
            pbuf_puts((*w).out, body.as_ptr());
            pdfw_end(w);

            let trailer = b"/ID [(a\0b) (c)]";
            pdfw_trailer(w, trailer.as_ptr().cast(), trailer.len());
            pdfw_finish(w, root, 0);

            let bytes = std::slice::from_raw_parts(out.data, out.len).to_vec();
            assert!(contains_subslice(&bytes, b"/Type/XRef"));
            let doc = pr_open(bytes.as_ptr(), bytes.len());
            assert!(!doc.is_null(), "PDF with NUL-sanitized trailer must parse");
            assert_eq!(pr_page_count(doc), 1);
            pr_close(doc);
            pdfw_free(w);
            pbuf_free(&raw mut out);
        }
    }
}
