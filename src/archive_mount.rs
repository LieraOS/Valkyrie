// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// Archive mounts via archivemount(1) (FUSE3, libarchive-based). Two
// flavours share one mechanism: "browse" mounts created when an
// archive is opened like a directory (released after a short idle
// timeout), and "drive" mounts pinned by the user via the context
// menu — persisted across Valkyrie restarts and listed in the
// sidebar. Mountpoints live under $XDG_RUNTIME_DIR so they
// disappear at logout regardless of application state.

use gtk4::glib;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

/// Idle seconds after which a browse mount is released. Drive
/// mounts never time out.
const BROWSE_TTL_SECS: u32 = 60;

/// A live archive mount. `ttl_gen` is the generation counter of the
/// current idle-release timer (browse mounts only). No glib SourceId
/// is ever stored: one-shot timeout sources destroy themselves when
/// they fire, so a stored id is a corpse — and calling remove() on a
/// corpse panics inside glib, killing the whole process. Generations
/// make removal unnecessary: a firing timer compares its captured
/// generation with the registry's current one and simply does
/// nothing when it has been superseded.
struct MountEntry {
    mnt: PathBuf,
    drive: bool,
    ttl_gen: u32,
}

/// Hook and probe container shapes — aliases keep the thread-local
/// declarations readable (clippy type-complexity).
type ChangedHooks = Rc<RefCell<Vec<Box<dyn Fn()>>>>;
type InUseProbes = Rc<RefCell<Vec<Rc<dyn Fn(&Path) -> bool>>>>;

thread_local! {
    /// Registry of live mounts, keyed by the archive's path.
    static REGISTRY: Rc<RefCell<HashMap<PathBuf, MountEntry>>> =
        Rc::new(RefCell::new(HashMap::new()));
    /// Sidebar refresh hooks — fired whenever the mount set changes.
    static CHANGED: ChangedHooks = Rc::new(RefCell::new(Vec::new()));
    /// Per-window "is a tab inside this mountpoint" probes, used by
    /// the TTL sweep so an archive is never unmounted from under a
    /// view the user is looking at.
    static IN_USE: InUseProbes = Rc::new(RefCell::new(Vec::new()));
}

/// Register a probe that reports whether a mountpoint is in use
/// (each window contributes one covering its tabs).
pub fn add_in_use_check(f: Rc<dyn Fn(&Path) -> bool>) {
    IN_USE.with(|c| c.borrow_mut().push(f));
}

/// Register a callback fired on every mount-set change (sidebar).
pub fn connect_changed(f: impl Fn() + 'static) {
    CHANGED.with(|c| c.borrow_mut().push(Box::new(f)));
}

fn notify_changed() {
    CHANGED.with(|c| {
        for f in c.borrow().iter() {
            f();
        }
    });
}

fn in_use(mnt: &Path) -> bool {
    IN_USE.with(|c| c.borrow().iter().any(|f| f(mnt)))
}

/// Directory all archive mounts live under — the runtime dir is
/// user-scoped and tmpfs, so stale mountpoints die with the session.
pub fn mount_root() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("valkyrie-archives")
}

/// Stable mountpoint for `archive`: readable stem plus a short path
/// hash so two archives named the same in different folders never
/// collide, and a persisted drive remounts at the same location.
fn mountpoint_for(archive: &Path) -> PathBuf {
    let stem = archive
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".into());
    let hash = blake3::hash(archive.to_string_lossy().as_bytes()).to_hex();
    mount_root().join(format!("{}-{}", &hash[..8], stem))
}

/// File persisting the drive-mount set across restarts.
fn state_file() -> PathBuf {
    // XDG_STATE_HOME, defaulting to ~/.local/state.
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| glib::home_dir().join(".local/state"))
        .join("valkyrie")
        .join("archive-mounts")
}

/// The mountpoint `archive` is currently mounted at, if any.
pub fn mounted_at(archive: &Path) -> Option<PathBuf> {
    REGISTRY.with(|r| r.borrow().get(archive).map(|e| e.mnt.clone()))
}

/// All drive mounts as (archive, mountpoint) pairs — sidebar rows.
pub fn drives() -> Vec<(PathBuf, PathBuf)> {
    REGISTRY.with(|r| {
        r.borrow()
            .iter()
            .filter(|(_, e)| e.drive)
            .map(|(a, e)| (a.clone(), e.mnt.clone()))
            .collect()
    })
}

