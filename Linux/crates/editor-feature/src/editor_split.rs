//! Split-editor state machine; mirrors `Packages/TexApp/Sources/EditorFeature/EditorSplit.swift`.
//!
//! The focused pane always shows the workspace's active document; `EditorSplit`
//! tracks the passive pane's path and which side currently has focus.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorSplit {
    /// Document shown in the passive pane (may equal the active document).
    pub other: PathBuf,
    /// True when the focused pane is on the right-hand side.
    pub focus_right: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitActivation {
    /// Already focused.
    None,
    /// Shown in the passive pane: focus moves there.
    Swap,
    /// The focused pane opens it; the passive pane is unchanged.
    Load,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitClosing {
    /// Neither pane shows the document.
    Keep,
    /// The split ends; the focused pane stays as it is.
    DropPassive,
    /// The split ends; the passive pane becomes the focused one.
    PromotePassive,
}

impl EditorSplit {
    pub fn new(other: PathBuf, focus_right: bool) -> Self {
        Self { other, focus_right }
    }

    /// Split Editor: opens the focused document in a right-hand pane, focus
    /// staying left, or closes the passive pane.
    pub fn toggled(split: Option<&Self>, active: Option<&Path>) -> Option<Self> {
        if split.is_some() {
            return None;
        }
        active.map(|path| Self::new(path.to_path_buf(), false))
    }

    /// Focus moves to the passive pane, which keeps its document; the
    /// document focused until now becomes the passive one.
    pub fn swapped(&self, active: &Path) -> Self {
        Self {
            other: active.to_path_buf(),
            focus_right: !self.focus_right,
        }
    }

    /// Vim `:q!` in one of two panes on the same document ends that pane
    /// only, as Vim closes a window: the other still shows the text.
    pub fn shows_twice(&self, active: &Path) -> bool {
        self.other.as_path() == active
    }

    /// Tab clicks, outline and issue jumps, and inverse SyncTeX all activate a path.
    pub fn activation(path: &Path, active: Option<&Path>, split: Option<&Self>) -> SplitActivation {
        if active == Some(path) {
            return SplitActivation::None;
        }
        if active.is_some() && split.is_some_and(|s| s.other.as_path() == path) {
            SplitActivation::Swap
        } else {
            SplitActivation::Load
        }
    }

    /// Closing a document closes every pane that shows it.
    pub fn closing(path: &Path, active: Option<&Path>, split: Option<&Self>) -> SplitClosing {
        let Some(split) = split else {
            return SplitClosing::Keep;
        };
        if split.other.as_path() == path {
            return SplitClosing::DropPassive;
        }
        if active == Some(path) {
            SplitClosing::PromotePassive
        } else {
            SplitClosing::Keep
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_opens_focused_document_on_right_and_closes_again() {
        let a = PathBuf::from("/p/a.tex");
        assert_eq!(EditorSplit::toggled(None, None), None);
        let opened = EditorSplit::toggled(None, Some(&a)).unwrap();
        assert_eq!(opened, EditorSplit::new(a.clone(), false));
        assert_eq!(EditorSplit::toggled(Some(&opened), Some(&a)), None);
    }

    #[test]
    fn swapping_moves_focus_and_leaves_old_document_passive() {
        let a = PathBuf::from("/p/a.tex");
        let b = PathBuf::from("/p/b.tex");
        let split = EditorSplit::new(b, false);
        let swapped = split.swapped(&a);
        assert_eq!(swapped, EditorSplit::new(a, true));
    }

    #[test]
    fn activating_a_path() {
        let a = PathBuf::from("/p/a.tex");
        let b = PathBuf::from("/p/b.tex");
        let c = PathBuf::from("/p/c.tex");
        let split = EditorSplit::new(b.clone(), false);
        assert_eq!(EditorSplit::activation(&a, Some(&a), Some(&split)), SplitActivation::None);
        assert_eq!(EditorSplit::activation(&b, Some(&a), Some(&split)), SplitActivation::Swap);
        assert_eq!(EditorSplit::activation(&c, Some(&a), Some(&split)), SplitActivation::Load);
    }

    #[test]
    fn only_a_split_on_one_document_shows_it_twice() {
        let a = PathBuf::from("/p/a.tex");
        let b = PathBuf::from("/p/b.tex");
        for focus_right in [false, true] {
            assert!(EditorSplit::new(a.clone(), focus_right).shows_twice(&a));
            assert!(!EditorSplit::new(b.clone(), focus_right).shows_twice(&a));
        }
    }

    #[test]
    fn closing_a_document_closes_every_pane_showing_it() {
        let a = PathBuf::from("/p/a.tex");
        let b = PathBuf::from("/p/b.tex");
        let c = PathBuf::from("/p/c.tex");
        let split = EditorSplit::new(b.clone(), false);
        assert_eq!(EditorSplit::closing(&c, Some(&a), Some(&split)), SplitClosing::Keep);
        assert_eq!(EditorSplit::closing(&b, Some(&a), Some(&split)), SplitClosing::DropPassive);
        assert_eq!(EditorSplit::closing(&a, Some(&a), Some(&split)), SplitClosing::PromotePassive);
        let same = EditorSplit::new(a.clone(), false);
        assert_eq!(EditorSplit::closing(&a, Some(&a), Some(&same)), SplitClosing::DropPassive);
    }
}
