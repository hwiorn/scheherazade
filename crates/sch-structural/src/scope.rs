use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use crate::error::StructuralError;

/// Canonical project root and the canonical directory-or-file the search is
/// restricted to. `scope` is always `root` or a descendant of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub root: PathBuf,
    pub scope: PathBuf,
}

fn io_err(path: &Path, e: &std::io::Error) -> StructuralError {
    StructuralError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    }
}

/// Resolve `requested` (relative to `root`, or absolute) and prove it stays
/// inside `root`: any `..` component is rejected up front, and the canonical
/// form (symlinks resolved) must still start with the canonical root.
pub fn resolve(root: &Path, requested: Option<&str>) -> Result<Scope, StructuralError> {
    let canon_root = root.canonicalize().map_err(|e| io_err(root, &e))?;
    let Some(requested) = requested.map(str::trim).filter(|p| !p.is_empty()) else {
        return Ok(Scope {
            scope: canon_root.clone(),
            root: canon_root,
        });
    };
    let escape = || StructuralError::PathEscape {
        path: requested.to_string(),
    };
    let req = Path::new(requested);
    if req.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(escape());
    }
    let candidate = if req.is_absolute() {
        if !req.starts_with(&canon_root) && !req.starts_with(root) {
            return Err(escape());
        }
        req.to_path_buf()
    } else {
        root.join(req)
    };
    let canon = candidate.canonicalize().map_err(|e| match e.kind() {
        ErrorKind::NotFound => StructuralError::PathNotFound {
            path: requested.to_string(),
        },
        _ => io_err(&candidate, &e),
    })?;
    if !canon.starts_with(&canon_root) {
        return Err(escape());
    }
    Ok(Scope {
        root: canon_root,
        scope: canon,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_and_empty_resolve_to_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let a = resolve(dir.path(), None).unwrap();
        let b = resolve(dir.path(), Some("  ")).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.root, a.scope);
    }

    #[test]
    fn nested_relative_path_resolves_inside_root() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
        let s = resolve(dir.path(), Some("a/b")).unwrap();
        assert!(s.scope.ends_with("a/b"));
        assert!(s.scope.starts_with(&s.root));
    }

    #[test]
    fn parent_components_are_rejected_even_when_they_stay_inside() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a")).unwrap();
        let err = resolve(dir.path(), Some("a/../a")).unwrap_err();
        assert!(matches!(err, StructuralError::PathEscape { .. }));
    }

    #[test]
    fn absolute_inside_root_is_accepted_and_outside_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("in")).unwrap();
        let inside = dir.path().join("in");
        assert!(resolve(dir.path(), Some(inside.to_str().unwrap())).is_ok());
        let err = resolve(dir.path(), Some(outside.path().to_str().unwrap())).unwrap_err();
        assert!(matches!(err, StructuralError::PathEscape { .. }));
    }

    #[test]
    fn missing_path_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let err = resolve(dir.path(), Some("nope")).unwrap_err();
        assert!(matches!(err, StructuralError::PathNotFound { .. }));
    }

    #[test]
    fn missing_root_is_an_io_error() {
        let err = resolve(Path::new("/definitely/not/here"), None).unwrap_err();
        assert!(matches!(err, StructuralError::Io { .. }));
    }
}
