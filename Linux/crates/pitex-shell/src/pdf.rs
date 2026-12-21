//! PDF rendering and text extraction through poppler-glib — the Linux
//! equivalent of the macOS app's PDFKit `PDFDocument` usage (preview panes
//! plus the `document.string` extraction folded into agent prompts).

use gtk4::prelude::*;
use std::ffi::{c_char, c_double, c_int, c_void};
use std::sync::{Arc, mpsc::{self, Sender}};

// ─── poppler-glib / cairo FFI ───────────────────────────────────────────────

type PopplerDocument = c_void;
type PopplerPage = c_void;
type Cairo = c_void;
type CairoSurface = c_void;
type GError = c_void;
type GBytes = c_void;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelectionRect { pub x1: f64, pub y1: f64, pub x2: f64, pub y2: f64 }

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SelectionRegion { pub x: c_int, pub y: c_int, pub width: c_int, pub height: c_int }

#[derive(Debug, Default)]
pub struct SelectedText { pub text: String, pub regions: Vec<SelectionRegion> }

#[repr(C)]
struct PopplerRectangle { x1: f64, y1: f64, x2: f64, y2: f64 }
#[repr(C)]
struct PopplerLinkMapping { area: PopplerRectangle, action: *mut PopplerActionHead }
/// The members every `PopplerAction` variant shares, plus the first payload
/// pointer: `dest` for `GOTO_DEST`, `uri` for `URI`.
#[repr(C)]
struct PopplerActionHead { kind: c_int, title: *mut c_char, payload: *mut c_void }
#[repr(C)]
struct PopplerDest {
    kind: c_int,
    page_num: c_int,
    left: f64,
    bottom: f64,
    right: f64,
    top: f64,
    zoom: f64,
    named_dest: *mut c_char,
    change_flags: std::ffi::c_uint,
}
#[repr(C)]
struct GList { data: *mut c_void, next: *mut GList, prev: *mut GList }

const POPPLER_ACTION_GOTO_DEST: c_int = 2;
const POPPLER_ACTION_URI: c_int = 5;
const POPPLER_DEST_XYZ: c_int = 1;
const POPPLER_DEST_FITH: c_int = 3;
const POPPLER_DEST_FITR: c_int = 5;
const POPPLER_DEST_FITBH: c_int = 7;
const POPPLER_DEST_NAMED: c_int = 9;
/// `PopplerDest.change_top` is the second bit of the bitfield.
const POPPLER_DEST_CHANGE_TOP: std::ffi::c_uint = 1 << 1;

/// Where a PDF link goes. Pages are 0-based; `top` is in PDF points from the
/// page's top edge, `None` when the destination keeps the current offset.
#[derive(Clone, Debug, PartialEq)]
pub enum PdfLinkTarget {
    Page { page: usize, top: Option<f64> },
    Uri(String),
}

/// What the preview fits to the pane while the user has not zoomed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdfFit {
    /// The widest page's width, like PDFView `autoScales`.
    Width,
    /// The whole page: its width and the tallest page's height.
    Page,
}

/// A place in the document: page plus offset from its top edge in PDF points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PdfPosition { pub page: usize, pub top: f64 }

/// Schemes a PDF link may open in the system handler; anything else
/// (`file:`, `javascript:`, custom handlers) could start local programs.
pub fn pdf_uri_allowed(uri: &str) -> bool {
    let scheme = uri.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
    uri.contains(':') && matches!(scheme.as_str(), "http" | "https" | "mailto")
}

/// One entry of the PDF's outline (bookmarks), flattened in reading order.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfOutlineItem { pub title: String, pub depth: usize, pub target: Option<PdfLinkTarget> }

/// One search hit: its page and its box in top-left PDF points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PdfMatch { pub page: usize, pub rect: SelectionRect }

/// A search stops collecting here; a longer list is not worth stepping through.
pub const PDF_FIND_LIMIT: usize = 5_000;

/// A link's clickable area in top-left PDF points.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfLink { pub rect: SelectionRect, pub target: PdfLinkTarget }

impl PdfLink {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.rect.x1 && x <= self.rect.x2 && y >= self.rect.y1 && y <= self.rect.y2
    }
}

#[link(name = "poppler-glib")]
extern "C" {
    // `poppler_document_new_from_bytes(GBytes*, const char*, GError**)` — the
    // supported replacement for the deprecated `poppler_document_new_from_data`
    // (which takes a `password` parameter before `error`; a three-argument
    // declaration of it would misalign every call).
    fn poppler_document_new_from_bytes(
        bytes: *mut GBytes,
        password: *const c_char,
        error: *mut *mut GError,
    ) -> *mut PopplerDocument;
    fn poppler_document_get_n_pages(document: *mut PopplerDocument) -> c_int;
    fn poppler_document_get_page(document: *mut PopplerDocument, index: c_int) -> *mut PopplerPage;
    fn poppler_page_get_size(page: *mut PopplerPage, width: *mut c_double, height: *mut c_double);
    fn poppler_page_render(page: *mut PopplerPage, cairo: *mut Cairo);
    fn poppler_page_get_text(page: *mut PopplerPage) -> *mut c_char;
    fn poppler_page_get_selected_text(page: *mut PopplerPage, style: c_int, selection: *mut SelectionRect) -> *mut c_char;
    fn poppler_page_get_selected_region(page: *mut PopplerPage, scale: f64, style: c_int, selection: *mut SelectionRect) -> *mut c_void;
    fn poppler_page_find_text_with_options(page: *mut PopplerPage, text: *const c_char, options: c_int) -> *mut GList;
    fn poppler_rectangle_free(rectangle: *mut PopplerRectangle);
    fn poppler_index_iter_new(document: *mut PopplerDocument) -> *mut c_void;
    fn poppler_index_iter_get_child(parent: *mut c_void) -> *mut c_void;
    fn poppler_index_iter_get_action(iter: *mut c_void) -> *mut PopplerActionHead;
    fn poppler_index_iter_next(iter: *mut c_void) -> c_int;
    fn poppler_index_iter_free(iter: *mut c_void);
    fn poppler_action_free(action: *mut PopplerActionHead);
    fn poppler_page_get_link_mapping(page: *mut PopplerPage) -> *mut GList;
    fn poppler_page_free_link_mapping(list: *mut GList);
    fn poppler_document_find_dest(document: *mut PopplerDocument, name: *const c_char) -> *mut PopplerDest;
    fn poppler_dest_free(dest: *mut PopplerDest);
}
#[link(name = "gobject-2.0")]
extern "C" {
    fn g_object_unref(object: *mut c_void);
}
#[link(name = "glib-2.0")]
extern "C" {
    fn g_free(mem: *mut c_void);
    fn g_bytes_new(data: *const c_void, size: usize) -> *mut GBytes;
    fn g_bytes_unref(bytes: *mut GBytes);
    fn g_list_free(list: *mut GList);
}
#[link(name = "cairo")]
extern "C" {
    fn cairo_format_stride_for_width(format: c_int, width: c_int) -> c_int;
    fn cairo_image_surface_create_for_data(
        data: *mut u8,
        format: c_int,
        width: c_int,
        height: c_int,
        stride: c_int,
    ) -> *mut CairoSurface;
    fn cairo_surface_status(surface: *mut CairoSurface) -> c_int;
    #[cfg(test)]
    fn cairo_image_surface_create(format: c_int, width: c_int, height: c_int) -> *mut CairoSurface;
    fn cairo_create(surface: *mut CairoSurface) -> *mut Cairo;
    fn cairo_destroy(cr: *mut Cairo);
    fn cairo_surface_destroy(surface: *mut CairoSurface);
    fn cairo_scale(cr: *mut Cairo, sx: c_double, sy: c_double);
    fn cairo_set_source_rgb(cr: *mut Cairo, r: c_double, g: c_double, b: c_double);
    fn cairo_paint(cr: *mut Cairo);
    #[cfg(test)]
    fn cairo_image_surface_get_data(surface: *mut CairoSurface) -> *mut u8;
    #[cfg(test)]
    fn cairo_image_surface_get_stride(surface: *mut CairoSurface) -> c_int;
    fn cairo_surface_flush(surface: *mut CairoSurface);
    fn cairo_region_num_rectangles(region: *mut c_void) -> c_int;
    fn cairo_region_get_rectangle(region: *mut c_void, index: c_int, rectangle: *mut SelectionRegion);
    fn cairo_region_destroy(region: *mut c_void);
}

