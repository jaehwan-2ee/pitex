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
    /// already exists nothing is written.
    pub fn create_project(&self, folder: &Path) -> io::Result<PathBuf> {
        if let Some((path, _)) = self.files.iter().find(|(path, _)| folder.join(path).exists()) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} already exists", folder.join(path).display()),
            ));
        }
        for (path, text) in self.files {
            write_new(&folder.join(path), text)?;
        }
        Ok(folder.join(self.files[0].0))
    }

    /// File → New Document → From Template: `main.tex` becomes the next
    /// free `untitled.tex` under `root`; each companion is written only
    /// when the project lacks it. Returns the written files, main first.
    pub fn add_document(&self, root: &Path) -> io::Result<Vec<PathBuf>> {
        let main = untitled_path(root, "tex");
        write_new(&main, self.files[0].1)?;
        let mut written = vec![main];
        for (path, text) in &self.files[1..] {
            let url = root.join(path);
            if !url.exists() {
                write_new(&url, text)?;
                written.push(url);
            }
        }
        Ok(written)
    }
}

/// `untitled.<ext>`, then `untitled-2.<ext>`… — the first free name.
pub fn untitled_path(root: &Path, ext: &str) -> PathBuf {
    let mut index = 1;
    let mut url = root.join(format!("untitled.{ext}"));
    while url.exists() {
        index += 1;
        url = root.join(format!("untitled-{index}.{ext}"));
    }
    url
}

fn write_new(path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(text.as_bytes())
}
