// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// One browser tab: a horizontal paned holding one or two fully
// self-contained PaneViews (see pane_view.rs), the shared status bar
// with the zoom slider and the enumeration-error banner. The tab owns
// no navigation or view state of its own — every tab-level operation
// (menu actions, shortcuts) delegates to the ACTIVE pane.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;

pub(crate) type TitleCallbacks = Rc<RefCell<Vec<Box<dyn Fn(&BrowserTab)>>>>;

pub(crate) mod close;
pub(crate) mod inflight;
mod nav_state;
pub(crate) mod split;
mod status_text;

use crate::file_view::FileView;
use crate::i18n::tr;
use crate::pane_view::PaneView;

/// Everything that lives inside a single notebook page.
#[derive(Clone)]
pub struct BrowserTab {
    pub widget: gtk4::Box,
    /// The primary pane — always present, occupying the paned's start
    /// slot. Structurally identical to the secondary pane.
    pub(crate) primary: Rc<PaneView>,
    pub(crate) status: gtk4::Label,
    /// Zoom slider in the status row; acts on the active pane.
    /// `zoom_loading` suppresses the write-back while a per-directory
    /// value is being applied.
    pub(crate) zoom_scale: gtk4::Scale,
    pub(crate) zoom_loading: Rc<Cell<bool>>,
    /// Split view (F3): the horizontal paned hosting the primary pane
    /// plus — while split — a secondary one.
    pub(crate) split_paned: gtk4::Paned,
    /// Banner shown when directory enumeration fails (e.g. no read
    /// permission) — replaces the misleadingly empty view.
    pub(crate) error_banner: gtk4::Box,
    /// The banner's message label — kept beside the banner so
    /// `set_enum_error` can retext it for each new failure.
    pub(crate) error_label: gtk4::Label,
    pub(crate) title: Rc<RefCell<String>>,
    pub(crate) title_notify: TitleCallbacks,
    /// Forwarded option-change notifications of both panes — the
    /// menubar resyncs through these.
    pub(crate) options_notify: crate::file_view::OptionsCallbacks,
    /// Rc-shared like title: BrowserTab is cloned freely
    /// (action handlers, callbacks) and every clone must observe the
    /// same split state — a per-clone cell would drop the pane with
    /// the temporary clone that toggled it.
    pub(crate) secondary: Rc<RefCell<Option<Rc<PaneView>>>>,
    pub(crate) active_pane: Rc<Cell<split::ActivePane>>,
}

impl BrowserTab {
    /// Build a tab showing `location`.
    pub fn new(location: &gio::File) -> Self {
        let container = gtk4::Box::new(gtk4::Orientation::Vertical, 0);

        // Enumeration-error banner: hidden until a directory model
        // reports a failed listing (e.g. no read permission) — a
        // successful pass hides it again.
        let error_banner = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        error_banner.add_css_class("error-banner");
        error_banner.set_visible(false);
        let warn_icon = gtk4::Image::from_icon_name("dialog-warning-symbolic");
        let error_label = gtk4::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build();
        let error_close = gtk4::Button::from_icon_name("window-close-symbolic");
        error_close.add_css_class("flat");
        {
            let banner = error_banner.clone();
            error_close.connect_clicked(move |_| banner.set_visible(false));
        }
        error_banner.append(&warn_icon);
        error_banner.append(&error_label);
        error_banner.append(&error_close);
        container.append(&error_banner);

        // --- The panes ---
        let primary = PaneView::new(location);
        primary.widget.set_hexpand(true);
        let split_paned = gtk4::Paned::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .start_child(&primary.widget)
            .vexpand(true)
            .build();
        split_paned.set_resize_start_child(true);
        split_paned.set_resize_end_child(true);
        container.append(&split_paned);

        let status = gtk4::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .margin_start(8)
            .margin_end(8)
            .margin_top(2)
            .margin_bottom(2)
            .build();
        status.add_css_class("dim-label");
        status.set_hexpand(true);

        // Zoom slider in the status row — per-directory size of the
        // ACTIVE pane, persisted in the private ini store.
        let zoom_scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 16.0, 320.0, 8.0);
        zoom_scale.set_width_request(140);
        zoom_scale.set_valign(gtk4::Align::Center);
        zoom_scale.set_margin_end(8);
        zoom_scale.set_tooltip_text(Some(&tr("Zoom")));
        let status_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        status_bar.append(&status);
        status_bar.append(&zoom_scale);
        container.append(&status_bar);

