#[path = "pdf_threads.rs"]
mod pdf_threads;

// Pitex-authored PDF 1.7 document features. No external converter is used.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
// PDF syntax and object relationships follow ISO 32000 and the documented
// dvipdfmx special interface; this implementation contains no converter code.
use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Document {
    pub backend: backend_options::Options,
    pub inclusion:pdf_inclusion::Policy,
    pub form_boxes: BTreeMap<i32,[f64;4]>,
    pub postscript_resources: BTreeMap<String,i32>,
    pub origin: Option<[f64;2]>,
    form_resources: BTreeMap<i32,usize>,
    threads:pdf_threads::Threads,
    pub catalog_object: i32,
    pub pages_object: i32,
    pub info_object: i32,
    pub names_object: i32,
    pub catalog: BTreeMap<String, String>,
    pub info: BTreeMap<String, String>,
    pub pages: Vec<i32>,
    logical_pages: BTreeMap<i32,usize>,
    image_attributes: BTreeMap<usize, BTreeMap<String,String>>,
    color_stacks: Vec<PitexColorStack>,
    /// The stacks of the forms while a page is written, and those of the page inside a form.
    other_color_stacks: Vec<PitexColorStack>,
    version_request: Option<(i32,i32)>,
    page_dicts: BTreeMap<i32, BTreeMap<String, String>>,
    annotations: BTreeMap<i32, Vec<i32>>,
    annotation_arrays: BTreeMap<i32, i32>,
    destinations: BTreeMap<Vec<u8>, (String, String)>,
    names: BTreeMap<String, String>,
    name_trees: BTreeMap<String, BTreeMap<Vec<u8>, (String, String)>>,
    ctm: [f64; 6],
    graphics_stack: Vec<([f64; 6], f64, f64, i32)>,
    text_mode: i32,
    outlines: Vec<Outline>,
    /// Set while the specials between the last page and the postamble run.
    pub after_last_page: bool,
    links: Vec<Link>,
    phantom: Phantom,
    tpic: TpicState,
    /// The open boxes that turn, scale or clip what is in them.
    boxes: Vec<PostscriptBox>,
    ps: PostscriptBox,
    /// Resource categories made of the entries of some objects and entries of their own.
    joined_resources: Vec<(i32, Vec<i32>, BTreeMap<String, String>)>,
}
/// What the page content around already has of the state of the PostScript interpreter.
#[derive(Clone, Copy, Default)]
struct PostscriptBox {
    matrix: Option<[f64; 6]>,
    clips: usize,
    /// How many states the interpreter had saved when the box began.
    saved: Option<usize>,
}
struct TpicState {
    pen: f64,
    shade: f64,
    path: Vec<(f64, f64)>,
}
impl Default for TpicState {
    fn default() -> Self {
        Self { pen: 8.0, shade: -1.0, path: Vec::new() }
    }
}
impl TpicState {
    fn reset(&mut self) {
        self.pen = 8.0;
        self.shade = -1.0;
        self.path.clear();
    }
}
/// `dvipdfmx:catch_phantom`: horizontal moves inside a link grow its rectangle.
#[derive(Default, Clone, Copy)]
enum Phantom {
    #[default]
    Off,
    FontSize,
    Fixed { height: f64, depth: f64 },
}
/// pdfTeX `\pdfstartlink` geometry: rectangles come from the parent hbox, not from the ink.
struct PdftexLink {
    width: Option<f64>,
    height: Option<f64>,
    depth: Option<f64>,
    /// Box id and local rectangle of the line segment still being laid out.
    open: Option<(usize, [f64; 4])>,
}
#[derive(Clone)]
struct PitexColorStack { initial: String, values: Vec<String>, page: bool, direct: bool }
impl Default for PitexColorStack {
    fn default() -> Self { Self { initial:"0 g 0 G".into(),values:Vec::new(),page:false,direct:false } }
}
struct Outline {
    object: i32,
    level: i32,
    open: bool,
    dict: BTreeMap<String, String>,
}
impl PdftexLink {
    /// pdfTeX `set_rect_dimens` in local coordinates, before the link margin.
    fn segment(&self, parent: [f64; 4], baseline: f64, left: f64) -> [f64; 4] {
        [
            left,
            self.depth.map_or(parent[1], |d| baseline - d),
            self.width.map_or(parent[2], |w| left + w),
            self.height.map_or(parent[3], |h| baseline + h),
        ]
    }
}
struct Link {
    start_box:Option<usize>,
    level:Option<i32>,
    first_object:Option<i32>,
    pdftex:Option<PdftexLink>,
    matrix:[f64;6],
    dict: BTreeMap<String, String>,
    boxes: Vec<(i32, [f64; 4], Option<usize>)>,
}

unsafe fn text(s: *const ::core::ffi::c_char, n: usize) -> String {
    String::from_utf8_lossy(std::slice::from_raw_parts(s.cast::<u8>(), n)).into_owned()
}
unsafe fn append(out: *mut pbuf, value: &str) {
    pbuf_append(out, value.as_ptr().cast(), value.len());
}
unsafe fn substitute(c: *mut conv_ctx, value: &str, x: f64, y: f64) -> String {
    let p = subst_names(c, value.as_ptr().cast(), value.len(), x, y);
    let result = std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned();
    free(p.cast());
    result
}
// Keep nested PDF objects, strings (including UTF-16 octal escapes), and
// indirect references intact while merging dictionary entries.
unsafe fn dictionary(value: &str) -> BTreeMap<String, String> {
    let mut dict = BTreeMap::new();
    let data = value.as_bytes();
    let start = data.as_ptr().cast::<::core::ffi::c_char>();
    let end = start.add(data.len());
    let mut p = skip_ws(start, end);
    if end.offset_from(p) < 2 || *p != b'<' as _ || *p.add(1) != b'<' as _ {
        return dict;
    }
    p = p.add(2);
    while p < end {
        p = skip_ws(p, end);
        if p >= end || *p == b'>' as _ {
            break;
        }
        if *p != b'/' as _ {
            break;
        }
        let key = p.add(1);
        let mut ke = key;
        while ke < end
            && !(*ke as u8).is_ascii_whitespace()
            && !b"/()<>[]{}%".contains(&(*ke as u8))
        {
            ke = ke.add(1);
        }
        let vs = skip_ws(ke, end);
        let ve = skip_value(vs, end);
        if ve <= vs {
            break;
        }
        dict.insert(
            text(key, ke.offset_from(key) as usize),
            text(vs, ve.offset_from(vs) as usize),
        );
        p = ve;
    }
    dict
}
/// The object numbers of `5 0 R 9 0 R`.
unsafe fn references(value: *const ::core::ffi::c_char) -> Vec<i32> {
    let value = std::ffi::CStr::from_ptr(value).to_string_lossy();
    value.split_ascii_whitespace().step_by(3).filter_map(|n| n.parse().ok()).collect()
}
/// Pages share their resources: one that names another object for a category adds it to those before.
pub unsafe fn add_reference(all: *mut *mut ::core::ffi::c_char, value: *const ::core::ffi::c_char) {
    let mut objects = if (*all).is_null() { Vec::new() } else { references(*all) };
    for object in references(value) {
        objects.retain(|o| *o != object);
        objects.push(object);
    }
    free((*all).cast());
    let text = objects.iter().map(|o| format!("{o} 0 R ")).collect::<String>();
    *all = strdup(std::ffi::CString::new(if objects.is_empty() { "null" } else { text.trim() }).unwrap().as_ptr());
}
unsafe fn entries(list: &kvlist) -> impl Iterator<Item = (String, String)> + '_ {
    let text = |s| std::ffi::CStr::from_ptr(s).to_string_lossy().into_owned();
    (0..list.n as usize).map(move |i| &*list.items.add(i)).map(move |e| (text(e.key), text(e.value)))
}
/// The entries of the named objects with these numbers, as far as they are known now.
unsafe fn named_entries(c: *mut conv_ctx, objects: &[i32]) -> BTreeMap<String, String> {
    let named = || (0..(*c).nnamed as usize).map(|i| &*(*c).named.add(i));
    objects.iter().flat_map(|number| named().filter(move |o| o.obj == *number)).flat_map(|o| entries(&o.dict)).collect()
}
unsafe fn body(out: *mut pbuf, dict: &BTreeMap<String, String>) {
    for (key, value) in dict {
        append(out, &format!("/{key} {value}\n"));
    }
}
unsafe fn write_object(c: *mut conv_ctx, object: i32, dict: &BTreeMap<String, String>) {
    pdfw_begin((*c).pw, object);
    let out = pdfw_out((*c).pw);
    append(out, "<<");
    body(out, dict);
    append(out, ">>");
    pdfw_end((*c).pw);
}
fn token_end(value: &str) -> usize {
    value
        .bytes()
        .position(|b| b.is_ascii_whitespace() || b"()<>[]{}/%".contains(&b))
        .unwrap_or(value.len())
}
fn dimension(value: &str) -> Option<f64> {
    let i = value
        .bytes()
        .position(|b| !b.is_ascii_digit() && !b"+-.".contains(&b))
        .unwrap_or(value.len());
    let number = value[..i].parse::<f64>().ok()?;
    let unit = value[i..].trim();
    let factor = match unit {
        "" | "bp" => 1.,
        "pt" => 72. / 72.27,
        "sp" => 72. / 72.27 / 65536.,
        "in" => 72.,
        "cm" => 72. / 2.54,
        "mm" => 72. / 25.4,
        "pc" => 12. * 72. / 72.27,
        "dd" => 1238. / 1157. * 72. / 72.27,
        "cc" => 12. * 1238. / 1157. * 72. / 72.27,
        _ => return None,
    };
    Some(number * factor)
}

