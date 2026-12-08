// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// "Mounted Archives" sidebar section: one row per archive the user
// pinned as a drive — icon, archive name, eject button. The section
// always sits at the very bottom, so its rebuild never fights the
// devices/bookmarks rebuilds (those insert before fixed headers).
// Rebuilt on every archive-mount change.

use gtk4::gio;
use gtk4::prelude::*;

use super::{Sidebar, SidebarTarget};
use crate::archive_mount as am;
use crate::i18n::tr;

/// Widget-name tag on every row this section owns (header + entries)
/// so a rebuild can sweep them regardless of position.
const ROW_TAG: &str = "valkyrie-archive-row";

impl Sidebar {
    /// Rebuild the mounted-archive rows — appended after all other
    /// sections. Called once at populate and on every
    /// `archive_mount::connect_changed` notification.
    pub(super) fn rebuild_archives(&self) {
        // Sweep every row tagged as ours (header + entries).
        let mut remove: Vec<gtk4::ListBoxRow> = Vec::new();
        let mut child = self.list.first_child();
        while let Some(w) = child {
            let next = w.next_sibling();
            if w.widget_name() == ROW_TAG {
                if let Ok(row) = w.downcast::<gtk4::ListBoxRow>() {
                    remove.push(row);
                }
            }
            child = next;
        }
        for row in &remove {
            self.list.remove(row);
        }
        self.targets
            .borrow_mut()
            .retain(|(r, _)| !remove.contains(r));

        let drives = am::drives();
        if drives.is_empty() {
            return;
        }

        let header = self.add_header(&tr("Mounted Archives"));
        header.set_widget_name(ROW_TAG);
        for (archive, mnt) in drives {
            let name = archive
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let row = self.make_row(
                &gio::ThemedIcon::new("drive-harddisk-symbolic").into(),
                &name,
            );
            row.set_widget_name(ROW_TAG);
            row.set_tooltip_text(Some(&archive.to_string_lossy()));
            self.append_archive_eject(&row, &archive);
            self.list.append(&row);
            // Clicking the row navigates into the live FUSE mount.
            self.targets
                .borrow_mut()
                .push((row, SidebarTarget::Location(gio::File::for_path(mnt))));
        }
    }

    /// Small eject button on the right edge of an archive-drive row —
    /// same visual affordance as the device unmount button. Fires the
    /// async archive unmount; the changed-notification rebuilds the
    /// section on success.
    fn append_archive_eject(&self, row: &gtk4::ListBoxRow, archive: &std::path::Path) {
        let Some(box_) = row.child().and_downcast::<gtk4::Box>() else {
            return;
        };
        let button = gtk4::Button::builder()
            .icon_name("media-eject-symbolic")
            .has_frame(false)
            .valign(gtk4::Align::Center)
            .tooltip_text(tr("Unmount"))
            .build();
        let archive = archive.to_path_buf();
        let widget = box_.clone().upcast::<gtk4::Widget>();
        button.connect_clicked(move |b| {
            b.set_sensitive(false);
            crate::archive_mount_ui::unmount_archive(&widget, &gio::File::for_path(&archive));
        });
        box_.append(&button);
    }
}
