// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// One shared answer to "is this press on a file row?" — used by the
// click-to-clear handlers, the rubber-band start denial and the
// background context menu. The old per-caller implementations each
// walked the picked widget's ancestors looking for the content box
// marker, which disagrees with GTK's own hit semantics in every dead
// spot: GtkListBase hit-tests rows geometrically by the row widget's
// rectangle, but the row rectangle is up to twice as tall as the
// content box inside it (35 px row vs. 19 px cell in the details
// list). Ctrl-clicks landing in that padding toggled the row in GTK
// while the app treated the same press as background and wiped the
// whole multi-selection — the "selection collapses at random" bug.
//
// Empirically verified widget structure (GTK 4.x):
//   GtkGridView   -> rows are DIRECT children (depth 1)
//   GtkColumnView -> header row + GtkColumnListView body host; rows
//                    are children of the body host (depth 2)
// The depth difference is keyed off the public widget type, never
// off internal type names.

use gtk4::prelude::*;

/// What a pressed point means for selection bookkeeping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    /// Inside a file row's rectangle — GTK will handle selection.
    Row,
    /// Genuine empty space — clicking here may clear the selection.
    Background,
    /// Scrollbars, popovers, the header — neither clear nor band.
    Chrome,
}

/// Depth below the view widget at which row widgets live.
fn row_depth(view: &gtk4::Widget) -> usize {
    if view.is::<gtk4::ColumnView>() {
        2
    } else {
        1
    }
}

/// True when climbing exactly `depth` parents from `w` lands on `view`.
fn climbs_to(w: &gtk4::Widget, view: &gtk4::Widget, depth: usize) -> bool {
    let mut cur = w.clone();
    for _ in 0..depth {
        let Some(p) = cur.parent() else {
            return false;
        };
        cur = p;
    }
    cur == *view
}

/// Whether the subtree below `w` holds a position-tagged content
/// box — the body host does, the header does not. Bounded scan:
/// content boxes sit at most five levels deep inside their rows.
fn has_pos_descendant(w: &gtk4::Widget, depth: u8) -> bool {
    if depth == 0 {
        return false;
    }
    if w.widget_name() == crate::view_widgets::ROW_MARKER {
        return true;
    }
    let mut child = w.first_child();
    while let Some(c) = child {
        if has_pos_descendant(&c, depth - 1) {
            return true;
        }
        child = c.next_sibling();
    }
    false
}

/// Classify a press by the chain of the picked widget. `picked` is
/// the result of pick() at the press point in any consistent
/// coordinate space — only ancestry matters, not coordinates.
pub fn zone(picked: &gtk4::Widget, view: &gtk4::Widget) -> Zone {
    let columnar = view.is::<gtk4::ColumnView>();
    let depth = row_depth(view);
    let mut cur = Some(picked.clone());
    while let Some(w) = cur {
        if w.is::<gtk4::Scrollbar>() || w.is::<gtk4::Popover>() || w.is::<gtk4::Window>() {
            return Zone::Chrome;
        }
        if w == *view {
            break;
        }
        if columnar && w.parent().as_ref() == Some(view) {
            // A direct child of the ColumnView: the header row or the
            // body host. The header is neutral chrome for our purposes
            // (no clearing, no banding); the body host only matters in
            // the empty strip below all rows, which is background —
            // so only the pos-less header counts as a hit here.
            if !has_pos_descendant(&w, 5) {
                return Zone::Row;
            }
        }
        if climbs_to(&w, view, depth) {
            return Zone::Row;
        }
        cur = w.parent();
    }
    Zone::Background
}

/// Run `f` on every realized row widget of the view. Depth-1 views
/// hand out their direct children; the ColumnView's rows live one
/// level deeper. Header widgets walked through on the way carry no
/// position tag, so callers filtering by row_position() skip them
/// for free.
pub fn for_each_row(view: &gtk4::Widget, mut f: impl FnMut(&gtk4::Widget)) {
    let depth = row_depth(view);
    let mut child = view.first_child();
    while let Some(c) = child {
        if depth == 1 {
            f(&c);
        } else {
            let mut grand = c.first_child();
            while let Some(g) = grand {
                f(&g);
                grand = g.next_sibling();
            }
        }
        child = c.next_sibling();
    }
}