impl Document {
    pub unsafe fn begin_page(c: *mut conv_ctx) {
        let doc = &mut *(*c).document;
        doc.ctm = [1., 0., 0., 1., 0., 0.];
        doc.graphics_stack.clear();
        doc.text_mode = 0;
        doc.tpic.reset();
        doc.boxes.clear();
        doc.ps = PostscriptBox::default();
        pdf_threads::Threads::page(c);
    }
    pub unsafe fn form_resource(c:*mut conv_ctx,object:i32)->String {
        let doc=&*(*c).document;
        let Some(ordinal)=doc.form_resources.get(&object) else{return format!("X{}",object)};
        let suffix=if doc.backend.integer("pdfuniqueresname")>0{font_output::namespace(c)}else{String::new()};
        format!("Fm{}{}",ordinal,suffix)
    }
    pub unsafe fn save(c: *mut conv_ctx) {
        let doc = &mut *(*c).document;
        let t = cur(c);
        doc.graphics_stack.push((doc.ctm, (*t).literal_x, (*t).literal_y, doc.text_mode));
    }
    pub unsafe fn restore(c: *mut conv_ctx) {
        let doc = &mut *(*c).document;
        if let Some((matrix, lx, ly, mode)) = doc.graphics_stack.pop() {
            doc.ctm = matrix;
            doc.text_mode = mode;
            let t = cur(c);
            (*t).literal_x = lx;
            (*t).literal_y = ly;
        }
    }
    pub unsafe fn concat(c: *mut conv_ctx, m: [f64; 6]) {
        if !m.iter().all(|v| v.is_finite()) {
            return;
        }
        let doc = &mut *(*c).document;
        let t = doc.ctm;
        doc.ctm = [
            t[0] * m[0] + t[2] * m[1],
            t[1] * m[0] + t[3] * m[1],
            t[0] * m[2] + t[2] * m[3],
            t[1] * m[2] + t[3] * m[3],
            t[0] * m[4] + t[2] * m[5] + t[4],
            t[1] * m[4] + t[3] * m[5] + t[5],
        ];
    }
    pub unsafe fn point(c: *mut conv_ctx, x: f64, y: f64) -> (f64, f64) {
        let t = (*(*c).document).ctm;
        (t[0] * x + t[2] * y + t[4], t[1] * x + t[3] * y + t[5])
    }
    pub unsafe fn rectangle(c: *mut conv_ctx, r: [f64; 4]) -> [f64; 4] {
        let points = [
            Self::point(c, r[0], r[1]),
            Self::point(c, r[0], r[3]),
            Self::point(c, r[2], r[1]),
            Self::point(c, r[2], r[3]),
        ];
        [
            points.iter().map(|p| p.0).fold(f64::INFINITY, f64::min),
            points.iter().map(|p| p.1).fold(f64::INFINITY, f64::min),
            points.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max),
            points.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max),
        ]
    }
    /// Active PDF text rendering mode (`0 Tr` to `7 Tr`) on the current page.
    pub unsafe fn text_mode(c: *mut conv_ctx) -> i32 {
        (*c).document.as_ref().map_or(0, |document| document.text_mode)
    }
    /// Does the text go into the clip path (`4 Tr` to `7 Tr`)? The clip is what one text object holds, and the
    /// graphics state around it must stay, so nothing may end the object between two words.
    pub unsafe fn text_clips(c: *mut conv_ctx) -> bool {
        Self::text_mode(c) >= 4
    }
    pub unsafe fn track_raw(c: *mut conv_ctx, raw: *const ::core::ffi::c_char, len: usize) {
        let mut p = raw;
        let end = raw.add(len);
        let mut operands = Vec::new();
        while p < end {
            p = pdf_space(p, end);
            if p >= end {
                break;
            }
            let next = skip_value(p, end);
            if next <= p {
                break;
            }
            let word = text(p, next.offset_from(p) as usize);
            if let Ok(n) = word.parse::<f64>() {
                operands.push(n);
                if operands.len() > 6 {
                    operands.remove(0);
                }
            } else {
                match word.as_str() {
                    "q" => Self::save(c),
                    "Q" => Self::restore(c),
                    "Tr" => {
                        if let Some(mode) = operands.last().map(|mode| *mode as i32).filter(|m| (0..=7).contains(m)) {
                            (*(*c).document).text_mode = mode;
                        }
                    }
                    "cm" if operands.len() == 6 => {
                        Self::concat(c, operands[..].try_into().unwrap())
                    }
                    _ => {}
                }
                operands.clear();
            }
            p = next;
        }
    }
    unsafe fn destination(c:*mut conv_ctx,name:String,mut value:String) {
        if let Some(bytes)=pdf_string_bytes(&name) {
            let doc=&mut *(*c).document;
            if doc.destinations.contains_key(&bytes){if doc.backend.integer("pdfsuppresswarningdupdest")<=0{diagnostic(c,"duplicate-destination","duplicate destination ignored; the first definition is kept");}return;}
            let margin=doc.backend.dimension("pdfdestmargin")*(*c).page_mag;
            let elements=pdf_array_elements(&value);
            if elements.len()==6&&elements[1]=="/FitR" {
                if let Some(mut r)=elements[2..].iter().map(|s|s.parse::<f64>().ok()).collect::<Option<Vec<_>>>(){r[0]-=margin;r[1]-=margin;r[2]+=margin;r[3]+=margin;value=format!("[{} /FitR {} {} {} {}]",elements[0],r[0],r[1],r[2],r[3]);}
            }
            doc.destinations.insert(bytes,(name,value));
        }
    }
    pub unsafe fn reserve_pages(c: *mut conv_ctx, count: usize) {
        let doc = &mut *(*c).document;
        doc.pages = (0..count).map(|_| pdfw_alloc((*c).pw)).collect();
        for page in &doc.pages {
            doc.annotation_arrays.insert(*page, pdfw_alloc((*c).pw));
        }
        let pages=doc.pages.clone();pdf_threads::Threads::reserve(c,&pages);
    }
    pub unsafe fn named_reference(c: *mut conv_ctx, name: &str) -> Option<i32> {
        if let Some(id)=name.strip_prefix("@pitexobj").and_then(|id|id.parse::<i32>().ok()) {
            let doc=&*(*c).document;
            if let Some(page)=doc.logical_pages.get(&id) {return doc.pages.get(*page).copied();}
        }
        match name {
            "@catalog" => Some((*(*c).document).catalog_object),
            "@pages" => Some((*(*c).document).pages_object),
            "@docinfo" => Some((*(*c).document).info_object),
            "@names" => Some((*(*c).document).names_object),
            "@thispage" => Some((*c).this_page),
            "@prevpage" | "@nextpage" => {
                let doc = &*(*c).document;
                let index = doc.pages.iter().position(|p| *p == (*c).this_page)?;
                let next = if name == "@prevpage" {
                    index.checked_sub(1)?
                } else {
                    index + 1
                };
                doc.pages.get(next).copied()
            }
            _ => name
                .strip_prefix("@page")
                .and_then(|s| s.parse::<usize>().ok())
                .and_then(|n| n.checked_sub(1))
                .and_then(|n| (&*(*c).document).pages.get(n).copied()),
        }
    }
    pub unsafe fn touch(c: *mut conv_ctx, x: f64, y: f64, width: f64, height: f64, depth: f64) {
        if (*c).document.is_null() || !(*c).render {
            return;
        }
        pdf_threads::Threads::touch(c,x,y,width,height,depth);
        Self::touch_links(c,x,y,width,height,depth);
    }
    /// A rule counts for article threads, not for link boxes (as in dvipdfmx).
    pub unsafe fn touch_rule(c: *mut conv_ctx, x: f64, y: f64, width: f64, height: f64) {
        if (*c).document.is_null() || !(*c).render {
            return;
        }
        pdf_threads::Threads::touch(c,x,y,width,height,0.);
    }
    /// A DVI horizontal move of `width` points from (x, y) under `dvipdfmx:catch_phantom`.
    pub unsafe fn phantom_move(c: *mut conv_ctx, x: f64, y: f64, width: f64, font_size: f64) {
        if (*c).document.is_null() || !(*c).render || width == 0. || (*(*c).document).links.is_empty() {
            return;
        }
        let (height, depth) = match (*(*c).document).phantom {
            Phantom::Off => return,
            Phantom::FontSize => (font_size, 0.),
            Phantom::Fixed { height, depth } => (height, depth),
        };
        Self::touch_links(c, x.min(x + width), y, width.abs(), height, depth);
    }
    pub unsafe fn catch_phantom(c: *mut conv_ctx, raw: &str) {
        let raw = raw.trim();
        let doc = &mut *(*c).document;
        if raw.starts_with("false") {
            doc.phantom = Phantom::Off;
        } else if let Some(mut rest) = raw.strip_prefix("true") {
            doc.phantom = Phantom::FontSize;
            let (mut height, mut depth) = (None, 0.);
            loop {
                rest = rest.trim_start();
                let Some(key) = ["height", "depth"].into_iter().find(|key| rest.starts_with(*key)) else { break };
                let Some((value, used)) = read_dimension(rest[key.len()..].trim_start()) else { break };
                rest = &rest[key.len()..].trim_start()[used..];
                if key == "height" { height = Some(value) } else { depth = value }
            }
            if let Some(height) = height {
                doc.phantom = Phantom::Fixed { height, depth };
            }
        }
    }
    unsafe fn touch_links(c: *mut conv_ctx, x: f64, y: f64, width: f64, height: f64, depth: f64) {
        let rectangle = Self::rectangle(c, [x, y - depth, x + width, y + height]);
        for link in &mut (*(*c).document).links {
            if link.pdftex.is_some()||!pdf_threads::Threads::link_enabled(c,link.start_box,link.level){continue;}
            // A link spanning multiple lines has one annotation per line/page.
            let line = pdf_threads::Threads::box_at(c, link.level);
            if let Some((_, r, _)) = link.boxes.iter_mut().find(|(page, _, open)| {
                *page == (*c).this_page && *open == line
            }) {
                r[0] = r[0].min(rectangle[0]);
                r[1] = r[1].min(rectangle[1]);
                r[2] = r[2].max(rectangle[2]);
                r[3] = r[3].max(rectangle[3]);
            } else {
                link.boxes.push(((*c).this_page, rectangle, line));
            }
        }
    }
    pub unsafe fn touch_rectangle(c:*mut conv_ctx,r:[f64;4]) {
        if !(*c).render{return;}
        pdf_threads::Threads::touch_rectangle(c,r);
        for link in &mut (*(*c).document).links {
            if link.pdftex.is_some()||!pdf_threads::Threads::link_enabled(c,link.start_box,link.level){continue;}
            let line=pdf_threads::Threads::box_at(c,link.level);
            if let Some((_,box_,_))=link.boxes.iter_mut().find(|(page,_,open)|*page==(*c).this_page&&*open==line){box_[0]=box_[0].min(r[0]);box_[1]=box_[1].min(r[1]);box_[2]=box_[2].max(r[2]);box_[3]=box_[3].max(r[3]);}
            else{link.boxes.push(((*c).this_page,r,line));}
        }
    }
    /// pdfTeX `end_link`/`append_link` across lines: a box at the link's level that closes ends its segment.
    unsafe fn close_pdftex_segments(c: *mut conv_ctx, level: i32) {
        let closing = pdf_threads::Threads::open_box_ids(c, level);
        let page = (*c).this_page;
        for link in &mut (*(*c).document).links {
            let Some(pdftex) = link.pdftex.as_mut() else { continue };
            if let Some((_, r)) = pdftex.open.take_if(|(id, _)| closing.contains(id)) {
                link.boxes.push((page, Self::rectangle(c, r), None));
            }
        }
    }
    unsafe fn continue_pdftex_links(c: *mut conv_ctx) {
        let Some((id, level, kind, local, baseline)) = pdf_threads::Threads::current_box(c) else { return };
        if kind != 'h' || !(*(*c).document).threads.running_links {
            return;
        }
        for link in &mut (*(*c).document).links {
            let Some(pdftex) = link.pdftex.as_mut() else { continue };
            if pdftex.open.is_none() && pdftex.width.is_none() && link.level == Some(level) {
                pdftex.open = Some((id, pdftex.segment(local, baseline, local[0])));
            }
        }
    }
    unsafe fn annotation(
        c: *mut conv_ctx,
        object: i32,
        mut dict: BTreeMap<String, String>,
        page: i32,
        rect: [f64; 4],
    ) {
        dict.entry("Type".into()).or_insert_with(|| "/Annot".into());
        dict.entry("P".into())
            .or_insert_with(|| format!("{page} 0 R"));
        dict.insert(
            "Rect".into(),
            format!(
                "[{:.6} {:.6} {:.6} {:.6}]",
                rect[0], rect[1], rect[2], rect[3]
            ),
        );
        write_object(c, object, &dict);
        (*(*c).document)
            .annotations
            .entry(page)
            .or_default()
            .push(object);
    }
    pub unsafe fn reset_colors(c:*mut conv_ctx) {
        (*(*c).document).color_stacks.clear();
        let mut main=PitexColorStack::default();main.page=true;main.direct=true;
        (*(*c).document).color_stacks.push(main);
        (*(*c).document).other_color_stacks=(*(*c).document).color_stacks.clone();
    }
    /// At both ends of a \pdfxform: as in pdfTeX, forms and pages do not see each other's colors.
    pub unsafe fn switch_colors(c:*mut conv_ctx) {
        let form=target_form(c,cur(c));
        if !form.is_null()&&std::ffi::CStr::from_ptr((*form).name).to_bytes().starts_with(b"@pitexform") {
            let document=&mut *(*c).document;
            std::mem::swap(&mut document.color_stacks,&mut document.other_color_stacks);
        }
    }
    pub unsafe fn restore_colors(c:*mut conv_ctx) {
        let values=(*(*c).document).color_stacks.iter().filter(|stack|stack.page)
            .map(|stack|stack.values.last().unwrap_or(&stack.initial).clone()).collect::<Vec<_>>();
        for value in values { emit_raw(c,value.as_ptr().cast(),value.len()); }
    }
    pub unsafe fn colorstack(c:*mut conv_ctx,start:*const ::core::ffi::c_char,end:*const ::core::ffi::c_char,initial:bool,x:f64,y:f64) {
        let raw=text(start,end.offset_from(start) as usize);
        let raw=raw.trim();let split=raw.find(char::is_whitespace).unwrap_or(raw.len());
        let Ok(number)=raw[..split].parse::<usize>() else {return};
        let mut remainder=raw[split..].trim();
        if initial {
            let page=if let Some(rest)=remainder.strip_prefix("page ") {remainder=rest.trim_start();true} else {false};
            let direct=if let Some(rest)=remainder.strip_prefix("direct ") {remainder=rest.trim_start();true} else {false};
            let pointer=remainder.as_ptr().cast::<::core::ffi::c_char>();
            let value=paren_content(pointer,pointer.add(remainder.len()));
            let value_string=std::ffi::CStr::from_ptr(value).to_string_lossy().into_owned();free(value.cast());
            if number> (*(*c).document).color_stacks.len() {diagnostic(c,"colorstack","color stacks must be initialized in order");return;}
            let stack=PitexColorStack {initial:value_string.clone(),values:Vec::new(),page,direct};
            let document=&mut *(*c).document;
            for stacks in [&mut document.color_stacks,&mut document.other_color_stacks] {
                if number==stacks.len() {stacks.push(stack.clone());} else {stacks[number]=stack.clone();}
            }
            if page {Self::color_operations(c,&value_string,direct,x,y);}
            return;
        }
        let split=remainder.find(char::is_whitespace).unwrap_or(remainder.len());
        let action=&remainder[..split];let body=remainder[split..].trim();
        let Some(stack)=(*(*c).document).color_stacks.get_mut(number) else {diagnostic(c,"colorstack","unknown color stack");return;};
        match action {
            "push" | "set" => {
                let pointer=body.as_ptr().cast::<::core::ffi::c_char>();
                let value=paren_content(pointer,pointer.add(body.len()));
                let value_string=std::ffi::CStr::from_ptr(value).to_string_lossy().into_owned();free(value.cast());
                if action=="push" {stack.values.push(value_string);}
                else if let Some(last)=stack.values.last_mut() {*last=value_string;} else {stack.initial=value_string;}
            }
            "pop" => {if stack.values.pop().is_none() {diagnostic(c,"colorstack","cannot pop the initial color state");}},
            "current" => {}, _=>{diagnostic(c,"colorstack","unknown stack action");return;}
        }
        let value=stack.values.last().unwrap_or(&stack.initial).clone();
        let direct=stack.direct;
        Self::color_operations(c,&value,direct,x,y);
    }
    unsafe fn color_operations(c:*mut conv_ctx,value:&str,direct:bool,x:f64,y:f64) {
        if !direct {set_origin(c,x,y);}
        emit_raw(c,value.as_ptr().cast(),value.len());
    }
    /// The value of a resource category that refers to `objects` and has `own` entries. A name of its own
    /// comes first; the objects stay as they are, because other pages and forms use them too.
    pub unsafe fn resource_category(c: *mut conv_ctx, objects: *const ::core::ffi::c_char, own: &kvlist) -> std::ffi::CString {
        let numbers = references(objects);
        if own.n == 0 && numbers.len() < 2 {
            return std::ffi::CStr::from_ptr(objects).to_owned();
        }
        let joined = pdfw_alloc((*c).pw);
        (*(*c).document).joined_resources.push((joined, numbers, entries(own).collect()));
        std::ffi::CString::new(format!("{joined} 0 R")).unwrap()
    }
    pub unsafe fn finish_version(c:*mut conv_ctx) {
        let actual=pdfw_effective_version((*c).pw);
        if let Some((major,minor))=(*(*c).document).version_request {
            if actual>major*10+minor {diagnostic(c,"pdf-version",&format!("PDF features require version {}.{}; requested {}.{} was raised to match",actual/10,actual%10,major,minor));}
        }
    }
    pub unsafe fn image_dictionary(c: *mut conv_ctx, image: *mut cached_image, original: *const ::core::ffi::c_char) -> std::ffi::CString {
        let mut body = std::ffi::CStr::from_ptr(original).to_string_lossy().into_owned();
        if let Some(attributes) = (*(*c).document).image_attributes.get(&(image as usize)) {
            for (key,value) in attributes { body.push_str(&format!(" /{} {}", key, value)); }
        }
        std::ffi::CString::new(body.replace('\0', "")).unwrap()
    }
    pub unsafe fn special(
        c: *mut conv_ctx,
        command: *const ::core::ffi::c_char,
        n: usize,
        arg: *const ::core::ffi::c_char,
        end: *const ::core::ffi::c_char,
        x: f64,
        y: f64,
    ) -> bool {
        let command = text(command, n);
        let raw = text(arg, end.offset_from(arg) as usize);
        let raw = raw.trim();
        if command == "boxend" {
            if let Ok(level) = raw.parse::<i32>() {
                Self::close_pdftex_segments(c, level);
            }
        }
        let threads = pdf_threads::Threads::special(c,&command,raw,x,y);
        if command == "boxbegin" {
            Self::continue_pdftex_links(c);
        }
        if threads {return true;}
        match command.as_str() {
            "pitextokenconfig" => {
                if let Some((name,value))=raw.split_once(' ') {
                    if let Some(bytes)=pdf_string_bytes(value.trim()) {
                        (*(*c).document).backend.tokens.insert(name.to_owned(),String::from_utf8_lossy(&bytes).into_owned());
                    }
                }
                true
            }
            "pitexconfig" => {
                let values=dictionary(raw);backend_options::configure(c,&values);true
            }
            "glyphtounicode" | "pitexglyphmap" => {
                let mut values=Vec::new();let mut remaining=raw;
                while !remaining.is_empty() {
                    let start=remaining.as_ptr().cast::<::core::ffi::c_char>();let end=start.add(remaining.len());let after=skip_value(start,end);let length=after.offset_from(start) as usize;
                    if length==0 {break}
                    if let Some(bytes)=pdf_string_bytes(&remaining[..length]) {values.push(String::from_utf8_lossy(&bytes).into_owned());}else{break}
                    remaining=remaining[length..].trim_start();
                    if command=="glyphtounicode"&&values.len()==2{break}
                }
                if values.len()%2==0 {for pair in values.chunks_exact(2){if let Some(value)=backend_options::unicode_hex(&pair[1]){(*(*c).document).backend.glyph_unicode.insert(pair[0].clone(),value);}else{diagnostic(c,"unicode-map","invalid Unicode hexadecimal mapping");}}}
                else{diagnostic(c,"unicode-map","glyph mapping requires string pairs");}true
            }
            "mapline" | "fontmapline" | "mapfile" | "fontmapfile" => {
                let bytes=pdf_string_bytes(raw).unwrap_or_else(||raw.as_bytes().to_vec());
                if let Ok(spec)=std::ffi::CString::new(bytes) {
                    let before=font_map_duplicate_count((*(*c).w).fonts);
                    if command=="mapline" || command=="fontmapline" {font_map_line((*(*c).w).fonts,spec.as_ptr());}
                    else if !font_map_file((*(*c).w).fonts,spec.as_ptr()) {diagnostic(c,"font-map","font map file was not found");}
                    if font_map_duplicate_count((*(*c).w).fonts)>before&&(*(*c).document).backend.integer("pdfsuppresswarningdupmap")<=0{diagnostic(c,"duplicate-font-map","duplicate font map entry ignored; use replacement mode to override it");}
                }
                true
            }

            "pitexorigin" => {
                let values = raw.split_whitespace().filter_map(|s|s.parse::<i32>().ok()).collect::<Vec<_>>();
                if values.len()>=2 {
                    (*(*c).document).inclusion.pdftex = values.get(2) == Some(&1);
                    let scale = if values.get(2) == Some(&1) { (*c).page_mag } else { 1. };
                    (*(*c).document).origin=Some([values[0] as f64 * 72. / 72.27 / 65536. * scale, values[1] as f64 * 72. / 72.27 / 65536. * scale]);
                }
                true
            }
            "pitexoutput" => {
                let values=raw.split_whitespace().filter_map(|s|s.parse::<i32>().ok()).collect::<Vec<_>>();
                if values.len()==3 {
                    let mut major=values[0];let mut minor=values[1];
                    if major==1 && minor>7 {diagnostic(c,"pdf-version","supported PDF 1 output versions range from 1.0 through 1.7");minor=7;}
                    if major==2 && minor!=0 {diagnostic(c,"pdf-version","PDF 2 output uses version 2.0");minor=0;}
                    if !(1..=2).contains(&major) || !(0..=9).contains(&minor) {diagnostic(c,"pdf-version","invalid output version; using PDF 1.7");major=1;minor=7;}
                    (*(*c).document).version_request=Some((major,minor));
                    pdfw_configuration((*c).pw,major,minor,values[2]);
                    (*(*c).document).backend.requested_version=major*10+minor;
                    backend_options::configure(c,&BTreeMap::new());
                }
                true
            }
            "pdftexnames" => {
                let values=substitute(c,&pdftex_references(raw),x,y);
                (*(*c).document).names.extend(dictionary(&values));
                true
            }
            "pdftextrailer" => {
                let values=substitute(c,&pdftex_references(raw),x,y);
                let dictionary=dictionary(&values);
                let mut body=String::new();for(key,value) in dictionary {body.push_str(&format!("/{} {} ",key,value));}
                pdfw_trailer((*c).pw,body.as_ptr().cast(),body.len());true
            }
            "pdftextrailerid" => {
                if !raw.is_empty() {let id=format!("/ID {}",raw);pdfw_trailer((*c).pw,id.as_ptr().cast(),id.len());}
                true
            }

            "pitexpageref" => {
                let mut words=raw.split_whitespace();
                if let (Some(id),Some(page))=(words.next().and_then(|s|s.parse::<i32>().ok()),words.next().and_then(|s|s.parse::<usize>().ok())) {
                    if let Some(index)=page.checked_sub(1) {
                        (*(*c).document).logical_pages.insert(id,index);
                        if index>=(*(*c).document).pages.len() {diagnostic(c,"pageref",&format!("Page {} has been referenced but does not exist",page));}
                        let name=format!("@pitexobj{}",id);
                        let alias=named_get(c,name.as_ptr().cast(),name.len(),false);
                        if !alias.is_null() {if let Some(real)=(&*(*c).document).pages.get(index){(*alias).obj=*real;(*alias).written=true;}}
                    }
                }
                true
            }
            "pitexformbind" => {
                let mut words=raw.split_whitespace();
                let id=words.next();let ordinal=words.next().and_then(|s|s.parse::<usize>().ok());let name=words.next();
                if let (Some(id),Some(ordinal),Some(name)) = (id,ordinal,name) {
                    let alias = format!("@pitexobj{}",id);
                    let alias = named_get(c,alias.as_ptr().cast(),alias.len(),true);
                    let object = (*alias).obj;
                    (*(*c).document).form_resources.insert(object,ordinal);
                    (*alias).written = true;
                    let form_name = name.trim();
                    let form = named_get(c,form_name.as_ptr().cast(),form_name.len(),true);
                    (*form).obj = object;
                }
                true
            }
            "piteximagebind" => {
                let mut words = raw.splitn(4,' ');
                let id = words.next().and_then(|s|s.parse::<i32>().ok());
                let page = words.next().and_then(|s|s.parse::<i32>().ok());
                let box_number = words.next().and_then(|s|s.parse::<i32>().ok());
                let filename = words.next().and_then(pdf_string_bytes);
                if let (Some(id),Some(page),Some(box_number),Some(filename)) = (id,page,box_number,filename) {
                    if let Ok(filename) = std::ffi::CString::new(filename) {
                        let image = get_image(c,filename.as_ptr());
                        let previous_count = (*c).nxobjs;
                        let usage = if image.is_null() { std::ptr::null_mut() } else { use_xobject(c,image,page,box_number) };
                        // Null: the figure cannot be drawn (encrypted, half-written); get_image has warned.
                        if !usage.is_null() {
                            let name = format!("@pitexobj{}",id);
                            let alias = named_get(c,name.as_ptr().cast(),name.len(),true);
                            if (*c).nxobjs > previous_count { (*usage).obj = (*alias).obj; }
                            else { (*alias).obj = (*usage).obj; }
                            (*alias).written = true;
                        }
                    }
                }
                true
            }
            "pitexresources" => {
                let resources = substitute(c,&pdftex_references(raw),x,y);
                if let Ok(resources) = std::ffi::CString::new(resources) { merge_resources(&raw mut (*cur(c)).res,resources.as_ptr()); }
                true
            }
            "piteximageattributes" => {
                let start = raw.as_ptr().cast::<::core::ffi::c_char>();
                let end = start.add(raw.len());
                let tail = skip_value(start,end);
                let length = tail.offset_from(start) as usize;
                if let Some(bytes) = pdf_string_bytes(&raw[..length]) {
                    if let Ok(filename) = std::ffi::CString::new(bytes) {
                        let image = get_image(c,filename.as_ptr());
                        if !image.is_null() {
                            let attributes = substitute(c,&pdftex_references(raw[length..].trim()),x,y);
                            (*(*c).document).image_attributes.insert(image as usize,dictionary(&attributes));
                        }
                    }
                }
                true
            }
            "pdftexmatrix" => {
                let values = raw
                    .split_ascii_whitespace()
                    .filter_map(|s| s.parse::<f64>().ok())
                    .collect::<Vec<_>>();
                if values.len() == 4 && values.iter().all(|v| v.is_finite()) {
                    let (a, b, cc, d) = (values[0], values[1], values[2], values[3]);
                    set_origin(c, x, y);
                    if (*c).render {
                        Document::concat(c, [a, b, cc, d, x * (1. - a) - y * cc, y * (1. - d) - x * b]);
                        emit_cm_untracked(c, mat { a, b, c: cc, d, e: 0., f: 0. });
                    }
                } else {
                    diagnostic(c, "matrix", "expected four finite matrix coefficients");
                }
                true
            }
            "literal" => {
                if let Some(value) = raw.strip_prefix("page ") {
                    emit_raw(c, value.as_ptr().cast(), value.len());
                    return true;
                }
                false
            }
            "info" | "docinfo" | "docview" | "pdftexcatalog" => {
                let input = if command == "info" || command == "pdftexcatalog" {
                    pdftex_references(raw)
                } else {
                    raw.to_owned()
                };
                let value = substitute(c, &input, x, y);
                let dict = dictionary(&value);
                let doc = &mut *(*c).document;
                if command == "docview" || command == "pdftexcatalog" {
                    doc.catalog.extend(dict);
                } else {
                    doc.info.extend(dict);
                }
                true
            }
            "put" => {
                let ne = token_end(raw);
                let name = &raw[..ne];
                if name.starts_with('@') {
                    let object = named_get(c, name.as_ptr().cast(), name.len(), false);
                    if !object.is_null() && (*object).written {
                        diagnostic(c, "closed-object", "cannot modify a closed object");
                        return true;
                    }
                    if !object.is_null() && (*object).kind == NO_STREAM {
                        let value = substitute(c, raw[ne..].trim(), x, y);
                        for (key, value) in dictionary(&value) {
                            if key != "Length" && key != "Filter" {
                                kv_set(
                                    &raw mut (*object).dict,
                                    key.as_ptr().cast(),
                                    key.len(),
                                    value.as_ptr().cast(),
                                    value.len(),
                                );
                            }
                        }
                        return true;
                    }
                }

                let target = match name {
                    "@catalog" => 0,
                    "@pages" => -1,
                    "@docinfo" => -2,
                    "@names" => -3,
                    _ => match Self::named_reference(c, name) {
                        Some(n) => n,
                        None => return false,
                    },
                };
                let value = substitute(c, raw[ne..].trim(), x, y);
                let dict = dictionary(&value);
                let doc = &mut *(*c).document;
                if target == 0 {
                    doc.catalog.extend(dict);
                } else if target == -2 {
                    doc.info.extend(dict);
                } else if target == -3 {
                    doc.names.extend(dict);
                } else {
                    doc.page_dicts.entry(target).or_default().extend(dict);
                }
                true
            }
            "ann" | "annot" => {
                if !(*c).render {
                    return true;
                }
                let pdftex_annotation=raw.starts_with("@pitexobj");
                let mut value = raw;
                let object = if value.starts_with('@') {
                    let n = token_end(value);
                    let o = named_get(c, value.as_ptr().cast(), n, true);
                    (*o).written = true;
                    value = value[n..].trim_start();
                    (*o).obj
                } else {
                    pdfw_alloc((*c).pw)
                };
                let (mut width, mut height, mut depth) = (0., 0., 0.);
                let mut bbox = None;
                while !value.starts_with("<<") && !value.is_empty() {
                    let key_end=["width","height","depth","bbox"].iter().find(|key|value.starts_with(**key)).map(|key|key.len()).unwrap_or_else(||token_end(value));
                    if key_end == 0 {
                        diagnostic(c, "annotation", "malformed annotation dimensions");
                        return true;
                    }
                    let key = &value[..key_end];
                    value = value[key_end..].trim_start();
                    if key == "bbox" {
                        let mut r = [0.; 4];
                        for coordinate in &mut r {
                            let Some((n, used)) = read_dimension(value) else {
                                diagnostic(c, "annotation", "bbox requires four numbers");
                                return true;
                            };
                            *coordinate = n;
                            value = value[used..].trim_start();
                        }
                        bbox = Some(r);
                    } else {
                        if !matches!(key, "width" | "height" | "depth") {
                            diagnostic(c, "annotation", "unknown annotation dimension");
                            return true;
                        }
                        let Some((number, used)) = read_dimension(value) else {
                            diagnostic(c, "annotation", "invalid annotation dimension");
                            return true;
                        };
                        value = value[used..].trim_start();
                        match key {
                            "width" => width = number,
                            "height" => height = number,
                            _ => depth = number,
                        }
                    }
                }
                if !value.starts_with("<<") {
                    diagnostic(c, "annotation", "missing annotation dictionary");
                    return true;
                }
                let input=if pdftex_annotation{pdftex_references(value)}else{value.to_owned()};
                let value = substitute(c, &input, x, y);
                let dict = dictionary(&value);
                let r = bbox
                    .map(|r| [x + r[0], y + r[1], x + r[2], y + r[3]])
                    .unwrap_or([x, y - depth, x + width, y + height]);
                let margin=(*(*c).document).threads.annotation_margin;let mut r=Self::rectangle(c,r);
                r=[r[0]-margin,r[1]-margin,r[2]+margin,r[3]+margin];
                Self::annotation(c,object,dict,(*c).this_page,r);
                true
            }
            "bann" | "bannot" | "beginann" | "pitexbann"=> {
                if (*c).render {
                    let (input,first_object)=if raw.starts_with('@'){
                        let n=token_end(raw);let object=named_get(c,raw.as_ptr().cast(),n,true);(*object).written=true;(&raw[n..],Some((*object).obj))
                    }else{(raw,None)};
                    let mut input=input.trim_start();let(mut fixed_width,mut fixed_height,mut fixed_depth)=(None,None,None);
                    if command=="pitexbann" {
                        while !input.is_empty()&&!input.starts_with("<<"){
                            let Some(key)=["width","height","depth"].iter().find(|key|input.starts_with(**key))else{diagnostic(c,"link","invalid link dimensions");return true;};
                            input=input[key.len()..].trim_start();let Some((value,used))=read_dimension(input)else{diagnostic(c,"link","invalid link dimension");return true;};input=input[used..].trim_start();
                            match *key{"width"=>fixed_width=Some(value),"height"=>fixed_height=Some(value),_=>fixed_depth=Some(value)}
                        }
                    }
                    let input=if command=="pitexbann"{pdftex_references(input)}else{input.to_owned()};
                    let value = substitute(c, &input, x, y);
                    let dict = dictionary(&value);
                    let (start_box,level)=pdf_threads::Threads::link_box(c);
                    let pdftex=(command=="pitexbann").then(||{
                        let mut link=PdftexLink{width:fixed_width,height:fixed_height,depth:fixed_depth,open:None};
                        if let Some((id,_,_,parent,baseline))=pdf_threads::Threads::current_box(c){link.open=Some((id,link.segment(parent,baseline,x)));}
                        link
                    });
                    (*(*c).document).links.push(Link {start_box,level,first_object,pdftex,matrix:(*(*c).document).ctm,dict,boxes:Vec::new()});
                }
                true
            }
            "eann" | "eannot" | "endann" => {
                if let Some(mut link) = (*(*c).document).links.pop() {
                    if let Some(pdftex)=link.pdftex.as_mut(){
                        if let Some((_,mut r))=pdftex.open.take(){
                            if pdftex.width.is_none(){r[2]=x;}
                            link.boxes.push(((*c).this_page,Self::rectangle(c,r),None));
                        }
                    }
                    for (index,(page,mut rectangle,_))in link.boxes.into_iter().enumerate(){
                        let object=if index==0{link.first_object.unwrap_or_else(||pdfw_alloc((*c).pw))}else{pdfw_alloc((*c).pw)};
                        let margin=(*(*c).document).threads.link_margin;
                        rectangle=[rectangle[0]-margin,rectangle[1]-margin,rectangle[2]+margin,rectangle[3]+margin];
                        Self::annotation(c,object,link.dict.clone(),page,rectangle);
                    }
                }
                true
            }
            "fitrdest"=>{
                if !(*c).render{return true;}
                let ptr=raw.as_ptr().cast::<::core::ffi::c_char>();let end=ptr.add(raw.len());let ne=skip_value(ptr,end).offset_from(ptr) as usize;
                if ne==0{diagnostic(c,"destination","FitR destination requires a name");return true;}
                let name=raw[..ne].to_owned();let mut input=raw[ne..].trim_start();
                let(mut width,mut height,mut depth)=pdf_threads::Threads::dimensions(c).unwrap_or((0.,0.,0.));
                while !input.is_empty(){let Some(key)=["width","height","depth"].iter().find(|key|input.starts_with(**key))else{diagnostic(c,"destination","invalid FitR dimensions");return true;};input=input[key.len()..].trim_start();let Some((value,used))=read_dimension(input)else{diagnostic(c,"destination","invalid FitR dimension");return true;};input=input[used..].trim_start();match *key{"width"=>width=value,"height"=>height=value,_=>depth=value}}
                let r=Self::rectangle(c,[x,y-depth,x+width,y+height]);
                Self::destination(c,name,format!("[{} 0 R /FitR {} {} {} {}]",(*c).this_page,r[0],r[1],r[2],r[3]));true
            },
            "dest" => {
                if !(*c).render {
                    return true;
                }
                let ptr = raw.as_ptr().cast::<::core::ffi::c_char>();
                let end = ptr.add(raw.len());
                let ne = skip_value(ptr, end).offset_from(ptr) as usize;
                if ne > 0 {
                    let name = raw[..ne].to_owned();
                    let value = substitute(c, raw[ne..].trim(), x, y);
                    Self::destination(c,name,value);
                }
                true
            }
            "outline" | "out" => {
                if !(*c).render && !(*(*c).document).after_last_page {
                    return true;
                }
                let mut raw = raw;
                let mut open = true;
                if raw.starts_with('[') {
                    if let Some(i) = raw.find(']') {
                        open = !raw[..=i].contains('-');
                        raw = raw[i + 1..].trim_start();
                    }
                }
                let n = raw
                    .bytes()
                    .position(|b| !b.is_ascii_digit() && b != b'-')
                    .unwrap_or(raw.len());
                let level = raw[..n].parse::<i32>().unwrap_or(1);
                raw = raw[n..].trim_start();
                let value = substitute(c, raw, x, y);
                let dict = dictionary(&value);
                let object = pdfw_alloc((*c).pw);
                (*(*c).document).outlines.push(Outline {
                    object,
                    level,
                    open,
                    dict,
                });
                true
            }
            "close" => {
                let n = token_end(raw);
                let object = named_get(c, raw.as_ptr().cast(), n, false);
                if !object.is_null() {
                    write_named(c, object);
                } else {
                    diagnostic(c, "close", "named object was not defined");
                }
                true
            }
            "refobj" => true,
            "names" => {
                let n = token_end(raw.strip_prefix('/').unwrap_or(raw));
                let category = raw.trim_start_matches('/');
                let category = &category[..n];
                let tail = raw.strip_prefix('/').unwrap_or(raw)[n..].trim();
                let value = substitute(c, tail, x, y);
                let ptr = value.as_ptr().cast::<::core::ffi::c_char>();
                let end = ptr.add(value.len());
                let mut p = pdf_space(ptr, end);
                if p < end && *p == b'[' as _ {
                    p = p.add(1);
                }
                while p < end && *p != b']' as _ {
                    let ne = skip_value(p, end);
                    let vs = pdf_space(ne, end);
                    let ve = skip_value(vs, end);
                    if ne <= p || ve <= vs {
                        diagnostic(c, "names", "malformed name-tree entry");
                        break;
                    }
                    let name = text(p, ne.offset_from(p) as usize);
                    let object = text(vs, ve.offset_from(vs) as usize);
                    if category == "Dests" {
                        Self::destination(c,name,object);
                    } else if let Some(key) = pdf_string_bytes(&name) {
                        (*(*c).document)
                            .name_trees
                            .entry(category.to_owned())
                            .or_default()
                            .insert(key, (name, object));
                    } else {
                        diagnostic(c, "names", "name-tree key must be a PDF string");
                    }
                    p = pdf_space(ve, end);
                }
                true
            }
            "stream" | "fstream" => {
                if !raw.starts_with('@') {
                    diagnostic(c, "stream", "stream requires a named object");
                    return true;
                }
                let n = token_end(raw);
                let name = &raw[..n];
                let tail = raw[n..].trim_start();
                let ptr = tail.as_ptr().cast::<::core::ffi::c_char>();
                let end = ptr.add(tail.len());
                let de = skip_value(ptr, end);
                let len = de.offset_from(ptr) as usize;
                let Some(mut bytes) = pdf_string_bytes(&tail[..len]) else {
                    diagnostic(c, "stream", "stream source must be a PDF string");
                    return true;
                };
                if command == "fstream" {
                    let Ok(filename) = std::ffi::CString::new(bytes) else {
                        diagnostic(c, "stream", "invalid stream file name");
                        return true;
                    };
                    let Some(load) = (*(*c).w).res.load else {
                        diagnostic(c, "stream", "stream file resolver unavailable");
                        return true;
                    };
                    let file = load((*(*c).w).res.env, filename.as_ptr(), RES_IMAGE);
                    if file.is_null() {
                        diagnostic(c, "stream", "stream file was not found");
                        return true;
                    }
                    bytes = std::slice::from_raw_parts((*file).data, (*file).len).to_vec();
                    tbuf_drop(file);
                }
                let input = if name.starts_with("@pitexobj") {
                    pdftex_references(tail[len..].trim())
                } else {
                    tail[len..].to_owned()
                };
                let value = substitute(c, &input, x, y);
                let dict = dictionary(&value);
                let object = named_get(c, name.as_ptr().cast(), name.len(), true);
                if (*object).written {
                    diagnostic(c, "stream", "stream object is already closed");
                    return true;
                }
                (*object).kind = NO_STREAM;
                pbuf_clear(&raw mut (*object).array);
                pbuf_append(&raw mut (*object).array, bytes.as_ptr().cast(), bytes.len());
                for (key, value) in dict {
                    if key != "Length" {
                        kv_set(
                            &raw mut (*object).dict,
                            key.as_ptr().cast(),
                            key.len(),
                            value.as_ptr().cast(),
                            value.len(),
                        );
                    }
                }
                true
            }
            _ => false,
        }
    }
    pub unsafe fn page_body(c: *mut conv_ctx, out: *mut pbuf, page: i32) {
        pdf_threads::Threads::page_body(c,out,page);
        let doc = &*(*c).document;
        if let Some(dict) = doc.page_dicts.get(&page) {
            body(out, dict);
        }
        if let Some(array) = doc.annotation_arrays.get(&page) {
            append(out, &format!("/Annots {array} 0 R"));
        }
    }
    pub unsafe fn pages_body(c: *mut conv_ctx, out: *mut pbuf) {
        if let Some(dict) = (*(*c).document).page_dicts.get(&-1) {
            body(out, dict);
        }
    }
    pub unsafe fn catalog_body(c: *mut conv_ctx, out: *mut pbuf) {
        body(out, &(*(*c).document).catalog);
    }
    pub unsafe fn info_body(c: *mut conv_ctx, out: *mut pbuf) {
        let mut dict = (*(*c).document).info.clone();
        dict.entry("Producer".into())
            .or_insert_with(|| "(Pitex embedded editing preview)".into());
        dict.entry("Subject".into())
            .or_insert_with(|| "(Editing preview - not final compiler output)".into());
        (*(*c).document).backend.info_policy().automatic_info(&mut dict,crate::pdf_metadata::creation_date(),"Pitex embedded XeTeX editing preview");
        body(out, &dict);
    }
    pub unsafe fn finish(c: *mut conv_ctx) {
        if font_map_duplicate_count((*(*c).w).fonts)>0&&(*(*c).document).backend.integer("pdfsuppresswarningdupmap")<=0{diagnostic(c,"duplicate-font-map","duplicate font map entry ignored; use replacement mode to override it");}
        pdf_threads::Threads::finish(c);
        let doc = &mut *(*c).document;
        // The named objects are complete now.
        for (joined, objects, own) in &doc.joined_resources {
            let mut dict = named_entries(c, objects);
            dict.extend(own.clone());
            write_object(c, *joined, &dict);
        }
        // Arrays are written after every page, including links ending on a
        // later page; page dictionaries already hold these stable references.
        for (page, object) in &doc.annotation_arrays {
            pdfw_begin((*c).pw, *object);
            let out = pdfw_out((*c).pw);
            append(out, "[");
            if let Some(annots) = doc.annotations.get(page) {
                for annotation in annots {
                    append(out, &format!("{annotation} 0 R "));
                }
            }
            append(out, "]");
            pdfw_end((*c).pw);
        }
        for (category, tree) in &doc.name_trees {
            let object = pdfw_alloc((*c).pw);
            pdfw_begin((*c).pw, object);
            let out = pdfw_out((*c).pw);
            append(out, "<</Names[");
            for (_, (name, value)) in tree {
                append(out, &format!("{name} {value}\n"));
            }
            append(out, "]>>");
            pdfw_end((*c).pw);
            doc.names.insert(category.clone(), format!("{object} 0 R"));
        }
        if !doc.destinations.is_empty() {
            let object = pdfw_alloc((*c).pw);
            pdfw_begin((*c).pw, object);
            let out = pdfw_out((*c).pw);
            append(out, "<</Names[");
            for (_, (name, value)) in &doc.destinations {
                append(out, &format!("{name} {value}\n"));
            }
            append(out, "]>>");
            pdfw_end((*c).pw);
            doc.names.insert("Dests".into(), format!("{object} 0 R"));
        }
        if !doc.names.is_empty() || doc.catalog.contains_key("Names") {
            let existing = doc.catalog.remove("Names").unwrap_or_else(|| "<<>>".into());
            let mut names = dictionary(&existing);
            let indirect = existing
                .split_ascii_whitespace()
                .next()
                .and_then(|n| n.parse::<i32>().ok())
                .and_then(|number| {
                    (0..(*c).nnamed)
                        .find(|i| (*(*c).named.offset(*i as isize)).obj == number)
                        .map(|i| (*c).named.offset(i as isize))
                });
            if let Some(object) = indirect {
                for (key, value) in &doc.names {
                    kv_set(
                        &raw mut (*object).dict,
                        key.as_ptr().cast(),
                        key.len(),
                        value.as_ptr().cast(),
                        value.len(),
                    );
                }
                let mut merged = BTreeMap::new();
                for i in 0..(*object).dict.n {
                    let entry = &*(*object).dict.items.add(i as usize);
                    merged.insert(std::ffi::CStr::from_ptr(entry.key).to_string_lossy().into_owned(),std::ffi::CStr::from_ptr(entry.value).to_string_lossy().into_owned());
                }
                write_object(c,doc.names_object,&merged);
                doc.catalog.insert("Names".into(),format!("{} 0 R",doc.names_object));
            } else {
                names.extend(doc.names.clone());
                write_object(c,doc.names_object,&names);
                doc.catalog.insert("Names".into(),format!("{} 0 R",doc.names_object));
            }
        } else {
            write_object(c,doc.names_object,&BTreeMap::new());
        }
        if !doc.outlines.is_empty() {
            let root = pdfw_alloc((*c).pw);
            let n = doc.outlines.len();
            let mut parent = vec![None; n];
            let mut children = vec![Vec::new(); n + 1];
            let mut sibling_index = vec![0usize; n];
            let mut stack: Vec<usize> = Vec::new();
            for i in 0..n {
                while stack
                    .last()
                    .is_some_and(|j| doc.outlines[*j].level >= doc.outlines[i].level)
                {
                    stack.pop();
                }
                parent[i] = stack.last().copied();
                let slot = parent[i].map(|p| p + 1).unwrap_or(0);
                sibling_index[i] = children[slot].len();
                children[slot].push(i);
                stack.push(i);
            }
            let visible = outline_visible_counts(&parent, &doc.outlines);
            for i in 0..n {
                let item = &doc.outlines[i];
                let mut dict = item.dict.clone();
                let p = parent[i].map(|p| doc.outlines[p].object).unwrap_or(root);
                dict.insert("Parent".into(), format!("{p} 0 R"));
                let siblings = &children[parent[i].map(|p| p + 1).unwrap_or(0)];
                let at = sibling_index[i];
                if at > 0 {
                    dict.insert(
                        "Prev".into(),
                        format!("{} 0 R", doc.outlines[siblings[at - 1]].object),
                    );
                }
                if at + 1 < siblings.len() {
                    dict.insert(
                        "Next".into(),
                        format!("{} 0 R", doc.outlines[siblings[at + 1]].object),
                    );
                }
                if let (Some(first), Some(last)) = (children[i + 1].first(), children[i + 1].last())
                {
                    dict.insert(
                        "First".into(),
                        format!("{} 0 R", doc.outlines[*first].object),
                    );
                    dict.insert("Last".into(), format!("{} 0 R", doc.outlines[*last].object));
                    let count = visible[i + 1] as i32;
                    dict.insert(
                        "Count".into(),
                        (if item.open { count } else { -count }).to_string(),
                    );
                }
                write_object(c, item.object, &dict);
            }
            let mut dict = BTreeMap::new();
            dict.insert("Type".into(), "/Outlines".into());
            dict.insert("Count".into(), visible[0].to_string());
            dict.insert(
                "First".into(),
                format!("{} 0 R", doc.outlines[children[0][0]].object),
            );
            dict.insert(
                "Last".into(),
                format!("{} 0 R", doc.outlines[*children[0].last().unwrap()].object),
            );
            write_object(c, root, &dict);
            doc.catalog.insert("Outlines".into(), format!("{root} 0 R"));
        }
    }
}

