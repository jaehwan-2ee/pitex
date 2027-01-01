// Pitex-authored. Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
//! What TeX asks about a PDF figure: the number of its pages and their boxes. One
//! figure command asks several times, and a document can include every page of a
//! file, so the answers are kept as long as the file has the same size and time.

use crate::shared_pdfread::{pr_close, pr_open, pr_page, pr_page_count, pr_page_info};
use std::sync::{Arc, Mutex};

/// Crop, media, bleed, trim and art, in the order of `boxes`.
const BOX_KINDS: std::ops::RangeInclusive<i32> = 1..=5;
/// Pages kept in all: a page takes 168 bytes.
const MAX_PAGES: usize = 100_000;

struct Page {
    boxes: [[f64; 4]; 5],
    rotate: i32,
}

/// Empty for a file that is no readable PDF.
pub struct PdfPages(Vec<Page>);

struct Kept {
    path: Vec<u8>,
    size: usize,
    mtime: i64,
    pages: Arc<PdfPages>,
}
static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());

impl PdfPages {
    fn read(data: &[u8]) -> Self {
        let mut pages = Vec::new();
        unsafe {
            let doc = pr_open(data.as_ptr(), data.len());
            if !doc.is_null() {
                for index in 0..pr_page_count(doc) {
                    let mut page = Page { boxes: [[0.; 4]; 5], rotate: 0 };
                    for (kind, place) in BOX_KINDS.zip(&mut page.boxes) {
                        let mut info: pr_page_info = std::mem::zeroed();
                        pr_page(doc, index, kind, &mut info);
                        *place = info.box_0;
                        page.rotate = info.rotate;
                    }
                    pages.push(page);
                }
                pr_close(doc);
            }
        }
        Self(pages)
    }

    pub fn count(&self) -> i32 {
        self.0.len() as i32
    }

    /// A box and the rotation of a page. As in pdfTeX, page 0 is the first one, a
    /// negative number counts from the end, and one that is too high means the last.
    pub fn page_box(&self, page: i32, kind: i32) -> Option<([f64; 4], i32)> {
        let count = self.count();
        let page = if page < 0 { count + 1 + page } else { page.min(count) }.max(1);
        let page = self.0.get(page as usize - 1)?;
        let kind = if BOX_KINDS.contains(&kind) { kind } else { 1 };
        Some((page.boxes[kind as usize - 1], page.rotate))
    }
}

/// The pages of the file, which `load` reads when it is new or has changed.
pub fn pdf_pages(path: &[u8], size: usize, mtime: i64, load: impl FnOnce() -> Vec<u8>) -> Arc<PdfPages> {
    let mut kept = KEPT.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(known) = kept.iter().find(|k| k.path == path && k.size == size && k.mtime == mtime) {
        return known.pages.clone();
    }
    kept.retain(|k| k.path != path);
    let pages = Arc::new(PdfPages::read(&load()));
    // One more for each file, so that files without a page count too.
    if kept.iter().map(|k| k.pages.0.len() + 1).sum::<usize>() + pages.0.len() > MAX_PAGES {
        kept.clear();
    }
    kept.push(Kept { path: path.to_vec(), size, mtime, pages: pages.clone() });
    pages
}

