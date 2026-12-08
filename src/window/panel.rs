// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// Window-level entry point for the embedded terminal toggle. The
// terminals themselves live inside the panes — one shell per pane,
// following its own directory, so a split view shows one terminal
// under each side. Visibility is a global setting applied to every
// pane of every tab of the window at once.

use super::ValkyrieWindow;

impl ValkyrieWindow {
    /// Show or hide every pane's terminal (View menu / F4 / a panel's
    /// own close button). Persists the visibility as the default for
    /// future panes, tabs and windows.
    pub(crate) fn set_terminal_panel(&self, on: bool) {
        crate::settings::set_terminal_panel_visible(on);
        self.for_each_tab(|tab| {
            tab.for_each_pane(|pane| pane.set_terminal_visible(on));
        });
    }
}