/// Run archivemount for `archive` and return the mountpoint — pure
/// process IO, safe to call from any worker thread. Registration
/// (registry entry, TTL, persistence, sidebar notify) happens in
/// `register()` on the main loop; an already-mounted archive is
/// reported as `Ok(mnt)` there.
pub fn spawn_mount(archive: &Path, password: Option<&str>) -> Result<PathBuf, String> {
    let mnt = mountpoint_for(archive);
    let _ = std::fs::remove_dir_all(&mnt);
    std::fs::create_dir_all(&mnt).map_err(|e| format!("cannot create {}: {e}", mnt.display()))?;

    let mut cmd = Command::new("archivemount");
    cmd.arg(archive).arg(&mnt);
    if password.is_some() {
        cmd.arg("-o").arg("password");
    }
    if password.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut spawned = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("archivemount: {e}"))?;
    if let (Some(pw), Some(mut stdin)) = (password, spawned.stdin.take()) {
        // archivemount prints "Enter passphrase:" and reads one line.
        let _ = writeln!(stdin, "{pw}");
    }
    let out = spawned
        .wait_with_output()
        .map_err(|e| format!("archivemount: {e}"))?;
    // The daemon returns once the filesystem is attached; a nonzero
    // exit means no mount happened.
    if !out.status.success() {
        let _ = std::fs::remove_dir(&mnt);
        return Err(format!(
            "archivemount failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(mnt)
}

/// Register a completed mount on the main loop — arms the release
/// timer for browse mounts, persists drive mounts, notifies the
/// sidebar. Must be called on the main thread.
pub fn register(archive: &Path, mnt: PathBuf, drive: bool) -> PathBuf {
    if let Some(existing) = mounted_at(archive) {
        if drive {
            promote_to_drive(archive);
        }
        return existing;
    }
    REGISTRY.with(|r| {
        r.borrow_mut().insert(
            archive.to_path_buf(),
            MountEntry {
                mnt: mnt.clone(),
                drive,
                ttl_gen: 0,
            },
        );
    });
    if drive {
        persist();
    } else {
        arm_ttl(archive.to_path_buf());
    }
    notify_changed();
    mnt
}

/// Upgrade a live browse mount to a persistent drive mount. A browse
/// timer that is still pending simply dies when it fires: the
/// callback refuses to act on drive mounts, so nothing here needs
/// cancelling.
fn promote_to_drive(archive: &Path) {
    REGISTRY.with(|r| {
        if let Some(e) = r.borrow_mut().get_mut(archive) {
            e.drive = true;
        }
    });
    persist();
    notify_changed();
}

/// Unmount the archive mounted at `archive`'s mountpoint. Runs the
/// umount on a worker thread — archivemount repacks the archive on
/// detach, which can take a moment for large archives — and reports
/// the result through `done` on the main loop. On success the stale
/// `.orig` backup archivemount leaves behind is removed (the
/// rewritten archive IS the save); on failure it stays as a safety
/// net next to the archive.
pub fn unmount(archive: PathBuf, done: impl FnOnce(Result<(), String>) + 'static) {
    let (mnt, drive) = REGISTRY.with(|r| match r.borrow().get(&archive) {
        Some(e) => (e.mnt.clone(), e.drive),
        None => (mountpoint_for(&archive), false),
    });
    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let archive2 = archive.clone();
    std::thread::spawn(move || {
        crate::job_priority::background();
        let out = Command::new("fusermount3")
            .arg("-u")
            .arg(&mnt)
            .output()
            .map_err(|e| format!("fusermount3: {e}"));
        let result = match out {
            Ok(o) if o.status.success() => Ok(()),
            Ok(o) => Err(String::from_utf8_lossy(&o.stderr).into_owned()),
            Err(e) => Err(e),
        };
        // Stale backup of the pre-edit archive — drop it only when
        // the write-back succeeded.
        if result.is_ok() {
            let orig = archive.with_file_name(format!(
                "{}.orig",
                archive
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ));
            let _ = std::fs::remove_file(orig);
        }
        let _ = std::fs::remove_dir(&mnt);
        let _ = tx.send(result);
    });
    glib::source::idle_add_local_once(move || {
        let result = rx
            .recv()
            .unwrap_or_else(|_| Err("unmount worker died".into()));
        // The registry entry is dropped outright. A release timer
        // still in flight finds no entry when it fires and does
        // nothing — no timer teardown is needed or wanted here.
        REGISTRY.with(|r| {
            r.borrow_mut().remove(&archive2);
        });
        if drive {
            persist();
        }
        notify_changed();
        done(result);
    });
}

/// (Re)arm the idle-release timer of a browse mount. Every arm
/// bumps the generation and captures it in the new timer — a firing
/// timer acts only when it is still the current generation, so
/// superseded timers die silently instead of needing cancellation.
fn arm_ttl(archive: PathBuf) {
    let (mnt, gen) = REGISTRY.with(|r| {
        let mut reg = r.borrow_mut();
        match reg.get_mut(&archive) {
            Some(e) => {
                e.ttl_gen = e.ttl_gen.wrapping_add(1);
                (Some(e.mnt.clone()), e.ttl_gen)
            }
            None => (None, 0),
        }
    });
    let Some(mnt) = mnt else { return };
    let archive_cb = archive.clone();
    glib::source::timeout_add_local_once(
        std::time::Duration::from_secs(BROWSE_TTL_SECS as u64),
        move || {
            // Act only when this timer is still the current release
            // timer of a live browse mount. Anything else — remounted,
            // re-armed since, promoted to a drive — means the world
            // moved on and this timer has nothing to do.
            let current = REGISTRY.with(|r| {
                r.borrow()
                    .get(&archive_cb)
                    .map(|e| e.ttl_gen == gen && !e.drive)
                    .unwrap_or(false)
            });
            if !current {
                return;
            }
            // In use (a tab shows the mount or a file is held open)
            // → re-arm instead of pulling the filesystem away.
            let busy = in_use(&mnt)
                || Command::new("fuser")
                    .arg("-m")
                    .arg(&mnt)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
            if busy {
                arm_ttl(archive_cb.clone());
            } else {
                unmount(archive_cb.clone(), |_| {});
            }
        },
    );
}

/// Keep a browse mount alive while it is actively being used —
/// called whenever the user navigates into the mountpoint.
pub fn touch(archive: &Path) {
    let browse = REGISTRY.with(|r| r.borrow().get(archive).map(|e| !e.drive));
    if browse == Some(true) {
        arm_ttl(archive.to_path_buf());
    }
}

/// Persist the set of drive-mount archives (one path per line).
fn persist() {
    let drives: Vec<PathBuf> = REGISTRY.with(|r| {
        r.borrow()
            .iter()
            .filter(|(_, e)| e.drive)
            .map(|(a, _)| a.clone())
            .collect()
    });
    let file = state_file();
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = drives
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    let _ = std::fs::write(&file, body);
}

/// Remount all persisted drive archives — called once at startup.
pub fn restore_drives() {
    let Ok(body) = std::fs::read_to_string(state_file()) else {
        return;
    };
    for line in body.lines() {
        let archive = PathBuf::from(line.trim());
        // Encrypted drives cannot be remounted silently — they are
        // skipped here and reappear once the user mounts them again.
        if archive.exists() && !crate::archive::needs_password(&archive) {
            if let Ok(mnt) = spawn_mount(&archive, None) {
                register(&archive, mnt, true);
            }
        }
    }
}

/// Release every browse mount — called when the last window closes.
/// Drive mounts intentionally survive: the FUSE daemon is detached
/// from this process, and the state file brings them back next time.
pub fn cleanup_browse_mounts() {
    let archives: Vec<PathBuf> = REGISTRY.with(|r| {
        r.borrow()
            .iter()
            .filter(|(_, e)| !e.drive)
            .map(|(a, _)| a.clone())
            .collect()
    });
    for archive in archives {
        let mnt = REGISTRY.with(|r| r.borrow().get(&archive).map(|e| e.mnt.clone()));
        if let Some(mnt) = mnt {
            let _ = Command::new("fusermount3").arg("-u").arg(&mnt).status();
            let _ = std::fs::remove_dir(&mnt);
        }
        REGISTRY.with(|r| {
            r.borrow_mut().remove(&archive);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mountpoints_are_stable_and_unique() {
        let a = Path::new("/home/u/docs/report.zip");
        let b = Path::new("/tmp/report.zip");
        let pa = mountpoint_for(a);
        let pb = mountpoint_for(b);
        assert_eq!(pa, mountpoint_for(a), "same archive → same mountpoint");
        assert_ne!(pa, pb, "different paths → different mountpoints");
        assert!(pa.starts_with(mount_root()));
        assert!(pa.to_string_lossy().contains("report"));
    }

    #[test]
    fn mount_root_is_runtime_scoped() {
        assert!(mount_root().to_string_lossy().contains("valkyrie-archives"));
    }
}
