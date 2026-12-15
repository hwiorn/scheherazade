//! Emacs Tree-sitter grammar library manager (`libtree-sitter-<lang>.{dylib,so,dll}`).
//!
//! Manages compiled grammar shared libraries in Emacs's `tree-sitter` directory
//! (default `~/.emacs.d/tree-sitter` or `$SCHEHERAZADE_TREESIT_DIR`), using atomic
//! staging + rename and a named flock so concurrent Emacs/CLI invocations never corrupt libraries.

use anyhow::{Context, Result, bail};
use sch_core::acquire_named_lock;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize)]
pub struct GrammarSpec {
    pub lang: &'static str,
    pub repo_url: &'static str,
    pub revision: Option<&'static str>,
    pub src_subdir: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct GrammarStatus {
    pub lang: String,
    pub path: String,
    pub size_bytes: u64,
}

pub const GRAMMAR_CATALOG: &[GrammarSpec] = &[
    GrammarSpec {
        lang: "rust",
        repo_url: "https://github.com/tree-sitter/tree-sitter-rust",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "python",
        repo_url: "https://github.com/tree-sitter/tree-sitter-python",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "javascript",
        repo_url: "https://github.com/tree-sitter/tree-sitter-javascript",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "typescript",
        repo_url: "https://github.com/tree-sitter/tree-sitter-typescript",
        revision: None,
        src_subdir: "typescript/src",
    },
    GrammarSpec {
        lang: "tsx",
        repo_url: "https://github.com/tree-sitter/tree-sitter-typescript",
        revision: None,
        src_subdir: "tsx/src",
    },
    GrammarSpec {
        lang: "go",
        repo_url: "https://github.com/tree-sitter/tree-sitter-go",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "ruby",
        repo_url: "https://github.com/tree-sitter/tree-sitter-ruby",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "c",
        repo_url: "https://github.com/tree-sitter/tree-sitter-c",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "cpp",
        repo_url: "https://github.com/tree-sitter/tree-sitter-cpp",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "java",
        repo_url: "https://github.com/tree-sitter/tree-sitter-java",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "json",
        repo_url: "https://github.com/tree-sitter/tree-sitter-json",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "yaml",
        repo_url: "https://github.com/tree-sitter-grammars/tree-sitter-yaml",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "toml",
        repo_url: "https://github.com/tree-sitter-grammars/tree-sitter-toml",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "bash",
        repo_url: "https://github.com/tree-sitter/tree-sitter-bash",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "css",
        repo_url: "https://github.com/tree-sitter/tree-sitter-css",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "html",
        repo_url: "https://github.com/tree-sitter/tree-sitter-html",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "elisp",
        repo_url: "https://github.com/Wilfred/tree-sitter-elisp",
        revision: None,
        src_subdir: "src",
    },
];

pub fn default_treesit_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("SCHEHERAZADE_TREESIT_DIR")
        && !env_dir.trim().is_empty()
    {
        return PathBuf::from(env_dir);
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".emacs.d")
        .join("tree-sitter")
}

pub fn shared_lib_ext() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "dylib"
    }
    #[cfg(target_os = "windows")]
    {
        "dll"
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        "so"
    }
}

pub fn validate_lang_name(lang: &str) -> Result<()> {
    if lang.is_empty()
        || !lang
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        || lang.starts_with('-')
    {
        bail!("invalid tree-sitter language name: '{lang}'");
    }
    Ok(())
}

pub fn grammar_filename(lang: &str) -> Result<String> {
    validate_lang_name(lang)?;
    Ok(format!("libtree-sitter-{lang}.{}", shared_lib_ext()))
}

pub fn lookup_grammar(lang: &str) -> Option<&'static GrammarSpec> {
    GRAMMAR_CATALOG.iter().find(|g| g.lang == lang)
}

