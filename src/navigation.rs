// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// Mouse side-button navigation (back/forward) with per-pane hit
// testing: the button acts on the pane UNDER THE POINTER, not on
// whichever pane happens to be active. Everything else navigation-
// related lives inside the panes themselves (see pane_view::wiring).

use gtk4::prelude::*;
use gtk4::glib;

use crate::browser_tab::BrowserTab;
use crate::browser_tab::split::ActivePane;

/// Connect the side-button handling for a tab. Mouse buttons 8 and 9
/// mean back and forward.
///
/// A plain GestureClick cannot be used here: GTK routes mouse button
/// 8/9 sequences to widgets listening on "any" buttons (list rows even
/// activate on them), and the shared NULL event-sequence bookkeeping
/// then loses the accounting — the next normal click is swallowed
/// ("Broken accounting of active state"). Instead the events are
/// consumed one level earlier by an EventControllerLegacy in the
/// capture phase: no widget ever sees the press/release pair, the
/// stale state cannot form, and navigation fires off the release.
///
/// The controller is attached to the TOPLEVEL, not the tab widget:
/// once GTK's leaked implicit grab retargets events onto a widget
/// outside the tab subtree (a side-button press over the sidebar,
/// the header area, dead space), a tab-scoped controller never sees
/// the release again — no navigation, and the revoke trick below
/// never runs. Every tab adds its own controller; the mapped guard
/// makes only the visible tab respond.
pub fn wire_side_buttons(tab: &BrowserTab) {
    let legacy = std::rc::Rc::new(gtk4::EventControllerLegacy::new());
    legacy.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let t = tab.clone();
    legacy.connect_event(move |_, event| {
        let Some(button) = event
            .downcast_ref::<gtk4::gdk::ButtonEvent>()
            .map(gtk4::gdk::ButtonEvent::button)
        else {
            return glib::Propagation::Proceed;
        };
        if !matches!(button, 8 | 9) {
            return glib::Propagation::Proceed;
        }
        if !t.widget.is_mapped() {
            // Inactive tab sharing the same toplevel — leave the
            // event for the visible tab's controller.
            return glib::Propagation::Proceed;
        }
        if event.event_type() == gtk4::gdk::EventType::ButtonRelease {
            // Work around a GTK bug (present in 4.18 and still in
            // 4.24): handle_pointing_event() creates an implicit
            // pointer-focus grab on EVERY button press, but only
            // clears it when the released button is 1-5 —
            // GdkModifierType has no bits for buttons 6+. A button-
            // 8/9 release therefore leaks the grab and the next
            // regular click is routed to the stale grab target
            // instead of the widget under the pointer — i.e.
            // swallowed. The only public lever to drop that grab is
            // a widget grab on a widget that is NOT a descendant of
            // the stale target: _gtk_window_group_add_grab() revokes
            // exactly those implicit grabs. A mapped Popover adds a
            // grab via gtk_grab_add internally — ours is invisible
            // (1px, opacity 0) and pops itself down the instant it
            // maps.
            revoke_stale_pointer_grab(&t);

            // The hit-test: which pane is the pointer over? That pane
            // navigates AND becomes active — the user pointed at it,
            // they meant it. Over foreign territory (sidebar, dead
            // space) the active pane keeps the behaviour users know.
            let hit = event.position().and_then(|(x, y)| t.pane_at(x, y));
            let back = button == 8;
            let t2 = t.clone();
            // Idle-deferred so the model swap cannot happen while the
            // event is still mid-dispatch.
            glib::idle_add_local_once(move || {
                if let Some(which) = hit {
                    t2.active_pane.set(which);
                    crate::zoom::sync_scale(&t2);
                }
                if back {
                    t2.go_back();
                } else {
                    t2.go_forward();
                }
            });
        }
        glib::Propagation::Stop
    });
    // The tab is not yet inside a toplevel at wiring time — attach on
    // first map (one-shot, every later map is a no-op).
    let attached = std::cell::Cell::new(false);
    tab.widget.connect_map(move |w| {
        if attached.replace(true) {
            return;
        }
        if let Some(root) = w.root() {
            root.add_controller((*legacy).clone());
        }
    });
}

