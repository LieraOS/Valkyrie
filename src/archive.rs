// SPDX-License-Identifier: GPL-3.0-or-later
// Valkyrie — the LieraOS file manager
// Copyright (C) 2022-2026 Jörg Schröder, LieraOS Project
//
// Archive helpers: detect archive content types, extract and compress
// via the system tools (7z, tar) with optional password protection.
// Browsing inside archives is handled by archive_mount.rs — FUSE
// mounts via archivemount(1), since Debian's gvfs-backends ships no
// gvfsd-archive despite the description mentioning it.

use std::path::Path;
use std::process::Command;

/// Content types Valkyrie treats as extractable archives. MIME
/// detection is done by GIO via query_info("standard::content-type").
const ARCHIVE_TYPES: &[&str] = &[
    "application/zip",
    "application/x-zip-compressed",
    "application/x-tar",
    "application/x-compressed-tar",
    "application/x-bzip-compressed-tar",
    "application/x-gzip",
    "application/x-xz-compressed-tar",
    "application/x-7z-compressed",
    "application/x-rar",
    "application/x-rar-compressed",
    "application/x-lzma-compressed-tar",
    "application/x-bzip",
    "application/x-xz",
    "application/gzip",
];

/// Whether `content_type` is a known archive format Valkyrie can
/// extract with the available system tools.
pub fn is_archive(content_type: &str) -> bool {
    ARCHIVE_TYPES.contains(&content_type)
}

/// Whether `archive` needs a password before its contents can be
/// read. Two detection paths: `7z l -slt` marks encrypted entries
/// with "Encrypted = +" (zip/7z/rar payload encryption), while
/// archives with encrypted *headers* (7z -mhe=on) make even the
/// listing fail — a nonzero exit counts as password-protected too.
/// tar variants never encrypt, so a failed listing there also
/// lands here but is harmless: the caller only prompts.
pub fn needs_password(archive: &Path) -> bool {
    let out = match Command::new("7z").args(["l", "-slt"]).arg(archive).output() {
        Ok(o) => o,
        Err(_) => return false,
    };
    if !out.status.success() {
        return true;
    }
    String::from_utf8_lossy(&out.stdout).contains("Encrypted = +")
}

/// Spawn the extraction tool for `archive` and return the running
/// child. 7z gets `-bsp1 -bso1` so progress percentages stream on
/// stdout; the caller drains it for the progress bar, then waits
/// for the exit status. tar emits no percentages — the UI pulses.
pub fn spawn_extract(
    archive: &Path,
    dest_dir: &Path,
    password: Option<&str>,
) -> Result<std::process::Child, String> {
    let name = archive
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    let tar_like = [
        ".tar",
        ".tar.gz",
        ".tgz",
        ".tar.bz2",
        ".tbz2",
        ".tar.xz",
        ".txz",
        ".tar.lz",
        ".tar.lzma",
    ]
    .iter()
    .any(|e| name.ends_with(e));
    let mut cmd = if tar_like {
        let mut c = Command::new("tar");
        c.arg("-xf").arg(archive).arg("-C").arg(dest_dir);
        c
    } else {
        let mut c = Command::new("7z");
        c.arg("x")
            .arg(format!("-o{}", dest_dir.display()))
            .arg("-y")
            .arg("-bsp1")
            .arg("-bso1");
        // `-p` without a value would make 7z ask interactively —
        // only pass it when the caller collected a password.
        if let Some(pw) = password {
            c.arg(format!("-p{pw}"));
        }
        c.arg(archive);
        c
    };
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("extract tool: {e}"))
}

/// Spawn the compression tool — same progress-stream contract as
/// `spawn_extract`. Runs in the sources' parent dir with basename
/// args so the archive stores relative paths.
pub fn spawn_compress(
    sources: &[&Path],
    dest: &Path,
    format: &str,
    password: Option<&str>,
) -> Result<std::process::Child, String> {
    let parent = sources
        .first()
        .and_then(|s| s.parent())
        .ok_or_else(|| "no source paths".to_string())?;
    let mut cmd = if format == "tar.gz" {
        let mut c = Command::new("tar");
        c.arg("-czf").arg(dest).arg("-C").arg(parent);
        c.current_dir(parent);
        c
    } else {
        let mut c = Command::new("7z");
        c.arg("a")
            .arg(format!("-t{format}"))
            .arg(dest)
            .arg("-bsp1")
            .arg("-bso1");
        if let Some(pw) = password {
            c.arg(format!("-p{pw}"));
            // zip: AES-256 instead of the weak default ZipCrypto.
            // 7z: also encrypt the file list (-mhe), otherwise names
            // stay readable without the password.
            if format == "zip" {
                c.arg("-mem=AES256");
            } else if format == "7z" {
                c.arg("-mhe=on");
            }
        }
        c.current_dir(parent);
        c
    };
    for s in sources {
        match s.file_name() {
            Some(name) => {
                cmd.arg(name);
            }
            None => return Err("invalid source path".to_string()),
        }
    }
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("compress tool: {e}"))
}