const CAIRO_FORMAT_ARGB32: c_int = 0;

/// One loaded PDF — page count and per-page rendering.
pub struct PdfDocument {
    raw: *mut PopplerDocument,
    page_count: usize,
    /// The `GBytes` the document was created from — poppler keeps the data
    /// alive through its own reference, but we hold ours as well so the
    /// buffer provably outlives the document (matching the old pinned
    /// `_backing` contract), released in `drop`.
    bytes: *mut GBytes,
}
// `raw`/`bytes` are raw pointers, so the type is `!Send`/`!Sync` by default —
// correct, since poppler document objects are not thread-safe and this is only
// touched only on the thread that creates it. The renderer owns a worker-local copy.

impl PdfDocument {
    /// Load from bytes in memory (the build stores PDF data directly).
    pub fn from_data(data: &[u8]) -> Option<Self> {
        if data.is_empty() {
            return None;
        }
        // `g_bytes_new` copies the input into refcounted storage.
        let bytes = unsafe { g_bytes_new(data.as_ptr() as *const c_void, data.len()) };
        if bytes.is_null() {
            return None;
        }
        let raw = unsafe {
            poppler_document_new_from_bytes(bytes, std::ptr::null(), std::ptr::null_mut())
        };
        if raw.is_null() {
            unsafe { g_bytes_unref(bytes) };
            return None;
        }
        let pages = unsafe { poppler_document_get_n_pages(raw) };
        if pages <= 0 {
            unsafe {
                g_object_unref(raw as *mut c_void);
                g_bytes_unref(bytes);
            }
            return None;
        }
        Some(Self {
            raw,
            page_count: pages as usize,
            bytes,
        })
    }
    pub fn page_count(&self) -> usize {
        self.page_count
    }

    /// Page size in PDF points (origin bottom-left).
    pub fn page_size(&self, index: usize) -> Option<(f64, f64)> {
        if index >= self.page_count {
            return None;
        }
        let page = unsafe { poppler_document_get_page(self.raw, index as c_int) };
        if page.is_null() {
            return None;
        }
        let (mut w, mut h) = (0.0, 0.0);
        unsafe {
            poppler_page_get_size(page, &mut w, &mut h);
            g_object_unref(page as *mut c_void);
        }
        Some((w, h))
    }

    /// Render `index` at `scale` (1.0 = 72dpi) to premultiplied BGRA bytes —
    /// the caller wraps them in a `gdk::MemoryTexture`.
    /// Returns (pixels, width, height, stride).
    pub fn render_page(&self, index: usize, scale: f64) -> Option<(Vec<u8>, i32, i32, i32)> {
        if index >= self.page_count {
            return None;
        }
        let page = unsafe { poppler_document_get_page(self.raw, index as c_int) };
        if page.is_null() {
            return None;
        }
        let (mut w_pt, mut h_pt) = (0.0, 0.0);
        unsafe { poppler_page_get_size(page, &mut w_pt, &mut h_pt) };
        if !scale.is_finite() || scale <= 0.0 || !w_pt.is_finite() || !h_pt.is_finite() || w_pt <= 0.0 || h_pt <= 0.0 {
            unsafe { g_object_unref(page as *mut c_void) };
            return None;
        }
        // Clamp raster scale so large poster pages (e.g. A0 at high zoom)
        // still render at the maximum supported texture dimension instead of
        // turning blank.
        const MAX_RENDER_DIM: f64 = 8192.0;
        let max_pt = w_pt.max(h_pt);
        let render_scale = if max_pt * scale > MAX_RENDER_DIM {
            MAX_RENDER_DIM / max_pt
        } else {
            scale
        };
        let width = ((w_pt * render_scale).ceil().max(1.0) as i32).min(MAX_RENDER_DIM as i32);
        let height = ((h_pt * render_scale).ceil().max(1.0) as i32).min(MAX_RENDER_DIM as i32);
        let stride = unsafe { cairo_format_stride_for_width(CAIRO_FORMAT_ARGB32, width) };
        let total = stride.checked_mul(height).and_then(|n| usize::try_from(n).ok());
        let Some(total) = total.filter(|&n| stride > 0 && n > 0) else {
            unsafe { g_object_unref(page as *mut c_void) };
            return None;
        };
        let mut pixels = vec![0u8; total];
        assert_eq!(pixels.as_ptr() as usize % 4, 0, "cairo ARGB32 requires 4-byte alignment");
        let surface = unsafe {
            cairo_image_surface_create_for_data(
                pixels.as_mut_ptr(),
                CAIRO_FORMAT_ARGB32,
                width,
                height,
                stride,
            )
        };
        if surface.is_null() || unsafe { cairo_surface_status(surface) } != 0 {
            if !surface.is_null() {
                unsafe { cairo_surface_destroy(surface) };
            }
            unsafe { g_object_unref(page as *mut c_void) };
            return None;
        }
        let cr = unsafe { cairo_create(surface) };
        unsafe {
            cairo_set_source_rgb(cr, 1.0, 1.0, 1.0);
            cairo_paint(cr);
            cairo_scale(cr, render_scale, render_scale);
            poppler_page_render(page, cr);
            cairo_destroy(cr);
            cairo_surface_flush(surface);
            cairo_surface_destroy(surface);
            g_object_unref(page as *mut c_void);
        }
        Some((pixels, width, height, stride))
    }