// OpenType vertical metrics. Positions are normalized to PDF glyph space;
// malformed optional font tables use the PDF-defined vertical defaults.
fn u16be(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}
fn i16be(bytes: &[u8], offset: usize) -> Option<i16> {
    Some(i16::from_be_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}
fn u32be(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}
fn table<'a>(sfnt: &'a [u8], tag: &[u8; 4]) -> Option<&'a [u8]> {
    let count = u16be(sfnt, 4)? as usize;
    for index in 0..count {
        let at = 12 + index * 16;
        if sfnt.get(at..at + 4)? == tag {
            let offset = u32be(sfnt, at + 8)? as usize;
            let length = u32be(sfnt, at + 12)? as usize;
            return sfnt.get(offset..offset.checked_add(length)?);
        }
    }
    None
}
pub unsafe fn vertical_metrics(c: *mut conv_ctx, font: *mut pdf_font, out: *mut pbuf) {
    let face = &*(*font).nf;
    let sfnt = std::slice::from_raw_parts(face.sfnt, face.sfnt_len);
    let scale = 1000. / face.units_per_em.max(1) as f64;
    let vhea = table(sfnt, b"vhea");
    let vmtx = table(sfnt, b"vmtx");
    let vorg = table(sfnt, b"VORG");
    let count = vhea.and_then(|t| u16be(t, 34)).unwrap_or(0) as usize;
    if count == 0 {
        return;
    }
    append(out, "/DW2[880 -1000]/W2[");
    for gid in 0..(*font).nused as usize {
        if *(*font).used.add(gid) == 0 {
            continue;
        }
        let advance = vmtx
            .and_then(|t| u16be(t, gid.min(count - 1) * 4))
            .map(|v| v as f64 * scale)
            .unwrap_or(1000.);
        let horizontal = native_advance((*font).nf, gid as i32) as f64 * scale / 2.;
        let origin = if let Some(t) = vorg {
            let mut origin = i16be(t, 4).unwrap_or((880. / scale) as i16) as f64 * scale;
            for index in 0..u16be(t, 6).unwrap_or(0) as usize {
                let offset = 8 + index * 4;
                if u16be(t, offset) == Some(gid as u16) {
                    origin = i16be(t, offset + 2).unwrap_or(0) as f64 * scale;
                    break;
                }
            }
            origin
        } else {
            let bearing_offset = if gid < count {
                gid * 4 + 2
            } else {
                count * 4 + (gid - count) * 2
            };
            let bearing = vmtx.and_then(|t| i16be(t, bearing_offset)).unwrap_or(0) as f64;
            let ymax = table(sfnt, b"head").and_then(|head| {
                let format = i16be(head, 50)?;
                let loca = table(sfnt, b"loca")?;
                let glyf = table(sfnt, b"glyf")?;
                let offset = if format == 0 {
                    u16be(loca, gid * 2)? as usize * 2
                } else {
                    u32be(loca, gid * 4)? as usize
                };
                Some(i16be(glyf, offset + 8)? as f64)
            });
            ymax.map(|y| (y + bearing) * scale).unwrap_or(880.)
        };
        append(
            out,
            &format!("{gid}[{:.6} {:.6} {:.6}]", -advance, horizontal, origin),
        );
    }
    append(out, "]");
    let _ = c;
}

