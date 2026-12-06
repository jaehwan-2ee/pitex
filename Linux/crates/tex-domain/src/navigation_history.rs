//! Port of `Packages/TexCore/Sources/TexDomain/NavigationHistory.swift`.

/// Back/forward history of positions a viewer jumped away from — the PDF
/// preview's link history. A new jump drops the forward entries, like a browser.
#[derive(Debug, Clone, PartialEq)]
pub struct NavigationHistory<P> {
    back: Vec<P>,
    forward: Vec<P>,
}

impl<P> Default for NavigationHistory<P> {
    fn default() -> Self {
        Self { back: Vec::new(), forward: Vec::new() }
    }
}

impl<P: PartialEq> NavigationHistory<P> {
    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Records `current` before a jump. A repeat of the newest entry (a
    /// double-click on a link) is not stored twice.
    pub fn jump(&mut self, current: P) {
        if self.back.last() != Some(&current) {
            self.back.push(current);
        }
        self.forward.clear();
    }

    /// The position to return to; `current` becomes the first forward entry.
    pub fn go_back(&mut self, current: P) -> Option<P> {
        let target = self.back.pop()?;
        self.forward.push(current);
        Some(target)
    }

    pub fn go_forward(&mut self, current: P) -> Option<P> {
        let target = self.forward.pop()?;
        self.back.push(current);
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::NavigationHistory;

    #[test]
    fn back_and_forward_retrace_jumps() {
        let mut history = NavigationHistory::<i32>::default();
        assert!(!history.can_go_back());
        assert_eq!(history.go_back(1), None);

        history.jump(1); // 1 -> 5
        history.jump(5); // 5 -> 9
        assert_eq!(history.go_back(9), Some(5));
        assert_eq!(history.go_back(5), Some(1));
        assert!(!history.can_go_back());
        assert_eq!(history.go_forward(1), Some(5));
        assert_eq!(history.go_forward(5), Some(9));
        assert!(!history.can_go_forward());
        assert_eq!(history.go_back(9), Some(5));
    }

    #[test]
    fn new_jump_drops_forward_entries() {
        let mut history = NavigationHistory::<i32>::default();
        history.jump(1);
        assert_eq!(history.go_back(5), Some(1));
        assert!(history.can_go_forward());
        history.jump(1);
        assert!(!history.can_go_forward());
        assert_eq!(history.go_forward(7), None);
    }

    #[test]
    fn repeated_jump_from_same_place_is_stored_once() {
        let mut history = NavigationHistory::<i32>::default();
        history.jump(3);
        history.jump(3);
        assert_eq!(history.go_back(4), Some(3));
        assert!(!history.can_go_back());
    }
}
