//! SourceView completion provider — the GTK half of the macOS
//! `completionSource` wiring. Candidate data comes from a model-supplied
//! closure so the provider stays data-agnostic like the mac adapter; the
//! shared `CompletionContextDetector` decides when a popup should exist.

use gtk4::gio;
use gtk4::glib;
use gtk4::glib::subclass::prelude::*;
use gtk4::prelude::*;
use language_core::{
    CompletionContext, CompletionContextDetector, CompletionKind, LanguageCompletion,
};
use sourceview5::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::pin::Pin;
use std::rc::Rc;

mod proposal_imp {
    use super::*;

    /// One popup row — the full candidate string (`\subsection`, `kim2026`)
    /// the activation path inserts, replacing only the detected prefix, and
    /// its detail, shown under the list while the row is selected.
    pub struct TexProposal {
        pub text: RefCell<String>,
        pub kind: Cell<CompletionKind>,
        pub detail: RefCell<Option<String>>,
    }
    impl Default for TexProposal {
        fn default() -> Self {
            Self {
                text: RefCell::new(String::new()),
                kind: Cell::new(CompletionKind::Command),
                detail: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TexProposal {
        const NAME: &'static str = "PitexTexCompletionProposal";
        type Type = super::TexProposal;
        type Interfaces = (sourceview5::CompletionProposal,);
    }
    impl ObjectImpl for TexProposal {}
    impl CompletionProposalImpl for TexProposal {}
}

glib::wrapper! {
    pub struct TexProposal(ObjectSubclass<proposal_imp::TexProposal>)
        @implements sourceview5::CompletionProposal;
}

impl TexProposal {
    fn new(item: &LanguageCompletion) -> Self {
        let obj: Self = glib::Object::new();
        *obj.imp().text.borrow_mut() = item.text.clone();
        obj.imp().kind.set(item.kind);
        *obj.imp().detail.borrow_mut() = item.detail.clone();
        obj
    }

    fn text(&self) -> String {
        self.imp().text.borrow().clone()
    }
}

mod provider_imp {
    use super::*;

    /// The data-source closure — supplied by the shell so the provider
    /// never touches the model directly (the macOS adapter's
    /// `completionSource` contract).
    pub type Candidates = Rc<dyn Fn(&CompletionContext) -> Vec<LanguageCompletion>>;

    pub struct TexCompletionProvider {
        pub candidates: RefCell<Option<Candidates>>,
        pub title: RefCell<String>,
    }
    impl Default for TexCompletionProvider {
        fn default() -> Self {
            Self {
                candidates: RefCell::new(None),
                title: RefCell::new(String::new()),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TexCompletionProvider {
        const NAME: &'static str = "PitexTexCompletionProvider";
        type Type = super::TexCompletionProvider;
        type Interfaces = (sourceview5::CompletionProvider,);
    }
    impl ObjectImpl for TexCompletionProvider {}

    impl TexCompletionProvider {
        /// Shared context detection → candidates. `context.bounds()` end is
        /// the caret.
        fn candidates_for(
            &self,
            context: &sourceview5::CompletionContext,
        ) -> Option<Vec<LanguageCompletion>> {
            let (_begin, end) = context.bounds()?;
            let (ctx, _) = super::context_before(&end)?;
            let candidates = self.candidates.borrow();
            let items = candidates.as_ref()?(&ctx);
            if items.is_empty() {
                None
            } else {
                Some(items)
            }
        }

        fn fill(&self, store: &gio::ListStore, items: &[LanguageCompletion]) {
            for item in items {
                store.append(
                    TexProposal::new(item).upcast_ref::<sourceview5::CompletionProposal>(),
                );
            }
        }
    }

    /// Every vfunc is overridden — the generated interface registers
    /// trampolines for all of them and the default parent implementations
    /// are NULL on the base interface.
    impl CompletionProviderImpl for TexCompletionProvider {
        fn title(&self) -> Option<glib::GString> {
            let title = self.title.borrow();
            if title.is_empty() {
                None
            } else {
                Some(glib::GString::from(title.as_str()))
            }
        }

        fn priority(&self, _context: &sourceview5::CompletionContext) -> i32 {
            1
        }

        /// Interactive triggers: `\` starts a command prefix, `{` enters a
        /// group argument, `,` starts the next citation key. Key and path
        /// characters end GtkSourceView's word and would close the popup,
        /// so inside a `{` group still open on this line they trigger too.
        fn is_trigger(&self, iter: &gtk4::TextIter, ch: char) -> bool {
            match ch {
                '\\' | '{' | ',' => true,
                ':' | '/' | '.' | '-' => {
                    let mut line_start = iter.clone();
                    line_start.set_line_offset(0);
                    let line = line_start.text(iter);
                    line.rfind('{').is_some_and(|open| !line[open..].contains('}'))
                }
                _ => false,
            }
        }

        /// Only Return/Tab/Escape keep their defaults — every other key is
        /// text (and re-filters), never activation.
        fn key_activates(
            &self,
            _context: &sourceview5::CompletionContext,
            _proposal: &sourceview5::CompletionProposal,
            _keyval: gtk4::gdk::Key,
            _state: gtk4::gdk::ModifierType,
        ) -> bool {
            false
        }

        fn list_alternates(
            &self,
            _context: &sourceview5::CompletionContext,
            _proposal: &sourceview5::CompletionProposal,
        ) -> Vec<sourceview5::CompletionProposal> {
            Vec::new()
        }

        fn display(
            &self,
            _context: &sourceview5::CompletionContext,
            proposal: &sourceview5::CompletionProposal,
            cell: &sourceview5::CompletionCell,
        ) {
            let Some(proposal) = proposal.downcast_ref::<TexProposal>() else { return };
            match cell.column() {
                sourceview5::CompletionColumn::TypedText => cell.set_text(Some(proposal.text().as_str())),
                // The After column is drawn on every row, like the Mac popup's `key — detail`;
                // Comment is one cell under the list that follows the selection only.
                sourceview5::CompletionColumn::After => {
                    cell.set_text(proposal.imp().detail.borrow().as_deref().map(|detail| format!(" — {detail}")).as_deref())
                }
                _ => {}
            }
        }

        /// The context's word grew or shrank — recompute candidates and
        /// swap the store in place, the contract `refilter` carries.
        fn refilter(&self, context: &sourceview5::CompletionContext, model: &gio::ListModel) {
            let Ok(store) = model.clone().downcast::<gio::ListStore>() else {
                return;
            };
            store.remove_all();
            if let Some(items) = self.candidates_for(context) {
                self.fill(&store, &items);
            }
        }

        /// Insert the proposal, replacing only the detected prefix range —
        /// `context.bounds()` stops at word characters, which would leave
        /// the leading `\` behind for command completions, so the shared
        /// detector's prefix range wins like `rangeForUserCompletion`.
        fn activate(
            &self,
            context: &sourceview5::CompletionContext,
            proposal: &sourceview5::CompletionProposal,
        ) {
            // The binding lends `context` without a reference, and the edits
            // below make GtkSourceView drop its own; keep it alive until done.
            let context = context.clone();
            let Some((mut begin, mut end)) = context.bounds() else { return };
            let Some(buffer) = context.buffer() else { return };
            let Some(proposal) = proposal.downcast_ref::<TexProposal>() else { return };
            if let Some((_, prefix_start)) = super::context_before(&end) {
                begin = buffer.iter_at_offset(prefix_start);
            }
            let text = proposal.text();
            buffer.begin_user_action();
            buffer.delete(&mut begin, &mut end);
            buffer.insert(&mut begin, &text);
            if proposal.imp().kind.get() == CompletionKind::Environment {
                close_environment(buffer.upcast_ref(), begin.offset());
            }
            buffer.end_user_action();
        }

        fn populate(
            &self,
            context: &sourceview5::CompletionContext,
        ) -> Result<gio::ListModel, glib::Error> {
            let model = gio::ListStore::new::<sourceview5::CompletionProposal>();
            if let Some(items) = self.candidates_for(context) {
                self.fill(&model, &items);
            }
            Ok(model.upcast())
        }

        /// The base interface's async slot is NULL — answer immediately
        /// with the synchronous populate result instead of delegating up.
        fn populate_future(
            &self,
            context: &sourceview5::CompletionContext,
        ) -> Pin<Box<dyn std::future::Future<Output = Result<gio::ListModel, glib::Error>>>>
        {
            let result = self.populate(context);
            Box::pin(async move { result })
        }
    }
}

/// The detector only scans backwards from the caret, so only a window of
/// text before it is copied out of the buffer, not the whole prefix.
/// Returns the context and the buffer char offset where its prefix starts.
/// shortcut: a context reaching back more than 4096 chars (a huge `\cite{`
/// key list) is not detected; widen the window if that is ever reported.
fn context_before(caret: &gtk4::TextIter) -> Option<(CompletionContext, i32)> {
    let buffer = caret.buffer();
    let start = buffer.iter_at_offset((caret.offset() - 4096).max(0));
    let before = buffer.text(&start, caret, true);
    let ctx = CompletionContextDetector::context(&before, before.encode_utf16().count())?;
    let prefix = gtk_editor_adapter::utf16_offset_to_char_offset(&before, ctx.prefix_utf16_offset);
    Some((ctx, start.offset() + prefix as i32))
}

glib::wrapper! {
    pub struct TexCompletionProvider(ObjectSubclass<provider_imp::TexCompletionProvider>)
        @implements sourceview5::CompletionProvider;
}

impl TexCompletionProvider {
    /// `title` is the localized popup header; `candidates` maps a detected
    /// context to the project-wide candidate list.
    pub fn new(title: &str, candidates: provider_imp::Candidates) -> Self {
        let obj: Self = glib::Object::new();
        use_default_async_populate(&obj);
        give_popup_a_minimum_width();
        *obj.imp().candidates.borrow_mut() = Some(candidates);
        *obj.imp().title.borrow_mut() = title.to_string();
        obj
    }
}

/// GtkSourceView 5 hides every popup row when a new interactive session
/// replaces the previous one and refills them on a later frame, but presents
/// the popover first; GDK refuses a zero-width popup, so every popup after
/// the first stayed hidden. A minimum list width keeps the present valid.
fn give_popup_a_minimum_width() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let Some(display) = gtk4::gdk::Display::default() else { return };
    ONCE.call_once(|| {
        let css = gtk4::CssProvider::new();
        css.load_from_data("GtkSourceAssistant.completion list { min-width: 12em; }");
        gtk4::style_context_add_provider_for_display(
            &display,
            &css,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    });
}

/// sourceview5 0.8's `populate_async` trampoline creates its task without a
/// source object, so GtkSourceView's `populate_finish(NULL, …)` fails its
/// type check and the popup never fills. GtkSourceView's own async pair
/// wraps the synchronous `populate` in a task owned by the provider; put it
/// back in this class's interface vtable once.
/// shortcut: drop when the workspace moves to a sourceview5 whose trampoline passes the provider.
fn use_default_async_populate(provider: &TexCompletionProvider) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        use glib::translate::IntoGlib;
        type Interface = sourceview5::ffi::GtkSourceCompletionProviderInterface;
        let interface_type = sourceview5::ffi::gtk_source_completion_provider_get_type();
        let class = glib::gobject_ffi::g_type_class_peek(provider.type_().into_glib());
        let ours = glib::gobject_ffi::g_type_interface_peek(class, interface_type) as *mut Interface;
        let defaults = glib::gobject_ffi::g_type_default_interface_ref(interface_type) as *const Interface;
        if ours.is_null() || defaults.is_null() || (*defaults).populate_async.is_none() {
            return;
        }
        (*ours).populate_async = (*defaults).populate_async;
        (*ours).populate_finish = (*defaults).populate_finish;
    });
}

/// After `\begin{name` was completed at `caret_char`, close the group and
/// add the matching `\end{name}` (shared `environment_closure` rule),
/// leaving the caret on the empty body line.
pub fn close_environment(buffer: &gtk4::TextBuffer, caret_char: i32) {
    let all = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    let caret_utf16 = gtk_editor_adapter::char_offset_to_utf16(&all, caret_char.max(0) as usize);
    let Some(closure) = CompletionContextDetector::environment_closure(&all, caret_utf16) else {
        return;
    };
    let start = gtk_editor_adapter::utf16_offset_to_char_offset(&all, closure.replace_start_utf16);
    let end = gtk_editor_adapter::utf16_offset_to_char_offset(&all, closure.replace_end_utf16);
    let mut from = buffer.iter_at_offset(start as i32);
    let mut to = buffer.iter_at_offset(end as i32);
    buffer.delete(&mut from, &mut to);
    buffer.insert(&mut from, &closure.text);
    let caret = start
        + gtk_editor_adapter::utf16_offset_to_char_offset(
            &closure.text,
            closure.caret_utf16 - closure.replace_start_utf16,
        );
    buffer.place_cursor(&buffer.iter_at_offset(caret as i32));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires GTK display; run alone"]
    fn context_is_found_from_a_window_before_the_caret() {
        gtk4::init().unwrap();
        let buffer = gtk4::TextBuffer::new(None);
        for (text, prefix_start) in [
            (format!("{}\\cite{{ab", "x".repeat(10_000)), 10_006),
            (format!("{}😀 \\cite{{ab", "x".repeat(10_000)), 10_008),
            ("\\sec".to_string(), 0),
        ] {
            buffer.set_text(&text);
            let (ctx, start) = context_before(&buffer.end_iter()).unwrap();
            assert_eq!(start, prefix_start);
            let prefix: String = text.chars().skip(start as usize).collect();
            assert_eq!(ctx.prefix, prefix);
        }
        // Typing with the popup open must not copy everything before the caret.
        buffer.set_text(&format!("{}\\sec", "x".repeat(8 << 20)));
        let started = std::time::Instant::now();
        for _ in 0..200 {
            assert!(context_before(&buffer.end_iter()).is_some());
        }
        let elapsed = started.elapsed();
        eprintln!("context_before at 8 MB caret: {:.1} us/call", elapsed.as_secs_f64() * 1e6 / 200.0);
        assert!(elapsed < std::time::Duration::from_millis(400), "200 lookups took {elapsed:?}");
    }
}