// pdfTeX's public object numbers are local engine IDs, not converter object
// numbers. Translate indirect references at token boundaries, leaving PDF
// strings, hex strings, names, comments, and generation numbers intact.
pub(super) fn pdftex_references(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = String::new();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        if bytes[at] == b'(' {
            at += 1;
            let mut depth = 1;
            while at < bytes.len() && depth > 0 {
                match bytes[at] {
                    b'\\' => {
                        at = (at + 2).min(bytes.len());
                        continue;
                    }
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                at += 1;
            }
        } else if bytes[at] == b'<' && bytes.get(at + 1) == Some(&b'<') {
            at += 2;
        } else if bytes[at] == b'<' {
            at += 1;
            while at < bytes.len() && bytes[at] != b'>' {
                at += 1;
            }
            at = (at + 1).min(bytes.len());
        } else if bytes[at] == b'%' {
            while at < bytes.len() && bytes[at] != b'\n' {
                at += 1;
            }
        } else if bytes[at] == b'/' {
            at += 1;
            while at < bytes.len()
                && !bytes[at].is_ascii_whitespace()
                && !b"()<>[]{}/%".contains(&bytes[at])
            {
                at += 1;
            }
        } else if bytes[at].is_ascii_digit()
            && (at == 0 || bytes[at - 1].is_ascii_whitespace() || b"[<>".contains(&bytes[at - 1]))
        {
            at += 1;
            while at < bytes.len() && bytes[at].is_ascii_digit() {
                at += 1;
            }
            let number = &value[start..at];
            let mut q = at;
            while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                q += 1;
            }
            if bytes.get(q) == Some(&b'0') && bytes.get(q + 1).is_some_and(u8::is_ascii_whitespace)
            {
                q += 1;
                while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                    q += 1;
                }
                if bytes.get(q) == Some(&b'R')
                    && (q + 1 == bytes.len()
                        || bytes[q + 1].is_ascii_whitespace()
                        || b"]<>/".contains(&bytes[q + 1]))
                {
                    out.push_str(&format!("@pitexobj{number}"));
                    at = q + 1;
                    continue;
                }
            }
        } else {
            at += value[at..].chars().next().map(char::len_utf8).unwrap_or(1);
        }
        out.push_str(&value[start..at]);
    }
    out
}
pub unsafe fn substitute_pdftex(
    c: *mut conv_ctx,
    s: *const ::core::ffi::c_char,
    len: usize,
    x: f64,
    y: f64,
) -> *mut ::core::ffi::c_char {
    let value = pdftex_references(&text(s, len));
    subst_names(c, value.as_ptr().cast(), value.len(), x, y)
}
/// The `pdf:` command name this driver handles for a dvipdfmx synonym
/// (dvipdfmx's `pdfm_handlers` table), so `pdf:object` works like `pdf:obj`.
pub fn special_command(name: &[u8]) -> &[u8] {
    match name {
        b"annotation" | b"annotate" | b"annot" => b"ann",
        b"bannot" | b"beginann" => b"bann",
        b"eannot" | b"endann" => b"eann",
        b"destination" => b"dest",
        b"object" => b"obj",
        b"art" => b"article",
        b"img" | b"epdf" => b"image",
        b"begincolor" => b"bcolor",
        b"setcolor" => b"scolor",
        b"endcolor" => b"ecolor",
        b"begintransform" | b"begintrans" => b"btrans",
        b"endtransform" | b"endtrans" => b"etrans",
        b"bform" => b"bxobj",
        b"eform" => b"exobj",
        _ => name,
    }
}
/// For a `pdf:obj` value `<< ... >> stream ... endstream`, the length of the
/// dictionary text and the stream data. Like dvipdfmx, the data is `/Length`
/// bytes after the end of line that follows `stream`.
pub unsafe fn object_stream(value: &[u8]) -> Option<(usize, &[u8])> {
    let start = value.as_ptr().cast::<::core::ffi::c_char>();
    let end = start.add(value.len());
    let dict = skip_ws(start, end);
    if end.offset_from(dict) < 2 || *dict != b'<' as _ || *dict.add(1) != b'<' as _ {
        return None;
    }
    let dict_end = skip_value(dict, end).offset_from(start) as usize;
    let mut at = skip_ws(start.add(dict_end), end).offset_from(start) as usize;
    if !value[at..].starts_with(b"stream") {
        return None;
    }
    at += 6;
    if value[at..].starts_with(b"\n") {
        at += 1;
    } else if value[at..].starts_with(b"\r\n") {
        at += 2;
    }
    let length = dictionary(&String::from_utf8_lossy(&value[..dict_end]))
        .get("Length")?
        .trim()
        .parse::<usize>()
        .ok()?;
    let data = value.get(at..at.checked_add(length)?)?;
    let rest = skip_ws(start.add(at + length), end).offset_from(start) as usize;
    value[rest..].starts_with(b"endstream").then_some((dict_end, data))
}

