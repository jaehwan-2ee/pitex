//! Customizable app shortcuts (Settings → Keyboard Shortcuts). `COMMANDS`
//! is the one table of app commands and their default accelerators; the
//! user's overrides (action id → accelerator, `""` = unbound) live under
//! `pitex.pref.keybindings.gtk`. macOS keeps the same ids and rules in
//! `SettingsFeature/Keybindings.swift`.

use std::collections::BTreeMap;

/// `(win.<id> action, title key, default accelerators)` in menu order. The
/// macOS ⌘ maps to Ctrl and ⌃⌘ to Ctrl+Alt. A new command is one row here
/// and one in the macOS table.
pub const COMMANDS: &[(&str, &str, &[&str])] = &[
    ("newdoc", "command.new", &["<Control>n"]),
    ("open", "command.open", &["<Control>o"]),
    ("quickopen", "command.quick_open", &["<Control>p"]),
    ("pintarget", "command.pin_build_target", &["<Control><Shift>p"]),
    ("gotosymbol", "command.go_to_symbol", &["<Control><Shift>o"]),
    ("close", "command.close", &["<Control>w"]),
    ("closeproject", "command.close_project", &["<Control><Shift>w"]),
    ("nexttab", "command.next_tab", &["<Control>Tab", "<Control>Page_Down"]),
    ("previoustab", "command.previous_tab", &["<Control><Shift>Tab", "<Control><Shift>ISO_Left_Tab", "<Control>Page_Up"]),
    ("reopentab", "command.reopen_closed_tab", &["<Control><Shift>t"]),
    ("save", "editor.save", &["<Control>s"]),
    ("saveas", "command.save_as", &["<Control><Shift>s"]),
    ("saveall", "command.save_all", &["<Control><Alt>s"]),
    ("comment", "command.toggle_comment", &["<Control>slash"]),
    ("addnextoccurrence", "command.add_next_occurrence", &["<Control>d"]),
    ("selectalloccurrences", "command.select_all_occurrences", &["<Control><Shift>l"]),
    ("sendsel", "command.send_selection_ai", &["<Control><Shift>a"]),
    ("build", "command.build", &["<Control>b"]),
    ("cancelbuild", "command.cancel_build", &["<Control>period"]),
    ("runcustom", "command.run_custom", &["<Control><Alt>b"]),
    ("syncforward", "command.sync_forward", &["<Control><Shift>j"]),
    // F8 / Shift+F8 also work on layouts where Shift changes the apostrophe key.
    ("nextissue", "command.next_issue", &["<Control>apostrophe", "F8"]),
    ("previousissue", "command.previous_issue", &["<Control><Shift>apostrophe", "<Shift>F8"]),
    #[cfg(feature = "equation-preview")]
    ("exactequation", "command.exact_equation_preview", &["<Control><Alt>e"]),
    ("inspector", "command.toggle_inspector", &["<Control><Alt>p"]),
    ("bottompanel", "command.toggle_bottom", &["<Control><Shift>y"]),
    ("sidebar", "command.toggle_sidebar", &["<Control>t"]),
    ("foldall", "command.fold_all", &["<Control><Alt><Shift>Left"]),
    ("unfoldall", "command.unfold_all", &["<Control><Alt><Shift>Right"]),
    ("spliteditor", "command.split_editor", &["<Control>backslash"]),
    ("find", "editor.find", &["<Control>f"]),
    ("projectfind", "command.find_in_project", &["<Control><Shift>f"]),
    ("settings", "command.settings", &["<Control>comma"]),
];

/// Fixed window and editor accelerators that cannot be reassigned to a
/// customizable command. Surround-command chords (`<Control><Shift>{key}`) are
/// derived from `editor_feature::editor_text::SURROUND_COMMANDS`.
pub const RESERVED_ACCELS: &[&str] = &[
    "<Control><Shift>bracketleft",
    "<Control><Shift>braceleft",
    "F6",
    "<Shift>F6",
    "<Shift><Alt>f",
    "<Control>g",
    "F12",
    "F2",
];

fn reserved_accels(canonical: &impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut reserved: Vec<String> = RESERVED_ACCELS
        .iter()
        .filter_map(|accel| canonical(accel))
        .collect();
    for command in editor_feature::editor_text::SURROUND_COMMANDS {
        if let Some(key) = command.key {
            if let Some(accel) = canonical(&format!("<Control><Shift>{key}")) {
                reserved.push(accel);
            }
        }
    }
    reserved
}

