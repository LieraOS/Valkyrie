// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// ONE browser pane — the universal building block of a tab. A tab is
// nothing but one or two of these side by side plus shared chrome
// (status line, zoom slider, error banner). Every pane is fully
// self-contained and structurally identical: own navigation history,
// own breadcrumb/location entry, own view-mode switcher, own search
// bar, own embedded terminal. Because both panes of a split are the
// same widget tree, their contents align pixel-exact by construction
// and every control visibly belongs to the pane it acts on.

use std::cell::RefCell;
use std::rc::Rc;

use gtk4::gio;
use gtk4::prelude::*;

mod nav;
mod wiring;

use crate::file_view::FileView;
use crate::i18n::tr;
use crate::pathbar::Pathbar;

/// Callbacks fired after every navigation inside this pane.
type NavNotify = Rc<RefCell<Vec<Box<dyn Fn()>>>>;
/// Callbacks fired when the user interacts with this pane at all
/// (pointer press anywhere inside) — the tab marks it active.
type InteractNotify = Rc<RefCell<Vec<Box<dyn Fn()>>>>;

pub(crate) struct PaneView {
    pub widget: gtk4::Box,
    pub file_view: FileView,
    pub(crate) pathbar: Pathbar,
    pub(crate) location_entry: gtk4::Entry,
    /// The breadcrumb/entry switch — Ctrl+L must flip the visible
    /// child, not just unhide an entry buried under the wrong page.
    path_stack: gtk4::Stack,
    pub(crate) search_ui: crate::search::SearchUi,
    /// Per-pane view switcher: icons, list, compact — the pressed
    /// button shows this pane's renderer at a glance.
    pub(crate) view_switcher: [gtk4::ToggleButton; 3],
    /// The pane's own embedded shell; follows this pane's location
    /// only. Visibility is a global setting applied per pane.
    pub(crate) terminal: Rc<crate::terminal_panel::TerminalPanel>,
    /// Vertical split keeping the terminal at a fixed pixel height
    /// while the file view takes the remaining space.
    pub(crate) vpaned: gtk4::Paned,
    back_button: gtk4::Button,
    forward_button: gtk4::Button,
    back_stack: Rc<RefCell<Vec<gio::File>>>,
    forward_stack: Rc<RefCell<Vec<gio::File>>>,
    nav_notify: NavNotify,
    interact_notify: InteractNotify,
    /// True once the stored terminal height was applied — before the
    /// first allocation there is no height to split from.
    term_pos_restored: std::cell::Cell<bool>,
}

impl PaneView {
    /// Build the pane showing `location`.
    pub fn new(location: &gio::File) -> Rc<Self> {
        let file_view = FileView::new(location);
        // Stack pages are scrollable children inside their own
        // ScrolledWindows (see file_view.rs) — no outer scroller.
        file_view.widget.set_hexpand(true);
        file_view.widget.set_vexpand(true);

        let back = nav_button("go-previous-symbolic", &tr("Back"));
        let forward = nav_button("go-next-symbolic", &tr("Forward"));
        let up = nav_button("go-up-symbolic", &tr("Go to parent folder"));

        let location_entry = gtk4::Entry::builder().hexpand(true).visible(false).build();
        let pathbar = Pathbar::new(location);
        pathbar.widget.set_hexpand(true);
        // Deep paths produce many segment buttons — without the
        // scroller the row's minimum width grows past a usable pane
        // width and the view clips instead of reflowing.
        let path_scroll = gtk4::ScrolledWindow::builder()
            .child(&pathbar.widget)
            .hscrollbar_policy(gtk4::PolicyType::Automatic)
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_height(true)
            .build();
        // Keep the current (rightmost) segment visible as the bar
        // grows. The write is deferred one idle turn: when a segment
        // was just appended, `upper` inside the changed signal still
        // reflects the strip BEFORE the addition — scrolling there
        // strands the view on a stale middle slice that no later
        // signal corrects.
        path_scroll.hadjustment().connect_changed(|a| {
            let a = a.clone();
            gtk4::glib::idle_add_local_once(move || {
                a.set_value(a.upper() - a.page_size());
            });
        });
        let path_stack = gtk4::Stack::builder()
            .transition_type(gtk4::StackTransitionType::Crossfade)
            .build();
        path_stack.add_named(&path_scroll, Some("path"));
        path_stack.add_named(&location_entry, Some("entry"));
        path_stack.set_hexpand(true);

        // Three linked toggle buttons — the pressed one marks this
        // pane's active renderer without opening a menu.
        let view_switcher = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        view_switcher.add_css_class("linked");
        let b_icons = gtk4::ToggleButton::builder()
            .icon_name("view-grid-symbolic")
            .tooltip_text(tr("Icon View"))
            .build();
        let b_list = gtk4::ToggleButton::builder()
            .icon_name("view-list-symbolic")
            .tooltip_text(tr("List View"))
            .group(&b_icons)
            .build();
        let b_compact = gtk4::ToggleButton::builder()
            .icon_name("view-compact-symbolic")
            .tooltip_text(tr("Compact View"))
            .group(&b_icons)
            .build();
        view_switcher.append(&b_icons);
        view_switcher.append(&b_list);
        view_switcher.append(&b_compact);

        // Search toggle mirrors this pane's search bar both ways.
        let search_ui = crate::search::SearchUi::new();
        let search_toggle = gtk4::ToggleButton::builder()
            .icon_name("edit-find-symbolic")
            .tooltip_text(tr("Search"))
            .build();
        search_toggle
            .bind_property("active", &search_ui.bar, "search-mode-enabled")
            .bidirectional()
            .sync_create()
            .build();

        let nav = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        nav.append(&back);
        nav.append(&forward);
        nav.append(&up);
        nav.append(&path_stack);
        nav.append(&view_switcher);
        nav.append(&search_toggle);

        // The pane's own terminal docked under its file view. The
        // terminal child keeps its pixel height on resize — only the
        // file area grows and shrinks.
        let terminal = crate::terminal_panel::TerminalPanel::new();
        let vpaned = gtk4::Paned::builder()
            .orientation(gtk4::Orientation::Vertical)
            .start_child(&file_view.widget)
            .end_child(&terminal.widget)
            .vexpand(true)
            .build();
        vpaned.set_resize_start_child(true);
        vpaned.set_resize_end_child(false);
        terminal
            .widget
            .set_visible(crate::settings::terminal_panel_visible());

        let widget = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        widget.append(&nav);
        widget.append(&search_ui.bar);
        widget.append(&vpaned);

        let this = Rc::new(Self {
            widget,
            file_view: file_view.clone(),
            pathbar,
            location_entry,
            path_stack: path_stack.clone(),
            search_ui,
            view_switcher: [b_icons.clone(), b_list.clone(), b_compact.clone()],
            terminal,
            vpaned,
            back_button: back.clone(),
            forward_button: forward.clone(),
            back_stack: Rc::new(RefCell::new(Vec::new())),
            forward_stack: Rc::new(RefCell::new(Vec::new())),
            nav_notify: Rc::new(RefCell::new(Vec::new())),
            interact_notify: Rc::new(RefCell::new(Vec::new())),
            term_pos_restored: std::cell::Cell::new(false),
        });

        wiring::wire_nav(&this, &back, &forward, &up, &path_stack);
        wiring::wire_activation(&this);
        wiring::wire_view_switcher(&this, [&b_icons, &b_list, &b_compact]);
        crate::search::wire_pane(&this);
        wiring::wire_interact(&this);
        wiring::wire_terminal(&this);

        this.navigate_to(location);
        this
    }