    /// Poppler's glyph selection follows reading order, including reverse drags.
    /// Coordinates and returned regions use top-left PDF points.
    pub fn select_text(&self, index: usize, mut selection: SelectionRect) -> SelectedText {
        let mut result = SelectedText::default();
        if index >= self.page_count { return result; }
        let page = unsafe { poppler_document_get_page(self.raw, index as c_int) };
        if page.is_null() { return result; }
        unsafe {
            let text = poppler_page_get_selected_text(page, 0, &mut selection); // POPPLER_SELECTION_GLYPH
            if !text.is_null() {
                result.text = std::ffi::CStr::from_ptr(text).to_string_lossy().into_owned();
                g_free(text.cast());
            }
            let region = poppler_page_get_selected_region(page, 1.0, 0, &mut selection);
            if !region.is_null() {
                for index in 0..cairo_region_num_rectangles(region) {
                    let mut rectangle = SelectionRegion::default();
                    cairo_region_get_rectangle(region, index, &mut rectangle);
                    result.regions.push(rectangle);
                }
                cairo_region_destroy(region);
            }
            g_object_unref(page);
        }
        result
    }

    /// The page's internal (go-to) and web links. Other actions (launch,
    /// remote documents, named actions) are dropped.
    pub fn links(&self, index: usize) -> Vec<PdfLink> {
        let mut links = Vec::new();
        let Some((_, height)) = self.page_size(index) else { return links };
        let page = unsafe { poppler_document_get_page(self.raw, index as c_int) };
        if page.is_null() { return links; }
        unsafe {
            let list = poppler_page_get_link_mapping(page);
            let mut node = list;
            while !node.is_null() {
                let mapping = (*node).data as *const PopplerLinkMapping;
                node = (*node).next;
                if mapping.is_null() || (*mapping).action.is_null() { continue; }
                let action = &*(*mapping).action;
                let target = match action.kind {
                    POPPLER_ACTION_GOTO_DEST => self.dest_target(action.payload as *mut PopplerDest),
                    POPPLER_ACTION_URI if !action.payload.is_null() => Some(PdfLinkTarget::Uri(
                        std::ffi::CStr::from_ptr(action.payload as *const c_char).to_string_lossy().into_owned(),
                    )),
                    _ => None,
                };
                let Some(target) = target else { continue };
                let area = &(*mapping).area;
                // Poppler's link areas are bottom-left origin.
                links.push(PdfLink {
                    rect: SelectionRect { x1: area.x1, y1: height - area.y2, x2: area.x2, y2: height - area.y1 },
                    target,
                });
            }
            poppler_page_free_link_mapping(list);
            g_object_unref(page);
        }
        links
    }

    /// Case-insensitive matches of `query` on every page, in reading order.
    pub fn find(&self, query: &str) -> Vec<PdfMatch> {
        let mut matches = Vec::new();
        let Ok(text) = std::ffi::CString::new(query) else { return matches };
        if query.trim().is_empty() { return matches; }
        for index in 0..self.page_count {
            let Some((_, height)) = self.page_size(index) else { continue };
            let page = unsafe { poppler_document_get_page(self.raw, index as c_int) };
            if page.is_null() { continue; }
            unsafe {
                // POPPLER_FIND_DEFAULT: case-insensitive, forward.
                let list = poppler_page_find_text_with_options(page, text.as_ptr(), 0);
                let mut node = list;
                while !node.is_null() {
                    let rect = (*node).data as *mut PopplerRectangle;
                    node = (*node).next;
                    if rect.is_null() { continue; }
                    // Bottom-left origin, like link areas.
                    if matches.len() < PDF_FIND_LIMIT {
                        matches.push(PdfMatch {
                            page: index,
                            rect: SelectionRect { x1: (*rect).x1, y1: height - (*rect).y2, x2: (*rect).x2, y2: height - (*rect).y1 },
                        });
                    }
                    poppler_rectangle_free(rect);
                }
                g_list_free(list);
                g_object_unref(page);
            }
            if matches.len() >= PDF_FIND_LIMIT { break; }
        }
        matches
    }

    /// The outline (bookmarks) tree, flattened depth-first.
    pub fn outline(&self) -> Vec<PdfOutlineItem> {
        let mut items = Vec::new();
        unsafe {
            let iter = poppler_index_iter_new(self.raw);
            if !iter.is_null() {
                self.walk_outline(iter, 0, &mut items);
                poppler_index_iter_free(iter);
            }
        }
        items
    }

    unsafe fn walk_outline(&self, iter: *mut c_void, depth: usize, items: &mut Vec<PdfOutlineItem>) {
        // A malformed outline can nest without end; real ones are shallow.
        if depth > 32 || items.len() > 10_000 { return; }
        loop {
            let action = poppler_index_iter_get_action(iter);
            if !action.is_null() {
                let title = if (*action).title.is_null() {
                    String::new()
                } else {
                    std::ffi::CStr::from_ptr((*action).title).to_string_lossy().into_owned()
                };
                let target = match (*action).kind {
                    POPPLER_ACTION_GOTO_DEST => self.dest_target((*action).payload as *mut PopplerDest),
                    POPPLER_ACTION_URI if !(*action).payload.is_null() => Some(PdfLinkTarget::Uri(
                        std::ffi::CStr::from_ptr((*action).payload as *const c_char).to_string_lossy().into_owned(),
                    )),
                    _ => None,
                };
                items.push(PdfOutlineItem { title, depth, target });
                poppler_action_free(action);
            }
            let child = poppler_index_iter_get_child(iter);
            if !child.is_null() {
                self.walk_outline(child, depth + 1, items);
                poppler_index_iter_free(child);
            }
            if poppler_index_iter_next(iter) == 0 { break; }
        }
    }

