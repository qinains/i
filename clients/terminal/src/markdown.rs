//! Line-oriented Markdown-to-ANSI renderer for console output.
//!
//! Deliberately small: it formats headings, emphasis, bullets, quotes, rules,
//! tables and fenced code. It never rewrites paragraph text, so identifiers and
//! paths survive unchanged. When color is disabled every function returns plain
//! text with the original characters intact.

#[derive(Clone, Copy, Default)]
pub(crate) struct Style {
    pub color: bool,
}

fn paint(text: &str, code: &str, color: bool) -> String {
    if color {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

/// Inline emphasis: **bold**, __bold__, *italic*, `code`.
/// Unknown markers are left alone; backtick spans are never emphasised.
pub(crate) fn inline(text: &str, style: Style) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find('`') {
        out.push_str(&emphasis(&rest[..index], style));
        let tail = &rest[index + 1..];
        match tail.find('`') {
            Some(end) => {
                out.push_str(&paint(&tail[..end], "36", style.color));
                rest = &tail[end + 1..];
            }
            None => {
                out.push('`');
                rest = tail;
            }
        }
    }
    out.push_str(&emphasis(rest, style));
    out
}

pub(crate) fn link_end(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => return Some(i),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}

fn emphasis(text: &str, style: Style) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("](") {
        let Some(end) = link_end(after) else {
            break;
        };
        let tail = &after[end + 1..];
        let target = &after[..end];
        let url = target
            .split_once(" \"")
            .filter(|(_, t)| t.ends_with('"'))
            .map_or(target, |(u, _)| u);
        let url = url
            .strip_prefix('<')
            .and_then(|u| u.strip_suffix('>'))
            .unwrap_or(url);
        if let Some((prefix, label)) = before.rsplit_once('[')
            && !label.is_empty()
            && (url.starts_with("https://") || url.starts_with("http://"))
            && !url.contains(char::is_whitespace)
        {
            out.push_str(&styled_text(prefix, style));
            out.push_str(&paint(label, "4;36", style.color));
            if label != url {
                out.push_str(&paint(&format!(" ({url})"), "2", style.color));
            }
        } else {
            out.push_str(&styled_text(&rest[..rest.len() - tail.len()], style));
        }
        rest = tail;
    }
    out.push_str(&styled_text(rest, style));
    out
}

fn styled_text(text: &str, style: Style) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let bold = rest.find("**").or_else(|| rest.find("__"));
        let Some(start) = bold else { break };
        let marker = &rest[start..start + 2];
        let Some(end) = rest[start + 2..].find(marker).map(|end| start + 2 + end) else {
            break;
        };
        out.push_str(&rest[..start]);
        let body = &rest[start + 2..end];
        out.push_str(&paint(&emphasis_single(body, style), "1", style.color));
        rest = &rest[end + 2..];
    }
    out.push_str(&emphasis_single(rest, style));
    out
}