/// TeX writes a file of this name: the time of such a file does not tell.
pub fn forget_pdf(name: &[u8]) {
    let leaf = |path: &[u8]| path.rsplit(|&byte| byte == b'/').next().unwrap_or_default().to_vec();
    let name = leaf(name);
    KEPT.lock().unwrap_or_else(|poison| poison.into_inner()).retain(|k| leaf(&k.path) != name);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pdf(boxes: &[&str]) -> Vec<u8> {
        let kids: String = (0..boxes.len()).map(|n| format!("{} 0 R ", n + 3)).collect();
        let mut text = format!("%PDF-1.7\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Count {}/Kids[{kids}]>>endobj\n", boxes.len());
        for (n, entries) in boxes.iter().enumerate() {
            text += &format!("{} 0 obj<</Type/Page/Parent 2 0 R{entries}>>endobj\n", n + 3);
        }
        (text + "trailer<</Root 1 0 R>>").into_bytes()
    }

    #[test]
    fn each_page_has_its_own_boxes() {
        let pages = PdfPages::read(&pdf(&["/MediaBox[0 0 100 50]", "/MediaBox[0 0 200 80]/CropBox[10 10 60 60]/TrimBox[20 20 40 40]/Rotate 90"]));
        assert_eq!(pages.count(), 2);
        assert_eq!(pages.page_box(1, 1), Some(([0., 0., 100., 50.], 0)));
        for last in [2, 9, -1] {
            assert_eq!(pages.page_box(last, 1), Some(([10., 10., 60., 60.], 90)), "{last}");
        }
        assert_eq!(pages.page_box(2, 2).unwrap().0, [0., 0., 200., 80.]);
        assert_eq!(pages.page_box(2, 4).unwrap().0, [20., 20., 40., 40.]);
        assert_eq!(pages.page_box(2, 5), pages.page_box(2, 1));
        for first in [0, -2, -9] {
            assert_eq!(pages.page_box(first, 2), pages.page_box(1, 2), "{first}");
        }
        assert!(PdfPages::read(b"not a PDF").page_box(1, 1).is_none());
        assert!(PdfPages::read(b"").page_box(1, 1).is_none());
        // Each node names the next one twice, and the last one is missing.
        let ring: String = (3..60).map(|n| format!("{n} 0 obj<</Kids[{0} 0 R {0} 0 R]>>endobj\n", n + 1)).collect();
        let text = format!("%PDF-1.7\n1 0 obj<</Type/Catalog/Pages 3 0 R>>endobj\n{ring}trailer<</Root 1 0 R>>");
        assert_eq!(PdfPages::read(text.as_bytes()).count(), 0);
    }

    #[test]
    fn a_file_is_read_again_only_when_it_has_changed() {
        let reads = std::cell::Cell::new(0);
        let width = |path: &str, size, mtime, now: i32| {
            let pages = pdf_pages(path.as_bytes(), size, mtime, || {
                reads.set(reads.get() + 1);
                pdf(&[&format!("/MediaBox[0 0 {now} 50]")])
            });
            (pages.page_box(1, 1).unwrap().0[2] as i32, reads.replace(0))
        };
        assert_eq!(width("/a/one.pdf", 700, 5, 10), (10, 1));
        assert_eq!(width("/a/two.pdf", 700, 5, 20), (20, 1));
        assert_eq!(width("/a/one.pdf", 700, 5, 11), (10, 0));
        assert_eq!(width("/a/one.pdf", 701, 5, 12), (12, 1), "another size in the same second");
        assert_eq!(width("/a/one.pdf", 701, 6, 13), (13, 1), "another time");
        forget_pdf(b"./one.pdf");
        assert_eq!(width("/a/one.pdf", 701, 6, 14), (14, 1), "written by TeX");
        assert_eq!(width("/a/two.pdf", 700, 5, 21), (20, 0));
        // Long files push the older ones out, and none of them is refused.
        let kids = "3 0 R ".repeat(MAX_PAGES / 3);
        let long = format!("%PDF-1.7\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[{kids}]>>endobj\n3 0 obj<</Type/Page>>endobj\ntrailer<</Root 1 0 R>>");
        for path in ["/a/long1.pdf", "/a/long2.pdf", "/a/long3.pdf", "/a/long4.pdf"] {
            let pages = pdf_pages(path.as_bytes(), long.len(), 5, || long.clone().into_bytes());
            assert_eq!(pages.count() as usize, MAX_PAGES / 3);
            assert!(KEPT.lock().unwrap().iter().map(|k| k.pages.0.len()).sum::<usize>() <= MAX_PAGES);
        }
        assert_eq!(width("/a/two.pdf", 700, 5, 22), (22, 1));
    }
}