#[cfg(test)]
#[path = "pdf_writer_tests.rs"]
mod pdf_writer_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dvipdfmx_synonyms_reach_the_short_command() {
        for (long, short) in [
            ("object", "obj"), ("annotation", "ann"), ("annotate", "ann"), ("annot", "ann"),
            ("destination", "dest"), ("bannot", "bann"), ("endann", "eann"), ("epdf", "image"),
            ("img", "image"), ("begincolor", "bcolor"), ("setcolor", "scolor"),
            ("endcolor", "ecolor"), ("begintransform", "btrans"), ("endtrans", "etrans"),
            ("bform", "bxobj"), ("eform", "exobj"), ("art", "article"),
        ] {
            assert_eq!(special_command(long.as_bytes()), short.as_bytes(), "{long}");
        }
        for name in ["obj", "ann", "out", "thread", "objects", ""] {
            assert_eq!(special_command(name.as_bytes()), name.as_bytes());
        }
    }
    #[test]
    fn object_values_keep_their_stream_data() {
        unsafe {
            let value = b" << /ShadingType 5 /Length 6 >>\n\tstream\n\x00>>\nab\nendstream ";
            let (dict, data) = object_stream(value).unwrap();
            assert_eq!(&value[..dict], b" << /ShadingType 5 /Length 6 >>");
            assert_eq!(data, b"\x00>>\nab");
            assert!(object_stream(b"<< /Length 6 >> stream\nab endstream").is_none());
            assert!(object_stream(b"<< /Type /Pattern >>").is_none());
        }
    }
    #[test]
    fn primitive_references_preserve_pdf_strings_and_names() {
        assert_eq!(
            pdftex_references(
                "<< /Obj 17 0 R /Array[3 0 R] /Literal(17 0 R) /Hex<313720302052> /17 0 R >>"
            ),
            "<< /Obj @pitexobj17 /Array[@pitexobj3] /Literal(17 0 R) /Hex<313720302052> /17 0 R >>"
        );
        assert_eq!(pdftex_references("% 8 0 R\n9 0 R"), "% 8 0 R\n@pitexobj9");
    }
    #[test]
    fn dictionaries_keep_nested_actions_and_indirect_references() {
        unsafe {
            let parsed = dictionary(
                "<< /Title(Outer (nested) title) /A<</S/GoTo/D(section.1)>> /Next 12 0 R >>",
            );
            assert_eq!(parsed.get("Title").unwrap(), "(Outer (nested) title)");
            assert_eq!(parsed.get("A").unwrap(), "<</S/GoTo/D(section.1)>>");
            assert_eq!(parsed.get("Next").unwrap(), "12 0 R");
        }
    }
    #[test]
    fn annotation_dimensions_use_pdf_points() {
        assert!((dimension("72.27pt").unwrap() - 72.).abs() < 1e-10);
        assert!((dimension("25.4mm").unwrap() - 72.).abs() < 1e-10);
        assert!((dimension("65536sp").unwrap() - 72. / 72.27).abs() < 1e-10);
    }
    /// What the specials write into a page whose origin is its lower left corner. Between
    /// them, "rule" stands for a rule of TeX, 5 wide and 2 high, "text" for a letter and
    /// "glyph" for one of a font.
    fn page(steps: &[(&str, f64)]) -> String {
        unsafe {
            let mut c: conv_ctx = std::mem::zeroed();
            (c.render, c.ntargets, c.page_mag, c.conv) = (true, 1, 1., 1.);
            let mut font: pdf_font = std::mem::zeroed();
            c.pfonts = &raw mut font;
            c.document = Box::into_raw(Box::new(Document { origin: Some([0., 0.]), ..Document::default() }));
            c.font_output = Box::into_raw(Box::new(font_output::State::default()));
            c.postscript = Box::into_raw(Box::new(crate::shared_postscript::Interpreter::new()));
            let c = &raw mut c;
            for (step, h) in steps {
                match *step {
                    "rule" => emit_rule(c, *h, 0., 5., 2.),
                    "glyph" => emit_glyph(c, 0, 10., 1., 0., *h, 0., b"A".as_ptr(), 1, 500.),
                    "text" if (*c).in_bt => pbuf_puts(&raw mut (*cur(c)).content, b"more\n\0".as_ptr().cast()),
                    "text" => {
                        pbuf_puts(&raw mut (*cur(c)).content, b"BT\n\0".as_ptr().cast());
                        (*c).in_bt = true;
                    }
                    special => {
                        let special = std::ffi::CString::new(special).unwrap();
                        do_special(c, special.as_ptr(), special.as_bytes().len(), *h, 0.);
                    }
                }
            }
            let content = &(*c).targets[0].content;
            let text = String::from_utf8(std::slice::from_raw_parts(content.data, content.len).to_vec()).unwrap();
            pbuf_free(&raw mut (*c).targets[0].content);
            drop(Box::from_raw((*c).document));
            drop(Box::from_raw((*c).font_output));
            drop(Box::from_raw((*c).postscript));
            text
        }
    }
    /// Two opposite corners of every rule and every drawn rectangle on the page.
    fn rectangles(content: &str) -> Vec<[f64; 4]> {
        let (mut m, mut saved, mut n) = (mat_1(), vec![], vec![]);
        let (mut path, mut found) = (vec![], vec![]);
        for word in content.split_whitespace() {
            if let Ok(number) = word.parse::<f64>() {
                n.push(number);
                continue;
            }
            let at = |m: mat, x: f64, y: f64| (m.a * x + m.c * y + m.e, m.b * x + m.d * y + m.f);
            match (word, &n[..]) {
                ("q", _) => saved.push(m),
                ("Q", _) => m = saved.pop().unwrap(),
                ("cm", &[a, b, c, d, e, f]) => m = unsafe { mat_mul(mat { a, b, c, d, e, f }, m) },
                ("re", &[x, y, w, h]) => path = vec![at(m, x, y), at(m, x + w, y), at(m, x + w, y + h)],
                ("m" | "l", &[x, y]) => path.push(at(m, x, y)),
                ("f", _) => {
                    let (p, q) = (path[0], path[2]);
                    found.push([p.0, p.1, q.0, q.1].map(|v| (v * 100.).round() / 100.));
                }
                _ => {}
            }
            if matches!(word, "f" | "n" | "S") {
                path.clear();
            }
            n.clear();
        }
        found
    }
    fn mat_1() -> mat {
        mat { a: 1., b: 0., c: 0., d: 1., e: 0., f: 0. }
    }
    // As \rput does it.
    const PUT: &str = "PST: /outer matrix currentmatrix def 100 50 translate /PutBegin {} def";
    const END: &str = "PST: outer setmatrix /PutEnd {} def";
    #[test]
    fn a_box_in_moved_text_grows_and_turns_about_its_own_place() {
        let plain = rectangles(&page(&[(PUT, 0.), ("rule", 10.), (END, 0.), ("rule", 10.)]));
        assert_eq!(plain, [[110., 50., 115., 52.], [10., 0., 15., 2.]]);
        for (open, close) in [("x:bscale 2 2", "x:escale"), ("pdf:btrans scale 2", "pdf:etrans"), ("pdf:bt xscale 2 yscale 2", "pdf:et")] {
            let content = page(&[(PUT, 0.), (open, 10.), ("rule", 10.), (close, 0.), ("rule", 10.), (END, 0.), ("rule", 10.)]);
            assert_eq!(rectangles(&content), [[110., 50., 120., 54.], [110., 50., 115., 52.], [10., 0., 15., 2.]], "{open}");
        }
        let turned = page(&[(PUT, 0.), ("x:gsave", 0.), ("x:rotate 90", 10.), ("rule", 10.), ("x:grestore", 0.), (END, 0.)]);
        assert_eq!(rectangles(&turned), [[110., 50., 108., 55.]]);
        // Boxes in each other, and moved text in the inner one: 2 * (100, 50) from there.
        let nested = page(&[("x:bscale 2 2", 0.), (PUT, 0.), ("pdf:btrans", 0.), ("x:scale 3 3", 10.), ("rule", 10.), ("pdf:etrans", 0.), (END, 0.), ("rule", 0.), ("x:escale", 0.), ("rule", 0.)]);
        assert_eq!(rectangles(&nested), [[220., 100., 250., 112.], [0., 0., 10., 4.], [0., 0., 5., 2.]]);
    }
    #[test]
    fn drawings_and_nodes_in_a_box_are_where_its_text_is() {
        let square = "pst: 0 0 5 2 rectfill";
        let content = page(&[(PUT, 0.), ("x:bscale 2 2", 10.), (square, 10.), ("PST: /here matrix currentmatrix def", 0.), ("x:escale", 0.), (END, 0.),
            ("PST: here setmatrix 10 0 5 2 rectfill", 0.), ("rule", 0.)]);
        assert_eq!(rectangles(&content), [[110., 50., 120., 54.], [110., 50., 120., 54.], [0., 0., 5., 2.]]);
    }
    #[test]
    fn a_figure_moves_with_the_text_around_it() {
        // The figure is missing here: what counts is the matrix around its drawing.
        unsafe {
            let mut c: conv_ctx = std::mem::zeroed();
            let figure = |c: &mut conv_ctx| { let m = drawing_matrix(c, true); [m.a, m.d, m.e, m.f] };
            assert_eq!(figure(&mut c), [1., 1., 0., 0.]);
            (c.ps_has_mat, c.ps_mat) = (true, mat { a: 3., b: 0., c: 0., d: 3., e: 100., f: 50. });
            assert_eq!(figure(&mut c), [3., 3., 100., 50.]);
        }
    }
    #[test]
    fn a_clip_cuts_the_text_in_its_box_and_nothing_behind_it() {
        let clip = "PST: newpath 0 0 20 20 rectclip";
        let content = page(&[("pst: 0 0 5 2 rectfill", 0.), ("x: gsave", 0.), (clip, 0.), ("rule", 0.), ("x: grestore", 0.), ("rule", 0.), ("pst: 0 0 5 2 rectfill", 0.)]);
        let clipped = content.find("W n").expect("no clip");
        let rule = content.find("re f").unwrap();
        assert!(clipped < rule && !content[clipped..rule].contains('Q'), "{content}");
        assert!(!content[content.find("re f\nQ").unwrap()..].contains('W'), "{content}");
        assert_eq!(rectangles(&content).len(), 4);
        assert!(!page(&[("x: gsave", 0.), ("PST: newpath 5 5 moveto clip", 0.), ("rule", 0.), ("x: grestore", 0.)]).contains('W'));
        // One without a path is for the next drawing or the next clip only.
        let empty = "PST: newpath 5 5 moveto clip";
        assert_eq!(rectangles(&page(&[(empty, 0.), ("pst: 0 0 5 2 rectfill", 0.), ("rule", 0.), ("pst: 0 0 5 2 rectfill", 0.)])).len(), 2);
        assert_eq!(page(&[(empty, 0.), (clip, 0.), ("pst: 0 0 5 2 rectfill", 0.)]).matches('W').count(), 0);
        // Without PostScript, only the page content is told of the box.
        assert_eq!(page(&[("x:gsave", 0.), ("rule", 0.), ("x:grestore", 0.)]).split_whitespace().collect::<Vec<_>>().join(" "), "q 0 0 5 2 re f Q");
    }
    #[test]
    fn an_arc_ends_whatever_its_angles_are() {
        let arc = |angles: &str| page(&[("sh 1", 0.), (&format!("ia 0 0 9000 9000 {angles}"), 0.)]);
        assert_eq!(arc("3 1").matches(" c\n").count(), 3);
        for angles in ["1e11 1", "1e30 -1e30", "0 -1e300"] {
            assert!(arc(angles).contains(" c\n"), "{angles}");
        }
    }
    #[test]
    fn moved_text_starts_a_new_text_object_and_other_text_does_not() {
        let ends = |special: &str| page(&[("text", 0.), (special, 0.), ("text", 0.)]).contains("ET");
        assert!(ends(PUT));
        assert!(!ends("PST: /a 1 def"));
        assert!(!ends("PST: gsave 10 0 translate grestore"));
    }
    #[test]
    fn a_clip_of_moved_text_lasts_until_the_document_ends_it() {
        let shown = |mode: &str| page(&[(PUT, 0.), (mode, 0.), ("glyph", 10.), ("pdf:literal direct (end)", 0.)]);
        let clip = shown("pdf:literal direct q 7 Tr");
        assert!(clip.contains("1 0 0 1 110 50 Tm") && !clip.contains("Q\n"), "{clip}");
        assert!(shown("pdf:literal direct q 0 Tr").contains("1 0 0 1 10 0 Tm"));
    }
    #[test]
    fn a_colour_of_pstricks_is_not_the_colour_of_text() {
        assert!(!page(&[("PST: 0 setgray", 0.), ("rule", 0.)]).contains('g'));
        assert!(!page(&[("PST: 1 0 0 setrgbcolor", 0.), ("rule", 0.)]).contains("rg"));
        assert!(page(&[("ps: 1 0 0 setrgbcolor", 0.), ("rule", 0.)]).contains("rg"));
        assert!(page(&[("pst: 1 0 0 setrgbcolor 0 0 5 2 rectfill", 0.), ("rule", 0.)]).contains("rg"));
    }
    #[test]
    fn deep_outline_visibility_computes_bottom_up() {
        let depth: usize = 6000;
        let outlines: Vec<Outline> = (0..depth)
            .map(|i| Outline {
                level: i as i32 + 1,
                open: i != depth / 2,
                object: i as i32 + 1,
                dict: BTreeMap::new(),
            })
            .collect();
        let parent: Vec<Option<usize>> = (0..depth).map(|i| i.checked_sub(1)).collect();
        let visible = outline_visible_counts(&parent, &outlines);
        // Root sees items 0..=depth/2 (closed node itself is visible, its descendants are not).
        assert_eq!(visible[0], depth / 2 + 1);
        // The closed node's own child count still reflects its open descendants.
        assert_eq!(visible[depth / 2 + 1], depth - depth / 2 - 1);
    }
}

