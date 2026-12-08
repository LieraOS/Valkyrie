// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// Per-pane navigation history: back/forward stacks and their state
// queries. Split out of pane_view.rs so each file stays focused.

use super::PaneView;

impl PaneView {
    /// History back — pops the pane's own back stack.
    pub fn go_back(&self) {
        let Some(target) = self.back_stack.borrow_mut().pop() else {
            return;
        };
        if let Some(current) = self.location() {
            self.forward_stack.borrow_mut().push(current);
        }
        self.show_location(&target);
    }

    /// History forward — pops the pane's own forward stack.
    pub fn go_forward(&self) {
        let Some(target) = self.forward_stack.borrow_mut().pop() else {
            return;
        };
        if let Some(current) = self.location() {
            self.back_stack.borrow_mut().push(current);
        }
        self.show_location(&target);
    }

    pub fn can_back(&self) -> bool {
        !self.back_stack.borrow().is_empty()
    }

    pub fn can_forward(&self) -> bool {
        !self.forward_stack.borrow().is_empty()
    }
}
