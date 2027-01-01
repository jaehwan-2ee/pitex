// Original Pitex native PDF resource bridge for interpreted PostScript shading.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::epstopdf::{self, Figure};

/// Marks what is known about an EPS and repstopdf, so that no page has to look through
/// the file again. `file` is the EPS then, `warning` the key of its conversion, or null
/// when only the interpreter can draw it, and `img.data` the PDF as soon as `pdf` is true.
const CONVERTED: u64 = u64::MAX;

unsafe fn converted(c: *mut conv_ctx, special: &str) -> Result<*mut cached_image, Option<String>> {
    if !(special.starts_with("PSfile=") || special.starts_with("psfile=")) || !epstopdf::available() {
        return Err(None);
    }
    let (file, options) = crate::shared_postscript::Interpreter::figure_file(special).map_err(|_| None)?;
    let name = std::ffi::CString::new(file).map_err(|_| None)?;
    let data = ((*(*c).w).res.load.ok_or(None)?)((*(*c).w).res.env, name.as_ptr(), RES_IMAGE);
    if data.is_null() {
        return Err(None);
    }
    let eps = std::slice::from_raw_parts((*data).data, (*data).len);
    let pdftex = options.split_whitespace().any(|word| word == "epstopdf");
    let mut image = (*(*c).w).images;
    while !image.is_null() {
        // Each run of TeX reads the file into new memory.
        let file = (*image).file;
        if (*image).config_key == CONVERTED && (file == data || eps == std::slice::from_raw_parts((*file).data, (*file).len)) {
            (*image).file = data;
            tbuf_drop(file);
            break;
        }
        image = (*image).next;
    }
    if image.is_null() {
        image = calloc(1, std::mem::size_of::<cached_image>()) as *mut cached_image;
        if image.is_null() {
            abort();
        }
        (*image).file = data;
        (*image).filename = strdup(name.as_ptr());
        (*image).config_key = CONVERTED;
        let hires = if pdftex { Some(false) } else { crate::shared_postscript::cropped_as_repstopdf(eps) };
        if let Some(hires) = hires {
            let key = std::ffi::CString::new(epstopdf::key(eps, hires)).unwrap();
            (*image).warning = strdup(key.as_ptr());
        }
        (*image).next = (*(*c).w).images;
        (*(*c).w).images = image;
    }
    if (*image).pdf {
        return Ok(image);
    }
    if (*image).warning.is_null() {
        return Err(None);
    }
    let key = std::ffi::CStr::from_ptr((*image).warning).to_str().unwrap();
    match epstopdf::figure(eps, key) {
        Figure::Converted(pdf, (width, height)) => {
            let suits = !pdftex || crate::shared_postscript::eps_page_size(eps)
                .is_some_and(|(w, h)| (w - width).abs() < 0.1 && (h - height).abs() < 0.1);
            if !suits {
                epstopdf::reject(key);
                return Err(None);
            }
            pbuf_append(&raw mut (*image).img.data, pdf.as_ptr().cast(), pdf.len());
            (*image).pdf = true;
            (*image).doc = pr_open((*image).img.data.data, pdf.len());
            Ok(image)
        }
        Figure::Making => Err(Some(key.into())),
        Figure::Unavailable => Err(None),
    }
}
/// Readies the interpreter for a special: it places a converted figure as a form,
/// and stops drawing one whose conversion is done meanwhile.
pub unsafe fn figure(c: *mut conv_ctx, special: &str) {
    let interpreter = &mut *(*c).postscript;
    interpreter.form = None;
    interpreter.form_ready = None;
    match converted(c, special) {
        Ok(image) => {
            let form = use_xobject(c, image, 1, 0);
            if !form.is_null() {
                let name = std::ffi::CStr::from_ptr((*form).name.as_ptr()).to_string_lossy().into_owned();
                let [left, bottom, right, top] = (*form).bbox;
                interpreter.form = Some((name, right - left, top - bottom));
            }
        }
        Err(Some(key)) => interpreter.form_ready = Some(Box::new(move || epstopdf::made(&key))),
        Err(None) => {}
    }
}
/// Starts the conversion of all figures before the first one is drawn.
pub unsafe fn request_figures(c: *mut conv_ctx, ranges: &[xdv_range]) {
    if !epstopdf::available() {
        return;
    }
    for range in ranges {
        for page in range.first..(range.first + range.count).min(xdv_index_page_count(range.index)) {
            let page = xdv_index_page(range.index, page);
            let (mut p, end) = (range.data.add((*page).bop + 45), range.data.add((*page).eop_end - 1));
            while p < end {
                let length = xdv_insn_length(p, end);
                if length <= 0 || length > end.offset_from(p) as _ {
                    break;
                }
                let instruction = std::slice::from_raw_parts(p, length as usize);
                if let Some(size) = (instruction[0] as usize).checked_sub(DVI_XXX1 as usize - 1).filter(|size| (1..=4).contains(size)) {
                    let special = instruction[1 + size..].trim_ascii_start();
                    if special.starts_with(b"PSfile=") || special.starts_with(b"psfile=") {
                        let _ = converted(c, &String::from_utf8_lossy(special));
                    }
                }
                p = p.add(length as usize);
            }
        }
    }
}
pub unsafe fn resources(c: *mut conv_ctx) {
    for shading in (*(*c).postscript).shading_resources() {
        let existing = (*(*c).document)
            .postscript_resources
            .get(&shading.name)
            .copied();
        let object = if let Some(object) = existing {
            object
        } else {
            let ids = shading
                .objects
                .iter()
                .map(|_| pdfw_alloc((*c).pw))
                .collect::<Vec<_>>();
            for (index, object) in shading.objects.iter().enumerate() {
                let mut dictionary = object.dictionary.clone();
                for (local, id) in ids.iter().enumerate() {
                    dictionary = dictionary.replace(&format!("@@{local}@@"), &format!("{id} 0 R"));
                }
                if let Some(data) = &object.data {
                    let text = std::ffi::CString::new(dictionary).unwrap();
                    pdfw_stream(
                        (*c).pw,
                        ids[index],
                        text.as_ptr(),
                        data.as_ptr().cast(),
                        data.len(),
                        true,
                    );
                } else {
                    let text = std::ffi::CString::new(if dictionary.trim_start().starts_with('['){dictionary}else{format!("<<{dictionary}>>")}).unwrap();
                    pdfw_begin((*c).pw, ids[index]);
                    pbuf_puts(pdfw_out((*c).pw), text.as_ptr());
                    pdfw_end((*c).pw);
                }
            }
            let object = ids[shading.root];
            (*(*c).document)
                .postscript_resources
                .insert(shading.name.clone(), object);
            object
        };
        let category=if shading.name.starts_with("PSTimage"){CAT_XOBJECT}else if shading.name.starts_with("PSTcolor"){CAT_COLORSPACE}else if shading.name.starts_with("PSTstate"){CAT_EXTGSTATE}else{CAT_SHADING};
        let key = std::ffi::CString::new(shading.name).unwrap();
        let reference = format!("{object} 0 R");
        kv_set(
            &raw mut (*cur(c)).res.cat[category as usize],
            key.as_ptr(),
            key.as_bytes().len(),
            reference.as_ptr().cast(),
            reference.len(),
        );
    }
}