fn emphasis_single(text: &str, style: Style) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('*').filter(|i| *i < rest.len().saturating_sub(1)) {
        let Some(end) = rest[start + 1..]
            .find('*')
            .map(|end| start + 1 + end)
            .filter(|end| *end > start + 1)
        else {
            break;
        };
        out.push_str(&rest[..start]);
        out.push_str(&paint(&rest[start + 1..end], "3", style.color));
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

fn heading(line: &str, style: Style) -> Option<String> {
    let level = line.bytes().take_while(|byte| *byte == b'#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let text = line[level..].strip_prefix(' ')?;
    let code = match level {
        1 => "1;36",
        2 => "1;35",
        3 => "1;34",
        _ => "1",
    };
    if style.color {
        Some(paint(&inline(text, style), code, true))
    } else {
        Some(format!("{} {}", "#".repeat(level), inline(text, style)))
    }
}

fn fence_open(line: &str) -> Option<(&str, usize)> {
    let trimmed = line.trim_start();
    let ticks = trimmed.bytes().take_while(|byte| *byte == b'`').count();
    (ticks >= 3).then(|| (&trimmed[ticks..], ticks))
}

fn rule(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.len() >= 3
        && trimmed
            .chars()
            .next()
            .is_some_and(|first| trimmed.chars().all(|c| c == first))
        && matches!(trimmed.chars().next(), Some('-' | '*' | '_'))
}

fn bullet(trimmed: &str) -> Option<(usize, &str)> {
    let indent = trimmed.len() - trimmed.trim_start().len();
    let body = trimmed.trim_start();
    let (marker, rest) = body.split_at_checked(1)?;
    if !matches!(marker, "-" | "*" | "+") {
        return None;
    }
    Some((indent, rest.strip_prefix(' ')?))
}

pub(crate) fn table_row(line: &str) -> Option<Vec<&str>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') {
        return None;
    }
    let trimmed = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('|').unwrap_or(trimmed);
    let mut cells = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    let mut code = false;
    for (index, ch) in trimmed.char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '`' {
            code = !code;
        } else if ch == '|' && !code {
            cells.push(trimmed[start..index].trim());
            start = index + 1;
        }
    }
    cells.push(trimmed[start..].trim());
    (cells.len() > 1 || line.trim().starts_with('|')).then_some(cells)
}

/// True when the row is the `|---|:--:|` separator of a table.
pub(crate) fn table_rule(cells: &[&str]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let cell = cell.trim_start_matches(':').trim_end_matches(':');
            !cell.is_empty() && cell.chars().all(|c| c == '-')
        })
}

/// Render one line. `fence` carries the open code-fence marker across calls.
pub(crate) fn render_line(line: &str, fence: &mut Option<String>, style: Style) -> String {
    if let Some(marker) = fence.clone() {
        if line.trim_start().starts_with(&marker) {
            *fence = None;
            return paint("└─", "2", style.color);
        }
        return if style.color {
            format!("\x1b[2m│ {line}\x1b[0m")
        } else {
            format!("  {line}")
        };
    }
    if let Some((info, ticks)) = fence_open(line) {
        *fence = Some("`".repeat(ticks));
        return paint(&format!("┌─{}", info.trim()), "2", style.color);
    }
    if let Some(heading) = heading(line, style) {
        return heading;
    }
    if rule(line) {
        return paint(&"─".repeat(40), "2", style.color);
    }
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix('>') {
        let rest = rest.strip_prefix(' ').unwrap_or(rest);
        return paint(&format!("│ {}", inline(rest, style)), "2", style.color);
    }
    if let Some((indent, text)) = bullet(line) {
        let marker = if style.color { "•" } else { "-" };
        return format!("{}{} {}", " ".repeat(indent), marker, inline(text, style));
    }
    inline(line, style)
}

/// Render a complete block, used for restored transcript pages.
#[cfg(test)]
pub(crate) fn render(text: &str, style: Style) -> String {
    render_width(text, style, usize::MAX)
}

pub(crate) fn render_width(text: &str, style: Style, max_width: usize) -> String {
    render_document(text, style, max_width, None)
}
type Copies = std::collections::HashMap<usize, std::sync::Arc<str>>;
pub(crate) fn render_with_copies(
    text: &str,
    style: Style,
    max_width: usize,
    copies: &mut Copies,
) -> String {
    render_document(text, style, max_width, Some(copies))
}
fn render_document(
    text: &str,
    style: Style,
    max_width: usize,
    mut copies: Option<&mut Copies>,
) -> String {
    let mut code = String::new();
    let mut fence = None;
    let mut out: Vec<String> = Vec::new();
    let mut table: Vec<&str> = Vec::new();
    for line in text.lines() {
        if fence.is_none() && table_row(line).is_some() {
            table.push(line);
            continue;
        }
        if !table.is_empty() {
            out.extend(flush_table(&table, style, max_width));
            table.clear();
        }
        let inside = fence.is_some();
        let mut rendered = render_line(line, &mut fence, style);
        if let Some(copies) = copies.as_mut()
            && inside
        {
            if fence.is_some() {
                code.push_str(line);
                code.push('\n');
            } else if !code.is_empty() {
                rendered.push_str(" [Copy]");
                copies.insert(out.len(), std::mem::take(&mut code).into());
            }
        }
        out.push(rendered);
    }
    out.extend(flush_table(&table, style, max_width));
    out.join("\n")
}

