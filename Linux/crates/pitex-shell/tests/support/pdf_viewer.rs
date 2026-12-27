//! PDF preview behavior in the real window under Xvfb, with PNG screenshots
//! in `$PITEX_SHOT_DIR` (default `/tmp/pitex-shots`):
//!   GSK_RENDERER=cairo xvfb-run -a dbus-run-session -- cargo test -p pitex-shell \
//!     --lib pdf_viewer_tests -- --ignored --nocapture --test-threads=1
//! One test runs every scenario: GTK and the window state belong to one thread.

use super::*;
use std::time::Instant;

/// A PDF from numbered object bodies (object `i + 1` is `objs[i]`).
fn build_pdf(objs: &[String]) -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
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

/// `pages` 400x600 pages titled "Page N" with a body line. Page 1 holds a link
/// (Rect 40 480 360 520) to page 3 at 200 pt from its top.
fn linked_pdf(pages: usize) -> Vec<u8> {
    // 1 catalog, 2 pages, 3 font, then per page: page + content; then the link.
    let page_id = |i: usize| 4 + 2 * i;
    let link_id = 4 + 2 * pages;
    // Outline: "Introduction" -> page 1, "Results" (child "Table 3") -> page 3.
    let (outlines, intro, results, table) = (link_id + 1, link_id + 2, link_id + 3, link_id + 4);
    let mut objs = vec![
        format!("<< /Type /Catalog /Pages 2 0 R /Outlines {outlines} 0 R >>"),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {pages} >>",
            (0..pages).map(|i| format!("{} 0 R", page_id(i))).collect::<Vec<_>>().join(" ")
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    for i in 0..pages {
        let annots = if i == 0 { format!(" /Annots [{link_id} 0 R]") } else { String::new() };
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 600] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R{annots} >>",
            page_id(i) + 1
        ));
        let mut text = format!("BT /F1 28 Tf 40 540 Td (Page {}) Tj ET BT /F1 14 Tf 40 380 Td (Body text on page {}.) Tj ET", i + 1, i + 1);
        if i == 0 {
            text.push_str(" 0 0 1 rg BT /F1 16 Tf 48 494 Td (Go to page 3) Tj ET 0 0 1 RG 40 480 320 40 re S");
        }
        objs.push(format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()));
    }
    objs.push(format!(
        "<< /Type /Annot /Subtype /Link /Rect [40 480 360 520] /Border [0 0 0] /Dest [{} 0 R /XYZ 0 400 null] >>",
        page_id(2)
    ));
    objs.push(format!("<< /Type /Outlines /First {intro} 0 R /Last {results} 0 R /Count 3 >>"));
    objs.push(format!("<< /Title (Introduction) /Parent {outlines} 0 R /Next {results} 0 R /Dest [{} 0 R /XYZ 0 600 null] >>", page_id(0)));
    objs.push(format!(
        "<< /Title (Results) /Parent {outlines} 0 R /Prev {intro} 0 R /First {table} 0 R /Last {table} 0 R /Count 1 /Dest [{} 0 R /XYZ 0 600 null] >>",
        page_id(2)
    ));
    objs.push(format!("<< /Title (Table 3) /Parent {results} 0 R /Dest [{} 0 R /XYZ 0 220 null] >>", page_id(5)));
    build_pdf(&objs)
}

