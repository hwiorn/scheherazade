use std::error::Error;

/// Every failure `find_code`, `dump_syntax_tree` and `test_rule` can report.
/// Messages carry the underlying parser/rule diagnostic so a caller can show
/// them to a model verbatim.
#[derive(Debug, thiserror::Error)]
pub enum StructuralError {
    #[error("unsupported language `{language}` (supported: {supported})")]
    UnsupportedLanguage { language: String, supported: String },
    #[error("invalid pattern: {message}")]
    InvalidPattern { message: String },
    #[error("invalid rule: {message}")]
    InvalidRule { message: String },
    #[error("path `{path}` escapes the project root")]
    PathEscape { path: String },
    #[error("path `{path}` does not exist")]
    PathNotFound { path: String },
    #[error("invalid request: {message}")]
    InvalidRequest { message: String },
    #[error("io error on `{path}`: {message}")]
    Io { path: String, message: String },
    #[error("internal error: {message}")]
    Internal { message: String },
}

/// Flatten an error and its `source()` chain into one `a: b: c` line.
pub(crate) fn error_chain(err: &(dyn Error + 'static)) -> String {
    let mut out = err.to_string();
    let mut cur = err.source();
    while let Some(next) = cur {
        let text = next.to_string();
        if !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        cur = next.source();
    }
    out
}
