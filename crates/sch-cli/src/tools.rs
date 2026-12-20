//! The MCP tool catalog: names, terse descriptions, argument schemas and the profile each tool
//! belongs to. Usage guidance lives in `SERVER_INSTRUCTIONS`, not in per-tool descriptions, so
//! `tools/list` stays small.

use sch_core::ToolProfile;
use serde_json::{Value, json};

/// Sent once in the `initialize` result instead of being repeated in every tool description.
pub const SERVER_INSTRUCTIONS: &str = "Code and docs navigation over a symbol index. \
Prefer these tools over Grep/Read for definitions, callers, impact and repository docs; \
use Grep only when they find nothing. \
Start with explore: \
one call returns matching symbols' source, callers, callees and blast radius. \
find_symbol lists ids/locations, get_symbols_overview one file, find_referencing_symbols LSP references, search_documents docs (section= reads one, expand=N adds linked), find_code AST patterns, read_ranges exact lines. \
explore options: \
terse, to=<symbol>, fields over #ids, direction/edge_types/depth. \
~ inferred, ? ambiguous, unlinked = textual callers the graph lacks. \
line is 1-based, character 0-based. \
Wrong arguments fail and list the expected ones. \
SCHEHERAZADE_TOOL_PROFILE=core|edit|full gates tools.";

/// A tool, the smallest profile that exposes it, and the `op` values it accepts (empty when the
/// tool has no `op` argument). Each op lists its own required arguments.
pub struct ToolSpec {
    pub name: &'static str,
    pub tier: ToolProfile,
    pub description: &'static str,
    pub properties: Value,
    pub required: &'static [&'static str],
    pub ops: &'static [(&'static str, &'static [&'static str])],
    pub always_load: bool,
    /// The op used when the caller omits `op`; `None` makes `op` mandatory for tools that have ops.
    pub default_op: Option<&'static str>,
}

impl ToolSpec {
    /// The `tools/list` entry for this tool.
    pub fn to_json(&self) -> Value {
        let mut properties = self.properties.clone();
        if !self.ops.is_empty() {
            let ops: Vec<&str> = self.ops.iter().map(|(op, _)| *op).collect();
            properties["op"] = json!({ "type": "string", "enum": ops });
        }
        let mut schema = json!({ "type": "object", "properties": properties });
        if !self.required.is_empty() {
            schema["required"] = json!(self.required);
        }
        let mut def = json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": schema,
        });
        if self.always_load {
            def["_meta"] = json!({ "anthropic/alwaysLoad": true });
        }
        def
    }

    pub fn property_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .properties
            .as_object()
            .map(|p| p.keys().cloned().collect())
            .unwrap_or_default();
        if !self.ops.is_empty() {
            names.insert(0, "op".to_string());
        }
        names
    }

    /// Check the arguments against the schema; every failure names the expected arguments.
    pub fn validate(&self, args: &Value) -> anyhow::Result<()> {
        let name = self.name;
        let known = self.property_names();
        let expected = known.join(", ");
        if let Some(given) = args.as_object()
            && let Some(unknown) = given.keys().find(|k| !known.contains(k))
        {
            anyhow::bail!("{name}: unknown argument '{unknown}'; expected: {expected}");
        }
        let missing = |key: &str| args.get(key).is_none_or(Value::is_null);
        for key in self.required {
            if missing(key) {
                anyhow::bail!("{name}: missing required argument '{key}'; expected: {expected}");
            }
        }
        if self.ops.is_empty() {
            return Ok(());
        }
        let op = args
            .get("op")
            .and_then(Value::as_str)
            .or(self.default_op)
            .unwrap_or("");
        let Some((_, op_required)) = self.ops.iter().find(|(candidate, _)| *candidate == op) else {
            let choices: Vec<&str> = self.ops.iter().map(|(o, _)| *o).collect();
            anyhow::bail!(
                "{name}: unknown op '{op}'; expected one of: {}",
                choices.join(", ")
            );
        };
        for key in *op_required {
            if missing(key) {
                let wanted = std::iter::once("op")
                    .chain(op_required.iter().copied())
                    .collect::<Vec<_>>()
                    .join(", ");
                anyhow::bail!("{name}: op '{op}' needs argument '{key}'; expected: {wanted}");
            }
        }
        Ok(())
    }
}