/// Tables need a lookahead pass: the row after the header decides the styling.
fn flush_table(lines: &[&str], style: Style, max_width: usize) -> Vec<String> {
    let rows: Vec<_> = lines.iter().filter_map(|line| table_row(line)).collect();
    let has_rule = rows.get(1).is_some_and(|cells| table_rule(cells));
    if !has_rule {
        return lines.iter().map(|line| inline(line, style)).collect();
    }
    let columns = rows[0].len();
    let mut widths = vec![0; columns];
    for row in rows
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != 1)
        .map(|(_, row)| row)
    {
        for (index, cell) in row.iter().take(columns).enumerate() {
            let plain = inline(cell, Style { color: false });
            widths[index] =
                widths[index].max(unicode_width::UnicodeWidthStr::width(plain.as_str()));
        }
    }
    let available = max_width.saturating_sub(columns.saturating_sub(1) * 3);
    while widths.iter().sum::<usize>() > available {
        let Some((index, &width)) = widths.iter().enumerate().max_by_key(|(_, width)| *width)
        else {
            break;
        };
        if width <= 4 {
            break;
        }
        widths[index] -= 1;
    }
    let mut result = Vec::new();
    for (index, cells) in rows.iter().enumerate().filter(|(index, _)| *index != 1) {
        let wrapped: Vec<Vec<String>> = (0..columns)
            .map(|column| {
                let raw = cells.get(column).copied().unwrap_or("");
                wrap_cell(&inline(raw, Style { color: false }), widths[column].max(1))
            })
            .collect();
        let height = wrapped.iter().map(Vec::len).max().unwrap_or(1);
        for line in 0..height {
            let text = (0..columns)
                .map(|column| {
                    let part = wrapped[column].get(line).map(String::as_str).unwrap_or("");
                    let padding =
                        widths[column].saturating_sub(unicode_width::UnicodeWidthStr::width(part));
                    let rule = rows[1].get(column).copied().unwrap_or("");
                    let numeric = rows
                        .iter()
                        .skip(2)
                        .filter_map(|row| row.get(column))
                        .filter(|cell| !cell.trim().is_empty())
                        .all(|cell| {
                            cell.trim().chars().all(|c| {
                                c.is_ascii_digit()
                                    || matches!(c, '.' | '%' | '-' | '+' | '/' | ',' | '$')
                            })
                        });
                    let right = rule.ends_with(':') && !rule.starts_with(':')
                        || !rule.starts_with(':')
                            && !rule.ends_with(':')
                            && numeric
                            && rows.len() > 2;
                    let center = rule.starts_with(':') && rule.ends_with(':');
                    let left_pad = if right {
                        padding
                    } else if center {
                        padding / 2
                    } else {
                        0
                    };
                    format!(
                        "{}{}{}",
                        " ".repeat(left_pad),
                        part,
                        " ".repeat(padding - left_pad)
                    )
                })
                .collect::<Vec<_>>()
                .join("   ");
            result.push(if index == 0 {
                paint(&text, "1;33", style.color)
            } else {
                text
            });
        }
        if index == 0 {
            result.push(paint(
                &widths
                    .iter()
                    .map(|width| "─".repeat(*width))
                    .collect::<Vec<_>>()
                    .join("   "),
                "2",
                style.color,
            ));
        }
    }
    result
}

