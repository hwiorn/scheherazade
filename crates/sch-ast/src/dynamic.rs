use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use libloading::Library;
use tree_sitter::{Language, Parser};

type TsLanguageFn = unsafe extern "C" fn() -> *const tree_sitter::ffi::TSLanguage;
type DynamicLangMap = HashMap<(String, String), Language>;

static DYNAMIC_CACHE: OnceLock<RwLock<DynamicLangMap>> = OnceLock::new();

fn cache() -> &'static RwLock<DynamicLangMap> {
    DYNAMIC_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn shared_lib_ext() -> &'static str {
    if cfg!(target_os = "macos") {
        "dylib"
    } else if cfg!(target_os = "windows") {
        "dll"
    } else {
        "so"
    }
}

pub(crate) fn canonical_grammar_name(lang: &str) -> &str {
    match lang {
        "shell" | "sh" | "zsh" => "bash",
        "csharp" | "cs" => "c-sharp",
        "yml" => "yaml",
        "js" | "jsx" => "javascript",
        "ts" => "typescript",
        other => other,
    }
}

fn is_valid_lang_name(lang: &str) -> bool {
    !lang.is_empty()
        && !lang.starts_with('-')
        && lang
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn env_scope_and_dirs() -> (String, Vec<PathBuf>) {
    if let Ok(raw) = std::env::var("SCHEHERAZADE_TREESIT_DIR") {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("none")
            || trimmed.eq_ignore_ascii_case("off")
            || trimmed == "0"
        {
            return (trimmed.to_string(), Vec::new());
        }
        if !trimmed.is_empty() {
            let dirs = std::env::split_paths(trimmed)
                .filter(|p| !p.as_os_str().is_empty())
                .collect();
            return (trimmed.to_string(), dirs);
        }
    }

    let mut dirs = Vec::new();
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".emacs.d").join("tree-sitter"));
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.trim().is_empty()
        {
            dirs.push(PathBuf::from(xdg).join("emacs").join("tree-sitter"));
        }
        dirs.push(home.join(".config").join("emacs").join("tree-sitter"));
    }
    (String::new(), dirs)
}

/// Attempt to load `libtree-sitter-<lang>.{dylib,so,dll}` from a specific directory.
/// Validates the exported `tree_sitter_<ident>` symbol and Tree-sitter ABI compatibility
/// before keeping the shared library resident for the process lifetime.
pub fn load_dynamic_language_from_dir(dir: &Path, lang: &str) -> Option<Language> {
    let canonical = canonical_grammar_name(lang);
    if !is_valid_lang_name(canonical) {
        return None;
    }

    let lib_path = dir.join(format!("libtree-sitter-{canonical}.{}", shared_lib_ext()));
    if !lib_path.is_file() {
        return None;
    }

    let sym_ident = canonical.replace('-', "_");
    let sym_name = format!("tree_sitter_{sym_ident}\0");

    // SAFETY: We only load a regular shared library file matching `libtree-sitter-<lang>`,
    // resolve the standard `tree_sitter_<ident>` C ABI symbol, validate non-null + ABI
    // compatibility via `Parser::set_language`, and only then `mem::forget` the `Library`
    // handle so the static `TSLanguage` tables remain valid for the process lifetime.
    unsafe {
        let lib = Library::new(&lib_path).ok()?;
        let func: libloading::Symbol<'_, TsLanguageFn> = lib.get(sym_name.as_bytes()).ok()?;
        let raw_ptr = func();
        if raw_ptr.is_null() {
            return None;
        }
        let language = Language::from_raw(raw_ptr);
        let mut parser = Parser::new();
        if parser.set_language(&language).is_err() {
            return None;
        }
        std::mem::forget(lib);
        Some(language)
    }
}

/// Load and cache a dynamically installed Tree-sitter grammar for `lang` from
/// `SCHEHERAZADE_TREESIT_DIR` or default Emacs `tree-sitter/` directories.
pub fn load_dynamic_language(lang: &str) -> Option<Language> {
    let canonical = canonical_grammar_name(lang);
    if !is_valid_lang_name(canonical) {
        return None;
    }

    let (scope, dirs) = env_scope_and_dirs();
    let cache_key = (scope, canonical.to_string());

    if let Ok(guard) = cache().read()
        && let Some(cached) = guard.get(&cache_key)
    {
        return Some(cached.clone());
    }

    let loaded = dirs
        .iter()
        .find_map(|dir| load_dynamic_language_from_dir(dir, canonical));

    // Only cache positive loads so grammars installed later in a long-running
    // MCP/LSP-gateway process are discovered immediately without restarting.
    if let Some(ref lang) = loaded
        && let Ok(mut guard) = cache().write()
    {
        guard.insert(cache_key, lang.clone());
    }
    loaded
}