    /// Resolves a go-to destination, named ones (hyperref's) included.
    unsafe fn dest_target(&self, dest: *mut PopplerDest) -> Option<PdfLinkTarget> {
        if dest.is_null() { return None; }
        if (*dest).kind == POPPLER_DEST_NAMED {
            if (*dest).named_dest.is_null() { return None; }
            let named = poppler_document_find_dest(self.raw, (*dest).named_dest);
            if named.is_null() { return None; }
            let target = if (*named).kind == POPPLER_DEST_NAMED { None } else { self.dest_target(named) };
            poppler_dest_free(named);
            return target;
        }
        let page = usize::try_from((*dest).page_num).ok()?.checked_sub(1)?;
        let (_, height) = self.page_size(page)?;
        let top = match (*dest).kind {
            // `null` top (change_top unset) keeps the current offset.
            POPPLER_DEST_XYZ | POPPLER_DEST_FITH | POPPLER_DEST_FITBH
                if (*dest).change_flags & POPPLER_DEST_CHANGE_TOP != 0 => Some(height - (*dest).top),
            POPPLER_DEST_FITR => Some(height - (*dest).top),
            _ => None,
        };
        Some(PdfLinkTarget::Page { page, top: top.map(|t| t.clamp(0.0, height)) })
    }

    /// The pages' text concatenated (PDFKit `document.string`), read only
    /// until it is longer than `limit` bytes.
    pub fn text(&self, limit: usize) -> String {
        let mut out = String::new();
        for index in 0..self.page_count {
            if out.len() > limit {
                break;
            }
            let page = unsafe { poppler_document_get_page(self.raw, index as c_int) };
            if page.is_null() {
                continue;
            }
            let c = unsafe { poppler_page_get_text(page) };
            if !c.is_null() {
                let s = unsafe { std::ffi::CStr::from_ptr(c) }
                    .to_string_lossy()
                    .into_owned();
                if !out.is_empty() && !s.is_empty() {
                    out.push('\n');
                }
                out.push_str(&s);
                unsafe { g_free(c as *mut c_void) };
            }
            unsafe { g_object_unref(page as *mut c_void) };
        }
        out
    }
}
impl Drop for PdfDocument {
    fn drop(&mut self) {
        unsafe {
            g_object_unref(self.raw as *mut c_void);
            g_bytes_unref(self.bytes);
        }
    }
}

/// PDF text extraction for the agent envelope (PDFKit `document.string`):
/// the first pages, until the text is longer than `limit` bytes.
pub fn extract_text(data: &[u8], limit: usize) -> Option<String> {
    PdfDocument::from_data(data).map(|d| d.text(limit))
}