fn wrap_cell(text: &str, width: usize) -> Vec<String> {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    let mut lines = vec![String::new()];
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        let size = UnicodeWidthStr::width(grapheme);
        if used > 0 && used + size > width {
            lines.push(String::new());
            used = 0;
        }
        lines.last_mut().unwrap().push_str(grapheme);
        used += size;
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Style = Style { color: false };

    fn colored() -> Style {
        Style { color: true }
    }

    #[test]
    fn headings_lose_hashes_only_when_colored() {
        assert_eq!(render("# Title", PLAIN), "# Title");
        assert_eq!(
            render_line("# Title", &mut None, colored()),
            "\x1b[1;36mTitle\x1b[0m"
        );
        assert_eq!(render("#### Deep", PLAIN), "#### Deep");
    }

    #[test]
    fn inline_code_and_bold_render_and_degrade_cleanly() {
        assert_eq!(inline("use `edit` now", PLAIN), "use edit now");
        assert_eq!(
            inline("use `edit` now", colored()),
            "use \x1b[36medit\x1b[0m now"
        );
        assert_eq!(inline("**bold** text", PLAIN), "bold text");
        assert_eq!(inline("**bold**", colored()), "\x1b[1mbold\x1b[0m");
    }

    #[test]
    fn plain_output_has_no_escape_sequences() {
        let document = "# H\n\n**bold** and `code`\n\n```sh\nls -la\n```\n\n| a |\n|---|\n| 1 |\n";
        assert!(!render(document, PLAIN).contains('\x1b'));
    }

    #[test]
    fn fenced_blocks_are_framed_and_closed() {
        let mut fence = None;
        assert_eq!(render_line("```rust", &mut fence, PLAIN), "┌─rust");
        assert_eq!(render_line("let x = 1;", &mut fence, PLAIN), "  let x = 1;");
        assert!(fence.is_some());
        render_line("```", &mut fence, PLAIN);
        assert!(fence.is_none());
    }

    #[test]
    fn bullets_quotes_and_rules() {
        assert_eq!(render("- item", PLAIN), "- item");
        assert_eq!(render_line("- item", &mut None, colored()), "• item");
        assert_eq!(render_line("> note", &mut None, PLAIN), "│ note");
        assert_eq!(render_line("---", &mut None, PLAIN), "─".repeat(40));
    }

    #[test]
    fn tables_bold_the_header_row_only() {
        assert_eq!(
            render("| a | b |\n|---|---|\n| 1 | 2 |", PLAIN),
            "a   b\n─   ─\n1   2"
        );
        let output = render("| a | b |\n|---|---|\n| 1 | 2 |", colored());
        assert!(output.starts_with("\x1b[1;33ma   b\x1b[0m"));
        assert!(!output.contains("--"));
    }

    #[test]
    fn tables_without_outer_pipes_align_wide_characters() {
        assert_eq!(
            render("名称 | 状态\n--- | ---\n模型 | running\nx | 已完成", PLAIN),
            "名称   状态   \n────   ───────\n模型   running\nx      已完成 "
        );
        assert_eq!(render("x | y\nnot a table", PLAIN), "x | y\nnot a table");
    }

    #[test]
    fn narrow_tables_wrap_and_numeric_columns_align_right() {
        use unicode_width::UnicodeWidthStr;
        let output = render_width(
            "Name | Count\n--- | ---:\n长文本内容 | 12\nx | 3",
            PLAIN,
            14,
        );
        assert!(
            output
                .lines()
                .all(|line| UnicodeWidthStr::width(line) <= 14)
        );
        assert!(output.lines().any(|line| line.ends_with("   3")));
        assert!(output.contains("长文本"));
    }

    #[test]
    fn code_spans_are_not_parsed_for_emphasis() {
        assert_eq!(inline("`a_b_c`", colored()), "\x1b[36ma_b_c\x1b[0m");
        assert_eq!(inline("unclosed `tick", PLAIN), "unclosed `tick");
    }
}
