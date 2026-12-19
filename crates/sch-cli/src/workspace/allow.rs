//! The user-level list of directories a workspace may link to.
//!
//! A project's own `.scheherazade/workspace.json` names its siblings, and that file can arrive
//! with a cloned repository. It must not be able to grant itself a read of another project on
//! this machine, so the grant lives in a file the clone cannot write: one JSON list in the
//! user's config directory. A sibling is opened only when its canonical root is one of the
//! listed directories or inside one. Whatever goes wrong while reading the list leaves it empty,
//! which rejects every sibling.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const ALLOW_FILE_ENV: &str = "SCHEHERAZADE_WORKSPACE_ALLOW_FILE";

const ALLOW_FILE_NAME: &str = "allowed-roots.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AllowFile {
    allowed_roots: Vec<String>,
}

/// The allowlist as one query sees it.
pub struct Allowlist {
    file: Option<PathBuf>,
    /// Canonical, existing directories.
    roots: Vec<PathBuf>,
    /// Entries that were ignored and why the list as a whole may be unusable.
    pub notes: Vec<String>,
    found: bool,
}

/// `override_path`, else `$SCHEHERAZADE_WORKSPACE_ALLOW_FILE`, else
/// `${XDG_CONFIG_HOME:-$HOME/.config}/scheherazade/allowed-roots.json`.
pub fn allow_file_path(override_path: Option<&Path>) -> Result<PathBuf, String> {
    resolve_allow_file(
        override_path,
        |name| std::env::var_os(name),
        dirs::home_dir(),
    )
}

fn resolve_allow_file(
    override_path: Option<&Path>,
    env: impl Fn(&str) -> Option<OsString>,
    home: Option<PathBuf>,
) -> Result<PathBuf, String> {
    let set = |name: &str| env(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let (path, source) = if let Some(path) = override_path {
        (path.to_path_buf(), "the configured allowlist path")
    } else if let Some(path) = set(ALLOW_FILE_ENV) {
        (path, ALLOW_FILE_ENV)
    } else if let Some(dir) = set("XDG_CONFIG_HOME").filter(|d| d.is_absolute()) {
        return Ok(dir.join("scheherazade").join(ALLOW_FILE_NAME));
    } else if let Some(home) = home {
        return Ok(home
            .join(".config")
            .join("scheherazade")
            .join(ALLOW_FILE_NAME));
    } else {
        return Err(format!(
            "no allowlist location: set {ALLOW_FILE_ENV}, XDG_CONFIG_HOME or HOME"
        ));
    };
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!(
            "{source} must be an absolute path, got {}",
            path.display()
        ))
    }
}

impl Allowlist {
    pub fn load(override_path: Option<&Path>) -> Allowlist {
        match allow_file_path(override_path) {
            Ok(file) => Allowlist::read(&file, dirs::home_dir().as_deref()),
            Err(why) => Allowlist {
                file: None,
                roots: Vec::new(),
                notes: vec![format!("{why}; every sibling is rejected")],
                found: false,
            },
        }
    }

    fn read(file: &Path, home: Option<&Path>) -> Allowlist {
        let mut list = Allowlist {
            file: Some(file.to_path_buf()),
            roots: Vec::new(),
            notes: Vec::new(),
            found: true,
        };
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                list.found = false;
                return list;
            }
            Err(e) => {
                list.unusable(file, &e.to_string());
                return list;
            }
        };
        let parsed: AllowFile = match serde_json::from_str(&text) {
            Ok(parsed) => parsed,
            Err(e) => {
                list.unusable(file, &e.to_string());
                return list;
            }
        };
        for entry in parsed.allowed_roots {
            match usable_root(&entry, home) {
                Ok(root) => list.roots.push(root),
                Err(why) => list
                    .notes
                    .push(format!("ignored allowlist entry {entry:?}: {why}")),
            }
        }
        list
    }

    fn unusable(&mut self, file: &Path, why: &str) {
        self.notes.push(format!(
            "cannot use {}: {why}; every sibling is rejected",
            file.display()
        ));
    }

    /// Whether `canonical` (symlinks already resolved) is an allowed root or inside one.
    pub fn permits(&self, canonical: &Path) -> bool {
        self.roots.iter().any(|root| canonical.starts_with(root))
    }

    /// Why `canonical` is refused, with the command that would allow it.
    pub fn refusal(&self, canonical: &Path) -> String {
        let hint = format!(
            "allow it with: scheherazade workspace allow {}",
            shell_word(canonical)
        );
        match (&self.file, self.found) {
            (Some(file), false) => format!("no allowlist at {}; {hint}", file.display()),
            (Some(file), true) => {
                format!("not inside an allowed root of {}; {hint}", file.display())
            }
            (None, _) => format!("no allowlist file could be located; {hint}"),
        }
    }

    pub fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    pub fn exists(&self) -> bool {
        self.found
    }
}

