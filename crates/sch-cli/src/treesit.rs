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

/// Curated catalog of Tree-sitter grammars covering full `treesit-auto` parity (62) plus
/// Emacs/web/ML/functional extras (75 total). Custom grammars can also be built via
/// `--repo`, `--rev`, and `--subdir`.
pub const GRAMMAR_CATALOG: &[GrammarSpec] = &[
    GrammarSpec {
        lang: "astro",
        repo_url: "https://github.com/virchau13/tree-sitter-astro",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "awk",
        repo_url: "https://github.com/Beaglefoot/tree-sitter-awk",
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
        lang: "bibtex",
        repo_url: "https://github.com/latex-lsp/tree-sitter-bibtex",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "blueprint",
        repo_url: "https://github.com/huanie/tree-sitter-blueprint",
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
        lang: "c-sharp",
        repo_url: "https://github.com/tree-sitter/tree-sitter-c-sharp",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "clojure",
        repo_url: "https://github.com/sogaiu/tree-sitter-clojure",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "cmake",
        repo_url: "https://github.com/uyha/tree-sitter-cmake",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "cobol",
        repo_url: "https://github.com/yutaro-sakamoto/tree-sitter-cobol",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "commonlisp",
        repo_url: "https://github.com/tree-sitter-grammars/tree-sitter-commonlisp",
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
        lang: "css",
        repo_url: "https://github.com/tree-sitter/tree-sitter-css",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "dart",
        repo_url: "https://github.com/UserNobody14/tree-sitter-dart",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "dockerfile",
        repo_url: "https://github.com/camdencheek/tree-sitter-dockerfile",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "elisp",
        repo_url: "https://github.com/Wilfred/tree-sitter-elisp",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "elixir",
        repo_url: "https://github.com/elixir-lang/tree-sitter-elixir",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "erlang",
        repo_url: "https://github.com/WhatsApp/tree-sitter-erlang",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "gitcommit",
        repo_url: "https://github.com/gbprod/tree-sitter-gitcommit",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "glsl",
        repo_url: "https://github.com/tree-sitter-grammars/tree-sitter-glsl",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "go",
        repo_url: "https://github.com/tree-sitter/tree-sitter-go",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "gomod",
        repo_url: "https://github.com/camdencheek/tree-sitter-go-mod",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "gowork",
        repo_url: "https://github.com/omertuc/tree-sitter-go-work",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "graphql",
        repo_url: "https://github.com/bkegley/tree-sitter-graphql",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "haskell",
        repo_url: "https://github.com/tree-sitter/tree-sitter-haskell",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "hcl",
        repo_url: "https://github.com/tree-sitter-grammars/tree-sitter-hcl",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "heex",
        repo_url: "https://github.com/phoenixframework/tree-sitter-heex",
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
        lang: "hyprlang",
        repo_url: "https://github.com/tree-sitter-grammars/tree-sitter-hyprlang",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "janet-simple",
        repo_url: "https://github.com/sogaiu/tree-sitter-janet-simple",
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
        lang: "javascript",
        repo_url: "https://github.com/tree-sitter/tree-sitter-javascript",
        revision: Some("master"),
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "json",
        repo_url: "https://github.com/tree-sitter/tree-sitter-json",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "julia",
        repo_url: "https://github.com/tree-sitter/tree-sitter-julia",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "kotlin",
        repo_url: "https://github.com/fwcd/tree-sitter-kotlin",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "latex",
        repo_url: "https://github.com/latex-lsp/tree-sitter-latex",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "lua",
        repo_url: "https://github.com/tree-sitter-grammars/tree-sitter-lua",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "magik",
        repo_url: "https://github.com/krn-robin/tree-sitter-magik",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "make",
        repo_url: "https://github.com/tree-sitter-grammars/tree-sitter-make",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "markdown",
        repo_url: "https://github.com/tree-sitter-grammars/tree-sitter-markdown",
        revision: None,
        src_subdir: "tree-sitter-markdown/src",
    },
    GrammarSpec {
        lang: "markdown-inline",
        repo_url: "https://github.com/tree-sitter-grammars/tree-sitter-markdown",
        revision: None,
        src_subdir: "tree-sitter-markdown-inline/src",
    },
    GrammarSpec {
        lang: "nix",
        repo_url: "https://github.com/nix-community/tree-sitter-nix",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "nu",
        repo_url: "https://github.com/nushell/tree-sitter-nu",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "ocaml",
        repo_url: "https://github.com/tree-sitter/tree-sitter-ocaml",
        revision: None,
        src_subdir: "grammars/ocaml/src",
    },
    GrammarSpec {
        lang: "ocaml-interface",
        repo_url: "https://github.com/tree-sitter/tree-sitter-ocaml",
        revision: None,
        src_subdir: "grammars/interface/src",
    },
    GrammarSpec {
        lang: "org",
        repo_url: "https://github.com/milisims/tree-sitter-org",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "perl",
        repo_url: "https://github.com/ganezdragon/tree-sitter-perl",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "php",
        repo_url: "https://github.com/tree-sitter/tree-sitter-php",
        revision: None,
        src_subdir: "php/src",
    },
    GrammarSpec {
        lang: "prisma",
        repo_url: "https://github.com/victorhqc/tree-sitter-prisma",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "proto",
        repo_url: "https://github.com/mitchellh/tree-sitter-proto",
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
        lang: "r",
        repo_url: "https://github.com/r-lib/tree-sitter-r",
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
        lang: "rust",
        repo_url: "https://github.com/tree-sitter/tree-sitter-rust",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "scala",
        repo_url: "https://github.com/tree-sitter/tree-sitter-scala",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "scheme",
        repo_url: "https://github.com/6cdh/tree-sitter-scheme",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "scss",
        repo_url: "https://github.com/serenadeai/tree-sitter-scss",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "solidity",
        repo_url: "https://github.com/JoranHonig/tree-sitter-solidity",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "sql",
        repo_url: "https://github.com/DerekStride/tree-sitter-sql",
        revision: Some("gh-pages"),
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "surface",
        repo_url: "https://github.com/connorlay/tree-sitter-surface",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "svelte",
        repo_url: "https://github.com/Himujjal/tree-sitter-svelte",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "swift",
        repo_url: "https://github.com/alex-pinkus/tree-sitter-swift",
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
        lang: "tsx",
        repo_url: "https://github.com/tree-sitter/tree-sitter-typescript",
        revision: Some("master"),
        src_subdir: "tsx/src",
    },
    GrammarSpec {
        lang: "typescript",
        repo_url: "https://github.com/tree-sitter/tree-sitter-typescript",
        revision: Some("master"),
        src_subdir: "typescript/src",
    },
    GrammarSpec {
        lang: "typespec",
        repo_url: "https://github.com/happenslol/tree-sitter-typespec",
        revision: Some("main"),
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "typst",
        repo_url: "https://github.com/uben0/tree-sitter-typst",
        revision: Some("master"),
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "verilog",
        repo_url: "https://github.com/gmlarumbe/tree-sitter-systemverilog",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "vhdl",
        repo_url: "https://github.com/alemuller/tree-sitter-vhdl",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "vue",
        repo_url: "https://github.com/tree-sitter-grammars/tree-sitter-vue",
        revision: None,
        src_subdir: "src",
    },
    GrammarSpec {
        lang: "wast",
        repo_url: "https://github.com/wasm-lsp/tree-sitter-wasm",
        revision: None,
        src_subdir: "wast/src",
    },
    GrammarSpec {
        lang: "wat",
        repo_url: "https://github.com/wasm-lsp/tree-sitter-wasm",
        revision: None,
        src_subdir: "wat/src",
    },
    GrammarSpec {
        lang: "wgsl",
        repo_url: "https://github.com/mehmetoguzderin/tree-sitter-wgsl",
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
        lang: "zig",
        repo_url: "https://github.com/maxxnino/tree-sitter-zig",
        revision: None,
        src_subdir: "src",
    },
];

