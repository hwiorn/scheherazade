//! Line classification for Markdown following Graphify's `extractors/markdown.py`
//! (`_fence_open`, `_fence_closes`, `_MD_ATX_HEADING_RE`, `_MD_ATX_CLOSING_RE`, `_split_frontmatter`):
//! headings count only outside fenced code and front matter.

const FRONTMATTER_MAX_LINES: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineKind {
    Frontmatter,
    /// The line opening or closing a fenced block.
    Fence,
    Code,
    Heading {
        level: usize,
        title: String,
    },
    Body,
}

fn fence_open(line: &str) -> Option<(char, usize)> {
    let t = line.trim_start();
    let c = t.chars().next()?;
    if c != '`' && c != '~' {
        return None;
    }
    let run = t.chars().take_while(|&x| x == c).count();
    if run < 3 {
        return None;
    }
    let rest = &t[run * c.len_utf8()..];
    if c == '`' && rest.contains('`') {
        return None;
    }
    Some((c, run))
}

fn fence_closes(line: &str, fence: (char, usize)) -> bool {
    let t = line.trim_start();
    let run = t.chars().take_while(|&x| x == fence.0).count();
    run >= fence.1 && t[run * fence.0.len_utf8()..].trim().is_empty()
}

fn atx_heading(line: &str) -> Option<(usize, String)> {
    let indent = line.chars().take_while(|&c| c == ' ').count();
    if indent > 3 {
        return None;
    }
    let t = &line[indent..];
    let level = t.chars().take_while(|&c| c == '#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &t[level..];
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let mut title = rest.trim();
    if title.is_empty() {
        return None;
    }
    let without_hashes = title.trim_end_matches('#');
    if without_hashes.len() != title.len()
        && (without_hashes.is_empty() || without_hashes.ends_with([' ', '\t']))
    {
        title = without_hashes.trim_end();
    }
    if title.is_empty() {
        return None;
    }
    Some((level, title.to_string()))
}

pub fn classify_markdown(lines: &[&str]) -> Vec<LineKind> {
    let mut kinds = Vec::with_capacity(lines.len());
    let mut front_end = 0usize;
    if lines.first().is_some_and(|l| l.trim_end() == "---") {
        let limit = lines.len().min(FRONTMATTER_MAX_LINES + 1);
        if let Some(i) = (1..limit).find(|&i| matches!(lines[i].trim_end(), "---" | "...")) {
            front_end = i + 1;
        }
    }
    let mut fence: Option<(char, usize)> = None;
    for (i, line) in lines.iter().enumerate() {
        if i < front_end {
            kinds.push(LineKind::Frontmatter);
            continue;
        }
        if let Some(open) = fence {
            if fence_closes(line, open) {
                fence = None;
                kinds.push(LineKind::Fence);
            } else {
                kinds.push(LineKind::Code);
            }
            continue;
        }
        if let Some(open) = fence_open(line) {
            fence = Some(open);
            kinds.push(LineKind::Fence);
            continue;
        }
        match atx_heading(line) {
            Some((level, title)) => kinds.push(LineKind::Heading { level, title }),
            None => kinds.push(LineKind::Body),
        }
    }
    kinds
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<LineKind> {
        classify_markdown(&text.lines().collect::<Vec<_>>())
    }

    fn heading(level: usize, title: &str) -> LineKind {
        LineKind::Heading {
            level,
            title: title.into(),
        }
    }

    #[test]
    fn headings_inside_fences_and_frontmatter_are_not_headings() {
        let k = kinds("---\n# not\n---\n# Real\n```sh\n# comment\n```\n## Next\n");
        assert_eq!(k[1], LineKind::Frontmatter);
        assert_eq!(k[3], heading(1, "Real"));
        assert_eq!(k[5], LineKind::Code);
        assert_eq!(k[7], heading(2, "Next"));
    }

    #[test]
    fn a_longer_fence_is_not_closed_by_a_shorter_one() {
        let k = kinds("````md\n```\n# inner\n```\n````\n# After\n");
        assert_eq!(k[2], LineKind::Code);
        assert_eq!(k[5], heading(1, "After"));
        let k = kinds("~~~\n```\n# x\n~~~\n# y\n");
        assert_eq!(k[2], LineKind::Code);
        assert_eq!(k[4], heading(1, "y"));
    }

    #[test]
    fn an_inline_triple_backtick_span_is_prose_not_a_fence() {
        let k = kinds("```code``` and more\n# H\n");
        assert_eq!(k[0], LineKind::Body);
        assert_eq!(k[1], heading(1, "H"));
    }

    #[test]
    fn atx_rules_follow_commonmark() {
        assert_eq!(kinds("## Setup ##")[0], heading(2, "Setup"));
        assert_eq!(kinds("## C#")[0], heading(2, "C#"));
        assert_eq!(kinds("   ### Indented")[0], heading(3, "Indented"));
        assert_eq!(kinds("    # code block")[0], LineKind::Body);
        assert_eq!(kinds("#hashtag")[0], LineKind::Body);
        assert_eq!(kinds("####### seven")[0], LineKind::Body);
        assert_eq!(kinds("# ")[0], LineKind::Body);
    }

    #[test]
    fn a_dashes_line_below_the_top_is_not_frontmatter_and_an_unclosed_block_is_body() {
        assert_eq!(kinds("# T\n---\n# U\n")[2], heading(1, "U"));
        assert_eq!(kinds("---\n# U\nnever closed\n")[1], heading(1, "U"));
    }
}