fn pump_until(label: &str, mut done: impl FnMut() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        while context.pending() {
            context.iteration(false);
        }
        if done() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out: {label}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn settle() {
    let context = glib::MainContext::default();
    for _ in 0..30 {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn snap(widget: &impl IsA<gtk4::Widget>, name: &str) {
    let dir = std::path::PathBuf::from(std::env::var("PITEX_SHOT_DIR").unwrap_or_else(|_| "/tmp/pitex-shots".into()));
    std::fs::create_dir_all(&dir).unwrap();
    let widget = widget.upcast_ref::<gtk4::Widget>();
    // The paintable can return an empty snapshot while a frame is pending.
    let mut node = None;
    for _ in 0..50 {
        let paintable = gtk4::WidgetPaintable::new(Some(widget));
        let snapshot = gtk4::Snapshot::new();
        paintable.snapshot(&snapshot, widget.width() as f64, widget.height() as f64);
        node = snapshot.to_node();
        if node.is_some() {
            break;
        }
        settle();
    }
    let node = node.expect("snapshot produced a node");
    let texture = widget.native().unwrap().renderer().unwrap().render_texture(&node, None);
    let out = dir.join(format!("{name}.png"));
    texture.save_to_png(&out).unwrap();
    eprintln!("wrote {}", out.display());
}

fn shown(state: &Rc<RefCell<AppState>>, page: usize) -> bool {
    let s = state.borrow();
    s.pdf.is_some() && s.pdf_page_is_shown(page)
}

/// Widget coordinates of a point given in top-left PDF points on `page`.
fn widget_point(state: &Rc<RefCell<AppState>>, page: usize, x: f64, y: f64) -> (gtk4::Picture, f64, f64) {
    let picture = UI.with(|ui| ui.pdf_page_pictures.borrow()[page].clone());
    let (scale, ox, oy) = state.borrow().pdf_transform_for(page, picture.width(), picture.height()).unwrap();
    (picture, ox + x * scale, oy + y * scale)
}

fn click(state: &Rc<RefCell<AppState>>, page: usize, x: f64, y: f64) {
    let (picture, wx, wy) = widget_point(state, page, x, y);
    let mut s = state.borrow_mut();
    assert!(s.pdf_pointer_drag_begin(page, &picture, wx, wy));
    s.pdf_pointer_drag_end(page, &picture, wx, wy, 0.0, 0.0);
}

fn position(state: &Rc<RefCell<AppState>>) -> crate::pdf::PdfPosition {
    state.borrow().pdf_position().expect("a laid-out document")
}

fn button_sensitive(get: impl Fn(&UiHandles) -> Option<gtk4::Button>) -> bool {
    UI.with(|ui| get(ui).expect("button").is_sensitive())
}

fn links_jump_and_history_retraces(state: &Rc<RefCell<AppState>>, window: &adw::ApplicationWindow) {
    assert!(!button_sensitive(|ui| ui.pdf_back_button.borrow().clone()));
    // A click outside the link is a plain click: no jump.
    click(state, 0, 200.0, 300.0);
    settle();
    assert_eq!(position(state).page, 0);

    // The link spans y 80–120 from the top of page 1 and goes to page 3, 200 pt down.
    click(state, 0, 200.0, 100.0);
    pump_until("the link jumped to page 3", || {
        let p = position(state);
        p.page == 2 && (p.top - 200.0).abs() < 2.0
    });
    assert!(button_sensitive(|ui| ui.pdf_back_button.borrow().clone()));
    assert!(!button_sensitive(|ui| ui.pdf_forward_button.borrow().clone()));
    pump_until("page 3 rendered", || shown(state, 2));
    snap(window, "pdf-link-followed");

    state.borrow_mut().pdf_go_back();
    pump_until("Back returned to page 1", || {
        let p = position(state);
        p.page == 0 && p.top < 2.0
    });
    assert!(!button_sensitive(|ui| ui.pdf_back_button.borrow().clone()));
    assert!(button_sensitive(|ui| ui.pdf_forward_button.borrow().clone()));

    state.borrow_mut().pdf_go_forward();
    pump_until("Forward returned to page 3", || position(state).page == 2);
    assert!(button_sensitive(|ui| ui.pdf_back_button.borrow().clone()));
}

fn detach_moves_the_preview_into_its_own_window(state: &Rc<RefCell<AppState>>, window: &adw::ApplicationWindow) {
    let paned = UI.with(|ui| ui.inner_paned.borrow().clone().unwrap());
    let column = paned.end_child().expect("the preview sits in the inspector");
    crate::panes::detach_preview("en");
    settle();
    let detached = UI.with(|ui| ui.pdf_window.borrow().clone()).expect("a preview window");
    assert!(paned.end_child().is_none(), "the inspector column is empty while detached");
    assert_eq!(detached.child().as_ref(), Some(&column));
    pump_until("the detached column is laid out", || column.width() > 0 && shown(state, 0));
    // The viewer keeps working in its new window: a link still jumps.
    state.borrow_mut().scroll_pdf_to_page(0);
    pump_until("page 1 at the top", || position(state).page == 0);
    click(state, 0, 200.0, 100.0);
    pump_until("the link jumped inside the detached window", || position(state).page == 2);
    pump_until("page 3 rendered", || shown(state, 2));
    snap(&detached, "pdf-detached-window");
    snap(window, "pdf-detached-main-window");

    // Closing the window puts the column back.
    detached.close();
    settle();
    assert!(UI.with(|ui| ui.pdf_window.borrow().is_none()));
    assert_eq!(paned.end_child().as_ref(), Some(&column));
    assert!(column.is_visible());
    pump_until("the reattached column renders", || column.is_mapped() && shown(state, 2));

    // Flip Panels puts the preview at the start: detach and attach keep the
    // editor where it is and return the preview to its own slot.
    let editor_side = paned.start_child().unwrap();
    paned.set_start_child(None::<&gtk4::Widget>);
    paned.set_end_child(None::<&gtk4::Widget>);
    paned.set_start_child(Some(&column));
    paned.set_end_child(Some(&editor_side));
    crate::panes::detach_preview("en");
    settle();
    assert_eq!(paned.end_child().as_ref(), Some(&editor_side), "the editor stays in the window");
    assert!(paned.start_child().is_none());
    // The inspector toggle brings a detached preview back, as on the Mac.
    state.borrow_mut().toggle_inspector_action();
    settle();
    assert!(UI.with(|ui| ui.pdf_window.borrow().is_none()));
    assert_eq!(paned.start_child().as_ref(), Some(&column));
    assert_eq!(paned.end_child().as_ref(), Some(&editor_side));
    paned.set_start_child(None::<&gtk4::Widget>);
    paned.set_end_child(None::<&gtk4::Widget>);
    paned.set_start_child(Some(&editor_side));
    paned.set_end_child(Some(&column));
    settle();
}

/// Top-left pixel of page `page`'s raster, BGRA.
fn corner_pixel(page: usize) -> [u8; 4] {
    let picture = UI.with(|ui| ui.pdf_page_pictures.borrow()[page].clone());
    let texture = picture.paintable().and_then(|p| p.downcast::<gdk::Texture>().ok()).expect("a raster");
    let (w, h) = (texture.width() as usize, texture.height() as usize);
    let mut bytes = vec![0u8; w * h * 4];
    texture.download(&mut bytes, w * 4);
    [bytes[0], bytes[1], bytes[2], bytes[3]]
}

fn page_origin(page: usize) -> (f32, f32) {
    UI.with(|ui| {
        let column = ui.pdf_pages.borrow().clone().unwrap();
        let overlay = ui.pdf_page_overlays.borrow()[page].clone();
        let bounds = overlay.compute_bounds(&column).expect("page laid out");
        (bounds.x(), bounds.y())
    })
}

fn view_controls_jump_zoom_fit_and_invert(state: &Rc<RefCell<AppState>>, window: &adw::ApplicationWindow) {
    // Page entry: 1-based and clamped.
    state.borrow_mut().pdf_go_to_page_number(5);
    pump_until("the page entry jumped to page 5", || position(state).page == 4);
    state.borrow_mut().pdf_go_to_page_number(99);
    // The last page cannot reach the top edge: the view stops at the end.
    pump_until("a page past the end clamps to the last page", || {
        UI.with(|ui| {
            let adj = ui.pdf_scroll.borrow().as_ref().unwrap().vadjustment();
            adj.value() > 0.0 && (adj.upper() - adj.page_size() - adj.value()).abs() < 1.0
        })
    });
    state.borrow_mut().pdf_go_to_page_number(1);
    pump_until("back on page 1", || position(state).page == 0);

    // Zoom leaves fit-width; the label shows the scale and Fit restores it.
    let fitted = f64::from_bits(state.borrow().pdf_layout_scale_bits.get());
    assert!(!button_sensitive(|ui| ui.pdf_fit_button.borrow().clone()));
    state.borrow_mut().pdf_zoom(2.0);
    settle();
    let zoomed = f64::from_bits(state.borrow().pdf_layout_scale_bits.get());
    assert!((zoomed - fitted * 2.0).abs() < 1e-6, "zoom starts from the fitted scale");
    let label = UI.with(|ui| ui.pdf_zoom_label.borrow().as_ref().unwrap().text());
    assert_eq!(label.as_str(), format!("{:.0}%", zoomed * 100.0));
    assert!(button_sensitive(|ui| ui.pdf_fit_button.borrow().clone()));
    state.borrow_mut().pdf_zoom_to_fit(crate::pdf::PdfFit::Width);
    settle();
    assert_eq!(f64::from_bits(state.borrow().pdf_layout_scale_bits.get()), fitted);
    assert!(!button_sensitive(|ui| ui.pdf_fit_button.borrow().clone()));

    // Fit Page shows a whole page: no taller than the pane, no wider than
    // Fit Width, and it follows the pane's height. The two fits differ in a
    // pane shorter than the fitted page, so the pane is pinned to such a
    // height: a shown window does not resize on request under every window
    // manager, and how tall the fitted page is depends on the column's width.
    let pane = UI.with(|ui| ui.pdf_scroll.borrow().clone().unwrap());
    let scale = || f64::from_bits(state.borrow().pdf_layout_scale_bits.get());
    let fits = || 600.0 * scale() <= pane.height() as f64 && 600.0 * scale() > pane.height() as f64 - 40.0;
    let short = (600.0 * fitted * 0.6).max(170.0) as i32;
    assert!(short + 40 < pane.height(), "the pane ({} px) has room to shrink to {short} px", pane.height());
    assert!(button_sensitive(|ui| ui.pdf_fit_page_button.borrow().clone()));
    state.borrow_mut().pdf_zoom_to_fit(crate::pdf::PdfFit::Page);
    settle();
    assert!(scale() <= fitted && 600.0 * scale() <= pane.height() as f64);
    assert!(!button_sensitive(|ui| ui.pdf_fit_page_button.borrow().clone()));
    assert!(button_sensitive(|ui| ui.pdf_fit_button.borrow().clone()));
    pane.set_valign(gtk4::Align::Start);
    pane.set_size_request(-1, short);
    pump_until("Fit Page follows a shorter pane", || pane.height() == short && fits() && scale() < fitted);
    snap(window, "pdf-fit-page");
    // The window may settle on another size than before when the pin goes.
    let pinned = scale();
    pane.set_size_request(-1, -1);
    pane.set_valign(gtk4::Align::Fill);
    pump_until("Fit Page follows a taller pane", || {
        pane.height() > short + 40 && scale() > pinned && 600.0 * scale() <= pane.height() as f64
    });
    assert!(!button_sensitive(|ui| ui.pdf_fit_page_button.borrow().clone()), "still Fit Page");
    state.borrow_mut().pdf_zoom(1.15);
    settle();
    assert!(button_sensitive(|ui| ui.pdf_fit_page_button.borrow().clone()), "a zoom leaves Fit Page");
    state.borrow_mut().pdf_zoom_to_fit(crate::pdf::PdfFit::Width);
    pump_until("Fit Width again", || {
        !button_sensitive(|ui| ui.pdf_fit_button.borrow().clone()) && scale() > pinned
    });

    // Dark PDF re-renders the pages with inverted luma: white paper turns black.
    pump_until("page 1 rendered", || shown(state, 0));
    assert_eq!(corner_pixel(0)[..3], [255, 255, 255]);
    let invert = UI.with(|ui| ui.pdf_invert_button.borrow().clone().unwrap());
    invert.set_active(true);
    pump_until("page 1 re-rendered dark", || shown(state, 0) && corner_pixel(0)[..3] == [0, 0, 0]);
    snap(window, "pdf-dark");
    invert.set_active(false);
    pump_until("page 1 light again", || shown(state, 0) && corner_pixel(0)[..3] == [255, 255, 255]);
}

fn page_layouts_place_pages(state: &Rc<RefCell<AppState>>, window: &adw::ApplicationWindow) {
    use settings_feature::PDFPageLayout;
    state.borrow_mut().set_pdf_page_layout(PDFPageLayout::TwoUp);
    pump_until("two pages per row", || {
        let (a, b, c) = (page_origin(0), page_origin(1), page_origin(2));
        a.1 == b.1 && a.0 < b.0 && c.1 > a.1
    });
    pump_until("both pages of the first row rendered", || shown(state, 0) && shown(state, 1));
    snap(window, "pdf-two-up");
    // A link and row-stepping still land on their row; keep zoomed in so all
    // four two-up rows exceed the viewport height regardless of pane font metrics.
    state.borrow_mut().pdf_zoom(2.5);
    pump_until("page 1 rendered zoomed", || shown(state, 0));
    click(state, 0, 200.0, 100.0);
    pump_until("the link jumped in two-page layout", || position(state).page == 2);

    // Previous/Next move by rows; a jump to a right-hand page keeps it current.
    state.borrow_mut().pdf_go_to_page_number(1);
    pump_until("row 1", || state.borrow().pdf_page == 0);
    state.borrow_mut().pdf_next_page();
    pump_until("Next goes to the next row", || state.borrow().pdf_page == 2);
    state.borrow_mut().pdf_next_page();
    pump_until("and the one after", || state.borrow().pdf_page == 4);
    state.borrow_mut().pdf_prev_page();
    pump_until("Previous goes back a row", || state.borrow().pdf_page == 2);
    state.borrow_mut().pdf_go_to_page_number(4);
    settle();
    assert_eq!(state.borrow().pdf_page, 3, "the right-hand page stays current");
    state.borrow_mut().pdf_go_to_page_number(3);
    pump_until("page 3, the left of its row", || state.borrow().pdf_page == 2);
    state.borrow_mut().pdf_zoom_to_fit(crate::pdf::PdfFit::Width);

    state.borrow_mut().set_pdf_page_layout(PDFPageLayout::SinglePage);
    pump_until("only page 3 is on screen", || {
        UI.with(|ui| ui.pdf_page_overlays.borrow().iter().enumerate().all(|(i, o)| o.is_visible() == (i == 2)))
    });
    state.borrow_mut().pdf_next_page();
    pump_until("Next shows page 4 alone", || {
        UI.with(|ui| ui.pdf_page_overlays.borrow().iter().enumerate().all(|(i, o)| o.is_visible() == (i == 3)))
            && state.borrow().pdf_page == 3
    });
    pump_until("page 4 rendered", || shown(state, 3));
    snap(window, "pdf-single-page");

    // The wheel flips pages at a page's edges, a whole notch at a time.
    let vadj = UI.with(|ui| ui.pdf_scroll.borrow().as_ref().unwrap().vadjustment());
    let bottom = |adj: &gtk4::Adjustment| adj.upper() - adj.page_size();
    state.borrow_mut().pdf_zoom(4.0);
    pump_until("page 4 is taller than the viewport", || bottom(&vadj) > 50.0);
    vadj.set_value(0.0);
    settle();
    assert!(!state.borrow_mut().pdf_wheel_flip(1.0), "inside the page the wheel scrolls it");
    assert_eq!(state.borrow().pdf_page, 3);
    vadj.set_value(bottom(&vadj));
    assert!(state.borrow_mut().pdf_wheel_flip(0.4));
    assert!(state.borrow_mut().pdf_wheel_flip(0.4));
    assert_eq!(state.borrow().pdf_page, 3, "part of a notch does not flip yet");
    assert!(state.borrow_mut().pdf_wheel_flip(0.4));
    pump_until("the wheel past the end shows page 5 from its top", || {
        state.borrow().pdf_page == 4 && vadj.value() < 1.0 && bottom(&vadj) > 50.0
    });
    std::thread::sleep(AppState::PDF_WHEEL_FLIP_PAUSE);
    assert!(state.borrow_mut().pdf_wheel_flip(-1.0));
    pump_until("the wheel before the start shows page 4 at its end", || {
        state.borrow().pdf_page == 3 && bottom(&vadj) > 50.0 && (vadj.value() - bottom(&vadj)).abs() < 1.0
    });
    state.borrow_mut().pdf_go_to_page_number(1);
    pump_until("page 1", || state.borrow().pdf_page == 0);
    vadj.set_value(0.0);
    assert!(state.borrow_mut().pdf_wheel_flip(-1.0));
    settle();
    assert_eq!(state.borrow().pdf_page, 0, "nothing before the first page");
    state.borrow_mut().pdf_go_to_page_number(4);
    state.borrow_mut().pdf_zoom_to_fit(crate::pdf::PdfFit::Width);
    pump_until("page 4 fits the pane again", || state.borrow().pdf_page == 3 && bottom(&vadj) < 1.0);

    // A page that fits is at both edges: one spin or swipe still turns one page.
    std::thread::sleep(AppState::PDF_WHEEL_FLIP_PAUSE);
    assert!(state.borrow_mut().pdf_wheel_flip(1.0));
    assert_eq!(state.borrow().pdf_page, 4);
    assert!(state.borrow_mut().pdf_wheel_flip(3.0));
    assert_eq!(state.borrow().pdf_page, 4, "the rest of the spin is used up without another flip");
    std::thread::sleep(AppState::PDF_WHEEL_FLIP_PAUSE);
    assert!(state.borrow_mut().pdf_wheel_flip(1.0));
    assert_eq!(state.borrow().pdf_page, 5);
    state.borrow_mut().pdf_go_to_page_number(4);
    pump_until("page 4 for the next layout", || state.borrow().pdf_page == 3);

    state.borrow_mut().set_pdf_page_layout(PDFPageLayout::Continuous);
    pump_until("one page per row again", || {
        let (a, b) = (page_origin(0), page_origin(1));
        b.1 > a.1 && UI.with(|ui| ui.pdf_page_overlays.borrow().iter().all(|o| o.is_visible()))
    });
    pump_until("the current page survives the layout change", || position(state).page == 3);
}

fn find_outline_and_thumbnails(state: &Rc<RefCell<AppState>>, window: &adw::ApplicationWindow) {
    let label = || UI.with(|ui| ui.pdf_find_label.borrow().as_ref().unwrap().text().to_string());
    state.borrow_mut().pdf_go_to_page_number(4);
    pump_until("on page 4", || position(state).page == 3);
    let find = UI.with(|ui| ui.pdf_find_button.borrow().clone().unwrap());
    find.set_active(true);
    settle();
    let entry = UI.with(|ui| ui.pdf_find_entry.borrow().clone().unwrap());
    assert!(entry.is_mapped(), "the find bar opens");
    entry.set_text("BODY TEXT");
    // Case-insensitive, one hit per page; the first hit at or after the current page is selected.
    pump_until("eight hits, page 4's selected", || state.borrow().pdf_matches.len() == 8 && label() == "4 / 8");
    assert_eq!(state.borrow().pdf_match, Some(3));
    pump_until("page 4 rendered", || shown(state, 3));
    snap(window, "pdf-find");
    state.borrow_mut().pdf_find_step(true);
    assert_eq!(label(), "5 / 8");
    for _ in 0..5 {
        state.borrow_mut().pdf_find_step(false);
    }
    assert_eq!(label(), "8 / 8", "stepping back wraps around");
    pump_until("the last hit's page is on screen", || position(state).page >= 6);
    // A rebuild re-searches the new bytes without moving the reader or the selected hit.
    state.borrow_mut().pdf_go_to_page_number(1);
    pump_until("back on page 1", || position(state).page == 0);
    let old_hash = state.borrow().pdf_hash;
    {
        let mut s = state.borrow_mut();
        let mut retained = s.model.retained_pdf.clone().unwrap();
        let mut bytes = retained.pdf.to_vec();
        bytes.extend_from_slice(b"% rebuilt\n");
        retained.hash ^= 1;
        retained.pdf = bytes.into();
        s.model.retained_pdf = Some(retained);
        s.refresh_pdf_ui();
    }
    pump_until("the rebuilt document was searched", || {
        let s = state.borrow();
        s.pdf_hash != old_hash && s.pdf.is_some() && s.pdf_matches.len() == 8 && label() == "8 / 8"
    });
    settle();
    assert_eq!(position(state).page, 0, "the rebuild left the reader on page 1");
    entry.set_text("no such words");
    pump_until("no matches", || label() == tr("en", "preview.find_none"));
    find.set_active(false);
    settle();
    assert!(state.borrow().pdf_matches.is_empty() && entry.text().is_empty(), "closing clears the search");

    // Outline: three entries, nested; a click jumps and can be retraced with Back.
    let sidebar = UI.with(|ui| ui.pdf_sidebar_button.borrow().clone().unwrap());
    sidebar.set_active(true);
    let outline = UI.with(|ui| ui.pdf_outline_list.borrow().clone().unwrap());
    pump_until("the outline lists the bookmarks", || outline.row_at_index(2).is_some());
    assert_eq!(state.borrow().pdf_sidebar_outline.iter().map(|i| (i.title.as_str(), i.depth)).collect::<Vec<_>>(),
        [("Introduction", 0), ("Results", 0), ("Table 3", 1)]);
    state.borrow_mut().pdf_go_to_page_number(1);
    pump_until("on page 1", || position(state).page == 0);
    outline.row_at_index(2).unwrap().activate();
    pump_until("the outline entry jumped to page 6, 380 pt down", || {
        let p = position(state);
        p.page == 5 && (p.top - 380.0).abs() < 2.0
    });
    assert!(button_sensitive(|ui| ui.pdf_back_button.borrow().clone()));
    pump_until("page 6 rendered", || shown(state, 5));
    snap(window, "pdf-outline");

    // Thumbnails render when scrolled into view; a click goes to the page.
    let stack = UI.with(|ui| ui.pdf_sidebar_stack.borrow().clone().unwrap());
    stack.set_visible_child_name("thumbnails");
    pump_until("the first thumbnails rendered", || {
        UI.with(|ui| ui.pdf_thumb_pictures.borrow().first().is_some_and(|p| p.paintable().is_some()))
    });
    let thumb = UI.with(|ui| ui.pdf_thumb_pictures.borrow()[1].clone());
    let button = thumb.parent().and_then(|content| content.parent()).and_then(|b| b.downcast::<gtk4::Button>().ok()).unwrap();
    button.emit_clicked();
    pump_until("the thumbnail went to page 2", || position(state).page == 1);
    snap(window, "pdf-thumbnails");
    // Thumbnail renders never displace the main pages' renders of the same page.
    let invert = UI.with(|ui| ui.pdf_invert_button.borrow().clone().unwrap());
    invert.set_active(true);
    pump_until("main page 2 re-rendered dark beside the thumbnails", || shown(state, 1) && corner_pixel(1)[..3] == [0, 0, 0]);
    invert.set_active(false);
    pump_until("light again", || shown(state, 1) && corner_pixel(1)[..3] == [255, 255, 255]);
    sidebar.set_active(false);
    settle();
}

/// Pages whose widget is not where the viewer's layout puts it.
fn misplaced_pages(state: &Rc<RefCell<AppState>>) -> Vec<usize> {
    let spans = state.borrow().pdf_spans().expect("a laid-out document");
    let overlays = UI.with(|ui| ui.pdf_page_overlays.borrow().clone());
    (0..spans.len())
        .filter(|&page| overlays[page].is_visible())
        .filter(|&page| {
            let (_, y) = page_origin(page);
            (y as f64 - spans[page].y).abs() > 1.0 || (overlays[page].height() as f64 - spans[page].height).abs() > 1.0
        })
        .collect()
}

/// After a zoom out no page keeps a raster that makes its widget larger
/// than the layout, so the page shown is the page the viewer goes by.
fn zoom_out_keeps_the_pages_where_the_layout_puts_them(state: &Rc<RefCell<AppState>>) {
    use settings_feature::PDFPageLayout;
    for layout in [PDFPageLayout::Continuous, PDFPageLayout::SinglePage] {
        state.borrow_mut().set_pdf_page_layout(layout);
        state.borrow_mut().pdf_zoom_to_fit(crate::pdf::PdfFit::Width);
        state.borrow_mut().pdf_zoom(1.15_f64.powi(3));
        // Read on page by page, so the pages around keep their rasters.
        for page in 0..6 {
            state.borrow_mut().pdf_go_to_page_number(page + 1);
            pump_until("the page rendered zoomed in", || shown(state, page));
        }
        for (label, change) in [
            ("one step out", Box::new(|s: &mut AppState| s.pdf_zoom(1.0 / 1.15)) as Box<dyn Fn(&mut AppState)>),
            ("two more steps out", Box::new(|s: &mut AppState| s.pdf_zoom(1.0 / 1.15 / 1.15))),
            ("Fit Width", Box::new(|s: &mut AppState| s.pdf_zoom_to_fit(crate::pdf::PdfFit::Width))),
        ] {
            change(&mut state.borrow_mut());
            settle();
            assert_eq!(misplaced_pages(state), Vec::<usize>::new(), "{layout:?}, {label}");
        }
        // A page jump lands on the page it names.
        state.borrow_mut().pdf_zoom(1.15_f64.powi(3));
        state.borrow_mut().pdf_go_to_page_number(6);
        pump_until("page 6 rendered", || shown(state, 5));
        state.borrow_mut().pdf_zoom(1.0 / 1.15);
        state.borrow_mut().pdf_go_to_page_number(5);
        settle();
        assert_eq!(misplaced_pages(state), Vec::<usize>::new(), "{layout:?}, after a jump");
        assert_eq!(position(state).page, 4);
        if layout == PDFPageLayout::Continuous {
            let top = || UI.with(|ui| ui.pdf_scroll.borrow().as_ref().unwrap().vadjustment().value());
            assert!((page_origin(4).1 as f64 - top()).abs() < 1.0, "page 5 is at the top of the view");
            // A link lands where it points: page 3, 200 pt down.
            state.borrow_mut().pdf_go_to_page_number(1);
            pump_until("page 1 rendered", || shown(state, 0));
            click(state, 0, 200.0, 100.0);
            pump_until("the link jumped", || position(state).page == 2);
            let scale = f64::from_bits(state.borrow().pdf_layout_scale_bits.get());
            assert!((page_origin(2).1 as f64 + 200.0 * scale - top()).abs() < 2.0, "the link target is at the top of the view");
        }
    }
    state.borrow_mut().set_pdf_page_layout(PDFPageLayout::Continuous);
    state.borrow_mut().pdf_zoom_to_fit(crate::pdf::PdfFit::Width);
}

/// The retained PDF becomes `bytes`, as after a build.
fn show_rebuilt(state: &Rc<RefCell<AppState>>, bytes: Vec<u8>) {
    let pages = crate::pdf::PdfDocument::from_data(&bytes).unwrap().page_count();
    {
        let mut s = state.borrow_mut();
        let mut retained = s.model.retained_pdf.clone().unwrap();
        retained.hash = crate::model::pdf_identity(&bytes);
        retained.pdf = bytes.into();
        s.model.retained_pdf = Some(retained);
        s.refresh_pdf_ui();
    }
    pump_until("the rebuilt document is laid out", || {
        let s = state.borrow();
        s.pdf.as_ref().is_some_and(|d| d.page_count() == pages) && s.pdf_layout_pages.get() == pages
    });
    settle();
}

/// A rebuild that adds or drops a page keeps the reader's place inside the
/// page.
fn rebuild_with_another_page_count_keeps_the_place_in_the_page(state: &Rc<RefCell<AppState>>) {
    state.borrow_mut().pdf_zoom(3.0);
    for pages in [9, 7, 8] {
        state.borrow_mut().scroll_pdf_to_position(crate::pdf::PdfPosition { page: 2, top: 300.0 });
        pump_until("page 3, 300 pt down", || {
            let p = position(state);
            p.page == 2 && (p.top - 300.0).abs() < 2.0
        });
        show_rebuilt(state, linked_pdf(pages));
        let p = position(state);
        assert!(p.page == 2 && (p.top - 300.0).abs() < 2.0, "{pages} pages: page {} at {:.0} pt", p.page + 1, p.top);
    }
    state.borrow_mut().pdf_zoom_to_fit(crate::pdf::PdfFit::Width);
}

/// With no PDF the sidebar and the find bar go with the pages and drop the
/// old document's outline, thumbnails and hits; the next PDF brings them back.
fn no_pdf_hides_and_empties_the_sidebar_and_find_bar(state: &Rc<RefCell<AppState>>) {
    let sidebar = UI.with(|ui| ui.pdf_sidebar.borrow().clone().unwrap());
    let find_bar = UI.with(|ui| ui.pdf_find_bar.borrow().clone().unwrap());
    let outline = UI.with(|ui| ui.pdf_outline_list.borrow().clone().unwrap());
    UI.with(|ui| ui.pdf_sidebar_button.borrow().clone().unwrap()).set_active(true);
    UI.with(|ui| ui.pdf_find_button.borrow().clone().unwrap()).set_active(true);
    UI.with(|ui| ui.pdf_find_entry.borrow().clone().unwrap()).set_text("body text");
    pump_until("outline and hits", || outline.row_at_index(2).is_some() && state.borrow().pdf_matches.len() == 8);
    let retained = state.borrow_mut().model.retained_pdf.take();
    state.borrow_mut().refresh_pdf_ui();
    settle();
    assert!(!sidebar.is_mapped() && !find_bar.is_mapped(), "the sidebar and the find bar hide with the pages");
    assert!(outline.row_at_index(0).is_none(), "the outline is emptied");
    assert!(UI.with(|ui| ui.pdf_thumb_pictures.borrow().is_empty()), "the thumbnails are emptied");
    assert!(state.borrow().pdf_matches.is_empty(), "the hits are dropped");

    state.borrow_mut().model.retained_pdf = retained;
    state.borrow_mut().refresh_pdf_ui();
    pump_until("both come back with the next PDF", || {
        sidebar.is_mapped() && find_bar.is_mapped() && outline.row_at_index(2).is_some() && state.borrow().pdf_matches.len() == 8
    });
    UI.with(|ui| ui.pdf_find_button.borrow().clone().unwrap()).set_active(false);
    UI.with(|ui| ui.pdf_sidebar_button.borrow().clone().unwrap()).set_active(false);
    settle();
}

#[test]
#[ignore = "requires a GTK display (use xvfb-run)"]
fn pdf_viewer_scenarios() {
    let _guard = crate::TEST_ENV_LOCK.lock().unwrap();
    let root = std::env::temp_dir().join(format!("pitex-pdf-viewer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (name, dir) in [("XDG_CONFIG_HOME", "config"), ("XDG_DATA_HOME", "data"), ("XDG_CACHE_HOME", "cache"), ("PI_CODING_AGENT_DIR", "pi")] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::env::set_var(name, root.join(dir));
    }
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let main = project.join("main.tex");
    std::fs::write(&main, "\\documentclass{article}\n\\begin{document}\nHello.\n\\end{document}\n").unwrap();
    std::fs::write(project.join("main.pdf"), linked_pdf(8)).unwrap();

    adw::init().unwrap();
    let app = adw::Application::builder().application_id("app.pitex.PdfViewerTest").build();
    app.register(None::<&gio::Cancellable>).unwrap();
    build_window(&app, "pdf-viewer-test");
    let state = STATE.with(|slot| slot.borrow().as_ref().unwrap().clone());
    let window = UI.with(|ui| ui.window.borrow().as_ref().unwrap().clone());
    {
        let mut s = state.borrow_mut();
        s.store.set_live_compile_enabled(false);
        s.store.set_auto_install_updates(false);
        s.model.bottom_panel_visible = false;
    }
    window.set_default_size(1400, 900);
    window.present();
    state.borrow_mut().open_selected(main);
    pump_until("project open with its PDF on screen", || {
        matches!(state.borrow().model.phase, WorkspacePhase::Ready) && shown(&state, 0)
    });
    // A narrow column: a page is lower than the view, so several show at once.
    UI.with(|ui| ui.inner_paned.borrow().as_ref().unwrap().set_position(i32::MAX));
    settle();

    links_jump_and_history_retraces(&state, &window);
    detach_moves_the_preview_into_its_own_window(&state, &window);
    view_controls_jump_zoom_fit_and_invert(&state, &window);
    page_layouts_place_pages(&state, &window);
    find_outline_and_thumbnails(&state, &window);
    zoom_out_keeps_the_pages_where_the_layout_puts_them(&state);
    rebuild_with_another_page_count_keeps_the_place_in_the_page(&state);
    no_pdf_hides_and_empties_the_sidebar_and_find_bar(&state);

    window.close();
    let _ = std::fs::remove_dir_all(&root);
}