pub fn default_treesit_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("SCHEHERAZADE_TREESIT_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty()
            && !trimmed.eq_ignore_ascii_case("none")
            && !trimmed.eq_ignore_ascii_case("off")
            && trimmed != "0"
            && let Some(first) = std::env::split_paths(trimmed).find(|p| !p.as_os_str().is_empty())
        {
            return first;
        }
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

fn validate_repo_url(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || !(trimmed.starts_with("https://")
            || trimmed.starts_with("http://")
            || trimmed.starts_with("ssh://")
            || trimmed.starts_with("git@")
            || trimmed.starts_with("file://"))
    {
        bail!(
            "invalid grammar repository URL '{url}': expected https://, http://, ssh://, git@, or file://"
        );
    }
    Ok(())
}

fn validate_revision(rev: &str) -> Result<()> {
    let trimmed = rev.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c == '\0')
    {
        bail!("invalid git revision '{rev}'");
    }
    Ok(())
}

fn validate_src_subdir(subdir: &str) -> Result<PathBuf> {
    use std::path::Component;
    let p = Path::new(subdir);
    if subdir.trim().is_empty() || p.is_absolute() {
        bail!("invalid grammar source subdir '{subdir}'");
    }
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("grammar source subdir must stay inside repo: '{subdir}'");
            }
        }
    }
    if clean.as_os_str().is_empty() {
        clean.push("src");
    }
    Ok(clean)
}