fn usable_root(entry: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    let path = Path::new(entry);
    if !path.is_absolute() {
        return Err("not an absolute path".into());
    }
    let canonical = match path.canonicalize() {
        Ok(c) if c.is_dir() => c,
        Ok(_) => return Err("not a directory".into()),
        Err(e) => return Err(e.to_string()),
    };
    match too_wide(&canonical, home) {
        Some(why) => Err(format!("refusing it: {why}")),
        None => Ok(canonical),
    }
}

/// `path` as one shell word: bare when it is made of safe characters, else single-quoted.
fn shell_word(path: &Path) -> String {
    let text = path.display().to_string();
    let safe = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+=:,@%".contains(c));
    if safe {
        text
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// What `workspace allow` did.
#[derive(Debug, PartialEq, Eq)]
pub enum Allowed {
    Added(PathBuf),
    AlreadyAllowed(PathBuf),
}

/// The entries of an existing file, as written. Anything the file holds is kept as it is.
fn read_entries(file: &Path) -> Result<Option<Vec<String>>> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    let parsed: AllowFile = serde_json::from_str(&text).with_context(|| {
        format!(
            "{} is not a valid allowlist; fix or remove it first",
            file.display()
        )
    })?;
    Ok(Some(parsed.allowed_roots))
}

/// Adds the canonical form of `dir` to the file at `file`. Idempotent.
pub fn allow(file: &Path, dir: &Path) -> Result<Allowed> {
    allow_with_home(file, dir, dirs::home_dir())
}

fn allow_with_home(file: &Path, dir: &Path, home: Option<PathBuf>) -> Result<Allowed> {
    let canonical = dir
        .canonicalize()
        .with_context(|| format!("cannot open {}", dir.display()))?;
    if !canonical.is_dir() {
        bail!("{} is not a directory", canonical.display());
    }
    if let Some(why) = too_wide(&canonical, home.as_deref()) {
        bail!("refusing to allow {}: {why}", canonical.display());
    }
    let mut entries = read_entries(file)?.unwrap_or_default();
    let text = canonical.to_string_lossy().into_owned();
    if entries.contains(&text) {
        return Ok(Allowed::AlreadyAllowed(canonical));
    }
    entries.push(text);
    write_entries(file, &entries)?;
    Ok(Allowed::Added(canonical))
}

/// Why `canonical` must not be a root, or `None`. `/`, the home directory and anything above it
/// would hand over every project of the user; a directory every local user can write into lets
/// another user plant a sibling project there that the list would then trust.
fn too_wide(canonical: &Path, home: Option<&Path>) -> Option<String> {
    let home = home.and_then(|h| h.canonicalize().ok());
    let covers_home = home.as_ref().is_some_and(|h| h.starts_with(canonical));
    if canonical.parent().is_none() || covers_home {
        return Some(
            "it contains your whole home directory, so it would let any project link to every \
             other project of yours; allow the directory of the one project you trust (or a \
             dedicated folder that holds only trusted projects)"
                .into(),
        );
    }
    if world_writable(canonical) {
        return Some(
            "it is writable by every local user, so another user could plant a sibling project \
             inside it; allow a directory only you can write to"
                .into(),
        );
    }
    None
}

#[cfg(unix)]
fn world_writable(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(dir).is_ok_and(|m| m.permissions().mode() & 0o002 != 0)
}

#[cfg(not(unix))]
fn world_writable(_dir: &Path) -> bool {
    false
}

/// Removes every entry of the file that names `dir`. Returns the entries removed.
pub fn revoke(file: &Path, dir: &Path) -> Result<Vec<String>> {
    let Some(entries) = read_entries(file)? else {
        bail!("no allowlist at {}", file.display());
    };
    let absolute = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir()
            .context("cannot resolve a relative directory")?
            .join(dir)
    };
    let canonical = dir.canonicalize().ok();
    let names_dir = |entry: &str| {
        let entry = Path::new(entry);
        entry == absolute
            || canonical.as_deref() == Some(entry)
            || canonical.is_some() && entry.canonicalize().ok() == canonical
    };
    let (removed, kept): (Vec<String>, Vec<String>) =
        entries.into_iter().partition(|e| names_dir(e));
    if removed.is_empty() {
        bail!("{} is not in {}", dir.display(), file.display());
    }
    write_entries(file, &kept)?;
    Ok(removed)
}

