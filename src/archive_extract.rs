// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// Archive extraction flows: "Extract Here" into the archive's
// directory and "Extract To…" into a user-picked folder. Encrypted
// archives route through the shared password dialog; a wrong
// password reprompts instead of failing outright. Extraction runs
// on a worker thread and lands in a staging dir first so a failed
// run leaves no half-written tree behind.

use gtk4::prelude::*;
use gtk4::{gio, glib};
use std::path::{Path, PathBuf};

use crate::i18n::tr;

/// Extract `archive` into its parent directory.
pub fn extract_here(parent: &gtk4::Widget, archive: &gio::File) {
    let Some(path) = archive.path() else { return };
    let Some(parent_path) = path.parent() else {
        return;
    };
    let dest = parent_path.to_path_buf();
    run_extract(parent.clone(), path, dest);
}

/// Extract `archive` into a folder the user picks via FileDialog.
pub fn extract_to(parent: &gtk4::Widget, archive: &gio::File) {
    let Some(path) = archive.path() else { return };
    let dialog = gtk4::FileDialog::builder()
        .title(tr("Extract to folder"))
        .modal(true)
        .build();
    if let Some(dir) = path.parent() {
        dialog.set_initial_folder(Some(&gio::File::for_path(dir)));
    }
    let widget = parent.clone();
    dialog.select_folder(
        window_of(parent).as_ref(),
        gio::Cancellable::NONE,
        move |res| {
            let Ok(folder) = res else { return };
            if let Some(dest) = folder.path() {
                run_extract(widget.clone(), path.clone(), dest);
            }
        },
    );
}

fn window_of(widget: &gtk4::Widget) -> Option<gtk4::Window> {
    widget
        .root()
        .and_then(|r| r.downcast::<gtk4::Window>().ok())
}

/// Run the extraction after any required password has been
/// collected. `password: None` attempts a plain run — for encrypted
/// archives 7z then fails with a password error, which reprompts.
fn run_extract(widget: gtk4::Widget, archive: PathBuf, dest: PathBuf) {
    if crate::archive::needs_password(&archive) {
        let name = archive
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let w2 = widget.clone();
        crate::archive_mount_ui::ask_password(&widget, &name, move |pw| {
            let Some(pw) = pw else { return };
            extract_attempt(w2.clone(), archive.clone(), dest, pw);
        });
    } else {
        extract_attempt(widget, archive, dest, String::new());
    }
}