pub fn ensure_grammar_with_override(
    dir: &Path,
    lang: &str,
    force_rebuild: bool,
    repo_override: Option<&str>,
    rev_override: Option<&str>,
    subdir_override: Option<&str>,
) -> Result<GrammarStatus> {
    let fname = grammar_filename(lang)?;
    fs::create_dir_all(dir)?;
    let dest = dir.join(&fname);
    let has_override =
        repo_override.is_some() || rev_override.is_some() || subdir_override.is_some();
    if !force_rebuild && !has_override && dest.is_file() {
        let meta = fs::metadata(&dest)?;
        if meta.len() > 0 {
            return Ok(GrammarStatus {
                lang: lang.to_string(),
                path: dest.to_string_lossy().into_owned(),
                size_bytes: meta.len(),
            });
        }
    }

    let catalog_spec = lookup_grammar(lang);
    let repo_url: &str = match (repo_override, catalog_spec) {
        (Some(url), _) => url,
        (None, Some(spec)) => spec.repo_url,
        (None, None) => {
            bail!(
                "unsupported tree-sitter language '{lang}' (run `scheherazade treesit status` to see the {} built-in grammars, or pass `--repo <url>`)",
                GRAMMAR_CATALOG.len()
            );
        }
    };
    let revision: Option<&str> = rev_override.or_else(|| catalog_spec.and_then(|s| s.revision));
    let src_subdir_raw: &str = subdir_override
        .or_else(|| catalog_spec.map(|s| s.src_subdir))
        .unwrap_or("src");

    validate_repo_url(repo_url)?;
    if let Some(rev) = revision {
        validate_revision(rev)?;
    }
    let clean_subdir = validate_src_subdir(src_subdir_raw)?;

    // Clone and compile in an isolated temp directory WITHOUT holding any directory-wide lock
    // so concurrent grammar queries or removals of other languages are never blocked.
    let tmp_work = tempfile::tempdir_in(dir)
        .or_else(|_| tempfile::tempdir())
        .context("failed to create temp build directory for tree-sitter grammar")?;
    let repo_dir = tmp_work.path().join("repo");

    let mut clone = Command::new("git");
    clone.args(["clone", "--depth", "1"]);
    if let Some(rev) = revision {
        clone.args(["--branch", rev]);
    }
    clone.arg("--").arg(repo_url).arg(&repo_dir);
    let clone_out = clone
        .output()
        .context("failed to run `git clone` for tree-sitter grammar")?;
    if !clone_out.status.success() {
        if let Some(rev) = revision {
            // `--branch` only accepts branches/tags; fall back to shallow fetch for commit SHAs.
            let _ = fs::remove_dir_all(&repo_dir);
            let mut fallback = Command::new("git");
            fallback
                .args(["clone", "--depth", "1", "--"])
                .arg(repo_url)
                .arg(&repo_dir);
            let fb_out = fallback
                .output()
                .context("failed to run fallback `git clone` for tree-sitter grammar")?;
            if !fb_out.status.success() {
                bail!(
                    "git clone failed for '{lang}': {}",
                    String::from_utf8_lossy(&fb_out.stderr).trim()
                );
            }
            let fetch_out = Command::new("git")
                .args(["-C"])
                .arg(&repo_dir)
                .args(["fetch", "--depth", "1", "origin", rev])
                .output()
                .context("failed to fetch pinned revision for tree-sitter grammar")?;
            if !fetch_out.status.success() {
                bail!(
                    "git fetch failed for '{lang}' revision '{rev}': {}",
                    String::from_utf8_lossy(&fetch_out.stderr).trim()
                );
            }
            let co_out = Command::new("git")
                .args(["-C"])
                .arg(&repo_dir)
                .args(["checkout", "FETCH_HEAD"])
                .output()
                .context("failed to checkout pinned revision for tree-sitter grammar")?;
            if !co_out.status.success() {
                bail!(
                    "git checkout failed for '{lang}' revision '{rev}': {}",
                    String::from_utf8_lossy(&co_out.stderr).trim()
                );
            }
        } else {
            bail!(
                "git clone failed for '{lang}': {}",
                String::from_utf8_lossy(&clone_out.stderr).trim()
            );
        }
    }

    let src_dir = repo_dir.join(&clean_subdir);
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

        // ensure_grammar_with_override returns immediately when non-empty library already exists
        let ensured =
            ensure_grammar_with_override(dir.path(), "rust", false, None, None, None).unwrap();
        assert_eq!(ensured.lang, "rust");
        assert_eq!(ensured.size_bytes, 15);

        assert!(remove_grammar(dir.path(), "rust").unwrap());
        assert!(!remove_grammar(dir.path(), "rust").unwrap());
        assert!(list_installed_grammars(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn catalog_has_75_plus_unique_valid_grammars_and_blocks_unsafe_overrides() {
        assert!(GRAMMAR_CATALOG.len() >= 75);
        let mut seen = std::collections::HashSet::new();
        for spec in GRAMMAR_CATALOG {
            assert!(
                validate_lang_name(spec.lang).is_ok(),
                "invalid catalog lang: {}",
                spec.lang
            );
            assert!(
                seen.insert(spec.lang),
                "duplicate catalog lang: {}",
                spec.lang
            );
            assert!(
                validate_repo_url(spec.repo_url).is_ok(),
                "invalid catalog repo URL for {}: {}",
                spec.lang,
                spec.repo_url
            );
            if let Some(rev) = spec.revision {
                assert!(validate_revision(rev).is_ok());
            }
            assert!(validate_src_subdir(spec.src_subdir).is_ok());
        }

        // Security checks for custom overrides
        assert!(validate_repo_url("--upload-pack=evil").is_err());
        assert!(validate_repo_url("ftp://example.com/repo").is_err());
        assert!(validate_repo_url("https://github.com/example/tree-sitter-foo").is_ok());
        assert!(validate_revision("--evil").is_err());
        assert!(validate_revision("v0.23.0").is_ok());
        assert!(validate_src_subdir("../escape").is_err());
        assert!(validate_src_subdir("/etc/passwd").is_err());
        assert!(validate_src_subdir("grammars/ocaml/src").is_ok());
    }
}
