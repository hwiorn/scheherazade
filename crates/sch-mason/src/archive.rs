//! Archive handling for GitHub release assets. Every extraction path is confined to the destination
//! directory: entry names are validated component by component, parents are canonicalised before any
//! write, and symlinks may only point at locations inside the destination (zip-slip / tar-slip guard).

use anyhow::{Context, Result, anyhow, bail};
use flate2::read::GzDecoder;
use std::fs;
use std::io::{self, BufReader, Read};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    Zip,
    TarGz,
    /// A single gzip-compressed file (`tool.gz`), decompressed to one file.
    Gzip,
    /// Not compressed: the downloaded file is the payload (`tool.exe`, `tool.jar`, extensionless binaries).
    Raw,
}

/// Compression formats for which no decompressor is available in the dependency tree.
const UNSUPPORTED_SUFFIXES: [&str; 10] = [
    ".tar.xz",
    ".txz",
    ".tar.zst",
    ".tar.bz2",
    ".tbz2",
    ".tar.lzma",
    ".xz",
    ".zst",
    ".bz2",
    ".7z",
];

pub fn classify(file_name: &str) -> Result<ArchiveKind> {
    let lower = file_name.to_ascii_lowercase();
    if let Some(suffix) = UNSUPPORTED_SUFFIXES.iter().find(|s| lower.ends_with(**s)) {
        bail!(
            "'{file_name}' is a {suffix} archive, which is not supported: no decompressor for it is bundled; install the package manually"
        );
    }
    Ok(if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        ArchiveKind::TarGz
    } else if lower.ends_with(".zip") || lower.ends_with(".vsix") {
        ArchiveKind::Zip
    } else if lower.ends_with(".gz") {
        ArchiveKind::Gzip
    } else {
        ArchiveKind::Raw
    })
}

/// Validate an archive entry or registry-provided path: relative, no `..`, no root or drive prefix.
pub fn safe_relative(name: &str) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for component in Path::new(name).components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!(
                    "unsafe path '{name}': must be relative and stay inside the package directory"
                )
            }
        }
    }
    if out.as_os_str().is_empty() {
        bail!("unsafe path '{name}': empty after normalisation");
    }
    Ok(out)
}

fn is_current_dir_marker(name: &str) -> bool {
    Path::new(name)
        .components()
        .all(|c| matches!(c, Component::CurDir))
}

fn prepare_dest(dest: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dest).with_context(|| format!("create {}", dest.display()))?;
    dest.canonicalize()
        .with_context(|| format!("resolve {}", dest.display()))
}

/// Create the parent of `rel` under `root` and return its canonical path, refusing any parent that
/// resolves outside `root` (for example through a previously extracted symlink).
fn confined_parent(root: &Path, rel: &Path, entry: &str) -> Result<PathBuf> {
    let parent = root.join(rel.parent().unwrap_or(Path::new("")));
    fs::create_dir_all(&parent).with_context(|| format!("create {}", parent.display()))?;
    let real = parent
        .canonicalize()
        .with_context(|| format!("resolve {}", parent.display()))?;
    if !real.starts_with(root) {
        bail!("archive entry '{entry}' resolves outside the extraction directory");
    }
    Ok(real)
}

fn write_entry_file(
    root: &Path,
    name: &str,
    reader: &mut dyn Read,
    mode: Option<u32>,
) -> Result<()> {
    let rel = safe_relative(name)?;
    let file_name = rel
        .file_name()
        .ok_or_else(|| anyhow!("archive entry '{name}' has no file name"))?
        .to_owned();
    let target = confined_parent(root, &rel, name)?.join(file_name);
    if target
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        bail!("archive entry '{name}' would be written through a symlink");
    }
    let mut out =
        fs::File::create(&target).with_context(|| format!("create {}", target.display()))?;
    io::copy(reader, &mut out).with_context(|| format!("extract {name}"))?;
    drop(out);
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&target, fs::Permissions::from_mode((mode & 0o777) | 0o600))
            .with_context(|| format!("set permissions on {}", target.display()))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