    /// Navigate to `location`, recording history.
    pub fn navigate_to(&self, location: &gio::File) {
        if let Some(current) = self.file_view.location() {
            if current != *location {
                self.back_stack.borrow_mut().push(current);
                self.forward_stack.borrow_mut().clear();
            }
        }
        self.show_location(location);
    }

    /// Navigate without touching history (back/forward reuse this).
    pub fn show_location(&self, location: &gio::File) {
        // An open search ends on every navigation — the new location
        // loads its own directory model.
        self.search_ui.deactivate();
        self.file_view.set_location(location);
        self.pathbar.set_location(location);
        self.terminal.set_location(Some(location));
        crate::zoom::load_pane(self, location);
        self.update_nav_sensitivity();
        for f in self.nav_notify.borrow().iter() {
            f();
        }
    }

    pub fn location(&self) -> Option<gio::File> {
        self.file_view.location()
    }

    /// The owning tab listens here to refresh shared widgets (title,
    /// status line) when this pane navigates while active.
    pub fn connect_nav_notify<F: Fn() + 'static>(&self, f: F) {
        self.nav_notify.borrow_mut().push(Box::new(f));
    }

    /// The owning tab listens here to mark this pane active on any
    /// pointer interaction inside it.
    pub fn connect_interact_notify<F: Fn() + 'static>(&self, f: F) {
        self.interact_notify.borrow_mut().push(Box::new(f));
    }

    /// Fire the interaction listeners — called by the pane's capture-
    /// phase press observer and by the side-button hit-test.
    pub(crate) fn emit_interact(&self) {
        for f in self.interact_notify.borrow().iter() {
            f();
        }
    }

    /// Focus the text location entry (Ctrl+L on the active pane):
    /// flip the stack to the entry page, then focus and select.
    pub fn focus_location_entry(&self) {
        self.location_entry
            .set_text(&self.location().map(|f| display_uri(&f)).unwrap_or_default());
        self.location_entry.set_visible(true);
        self.path_stack.set_visible_child_name("entry");
        self.location_entry.grab_focus();
        self.location_entry.select_region(0, -1);
    }

    /// Switch this pane's view mode through its own switcher so the
    /// pressed button and the shown renderer always agree.
    pub fn set_view_mode(&self, mode: crate::file_view::ViewMode) {
        let idx = match mode {
            crate::file_view::ViewMode::Icons => 0,
            crate::file_view::ViewMode::List => 1,
            crate::file_view::ViewMode::Compact => 2,
        };
        if !self.view_switcher[idx].is_active() {
            self.view_switcher[idx].set_active(true);
        } else {
            self.file_view.set_view_mode(mode);
        }
    }

    /// Show or hide this pane's terminal. Height restore is deferred
    /// to the first allocation.
    pub(crate) fn set_terminal_visible(&self, on: bool) {
        self.terminal.set_visible(on);
    }

    fn update_nav_sensitivity(&self) {
        self.back_button.set_sensitive(self.can_back());
        self.forward_button.set_sensitive(self.can_forward());
    }
}

/// Render a gio::File for the location entry: local paths stay paths,
/// virtual locations keep their URI.
fn display_uri(file: &gio::File) -> String {
    file.path()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| file.uri().to_string())
}

/// Small helper for identical navigation buttons.
fn nav_button(icon: &str, tooltip: &str) -> gtk4::Button {
    gtk4::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .build()
}