/// The defaults overlaid with the user's overrides. Each accelerator is
/// held in canonical form, so equal shortcuts compare equal as strings.
#[derive(Clone, Debug, PartialEq)]
pub struct Keymap {
    defaults: Vec<(&'static str, Vec<String>)>,
    reserved: Vec<String>,
    overrides: BTreeMap<String, String>,
}

impl Keymap {
    /// `canonical` validates and normalizes one accelerator. Overrides it
    /// rejects, overrides colliding with fixed accelerators, and overrides
    /// for unknown ids fall back to the defaults.
    pub fn new(overrides: BTreeMap<String, String>, canonical: impl Fn(&str) -> Option<String>) -> Self {
        let defaults: Vec<(&'static str, Vec<String>)> = COMMANDS
            .iter()
            .map(|(id, _, accels)| (*id, accels.iter().filter_map(|a| canonical(a)).collect()))
            .collect();
        let reserved = reserved_accels(&canonical);
        let overrides = overrides
            .into_iter()
            .filter_map(|(id, accel)| {
                let (_, default_accels) = defaults.iter().find(|(known, _)| known == &id)?;
                if accel.is_empty() {
                    (!default_accels.is_empty()).then_some((id, accel))
                } else {
                    let accel = canonical(&accel)?;
                    if reserved.iter().any(|r| r == &accel) {
                        return None;
                    }
                    (default_accels.as_slice() != [accel.as_str()]).then_some((id, accel))
                }
            })
            .collect();
        Self { defaults, reserved, overrides }
    }

    pub fn accels(&self, id: &str) -> Vec<String> {
        match self.overrides.get(id) {
            Some(accel) if accel.is_empty() => Vec::new(),
            Some(accel) => vec![accel.clone()],
            None => self.defaults_of(id).to_vec(),
        }
    }

    pub fn is_overridden(&self, id: &str) -> bool {
        self.overrides.contains_key(id)
    }

    /// What to persist: only the commands that differ from their defaults.
    pub fn overrides(&self) -> &BTreeMap<String, String> {
        &self.overrides
    }

    /// True when `accel` is owned by a fixed window or editor shortcut and
    /// cannot be assigned to a customizable command.
    pub fn is_reserved(&self, accel: &str) -> bool {
        self.reserved.iter().any(|r| r == accel)
    }

    /// Bind `accel` to `id` alone. Returns the commands that held it; they
    /// become unbound. Fixed reserved accelerators are rejected unchanged.
    pub fn assign(&mut self, id: &str, accel: &str) -> Vec<&'static str> {
        if self.is_reserved(accel) {
            return Vec::new();
        }
        let displaced = self.take(accel, id);
        self.set(id, accel);
        displaced
    }

    pub fn unbind(&mut self, id: &str) {
        self.set(id, "");
    }

    /// Restore `id`'s defaults. Returns the commands that held one of them;
    /// they become unbound.
    pub fn reset(&mut self, id: &str) -> Vec<&'static str> {
        let displaced = self.defaults_of(id).to_vec().iter().flat_map(|accel| self.take(accel, id)).collect();
        self.overrides.remove(id);
        displaced
    }

    pub fn reset_all(&mut self) {
        self.overrides.clear();
    }

    fn defaults_of(&self, id: &str) -> &[String] {
        self.defaults.iter().find(|(known, _)| *known == id).map_or(&[], |(_, accels)| accels)
    }

    /// Unbind every command but `keep` that `accel` triggers.
    fn take(&mut self, accel: &str, keep: &str) -> Vec<&'static str> {
        let holders: Vec<&'static str> = self
            .defaults
            .iter()
            .map(|(id, _)| *id)
            .filter(|id| *id != keep && self.accels(id).iter().any(|a| a == accel))
            .collect();
        for id in &holders {
            self.unbind(id);
        }
        holders
    }

    /// An override equal to the defaults is no override.
    fn set(&mut self, id: &str, accel: &str) {
        let wanted: Vec<String> = Some(accel).filter(|a| !a.is_empty()).map(String::from).into_iter().collect();
        if wanted == self.defaults_of(id) {
            self.overrides.remove(id);
        } else {
            self.overrides.insert(id.to_owned(), accel.to_owned());
        }
    }
}

/// GTK's parse and canonical name for `accel`, if it is a usable app
/// shortcut: anything but a function key needs Ctrl, Alt, Super or Meta,
/// so plain typing never triggers a command.
pub fn canonical(accel: &str) -> Option<String> {
    use gtk4::gdk::{Key, ModifierType as M};
    use gtk4::glib::translate::IntoGlib;
    let (key, mods) = gtk4::accelerator_parse(accel)?;
    let chord = mods.intersects(M::CONTROL_MASK | M::ALT_MASK | M::SUPER_MASK | M::META_MASK);
    let function_key = (Key::F1.into_glib()..=Key::F35.into_glib()).contains(&key.into_glib());
    // GTK's accelerator_valid rejects Tab/ISO_Left_Tab; allow intentional modified Tab chords.
    let modified_tab = chord && matches!(key, Key::Tab | Key::ISO_Left_Tab | Key::KP_Tab);
    ((gtk4::accelerator_valid(key, mods) && (chord || function_key)) || modified_tab)
        .then(|| gtk4::accelerator_name(key, mods).to_string())
}

