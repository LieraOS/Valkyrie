// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// UI glue for archive mounts: opening an archive like a folder
// (mount + navigate), pinning it as a persistent drive, ejecting a
// mounted archive, and the shared password prompt used for both
// mounting and extracting encrypted archives.

use gtk4::prelude::*;
use gtk4::{gio, glib};
use std::path::PathBuf;
use std::rc::Rc;

use crate::archive_mount as am;
use crate::i18n::tr;

/// Transient parent window for dialogs, derived from the widget the
/// user interacted with.
fn window_of(widget: &gtk4::Widget) -> Option<gtk4::Window> {
    widget
        .root()
        .and_then(|r| r.downcast::<gtk4::Window>().ok())
}

/// Show an error in the application's standard alert style.
fn show_error(widget: &gtk4::Widget, title: &str, detail: &str) {
    let d = gtk4::AlertDialog::builder()
        .message(title)
        .detail(detail)
        .buttons([tr("OK")])
        .build();
    d.show(window_of(widget).as_ref());
}

/// Ask for an archive password. `done` receives `Some(password)` on
/// OK or `None` when the user cancels. Reused by mount and extract.
pub fn ask_password(
    widget: &gtk4::Widget,
    archive_name: &str,
    done: impl FnOnce(Option<String>) + 'static,
) {
    let dialog = gtk4::Window::builder()
        .modal(true)
        .title(tr("Password required"))
        .default_width(340)
        .build();
    if let Some(win) = window_of(widget) {
        dialog.set_transient_for(Some(&win));
    }

    let page = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    page.set_margin_top(14);
    page.set_margin_bottom(14);
    page.set_margin_start(14);
    page.set_margin_end(14);
    page.append(
        &gtk4::Label::builder()
            .label(format!(
                "{} „{}“",
                tr("Enter the password for"),
                archive_name
            ))
            .xalign(0.0)
            .wrap(true)
            .build(),
    );
    let entry = gtk4::PasswordEntry::new();
    entry.set_show_peek_icon(true);
    page.append(&entry);

    let buttons = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    buttons.set_halign(gtk4::Align::End);
    let cancel = gtk4::Button::with_label(&tr("Cancel"));
    let ok = gtk4::Button::with_label(&tr("OK"));
    ok.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&ok);
    page.append(&buttons);
    dialog.set_child(Some(&page));

    let done = Rc::new(RefCellCell(std::cell::RefCell::new(Some(done))));
    let d2 = dialog.clone();
    cancel.connect_clicked(move |_| d2.close());
    let finish = {
        let dialog = dialog.clone();
        let done = done.clone();
        let entry = entry.clone();
        move || {
            let pw = entry.text().to_string();
            dialog.close();
            if let Some(done) = done.take() {
                done(Some(pw));
            }
        }
    };
    ok.connect_clicked({
        let finish = finish.clone();
        move |_| finish()
    });
    entry.connect_activate(move |_| finish());
    // Closing the window without OK cancels the flow.
    dialog.connect_close_request({
        let done = done.clone();
        move |_| {
            if let Some(done) = done.take() {
                done(None);
            }
            glib::Propagation::Proceed
        }
    });
    dialog.present();
}

/// Thin Rc+RefCell wrapper so the `FnOnce` password callback can be
/// shared between the OK button, Enter in the entry and the window
/// close signal — whichever fires first consumes it.
struct RefCellCell<F>(std::cell::RefCell<Option<F>>);

impl<F> RefCellCell<F> {
    /// Consumes the callback exactly once — every later signal gets
    /// `None` and stays silent.
    fn take(&self) -> Option<F> {
        self.0.borrow_mut().take()
    }
}

/// Mount `archive` on a worker thread (archivemount can take a
/// moment indexing large files), register it on the main loop, then
/// run `on_mounted` with the mountpoint. Errors surface as an alert.
fn mount_async(
    widget: gtk4::Widget,
    archive: PathBuf,
    drive: bool,
    password: Option<String>,
    on_mounted: impl FnOnce(PathBuf) + 'static,
) {
    let (tx, rx) = std::sync::mpsc::channel::<Result<PathBuf, String>>();
    let archive2 = archive.clone();
    std::thread::spawn(move || {
        crate::job_priority::background();
        let _ = tx.send(am::spawn_mount(&archive2, password.as_deref()));
    });
    glib::source::idle_add_local_once(move || {
        match rx
            .recv()
            .unwrap_or_else(|_| Err("mount worker died".into()))
        {
            Ok(mnt) => on_mounted(am::register(&archive, mnt, drive)),
            Err(e) => show_error(&widget, &tr("Mounting failed"), &e),
        }
    });
}

/// Open `file` like a directory: mount it (prompting for a password
/// when the archive is encrypted) and navigate `open` into the
/// mountpoint. An already-mounted archive navigates directly.
pub fn open_archive(widget: &gtk4::Widget, file: &gio::File, open: impl Fn(gio::File) + 'static) {
    let Some(archive) = file.path() else {
        // Non-local archives cannot be FUSE-mounted — fall back to
        // whatever application claims the type.
        crate::browser_tab::open_with_default(file);
        return;
    };
    if let Some(mnt) = am::mounted_at(&archive) {
        am::touch(&archive);
        open(gio::File::for_path(mnt));
        return;
    }
    let open = Rc::new(open);
    let widget = widget.clone();
    if crate::archive::needs_password(&archive) {
        let name = file
            .basename()
            .map(|b| b.to_string_lossy().into_owned())
            .unwrap_or_default();
        let w2 = widget.clone();
        ask_password(&widget, &name, move |pw| {
            let Some(pw) = pw else { return };
            let open = open.clone();
            mount_async(w2.clone(), archive.clone(), false, Some(pw), move |mnt| {
                am::touch(&archive);
                open(gio::File::for_path(mnt));
            });
        });
    } else {
        mount_async(widget, archive.clone(), false, None, move |mnt| {
            am::touch(&archive);
            open(gio::File::for_path(mnt));
        });
    }
}

/// Pin `file` as a persistent drive mount (context-menu entry).
/// Encrypted archives get the same password prompt as browsing.
pub fn mount_drive(widget: &gtk4::Widget, file: &gio::File) {
    let Some(archive) = file.path() else { return };
    // An already-mounted archive needs no password — mount() just
    // upgrades its browse mount to a persistent drive.
    if am::mounted_at(&archive).is_none() && crate::archive::needs_password(&archive) {
        let name = file
            .basename()
            .map(|b| b.to_string_lossy().into_owned())
            .unwrap_or_default();
        let w2 = widget.clone();
        ask_password(&widget, &name, move |pw| {
            let Some(pw) = pw else { return };
            mount_async(w2.clone(), archive.clone(), true, Some(pw), |_| {});
        });
    } else {
        mount_async(widget.clone(), archive, true, None, |_| {});
    }
}

/// Release the mount `archive` belongs to (sidebar eject, context
/// menu "Unmount Drive"). Shows an alert when the unmount fails.
pub fn unmount_archive(widget: &gtk4::Widget, archive: &gio::File) {
    let Some(path) = archive.path() else { return };
    let widget = widget.clone();
    am::unmount(path, move |result| {
        if let Err(e) = result {
            show_error(&widget, &tr("Unmounting failed"), &e);
        }
    });
}
