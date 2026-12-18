//! Heading-level sections of an extracted document: the unit of ranked search and of the
//! doc-to-code graph. Markdown and Org split at headings (outside code blocks); other formats
//! split where the page/sheet/section label changes.

use crate::markdown_scan::{LineKind, classify_markdown};
use crate::mentions::{
    LinkTarget, Mention, classify_span, markdown_code_spans, markdown_links, markdown_ref_defs,
    org_code_spans, org_links,
};
use sch_core::DocLine;
use std::collections::HashSet;

/// Upper bound on the characters of one section kept for search and `get_section`.
pub const MAX_SECTION_CHARS: usize = 200_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocSection {
    pub ordinal: usize,
    /// Ordinal of the enclosing heading section (the `contains` parent); `None` = the file itself.
    pub parent: Option<usize>,
    /// 0 = text before the first heading (or a non-heading section), 1.. = heading depth.
    pub level: u8,
    pub title: String,
    pub heading_path: String,
    pub line_start: u32,
    /// Last line of the section's own text (up to the next heading of any level).
    pub line_end: u32,
    /// Last line of the section and all its subsections.
    pub subtree_end: u32,
    pub text: String,
    /// The section's lines carry consecutive line numbers, so text line `i` is file line `line_start + i`.
    pub contiguous: bool,
    pub mentions: Vec<Mention>,
    pub links: Vec<LinkTarget>,
}

/// Mention identity within one section: cited path, symbol chain, call parentheses.
type MentionKey = (Option<String>, Vec<String>, bool);

struct Builder {
    sections: Vec<DocSection>,
    seen_mentions: Vec<HashSet<MentionKey>>,
}

impl Builder {
    fn open(
        &mut self,
        parent: Option<usize>,
        level: u8,
        title: String,
        path: String,
        line: u32,
    ) -> usize {
        let ordinal = self.sections.len();
        self.sections.push(DocSection {
            ordinal,
            parent,
            level,
            title,
            heading_path: path,
            line_start: line,
            line_end: line,
            subtree_end: line,
            text: String::new(),
            contiguous: true,
            mentions: Vec::new(),
            links: Vec::new(),
        });
        self.seen_mentions.push(HashSet::new());
        ordinal
    }

    fn push_line(&mut self, ordinal: usize, line_no: u32, text: &str) {
        let s = &mut self.sections[ordinal];
        if !s.text.is_empty() && line_no != s.line_end + 1 {
            s.contiguous = false;
        }
        s.line_end = line_no;
        if s.text.len() < MAX_SECTION_CHARS {
            if !s.text.is_empty() {
                s.text.push('\n');
            }
            s.text.push_str(text);
            if s.text.len() > MAX_SECTION_CHARS {
                let mut cut = MAX_SECTION_CHARS;
                while !s.text.is_char_boundary(cut) {
                    cut -= 1;
                }
                s.text.truncate(cut);
            }
        }
    }

    fn add_mention(&mut self, ordinal: usize, mention: Mention) {
        if self.seen_mentions[ordinal].insert((
            mention.path.clone(),
            mention.names.clone(),
            mention.call,
        )) {
            self.sections[ordinal].mentions.push(mention);
        }
    }

    fn add_links(&mut self, ordinal: usize, links: Vec<LinkTarget>) {
        let s = &mut self.sections[ordinal];
        for l in links {
            if !s.links.iter().any(|x| x.target == l.target) {
                s.links.push(l);
            }
        }
    }

    fn finish(mut self) -> Vec<DocSection> {
        for i in 0..self.sections.len() {
            let end = self.sections[i].line_end;
            let mut cur = Some(i);
            while let Some(c) = cur {
                if self.sections[c].subtree_end < end {
                    self.sections[c].subtree_end = end;
                }
                cur = self.sections[c].parent;
            }
        }
        let keep =
            |s: &DocSection| s.level > 0 || !s.text.trim().is_empty() || !s.heading_path.is_empty();
        let mut remap = vec![None; self.sections.len()];
        let mut next = 0;
        for (i, s) in self.sections.iter().enumerate() {
            if keep(s) {
                remap[i] = Some(next);
                next += 1;
            }
        }
        let mut kept: Vec<DocSection> = self.sections.into_iter().filter(|s| keep(s)).collect();
        for s in &mut kept {
            s.ordinal = remap[s.ordinal].unwrap_or(0);
            s.parent = s.parent.and_then(|p| remap[p]);
        }
        kept
    }
}