/// Every tool the server can run. `read_file` exists only when basic tools are enabled.
pub fn catalog(enable_basic_tools: bool) -> Vec<ToolSpec> {
    let mut tools = vec![
        ToolSpec {
            name: "explore",
            tier: ToolProfile::Core,
            description: "Symbols by name, path or phrase: source, callers, tests, impact.",
            properties: json!({
                "query": { "type": "string" },
                "max_symbols": { "type": "integer" },
                "budget_chars": { "type": "integer" },
                "terse": {},
                "direction": {},
                "edge_types": {},
                "depth": {},
                "to": {},
                "fields": {}
            }),
            required: &["query"],
            ops: &[],
            always_load: true,
            default_op: None,
        },
        ToolSpec {
            name: "find_symbol",
            tier: ToolProfile::Core,
            description: "Find symbols by name substring; optionally with bodies.",
            properties: json!({
                "query": { "type": "string" },
                "include_body": { "type": "boolean" },
                "max_results": { "type": "integer" }
            }),
            required: &["query"],
            ops: &[],
            always_load: true,
            default_op: None,
        },
        ToolSpec {
            name: "find_referencing_symbols",
            tier: ToolProfile::Core,
            description: "LSP references of the symbol at file_path:line:character.",
            properties: json!({
                "file_path": { "type": "string" },
                "line": { "type": "integer" },
                "character": { "type": "integer" },
                "max_results": { "type": "integer" }
            }),
            required: &["file_path", "line", "character"],
            ops: &[],
            always_load: true,
            default_op: None,
        },
        ToolSpec {
            name: "get_symbols_overview",
            tier: ToolProfile::Core,
            description: "Symbols of one file: #id kind name lines, plus file rev.",
            properties: json!({ "file_path": { "type": "string" } }),
            required: &["file_path"],
            ops: &[],
            always_load: false,
            default_op: None,
        },
        ToolSpec {
            name: "analyze_impact",
            tier: ToolProfile::Core,
            description: "Blast radius and cycles of a symbol_id from find_symbol.",
            properties: json!({
                "symbol_id": { "type": "integer" },
                "depth": {},
                "direction": {},
                "edge_types": {}
            }),
            required: &["symbol_id"],
            ops: &[],
            always_load: false,
            default_op: None,
        },
        ToolSpec {
            name: "search_documents",
            tier: ToolProfile::Core,
            description: "Search docs; section= reads a section.",
            properties: json!({
                "query": { "type": "string" },
                "max_results": { "type": "integer" },
                "expand": { "type": "integer" },
                "section": { "type": "string" },
                "max_chars": { "type": "integer" }
            }),
            required: &[],
            ops: &[],
            always_load: false,
            default_op: None,
        },
        ToolSpec {
            name: "read_ranges",
            tier: ToolProfile::Core,
            description: "Read up to 20 [start,end] line ranges of a file.",
            properties: json!({
                "file_path": { "type": "string" },
                "ranges": { "type": "array", "items": { "type": "array", "items": { "type": "integer" } } }
            }),
            required: &["file_path", "ranges"],
            ops: &[],
            always_load: false,
            default_op: None,
        },
        ToolSpec {
            name: "find_code",
            tier: ToolProfile::Core,
            description: "ast-grep structural search; op dump|test.",
            properties: json!({
                "pattern": { "type": "string", "description": "Fn signature alone = function_signature_item; add body or {context, selector}." },
                "rule": { "type": "string" },
                "language": { "type": "string" },
                "path": { "type": "string" },
                "max_results": { "type": "integer" },
                "context": { "type": "integer" },
                "code": { "type": "string" },
                "format": { "type": "string" }
            }),
            required: &[],
            ops: &[
                ("search", &["language"]),
                ("dump", &["language", "code"]),
                ("test", &["language", "code", "rule"]),
            ],
            always_load: false,
            default_op: Some("search"),
        },
        ToolSpec {
            name: "edit_symbol",
            tier: ToolProfile::Edit,
            description: "Rev-locked, syntax-checked symbol edit.",
            properties: json!({
                "symbol_id": { "type": "integer" },
                "rev": { "type": "string" },
                "text": { "type": "string" },
                "allow_empty": { "type": "boolean" },
                "file_path": { "type": "string" },
                "line": { "type": "integer" },
                "character": { "type": "integer" },
                "new_name": { "type": "string" }
            }),
            required: &["op"],
            ops: &[
                ("replace", &["symbol_id", "rev", "text"]),
                ("insert_before", &["symbol_id", "rev", "text"]),
                ("insert_after", &["symbol_id", "rev", "text"]),
                ("rename", &["file_path", "line", "character", "new_name"]),
            ],
            always_load: false,
            default_op: None,
        },
        ToolSpec {
            name: "query_graph",
            tier: ToolProfile::Full,
            description: "Graph query: callers, callees, shortest_path, subgraph, god_nodes.",
            properties: json!({
                "mode": { "type": "string" },
                "symbol_id": { "type": "integer" },
                "target_id": { "type": "integer" },
                "depth": { "type": "integer" },
                "max_results": { "type": "integer" }
            }),
            required: &["mode"],
            ops: &[],
            always_load: false,
            default_op: None,
        },
        ToolSpec {
            name: "locate_and_expand",
            tier: ToolProfile::Full,
            description: "Two-phase search: locate returns ids, expand shows context.",
            properties: json!({
                "action": { "type": "string" },
                "query": { "type": "string" },
                "id": { "type": "string" },
                "context_lines": { "type": "integer" }
            }),
            required: &["action"],
            ops: &[],
            always_load: false,
            default_op: None,
        },
        ToolSpec {
            name: "slim_log",
            tier: ToolProfile::Full,
            description: "Fold repetitive log lines and pin the first fault.",
            properties: json!({
                "raw_log": { "type": "string" },
                "max_lines": { "type": "integer" }
            }),
            required: &["raw_log"],
            ops: &[],
            always_load: false,
            default_op: None,
        },
        ToolSpec {
            name: "index_status",
            tier: ToolProfile::Full,
            description: "Index stats, token savings and skipped oversize files.",
            properties: json!({}),
            required: &[],
            ops: &[],
            always_load: false,
            default_op: None,
        },
        ToolSpec {
            name: "mason",
            tier: ToolProfile::Full,
            description: "Mason LSP packages.",
            properties: json!({ "package": { "type": "string" } }),
            required: &["op"],
            ops: &[("status", &[]), ("ensure", &["package"])],
            always_load: false,
            default_op: None,
        },
        ToolSpec {
            name: "emacs",
            tier: ToolProfile::Full,
            description: "Emacs bridge; op selects the action.",
            properties: json!({
                "file_path": { "type": "string" },
                "line": { "type": "integer" },
                "proposed_content": { "type": "string" },
                "wait_secs": { "type": "integer" }
            }),
            required: &["op"],
            ops: &[
                ("open", &["file_path"]),
                ("magit_status", &[]),
                ("get_context", &[]),
                ("ediff_review", &["file_path", "proposed_content"]),
            ],
            always_load: false,
            default_op: None,
        },
        ToolSpec {
            name: "render_view",
            tier: ToolProfile::Full,
            description: "Render the code graph as svg, org or html.",
            properties: json!({
                "format": { "type": "string" },
                "title": { "type": "string" },
                "open_in_emacs": { "type": "boolean" }
            }),
            required: &["format"],
            ops: &[],
            always_load: false,
            default_op: None,
        },
    ];
    if enable_basic_tools {
        tools.push(ToolSpec {
            name: "read_file",
            tier: ToolProfile::Core,
            description: "Read a whole file.",
            properties: json!({ "file_path": { "type": "string" } }),
            required: &["file_path"],
            ops: &[],
            always_load: false,
            default_op: None,
        });
    }
    tools
}