fn write_entry_dir(root: &Path, name: &str) -> Result<()> {
    if is_current_dir_marker(name) {
        return Ok(());
    }
    let rel = safe_relative(name)?;
    let dir = root.join(&rel);
    confined_parent(root, &rel, name)?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))
}

#[cfg(unix)]
fn write_entry_symlink(root: &Path, name: &str, link_target: &str) -> Result<()> {
    let rel = safe_relative(name)?;
    let file_name = rel
        .file_name()
        .ok_or_else(|| anyhow!("archive entry '{name}' has no file name"))?
        .to_owned();
    let real_parent = confined_parent(root, &rel, name)?;
    let mut depth = real_parent
        .strip_prefix(root)
        .map(|p| p.components().count())
        .unwrap_or(0);
    for component in Path::new(link_target).components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir if depth > 0 => depth -= 1,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("symlink '{name}' -> '{link_target}' points outside the extraction directory")
            }
        }
    }
    let link = real_parent.join(file_name);
    if link.symlink_metadata().is_ok() {
        fs::remove_file(&link).with_context(|| format!("replace {}", link.display()))?;
    }
    std::os::unix::fs::symlink(link_target, &link)
        .with_context(|| format!("create symlink {}", link.display()))
}

#[cfg(not(unix))]
fn write_entry_symlink(_root: &Path, name: &str, _link_target: &str) -> Result<()> {
    bail!("archive entry '{name}' is a symlink, which this platform cannot extract")
}

pub fn extract_zip(archive_path: &Path, dest: &Path) -> Result<()> {
    let root = prepare_dest(dest)?;
    let file =
        fs::File::open(archive_path).with_context(|| format!("open {}", archive_path.display()))?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .with_context(|| format!("read zip {}", archive_path.display()))?;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .with_context(|| format!("read entry {index} of {}", archive_path.display()))?;
        let name = entry.name().to_string();
        let mode = entry.unix_mode();
        if entry.is_dir() {
            write_entry_dir(&root, &name)?;
        } else if mode.is_some_and(|m| m & 0o170000 == 0o120000) {
            let mut link_target = String::new();
            entry
                .read_to_string(&mut link_target)
                .with_context(|| format!("read symlink target of '{name}'"))?;
            write_entry_symlink(&root, &name, &link_target)?;
        } else {
            write_entry_file(&root, &name, &mut entry, mode)?;
        }
    }
    Ok(())
}

pub fn extract_tar_gz(archive_path: &Path, dest: &Path) -> Result<()> {
    let root = prepare_dest(dest)?;
    let file =
        fs::File::open(archive_path).with_context(|| format!("open {}", archive_path.display()))?;
    let mut archive = tar::Archive::new(GzDecoder::new(BufReader::new(file)));
    for entry in archive
        .entries()
        .with_context(|| format!("read tar {}", archive_path.display()))?
    {
        let mut entry =
            entry.with_context(|| format!("read entry of {}", archive_path.display()))?;
        let name = entry.path()?.to_string_lossy().into_owned();
        let mode = entry.header().mode().ok();
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            write_entry_dir(&root, &name)?;
        } else if kind.is_file() {
            write_entry_file(&root, &name, &mut entry, mode)?;
        } else if kind.is_symlink() {
            let link_target = entry
                .link_name()?
                .ok_or_else(|| anyhow!("symlink entry '{name}' has no target"))?
                .to_string_lossy()
                .into_owned();
            write_entry_symlink(&root, &name, &link_target)?;
        } else if kind.is_pax_global_extensions()
            || kind.is_pax_local_extensions()
            || kind.is_gnu_longname()
            || kind.is_gnu_longlink()
        {
            continue;
        } else {
            bail!("archive entry '{name}' has unsupported type {kind:?}");
        }
    }
    Ok(())
}