/// Page 1 on white paper at `scale`, cropped to the ink plus `pad_points`
/// (the equation preview and assistant math share it).
/// Returns premultiplied BGRA (pixels, width, height, stride).
pub fn cropped_first_page(pdf: &[u8], scale: f64, pad_points: f64) -> Option<(Vec<u8>, i32, i32, i32)> {
    let document = PdfDocument::from_data(pdf)?;
    let (pixels, width, height, stride) = document.render_page(0, scale)?;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, height, -1, -1);
    for y in 0..height {
        let row = &pixels[(y * stride) as usize..];
        for x in 0..width {
            let p = &row[(x * 4) as usize..(x * 4 + 3) as usize];
            if p.iter().any(|&c| c < 245) {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    if max_x < min_x || max_y < min_y {
        return None;
    }
    let pad = (pad_points * scale) as i32;
    let (left, top) = ((min_x - pad).max(0), (min_y - pad).max(0));
    let (right, bottom) = ((max_x + pad).min(width - 1), (max_y + pad).min(height - 1));
    let (w, h) = (right - left + 1, bottom - top + 1);
    let mut cropped = Vec::with_capacity((w * h * 4) as usize);
    for y in top..=bottom {
        let start = (y * stride + left * 4) as usize;
        cropped.extend_from_slice(&pixels[start..start + (w * 4) as usize]);
    }
    Some((cropped, w, h, w * 4))
}

struct SharedBytes(Arc<Vec<u8>>);
impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Wrap rendered pixels in a `gdk::Texture` (CAIRO_FORMAT_ARGB32 on
/// little-endian = B8g8r8a8 premultiplied).
pub fn texture_from_pixels(
    pixels: Arc<Vec<u8>>,
    width: i32,
    height: i32,
    stride: i32,
) -> gtk4::gdk::Texture {
    let bytes = gtk4::glib::Bytes::from_owned(SharedBytes(pixels));
    gtk4::gdk::MemoryTexture::new(
        width,
        height,
        gtk4::gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &bytes,
        stride as usize,
    )
    .upcast()
}

/// Gap between stacked pages, in pixels. Matches the preview column's box
/// spacing and PDFView's `displaysPageBreaks` separation.
pub const PDF_PAGE_GAP: f64 = 8.0;

/// One page in the preview column: its row's top edge and its size, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PdfPageSpan {
    pub index: usize,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Page rectangles at `scale` (pixels per PDF point), top to bottom, in rows
/// of `columns` pages (PDFView `singlePageContinuous` is 1, `twoUpContinuous`
/// is 2). Pages in a row share its top edge; the row is as tall as its tallest page.
pub fn pdf_page_spans(sizes: &[(f64, f64)], scale: f64, gap: f64, columns: usize) -> Vec<PdfPageSpan> {
    let mut y = 0.0;
    let mut spans = Vec::with_capacity(sizes.len());
    for (row, chunk) in sizes.chunks(columns.max(1)).enumerate() {
        if row > 0 {
            y += gap;
        }
        let mut row_height: f64 = 0.0;
        for &(w_pt, h_pt) in chunk {
            let width = (w_pt * scale).ceil().max(1.0);
            let height = (h_pt * scale).ceil().max(1.0);
            spans.push(PdfPageSpan { index: spans.len(), y, width, height });
            row_height = row_height.max(height);
        }
        y += row_height;
    }
    spans
}

/// First page of the row that owns the viewport's top edge. The gap's lower
/// half belongs to the following row, so scrolling to a page's `y` keeps that
/// page current.
pub fn pdf_page_at_viewport(spans: &[PdfPageSpan], scroll_y: f64, _viewport_h: f64) -> usize {
    let y = scroll_y.max(0.0);
    let mut row_start = 0;
    while row_start < spans.len() {
        let top = spans[row_start].y;
        let row_end = spans[row_start..].iter().position(|s| s.y != top).map_or(spans.len(), |n| row_start + n);
        let bottom = spans[row_start..row_end].iter().map(|s| s.y + s.height).fold(top, f64::max);
        let boundary = spans.get(row_end).map_or(f64::MAX, |next| bottom + (next.y - bottom) / 2.0);
        if y < boundary {
            return spans[row_start].index;
        }
        row_start = row_end;
    }
    0
}

/// Dark-mode paper: inverts luma and keeps chroma (YIQ), so white paper turns
/// black, black text white, and colored figures keep their hue. The same
/// matrix as the Mac preview's `CIColorMatrix`. Pixels are opaque BGRA.
pub fn invert_luma(pixels: &mut [u8]) {
    for px in pixels.chunks_exact_mut(4) {
        let (b, g, r) = (px[0] as i32, px[1] as i32, px[2] as i32);
        let shift = 255 - 2 * (299 * r + 587 * g + 114 * b) / 1000;
        px[0] = (b + shift).clamp(0, 255) as u8;
        px[1] = (g + shift).clamp(0, 255) as u8;
        px[2] = (r + shift).clamp(0, 255) as u8;
    }
}

/// Inclusive page range intersecting `[top, bottom]`.
pub fn pdf_pages_intersecting(spans: &[PdfPageSpan], top: f64, bottom: f64) -> (usize, usize) {
    if spans.is_empty() {
        return (0, 0);
    }
    let mut first = None;
    let mut last = 0usize;
    for span in spans {
        if span.y + span.height >= top && span.y <= bottom {
            if first.is_none() {
                first = Some(span.index);
            }
            last = span.index;
        }
    }
    (first.unwrap_or(0), last)
}

/// Hand-drag: the pointer moved by `delta`, so the scroll offset moves opposite
/// the pointer (the page follows the cursor) and stays inside the adjustment.
pub fn pdf_drag_offset(origin: f64, delta: f64, lower: f64, upper: f64, page: f64) -> f64 {
    let max = (upper - page).max(lower);
    (origin - delta).clamp(lower, max)
}

/// Classify an in-progress primary drag.
///
/// `None` — still inside the slop, or a vertical drag that has not yet
/// traveled far enough to be a pan. `Some(true)` — scroll the continuous
/// document (a mostly vertical drag, and there is somewhere to scroll).
/// `Some(false)` — text selection, including every drag once it moves sideways.
pub fn pdf_drag_is_page_pan(dx: f64, dy: f64, scrollable: bool) -> Option<bool> {
    let adx = dx.abs();
    let ady = dy.abs();
    if adx <= 8.0 && ady < 16.0 {
        return None;
    }
    if scrollable && ady >= 16.0 && adx <= 8.0 {
        return Some(true);
    }
    Some(false)
}

/// Only plain metadata/pixels cross threads; each worker owns its Poppler document.
#[derive(Clone, Debug)]
pub struct PdfInfo { sizes: Vec<(f64, f64)>, links: Vec<Vec<PdfLink>>, outline: Vec<PdfOutlineItem> }
impl PdfInfo {
    pub fn outline(&self) -> &[PdfOutlineItem] { &self.outline }
    pub fn links(&self, index: usize) -> &[PdfLink] { self.links.get(index).map_or(&[], Vec::as_slice) }
    pub fn set_links(&mut self, index: usize, links: Vec<PdfLink>) {
        if let Some(slot) = self.links.get_mut(index) {
            *slot = links;
        }
    }
    pub fn page_count(&self) -> usize { self.sizes.len() }
    pub fn page_size(&self, index: usize) -> Option<(f64, f64)> { self.sizes.get(index).copied() }
}
#[derive(Clone)]
pub struct RenderedPage {
    pub pixels: Arc<Vec<u8>>, pub width: i32, pub height: i32, pub stride: i32,
}
enum RenderRequest {
    Load(u64, Arc<[u8]>),
    /// `thumbnail` keeps sidebar renders from replacing (or evicting from the
    /// cache) the main pages' renders of the same page.
    Render { hash: u64, key: u64, page: usize, scale: f64, invert: bool, thumbnail: bool },
    Select { hash: u64, key: u64, id: u64, page: usize, rectangle: SelectionRect },
    Find { hash: u64, id: u64, query: String },
}
pub struct PdfRenderer { sender: Sender<RenderRequest> }
impl PdfRenderer {
    pub fn new(sink: Sender<crate::model::WorkspaceMessage>) -> Self {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut document: Option<(u64, PdfDocument)> = None;
            // Pages whose links were sent: a page's links are found when it
            // is first rendered, so a load does not wait for every page's.
            let mut linked_pages = std::collections::HashSet::new();
            let mut cache: std::collections::VecDeque<(u64, RenderedPage)> = std::collections::VecDeque::new();
            let mut pending = None;
            loop {
                let first = match pending.take().or_else(|| receiver.recv().ok()) {
                    Some(request) => request,
                    None => break,
                };
                if let RenderRequest::Load(hash, data) = first {
                    cache.clear();
                    linked_pages.clear();
                    document = PdfDocument::from_data(&data).map(|pdf| (hash, pdf));
                    let info = document.as_ref().map(|(_, pdf)| PdfInfo {
                        sizes: (0..pdf.page_count()).map(|i| pdf.page_size(i).unwrap_or((612.0, 792.0))).collect(),
                        links: vec![Vec::new(); pdf.page_count()],
                        outline: pdf.outline(),
                    });
                    let _ = sink.send(crate::model::WorkspaceMessage::PdfLoaded { hash, info });
                    continue;
                }
                // A scroll tick asks for several visible pages at once. Collapse
                // only repeats of the same page (and keep the latest selection);
                // a load waits until this batch finishes.
                let mut incoming = vec![first];
                while let Ok(next) = receiver.try_recv() {
                    if matches!(next, RenderRequest::Load(..)) {
                        pending = Some(next);
                        break;
                    }
                    incoming.push(next);
                }
                let mut renders: Vec<RenderRequest> = Vec::new();
                let mut select = None;
                let mut find = None;
                for request in incoming {
                    match request {
                        RenderRequest::Render { page, thumbnail, .. } => {
                            if let Some(pos) = renders.iter().position(|queued| {
                                matches!(queued, RenderRequest::Render { page: queued_page, thumbnail: queued_thumbnail, .. }
                                    if *queued_page == page && *queued_thumbnail == thumbnail)
                            }) {
                                renders[pos] = request;
                            } else {
                                renders.push(request);
                            }
                        }
                        RenderRequest::Select { .. } => select = Some(request),
                        // The newest search in the batch wins.
                        RenderRequest::Find { .. } => find = Some(request),
                        RenderRequest::Load(..) => {}
                    }
                }
                for request in renders {
                    let RenderRequest::Render { hash, key, page, scale, invert, thumbnail } = request else { continue };
                    let Some((current, pdf)) = &document else { continue };
                    if hash != *current { continue; }
                    let raster = cache.iter().find(|(k, _)| *k == key).map(|(_, p)| p.clone())
                        .or_else(|| pdf.render_page(page, scale).map(|(mut pixels, width, height, stride)| {
                            if invert {
                                invert_luma(&mut pixels);
                            }
                            RenderedPage { pixels: pixels.into(), width, height, stride }
                        }));
                    if let Some(raster) = raster {
                        if !thumbnail && !cache.iter().any(|(k, _)| *k == key) && raster.pixels.len() <= 32 * 1024 * 1024 {
                            cache.push_back((key, raster.clone()));
                            // A few neighbors stay warm while the viewport scrolls.
                            while cache.len() > 6 || cache.iter().map(|(_, p)| p.pixels.len()).sum::<usize>() > 32 * 1024 * 1024 {
                                cache.pop_front();
                            }
                        }
                        let _ = sink.send(crate::model::WorkspaceMessage::PdfRendered { key, raster });
                        if !thumbnail && linked_pages.insert(page) {
                            let links = pdf.links(page);
                            let _ = sink.send(crate::model::WorkspaceMessage::PdfPageLinks { hash, page, links });
                        }
                    }
                }
                if let Some(RenderRequest::Find { hash, id, query }) = find {
                    if let Some((current, pdf)) = &document {
                        if hash == *current {
                            let matches = pdf.find(&query);
                            let _ = sink.send(crate::model::WorkspaceMessage::PdfFound { id, matches });
                        }
                    }
                }
                if let Some(RenderRequest::Select { hash, key, id, page, rectangle }) = select {
                    let Some((current, pdf)) = &document else { continue };
                    if hash != *current { continue; }
                    let selection = pdf.select_text(page, rectangle);
                    let _ = sink.send(crate::model::WorkspaceMessage::PdfSelected { key, id, selection });
                }
            }
        });
        Self { sender }
    }
    pub fn load(&self, hash: u64, data: Arc<[u8]>) { let _ = self.sender.send(RenderRequest::Load(hash, data)); }
    /// `key` must differ between `invert` values: it also keys the raster cache.
    pub fn render(&self, hash: u64, key: u64, page: usize, scale: f64, invert: bool) {
        let _ = self.sender.send(RenderRequest::Render { hash, key, page, scale, invert, thumbnail: false });
    }
    pub fn render_thumbnail(&self, hash: u64, key: u64, page: usize, scale: f64, invert: bool) {
        let _ = self.sender.send(RenderRequest::Render { hash, key, page, scale, invert, thumbnail: true });
    }
    pub fn find(&self, hash: u64, id: u64, query: String) {
        let _ = self.sender.send(RenderRequest::Find { hash, id, query });
    }
    pub fn select(&self, hash: u64, key: u64, id: u64, page: usize, rectangle: SelectionRect) {
        let _ = self.sender.send(RenderRequest::Select { hash, key, id, page, rectangle });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn letter_spans() -> Vec<PdfPageSpan> {
        // Two letter pages and one short page, at 2 px/pt.
        pdf_page_spans(&[(612.0, 792.0), (612.0, 792.0), (612.0, 100.0)], 2.0, PDF_PAGE_GAP, 1)
    }

    #[test]
    fn two_up_rows_share_a_top_edge_and_the_tallest_height() {
        let spans = pdf_page_spans(&[(612.0, 792.0), (612.0, 100.0), (612.0, 792.0)], 2.0, PDF_PAGE_GAP, 2);
        assert_eq!((spans[0].y, spans[1].y), (0.0, 0.0));
        assert_eq!(spans[2].y, 1584.0 + PDF_PAGE_GAP);
        // The short page shares the first row; the viewport there belongs to page 1.
        assert_eq!(pdf_page_at_viewport(&spans, 1000.0, 800.0), 0);
        assert_eq!(pdf_page_at_viewport(&spans, spans[2].y, 800.0), 2);
        assert_eq!(pdf_pages_intersecting(&spans, 0.0, 10.0), (0, 1));
    }

    #[test]
    fn inverted_paper_is_black_with_white_text_and_hues_kept() {
        // BGRA: white, black, pure red, mid gray.
        let mut px = vec![255, 255, 255, 255, 0, 0, 0, 255, 0, 0, 255, 255, 128, 128, 128, 255];
        invert_luma(&mut px);
        assert_eq!(&px[0..4], &[0, 0, 0, 255]);
        assert_eq!(&px[4..8], &[255, 255, 255, 255]);
        // Red stays the reddest channel, lighter than before (luma 76 -> 179).
        assert!(px[10] > px[9] && px[10] > px[8] && px[9] > 0);
        assert!((px[12] as i32 - 127).abs() <= 1);
    }

    #[test]
    fn pages_stack_with_the_preview_gap() {
        let spans = letter_spans();
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].y, 0.0);
        assert_eq!(spans[0].height, 1584.0);
        assert_eq!(spans[0].width, 1224.0);
        assert_eq!(spans[1].y, 1584.0 + PDF_PAGE_GAP);
        assert_eq!(spans[2].y, spans[1].y + spans[1].height + PDF_PAGE_GAP);
        assert_eq!(spans[2].height, 200.0);
    }

    #[test]
    fn viewport_top_selects_the_page_under_it() {
        let spans = letter_spans();
        assert_eq!(pdf_page_at_viewport(&spans, 0.0, 800.0), 0);
        assert_eq!(pdf_page_at_viewport(&spans, spans[0].height - 1.0, 800.0), 0);
        // Mid-gap belongs to the next page; the page top itself stays put.
        let gap_mid = spans[0].height + PDF_PAGE_GAP / 2.0;
        assert_eq!(pdf_page_at_viewport(&spans, gap_mid - 0.1, 800.0), 0);
        assert_eq!(pdf_page_at_viewport(&spans, gap_mid, 800.0), 1);
        assert_eq!(pdf_page_at_viewport(&spans, spans[1].y, 800.0), 1);
        assert_eq!(pdf_page_at_viewport(&spans, spans[2].y + 10_000.0, 800.0), 2);
        assert_eq!(pdf_page_at_viewport(&[], 0.0, 100.0), 0);
    }

    #[test]
    fn visible_range_includes_partial_pages_only() {
        let spans = letter_spans();
        assert_eq!(pdf_pages_intersecting(&spans, 0.0, 100.0), (0, 0));
        let across = spans[0].height - 10.0;
        assert_eq!(pdf_pages_intersecting(&spans, across, across + PDF_PAGE_GAP + 20.0), (0, 1));
        assert_eq!(pdf_pages_intersecting(&spans, spans[2].y + 1.0, spans[2].y + 50.0), (2, 2));
    }

    #[test]
    fn drag_follows_the_pointer_and_clamps() {
        assert_eq!(pdf_drag_offset(100.0, 40.0, 0.0, 500.0, 200.0), 60.0);
        assert_eq!(pdf_drag_offset(10.0, 40.0, 0.0, 500.0, 200.0), 0.0);
        assert_eq!(pdf_drag_offset(290.0, -50.0, 0.0, 500.0, 200.0), 300.0);
        assert_eq!(pdf_drag_offset(0.0, -10.0, 0.0, 100.0, 100.0), 0.0);
    }

    #[test]
    fn vertical_drag_pans_and_sideways_drag_selects() {
        assert_eq!(pdf_drag_is_page_pan(0.0, 10.0, true), None);
        assert_eq!(pdf_drag_is_page_pan(2.0, 20.0, true), Some(true));
        assert_eq!(pdf_drag_is_page_pan(2.0, 40.0, false), Some(false));
        assert_eq!(pdf_drag_is_page_pan(30.0, 80.0, true), Some(false));
        assert_eq!(pdf_drag_is_page_pan(9.0, 4.0, true), Some(false));
    }

    /// A PDF from numbered object bodies (object `i + 1` is `objs[i]`).
    fn build_pdf(objs: &[&[u8]]) -> Vec<u8> {
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objs.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            pdf.extend_from_slice(body);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for off in offsets {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes(),
        );
        pdf
    }

    #[test]
    fn text_stops_reading_pages_once_past_the_limit() {
        let content = |word: &str| {
            let ops = format!("BT /F1 12 Tf 10 10 Td ({word}) Tj ET");
            format!("<< /Length {} >>\nstream\n{ops}\nendstream", ops.len()).into_bytes()
        };
        let (one, two, three) = (content("alpha"), content("bravo"), content("charlie"));
        let page = |contents: u32| {
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents {contents} 0 R /Resources << /Font << /F1 9 0 R >> >> >>"
            )
            .into_bytes()
        };
        let (p1, p2, p3) = (page(6), page(7), page(8));
        let pdf = build_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>",
            &p1,
            &p2,
            &p3,
            &one,
            &two,
            &three,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        ]);
        let all = extract_text(&pdf, usize::MAX).expect("synthetic pdf");
        assert!(all.contains("alpha") && all.contains("bravo") && all.contains("charlie"), "{all:?}");
        // Over the limit after the first page, so the later pages are never read.
        let first = extract_text(&pdf, 3).expect("synthetic pdf");
        assert!(first.contains("alpha") && !first.contains("bravo"), "{first:?}");
        let two_pages = extract_text(&pdf, "alpha".len() + 1).expect("synthetic pdf");
        assert!(two_pages.contains("bravo") && !two_pages.contains("charlie"), "{two_pages:?}");
    }

    #[test]
    fn links_resolve_pages_named_destinations_and_uris() {
        let pdf = build_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R /Dests << /sec1 [4 0 R /XYZ 0 700 null] >> >>",
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 800] /Annots [5 0 R 6 0 R 7 0 R 8 0 R] >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 800] >>",
            b"<< /Type /Annot /Subtype /Link /Rect [10 700 60 720] /Dest [4 0 R /XYZ 0 600 null] >>",
            b"<< /Type /Annot /Subtype /Link /Rect [10 600 60 620] /A << /S /URI /URI (https://example.com/) >> >>",
            b"<< /Type /Annot /Subtype /Link /Rect [10 500 60 520] /Dest /sec1 >>",
            b"<< /Type /Annot /Subtype /Link /Rect [10 400 60 420] /A << /S /Launch /F (evil.sh) >> >>",
        ]);
        // `change_top` is its own bit: a null left keeps the top, a null top drops it.
        let flags = build_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 800] /Annots [5 0 R 6 0 R 7 0 R] >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 800] >>",
            b"<< /Type /Annot /Subtype /Link /Rect [10 700 60 720] /Dest [4 0 R /XYZ null 600 null] >>",
            b"<< /Type /Annot /Subtype /Link /Rect [10 600 60 620] /Dest [4 0 R /XYZ 0 null null] >>",
            b"<< /Type /Annot /Subtype /Link /Rect [10 500 60 520] /Dest [4 0 R /FitH null] >>",
        ]);
        let mut flagged = PdfDocument::from_data(&flags).expect("flags pdf").links(0);
        flagged.sort_by(|a, b| a.rect.y1.total_cmp(&b.rect.y1));
        let tops: Vec<_> = flagged.iter().map(|l| l.target.clone()).collect();
        assert_eq!(tops, [
            PdfLinkTarget::Page { page: 1, top: Some(200.0) },
            PdfLinkTarget::Page { page: 1, top: None },
            PdfLinkTarget::Page { page: 1, top: None },
        ]);
        let doc = PdfDocument::from_data(&pdf).expect("synthetic pdf");
        let mut links = doc.links(0);
        links.sort_by(|a, b| a.rect.y1.total_cmp(&b.rect.y1));
        assert_eq!(links.len(), 3, "the launch action is dropped: {links:?}");
        assert_eq!(links[0].rect, SelectionRect { x1: 10.0, y1: 80.0, x2: 60.0, y2: 100.0 });
        assert_eq!(links[0].target, PdfLinkTarget::Page { page: 1, top: Some(200.0) });
        assert_eq!(links[1].target, PdfLinkTarget::Uri("https://example.com/".into()));
        assert_eq!(links[2].target, PdfLinkTarget::Page { page: 1, top: Some(100.0) });
        assert!(links[2].contains(30.0, 290.0));
        assert!(!links[2].contains(30.0, 250.0));
        assert!(doc.links(1).is_empty());
    }

    #[test]
    fn only_web_and_mail_links_open() {
        for uri in ["https://example.com/", "HTTP://x", "mailto:a@b.c"] {
            assert!(pdf_uri_allowed(uri), "{uri}");
        }
        for uri in ["file:///bin/sh", "javascript:alert(1)", "smb://host/share", "x-scheme:run", "relative/path", ""] {
            assert!(!pdf_uri_allowed(uri), "{uri}");
        }
    }

    #[test]
    fn find_and_outline_read_the_text_and_bookmarks() {
        let page1 = b"BT /F1 12 Tf 20 250 Td (alpha beta alpha) Tj ET";
        let page2 = b"BT /F1 12 Tf 20 100 Td (Alpha) Tj ET";
        let stream = |body: &[u8]| format!("<< /Length {} >>\nstream\n{}\nendstream", body.len(), std::str::from_utf8(body).unwrap()).into_bytes();
        let (s1, s2) = (stream(page1), stream(page2));
        let pdf = build_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R /Outlines 6 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Resources << /Font << /F1 5 0 R >> >> /Contents 7 0 R >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Resources << /Font << /F1 5 0 R >> >> /Contents 8 0 R >>",
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
            b"<< /Type /Outlines /First 9 0 R /Last 10 0 R /Count 2 >>",
            &s1,
            &s2,
            b"<< /Title (Intro) /Parent 6 0 R /Next 10 0 R /First 11 0 R /Last 11 0 R /Count 1 /Dest [3 0 R /XYZ 0 300 null] >>",
            b"<< /Title (End) /Parent 6 0 R /Prev 9 0 R /Dest [4 0 R /XYZ 0 150 null] >>",
            b"<< /Title (Sub) /Parent 9 0 R /Dest [4 0 R /Fit] >>",
        ]);
        let doc = PdfDocument::from_data(&pdf).expect("synthetic pdf");

        let matches = doc.find("alpha");
        assert_eq!(matches.iter().map(|m| m.page).collect::<Vec<_>>(), [0, 0, 1], "case-insensitive, in reading order: {matches:?}");
        // The first hit sits on the baseline 250 pt up a 300 pt page: near the top.
        let first = matches[0].rect;
        assert!(first.y1 < 50.0 && first.y2 > 45.0 && first.x1 >= 19.0 && first.x2 > first.x1, "{first:?}");
        assert!(matches[1].rect.x1 > first.x2, "the second hit is further right");
        assert!(doc.find("").is_empty() && doc.find("gamma").is_empty());

        let outline: Vec<_> = doc.outline().into_iter().map(|i| (i.title, i.depth, i.target)).collect();
        assert_eq!(outline, [
            ("Intro".to_string(), 0, Some(PdfLinkTarget::Page { page: 0, top: Some(0.0) })),
            ("Sub".to_string(), 1, Some(PdfLinkTarget::Page { page: 1, top: None })),
            ("End".to_string(), 0, Some(PdfLinkTarget::Page { page: 1, top: Some(150.0) })),
        ]);
    }

    #[test]
    fn render_page_matches_reference_cairo_surface() {
        let stream = b"0 0 1 rg 10 10 40 30 re f";
        let pdf = build_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 80] /Contents 4 0 R >>",
            &format!("<< /Length {} >>\nstream\n{}\nendstream", stream.len(), std::str::from_utf8(stream).unwrap()).into_bytes(),
            b"<< >>",
        ]);

        let doc = PdfDocument::from_data(&pdf).expect("synthetic pdf");
        let (pixels, width, height, stride) = doc.render_page(0, 1.7).expect("render");
        // Reference path: cairo-owned image surface copied out.
        let page = unsafe { poppler_document_get_page(doc.raw, 0) };
        let surface = unsafe { cairo_image_surface_create(CAIRO_FORMAT_ARGB32, width, height) };
        let cr = unsafe { cairo_create(surface) };
        let expected = unsafe {
            cairo_set_source_rgb(cr, 1.0, 1.0, 1.0);
            cairo_paint(cr);
            cairo_scale(cr, 1.7, 1.7);
            poppler_page_render(page, cr);
            cairo_destroy(cr);
            cairo_surface_flush(surface);
            g_object_unref(page as *mut c_void);
            let ref_stride = cairo_image_surface_get_stride(surface);
            assert_eq!(stride, ref_stride);
            let data = cairo_image_surface_get_data(surface);
            let copy = std::slice::from_raw_parts(data, (ref_stride * height) as usize).to_vec();
            cairo_surface_destroy(surface);
            copy
        };
        assert_eq!(pixels, expected);
    }

    #[test]
    fn poster_page_clamps_raster_scale_at_high_zoom() {
        let stream = b"0 0 1 rg 100 100 500 500 re f";
        let pdf = build_pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 2384 3370] /Contents 4 0 R >>",
            &format!("<< /Length {} >>\nstream\n{}\nendstream", stream.len(), std::str::from_utf8(stream).unwrap()).into_bytes(),
        ]);

        let doc = PdfDocument::from_data(&pdf).expect("synthetic A0 pdf");
        let (pixels, width, height, stride) = doc
            .render_page(0, 2.5)
            .expect("A0 poster must still render when zoomed past 8192 px");
        assert_eq!(height, 8192);
        assert!(width > 0 && width <= 8192);
        assert_eq!(pixels.len(), (stride * height) as usize);
        // Must contain rendered non-white pixels (the blue square).
        assert!(pixels.chunks_exact(4).any(|px| px[0] != 255 || px[1] != 255 || px[2] != 255));
    }
}
