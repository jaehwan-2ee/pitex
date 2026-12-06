//! PDF preview idle frame-clock wakeups, scroll-time texture memory bound,
//! resize refit, and scroll-back rendering through the real preview pane.
use super::*;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
fn rss_kb() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse::<usize>().unwrap()
}

fn pump(duration: Duration) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn drain() {
    let context = glib::MainContext::default();
    while context.pending() {
        context.iteration(false);
    }
}

fn make_pdf(pages: usize) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = vec![0usize, 0usize, 0usize];
    let mut push_obj = |body: &[u8]| -> usize {
        let id = offsets.len();
        offsets.push(out.len());
        out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
        id
    };
    let font_id = push_obj(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let mut page_ids = Vec::with_capacity(pages);
    for i in 0..pages {
        let stream = format!(
            "BT /F1 14 Tf 72 720 Td (Pitex PDF Perf Page {} - verification line.) Tj ET",
            i + 1
        );
        let content_obj = format!("<< /Length {} >>\nstream\n{}\nendstream", stream.len(), stream);
        let content_id = push_obj(content_obj.as_bytes());
        let page_obj = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {content_id} 0 R >>"
        );
        page_ids.push(push_obj(page_obj.as_bytes()));
    }
    let kids: String = page_ids.iter().map(|id| format!("{id} 0 R")).collect::<Vec<_>>().join(" ");
    offsets[1] = out.len();
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    offsets[2] = out.len();
    out.extend_from_slice(format!("2 0 obj\n<< /Type /Pages /Kids [{kids}] /Count {pages} >>\nendobj\n").as_bytes());
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes());
    out
}

fn wait_for_page(
    state: &Rc<RefCell<AppState>>,
    rx: &std::sync::mpsc::Receiver<crate::model::WorkspaceMessage>,
    page: usize,
) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        while let Ok(msg) = rx.try_recv() {
            state.borrow_mut().dispatch(msg);
        }
        drain();
        if state.borrow().pdf_page_is_shown(page) {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("page {page} never finished rendering");
}