        let tab = Self {
            widget: container,
            primary,
            status,
            zoom_scale: zoom_scale.clone(),
            zoom_loading: Rc::new(Cell::new(false)),
            split_paned,
            error_banner,
            error_label,
            title: Rc::new(RefCell::new(String::new())),
            title_notify: Rc::new(RefCell::new(Vec::new())),
            options_notify: Rc::new(RefCell::new(Vec::new())),
            secondary: Rc::new(RefCell::new(None)),
            active_pane: Rc::new(Cell::new(split::ActivePane::Primary)),
        };

        crate::zoom::wire(&tab, &zoom_scale);
        tab.wire_pane_signals(&tab.primary.clone());
        crate::navigation::wire_side_buttons(&tab);

        // The pane already navigated during its own construction —
        // only the tab chrome still needs its first paint.
        tab.update_title();
        tab.update_status();
        tab
    }

    /// Shared per-pane signal plumbing: interactions mark the pane
    /// active, navigation and model changes refresh the tab chrome.
    /// Runs for the primary at construction and for the secondary
    /// when the split opens.
    pub(crate) fn wire_pane_signals(&self, pane: &Rc<PaneView>) {
        let which = if std::ptr::eq(
            Rc::as_ptr(pane).cast::<u8>(),
            Rc::as_ptr(&self.primary).cast::<u8>(),
        ) {
            split::ActivePane::Primary
        } else {
            split::ActivePane::Secondary
        };
        let tab = self.clone();
        pane.connect_interact_notify(move || {
            if tab.active_pane.get() != which {
                tab.active_pane.set(which);
                tab.refresh_after_pane_change();
                crate::zoom::sync_scale(&tab);
                // Menu states mirror the active pane — a pane switch
                // changes what they must display even when nothing
                // else moved.
                for f in tab.options_notify.borrow().iter() {
                    f();
                }
            }
        });
        let tab = self.clone();
        pane.connect_nav_notify(move || {
            // A stale error banner must not bleed into the new
            // location — its model reports success/failure on its own.
            tab.error_banner.set_visible(false);
            tab.error_label.set_text("");
            tab.refresh_after_pane_change();
            // Navigation re-reads the directory zoom — the slider
            // follows when the navigating pane is the active one.
            if tab.active_pane.get() == which {
                crate::zoom::sync_scale(&tab);
            }
        });
        let tab = self.clone();
        pane.file_view.connect_count_notify(move |_| {
            tab.update_status();
        });
        let tab = self.clone();
        pane.file_view.connect_selection_notify(move || {
            tab.update_status();
        });
        let tab = self.clone();
        pane.file_view.connect_options_notify(move || {
            tab.update_status();
        });
        // Enumeration failures get the same banner in both panes —
        // one shared error channel per tab.
        let tab = self.clone();
        pane.file_view
            .connect_error_notify(move |err| tab.set_enum_error(err));
        // Option changes in any pane resync the window's menu states.
        let tab = self.clone();
        pane.file_view.connect_options_notify(move || {
            for f in tab.options_notify.borrow().iter() {
                f();
            }
        });
    }

    /// Navigate to `location`, recording history — on the active pane.
    pub fn navigate_to(&self, location: &gio::File) {
        self.active_pane_view().navigate_to(location);
    }

    /// The pane currently owning tab-level operations — the primary
    /// unless the secondary exists and is active.
    pub(crate) fn active_pane_view(&self) -> Rc<PaneView> {
        if self.active_pane.get() == split::ActivePane::Secondary {
            if let Some(pane) = self.secondary.borrow().as_ref() {
                return pane.clone();
            }
        }
        self.primary.clone()
    }

    /// The FileView of the currently focused pane.
    pub(crate) fn active_view(&self) -> FileView {
        self.active_pane_view().file_view.clone()
    }

    /// Run `f` on each existing pane — explicit app-wide applications
    /// (the preferences dialog) go through this.
    pub(crate) fn for_each_pane(&self, f: impl Fn(&Rc<PaneView>)) {
        f(&self.primary);
        if let Some(pane) = self.secondary.borrow().as_ref() {
            f(pane);
        }
    }

    /// Run `f` on each pane's FileView — refresh both panes.
    pub(crate) fn for_each_view(&self, f: impl Fn(&FileView)) {
        self.for_each_pane(|p| f(&p.file_view));
    }

    /// Show or hide the enumeration-error banner: `Some(err)` after a
    /// failed listing, `None` after a successful one.
    pub(crate) fn set_enum_error(&self, err: Option<&glib::Error>) {
        match err {
            Some(e) => {
                let text = if e.matches(gio::IOErrorEnum::PermissionDenied) {
                    tr("No read permission for this folder").to_string()
                } else {
                    format!("{}: {e}", tr("Cannot display the folder contents"))
                };
                self.error_label.set_text(&text);
                self.error_banner.set_visible(true);
            }
            None => self.error_banner.set_visible(false),
        }
    }

    /// Tab header text: the basename of the active pane's folder.
    pub fn title(&self) -> String {
        self.title.borrow().clone()
    }

    /// Register a callback fired whenever the tab title changes.
    pub fn connect_title_notify<F: Fn(&BrowserTab) + 'static>(&self, f: F) {
        self.title_notify.borrow_mut().push(Box::new(f));
    }

    /// Focus the active pane's text location entry (Ctrl+L).
    pub fn focus_location_entry(&self) {
        self.active_pane_view().focus_location_entry();
    }

    /// Current directory of the focused pane.
    pub fn location(&self) -> Option<gio::File> {
        self.active_pane_view().location()
    }

    /// Flip hidden-file visibility on the active pane (Ctrl+H);
    /// the choice persists as the default for new panes.
    pub fn toggle_hidden(&self) {
        let view = self.active_view();
        view.set_show_hidden(!view.show_hidden());
    }

    // --- Accessors used by the menubar actions: active pane --------

    /// Switch the active pane's view mode through its own switcher.
    pub fn set_view_mode(&self, mode: crate::file_view::ViewMode) {
        self.active_pane_view().set_view_mode(mode);
    }

    /// Which renderer the active pane currently shows.
    pub fn view_mode(&self) -> crate::file_view::ViewMode {
        self.active_view().view_mode()
    }

    pub fn show_hidden(&self) -> bool {
        self.active_view().show_hidden()
    }

    pub fn sort_field(&self) -> crate::view_model::SortField {
        self.active_view().sort_field()
    }

    pub fn sort_descending(&self) -> bool {
        self.active_view().sort_descending()
    }

    /// Files currently selected in the focused pane's view.
    pub fn selected_files(&self) -> Vec<gio::File> {
        self.active_view()
            .selected_objects()
            .iter()
            .map(|o| o.file())
            .collect()
    }

    /// Ctrl+A — select every row in the focused pane's view.
    pub fn select_all(&self) {
        self.active_view().select_all();
    }

    /// Re-enumerate both panes (F5) — refreshes as a diff into their
    /// live stores instead of a rebuild.
    pub fn reload(&self) {
        self.for_each_view(|v| v.refresh());
    }

    /// "New Folder" from the File menu — same dialog as the context menu.
    pub fn create_folder(&self) {
        if let Some(dir) = self.location() {
            crate::create_entry::create_folder(self.widget.upcast_ref(), &dir);
        }
    }

    /// "New Document" from the File menu — empty file via name dialog.
    pub fn create_document(&self) {
        if let Some(dir) = self.location() {
            crate::create_entry::create_document(self.widget.upcast_ref(), &dir, None);
        }
    }

    /// Forward view-option changes so the menubar can resync states.
    /// Fired when ANY pane's options change — the sync reads the
    /// active pane, which is the state the menu must reflect.
    pub fn connect_options_notify<F: Fn() + 'static>(&self, f: F) {
        self.options_notify.borrow_mut().push(Box::new(f));
    }

    /// Menubar setters — act on the active pane, matching what the
    /// menu state displays. The preferences dialog uses
    /// `for_each_pane` instead when it wants app-wide application.
    pub fn set_show_hidden(&self, show: bool) {
        self.active_view().set_show_hidden(show);
    }

    pub fn set_sort_field(&self, field: crate::view_model::SortField) {
        self.active_view().set_sort_field(field);
    }

    pub fn set_sort_descending(&self, descending: bool) {
        self.active_view().set_sort_descending(descending);
    }

    /// Icon size of the active pane — the zoom slider is tab-level.
    pub(crate) fn set_icon_size(&self, px: i32) {
        self.active_view().set_icon_size(px);
    }

    fn update_title(&self) {
        let name = self
            .location()
            .map(|f| {
                f.basename()
                    .map(|b| b.to_string_lossy().into_owned())
                    .unwrap_or_else(|| f.uri().to_string())
            })
            .unwrap_or_else(|| tr("Valkyrie"));
        *self.title.borrow_mut() = name;
        for f in self.title_notify.borrow().iter() {
            f(self);
        }
    }
}

/// Shared "activate a file" handler: dirs are navigated by the caller,
/// plain files open with their default application.
pub fn open_with_default(file: &gio::File) {
    // launch_default_for_uri resolves the handler for the file's URI
    // scheme and mime type itself — no explicit AppInfo query needed.
    let _ = gio::AppInfo::launch_default_for_uri(&file.uri(), None::<&gio::AppLaunchContext>);
}