impl BrowserTab {
    /// Which pane contains the surface point `(x, y)` — the hit-test
    /// behind side-button routing. Coordinates are surface-relative;
    /// each pane's widget computes the transform itself.
    pub(crate) fn pane_at(&self, x: f64, y: f64) -> Option<ActivePane> {
        let root = self.widget.root()?.upcast::<gtk4::Widget>();
        let point = gtk4::graphene::Point::new(x as f32, y as f32);
        let hit = |widget: &gtk4::Widget| -> bool {
            let Some(local) = root.compute_point(widget, &point) else {
                return false;
            };
            local.x() >= 0.0
                && local.y() >= 0.0
                && local.x() < widget.width() as f32
                && local.y() < widget.height() as f32
        };
        if hit(self.primary.widget.upcast_ref()) {
            return Some(ActivePane::Primary);
        }
        if let Some(pane) = self.secondary.borrow().as_ref() {
            if hit(pane.widget.upcast_ref()) {
                return Some(ActivePane::Secondary);
            }
        }
        None
    }
}

/// Drop GTK's leaked implicit pointer-focus grab after a side-button
/// (8/9) sequence. `handle_pointing_event()` grabs the pointer focus on
/// every button press but only clears the grab when the released
/// button is 1-5, so a back/forward click leaks a grab that swallows
/// the next regular click. The only public API that forces gtkwindow
/// to revoke it is adding a widget grab on a widget that is not a
/// descendant of the stale target — a mapped GtkPopover does exactly
/// that internally (gtk_popover_map → gtk_grab_add →
/// _gtk_window_group_add_grab → gtk_window_maybe_revoke_implicit_grab).
///
/// The popover is parented to the TOPLEVEL, not the tab: the ancestor
/// check inside maybe_revoke rejects a revoke whenever the stale
/// target sits ABOVE the popover's parent chain — a press on empty
/// space can pick the tab widget itself (or higher), which made a
/// tab-parented popover silently useless and the window permanently
/// dead. With the window as parent the only stale target the trick
/// cannot cover is the window widget itself, which picking virtually
/// never returns.
///
/// The popover is invisible (1x1 px, fully transparent) and unmaps
/// itself on ::map, so the whole add+remove cycle is invisible and
/// finishes inside one frame.
fn revoke_stale_pointer_grab(tab: &BrowserTab) {
    thread_local! {
        // One popover per toplevel — a popover only revokes grabs in
        // its own window (maybe_revoke skips foci of other toplevels),
        // and a widget can have only one parent.
        static POPOVERS: std::cell::RefCell<
            std::collections::HashMap<usize, gtk4::Popover>,
        > = std::cell::RefCell::new(std::collections::HashMap::new());
    }
    POPOVERS.with(|slot| {
        let parent: gtk4::Widget = match tab.widget.root() {
            Some(root) => root.upcast(),
            // Not yet inside a toplevel — there cannot be a pointer
            // grab to revoke anyway.
            None => return,
        };
        let key = parent.as_ptr() as usize;
        let popover = slot
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| {
                let pop = gtk4::Popover::new();
                pop.set_parent(&parent);
                pop.set_has_arrow(false);
                // NOTE: autohide must stay TRUE — gtk_popover_map only
                // calls gtk_grab_add() (the grab that revokes GTK's
                // leaked implicit grab) when autohide is enabled.
                pop.set_opacity(0.0);
                pop.set_pointing_to(Some(&gtk4::gdk::Rectangle::new(0, 0, 1, 1)));
                pop.set_child(Some(&gtk4::Box::new(gtk4::Orientation::Vertical, 0)));
                // gtk_grab_add runs inside gtk_popover_map — pop down
                // again immediately so no surface stays visible.
                pop.connect_map(|p| p.popdown());
                pop
            })
            .clone();
        popover.popup();
    });
}