#[test]
#[ignore = "requires a GTK display"]
fn pdf_preview_idle_stops_frame_clock_and_scrolling_bounds_memory() {
    adw::init().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let state = Rc::new(RefCell::new(AppState::new(
        SettingsStore::new(Preferences::default()),
        tx,
        "pdf-perf".into(),
    )));
    STATE.with(|s| *s.borrow_mut() = Some(state.clone()));
    let preview = UI.with(|ui| crate::panes::build_preview_pane(&state, ui));
    let window = gtk4::Window::builder()
        .default_width(900)
        .default_height(900)
        .child(&preview)
        .build();
    window.present();
    pump(Duration::from_millis(400));

    let pdf_bytes: std::sync::Arc<[u8]> = make_pdf(120).into();
    state.borrow_mut().model.retained_pdf = Some(crate::model::RetainedPdf {
        artifact: "main.pdf".into(),
        source: "main.tex".into(),
        hash: 77,
        pdf: pdf_bytes,
    });
    state.borrow_mut().refresh_pdf_ui();
    wait_for_page(&state, &rx, 0);
    // Let initial layout settle.
    pump(Duration::from_millis(400));
    while let Ok(msg) = rx.try_recv() {
        state.borrow_mut().dispatch(msg);
    }
    drain();

    // 1. Idle check: with no interaction, the frame clock must not keep ticking.
    let ticks = Rc::new(std::cell::Cell::new(0usize));
    let fc = preview.frame_clock().expect("mapped preview has a frame clock");
    let handler = fc.connect_update({
        let ticks = ticks.clone();
        move |_| ticks.set(ticks.get() + 1)
    });
    pump(Duration::from_millis(1500));
    fc.disconnect(handler);
    let idle_ticks = ticks.get();
    println!("pdf idle 1.5s: frame_clock_ticks={idle_ticks}");
    assert!(idle_ticks <= 2, "idle PDF preview kept the frame clock ticking ({idle_ticks} ticks in 1.5s)");

    // 2. Resize parity: auto-fit rescales when the window widens.
    let before_scale = state.borrow().pdf_scale;
    assert!(state.borrow().pdf_auto_fit.is_some());
    window.set_default_size(1350, 900);
    pump(Duration::from_millis(400));
    while let Ok(msg) = rx.try_recv() {
        state.borrow_mut().dispatch(msg);
    }
    drain();
    let after_scale = state.borrow().pdf_scale;
    assert!(after_scale > before_scale + 0.1, "auto-fit did not rescale on resize: {before_scale} -> {after_scale}");

    // 3. Scroll-anchor parity: jump to page 60 settles at page 60.
    state.borrow_mut().scroll_pdf_to_page(60);
    pump(Duration::from_millis(300));
    wait_for_page(&state, &rx, 60);
    assert_eq!(state.borrow().pdf_page, 60);

    // 4. Memory bound: scroll through 40 pages at 2.5x zoom; off-screen page
    // textures are evicted instead of accumulating indefinitely.
    let cur = state.borrow().pdf_scale;
    state.borrow_mut().pdf_zoom(2.5 / cur);
    pump(Duration::from_millis(300));
    while let Ok(msg) = rx.try_recv() {
        state.borrow_mut().dispatch(msg);
    }
    drain();
    let spans = state.borrow().pdf_spans().unwrap();
    #[cfg(target_os = "linux")]
    let rss_before = rss_kb();
    for p in (0..40).step_by(2) {
        UI.with(|ui| {
            if let Some(scroll) = ui.pdf_scroll.borrow().as_ref() {
                scroll.vadjustment().set_value(spans[p].y);
            }
        });
        wait_for_page(&state, &rx, p);
    }
    let pinned = UI.with(|ui| {
        ui.pdf_page_pictures
            .borrow()
            .iter()
            .filter(|p| p.paintable().is_some())
            .count()
    });
    #[cfg(target_os = "linux")]
    {
        let rss_after = rss_kb();
        let delta_mb = (rss_after.saturating_sub(rss_before)) as f64 / 1024.0;
        println!("pdf scroll 40 pages @ 2.5x: rss_delta={delta_mb:.1} MB pinned_paintables={pinned}/120");
        assert!(delta_mb < 160.0, "PDF RSS grew {delta_mb:.1} MB while scrolling 40 pages");
    }
    assert!(pinned <= 12, "too many PDF page textures kept pinned off-screen: {pinned}/120");

    // 4b. Burst scroll: rapid scroll without waiting must drop stale in-flight
    // renders rather than pinning off-screen pages when they finish.
    for p in (40..80).step_by(2) {
        UI.with(|ui| {
            if let Some(scroll) = ui.pdf_scroll.borrow().as_ref() {
                scroll.vadjustment().set_value(spans[p].y);
            }
        });
    }
    wait_for_page(&state, &rx, 78);
    pump(Duration::from_millis(250));
    while let Ok(msg) = rx.try_recv() {
        state.borrow_mut().dispatch(msg);
    }
    drain();
    let burst_pinned = UI.with(|ui| {
        ui.pdf_page_pictures
            .borrow()
            .iter()
            .filter(|p| p.paintable().is_some())
            .count()
    });
    println!("pdf burst scroll 40..80 @ 2.5x: pinned_paintables={burst_pinned}/120");
    assert!(burst_pinned <= 12, "rapid burst scroll pinned stale off-screen textures: {burst_pinned}/120");

    // 5. Scroll-back parity: jumping back to an evicted page re-renders it.
    state.borrow_mut().scroll_pdf_to_page(0);
    pump(Duration::from_millis(300));
    wait_for_page(&state, &rx, 0);
    let page0_shown = UI.with(|ui| ui.pdf_page_pictures.borrow()[0].paintable().is_some());
    assert!(page0_shown, "evicted page 0 did not re-render when scrolled back into view");

    window.close();
    STATE.with(|s| s.borrow_mut().take());
}