/// Split extracted document lines into sections. `lines` come from `extract_document`.
pub fn build_sections(lines: &[DocLine]) -> Vec<DocSection> {
    match lines.first().map(|l| l.page_or_sheet.as_str()) {
        None => Vec::new(),
        Some("markdown") => heading_sections(lines, false),
        Some("org") => heading_sections(lines, true),
        Some(_) => flat_sections(lines),
    }
}

fn org_kinds(lines: &[&str]) -> Vec<LineKind> {
    let mut in_block = false;
    lines
        .iter()
        .map(|l| {
            let t = l.trim_start().to_ascii_lowercase();
            if in_block {
                if t.starts_with("#+end_") {
                    in_block = false;
                    return LineKind::Fence;
                }
                return LineKind::Code;
            }
            if t.starts_with("#+begin_") {
                in_block = true;
                return LineKind::Fence;
            }
            let stars = l.chars().take_while(|&c| c == '*').count();
            if stars > 0 && l[stars..].starts_with(' ') && !l[stars..].trim().is_empty() {
                return LineKind::Heading {
                    level: stars,
                    title: l[stars..].trim().to_string(),
                };
            }
            LineKind::Body
        })
        .collect()
}

fn heading_sections(lines: &[DocLine], org: bool) -> Vec<DocSection> {
    let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    let kinds = if org {
        org_kinds(&texts)
    } else {
        classify_markdown(&texts)
    };
    let defs = if org {
        Default::default()
    } else {
        markdown_ref_defs(&texts)
    };
    let sep = if org { " / " } else { " > " };
    let mut b = Builder {
        sections: Vec::new(),
        seen_mentions: Vec::new(),
    };
    let mut stack: Vec<(usize, usize, String)> = Vec::new(); // (level, ordinal, title)
    let mut current = b.open(None, 0, String::new(), String::new(), lines[0].line_no);
    for (i, line) in lines.iter().enumerate() {
        if let LineKind::Heading { level, title } = &kinds[i] {
            while stack.last().is_some_and(|(l, _, _)| l >= level) {
                stack.pop();
            }
            let parent = stack.last().map(|(_, o, _)| *o);
            let mut path: Vec<&str> = stack.iter().map(|(_, _, t)| t.as_str()).collect();
            path.push(title);
            current = b.open(
                parent,
                (*level).min(255) as u8,
                title.clone(),
                path.join(sep),
                line.line_no,
            );
            stack.push((*level, current, title.clone()));
        }
        b.push_line(current, line.line_no, &line.text);
        let spans: Vec<&str> = match kinds[i] {
            LineKind::Fence | LineKind::Code | LineKind::Frontmatter => Vec::new(),
            _ if org => org_code_spans(&line.text),
            _ => markdown_code_spans(&line.text),
        };
        for span in spans {
            if let Some(m) = classify_span(span, line.line_no) {
                b.add_mention(current, m);
            }
        }
        if !matches!(kinds[i], LineKind::Fence | LineKind::Code) {
            let links = if org {
                org_links(&line.text, line.line_no)
            } else {
                markdown_links(&line.text, &defs, line.line_no)
            };
            b.add_links(current, links);
        }
    }
    b.finish()
}