fn outline_visible_counts(parent: &[Option<usize>], outlines: &[Outline]) -> Vec<usize> {
    let n = outlines.len();
    let mut visible = vec![0usize; n + 1];
    for i in (0..n).rev() {
        let slot = parent[i].map(|p| p + 1).unwrap_or(0);
        visible[slot] += 1 + if outlines[i].open { visible[i + 1] } else { 0 };
    }
    visible
}

unsafe fn diagnostic(c: *mut conv_ctx, feature: &str, message: &str) {
    let key = std::ffi::CString::new(format!("pdf-{feature}")).unwrap();
    let message = std::ffi::CString::new(message).unwrap();
    warn_once(
        c,
        key.as_ptr(),
        b"PDF special: %s\0".as_ptr().cast(),
        message.as_ptr(),
    );
}
unsafe fn pdf_space(
    mut p: *const ::core::ffi::c_char,
    end: *const ::core::ffi::c_char,
) -> *const ::core::ffi::c_char {
    loop {
        while p < end && (*p as u8).is_ascii_whitespace() {
            p = p.add(1);
        }
        if p >= end || *p != b'%' as _ {
            return p;
        }
        while p < end && !matches!(*p as u8, b'\r' | b'\n') {
            p = p.add(1);
        }
    }
}
fn read_dimension(value: &str) -> Option<(f64, usize)> {
    let bytes = value.as_bytes();
    let mut at = 0;
    while at < bytes.len() && (bytes[at].is_ascii_digit() || b"+-.".contains(&bytes[at])) {
        at += 1;
    }
    if at == 0 {
        return None;
    }
    let number = &value[..at];
    let end = at;
    while at < bytes.len() && bytes[at].is_ascii_whitespace() {
        at += 1;
    }
    let unit_start = at;
    while at < bytes.len() && bytes[at].is_ascii_alphabetic() {
        at += 1;
    }
    let unit = &value[unit_start..at];
    let unit = unit.strip_prefix("true").unwrap_or(unit);
    let (n, used) = if let Some(n) = dimension(&format!("{number}{unit}")) {
        (n, at)
    } else if unit_start > end {
        (dimension(number)?, end)
    } else {
        return None;
    };
    n.is_finite().then_some((n, used))
}
fn pdf_string_bytes(value: &str) -> Option<Vec<u8>> {
    let value = value.trim();
    let bytes = value.as_bytes();
    if bytes.first() == Some(&b'<') && bytes.get(1) != Some(&b'<') && bytes.last() == Some(&b'>') {
        let mut digits = bytes[1..bytes.len() - 1]
            .iter()
            .copied()
            .filter(|b| !b.is_ascii_whitespace())
            .collect::<Vec<_>>();
        if digits.len() % 2 != 0 {
            digits.push(b'0');
        }
        return digits
            .chunks_exact(2)
            .map(|p| {
                let hi = (p[0] as char).to_digit(16)?;
                let lo = (p[1] as char).to_digit(16)?;
                Some((hi * 16 + lo) as u8)
            })
            .collect();
    }
    if bytes.first() != Some(&b'(') || bytes.last() != Some(&b')') {
        return None;
    }
    let mut result = Vec::new();
    let mut at = 1;
    while at + 1 < bytes.len() {
        let byte = bytes[at];
        at += 1;
        if byte == b'\\' {
            if at + 1 >= bytes.len() {
                break;
            }
            let escaped = bytes[at];
            at += 1;
            match escaped {
                b'n' => result.push(b'\n'),
                b'r' => result.push(b'\r'),
                b't' => result.push(b'\t'),
                b'b' => result.push(8),
                b'f' => result.push(12),
                b'\r' => {
                    if bytes.get(at) == Some(&b'\n') {
                        at += 1;
                    }
                }
                b'\n' => {}
                b'0'..=b'7' => {
                    let mut number = (escaped - b'0') as u16;
                    for _ in 0..2 {
                        if at + 1 < bytes.len() && (b'0'..=b'7').contains(&bytes[at]) {
                            number = number * 8 + (bytes[at] - b'0') as u16;
                            at += 1;
                        } else {
                            break;
                        }
                    }
                    result.push(number as u8);
                }
                _ => result.push(escaped),
            }
        } else if byte == b'\r' {
            if bytes.get(at) == Some(&b'\n') {
                at += 1;
            }
            result.push(b'\n');
        } else {
            result.push(byte);
        }
    }
    Some(result)
}