/// Extract with `password` (empty = none). A progress window shows
/// the live percentage (7z streams it via -bsp1; tar pulses); the
/// Cancel button kills the child and discards the staging dir.
/// When the tool reports a password failure the dialog comes up
/// again — the user can retry or cancel.
fn extract_attempt(widget: gtk4::Widget, archive: PathBuf, dest: PathBuf, password: String) {
    let archive_stem = archive
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = archive
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let progress = crate::archive_progress::show(&widget, &tr("Extracting…"), &name);

    // Staging dir on the SAME filesystem as dest (rename without EXDEV).
    let tmp = dest.join(format!(".valkyrie-extract-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    if std::fs::create_dir_all(&tmp).is_err() {
        progress.finish();
        let d = gtk4::AlertDialog::builder()
            .message(tr("Extraction failed"))
            .detail("cannot create temp dir")
            .buttons([tr("OK")])
            .build();
        d.show(window_of(&widget).as_ref());
        return;
    }

    let pw = if password.is_empty() {
        None
    } else {
        Some(password.as_str())
    };
    let child = match crate::archive::spawn_extract(&archive, &tmp, pw) {
        Ok(c) => c,
        Err(e) => {
            progress.finish();
            let _ = std::fs::remove_dir_all(&tmp);
            let d = gtk4::AlertDialog::builder()
                .message(tr("Extraction failed"))
                .detail(&e)
                .buttons([tr("OK")])
                .build();
            d.show(window_of(&widget).as_ref());
            return;
        }
    };

    use crate::archive_progress::{parse_7z_percent, pump_child, ProgressMsg};
    let (tx, rx) = std::sync::mpsc::channel::<ProgressMsg>();
    let tmp2 = tmp.clone();
    let dest2 = dest.clone();
    pump_child(
        child,
        progress.cancel_flag(),
        tx,
        parse_7z_percent,
        move |_status, _err| {
            let r = move_extracted(&tmp2, &dest2, &archive_stem);
            let _ = std::fs::remove_dir_all(&tmp2);
            r
        },
    );

    // UI poll: stream percentages into the bar, finish/cancel/
    // error/re-password when the worker reports back.
    glib::source::timeout_add_local(std::time::Duration::from_millis(80), move || {
        // tar emits no percentages — keep the bar pulsing instead.
        if name.to_lowercase().contains(".tar") {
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
                        if let Some(win) = window_of(&widget) {
                            let _ = win.activate_action("win.reload", None);
                        }
                    }
                    Err(e) if e == "cancelled" => {}
                    Err(e) if is_password_error(&e) => {
                        // Wrong or missing password — ask again.
                        let aname = archive
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let w = widget.clone();
                        let w2 = w.clone();
                        let archive2 = archive.clone();
                        let dest2 = dest.clone();
                        crate::archive_mount_ui::ask_password(&w, &aname, move |pw| {
                            let Some(pw) = pw else { return };
                            extract_attempt(w2.clone(), archive2.clone(), dest2, pw);
                        });
                    }
                    Err(e) => {
                        let d = gtk4::AlertDialog::builder()
                            .message(tr("Extraction failed"))
                            .detail(&e)
                            .buttons([tr("OK")])
                            .build();
                        d.show(window_of(&widget).as_ref());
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
}

/// Whether the tool output indicates a password problem rather than
/// a broken archive — 7z phrases both cases as "Wrong password" /
/// "Can not open encrypted archive" / "password is incorrect".
fn is_password_error(detail: &str) -> bool {
    let d = detail.to_lowercase();
    d.contains("wrong password") || d.contains("encrypted archive") || d.contains("password")
}

/// Move the extracted content from `tmp` into `dest`. If the archive
/// contained exactly one top-level directory, rename it to
/// `archive_stem` — so "Y.zip" extracts to "Y/" instead of the
/// original source folder name "X/". Handles name collisions by
/// appending a counter. Uses copy+remove because `tmp` may be on a
/// different filesystem (tmpfs) than `dest` — `rename` fails with
/// EXDEV across filesystem boundaries.
fn move_extracted(tmp: &Path, dest: &Path, archive_stem: &str) -> Result<(), String> {
    let Ok(entries) = std::fs::read_dir(tmp) else {
        return Err("extraction produced no output".to_string());
    };
    let items: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    if items.is_empty() {
        return Err("archive is empty".to_string());
    }
    // Single top-level directory → rename to archive_stem
    if items.len() == 1 && items[0].file_type().map(|t| t.is_dir()).unwrap_or(false) {
        let src = items[0].path();
        let target = unique_path(dest, archive_stem);
        move_across_fs(&src, &target)?;
    } else {
        // Multiple items or a single file → move each into dest
        for item in &items {
            let name = item.file_name();
            let target = unique_path(dest, &name.to_string_lossy());
            move_across_fs(&item.path(), &target)?;
        }
    }
    let _ = std::fs::remove_dir_all(tmp);
    Ok(())
}

/// Move a file or directory across filesystem boundaries. Tries
/// `rename` first (fast, same-fs), falls back to copy+remove on EXDEV.
fn move_across_fs(src: &Path, dst: &Path) -> Result<(), String> {
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(18) => {
            // EXDEV: cross-device link — copy then remove.
            let meta = std::fs::symlink_metadata(src).map_err(|e| format!("stat: {e}"))?;
            if meta.is_dir() {
                copy_dir_recursive(src, dst)?;
            } else {
                std::fs::copy(src, dst).map_err(|e| format!("copy: {e}"))?;
            }
            std::fs::remove_file(src)
                .or_else(|_| std::fs::remove_dir_all(src))
                .map_err(|e| format!("remove: {e}"))?;
            Ok(())
        }
        Err(e) => Err(format!("rename: {e}")),
    }
}

/// Recursively copy a directory tree. Used as the EXDEV fallback for
/// `move_across_fs` — `std::fs::copy` only handles files, not dirs.
fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("mkdir: {e}"))?;
    for entry in std::fs::read_dir(src).map_err(|e| format!("readdir: {e}"))? {
        let entry = entry.map_err(|e| format!("readdir: {e}"))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let meta = entry.metadata().map_err(|e| format!("stat: {e}"))?;
        if meta.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if meta.is_symlink() {
            let target = std::fs::read_link(&from).map_err(|e| format!("readlink: {e}"))?;
            std::os::unix::fs::symlink(&target, &to).map_err(|e| format!("symlink: {e}"))?;
        } else {
            std::fs::copy(&from, &to).map_err(|e| format!("copy: {e}"))?;
        }
    }
    Ok(())
}

/// Find a path in `dir` that doesn't collide — append " (1)", " (2)"
/// etc. if `name` already exists.
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let base = dir.join(name);
    if !base.exists() {
        return base;
    }
    // Split name into stem + extension for counter suffix
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    for i in 1..=999 {
        let candidate = dir.join(format!("{stem} ({i}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    base
}