pub fn gunzip_file(src: &Path, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let input = fs::File::open(src).with_context(|| format!("open {}", src.display()))?;
    let mut decoder = GzDecoder::new(BufReader::new(input));
    let mut out = fs::File::create(dest).with_context(|| format!("create {}", dest.display()))?;
    io::copy(&mut decoder, &mut out).with_context(|| format!("decompress {}", src.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_zip(path: &Path, entries: &[(&str, &[u8], u32)]) {
        let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
        for (name, body, mode) in entries {
            let options = zip::write::SimpleFileOptions::default().unix_permissions(*mode);
            writer.start_file(*name, options).unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap();
    }

    /// Build a tar header whose name bypasses the `tar` crate's own `..` validation, the way a hostile archive would.
    fn raw_header(name: &str, size: u64, kind: tar::EntryType, mode: u32) -> tar::Header {
        let mut header = tar::Header::new_gnu();
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_size(size);
        header.set_mode(mode);
        header.set_entry_type(kind);
        header.set_cksum();
        header
    }

    fn write_tar_gz(path: &Path, build: impl FnOnce(&mut tar::Builder<Vec<u8>>)) {
        let mut builder = tar::Builder::new(Vec::new());
        build(&mut builder);
        let raw = builder.into_inner().unwrap();
        let mut encoder = flate2::write::GzEncoder::new(
            fs::File::create(path).unwrap(),
            flate2::Compression::fast(),
        );
        encoder.write_all(&raw).unwrap();
        encoder.finish().unwrap();
    }

    fn append_file(builder: &mut tar::Builder<Vec<u8>>, name: &str, body: &[u8], mode: u32) {
        builder
            .append(
                &raw_header(name, body.len() as u64, tar::EntryType::Regular, mode),
                body,
            )
            .unwrap();
    }

    fn append_symlink(builder: &mut tar::Builder<Vec<u8>>, name: &str, target: &str) {
        let mut header = raw_header(name, 0, tar::EntryType::Symlink, 0o777);
        header.set_link_name(target).unwrap();
        header.set_cksum();
        builder.append(&header, std::io::empty()).unwrap();
    }

    #[test]
    fn classify_maps_extensions_and_rejects_unreadable_compression() {
        assert_eq!(classify("a-linux.zip").unwrap(), ArchiveKind::Zip);
        assert_eq!(classify("ext.vsix").unwrap(), ArchiveKind::Zip);
        assert_eq!(classify("a.tar.gz").unwrap(), ArchiveKind::TarGz);
        assert_eq!(classify("a.tgz").unwrap(), ArchiveKind::TarGz);
        assert_eq!(
            classify("rust-analyzer-x86_64-unknown-linux-gnu.gz").unwrap(),
            ArchiveKind::Gzip
        );
        assert_eq!(classify("shfmt_v3_linux_amd64").unwrap(), ArchiveKind::Raw);
        assert_eq!(classify("tool.exe").unwrap(), ArchiveKind::Raw);
        assert_eq!(classify("tool.jar").unwrap(), ArchiveKind::Raw);
        for unsupported in [
            "a.tar.xz",
            "a.txz",
            "a.tar.zst",
            "a.tar.bz2",
            "a.7z",
            "a.xz",
        ] {
            let err = classify(unsupported).unwrap_err().to_string();
            assert!(err.contains(unsupported), "{err}");
            assert!(err.contains("not supported"), "{err}");
        }
    }

    #[test]
    fn safe_relative_accepts_plain_paths_and_rejects_escapes() {
        assert_eq!(
            safe_relative("bin/tool").unwrap(),
            PathBuf::from("bin/tool")
        );
        assert_eq!(
            safe_relative("./bin//tool").unwrap(),
            PathBuf::from("bin/tool")
        );
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "a/..", "."] {
            assert!(safe_relative(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn zip_extracts_files_and_keeps_the_executable_bit() {
        let work = tempfile::tempdir().unwrap();
        let zip_path = work.path().join("a.zip");
        write_zip(
            &zip_path,
            &[
                ("pkg_1/bin/tool", b"#!/bin/sh\n", 0o755),
                ("pkg_1/share/doc.txt", b"doc", 0o644),
            ],
        );
        let dest = work.path().join("out");
        extract_zip(&zip_path, &dest).unwrap();
        assert_eq!(fs::read(dest.join("pkg_1/share/doc.txt")).unwrap(), b"doc");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dest.join("pkg_1/bin/tool"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "executable bit lost: {mode:o}");
            let doc = fs::metadata(dest.join("pkg_1/share/doc.txt"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(
                doc & 0o111,
                0,
                "plain file must not become executable: {doc:o}"
            );
        }
    }

    #[test]
    fn zip_slip_entry_is_rejected_and_nothing_escapes_the_destination() {
        let work = tempfile::tempdir().unwrap();
        let zip_path = work.path().join("evil.zip");
        write_zip(&zip_path, &[("../escaped.txt", b"pwned", 0o644)]);
        let dest = work.path().join("out");
        let err = extract_zip(&zip_path, &dest).unwrap_err().to_string();
        assert!(err.contains("../escaped.txt"), "{err}");
        assert!(
            !work.path().join("escaped.txt").exists(),
            "zip-slip wrote outside the destination"
        );
    }

    #[test]
    fn tar_gz_extracts_files_and_keeps_modes() {
        let work = tempfile::tempdir().unwrap();
        let tgz = work.path().join("a.tar.gz");
        write_tar_gz(&tgz, |b| {
            append_file(b, "bin/tool", b"#!/bin/sh\n", 0o755);
            append_file(b, "locale/en.lua", b"x", 0o644);
        });
        let dest = work.path().join("out");
        extract_tar_gz(&tgz, &dest).unwrap();
        assert_eq!(fs::read(dest.join("locale/en.lua")).unwrap(), b"x");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dest.join("bin/tool"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "{mode:o}");
        }
    }

    #[test]
    fn tar_entry_with_parent_traversal_is_rejected() {
        let work = tempfile::tempdir().unwrap();
        let tgz = work.path().join("evil.tar.gz");
        write_tar_gz(&tgz, |b| append_file(b, "../escaped.txt", b"pwned", 0o644));
        let dest = work.path().join("out");
        let err = extract_tar_gz(&tgz, &dest).unwrap_err().to_string();
        assert!(err.contains("../escaped.txt"), "{err}");
        assert!(!work.path().join("escaped.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn tar_symlinks_pointing_outside_the_destination_are_rejected() {
        let work = tempfile::tempdir().unwrap();
        let outside = work.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        for (i, target) in ["/etc", "../outside", "a/../../outside"].iter().enumerate() {
            let tgz = work.path().join(format!("evil{i}.tar.gz"));
            write_tar_gz(&tgz, |b| {
                append_symlink(b, "link", target);
                append_file(b, "link/pwned.txt", b"pwned", 0o644);
            });
            let dest = work.path().join(format!("out{i}"));
            let err = extract_tar_gz(&tgz, &dest).unwrap_err().to_string();
            assert!(err.contains("symlink"), "{target}: {err}");
            assert!(
                !outside.join("pwned.txt").exists(),
                "{target}: wrote through an escaping symlink"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn tar_symlink_inside_the_destination_is_kept() {
        let work = tempfile::tempdir().unwrap();
        let tgz = work.path().join("ok.tar.gz");
        write_tar_gz(&tgz, |b| {
            append_file(b, "lib/libx.so.1", b"elf", 0o644);
            append_symlink(b, "lib/libx.so", "libx.so.1");
        });
        let dest = work.path().join("out");
        extract_tar_gz(&tgz, &dest).unwrap();
        assert_eq!(fs::read(dest.join("lib/libx.so")).unwrap(), b"elf");
    }

    #[test]
    fn gunzip_file_writes_the_decompressed_bytes() {
        let work = tempfile::tempdir().unwrap();
        let gz = work.path().join("tool.gz");
        let mut encoder = flate2::write::GzEncoder::new(
            fs::File::create(&gz).unwrap(),
            flate2::Compression::fast(),
        );
        encoder.write_all(b"binary-bytes").unwrap();
        encoder.finish().unwrap();
        let out = work.path().join("nested/tool");
        gunzip_file(&gz, &out).unwrap();
        assert_eq!(fs::read(&out).unwrap(), b"binary-bytes");
    }

    #[test]
    fn gunzip_of_a_non_gzip_file_names_the_file() {
        let work = tempfile::tempdir().unwrap();
        let bogus = work.path().join("not-gzip.gz");
        fs::write(&bogus, b"plain text").unwrap();
        let err = gunzip_file(&bogus, &work.path().join("out")).unwrap_err();
        assert!(format!("{err:#}").contains("not-gzip.gz"), "{err:#}");
    }
}
