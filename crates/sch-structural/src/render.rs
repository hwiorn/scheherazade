use crate::matcher::{Match, clip_chars};

pub(crate) struct Rendered {
    pub text: String,
    /// How many leading matches made it into `text`.
    pub rendered: usize,
}

/// `path:line` for a one-line match, `path:start-end` otherwise
/// (ast-grep-mcp `format_matches_as_text`, main.py:303-307).
fn header(m: &Match) -> String {
    if m.start_line == m.end_line {
        format!("{}:{}\n", m.path, m.start_line)
    } else {
        format!("{}:{}-{}\n", m.path, m.start_line, m.end_line)
    }
}

fn capture_line(c: &crate::matcher::Capture) -> String {
    let sigil = if c.multi { "$$$" } else { "$" };
    let value = if c.text.is_empty() {
        "(empty)"
    } else {
        &c.text
    };
    format!("{sigil}{} = {value}\n", c.name)
}

fn full_block(m: &Match) -> String {
    let mut out = header(m);
    out.push_str(&m.snippet);
    out.push('\n');
    if m.omitted_lines > 0 {
        out.push_str(&format!("… {} more lines\n", m.omitted_lines));
    }
    for c in &m.captures {
        out.push_str(&capture_line(c));
    }
    out
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// Fit as much of one match as `avail` characters allow: header first, then
/// snippet lines, then (only if the whole snippet fit) as many captures as fit.
fn clipped_block(m: &Match, avail: usize) -> String {
    let head = header(m);
    if chars(&head) > avail {
        let mut cut = clip_chars(head.trim_end(), avail.saturating_sub(1)).into_owned();
        cut.push('\n');
        return cut;
    }
    let mut out = head;
    let mut room = avail - chars(&out);
    let lines: Vec<&str> = m.snippet.split('\n').collect();
    let total_lines = lines.len() + m.omitted_lines;
    let note_reserve = chars(&format!("… {total_lines} more lines\n"));
    let line_room = room.saturating_sub(note_reserve);
    let mut used = 0;
    let mut kept = 0;
    for line in &lines {
        let cost = chars(line) + 1;
        if used + cost > line_room {
            break;
        }
        used += cost;
        kept += 1;
    }
    let everything_fits = kept == lines.len() && m.omitted_lines == 0;
    if everything_fits {
        for line in &lines {
            out.push_str(line);
            out.push('\n');
        }
        room -= used;
        for c in &m.captures {
            let l = capture_line(c);
            if chars(&l) > room {
                break;
            }
            room -= chars(&l);
            out.push_str(&l);
        }
        return out;
    }
    for line in &lines[..kept] {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(&format!("… {} more lines\n", total_lines - kept));
    out
}

/// Render `matches` (already capped by `max_results`) into at most
/// `max_chars` characters. `notes` are one-line footers (skipped files, ...)
/// that always survive; `total` is the true match count and `total_capped`
/// says it is only a lower bound.
pub(crate) fn render(
    matches: &[Match],
    total: usize,
    total_capped: bool,
    max_chars: usize,
    notes: &[String],
) -> Rendered {
    let notes_text: String = notes.iter().map(|n| format!("{n}\n")).collect();
    let notes_len = chars(&notes_text);
    let truncated_line = |n: usize| {
        let plus = if total_capped { "+" } else { "" };
        format!("truncated: {n}{plus} more\n")
    };

    if matches.is_empty() && total == 0 {
        return Rendered {
            text: format!("No matches found\n{notes_text}"),
            rendered: 0,
        };
    }

    let blocks: Vec<String> = matches.iter().map(full_block).collect();
    // Blocks are separated by one blank line (main.py:311).
    let all_len: usize = blocks.iter().map(|b| chars(b)).sum::<usize>() + blocks.len() - 1;
    if matches.len() == total && !total_capped && all_len + notes_len <= max_chars {
        return Rendered {
            text: format!("{}{notes_text}", blocks.join("\n")),
            rendered: matches.len(),
        };
    }

    let reserve = notes_len + chars(&truncated_line(total));
    let avail = max_chars.saturating_sub(reserve);
    let mut text = String::new();
    let mut used = 0;
    let mut rendered = 0;
    for block in &blocks {
        let sep = usize::from(rendered > 0);
        let len = chars(block) + sep;
        if used + len > avail {
            break;
        }
        used += len;
        if sep == 1 {
            text.push('\n');
        }
        text.push_str(block);
        rendered += 1;
    }
    if rendered == 0
        && let Some(first) = matches.first()
    {
        text = clipped_block(first, avail);
        rendered = 1;
    }
    text.push_str(&notes_text);
    text.push_str(&truncated_line(total - rendered));
    Rendered { text, rendered }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matcher::Capture;

    fn m(path: &str, lines: usize) -> Match {
        Match {
            path: path.into(),
            start_line: 1,
            end_line: lines,
            snippet: (0..lines)
                .map(|i| format!("line {i}"))
                .collect::<Vec<_>>()
                .join("\n"),
            omitted_lines: 0,
            captures: vec![Capture {
                name: "A".into(),
                multi: false,
                text: "x".into(),
            }],
        }
    }

    #[test]
    fn everything_fitting_has_no_truncated_footer() {
        let r = render(&[m("a.rs", 2)], 1, false, 500, &[]);
        assert_eq!(r.text, "a.rs:1-2\nline 0\nline 1\n$A = x\n");
        let one = render(&[m("a.rs", 1)], 1, false, 500, &[]);
        assert!(one.text.starts_with("a.rs:1\n"), "{}", one.text);
        assert_eq!(r.rendered, 1);
    }

    #[test]
    fn blocks_are_separated_by_one_blank_line() {
        let r = render(&[m("a.rs", 1), m("b.rs", 2)], 2, false, 500, &[]);
        assert_eq!(
            r.text,
            "a.rs:1\nline 0\n$A = x\n\nb.rs:1-2\nline 0\nline 1\n$A = x\n"
        );
    }

    #[test]
    fn zero_matches_say_no_matches_found() {
        let r = render(&[], 0, false, 500, &[]);
        assert_eq!(r.text, "No matches found\n");
    }

    #[test]
    fn empty_capture_renders_as_empty_marker() {
        let mut one = m("a.rs", 1);
        one.captures[0].multi = true;
        one.captures[0].text.clear();
        let r = render(&[one], 1, false, 500, &[]);
        assert!(r.text.ends_with("$$$A = (empty)\n"), "{}", r.text);
    }

    #[test]
    fn capped_total_uses_a_plus_sign() {
        let r = render(&[m("a.rs", 1)], 10_000, true, 500, &[]);
        assert!(r.text.ends_with("truncated: 9999+ more\n"), "{}", r.text);
    }

    #[test]
    fn notes_precede_the_truncated_footer_and_count_against_the_budget() {
        let notes = vec!["skipped: 2 files over size cap".to_string()];
        let r = render(&[m("a.rs", 1), m("b.rs", 1)], 5, false, 200, &notes);
        assert!(r.text.chars().count() <= 200);
        let skipped = r.text.find("skipped:").unwrap();
        let trunc = r.text.find("truncated:").unwrap();
        assert!(skipped < trunc);
    }

    #[test]
    fn clipped_first_block_never_exceeds_the_budget() {
        let r = render(&[m("a.rs", 100)], 1, false, 120, &[]);
        assert!(r.text.chars().count() <= 120, "{}", r.text);
        assert!(r.text.contains("more lines"));
    }

    #[test]
    fn a_header_longer_than_the_budget_is_clipped_too() {
        let long = "d/".repeat(300);
        let r = render(&[m(&long, 1)], 3, false, 200, &[]);
        assert!(r.text.chars().count() <= 200, "{}", r.text.chars().count());
        assert!(r.text.contains("truncated: 2 more"));
    }
}