fn transform_point(m:[f64;6],x:f64,y:f64)->(f64,f64){(m[0]*x+m[2]*y+m[4],m[1]*x+m[3]*y+m[5])}
fn inverse_matrix(m:[f64;6])->Option<[f64;6]>{let det=m[0]*m[3]-m[1]*m[2];if det.abs()<1e-15||!det.is_finite(){return None;}let(a,b,c,d)=(m[3]/det,-m[1]/det,-m[2]/det,m[0]/det);Some([a,b,c,d,-a*m[4]-c*m[5],-b*m[4]-d*m[5]])}

/// The 68 colour names dvipdfmx knows (dvipsnam.def), as CMYK.
const DVIPS_NAMED_COLORS: &[(&str, [f64; 4])] = &[
    ("GreenYellow", [0.15, 0.0, 0.69, 0.0]),
    ("Yellow", [0.0, 0.0, 1.0, 0.0]),
    ("Goldenrod", [0.0, 0.1, 0.84, 0.0]),
    ("Dandelion", [0.0, 0.29, 0.84, 0.0]),
    ("Apricot", [0.0, 0.32, 0.52, 0.0]),
    ("Peach", [0.0, 0.5, 0.7, 0.0]),
    ("Melon", [0.0, 0.46, 0.5, 0.0]),
    ("YellowOrange", [0.0, 0.42, 1.0, 0.0]),
    ("Orange", [0.0, 0.61, 0.87, 0.0]),
    ("BurntOrange", [0.0, 0.51, 1.0, 0.0]),
    ("Bittersweet", [0.0, 0.75, 1.0, 0.24]),
    ("RedOrange", [0.0, 0.77, 0.87, 0.0]),
    ("Mahogany", [0.0, 0.85, 0.87, 0.35]),
    ("Maroon", [0.0, 0.87, 0.68, 0.32]),
    ("BrickRed", [0.0, 0.89, 0.94, 0.28]),
    ("Red", [0.0, 1.0, 1.0, 0.0]),
    ("OrangeRed", [0.0, 1.0, 0.5, 0.0]),
    ("RubineRed", [0.0, 1.0, 0.13, 0.0]),
    ("WildStrawberry", [0.0, 0.96, 0.39, 0.0]),
    ("Salmon", [0.0, 0.53, 0.38, 0.0]),
    ("CarnationPink", [0.0, 0.63, 0.0, 0.0]),
    ("Magenta", [0.0, 1.0, 0.0, 0.0]),
    ("VioletRed", [0.0, 0.81, 0.0, 0.0]),
    ("Rhodamine", [0.0, 0.82, 0.0, 0.0]),
    ("Mulberry", [0.34, 0.9, 0.0, 0.02]),
    ("RedViolet", [0.07, 0.9, 0.0, 0.34]),
    ("Fuchsia", [0.47, 0.91, 0.0, 0.08]),
    ("Lavender", [0.0, 0.48, 0.0, 0.0]),
    ("Thistle", [0.12, 0.59, 0.0, 0.0]),
    ("Orchid", [0.32, 0.64, 0.0, 0.0]),
    ("DarkOrchid", [0.4, 0.8, 0.2, 0.0]),
    ("Purple", [0.45, 0.86, 0.0, 0.0]),
    ("Plum", [0.5, 1.0, 0.0, 0.0]),
    ("Violet", [0.79, 0.88, 0.0, 0.0]),
    ("RoyalPurple", [0.75, 0.9, 0.0, 0.0]),
    ("BlueViolet", [0.86, 0.91, 0.0, 0.04]),
    ("Periwinkle", [0.57, 0.55, 0.0, 0.0]),
    ("CadetBlue", [0.62, 0.57, 0.23, 0.0]),
    ("CornflowerBlue", [0.65, 0.13, 0.0, 0.0]),
    ("MidnightBlue", [0.98, 0.13, 0.0, 0.43]),
    ("NavyBlue", [0.94, 0.54, 0.0, 0.0]),
    ("RoyalBlue", [1.0, 0.5, 0.0, 0.0]),
    ("Blue", [1.0, 1.0, 0.0, 0.0]),
    ("Cerulean", [0.94, 0.11, 0.0, 0.0]),
    ("Cyan", [1.0, 0.0, 0.0, 0.0]),
    ("ProcessBlue", [0.96, 0.0, 0.0, 0.0]),
    ("SkyBlue", [0.62, 0.0, 0.12, 0.0]),
    ("Turquoise", [0.85, 0.0, 0.2, 0.0]),
    ("TealBlue", [0.86, 0.0, 0.34, 0.02]),
    ("Aquamarine", [0.82, 0.0, 0.3, 0.0]),
    ("BlueGreen", [0.85, 0.0, 0.33, 0.0]),
    ("Emerald", [1.0, 0.0, 0.5, 0.0]),
    ("JungleGreen", [0.99, 0.0, 0.52, 0.0]),
    ("SeaGreen", [0.69, 0.0, 0.5, 0.0]),
    ("Green", [1.0, 0.0, 1.0, 0.0]),
    ("ForestGreen", [0.91, 0.0, 0.88, 0.12]),
    ("PineGreen", [0.92, 0.0, 0.59, 0.25]),
    ("LimeGreen", [0.5, 0.0, 1.0, 0.0]),
    ("YellowGreen", [0.44, 0.0, 0.74, 0.0]),
    ("SpringGreen", [0.26, 0.0, 0.76, 0.0]),
    ("OliveGreen", [0.64, 0.0, 0.95, 0.4]),
    ("RawSienna", [0.0, 0.72, 1.0, 0.45]),
    ("Sepia", [0.0, 0.83, 1.0, 0.7]),
    ("Brown", [0.0, 0.81, 1.0, 0.6]),
    ("Tan", [0.14, 0.42, 0.56, 0.0]),
    ("Gray", [0.0, 0.0, 0.0, 0.5]),
    ("Black", [0.0, 0.0, 0.0, 1.0]),
    ("White", [0.0, 0.0, 0.0, 0.0]),
];

/// The paper of a document that names none, as xdvipdfmx reads it from `dvipdfmx.cfg`: `p letter` or
/// `p 8.5in,11in`, `l` for landscape, `i FILE` for more settings.
pub fn default_paper() -> (f64, f64) {
    static PAPER: std::sync::OnceLock<(f64, f64)> = std::sync::OnceLock::new();
    *PAPER.get_or_init(|| {
        configured_paper(&|name| unsafe {
            use crate::xetex_common_texlive_provider::{texlive_file_path, texlive_user_file};
            use std::io::Read;
            let name = std::ffi::CString::new(name).ok()?;
            let path = texlive_user_file(&name, Some("other text files")).or_else(|| {
                let path = texlive_file_path(name.as_ptr(), std::ptr::null_mut());
                (!path.is_null()).then(|| std::ffi::CStr::from_ptr(path).to_owned())
            })?;
            // The document's folder may hold such a file too, of any size.
            let mut text = Vec::new();
            std::fs::File::open(path.to_str().ok()?).ok()?.take(1 << 20).read_to_end(&mut text).ok()?;
            Some(String::from_utf8_lossy(&text).into_owned())
        })
    })
}
fn configured_paper(read: &dyn Fn(&str) -> Option<String>) -> (f64, f64) {
    let (mut paper, mut landscape, mut files) = (paper_size("a4").unwrap(), false, 0);
    // The settings still to read, the next one last.
    let mut lines = vec!["i dvipdfmx.cfg".to_string()];
    while let Some(line) = lines.pop() {
        let line = line.trim();
        let (option, value) = line.split_once(|b: char| b.is_ascii_whitespace()).unwrap_or((line, ""));
        let value = value.trim();
        let value = match value.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next(),
            None => value.split_ascii_whitespace().next(),
        }
        .unwrap_or_default();
        match option {
            "p" => paper = paper_size(value).unwrap_or(paper),
            "l" => landscape = true,
            // A file may include itself.
            "i" if files < 16 => {
                files += 1;
                lines.extend(read(value).unwrap_or_default().lines().rev().map(str::to_owned));
            }
            _ => {}
        }
    }
    if landscape { (paper.1, paper.0) } else { paper }
}
fn paper_size(name: &str) -> Option<(f64, f64)> {
    let name = name.to_ascii_lowercase();
    // ISO sizes: each is half of the one before, in whole millimetres.
    let first = match name.as_bytes().first()? {
        b'a' => (841, 1189),
        b'b' => (1000, 1414),
        b'c' => (917, 1297),
        _ => (0, 0),
    };
    if let Some(step) = name.get(1..).and_then(|step| step.parse::<u32>().ok()).filter(|step| first.0 > 0 && *step <= 10) {
        let (width, height) = (0..step).fold(first, |(width, height), _| (height / 2, width));
        return Some((width as f64 * 72. / 25.4, height as f64 * 72. / 25.4));
    }
    let known = match name.as_str() {
        "letter" | "note" => (612., 792.),
        "legal" => (612., 1008.),
        "executive" => (522., 756.),
        "halfletter" | "statement" => (396., 612.),
        "halfexecutive" => (378., 522.),
        "tabloid" | "11x17" => (792., 1224.),
        "ledger" => (1224., 792.),
        "folio" | "flsa" | "flse" => (612., 936.),
        "quarto" => (610., 780.),
        "10x14" => (720., 1008.),
        "dl" => (311.81, 623.62),
        "comm10" => (297., 684.),
        "monarch" => (279., 540.),
        _ => {
            let (width, height) = name.split_once(',')?;
            let length = |text: &str| read_dimension(text.trim()).map(|(length, _)| length).filter(|length| *length > 0.);
            (length(width)?, length(height)?)
        }
    };
    Some(known)
}
/// Operators of a colour of a `color` special. `spot` names a colour space, which must be one of this
/// page or form: an unknown space would hide what is painted with it, so the current colour stays then.
pub unsafe fn color_ops(c: *mut conv_ctx, start: *const ::core::ffi::c_char, end: *const ::core::ffi::c_char) -> *mut ::core::ffi::c_char {
    let raw = text(start, end.offset_from(start) as usize).replace('\0', " ");
    let mut words = raw.split_ascii_whitespace();
    if words.next() != Some("spot") {
        return color_spec_ops(start, end);
    }
    let name = words.next().map_or("", |name| &name[..token_end(name)]);
    let tint = words.next().and_then(|tint| tint.parse::<f64>().ok()).filter(|tint| tint.is_finite());
    let resources = &(*cur(c)).res;
    let space = CAT_COLORSPACE as usize;
    let objects = resources.cat_ref[space];
    let known = entries(&resources.cat[space]).any(|(key, _)| key == name)
        || !objects.is_null() && named_entries(c, &references(objects)).contains_key(name);
    let ops = match tint {
        Some(tint) if known => format!("/{name} cs {tint} scn /{name} CS {tint} SCN\0"),
        _ => {
            diagnostic(c, "spot-color", &format!("the spot colour {name} is not defined on this page"));
            return strdup(match (*c).old_depth {
                0 => b"0 g 0 G\0".as_ptr().cast(),
                depth => (*c).old_colors[depth as usize - 1].cast_const(),
            });
        }
    };
    strdup(ops.as_ptr().cast())
}
/// Operators of `pdf:bcolor` and `pdf:scolor`: one colour, or one to fill and one for lines.
pub unsafe fn fill_and_line_ops(start: *const ::core::ffi::c_char, end: *const ::core::ffi::c_char) -> *mut ::core::ffi::c_char {
    let raw = text(start, end.offset_from(start) as usize).replace('\0', " ");
    let ops = |color: &str| {
        let color = std::ffi::CString::new(color.trim_matches(|b: char| b == '[' || b == ']' || b.is_ascii_whitespace())).unwrap();
        let ops = color_spec_ops(color.as_ptr(), color.as_ptr().add(color.as_bytes().len()));
        let found = (!ops.is_null()).then(|| std::ffi::CStr::from_ptr(ops).to_string_lossy().into_owned());
        free(ops.cast());
        found
    };
    let raw = raw.trim();
    let word = raw.find(|b: char| !b.is_ascii_alphabetic()).unwrap_or(raw.len());
    let (first, second) = raw.split_at(match &raw[..word] {
        "" if raw.starts_with('[') => raw.find(']').map_or(raw.len(), |i| i + 1),
        "" => raw.find(|b: char| b == '[' || b.is_ascii_alphabetic()).unwrap_or(raw.len()),
        // Not dvipdfmx's, but a colour of the `color` special.
        "rgb" | "cmyk" | "gray" | "hsb" => raw.len(),
        name => name.len(),
    });
    let Some(first) = ops(first) else { return std::ptr::null_mut() };
    // Each is the operands and the operator to fill, then the same for lines.
    let half = |ops: &str| ops.find(|b: char| b.is_ascii_alphabetic() && b != 'e').map_or(ops.len(), |i| i + ops[i..].find(' ').unwrap_or(0));
    let line = ops(second).unwrap_or_else(|| first.clone());
    let both = format!("{}{}\0", &first[..half(&first)], &line[half(&line)..]);
    strdup(both.as_ptr().cast())
}
pub fn named_color(name: &[u8]) -> Option<[f64; 4]> {
    DVIPS_NAMED_COLORS
        .iter()
        .find(|(n, _)| n.as_bytes() == name)
        .map(|(_, k)| *k)
}