pub fn load(store: &crate::settings::SettingsStore) -> Keymap {
    Keymap::new(store.keybinding_overrides(), canonical)
}

/// Registers every command's accelerators; GTK replaces the previous ones.
pub fn apply(app: &gtk4::Application, keymap: &Keymap) {
    use gtk4::prelude::GtkApplicationExt;
    for (id, _, _) in COMMANDS {
        let accels = keymap.accels(id);
        let accels: Vec<&str> = accels.iter().map(String::as_str).collect();
        app.set_accels_for_action(&format!("win.{id}"), &accels);
    }
}

/// `Ctrl+Shift+B`, GTK's label for each accelerator.
pub fn label(accels: &[String]) -> String {
    accels
        .iter()
        .filter_map(|accel| gtk4::accelerator_parse(accel))
        .map(|(key, mods)| gtk4::accelerator_get_label(key, mods).to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stands in for GTK's parser: rejects "garbage", spells `<Ctrl>` as `<Control>`.
    fn canonical(accel: &str) -> Option<String> {
        (accel != "garbage").then(|| accel.replace("<Ctrl>", "<Control>"))
    }

    fn keymap(overrides: &[(&str, &str)]) -> Keymap {
        let overrides = overrides.iter().map(|(id, accel)| (id.to_string(), accel.to_string())).collect();
        Keymap::new(overrides, canonical)
    }

    #[test]
    fn defaults_apply_without_overrides() {
        let keys = keymap(&[]);
        assert_eq!(keys.accels("build"), ["<Control>b"]);
        assert_eq!(keys.accels("nextissue"), ["<Control>apostrophe", "F8"]);
        assert!(!keys.is_overridden("build"));
        assert!(keys.overrides().is_empty());
    }

    #[test]
    fn an_override_replaces_every_default_and_empty_unbinds() {
        let keys = keymap(&[("build", "<Ctrl><Alt>k"), ("nextissue", "F9"), ("save", "")]);
        assert_eq!(keys.accels("build"), ["<Control><Alt>k"]);
        assert_eq!(keys.accels("nextissue"), ["F9"]);
        assert!(keys.accels("save").is_empty());
        assert!(keys.is_overridden("save"));
        assert_eq!(keys.accels("open"), ["<Control>o"]);
    }

    #[test]
    fn unknown_ids_and_unparsable_accels_fall_back_to_defaults() {
        let keys = keymap(&[("nosuchcommand", "<Control>q"), ("open", "garbage")]);
        assert_eq!(keys.accels("open"), ["<Control>o"]);
        assert!(keys.overrides().is_empty());
    }

    #[test]
    fn assigning_a_taken_shortcut_moves_it_and_unbinds_the_holder() {
        let mut keys = keymap(&[]);
        assert_eq!(keys.assign("save", "<Control>b"), ["build"]);
        assert_eq!(keys.accels("save"), ["<Control>b"]);
        assert!(keys.accels("build").is_empty());
        // A holder with a second default loses all of them.
        assert_eq!(keys.assign("build", "F8"), ["nextissue"]);
        assert!(keys.accels("nextissue").is_empty());
        assert_eq!(keys.assign("open", "<Control><Alt>k"), Vec::<&str>::new());
    }

    #[test]
    fn assigning_the_default_back_clears_the_override() {
        let mut keys = keymap(&[("build", "<Control><Alt>k")]);
        keys.assign("build", "<Control>b");
        assert!(!keys.is_overridden("build"));
        assert!(keys.overrides().is_empty());
    }

    #[test]
    fn unbind_then_reset_restores_the_default() {
        let mut keys = keymap(&[]);
        keys.unbind("find");
        assert!(keys.accels("find").is_empty());
        assert_eq!(keys.overrides().get("find").map(String::as_str), Some(""));
        assert_eq!(keys.reset("find"), Vec::<&str>::new());
        assert_eq!(keys.accels("find"), ["<Control>f"]);
        assert!(keys.overrides().is_empty());
    }

    #[test]
    fn reset_takes_the_default_back_from_its_new_holder() {
        let mut keys = keymap(&[]);
        keys.assign("save", "<Control>b");
        assert_eq!(keys.reset("build"), ["save"]);
        assert_eq!(keys.accels("build"), ["<Control>b"]);
        assert!(keys.accels("save").is_empty());
    }

    #[test]
    fn reset_all_drops_every_override() {
        let mut keys = keymap(&[("build", "<Control><Alt>k"), ("save", "")]);
        keys.reset_all();
        assert_eq!(keys, keymap(&[]));
        assert_eq!(keys.accels("save"), ["<Control>s"]);
    }

    /// macOS lists the same commands, titles and order.
    #[test]
    fn macos_table_matches() {
        let swift = include_str!("../../../../Packages/TexApp/Sources/SettingsFeature/Keybindings.swift");
        let mut mac: Vec<(&str, &str)> = swift
            .lines()
            .filter_map(|line| line.trim().strip_prefix("KeyCommand(\""))
            .map(|row| {
                let fields: Vec<&str> = row.split('"').collect();
                (fields[0], fields[2])
            })
            .collect();
        if cfg!(not(feature = "equation-preview")) {
            mac.retain(|(id, _)| *id != "exactequation");
        }
        let gtk: Vec<(&str, &str)> = COMMANDS.iter().map(|(id, title, _)| (*id, *title)).collect();
        assert_eq!(mac, gtk);
    }

    /// Reset All must never produce a conflict.
    #[test]
    fn command_ids_and_default_accels_are_unique() {
        let mut ids = std::collections::HashSet::new();
        let mut accels = std::collections::HashSet::new();
        for (id, _, defaults) in COMMANDS {
            assert!(ids.insert(id), "duplicate id {id}");
            for accel in *defaults {
                assert!(accels.insert(accel), "duplicate default {accel}");
            }
        }
    }

    /// Every E command with a default shortcut lives in `COMMANDS`.
    #[test]
    fn every_default_shortcut_command_is_in_table() {
        let ids: std::collections::HashSet<&str> = COMMANDS.iter().map(|(id, _, _)| *id).collect();
        for required in ["foldall", "unfoldall", "addnextoccurrence", "selectalloccurrences", "spliteditor"] {
            assert!(ids.contains(required), "missing keybinding row for {required}");
        }
    }

    /// R6-79: fixed window and editor accelerators cannot be assigned or loaded
    /// as custom overrides.
    #[test]
    fn reserved_chords_are_rejected_on_assign_and_load() {
        let mut keys = keymap(&[("build", "F6"), ("open", "<Control>g"), ("save", "<Control><Shift>b")]);
        assert_eq!(keys.accels("build"), ["<Control>b"]);
        assert_eq!(keys.accels("open"), ["<Control>o"]);
        assert_eq!(keys.accels("save"), ["<Control>s"]);
        assert!(keys.overrides().is_empty());

        for chord in ["F6", "<Shift>F6", "F2", "F12", "<Control>g", "<Control><Shift>b", "<Shift><Alt>f"] {
            assert!(keys.is_reserved(chord), "{chord} should be reserved");
            assert!(keys.assign("build", chord).is_empty());
            assert_eq!(keys.accels("build"), ["<Control>b"]);
        }
    }

    #[test]
    #[ignore = "requires a GTK display (use xvfb-run -a dbus-run-session)"]
    fn real_canonical_and_apply_keep_every_default_including_ctrl_tab() {
        use gtk4::prelude::{ApplicationExt, GtkApplicationExt};
        gtk4::init().unwrap();
        let keys = Keymap::new(BTreeMap::new(), super::canonical);
        for (id, _, defaults) in COMMANDS {
            assert_eq!(
                keys.accels(id).len(),
                defaults.len(),
                "default accelerator dropped for {id}: defaults={defaults:?}, kept={:?}",
                keys.accels(id)
            );
        }
        assert!(keys.accels("nexttab").iter().any(|a| a == "<Control>Tab"));
        assert!(keys.accels("previoustab").iter().any(|a| a == "<Shift><Control>Tab"));
        assert!(keys.accels("previoustab").iter().any(|a| a == "<Shift><Control>ISO_Left_Tab"));
        assert_eq!(super::canonical("Tab"), None);
        assert_eq!(super::canonical("<Shift>Tab"), None);

        let app = gtk4::Application::builder().application_id("app.pitex.KeymapTest").build();
        app.register(None::<&gtk4::gio::Cancellable>).unwrap();
        apply(&app, &keys);
        let next: Vec<String> = app.accels_for_action("win.nexttab").into_iter().map(Into::into).collect();
        let prev: Vec<String> = app.accels_for_action("win.previoustab").into_iter().map(Into::into).collect();
        assert!(next.iter().any(|a| a == "<Control>Tab"), "nexttab accels: {next:?}");
        assert!(next.iter().any(|a| a == "<Control>Page_Down"), "nexttab accels: {next:?}");
        assert!(prev.iter().any(|a| a == "<Shift><Control>Tab"), "previoustab accels: {prev:?}");
        assert!(prev.iter().any(|a| a == "<Control>Page_Up"), "previoustab accels: {prev:?}");
    }
}
