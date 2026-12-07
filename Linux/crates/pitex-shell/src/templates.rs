//! Built-in document/project templates — the files under
//! `Mac/Resources/Templates/<id>/`, which the macOS bundle ships as a
//! folder resource (`ProjectTemplate` in ProjectFeature). `main.tex` is
//! each template's root document.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub struct ProjectTemplate {
    pub id: &'static str,
    /// Shared `.strings` key for the menu label.
    pub label_key: &'static str,
    /// (path relative to the template folder, contents), `main.tex` first.
    pub files: &'static [(&'static str, &'static str)],
}

macro_rules! file {
    ($id:literal, $path:literal) => {
        ($path, include_str!(concat!("../../../../Mac/Resources/Templates/", $id, "/", $path)))
    };
}

pub const TEMPLATES: [ProjectTemplate; 5] = [
    ProjectTemplate {
        id: "article",
        label_key: "template.article",
        files: &[file!("article", "main.tex"), file!("article", "refs.bib")],
    },
    ProjectTemplate {
        id: "ieee",
        label_key: "template.ieee",
        files: &[file!("ieee", "main.tex"), file!("ieee", "refs.bib")],
    },
    ProjectTemplate {
        id: "acm",
        label_key: "template.acm",
        files: &[file!("acm", "main.tex"), file!("acm", "refs.bib")],
    },
    ProjectTemplate {
        id: "beamer",
        label_key: "template.beamer",
        files: &[file!("beamer", "main.tex")],
    },
    ProjectTemplate {
        id: "thesis",
        label_key: "template.thesis",
        files: &[
            file!("thesis", "main.tex"),
            file!("thesis", "chapters/conclusion.tex"),
            file!("thesis", "chapters/introduction.tex"),
            file!("thesis", "refs.bib"),
        ],
    },
];

impl ProjectTemplate {
    pub fn named(id: &str) -> Option<&'static Self> {
        TEMPLATES.iter().find(|t| t.id == id)
    }

    /// File → New Project from Template: writes every file under `folder`
    /// (created when missing) and returns its `main.tex`. When any of them
    /// already exists, a parent escapes `folder`, or a write fails, nothing
    /// created by this attempt is left behind.
    pub fn create_project(&self, folder: &Path) -> io::Result<PathBuf> {
        let mut rollback = Rollback::default();
        if folder.exists() {
            if !folder.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is not a directory", folder.display()),
                ));
            }
            let canonical_root = std::fs::canonicalize(folder)?;
            for (path, _) in self.files {
                validate_parent_chain(folder, &canonical_root, path)?;
                let target = folder.join(path);
                if std::fs::symlink_metadata(&target).is_ok() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("{} already exists", target.display()),
                    ));
                }
            }
        }
        if let Err(err) = ensure_dir_tracked(folder, &mut rollback.dirs) {
            rollback.undo();
            return Err(err);
        }
        let canonical_root = match std::fs::canonicalize(folder) {
            Ok(root) => root,
            Err(err) => {
                rollback.undo();
                return Err(err);
            }
        };
        for (path, text) in self.files {
            if let Err(err) = write_in_root(&canonical_root, path, text, &mut rollback) {
                rollback.undo();
                return Err(err);
            }
        }
        Ok(folder.join(self.files[0].0))
    }

    /// File → New Document → From Template: `main.tex` becomes the next
    /// free `untitled.tex` under `root`; each companion is written only
    /// when the project lacks it. Returns the written files, main first.
    pub fn add_document(&self, root: &Path) -> io::Result<Vec<PathBuf>> {
        if !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} is not a directory", root.display()),
            ));
        }
        let canonical_root = std::fs::canonicalize(root)?;
        let main = untitled_path(root, "tex");
        let main_name = main
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid document name"))?;
        let mut companions: Vec<(&str, &str)> = Vec::new();
        for (path, text) in &self.files[1..] {
            validate_parent_chain(root, &canonical_root, path)?;
            if std::fs::symlink_metadata(root.join(path)).is_err() {
                companions.push((path, text));
            }
        }

        let mut rollback = Rollback::default();
        if let Err(err) = write_in_root(&canonical_root, main_name, self.files[0].1, &mut rollback) {
            rollback.undo();
            return Err(err);
        }
        let mut written = vec![main];
        for (path, text) in companions {
            if let Err(err) = write_in_root(&canonical_root, path, text, &mut rollback) {
                rollback.undo();
                return Err(err);
            }
            written.push(root.join(path));
        }
        Ok(written)
    }
}

/// `untitled.<ext>`, then `untitled-2.<ext>`… — the first free name.
pub fn untitled_path(root: &Path, ext: &str) -> PathBuf {
    let mut index = 1;
    let mut url = root.join(format!("untitled.{ext}"));
    while std::fs::symlink_metadata(&url).is_ok() {
        index += 1;
        url = root.join(format!("untitled-{index}.{ext}"));
    }
    url
}

#[derive(Default)]
struct Rollback {
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
}

impl Rollback {
    fn undo(self) {
        for file in self.files.into_iter().rev() {
            let _ = std::fs::remove_file(file);
        }
        for dir in self.dirs.into_iter().rev() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

fn ensure_dir_tracked(dir: &Path, created_dirs: &mut Vec<PathBuf>) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut cursor = dir.to_path_buf();
    while !cursor.exists() {
        missing.push(cursor.clone());
        let Some(parent) = cursor.parent() else { break };
        if parent == cursor || parent.as_os_str().is_empty() {
            break;
        }
        cursor = parent.to_path_buf();
    }
    for path in missing.into_iter().rev() {
        std::fs::create_dir(&path)?;
        created_dirs.push(path);
    }
    Ok(())
}

fn validate_parent_chain(root: &Path, canonical_root: &Path, rel_path: &str) -> io::Result<()> {
    let mut cursor = root.to_path_buf();
    let Some(parent) = Path::new(rel_path).parent() else {
        return Ok(());
    };
    for component in parent.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid template path {rel_path}"),
            ));
        };
        cursor.push(name);
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let resolved = std::fs::canonicalize(&cursor)?;
                    if !resolved.starts_with(canonical_root) || !resolved.is_dir() {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            format!("{} resolves outside the project folder", cursor.display()),
                        ));
                    }
                } else if !meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("{} is not a directory", cursor.display()),
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn write_in_root(
    canonical_root: &Path,
    rel_path: &str,
    text: &str,
    rollback: &mut Rollback,
) -> io::Result<()> {
    let rel = Path::new(rel_path);
    let mut dir = canonical_root.to_path_buf();
    if let Some(parent) = rel.parent() {
        for component in parent.components() {
            let std::path::Component::Normal(name) = component else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid template path {rel_path}"),
                ));
            };
            dir.push(name);
            match std::fs::symlink_metadata(&dir) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        let resolved = std::fs::canonicalize(&dir)?;
                        if !resolved.starts_with(canonical_root) || !resolved.is_dir() {
                            return Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                format!("{} resolves outside the project folder", dir.display()),
                            ));
                        }
                        dir = resolved;
                    } else if !meta.is_dir() {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            format!("{} is not a directory", dir.display()),
                        ));
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    std::fs::create_dir(&dir)?;
                    rollback.dirs.push(dir.clone());
                }
                Err(err) => return Err(err),
            }
        }
    }
    let file_name = rel
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid template path {rel_path}")))?;
    let target = dir.join(file_name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)?;
    rollback.files.push(target);
    file.write_all(text.as_bytes())
}
