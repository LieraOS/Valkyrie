// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// Signal wiring inside one pane: navigation buttons, breadcrumb and
// location entry, file activation, the per-pane view switcher, the
// interaction observer and the terminal split persistence. Everything
// here acts on the owning pane alone — nothing cross-pane exists at
// this level by design.

use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{gio, glib};

use super::PaneView;
use crate::browser_tab;
use crate::file_view::ViewMode;

/// Connect the pane's navigation controls: back/forward/up buttons,
/// the breadcrumb pathbar and the Ctrl+L location entry.
pub(super) fn wire_nav(
    pane: &Rc<PaneView>,
    back: &gtk4::Button,
    forward: &gtk4::Button,
    up: &gtk4::Button,
    path_stack: &gtk4::Stack,
) {
    let p = Rc::downgrade(pane);
    back.connect_clicked(move |_| {
        if let Some(p) = p.upgrade() {
            p.go_back();
        }
    });
    let p = Rc::downgrade(pane);
    forward.connect_clicked(move |_| {
        if let Some(p) = p.upgrade() {
            p.go_forward();
        }
    });
    let p = Rc::downgrade(pane);
    up.connect_clicked(move |_| {
        if let Some(p) = p.upgrade() {
            if let Some(parent) = p.location().and_then(|f| f.parent()) {
                p.navigate_to(&parent);
            }
        }
    });

    // Pathbar breadcrumb activates a directory.
    let p = Rc::downgrade(pane);
    pane.pathbar.connect_location_selected(move |f| {
        if let Some(p) = p.upgrade() {
            p.navigate_to(f);
        }
    });

    // Entry commits a typed path/URI; Esc cancels back to the pathbar.
    let p = Rc::downgrade(pane);
    let stack = path_stack.clone();
    pane.location_entry.connect_activate(move |entry| {
        stack.set_visible_child_name("path");
        let text = entry.text().to_string();
        let file = if text.contains("://") {
            gio::File::for_uri(&text)
        } else {
            gio::File::for_path(text)
        };
        if let Some(p) = p.upgrade() {
            p.navigate_to(&file);
        }
    });
    let stack = path_stack.clone();
    let entry_controller = gtk4::EventControllerKey::new();
    let entry = pane.location_entry.clone();
    entry_controller.connect_key_pressed(move |_, key, _, _| {
        if key == gtk4::gdk::Key::Escape {
            entry.set_visible(false);
            stack.set_visible_child_name("path");
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    pane.location_entry.add_controller(entry_controller);

    // Clicking the pathbar (empty area) offers the text entry.
    let entry = pane.location_entry.clone();
    let stack = path_stack.clone();
    let click = gtk4::GestureClick::new();
    click.connect_released(move |_, _, _, _| {
        stack.set_visible_child_name("entry");
        entry.set_visible(true);
        entry.grab_focus();
    });
    pane.pathbar.widget.add_controller(click);
}

/// Double-click / activation inside the file view: dirs navigate,
/// archives mount and navigate into the mountpoint (or open in the
/// archive manager — user's choice in the settings), plain files open
/// with their default application.
pub(super) fn wire_activation(pane: &Rc<PaneView>) {
    let p = Rc::downgrade(pane);
    pane.file_view.connect_activate(move |file, is_dir| {
        let Some(p) = p.upgrade() else { return };
        if is_dir {
            p.navigate_to(file);
            return;
        }
        // Archive check by name — content_type_guess needs no IO,
        // and archives always carry their format's extension.
        let guess = file
            .basename()
            .map(|b| gio::content_type_guess(Some(b.to_string_lossy().as_ref()), &[]).0)
            .unwrap_or_else(|| glib::GString::from(""));
        if crate::archive::is_archive(&guess) {
            // The user chooses the archive model in the settings:
            // folder mounts inside Valkyrie, fulla hands the
            // archive to the standalone manager.
            if crate::settings::archive_open_mode() == "fulla" {
                if let Some(path) = file.path() {
                    let _ = std::process::Command::new("ragnar-fulla")
                        .arg(&path)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn();
                }
            } else {
                let w = p.widget.clone().upcast::<gtk4::Widget>();
                let p2 = p.clone();
                crate::archive_mount_ui::open_archive(&w, file, move |mnt| {
                    p2.navigate_to(&mnt);
                });
            }
        } else {
            browser_tab::open_with_default(file);
        }
    });
}

/// Three-way view switcher (icons/list/compact) — per pane. The last
/// mode chosen anywhere becomes the persisted default new panes and
/// tabs start with; the runtime state itself stays per pane.
pub(super) fn wire_view_switcher(pane: &Rc<PaneView>, buttons: [&gtk4::ToggleButton; 3]) {
    const MODES: [ViewMode; 3] = [ViewMode::Icons, ViewMode::List, ViewMode::Compact];
    // Seed the switcher with this pane's actual mode — exactly one
    // button pressed, no redundant write-back.
    let mode = pane.file_view.view_mode();
    let idx = MODES.iter().position(|m| *m == mode).unwrap_or(0);
    buttons[idx].set_active(true);
    for (i, b) in buttons.iter().enumerate() {
        let p = Rc::downgrade(pane);
        b.connect_toggled(move |b| {
            // Group buttons fire toggled on release too — act only
            // on the press.
            if b.is_active() {
                if let Some(p) = p.upgrade() {
                    p.file_view.set_view_mode(MODES[i]);
                    crate::settings::set_view_mode(MODES[i].as_str());
                }
            }
        });
    }
}

/// Mark-ourselves-active observer: a capture-phase click controller
/// on the whole pane. Capture phase so the notification fires for
/// presses anywhere inside — rows, empty space, pathbar, terminal —
/// before any child gesture consumes them. The sequence is never
/// claimed here: observing must not eat the click.
pub(super) fn wire_interact(pane: &Rc<PaneView>) {
    let observe = gtk4::GestureClick::new();
    observe.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let p = Rc::downgrade(pane);
    observe.connect_pressed(move |_, _, _, _| {
        if let Some(p) = p.upgrade() {
            p.emit_interact();
        }
    });
    pane.widget.add_controller(observe);
}

/// Terminal split persistence: restore the stored height once the
/// pane has an allocation, store user drags back. The position is
/// measured from the bottom — the end child is the shell.
pub(super) fn wire_terminal(pane: &Rc<PaneView>) {
    // Restore once the pane is first allocated.
    let p = Rc::downgrade(pane);
    pane.vpaned.connect_map(move |v| {
        let Some(p) = p.upgrade() else { return };
        if p.term_pos_restored.replace(true) {
            return;
        }
        let want = crate::settings::terminal_panel_height();
        let total = v.height();
        if want > 0 && total > want + 80 {
            v.set_position(total - want);
        }
    });
    // Store drags, coalesced through notify::position (fires during
    // the drag, the value is cheap to write). Only while the terminal
    // is shown — a hidden end child gets zero allocation and would
    // overwrite the stored value with garbage.
    let terminal = pane.terminal.clone();
    pane.vpaned.connect_position_notify(move |v| {
        if !terminal.widget.is_visible() {
            return;
        }
        let total = v.height();
        if total > 0 {
            crate::settings::set_terminal_panel_height((total - v.position()).max(0));
        }
    });
}