pub fn list_installed_grammars(dir: &Path) -> Result<Vec<GrammarStatus>> {
    let mut out = Vec::new();
    if !dir.exists() {
        return Ok(out);
    }
    let ext = shared_lib_ext();
    let suffix = format!(".{ext}");
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let fname = entry.file_name();
        let Some(name_str) = fname.to_str() else {
            continue;
        };
        if let Some(rest) = name_str.strip_prefix("libtree-sitter-")
            && let Some(lang) = rest.strip_suffix(&suffix)
        {
            let meta = entry.metadata()?;
            if meta.is_file() {
                out.push(GrammarStatus {
                    lang: lang.to_string(),
                    path: entry.path().to_string_lossy().into_owned(),
                    size_bytes: meta.len(),
                });
            }
        }
    }
    out.sort_by(|a, b| a.lang.cmp(&b.lang));
    Ok(out)
}

pub fn remove_grammar(dir: &Path, lang: &str) -> Result<bool> {
    let fname = grammar_filename(lang)?;
    fs::create_dir_all(dir)?;
    let _lock = acquire_named_lock(&format!("treesit-{lang}"), dir)?;
    let target = dir.join(&fname);
    if !target.exists() {
        return Ok(false);
    }
    fs::remove_file(&target)
        .with_context(|| format!("failed to remove grammar '{}'", target.display()))?;
    Ok(true)
}

pub fn ensure_grammar(dir: &Path, lang: &str, force_rebuild: bool) -> Result<GrammarStatus> {
    let fname = grammar_filename(lang)?;
    fs::create_dir_all(dir)?;
    let dest = dir.join(&fname);
    if !force_rebuild && dest.is_file() {
        let meta = fs::metadata(&dest)?;
        if meta.len() > 0 {
            return Ok(GrammarStatus {
                lang: lang.to_string(),
                path: dest.to_string_lossy().into_owned(),
                size_bytes: meta.len(),
            });
        }
    }

    let spec = lookup_grammar(lang).ok_or_else(|| {
        anyhow::anyhow!(
            "unsupported tree-sitter language '{lang}' (run `scheherazade treesit status` to see catalog)"
        )
    })?;

    // Clone and compile in an isolated temp directory WITHOUT holding any directory-wide lock
    // so concurrent grammar queries or removals of other languages are never blocked.
    let tmp_work = tempfile::tempdir_in(dir)
        .or_else(|_| tempfile::tempdir())
        .context("failed to create temp build directory for tree-sitter grammar")?;
    let repo_dir = tmp_work.path().join("repo");

    let mut clone = Command::new("git");
    clone.args(["clone", "--depth", "1", spec.repo_url]);
    if let Some(rev) = spec.revision {
        clone.args(["--branch", rev]);
    }
    clone.arg(&repo_dir);
    let clone_out = clone
        .output()
        .context("failed to run `git clone` for tree-sitter grammar")?;
    if !clone_out.status.success() {
        bail!(
            "git clone failed for '{lang}': {}",
            String::from_utf8_lossy(&clone_out.stderr).trim()
        );
    }

    let src_dir = repo_dir.join(spec.src_subdir);
    let parser_c = src_dir.join("parser.c");
    if !parser_c.is_file() {
        bail!("parser.c not found at '{}'", parser_c.display());
    }
    let scanner_c = src_dir.join("scanner.c");
    let scanner_cc = src_dir.join("scanner.cc");

    let staged_lib = tmp_work.path().join(&fname);
    compile_grammar_shared_lib(
        tmp_work.path(),
        &src_dir,
        &parser_c,
        scanner_c.is_file().then_some(scanner_c.as_path()),
        scanner_cc.is_file().then_some(scanner_cc.as_path()),
        &staged_lib,
    )?;

    // Stage into target dir before locking, then hold per-language lock ONLY for the atomic rename
    let tmp_dest = dir.join(format!(".{fname}.tmp-{}", std::process::id()));
    fs::copy(&staged_lib, &tmp_dest)?;
    let size_bytes = fs::metadata(&tmp_dest)?.len();
    let rename_res = {
        let _lock = acquire_named_lock(&format!("treesit-{lang}"), dir)?;
        fs::rename(&tmp_dest, &dest)
    };
    if let Err(e) = rename_res {
        let _ = fs::remove_file(&tmp_dest);
        return Err(e)
            .with_context(|| format!("failed to move compiled grammar into '{}'", dest.display()));
    }

    Ok(GrammarStatus {
        lang: lang.to_string(),
        path: dest.to_string_lossy().into_owned(),
        size_bytes,
    })
}

