//! `find_code`: ast-grep style structural search through `sch-structural`. `op` selects
//! `search` (default; ast-grep `find_code` / `find_code_by_rule`, ast-grep-mcp main.py), `dump`
//! (`dump_syntax_tree`, main.py:106) or `test` (`test_match_code_rule`, main.py:129), so the
//! authoring helpers add no tools to the list.

use super::McpServer;
use anyhow::{Context, Result, bail};
use sch_structural::{DumpFormat, FindCodeRequest, Query};
use serde_json::Value;

fn text_arg<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => bail!("find_code: '{key}' must be a string"),
    }
}

fn count_arg(args: &Value, key: &str) -> Result<Option<usize>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(|n| Some(n as usize))
            .with_context(|| format!("find_code: '{key}' must be a non-negative integer")),
    }
}

impl McpServer {
    pub(super) async fn find_code(&self, args: &Value) -> Result<Value> {
        let language = text_arg(args, "language")?.unwrap_or_default().to_string();
        match args["op"].as_str().unwrap_or("search") {
            "dump" => {
                let format = match text_arg(args, "format")? {
                    None => DumpFormat::default(),
                    Some(name) => DumpFormat::parse(name).with_context(|| {
                        format!("find_code: format '{name}' is not one of cst, ast, pattern")
                    })?,
                };
                let code = text_arg(args, "code")?.unwrap_or_default().to_string();
                let out = tokio::task::spawn_blocking(move || {
                    sch_structural::dump_syntax_tree(&language, &code, format)
                })
                .await??;
                Ok(Value::String(out))
            }
            "test" => {
                let code = text_arg(args, "code")?.unwrap_or_default().to_string();
                let rule = text_arg(args, "rule")?.unwrap_or_default().to_string();
                let out = tokio::task::spawn_blocking(move || {
                    sch_structural::test_rule(&language, &code, &rule)
                })
                .await??;
                Ok(Value::String(out.text))
            }
            _ => {
                let query = match (text_arg(args, "pattern")?, text_arg(args, "rule")?) {
                    (Some(_), Some(_)) => bail!("find_code: give either pattern or rule, not both"),
                    (Some(p), None) => Query::Pattern(p.to_string()),
                    (None, Some(r)) => Query::Rule(r.to_string()),
                    (None, None) => bail!("find_code: search needs a pattern or a rule"),
                };
                let mut req = FindCodeRequest::new(query, language);
                req.path = text_arg(args, "path")?.map(str::to_string);
                if let Some(n) = count_arg(args, "max_results")? {
                    req.max_results = n.max(1);
                }
                if let Some(n) = count_arg(args, "context")? {
                    req.context = n;
                }
                let root = self.config.project_root.clone();
                let result =
                    tokio::task::spawn_blocking(move || sch_structural::find_code(&root, &req))
                        .await??;
                Ok(Value::String(result.text))
            }
        }
    }
}
