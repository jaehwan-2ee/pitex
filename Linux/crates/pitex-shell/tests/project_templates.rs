//! Built-in document/project templates — the registry ships exactly the
//! files under `Mac/Resources/Templates/<id>/` (the Mac bundle's copy),
//! New Project from Template writes them all and never overwrites, and
//! New Document → From Template adds the main file as the next untitled
//! .tex plus only the companions the project lacks.

use gtk4::prelude::*;
use pitex_shell::app_ui::{new_document_submenu, template_submenu};
use pitex_shell::l10n::tr;
use pitex_shell::model::{WorkspaceMessage, WorkspaceModel};
use pitex_shell::templates::{ProjectTemplate, TEMPLATES};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pitex-shell-template-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn template(id: &str) -> &'static ProjectTemplate {
    TEMPLATES.iter().find(|t| t.id == id).expect("built-in template")
}

/// Every file below `dir` as relative path → contents.
fn tree(dir: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                out.insert(rel, std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

#[test]
fn registry_matches_the_shared_template_folders() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Mac/Resources/Templates");
    let ids: Vec<&str> = TEMPLATES.iter().map(|t| t.id).collect();
    assert_eq!(ids, ["article", "ieee", "acm", "beamer", "thesis"]);
    let mut on_disk: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    on_disk.sort();
    let mut sorted_ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
    sorted_ids.sort();
    assert_eq!(on_disk, sorted_ids, "every template folder is registered");

    for template in &TEMPLATES {
        let listed: BTreeMap<String, String> = template
            .files
            .iter()
            .map(|(path, text)| (path.to_string(), text.to_string()))
            .collect();
        assert_eq!(listed, tree(&root.join(template.id)), "{}: files drifted from disk", template.id);
        assert_eq!(template.files[0].0, "main.tex", "{}: main.tex comes first", template.id);
        let main = template.files[0].1;
        assert!(main.contains("\\documentclass"), "{}: no \\documentclass", template.id);
        assert!(main.contains("\\begin{document}"), "{}: no \\begin{{document}}", template.id);
        assert!(main.contains("\\end{document}"), "{}: no \\end{{document}}", template.id);
        // A template that cites ships the bibliography it cites.
        if main.contains("\\bibliography{refs}") {
            assert!(listed.contains_key("refs.bib"), "{}: cites refs.bib without shipping it", template.id);
        }
    }
}

#[test]
fn template_labels_are_localized_and_distinct() {
    for lang in ["en", "ko", "ja", "vi", "es", "ru", "zh-Hans"] {
        let labels: Vec<String> = TEMPLATES.iter().map(|t| tr(lang, t.label_key)).collect();
        for (label, template) in labels.iter().zip(TEMPLATES.iter()) {
            assert_ne!(label, template.label_key, "{lang}: {} unlocalized", template.id);
        }
        let distinct: std::collections::BTreeSet<_> = labels.iter().collect();
        assert_eq!(distinct.len(), labels.len(), "{lang}: {labels:?}");
        for key in ["command.new_from_template", "command.new_project_from_template"] {
            assert_ne!(tr(lang, key), key, "{lang}: {key} unlocalized");
        }
    }
}

#[test]
fn create_project_writes_every_file_and_never_overwrites() {
    let dir = TempDir::new("project");
    let folder = dir.0.join("paper");
    let thesis = template("thesis");
    let main = thesis.create_project(&folder).expect("new folder");
    assert_eq!(main, folder.join("main.tex"));
    let expected: BTreeMap<String, String> =
        thesis.files.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect();
    assert_eq!(tree(&folder), expected);

    // A second run into the same folder refuses and leaves edits alone.
    std::fs::write(folder.join("refs.bib"), "% mine\n").unwrap();
    let err = thesis.create_project(&folder).expect_err("must refuse");
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_to_string(folder.join("refs.bib")).unwrap(), "% mine\n");

    // One conflicting file blocks the whole write — nothing else appears.
    let partial = dir.0.join("partial");
    std::fs::create_dir_all(&partial).unwrap();
    std::fs::write(partial.join("main.tex"), "keep\n").unwrap();
    assert!(template("ieee").create_project(&partial).is_err());
    assert_eq!(tree(&partial), BTreeMap::from([("main.tex".into(), "keep\n".into())]));

    // An existing empty folder (a save panel's "replace") is fine.
    let empty = dir.0.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    assert_eq!(template("beamer").create_project(&empty).unwrap(), empty.join("main.tex"));
}

#[test]
fn document_from_template_adds_untitled_main_and_missing_companions() {
    let dir = TempDir::new("document");
    let root = dir.0.clone();
    std::fs::write(root.join("main.tex"), "\\documentclass{article}\n\\begin{document}\n\\end{document}\n").unwrap();
    std::fs::write(root.join("untitled.tex"), "existing\n").unwrap();
    std::fs::write(root.join("refs.bib"), "% my references\n").unwrap();
    let mut model = WorkspaceModel::new();
    model.project_url = Some(root.clone());
    model.project_files = vec![root.join("main.tex")];

    let (tx, rx) = std::sync::mpsc::channel();
    model.create_document_from_template(template("thesis"), tx);
    let activated = match rx.recv_timeout(Duration::from_secs(10)).expect("activation") {
        WorkspaceMessage::ActivateFinished { generation, root, result: Ok(activated) } => {
            let url = activated.url.clone();
            assert!(model.finish_activate(generation, root, Ok(activated)).is_some());
            url
        }
        other => panic!("expected ActivateFinished(Ok), got {other:?}"),
    };

    let thesis = template("thesis");
    assert_eq!(activated, root.join("untitled-2.tex"));
    assert_eq!(std::fs::read_to_string(&activated).unwrap(), thesis.files[0].1);
    // Existing files are untouched; missing companions are written.
    assert_eq!(std::fs::read_to_string(root.join("untitled.tex")).unwrap(), "existing\n");
    assert_eq!(std::fs::read_to_string(root.join("refs.bib")).unwrap(), "% my references\n");
    for chapter in ["chapters/introduction.tex", "chapters/conclusion.tex"] {
        let text = thesis.files.iter().find(|(p, _)| *p == chapter).unwrap().1;
        assert_eq!(std::fs::read_to_string(root.join(chapter)).unwrap(), text);
        assert!(model.project_files.contains(&root.join(chapter)), "{chapter} listed");
    }
    assert!(!root.join("main.pdf").exists() && !root.join("untitled-2").exists());
    assert!(model.project_files.contains(&activated));
}

