use std::borrow::Cow;
use std::iter::repeat_n;
use std::path::Path;

use ast_grep_core::Language;
use ast_grep_core::language::TSLanguage;

use crate::error::StructuralError;

/// Languages whose grammars `sch-ast` already links, so `find_code` adds no
/// grammar crates to the binary. Expando characters follow `ast-grep-language`
/// 0.36.3: languages that reject `$` in identifiers parse patterns with `µ`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchLang {
    Rust,
    Python,
    TypeScript,
    Tsx,
    JavaScript,
    Go,
    Ruby,
}

const SUPPORTED: &str = "rust, python, typescript, tsx, javascript, go, ruby";

impl SchLang {
    pub fn parse(name: &str) -> Result<Self, StructuralError> {
        match name.trim().to_ascii_lowercase().as_str() {
            "rust" | "rs" => Ok(Self::Rust),
            "python" | "py" => Ok(Self::Python),
            "typescript" | "ts" => Ok(Self::TypeScript),
            "tsx" => Ok(Self::Tsx),
            "javascript" | "js" | "jsx" => Ok(Self::JavaScript),
            "go" | "golang" => Ok(Self::Go),
            "ruby" | "rb" => Ok(Self::Ruby),
            _ => Err(StructuralError::UnsupportedLanguage {
                language: name.to_string(),
                supported: SUPPORTED.to_string(),
            }),
        }
    }

    /// Map the language name produced by `sch_core::detect_language`.
    pub fn from_detected(name: &str) -> Option<Self> {
        match name {
            "rust" => Some(Self::Rust),
            "python" => Some(Self::Python),
            "typescript" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "javascript" | "jsx" => Some(Self::JavaScript),
            "go" => Some(Self::Go),
            "ruby" => Some(Self::Ruby),
            _ => None,
        }
    }

    pub fn of_path(path: &Path) -> Option<Self> {
        let (_, name) = sch_core::detect_language(path);
        Self::from_detected(&name)
    }

    fn needs_expando(self) -> bool {
        matches!(self, Self::Rust | Self::Python | Self::Go | Self::Ruby)
    }
}

impl Language for SchLang {
    fn from_path<P: AsRef<Path>>(path: P) -> Option<Self> {
        Self::of_path(path.as_ref())
    }

    fn get_ts_language(&self) -> TSLanguage {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Self::Go => tree_sitter_go::LANGUAGE.into(),
            Self::Ruby => tree_sitter_ruby::LANGUAGE.into(),
        }
    }

    fn expando_char(&self) -> char {
        if self.needs_expando() { 'µ' } else { '$' }
    }

    fn pre_process_pattern<'q>(&self, query: &'q str) -> Cow<'q, str> {
        if !self.needs_expando() {
            return Cow::Borrowed(query);
        }
        Cow::Owned(replace_sigils(self.expando_char(), query))
    }
}

/// Replace `$` runs that start a metavariable (`$A`, `$$A`, `$$$A`, `$$$`)
/// with the expando character; other `$` stay untouched.
fn replace_sigils(expando: char, query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    let mut dollars = 0usize;
    for c in query.chars() {
        if c == '$' {
            dollars += 1;
            continue;
        }
        let is_meta = matches!(c, 'A'..='Z' | '_') || dollars == 3;
        out.extend(repeat_n(if is_meta { expando } else { '$' }, dollars));
        dollars = 0;
        out.push(c);
    }
    out.extend(repeat_n(if dollars == 3 { expando } else { '$' }, dollars));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_aliases_case_insensitively() {
        assert_eq!(SchLang::parse(" RS ").unwrap(), SchLang::Rust);
        assert_eq!(SchLang::parse("golang").unwrap(), SchLang::Go);
        assert_eq!(SchLang::parse("jsx").unwrap(), SchLang::JavaScript);
        assert!(SchLang::parse("cobol").is_err());
    }

    #[test]
    fn detected_names_map_to_languages() {
        assert_eq!(SchLang::from_detected("jsx"), Some(SchLang::JavaScript));
        assert_eq!(SchLang::from_detected("elisp"), None);
        assert_eq!(SchLang::of_path(Path::new("a/b.tsx")), Some(SchLang::Tsx));
    }

    #[test]
    fn sigils_become_expando_only_for_metavariables() {
        assert_eq!(
            replace_sigils('µ', "f($A, $$$B, $_C, $$$)"),
            "f(µA, µµµB, µ_C, µµµ)"
        );
        assert_eq!(replace_sigils('µ', "cost: $5 and $x"), "cost: $5 and $x");
        assert_eq!(replace_sigils('µ', "$$$"), "µµµ");
    }

    #[test]
    fn dollar_languages_keep_the_pattern_untouched() {
        let q = "console.log($$$A)";
        assert!(matches!(
            SchLang::TypeScript.pre_process_pattern(q),
            Cow::Borrowed(_)
        ));
        assert_eq!(SchLang::Rust.expando_char(), 'µ');
        assert_eq!(SchLang::Tsx.expando_char(), '$');
    }
}
