//! Large-project open, file switching, file-tree rebuild, and bibliography
//! filtering budgets on a 300-tex / 1,800-file / 2,000-entry-bib project.
use super::*;
use std::time::{Duration, Instant};

fn drain() {
    let context = glib::MainContext::default();
    while context.pending() {
        context.iteration(false);
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn count_listbox_rows(list: &gtk4::ListBox) -> u32 {
    let mut n = 0u32;
    let mut child = list.first_child();
    while let Some(w) = child {
        if w.is::<gtk4::ListBoxRow>() {
            n += 1;
        }
        child = w.next_sibling();
    }
    n
}

fn make_project(root: &std::path::Path) -> (PathBuf, Vec<PathBuf>) {
    let chapters_dir = root.join("chapters");
    let figures_dir = root.join("figures");
    std::fs::create_dir_all(&chapters_dir).unwrap();
    std::fs::create_dir_all(&figures_dir).unwrap();

    let mut main = String::from("\\documentclass{article}\n\\begin{document}\n");
    let mut chapters = Vec::with_capacity(300);
    for i in 0..300 {
        main.push_str(&format!("\\input{{chapters/ch{i:03}}}\n"));
        let ch = chapters_dir.join(format!("ch{i:03}.tex"));
        let body = format!(
            "\\section{{Chapter {i}}}\n\\label{{sec:ch{i}}}\n\
             Paragraph for chapter {i} referencing \\ref{{sec:ch{}}} and \\cite{{ref{i:04}}}.\n\
             \\newcommand{{\\macro{i}}}[1]{{#1}}\n",
            (i + 1) % 300
        );
        std::fs::write(&ch, body).unwrap();
        chapters.push(ch);
    }
    main.push_str("\\bibliography{refs}\n\\end{document}\n");
    let main_tex = root.join("main.tex");
    std::fs::write(&main_tex, main).unwrap();

    let mut bib = String::new();
    for i in 0..2_000 {
        bib.push_str(&format!(
            "@article{{ref{i:04},\n  author = {{Author {i}}},\n  title = {{Paper Title Number {i} on Optimization}},\n  year = {{{}}}\n}}\n\n",
            2000 + (i % 26)
        ));
    }
    std::fs::write(root.join("refs.bib"), bib).unwrap();

    for i in 0..1_500 {
        let dir = figures_dir.join(format!("g{:02}", i / 100));
        if i % 100 == 0 {
            let _ = std::fs::create_dir_all(&dir);
        }
        std::fs::write(dir.join(format!("fig{i:04}.png")), b"").unwrap();
    }
    (main_tex, chapters)
}

struct Cleanup {
    root: PathBuf,
    window: Option<gtk4::Window>,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(window) = self.window.take() {
            window.close();
        }
        let _ = std::fs::remove_dir_all(&self.root);
        STATE.with(|s| s.borrow_mut().take());
    }
}

#[test]
#[ignore = "requires a GTK display"]
fn large_project_open_file_switch_and_sidebar_stay_in_budget() {
    adw::init().unwrap();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("pitex-proj-perf-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let mut cleanup = Cleanup { root: root.clone(), window: None };
    let (_main_tex, chapters) = make_project(&root);

    let (tx, rx) = std::sync::mpsc::channel();
    let state = Rc::new(RefCell::new(AppState::new(
        SettingsStore::new(Preferences::default()),
        tx,
        "project-perf".into(),
    )));
    STATE.with(|s| *s.borrow_mut() = Some(state.clone()));
    let sidebar = UI.with(|ui| build_sidebar(&state, ui));
    let window = gtk4::Window::builder()
        .default_width(360)
        .default_height(800)
        .child(&sidebar)
        .build();
    window.present();
    cleanup.window = Some(window);
    drain();

    // 1. Project open (300 .tex, 1,500 figures, 2,000-entry refs.bib).
    let open_started = Instant::now();
    state.borrow_mut().open_selected(root.clone());
    let msg = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("OpenFinished arrived");
    assert!(matches!(msg, crate::model::WorkspaceMessage::OpenFinished { .. }));
    let apply_started = Instant::now();
    state.borrow_mut().dispatch(msg);
    drain();
    let open_main_ms = apply_started.elapsed().as_secs_f64() * 1e3;
    let open_total_ms = open_started.elapsed().as_secs_f64() * 1e3;
    assert_eq!(state.borrow().model.bibliography_items.len(), 2_000, "all 2,000 bib entries must load");
    assert_eq!(state.borrow().model.project_files.len(), 1_802, "all 1,802 project files must load");
    assert_eq!(state.borrow().model.outline_items.len(), 300, "all 300 sections must populate outline");
    assert_eq!(state.borrow().model.label_items.len(), 300, "all 300 labels must populate labels");
    let open_ws_rows = UI.with(|ui| count_listbox_rows(ui.workspace_list.borrow().as_ref().unwrap()));
    let open_proj_rows = UI.with(|ui| ui.project_list.borrow().as_ref().unwrap().n_items());
    let open_bib_rows = UI.with(|ui| ui.bib_list.borrow().as_ref().unwrap().n_items());
    assert_eq!(open_bib_rows, 2_000);
    assert!(open_proj_rows > 300, "project_list must hold main.tex and its included chapters");
    // 1802 files + chapters/ + figures/ + figures/g00..g14 (15 subdirs) = 1819 rows.
    assert_eq!(open_ws_rows, 1_819);
    assert_eq!(state.borrow().workspace_visible_order.len(), 1_819);
    println!("project open (1802 files, 300 tex, 2000 bib): total={open_total_ms:.1} ms main={open_main_ms:.1} ms");

    // 2. File switching across 5 chapters (total + main-thread apply).
    let mut switch_total = Vec::new();
    let mut switch_main = Vec::new();
    for target in chapters.iter().take(5) {
        let t0 = Instant::now();
        state.borrow_mut().activate_document(target.clone());
        let msg = loop {
            let m = rx
                .recv_timeout(Duration::from_secs(15))
                .expect("ActivateFinished arrived");
            if matches!(m, crate::model::WorkspaceMessage::ActivateFinished { .. }) {
                break m;
            }
            state.borrow_mut().dispatch(m);
        };
        let t1 = Instant::now();
        state.borrow_mut().dispatch(msg);
        drain();
        switch_main.push(t1.elapsed().as_secs_f64() * 1e3);
        switch_total.push(t0.elapsed().as_secs_f64() * 1e3);
        assert_eq!(
            state.borrow().model.active_document_url.as_deref(),
            Some(target.as_path()),
            "active document must switch to target"
        );
    }
    let switch_total_med = median(switch_total.clone());
    let switch_main_med = median(switch_main.clone());
    println!(
        "file switch (5 chapters): total median={switch_total_med:.1} ms of {switch_total:.1?}, main median={switch_main_med:.1} ms of {switch_main:.1?}"
    );

    // 3. Bibliography filter refreshes over 2,000 entries with the BibTeX tab mapped.
    {
        let mut st = state.borrow_mut();
        st.model.sidebar_section = crate::model::SidebarSection::BibTeX;
        st.refresh_sidebar();
    }
    drain();
    let mut bib_ms = Vec::new();
    for query in ["Author 19", "", "Optimization", "ref05", "Author 7"] {
        let t0 = Instant::now();
        {
            let mut st = state.borrow_mut();
            st.bibliography_filter = query.to_string();
            st.refresh_sidebar();
        }
        drain();
        bib_ms.push(t0.elapsed().as_secs_f64() * 1e3);
    }
    let bib_med = median(bib_ms.clone());
    println!("bib_list filter (2000 entries): median={bib_med:.1} ms of {bib_ms:.1?}");
    {
        let mut st = state.borrow_mut();
        st.bibliography_filter = "Author 19".to_string();
        st.refresh_sidebar();
    }
    let expected_filtered = state
        .borrow()
        .model
        .bibliography_items
        .iter()
        .filter(|i| i.entry.matches("Author 19"))
        .count() as u32;
    let filtered_rows = UI.with(|ui| ui.bib_list.borrow().as_ref().unwrap().n_items());
    assert_eq!(filtered_rows, expected_filtered, "Author 19 filter row count must match BibTeXEntry::matches");
    {
        let mut st = state.borrow_mut();
        st.bibliography_filter = "zzznomatch".to_string();
        st.refresh_sidebar();
    }
    let empty_rows = UI.with(|ui| ui.bib_list.borrow().as_ref().unwrap().n_items());
    assert_eq!(empty_rows, 1, "unmatched filter shows single empty placeholder row");
    state.borrow_mut().bibliography_filter.clear();
    state.borrow_mut().refresh_sidebar();

    // 4. Directory collapse/expand + sidebar rebuild.
    let mut tree_ms = Vec::new();
    for step in 0..5 {
        let t0 = Instant::now();
        {
            let mut st = state.borrow_mut();
            st.model.toggle_project_dir("chapters");
            st.refresh_sidebar();
        }
        drain();
        tree_ms.push(t0.elapsed().as_secs_f64() * 1e3);
        let rows = UI.with(|ui| count_listbox_rows(ui.workspace_list.borrow().as_ref().unwrap()));
        if step % 2 == 0 {
            assert_eq!(rows, open_ws_rows - 300, "collapsing chapters must hide its 300 files");
        } else {
            assert_eq!(rows, open_ws_rows, "expanding chapters must restore its 300 files");
        }
    }
    let tree_med = median(tree_ms.clone());
    println!("workspace_list toggle (1802 files): median={tree_med:.1} ms of {tree_ms:.1?}");

    // 4b. Selection + folder toggle + active-row CSS parity: Ctrl+A via
    // `refresh_workspace_selection_styles` followed by `select_single` + toggle
    // must leave no stale `.pitex-ws-selected` or `.pitex-ws-focused` classes,
    // and DOM row order after re-expanding must match `workspace_visible_order`.
    {
        let mut st = state.borrow_mut();
        let all = st.workspace_visible_order.clone();
        st.workspace_selection.select_all(&all);
        st.refresh_workspace_selection_styles();
        st.workspace_selection.select_single("chapters");
        st.model.toggle_project_dir("chapters");
        st.refresh_sidebar();
    }
    drain();
    let (dom_names, selected_names, active_names) = UI.with(|ui| {
        let list = ui.workspace_list.borrow().clone().unwrap();
        let mut names = Vec::new();
        let mut selected = Vec::new();
        let mut active = Vec::new();
        let mut child = list.first_child();
        while let Some(w) = child {
            if let Some(lbr) = w.downcast_ref::<gtk4::ListBoxRow>() {
                if let Some(row) = lbr.child() {
                    if let Some(rel) = row.widget_name().strip_prefix("ws-row:") {
                        names.push(rel.to_string());
                        if row.has_css_class("pitex-ws-selected") {
                            selected.push(rel.to_string());
                        }
                        if row.has_css_class("pitex-tab-active") {
                            active.push(rel.to_string());
                        }
                    }
                }
            }
            child = w.next_sibling();
        }
        (names, selected, active)
    });
    assert_eq!(dom_names, state.borrow().workspace_visible_order, "DOM order must match workspace_visible_order after expand");
    assert_eq!(selected_names, vec!["chapters".to_string()], "no stale selection highlights may remain after Ctrl+A + folder toggle");
    assert_eq!(active_names, vec!["chapters/ch004.tex".to_string()], "active highlight must sit only on the current document");

    // 5. Cache invalidation parity: external edits to .bib and .tex are picked up on switch.
    std::thread::sleep(Duration::from_millis(15));
    let mut bib_text = std::fs::read_to_string(root.join("refs.bib")).unwrap();
    bib_text.push_str("\n@article{ref_added,\n  author = {New},\n  title = {Fresh},\n  year = {2026}\n}\n");
    std::fs::write(root.join("refs.bib"), bib_text).unwrap();
    let mut ch6 = std::fs::read_to_string(&chapters[6]).unwrap();
    ch6.push_str("\\label{sec:added_disk}\n\\newcommand{\\freshdiskmacro}[1]{#1}\n");
    std::fs::write(&chapters[6], ch6).unwrap();
    state.borrow_mut().activate_document(chapters[5].clone());
    let msg = loop {
        let m = rx
            .recv_timeout(Duration::from_secs(15))
            .expect("ActivateFinished arrived");
        if matches!(m, crate::model::WorkspaceMessage::ActivateFinished { .. }) {
            break m;
        }
        state.borrow_mut().dispatch(m);
    };
    state.borrow_mut().dispatch(msg);
    drain();
    assert_eq!(
        state.borrow().model.bibliography_items.len(),
        2_001,
        "external .bib edit must invalidate cached bibliography on file switch"
    );
    assert!(
        state.borrow().model.label_items.iter().any(|l| l.name == "sec:added_disk"),
        "external .tex edit must invalidate cached resolver snapshots on file switch"
    );
    assert!(
        state.borrow().model.project_vocabulary.commands.contains("freshdiskmacro"),
        "external .tex edit must invalidate label_scan_cache and project_vocabulary on file switch"
    );

    drop(cleanup);

    let (open_budget, switch_total_budget, switch_main_budget, bib_budget, tree_budget) =
        if cfg!(debug_assertions) {
            (3_000.0, 500.0, 350.0, 250.0, 200.0)
        } else {
            (600.0, 110.0, 85.0, 75.0, 60.0)
        };
    let k = crate::perf_budget_scale();
    let (open_budget, switch_total_budget, switch_main_budget, bib_budget, tree_budget) =
        (open_budget * k, switch_total_budget * k, switch_main_budget * k, bib_budget * k, tree_budget * k);
    assert!(open_total_ms < open_budget, "project open took {open_total_ms:.1} ms (budget {open_budget} ms)");
    assert!(switch_total_med < switch_total_budget, "file switch total took {switch_total_med:.1} ms (budget {switch_total_budget} ms)");
    assert!(switch_main_med < switch_main_budget, "file switch main took {switch_main_med:.1} ms (budget {switch_main_budget} ms)");
    assert!(bib_med < bib_budget, "bib_list filter took {bib_med:.1} ms (budget {bib_budget} ms)");
    assert!(tree_med < tree_budget, "workspace_list toggle took {tree_med:.1} ms (budget {tree_budget} ms)");
}