/// Replaces the file atomically. The parent directory is created 0700 and the temporary file
/// (which becomes the file) is created 0600 by `tempfile`.
fn write_entries(file: &Path, entries: &[String]) -> Result<()> {
    let parent = file
        .parent()
        .with_context(|| format!("{} has no parent directory", file.display()))?;
    let mut dirs = std::fs::DirBuilder::new();
    dirs.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dirs, 0o700);
    dirs.create(parent)
        .with_context(|| format!("creating {}", parent.display()))?;
    let body = serde_json::to_string_pretty(&serde_json::json!({ "allowed_roots": entries }))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("creating a temporary file in {}", parent.display()))?;
    temp.write_all(body.as_bytes())?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    temp.persist(file)
        .map_err(|e| e.error)
        .with_context(|| format!("replacing {}", file.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| OsString::from(v))
        }
    }

    #[test]
    fn the_location_is_the_override_then_the_env_var_then_xdg_then_home() {
        let all = [
            (ALLOW_FILE_ENV, "/env/allow.json"),
            ("XDG_CONFIG_HOME", "/xdg"),
        ];
        let home = Some(PathBuf::from("/home/u"));
        assert_eq!(
            resolve_allow_file(Some(Path::new("/o/a.json")), env_of(&all), home.clone()),
            Ok(PathBuf::from("/o/a.json"))
        );
        assert_eq!(
            resolve_allow_file(None, env_of(&all), home.clone()),
            Ok(PathBuf::from("/env/allow.json"))
        );
        assert_eq!(
            resolve_allow_file(None, env_of(&all[1..]), home.clone()),
            Ok(PathBuf::from("/xdg/scheherazade/allowed-roots.json"))
        );
        assert_eq!(
            resolve_allow_file(None, env_of(&[]), home.clone()),
            Ok(PathBuf::from(
                "/home/u/.config/scheherazade/allowed-roots.json"
            ))
        );
    }

    #[test]
    fn an_empty_variable_counts_as_unset_and_a_relative_one_is_refused() {
        let home = Some(PathBuf::from("/home/u"));
        let empty = [(ALLOW_FILE_ENV, ""), ("XDG_CONFIG_HOME", "")];
        assert_eq!(
            resolve_allow_file(None, env_of(&empty), home.clone()),
            Ok(PathBuf::from(
                "/home/u/.config/scheherazade/allowed-roots.json"
            ))
        );
        let relative = [(ALLOW_FILE_ENV, "allow.json")];
        let err = resolve_allow_file(None, env_of(&relative), home.clone()).unwrap_err();
        assert!(
            err.contains("absolute") && err.contains("allow.json"),
            "{err}"
        );
        let relative_xdg = [("XDG_CONFIG_HOME", "cfg")];
        assert_eq!(
            resolve_allow_file(None, env_of(&relative_xdg), home),
            Ok(PathBuf::from(
                "/home/u/.config/scheherazade/allowed-roots.json"
            ))
        );
        assert!(resolve_allow_file(None, env_of(&[]), None).is_err());
    }

    fn file_in(dir: &tempfile::TempDir) -> PathBuf {
        dir.path()
            .join("cfg")
            .join("scheherazade")
            .join("allowed-roots.json")
    }

    fn entries(file: &Path) -> Vec<String> {
        read_entries(file).unwrap().unwrap()
    }

    #[test]
    fn allow_creates_the_file_and_its_directory_private_and_lists_the_canonical_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let file = file_in(&tmp);
        let project = tmp.path().join("projects").join("a");
        fs::create_dir_all(&project).unwrap();
        let via_dots = project.join("..").join("a");
        let done = allow_with_home(&file, &via_dots, None).unwrap();
        assert_eq!(done, Allowed::Added(project.canonicalize().unwrap()));
        assert_eq!(
            entries(&file),
            vec![project.canonicalize().unwrap().display().to_string()]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&file), 0o600);
            assert_eq!(mode(file.parent().unwrap()), 0o700);
        }
        let leftovers: Vec<_> = fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, vec![OsString::from("allowed-roots.json")]);
    }

    #[test]
    fn allow_is_idempotent_and_keeps_other_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let file = file_in(&tmp);
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        allow_with_home(&file, &a, None).unwrap();
        allow_with_home(&file, &b, None).unwrap();
        let before = fs::read(&file).unwrap();
        let again = allow_with_home(&file, &a, None).unwrap();
        assert_eq!(again, Allowed::AlreadyAllowed(a.canonicalize().unwrap()));
        assert_eq!(fs::read(&file).unwrap(), before);
        assert_eq!(entries(&file).len(), 2);
    }

    #[test]
    fn allow_refuses_a_file_and_a_missing_path() {
        let tmp = tempfile::tempdir().unwrap();
        let file = file_in(&tmp);
        let plain = tmp.path().join("plain.txt");
        fs::write(&plain, "x").unwrap();
        let err = allow_with_home(&file, &plain, None).unwrap_err();
        assert!(err.to_string().contains("not a directory"), "{err:#}");
        assert!(allow_with_home(&file, &tmp.path().join("nope"), None).is_err());
        assert!(!file.exists());
    }

    #[test]
    fn allow_refuses_the_root_the_home_directory_and_anything_above_it() {
        let tmp = tempfile::tempdir().unwrap();
        let file = file_in(&tmp);
        let home = tmp.path().join("users").join("me");
        let projects = home.join("projects");
        fs::create_dir_all(&projects).unwrap();
        for wide in [Path::new("/"), home.as_path(), home.parent().unwrap()] {
            let err = allow_with_home(&file, wide, Some(home.clone())).unwrap_err();
            assert!(
                err.to_string().contains("whole home directory"),
                "{wide:?}: {err:#}"
            );
        }
        let root_err = allow_with_home(&file, Path::new("/"), None).unwrap_err();
        assert!(root_err.to_string().contains("refusing"), "{root_err:#}");
        assert!(!file.exists());
        allow_with_home(&file, &projects, Some(home)).unwrap();
        assert_eq!(entries(&file).len(), 1);
    }

    #[test]
    fn allow_does_not_overwrite_a_file_it_cannot_read() {
        let tmp = tempfile::tempdir().unwrap();
        let file = file_in(&tmp);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "{ hand written, broken").unwrap();
        let err = allow_with_home(&file, tmp.path(), None).unwrap_err();
        assert!(err.to_string().contains("not a valid allowlist"), "{err:#}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "{ hand written, broken");
    }

    #[test]
    fn revoke_removes_the_entry_also_for_a_dir_that_is_gone_or_reached_through_a_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let file = file_in(&tmp);
        let (a, b, c) = (
            tmp.path().join("a"),
            tmp.path().join("b"),
            tmp.path().join("c"),
        );
        for d in [&a, &b, &c] {
            fs::create_dir_all(d).unwrap();
            allow_with_home(&file, d, None).unwrap();
        }
        assert_eq!(revoke(&file, &a).unwrap().len(), 1);
        #[cfg(unix)]
        {
            let link = tmp.path().join("link-to-b");
            std::os::unix::fs::symlink(&b, &link).unwrap();
            assert_eq!(revoke(&file, &link).unwrap().len(), 1);
        }
        fs::remove_dir(&c).unwrap();
        assert_eq!(revoke(&file, &c).unwrap().len(), 1);
        #[cfg(unix)]
        assert!(entries(&file).is_empty());
    }

    #[test]
    fn revoke_names_what_is_wrong_when_nothing_matches() {
        let tmp = tempfile::tempdir().unwrap();
        let file = file_in(&tmp);
        let err = revoke(&file, tmp.path()).unwrap_err();
        assert!(err.to_string().contains("no allowlist at"), "{err:#}");
        let a = tmp.path().join("a");
        fs::create_dir_all(&a).unwrap();
        allow_with_home(&file, &a, None).unwrap();
        let err = revoke(&file, tmp.path()).unwrap_err();
        assert!(err.to_string().contains("is not in"), "{err:#}");
        assert_eq!(entries(&file).len(), 1);
    }

    #[test]
    fn a_written_allowlist_is_read_back_and_permits_the_dir_and_what_is_inside_only() {
        let tmp = tempfile::tempdir().unwrap();
        let file = file_in(&tmp);
        let allowed = tmp.path().join("repos");
        let inside = allowed.join("x").join("y");
        let lookalike = tmp.path().join("repos2");
        for d in [&inside, &lookalike] {
            fs::create_dir_all(d).unwrap();
        }
        allow_with_home(&file, &allowed, None).unwrap();
        let list = Allowlist::read(&file, None);
        assert!(list.notes.is_empty() && list.exists());
        for ok in [&allowed, &inside] {
            assert!(list.permits(&ok.canonicalize().unwrap()), "{ok:?}");
        }
        for no in [&lookalike, &tmp.path().to_path_buf()] {
            assert!(!list.permits(&no.canonicalize().unwrap()), "{no:?}");
        }
        assert!(!list.permits(Path::new("/")));
    }

    #[test]
    fn the_refusal_names_the_file_and_quotes_an_awkward_path() {
        let list = Allowlist::read(Path::new("/nonexistent-dir/allowed-roots.json"), None);
        let why = list.refusal(Path::new("/srv/my repos/it's"));
        assert!(
            why.contains("no allowlist at /nonexistent-dir/allowed-roots.json"),
            "{why}"
        );
        assert!(
            why.ends_with("allow it with: scheherazade workspace allow '/srv/my repos/it'\\''s'"),
            "{why}"
        );
        assert_eq!(shell_word(Path::new("/a/b-c_d.e")), "/a/b-c_d.e");
    }

    fn write_list(file: &Path, entries: &[&Path]) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let roots: Vec<String> = entries.iter().map(|e| e.display().to_string()).collect();
        fs::write(
            file,
            serde_json::json!({ "allowed_roots": roots }).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn a_hand_edited_list_naming_the_root_the_home_or_above_it_is_ignored_with_a_note() {
        let tmp = tempfile::tempdir().unwrap();
        let file = file_in(&tmp);
        let home = tmp.path().join("users").join("me");
        let projects = home.join("projects");
        fs::create_dir_all(&projects).unwrap();
        let wide = [Path::new("/"), home.as_path(), home.parent().unwrap()];
        let mut all = wide.to_vec();
        all.push(&projects);
        write_list(&file, &all);
        let list = Allowlist::read(&file, Some(&home));
        assert_eq!(list.roots(), [projects.canonicalize().unwrap()]);
        assert_eq!(list.notes.len(), 3, "{:?}", list.notes);
        for (note, entry) in list.notes.iter().zip(wide) {
            assert!(note.starts_with("ignored allowlist entry "), "{note}");
            assert!(
                note.contains(&format!("{:?}", entry.display().to_string())),
                "{note}"
            );
            assert!(note.contains("whole home directory"), "{note}");
            assert!(!note.contains('\n'), "{note}");
        }
        assert!(!list.permits(&projects.join("..").canonicalize().unwrap()));
    }

    #[cfg(unix)]
    fn world_writable(dir: &Path) {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(dir).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o777)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_world_writable_root_is_ignored_when_the_list_is_loaded() {
        let tmp = tempfile::tempdir().unwrap();
        let file = file_in(&tmp);
        let open = tmp.path().join("shared");
        let normal = tmp.path().join("mine");
        world_writable(&open);
        fs::create_dir_all(&normal).unwrap();
        let group = tmp.path().join("team");
        fs::create_dir_all(&group).unwrap();
        fs::set_permissions(&group, std::os::unix::fs::PermissionsExt::from_mode(0o775)).unwrap();
        write_list(&file, &[&open, &normal, &group]);
        let list = Allowlist::read(&file, None);
        assert_eq!(
            list.roots(),
            [
                normal.canonicalize().unwrap(),
                group.canonicalize().unwrap()
            ]
        );
        assert_eq!(list.notes.len(), 1, "{:?}", list.notes);
        assert!(list.notes[0].contains(&format!("{:?}", open.display().to_string())));
        assert!(
            list.notes[0].contains("writable by every local user"),
            "{:?}",
            list.notes
        );
        assert!(!list.permits(&open.canonicalize().unwrap().join("planted")));
    }

    #[cfg(unix)]
    #[test]
    fn allow_refuses_a_world_writable_directory_and_names_why() {
        let tmp = tempfile::tempdir().unwrap();
        let file = file_in(&tmp);
        let open = tmp.path().join("shared");
        world_writable(&open);
        let err = allow_with_home(&file, &open, None).unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("refusing to allow"), "{text}");
        assert!(text.contains("writable by every local user"), "{text}");
        assert!(!file.exists());
    }
}