fn flat_sections(lines: &[DocLine]) -> Vec<DocSection> {
    let mut b = Builder {
        sections: Vec::new(),
        seen_mentions: Vec::new(),
    };
    let mut current: Option<(usize, String, String)> = None; // ordinal, page, section_path
    for line in lines {
        let same = current
            .as_ref()
            .is_some_and(|(_, p, s)| *p == line.page_or_sheet && *s == line.section_path);
        if !same {
            let path = if !line.section_path.is_empty() {
                line.section_path.clone()
            } else if line.page_or_sheet == "text" {
                String::new()
            } else {
                line.page_or_sheet.clone()
            };
            let ordinal = b.open(None, 1, path.clone(), path, line.line_no);
            current = Some((
                ordinal,
                line.page_or_sheet.clone(),
                line.section_path.clone(),
            ));
        }
        if let Some((ordinal, _, _)) = &current {
            b.push_line(*ordinal, line.line_no, &line.text);
        }
    }
    b.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{extract_markdown, extract_org, extract_plain};

    const MD: &str = "intro line\n# Alpha\nbody `Widget` and [b](b.md)\n## Beta\n```\n# not a heading `Hidden`\n```\ntext `render()`\n# Gamma\nlast\n";

    #[test]
    fn markdown_splits_at_headings_outside_fences_with_parents() {
        let s = build_sections(&extract_markdown(MD).unwrap());
        let paths: Vec<&str> = s.iter().map(|x| x.heading_path.as_str()).collect();
        assert_eq!(paths, vec!["", "Alpha", "Alpha > Beta", "Gamma"]);
        assert_eq!(
            (s[1].line_start, s[1].line_end, s[1].subtree_end),
            (2, 3, 8)
        );
        assert_eq!(
            (s[2].line_start, s[2].line_end, s[2].subtree_end),
            (4, 8, 8)
        );
        assert_eq!(s[2].parent, Some(1));
        assert_eq!(s[3].parent, None);
        assert_eq!(s[1].level, 1);
        assert_eq!(s[2].level, 2);
        assert!(s[2].text.contains("# not a heading"));
    }

    #[test]
    fn mentions_and_links_belong_to_the_enclosing_heading_and_skip_code_blocks() {
        let s = build_sections(&extract_markdown(MD).unwrap());
        assert_eq!(s[1].mentions.len(), 1);
        assert_eq!(s[1].mentions[0].names, vec!["Widget"]);
        assert_eq!(s[1].links[0].target, "b.md");
        let beta: Vec<&Vec<String>> = s[2].mentions.iter().map(|m| &m.names).collect();
        assert_eq!(beta, vec![&vec!["render".to_string()]]);
    }

    #[test]
    fn a_blank_preface_is_dropped_and_duplicate_mentions_collapse() {
        let s = build_sections(&extract_markdown("\n# T\n`A` `A` `A()`\n").unwrap());
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].mentions.len(), 2);
    }

    #[test]
    fn org_headings_nest_and_skip_source_blocks() {
        let s = build_sections(
            &extract_org(
                "* Top\n** Sub\n#+begin_src sh\n* not heading\n#+end_src\ncall ~Widget~\n",
            )
            .unwrap(),
        );
        let paths: Vec<&str> = s.iter().map(|x| x.heading_path.as_str()).collect();
        assert_eq!(paths, vec!["Top", "Top / Sub"]);
        assert_eq!(s[1].mentions[0].names, vec!["Widget"]);
        assert_eq!(s[1].parent, Some(0));
    }

    #[test]
    fn non_heading_formats_split_where_the_page_label_changes() {
        let mut lines = extract_plain("a\nb\n").unwrap();
        for l in &mut lines {
            l.page_or_sheet = "page 1".into();
        }
        let mut more = extract_plain("c\n").unwrap();
        more[0].line_no = 3;
        more[0].page_or_sheet = "page 2".into();
        lines.extend(more);
        let s = build_sections(&lines);
        assert_eq!(
            s.iter()
                .map(|x| x.heading_path.as_str())
                .collect::<Vec<_>>(),
            vec!["page 1", "page 2"]
        );
        assert_eq!((s[0].line_start, s[0].line_end), (1, 2));
        assert!(s[0].contiguous);
        assert_eq!(s[1].text, "c");
    }

    #[test]
    fn plain_text_is_one_unnamed_section_and_empty_input_is_empty() {
        let s = build_sections(&extract_plain("x\ny\n").unwrap());
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].heading_path, "");
        assert!(build_sections(&[]).is_empty());
    }

    #[test]
    fn a_gap_in_line_numbers_clears_the_contiguous_flag() {
        let mut lines = extract_plain("a\nb\n").unwrap();
        lines[1].line_no = 5;
        let s = build_sections(&lines);
        assert!(!s[0].contiguous);
        assert_eq!((s[0].line_start, s[0].line_end), (1, 5));
    }

    #[test]
    fn oversized_sections_are_cut_on_a_char_boundary() {
        let big = format!("# H\n{}\n", "한".repeat(MAX_SECTION_CHARS));
        let s = build_sections(&extract_markdown(&big).unwrap());
        assert!(s[0].text.len() <= MAX_SECTION_CHARS);
        assert!(s[0].text.starts_with("# H"));
    }
}
