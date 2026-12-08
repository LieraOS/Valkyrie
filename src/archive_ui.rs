// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// "Compress…" dialog: archive name, format (zip / tar.gz / 7z),
// destination folder and optional password protection. Encryption
// is offered for zip (AES-256) and 7z (with encrypted headers);
// tar formats cannot be encrypted so the fields disable themselves
// there. Extraction lives in archive_extract.rs.

use gtk4::prelude::*;
use gtk4::{gio, glib};
use std::cell::RefCell;
use std::rc::Rc;

use crate::i18n::tr;

fn window_of(widget: &gtk4::Widget) -> Option<gtk4::Window> {
    widget
        .root()
        .and_then(|r| r.downcast::<gtk4::Window>().ok())
}

pub fn compress_dialog(parent: &gtk4::Widget, files: &[gio::File]) {
    if files.is_empty() {
        return;
    }
    let first = files[0].clone();
    let Some(dir) = first.parent() else {
        return;
    };
    // The destination folder — defaults to the selection's parent,
    // changeable via the folder button.
    let dest_dir = Rc::new(RefCell::new(dir.clone()));

    let dialog = gtk4::Window::builder()
        .modal(false)
        .title(tr("Create Archive"))
        .default_width(360)
        .build();
    if let Some(win) = window_of(parent) {
        dialog.set_transient_for(Some(&win));
    }

    let page = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    page.set_margin_top(12);
    page.set_margin_bottom(12);
    page.set_margin_start(12);
    page.set_margin_end(12);

    let name_label = gtk4::Label::builder()
        .label(tr("Archive name:"))
        .xalign(0.0)
        .build();
    page.append(&name_label);

    let name_entry = gtk4::Entry::new();
    // Pre-fill with the first source's basename so the user only
    // needs to confirm — not type from scratch.
    let suggested = files
        .first()
        .and_then(|f| f.basename())
        .map(|b| b.to_string_lossy().into_owned())
        .unwrap_or_default();
    name_entry.set_text(&suggested);
    name_entry.set_placeholder_text(Some("archive.zip"));
    page.append(&name_entry);

    // Destination row: current folder label + a picker button.
    let dest_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let dest_label = gtk4::Label::builder()
        .label(tr("Destination:"))
        .xalign(0.0)
        .build();
    let dest_button = gtk4::Button::new();
    let dest_button_label = gtk4::Label::builder()
        .label(
            dir.path()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
        .xalign(0.0)
        .ellipsize(gtk4::pango::EllipsizeMode::Middle)
        .max_width_chars(30)
        .build();
    dest_button.set_child(Some(&dest_button_label));
    dest_row.append(&dest_label);
    dest_row.append(&dest_button);
    page.append(&dest_row);

    let fmt_label = gtk4::Label::builder()
        .label(tr("Format:"))
        .xalign(0.0)
        .margin_top(6)
        .build();
    page.append(&fmt_label);

    let fmt_list = gtk4::StringList::new(&[".zip", ".tar.gz", ".7z"]);
    let fmt_dd = gtk4::DropDown::new(Some(fmt_list), gtk4::Expression::NONE);
    page.append(&fmt_dd);

    // Password protection — only zip and 7z can encrypt; the fields
    // grey out while tar.gz is selected.
    let pw_label = gtk4::Label::builder()
        .label(tr("Password (optional):"))
        .xalign(0.0)
        .margin_top(6)
        .build();
    page.append(&pw_label);
    let pw_entry = gtk4::PasswordEntry::new();
    pw_entry.set_show_peek_icon(true);
    page.append(&pw_entry);
    let pw_confirm = gtk4::PasswordEntry::builder()
        .placeholder_text(tr("Repeat password"))
        .build();
    pw_confirm.set_show_peek_icon(true);
    page.append(&pw_confirm);

    let update_pw_sensitivity = {
        let pw_entry = pw_entry.clone();
        let pw_confirm = pw_confirm.clone();
        let pw_label = pw_label.clone();
        move |fmt_idx: u32| {
            let encryptable = fmt_idx != 1; // index 1 = .tar.gz
            pw_entry.set_sensitive(encryptable);
            pw_confirm.set_sensitive(encryptable);
            pw_label.set_sensitive(encryptable);
            if !encryptable {
                pw_entry.set_text("");
                pw_confirm.set_text("");
            }
        }
    };
    fmt_dd.connect_selected_notify(move |dd| update_pw_sensitivity(dd.selected()));

    let buttons = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    buttons.set_halign(gtk4::Align::End);
    buttons.set_margin_top(6);

    let cancel = gtk4::Button::with_label(&tr("Cancel"));
    let create = gtk4::Button::with_label(&tr("Create"));
    create.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&create);
    page.append(&buttons);

    dialog.set_child(Some(&page));

    let win = dialog.clone();
    cancel.connect_clicked(move |_| win.close());

    // Folder picker for the destination.
    {
        let dest_dir = dest_dir.clone();
        let dialog_ref = dialog.clone();
        dest_button.connect_clicked(move |_| {
            let picker = gtk4::FileDialog::builder()
                .title(tr("Choose destination"))
                .modal(true)
                .build();
            picker.set_initial_folder(Some(&*dest_dir.borrow()));
            let btn_label = dest_button_label.clone();
            let dest_dir = dest_dir.clone();
            picker.select_folder(Some(&dialog_ref), gio::Cancellable::NONE, move |res| {
                let Ok(folder) = res else { return };
                *dest_dir.borrow_mut() = folder.clone();
                btn_label.set_label(
                    &folder
                        .path()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                );
            });
        });
    }

    let win = dialog.clone();
    let files: Vec<gio::File> = files.to_vec();
    let parent = parent.clone();
    create.connect_clicked(move |_| {
        let base = name_entry.text().trim().to_string();
        if base.is_empty() {
            return;
        }
        let ext = match fmt_dd.selected() {
            1 => "tar.gz",
            2 => "7z",
            _ => "zip",
        };
        // Passwords must match when encryption is available and used.
        let pw = pw_entry.text().to_string();
        if !pw.is_empty() && pw != pw_confirm.text().as_str() {
            let d = gtk4::AlertDialog::builder()
                .message(tr("Passwords do not match"))
                .buttons([tr("OK")])
                .build();
            d.show(Some(&win));
            return;
        }
        // Strip any existing extension from the name, then append.
        let stem = base
            .trim_end_matches(".zip")
            .trim_end_matches(".tar.gz")
            .trim_end_matches(".7z");
        let filename = format!("{stem}.{ext}");
        let dest = dest_dir.borrow().child(&filename);

        // Collect source paths — skip non-local files silently.
        let sources: Vec<std::path::PathBuf> = files.iter().filter_map(|f| f.path()).collect();
        if sources.is_empty() {
            return;
        }
        let dest_path = dest.path().unwrap_or_default();
        let password = if pw.is_empty() { None } else { Some(pw) };
        let src_refs: Vec<std::path::PathBuf> = sources;
        let src_refs2: Vec<&std::path::Path> = src_refs.iter().map(|p| p.as_path()).collect();
        let child = match crate::archive::spawn_compress(
            &src_refs2,
            &dest_path,
            ext,
            password.as_deref(),
        ) {
            Ok(c) => c,
            Err(e) => {
                let d = gtk4::AlertDialog::builder()
                    .message(tr("Compression failed"))
                    .detail(&e)
                    .buttons([tr("OK")])
                    .build();
                d.show(Some(&win));
                return;
            }
        };

        // Hand off to the progress window — the dialog's job (name,
        // format, destination, password) is done at this point.
        win.close();
        use crate::archive_progress::{parse_7z_percent, pump_child, ProgressMsg};
        let progress = crate::archive_progress::show(&parent, &tr("Compressing…"), &filename);
        let (tx, rx) = std::sync::mpsc::channel::<ProgressMsg>();
        let is_tar = ext == "tar.gz";
        pump_child(
            child,
            progress.cancel_flag(),
            tx,
            parse_7z_percent,
            move |_, _| Ok(()),
        );
        let root = parent.root();
        glib::source::timeout_add_local(std::time::Duration::from_millis(80), move || {
            // tar streams no percentages — pulse instead.
            if is_tar {
                progress.update(None);
            }
            match rx.try_recv() {
                Ok(ProgressMsg::Fraction(f)) => {
                    progress.update(Some(f));
                    glib::ControlFlow::Continue
                }
                Ok(ProgressMsg::Done(result)) => {
                    progress.finish();
                    match result {
                        Ok(()) => {
                            if let Some(win) = root.clone().and_downcast::<gtk4::Window>() {
                                let _ = win.activate_action("win.reload", None);
                            }
                        }
                        Err(e) if e == "cancelled" => {
                            // Partial output may linger — remove it so
                            // a cancelled archive never looks complete.
                            let _ = std::fs::remove_file(&dest_path);
                        }
                        Err(e) => {
                            let _ = std::fs::remove_file(&dest_path);
                            let d = gtk4::AlertDialog::builder()
                                .message(tr("Compression failed"))
                                .detail(&e)
                                .buttons([tr("OK")])
                                .build();
                            if let Some(win) = root.clone().and_downcast::<gtk4::Window>() {
                                d.show(Some(&win));
                            }
                        }
                    }
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(_) => {
                    progress.finish();
                    glib::ControlFlow::Break
                }
            }
        });
    });

    dialog.present();
}