#[test]
fn new_document_menu_offers_every_template() {
    let menu = new_document_submenu("en");
    let link = menu
        .item_link(3, "submenu")
        .expect("From Template submenu after the three formats");
    assert_eq!(
        menu.item_attribute_value(3, "label", None).and_then(|v| v.get::<String>()).as_deref(),
        Some(tr("en", "command.new_from_template").as_str())
    );
    let actions = |menu: &gtk4::gio::MenuModel| -> Vec<(String, String)> {
        (0..menu.n_items())
            .map(|i| {
                let action = menu.item_attribute_value(i, "action", None).and_then(|v| v.get::<String>());
                let target = menu.item_attribute_value(i, "target", None).and_then(|v| v.get::<String>());
                (action.unwrap_or_default(), target.unwrap_or_default())
            })
            .collect()
    };
    let expected = |action: &str| -> Vec<(String, String)> {
        TEMPLATES.iter().map(|t| (action.to_string(), t.id.to_string())).collect()
    };
    assert_eq!(actions(&link), expected("win.newtemplate"));
    assert_eq!(actions(template_submenu("en", "win.newproject").upcast_ref()), expected("win.newproject"));
}

#[cfg(unix)]
#[test]
fn template_rejects_symlinked_parent_outside_project() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("symlink-parent");
    let shared = dir.0.join("shared");
    std::fs::create_dir_all(&shared).unwrap();

    // add_document must not write companion files into a redirected directory outside root.
    let project_add = dir.0.join("project-add");
    std::fs::create_dir_all(&project_add).unwrap();
    symlink(&shared, project_add.join("chapters")).unwrap();
    assert!(template("thesis").add_document(&project_add).is_err());
    assert!(std::fs::read_dir(&shared).unwrap().next().is_none(), "shared dir must stay empty");
    assert!(!project_add.join("untitled.tex").exists(), "untitled.tex must not be left behind");

    // create_project must also reject a redirected parent outside folder.
    let project_create = dir.0.join("project-create");
    std::fs::create_dir_all(&project_create).unwrap();
    symlink(&shared, project_create.join("chapters")).unwrap();
    assert!(template("thesis").create_project(&project_create).is_err());
    assert!(std::fs::read_dir(&shared).unwrap().next().is_none(), "shared dir must stay empty");
    assert!(!project_create.join("main.tex").exists(), "main.tex must not be left behind");
}

#[test]
fn failed_create_project_leaves_no_partial_files() {
    let dir = TempDir::new("partial-rollback");
    let folder = dir.0.join("obstructed");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("chapters"), "ordinary file\n").unwrap();

    assert!(template("thesis").create_project(&folder).is_err());
    assert!(!folder.join("main.tex").exists(), "main.tex must not be left behind");
    assert_eq!(std::fs::read_to_string(folder.join("chapters")).unwrap(), "ordinary file\n");

    // Removing the obstruction allows a clean retry without main.tex blocking it.
    std::fs::remove_file(folder.join("chapters")).unwrap();
    assert_eq!(template("thesis").create_project(&folder).unwrap(), folder.join("main.tex"));
}

#[test]
fn create_project_rolls_back_created_files_and_dirs_on_midway_error() {
    let dir = TempDir::new("midway-rollback-portable");
    let folder = dir.0.join("fresh");
    // Second "main.tex" collides with the first via create_new(true), forcing
    // a midway write failure even as root or on Windows.
    let colliding = ProjectTemplate {
        id: "colliding",
        label_key: "template.article",
        files: &[
            ("main.tex", "first\n"),
            ("chapters/intro.tex", "chapter\n"),
            ("main.tex", "duplicate\n"),
        ],
    };
    assert!(colliding.create_project(&folder).is_err());
    assert!(!folder.exists(), "rollback must remove newly created files and directories");
}

#[cfg(unix)]
#[test]
fn create_project_rolls_back_created_files_on_midway_write_error() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("midway-rollback");
    let folder = dir.0.join("readonly-subdir");
    let chapters = folder.join("chapters");
    std::fs::create_dir_all(&chapters).unwrap();
    std::fs::set_permissions(&chapters, std::fs::Permissions::from_mode(0o500)).unwrap();
    // Containers running as root ignore 0500 directory permissions.
    let probe = chapters.join(".write-probe");
    if std::fs::write(&probe, b"").is_ok() {
        let _ = std::fs::remove_file(&probe);
        std::fs::set_permissions(&chapters, std::fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }

    let result = template("thesis").create_project(&folder);
    // Restore permissions before asserting so TempDir cleanup succeeds even on failure.
    std::fs::set_permissions(&chapters, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert!(result.is_err());
    assert!(!folder.join("main.tex").exists(), "main.tex must be rolled back on failure");
    assert!(!folder.join("refs.bib").exists(), "refs.bib must not remain on failure");
}
