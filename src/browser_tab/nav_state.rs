// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// Per-tab navigation state and status reporting. All methods operate
// on the *active* pane: each pane owns its history, counts and zoom,
// the tab only coordinates which pane that currently is.

use gtk4::gio;
use gtk4::prelude::*;

use crate::i18n::tr;

use super::status_text;
use super::BrowserTab;

impl BrowserTab {
    /// History back — the active pane pops its own stack. Called by
    /// the side-button wiring after the hit-test picked the pane.
    pub(crate) fn go_back(&self) {
        self.active_pane_view().go_back();
    }

    /// History forward — the active pane pops its own stack.
    pub(crate) fn go_forward(&self) {
        self.active_pane_view().go_forward();
    }

    /// Status line: total row count of the active pane, plus marked
    /// count and combined size while a selection is active.
    pub(crate) fn update_status(&self) {
        let view = self.active_view();
        let (sel, bytes) = view.selection_summary();
        let mut text = status_text::status_text(view.item_count(), sel, bytes);
        // Free space of the current filesystem — what classic file managers shows
        // permanently on the right. Silently skipped where the
        // backend does not report it (trash://, network:///).
        if let Some(info) = view.location().and_then(|dir| {
            dir.query_filesystem_info("filesystem::free", gio::Cancellable::NONE)
                .ok()
        }) {
            let free = info.attribute_uint64("filesystem::free");
            if free > 0 {
                text = format!(
                    "{text} — {}",
                    tr("{size} free").replace("{size}", &glib::format_size(free))
                );
            }
        }
        self.status.set_text(&text);
    }
}
