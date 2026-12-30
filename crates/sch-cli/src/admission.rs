//! Admission happens before Config, SQLite, or the filesystem watcher is started.
use anyhow::{Context, Result, bail, ensure};
use sch_core::{NamedLock, try_acquire_named_lock};
use std::path::{Path, PathBuf};

const MARKERS: &[&str] = &[
    ".git",
    ".hg",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "Gemfile",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "CMakeLists.txt",
    "Package.swift",
    "composer.json",
    "deno.json",
    "mix.exs",
    "build.zig",
    "Makefile",
];

pub fn resolve(start: &Path, explicit: bool, allow_private: bool) -> Result<PathBuf> {
    let start = start
        .canonicalize()
        .context("cannot resolve project root")?;
    ensure!(start.is_dir(), "project must be a directory");
    let home = dirs::home_dir().and_then(|p| p.canonicalize().ok());
    if let Some(paths) = std::env::var_os("SCHEHERAZADE_EXCLUDE_ROOTS") {
        for path in std::env::split_paths(&paths).filter(|p| !p.as_os_str().is_empty()) {
            ensure!(
                path.is_absolute(),
                "SCHEHERAZADE_EXCLUDE_ROOTS requires absolute paths"
            );
            let excluded = path.canonicalize().unwrap_or(path);
            ensure!(
                !start.starts_with(excluded),
                "root excluded by SCHEHERAZADE_EXCLUDE_ROOTS"
            );
        }
    }
    // Temporary directories themselves can have opaque dot-prefixed names.
    // Still protect hidden children inside them, and never exempt home state.
    let temp = std::env::temp_dir().canonicalize().ok();
    let private = start.ancestors().any(|dir| {
        Some(dir) != home.as_deref()
            && dir
                .file_name()
                .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
            && (home.as_ref().is_some_and(|h| dir.starts_with(h))
                || (Some(dir) != temp.as_deref() && dir.parent() != temp.as_deref()))
    });
    ensure!(
        !private || (explicit && allow_private),
        "private or temporary tree: indexing requires --project PATH --allow-private-root"
    );
    for dir in start.ancestors() {
        if dir.parent().is_none() || home.as_ref().is_some_and(|h| h.starts_with(dir)) {
            ensure!(
                dir != start,
                "refusing to index home or a filesystem ancestor"
            );
            break;
        }
        if explicit || MARKERS.iter().any(|m| dir.join(m).exists()) {
            return Ok(dir.to_owned());
        }
    }
    bail!("no project marker; use --project PATH to index a document directory")
}

// Profiles with isolated home directories can share a user-owned lock directory.
pub fn scan_slot() -> Result<Option<NamedLock>> {
    let base = std::env::var_os("SCHEHERAZADE_LOCK_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::cache_dir().map(|d| d.join("scheherazade/locks")))
        .context("missing cache directory for scan locks")?;
    ensure!(base.is_absolute(), "SCHEHERAZADE_LOCK_DIR must be absolute");
    let start = std::time::Instant::now();
    loop {
        let slot = reserve(&base)?;
        if slot.is_some() || start.elapsed() >= std::time::Duration::from_secs(2) {
            return Ok(slot);
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
}

fn reserve(base: &Path) -> Result<Option<NamedLock>> {
    for i in 0..2 {
        if let Some(lock) = try_acquire_named_lock("sync", &base.join(format!("scan-{i}")))? {
            return Ok(Some(lock));
        }
    }
    Ok(None)
}

pub struct Budget {
    files: u64,
    bytes: u64,
}

impl Budget {
    pub fn new() -> Result<Self> {
        fn limit(key: &str, default: u64) -> Result<u64> {
            match std::env::var(key) {
                Ok(v) => v.parse().with_context(|| format!("invalid {key}")),
                Err(std::env::VarError::NotPresent) => Ok(default),
                Err(e) => Err(e.into()),
            }
        }
        Ok(Self {
            files: limit("SCHEHERAZADE_MAX_FILES", 50_000)?,
            bytes: limit("SCHEHERAZADE_MAX_BYTES", 512 * 1024 * 1024)?,
        })
    }

    pub fn charge(&mut self, bytes: u64) -> Result<()> {
        self.files = self.files.checked_sub(1).context(
            "scan exceeds SCHEHERAZADE_MAX_FILES; narrow the root or increase the limit",
        )?;
        self.bytes = self.bytes.checked_sub(bytes).context(
            "scan exceeds SCHEHERAZADE_MAX_BYTES; narrow the root or increase the limit",
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_bounded_and_reusable() {
        let dir = tempfile::tempdir().unwrap();
        let take = || reserve(dir.path()).unwrap();
        let first = take().unwrap();
        let _second = take().unwrap();
        assert!(take().is_none());
        drop(first);
        assert!(take().is_some());
    }
}