/// Locate `%PDF-` within the first 1024 bytes and return the `(offset, len)` slice
/// to pass to `pr_open` so `startxref` and xref offsets resolve whether they were
/// counted from `%PDF-` (PDF spec) or from byte 0 of the file.
pub fn pdf_header_slice(bytes: &[u8]) -> Option<(usize, usize)> {
    let limit = bytes.len().min(1024);
    let off = bytes[..limit].windows(5).position(|w| w == b"%PDF-")?;
    if off == 0 {
        return Some((0, bytes.len()));
    }
    let from = bytes.len().saturating_sub(4096);
    if let Some(pos) = bytes[from..].windows(9).rposition(|w| w == b"startxref") {
        let rest = &bytes[from + pos + 9..];
        let trimmed = rest
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .unwrap_or(rest.len());
        let digits_end = rest[trimmed..]
            .iter()
            .position(|b| !b.is_ascii_digit())
            .unwrap_or(rest.len() - trimmed);
        if let Some(xref_off) = std::str::from_utf8(&rest[trimmed..trimmed + digits_end])
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
        {
            let looks_like_xref = |at: usize| -> bool {
                let Some(s) = bytes.get(at..) else { return false };
                let ws = s.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(s.len());
                let s = &s[ws..];
                if s.starts_with(b"xref") {
                    return true;
                }
                let d1 = s.iter().position(|b| !b.is_ascii_digit()).unwrap_or(0);
                if d1 == 0 { return false; }
                let s2 = &s[d1..];
                let ws1 = s2.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(0);
                if ws1 == 0 { return false; }
                let s3 = &s2[ws1..];
                let d2 = s3.iter().position(|b| !b.is_ascii_digit()).unwrap_or(0);
                if d2 == 0 { return false; }
                let s4 = &s3[d2..];
                let ws2 = s4.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(0);
                ws2 > 0 && s4[ws2..].starts_with(b"obj")
            };
            if looks_like_xref(off.saturating_add(xref_off)) {
                return Some((off, bytes.len() - off));
            }
            if looks_like_xref(xref_off) {
                return Some((0, bytes.len()));
            }
        }
    }
    Some((off, bytes.len() - off))
}

/// From the page as the interpreter knows it to the page content, where the matrix of
/// the box around is in effect already.
unsafe fn into_box(c: *mut conv_ctx) -> mat {
    let around = (*(*c).document).ps.matrix.and_then(inverse_matrix);
    let [a, b, cc, d, e, f] = around.unwrap_or([1., 0., 0., 1., 0., 0.]);
    mat { a, b, c: cc, d, e, f }
}

/// The same for what the interpreter draws.
/// Figures are drawn where TeX puts them and move with the text around.
pub unsafe fn drawing_matrix(c: *mut conv_ctx, figure: bool) -> mat {
    match figure {
        true if (*c).ps_has_mat => (*c).ps_mat,
        true => mat_translate(0., 0.),
        false => into_box(c),
    }
}

/// A box that TeX turns, scales or clips begins.
pub unsafe fn begin_box(c: *mut conv_ctx) {
    emit_q(c);
    let doc = &mut *(*c).document;
    doc.boxes.push(doc.ps);
    doc.ps.saved = (*(*c).postscript).begin_box();
    doc.ps.clips = (*(*c).postscript).clips();
}

/// Turn or scale the box, also for the interpreter: a node in it is where its text is.
pub unsafe fn transform_box(c: *mut conv_ctx, m: mat) {
    let doc = &mut *(*c).document;
    if doc.ps.saved.is_some() && inverse_matrix([m.a, m.b, m.c, m.d, m.e, m.f]).is_some() {
        if (*c).ps_has_mat {
            emit_cm(c, (*c).ps_mat);
        }
        (*(*c).postscript).transform([m.a, m.b, m.c, m.d, m.e, m.f]);
        doc.ps.matrix = Some((*(*c).postscript).text_matrix());
        inherit_postscript_matrix(c);
    }
    emit_cm(c, m);
}

pub unsafe fn end_box(c: *mut conv_ctx) {
    emit_Q(c);
    let doc = &mut *(*c).document;
    if let Some(around) = doc.boxes.pop() {
        if let Some(saved) = doc.ps.saved {
            (*(*c).postscript).end_box(saved);
        }
        doc.ps = around;
        inherit_postscript_matrix(c);
    }
}

/// TeX's text in a box is cut by the clip that a special leaves, until the box ends.
pub unsafe fn clip_box(c: *mut conv_ctx) {
    let doc = &mut *(*c).document;
    if doc.boxes.is_empty() {
        return;
    }
    let m = drawing_matrix(c, false);
    let clips = (*(*c).postscript).clips_behind(doc.ps.clips, [m.a, m.b, m.c, m.d, m.e, m.f]);
    doc.ps.clips = (*(*c).postscript).clips();
    if !clips.is_empty() {
        emit_raw(c, clips.as_ptr().cast(), clips.len());
    }
}

/// TeX text, rules, and images behind a special inherit the matrix that it leaves,
/// without an open `q ... Q` across other specials.
pub unsafe fn inherit_postscript_matrix(c: *mut conv_ctx) {
    let [a, b, cc, d, e, f] = (*(*c).postscript).text_matrix();
    let m = mat_mul(mat { a, b, c: cc, d, e, f }, into_box(c));
    let old = if (*c).ps_has_mat { (*c).ps_mat } else { mat_translate(0., 0.) };
    let differs = |o: mat| {
        [m.a - o.a, m.b - o.b, m.c - o.c, m.d - o.d, m.e - o.e, m.f - o.f].iter().any(|v| v.abs() > 1e-6)
    };
    // An open text object goes on where the last glyph ended.
    if differs(old) {
        text_end(c);
        (*c).ps_mat = m;
        (*c).ps_has_mat = differs(mat_translate(0., 0.));
    }
}

/// The same for the colour. PSTricks sets one in `PST:` for its own drawings only.
pub unsafe fn inherit_postscript_color(c: *mut conv_ctx) {
    let line = (*(*c).postscript).text_color();
    let mut color = [0; 128];
    if line != "0 g 0 G" && line.len() < color.len() {
        for (to, from) in color.iter_mut().zip(line.bytes()) {
            *to = from as ::core::ffi::c_char;
        }
    }
    if color != (*c).ps_color {
        text_end(c);
        (*c).ps_color = color;
        (*c).ps_has_color = color[0] != 0;
    }
}

/// Handle `tpic` specials (`pn`, `pa`, `fp`, `ip`, `da`, `dt`, `sp`, `ar`, `ia`, `sh`, `wh`, `bk`, `tx`).
pub unsafe fn tpic_special(c: *mut conv_ctx, text: &str, cx: f64, cy: f64) -> bool {
    let mut words = text.split_whitespace();
    let Some(cmd) = words.next() else { return false };
    let nums: Vec<f64> = words.filter_map(|w| w.parse::<f64>().ok()).collect();
    let unit = 72.0 / 1000.0;
    let doc = &mut *(*c).document;
    match cmd {
        "pn" => {
            if let Some(&size) = nums.first() {
                doc.tpic.pen = size.max(0.0);
            }
            true
        }
        "pa" => {
            if nums.len() >= 2 {
                doc.tpic.path.push((cx + nums[0] * unit, cy - nums[1] * unit));
            }
            true
        }
        "sh" => {
            doc.tpic.shade = nums.first().copied().unwrap_or(0.5).clamp(0.0, 1.0);
            true
        }
        "wh" => {
            doc.tpic.shade = 0.0;
            true
        }
        "bk" => {
            doc.tpic.shade = 1.0;
            true
        }
        "tx" => true,
        "fp" | "ip" | "da" | "dt" | "sp" => {
            let pts = std::mem::take(&mut doc.tpic.path);
            let shade = doc.tpic.shade;
            let pen = doc.tpic.pen;
            doc.tpic.shade = -1.0;
            if !(*c).render || pts.is_empty() {
                return true;
            }
            let mut out = String::from("q\n");
            let lw = (pen * unit).max(0.1);
            out.push_str(&format!("{lw:.4} w 1 J 1 j\n"));
            let dash_len = nums.first().copied().unwrap_or(0.0);
            if cmd == "da" || (cmd == "sp" && dash_len > 0.0) {
                let d = dash_len.abs() * 72.0;
                if d > 1e-4 {
                    out.push_str(&format!("[{d:.4} {d:.4}] 0 d\n"));
                }
            } else if cmd == "dt" || (cmd == "sp" && dash_len < 0.0) {
                let d = dash_len.abs() * 72.0;
                if d > 1e-4 {
                    out.push_str(&format!("[0 {d:.4}] 0 d\n"));
                }
            }
            if shade >= 0.0 {
                out.push_str(&format!("{:.4} g\n", 1.0 - shade));
            }
            if cmd == "sp" && pts.len() >= 3 {
                let mid = |a: (f64, f64), b: (f64, f64)| ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
                out.push_str(&format!("{:.4} {:.4} m\n", pts[0].0, pts[0].1));
                let m0 = mid(pts[0], pts[1]);
                out.push_str(&format!("{:.4} {:.4} l\n", m0.0, m0.1));
                for i in 1..pts.len() - 1 {
                    let p0 = mid(pts[i - 1], pts[i]);
                    let p1 = pts[i];
                    let p2 = mid(pts[i], pts[i + 1]);
                    let c1 = (p0.0 + (p1.0 - p0.0) * (2.0 / 3.0), p0.1 + (p1.1 - p0.1) * (2.0 / 3.0));
                    let c2 = (p2.0 + (p1.0 - p2.0) * (2.0 / 3.0), p2.1 + (p1.1 - p2.1) * (2.0 / 3.0));
                    out.push_str(&format!(
                        "{:.4} {:.4} {:.4} {:.4} {:.4} {:.4} c\n",
                        c1.0, c1.1, c2.0, c2.1, p2.0, p2.1
                    ));
                }
                let last = pts[pts.len() - 1];
                out.push_str(&format!("{:.4} {:.4} l\n", last.0, last.1));
            } else {
                out.push_str(&format!("{:.4} {:.4} m\n", pts[0].0, pts[0].1));
                if pts.len() == 1 {
                    out.push_str(&format!("{:.4} {:.4} l\n", pts[0].0, pts[0].1));
                } else {
                    for &(px, py) in &pts[1..] {
                        out.push_str(&format!("{px:.4} {py:.4} l\n"));
                    }
                }
            }
            let op = match (cmd == "ip", shade >= 0.0) {
                (true, true) => "f",
                (true, false) => "n",
                (false, true) => "B",
                (false, false) => "S",
            };
            out.push_str(op);
            out.push_str("\nQ");
            set_origin(c, 0., 0.);
            emit_raw(c, out.as_ptr().cast(), out.len());
            true
        }
        "ar" | "ia" => {
            let shade = doc.tpic.shade;
            let pen = doc.tpic.pen;
            doc.tpic.shade = -1.0;
            if !(*c).render || nums.len() < 6 {
                return true;
            }
            let (xc, yc) = (cx + nums[0] * unit, cy - nums[1] * unit);
            let (rx, ry) = (nums[2].abs() * unit, nums[3].abs() * unit);
            if rx < 1e-6 && ry < 1e-6 {
                return true;
            }
            let sa = nums[4];
            let two_pi = std::f64::consts::TAU;
            let mut sweep = nums[5] - sa;
            if sweep < 0. {
                sweep = sweep.rem_euclid(two_pi);
            }
            if sweep < 1e-6 || sweep > two_pi {
                sweep = two_pi;
            }
            let segs = ((sweep / std::f64::consts::FRAC_PI_2).ceil() as usize).max(1);
            let dt = sweep / segs as f64;
            let alpha = (4.0 / 3.0) * (dt * 0.25).tan();
            let mut out = String::from("q\n");
            let lw = (pen * unit).max(0.1);
            out.push_str(&format!("{lw:.4} w 1 J 1 j\n"));
            if shade >= 0.0 {
                out.push_str(&format!("{:.4} g\n", 1.0 - shade));
            }
            let start = (xc + rx * sa.cos(), yc - ry * sa.sin());
            out.push_str(&format!("{:.4} {:.4} m\n", start.0, start.1));
            for i in 0..segs {
                let t0 = sa + i as f64 * dt;
                let t1 = sa + (i + 1) as f64 * dt;
                let p0 = (xc + rx * t0.cos(), yc - ry * t0.sin());
                let p1 = (xc + rx * t1.cos(), yc - ry * t1.sin());
                let c1 = (p0.0 - alpha * rx * t0.sin(), p0.1 - alpha * ry * t0.cos());
                let c2 = (p1.0 + alpha * rx * t1.sin(), p1.1 + alpha * ry * t1.cos());
                out.push_str(&format!(
                    "{:.4} {:.4} {:.4} {:.4} {:.4} {:.4} c\n",
                    c1.0, c1.1, c2.0, c2.1, p1.0, p1.1
                ));
            }
            if (sweep - two_pi).abs() < 1e-3 {
                out.push_str("h\n");
            }
            let op = match (cmd == "ia", shade >= 0.0) {
                (true, true) => "f",
                (true, false) => "n",
                (false, true) => "B",
                (false, false) => "S",
            };
            out.push_str(op);
            out.push_str("\nQ");
            set_origin(c, 0., 0.);
            emit_raw(c, out.as_ptr().cast(), out.len());
            true
        }
        _ => false,
    }
}

/// Report unsupported non-`pdf:`/`x:` specials once, excluding specials drivers ignore on purpose.
pub unsafe fn warn_unknown_special(c: *mut conv_ctx, text: &str) {
    if !(*c).render || text.is_empty() {
        return;
    }
    if text.starts_with("papersize=")
        || text.starts_with("src:")
        || text.starts_with("header=")
        || text.starts_with("dvipdfmx:")
    {
        return;
    }
    let token_end = text
        .find(|ch: char| ch.is_ascii_whitespace())
        .unwrap_or(text.len())
        .min(40);
    let key = &text[..token_end];
    if let Ok(ckey) = std::ffi::CString::new(key.replace('\0', "")) {
        warn_once(
            c,
            ckey.as_ptr(),
            b"unsupported special ignored: %s\0".as_ptr().cast(),
            ckey.as_ptr(),
        );
    }
}

fn pdf_array_elements(value:&str)->Vec<String>{
    let bytes=value.as_bytes();if bytes.first()!=Some(&b'['){return Vec::new();}
    unsafe{let start=bytes.as_ptr().cast::<::core::ffi::c_char>();let end=start.add(bytes.len());let mut p=start.add(1);let mut result=Vec::new();while p<end{p=pdf_space(p,end);if p>=end||*p==b']' as _{break;}let next=skip_value(p,end);if next<=p{break;}result.push(text(p,next.offset_from(p) as usize));p=next;}result}
}