/// The model position a row is bound to — the first position tag
/// anywhere in the row's subtree. All content boxes of one row share
/// the same position, so the first hit is authoritative.
pub fn row_position(row: &gtk4::Widget, depth: u8) -> Option<u32> {
    if depth == 0 {
        return None;
    }
    let mut child = row.first_child();
    while let Some(c) = child {
        unsafe {
            if let Some(pos) = c.data::<u32>("valkyrie-pos") {
                return Some(*pos.as_ptr());
            }
        }
        if let Some(pos) = row_position(&c, depth - 1) {
            return Some(pos);
        }
        child = c.next_sibling();
    }
    None
}
#[cfg(test)]
mod tests {
    //! Structural verification of the zone classification against
    //! realized GTK widgets, run on the shared GTK thread — None
    //! means "no display", i.e. the test skips on headless runners
    //! (xvfb-run cargo test covers it there).

    use super::*;

    /// Build the exact factory structure the file views use — a
    /// position-tagged content box inside each row — and return the
    /// view widget plus its window.
    fn build(kind: &str) -> (gtk4::Window, gtk4::Widget) {
        let window = gtk4::Window::new();
        window.set_default_size(1200, 500);
        let scrolled = gtk4::ScrolledWindow::new();
        let store = gtk4::gio::ListStore::new::<gtk4::StringObject>();
        for i in 0..3 {
            store.append(&gtk4::StringObject::new(&format!("file{i}.txt")));
        }
        let factory = gtk4::SignalListItemFactory::new();
        factory.connect_setup(move |_, item| {
            let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
            let box_ = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            box_.set_widget_name(crate::view_widgets::ROW_MARKER);
            box_.append(&gtk4::Image::new());
            box_.append(&gtk4::Label::new(None));
            item.set_child(Some(&box_));
        });
        factory.connect_bind(move |_, item| {
            let item = item.downcast_ref::<gtk4::ListItem>().unwrap();
            if let Some(box_) = item.child().and_downcast::<gtk4::Box>() {
                unsafe { box_.set_data("valkyrie-pos", item.position()) };
                if let Some(s) = item.item().and_downcast::<gtk4::StringObject>() {
                    if let Some(l) = box_
                        .first_child()
                        .and_then(|w| w.next_sibling())
                        .and_downcast::<gtk4::Label>()
                    {
                        l.set_label(&s.string());
                    }
                }
            }
        });
        let sel = gtk4::MultiSelection::new(Some(store));
        let view: gtk4::Widget = if kind == "grid" {
            gtk4::GridView::new(Some(sel), Some(factory)).upcast()
        } else {
            let cv = gtk4::ColumnView::new(Some(sel));
            cv.append_column(
                &gtk4::ColumnViewColumn::builder()
                    .title("Name")
                    .factory(&factory)
                    .fixed_width(240)
                    .build(),
            );
            cv.upcast()
        };
        scrolled.set_child(Some(&view));
        window.set_child(Some(&scrolled));
        window.present();
        let ctx = gtk4::glib::MainContext::default();
        for _ in 0..200 {
            ctx.iteration(false);
        }
        (window, view)
    }

    /// One test body covers every case — GTK objects stay on the
    /// single shared thread the testkit provides.
    #[test]
    fn zone_classification_matches_row_geometry() {
        crate::testkit::on_gtk(|| {
            for kind in ["grid", "column"] {
                let (window, view) = build(kind);
                let mut first_row = None;
                for_each_row(&view, |row| {
                    if first_row.is_none() && row_position(row, 5).is_some() {
                        first_row = Some(row.clone());
                    }
                });
                let row = first_row.unwrap_or_else(|| panic!("{kind}: no realized rows"));
                let bounds = row.compute_bounds(&view).expect("row bounds");
                let classify = |x: f64, y: f64| {
                    view.pick(x, y, gtk4::PickFlags::DEFAULT)
                        .map(|p| zone(&p, &view))
                };

                // 1. row centre is a row in every view.
                let cx = f64::from(bounds.x() + bounds.width() / 2.0);
                let cy = f64::from(bounds.y() + bounds.height() / 2.0);
                assert_eq!(classify(cx, cy), Some(Zone::Row), "{kind}: centre");

                // 2. THE regression probe: dead padding inside the row
                // rectangle (top edge + 2px). GTK toggles the row on
                // presses here — classifying it as background is what
                // wiped multi-selections at seemingly random clicks.
                let pad_y = f64::from(bounds.y()) + 2.0;
                assert_eq!(
                    classify(cx, pad_y),
                    Some(Zone::Row),
                    "{kind}: padding strip must be a row"
                );

                // 3. empty space below the rows is background — the
                // one place a plain click may clear the selection.
                if let Some(p) = view.pick(
                    20.0,
                    f64::from(view.height()) - 6.0,
                    gtk4::PickFlags::DEFAULT,
                ) {
                    assert_eq!(
                        zone(&p, &view),
                        Zone::Background,
                        "{kind}: below-rows must be background"
                    );
                }
                window.close();
            }
        });
    }
}
