//! GAP-04 shell glue: citation insertion into the editor buffer, and the
//! Better BibTeX / doi.org / Open Library requests (blocking `curl`, run
//! off the GTK main loop). The domain rules live in
//! `language_core::BibliographyImport`.

use std::collections::BTreeSet;

use gtk4::prelude::*;
use language_core::BibliographyImport;

/// Cites `keys` at `buffer`'s caret as one undoable edit: inside an open
/// cite group the keys join its list, elsewhere a new cite command goes in.
pub fn insert_citation(buffer: &sourceview5::Buffer, keys: &[String], packages: &BTreeSet<String>) {
    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
    let caret = buffer.iter_at_mark(&buffer.get_insert()).offset() as usize;
    let caret = gtk_editor_adapter::char_offset_to_utf16(&text, caret);
    let (range, insertion) = BibliographyImport::citation_insertion(&text, caret, keys, packages);
    crate::search::apply_utf16_edit(buffer, range, &insertion);
}
