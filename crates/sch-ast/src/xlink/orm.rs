//! ORM model classes: the table each one names.
//!
//! Port of Auryn's ORM seam (MIT) `packages/orm/src/auryn/ingestors/orm/stitch.py`
//! `_parse_model` L172-206: a class is a model exactly when its body assigns
//! `__tablename__ = "<string literal>"` (L197); a computed or concatenated name is not read.
//! Auryn covers SQLAlchemy only, so Rails, Diesel and sqlx models have no reference here and
//! produce no facts.

use super::{fact, unique_name};
use crate::ExtractedEdgeHint;
use sch_core::SymbolRecord;
use sch_core::xlink::FAMILY_ORM_MODEL;
use tree_sitter::Node;

pub(super) fn sqlalchemy_facts(
    root: Node<'_>,
    source: &str,
    symbols: &[SymbolRecord],
) -> Vec<ExtractedEdgeHint> {
    let src = source.as_bytes();
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
        if node.kind() != "class_definition" {
            continue;
        }
        let (Some(name), Some(body)) = (
            node.child_by_field_name("name")
                .and_then(|n| n.utf8_text(src).ok()),
            node.child_by_field_name("body"),
        ) else {
            continue;
        };
        let Some(table) = tablename(body, src) else {
            continue;
        };
        if let Some(owner) = unique_name(symbols, name) {
            out.push(fact(&owner.name, FAMILY_ORM_MODEL, &[&table]));
        }
    }
    out
}

/// The literal of a `__tablename__ = "..."` statement directly in a class body.
fn tablename(body: Node<'_>, src: &[u8]) -> Option<String> {
    let mut cursor = body.walk();
    for stmt in body.named_children(&mut cursor) {
        if stmt.kind() != "expression_statement" {
            continue;
        }
        let Some(assign) = stmt.named_child(0).filter(|n| n.kind() == "assignment") else {
            continue;
        };
        let left = assign.child_by_field_name("left")?;
        if left.utf8_text(src).ok() != Some("__tablename__") {
            continue;
        }
        return assign
            .child_by_field_name("right")
            .and_then(|r| plain_string(r, src));
    }
    None
}

/// The text of a string literal with no interpolation and no prefix other than `r`/`u`.
fn plain_string(node: Node<'_>, src: &[u8]) -> Option<String> {
    if node.kind() != "string" {
        return None;
    }
    let mut cursor = node.walk();
    let mut text = String::new();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "string_start" => {
                let prefix = child.utf8_text(src).ok()?;
                if prefix.chars().any(|c| matches!(c, 'f' | 'F' | 'b' | 'B')) {
                    return None;
                }
            }
            "string_content" => text.push_str(child.utf8_text(src).ok()?),
            "string_end" => {}
            _ => return None,
        }
    }
    (!text.is_empty()).then_some(text)
}