fn compile_grammar_shared_lib(
    work_dir: &Path,
    src_dir: &Path,
    parser_c: &Path,
    scanner_c: Option<&Path>,
    scanner_cc: Option<&Path>,
    output_lib: &Path,
) -> Result<()> {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".to_string());

    // 1. Always compile parser.c with the C compiler (never C++, even when scanner.cc is present)
    let parser_obj = work_dir.join("parser.o");
    let out = Command::new(&cc)
        .args(["-c", "-fPIC", "-O2", "-I"])
        .arg(src_dir)
        .arg(parser_c)
        .arg("-o")
        .arg(&parser_obj)
        .output()
        .with_context(|| format!("failed to invoke C compiler '{cc}'"))?;
    if !out.status.success() {
        bail!(
            "parser.c compilation failed ({cc}): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }

    let mut objs = vec![parser_obj];
    let mut use_cxx_linker = false;

    // 2. Compile optional scanner.c (C) or scanner.cc (C++) separately
    if let Some(sc) = scanner_c {
        let scan_obj = work_dir.join("scanner.o");
        let out = Command::new(&cc)
            .args(["-c", "-fPIC", "-O2", "-I"])
            .arg(src_dir)
            .arg(sc)
            .arg("-o")
            .arg(&scan_obj)
            .output()
            .with_context(|| format!("failed to invoke C compiler '{cc}' for scanner.c"))?;
        if !out.status.success() {
            bail!(
                "scanner.c compilation failed ({cc}): {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        objs.push(scan_obj);
    } else if let Some(scc) = scanner_cc {
        use_cxx_linker = true;
        let scan_obj = work_dir.join("scanner.o");
        let out = Command::new(&cxx)
            .args(["-c", "-fPIC", "-O2", "-I"])
            .arg(src_dir)
            .arg(scc)
            .arg("-o")
            .arg(&scan_obj)
            .output()
            .with_context(|| format!("failed to invoke C++ compiler '{cxx}' for scanner.cc"))?;
        if !out.status.success() {
            bail!(
                "scanner.cc compilation failed ({cxx}): {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        objs.push(scan_obj);
    }

    // 3. Link compiled object(s) into the shared grammar library
    let linker = if use_cxx_linker { &cxx } else { &cc };
    let mut link = Command::new(linker);
    #[cfg(target_os = "macos")]
    link.args(["-shared", "-dynamiclib"]);
    #[cfg(not(target_os = "macos"))]
    link.arg("-shared");
    for obj in &objs {
        link.arg(obj);
    }
    link.arg("-o").arg(output_lib);

    let out = link
        .output()
        .with_context(|| format!("failed to invoke linker '{linker}'"))?;
    if !out.status.success() {
        bail!(
            "grammar link failed ({linker}): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_lang_names_lists_and_removes_grammars() {
        assert!(validate_lang_name("rust").is_ok());
        assert!(validate_lang_name("c_sharp").is_ok());
        assert!(validate_lang_name("../evil").is_err());
        assert!(validate_lang_name("").is_err());
        assert!(validate_lang_name("-flag").is_err());
        assert!(lookup_grammar("ruby").is_some());
        assert!(lookup_grammar("rust").is_some());

        let dir = tempfile::tempdir().unwrap();
        let fname = grammar_filename("rust").unwrap();
        let lib = dir.path().join(&fname);
        fs::write(&lib, b"fake-shared-lib").unwrap();

        let installed = list_installed_grammars(dir.path()).unwrap();
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].lang, "rust");

        // ensure_grammar returns immediately when non-empty library already exists
        let ensured = ensure_grammar(dir.path(), "rust", false).unwrap();
        assert_eq!(ensured.lang, "rust");
        assert_eq!(ensured.size_bytes, 15);

        assert!(remove_grammar(dir.path(), "rust").unwrap());
        assert!(!remove_grammar(dir.path(), "rust").unwrap());
        assert!(list_installed_grammars(dir.path()).unwrap().is_empty());
    }
}