/// Extract `archive` into `dest_dir`, blocking until the tool
/// exits. Thin wrapper over `spawn_extract` — used by tests and any
/// caller that does not need live progress. `password` is forwarded
/// to 7z as `-p<pw>`; tar formats cannot be encrypted so it is
/// ignored there. Returns the tool's stderr for error display.
#[allow(dead_code)] // blocking convenience API — exercised by the tests
pub fn extract(archive: &Path, dest_dir: &Path, password: Option<&str>) -> Result<(), String> {
    let child = spawn_extract(archive, dest_dir, password)?;
    let out = child
        .wait_with_output()
        .map_err(|e| format!("extract tool: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "extract failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

/// Compress `sources` into `dest` using `format`, blocking until
/// done — the no-progress counterpart of `spawn_compress`.
/// Supported formats: "zip", "tar.gz", "7z". `password` enables
/// encryption where the format supports it (zip AES-256, 7z with
/// encrypted headers); tar ignores it.
#[allow(dead_code)] // blocking convenience API — exercised by the tests
pub fn compress(
    sources: &[&Path],
    dest: &Path,
    format: &str,
    password: Option<&str>,
) -> Result<(), String> {
    if sources.is_empty() {
        return Err("no files selected".to_string());
    }
    match format {
        "zip" | "7z" | "tar.gz" => {}
        _ => return Err(format!("unsupported format: {format}")),
    }
    let child = spawn_compress(sources, dest, format, password)?;
    let out = child
        .wait_with_output()
        .map_err(|e| format!("compress tool: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "compress failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_common_archive_types() {
        assert!(is_archive("application/zip"));
        assert!(is_archive("application/x-tar"));
        assert!(is_archive("application/x-7z-compressed"));
        assert!(!is_archive("text/plain"));
        assert!(!is_archive("image/png"));
    }

    #[test]
    fn roundtrip_zip_extract() {
        // Create a temp file, zip it, extract it, verify content.
        let tmp = std::env::temp_dir().join(format!("vkat-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let src = tmp.join("hello.txt");
        std::fs::write(&src, b"archive test payload").unwrap();
        let zip = tmp.join("out.zip");
        compress(&[&src], &zip, "zip", None).unwrap();
        assert!(zip.exists());
        let extract_dir = tmp.join("extracted");
        std::fs::create_dir_all(&extract_dir).unwrap();
        extract(&zip, &extract_dir, None).unwrap();
        let back = extract_dir.join("hello.txt");
        assert!(back.exists(), "extracted file must exist");
        assert_eq!(std::fs::read(&back).unwrap(), b"archive test payload");
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn roundtrip_zip_encrypted() {
        // Password-protected zip: needs_password must flag it and
        // extraction must succeed only with the right password.
        let tmp = std::env::temp_dir().join(format!("vkat-pw-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let src = tmp.join("secret.txt");
        std::fs::write(&src, b"hidden payload").unwrap();
        let zip = tmp.join("enc.zip");
        compress(&[&src], &zip, "zip", Some("s3cret")).unwrap();
        assert!(needs_password(&zip), "encrypted zip must be detected");
        let out = tmp.join("out");
        std::fs::create_dir_all(&out).unwrap();
        assert!(extract(&zip, &out, Some("s3cret")).is_ok());
        assert_eq!(
            std::fs::read(out.join("secret.txt")).unwrap(),
            b"hidden payload"
        );
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn unencrypted_not_flagged() {
        let tmp = std::env::temp_dir().join(format!("vkat-plain-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let src = tmp.join("a.txt");
        std::fs::write(&src, b"x").unwrap();
        let zip = tmp.join("plain.zip");
        compress(&[&src], &zip, "zip", None).unwrap();
        assert!(!needs_password(&zip));
        std::fs::remove_dir_all(&tmp).ok();
    }
}
