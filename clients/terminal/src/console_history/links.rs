use super::*;
use crate::console_ui::plain;
use std::ops::Range;

#[derive(Clone, Default)]
pub(super) struct Row {
    pub continuation: bool,
    pub copy: Option<Arc<str>>,
    pub text: String,
    pub links: Vec<Hit>,
}

impl From<String> for Row {
    fn from(text: String) -> Self {
        Self {
            continuation: false,
            copy: None,
            text,
            links: vec![],
        }
    }
}

#[derive(Clone)]
pub(super) struct Hit {
    pub cells: Range<usize>,
    pub url: Arc<str>,
}

// Resolve the target on the original rendered line, before soft wrapping.
pub(super) fn rows(line: &str, wrapped: Vec<String>) -> Vec<Row> {
    let mut rows: Vec<_> = wrapped.into_iter().map(Row::from).collect();
    if (!line.contains("http") && !line.contains('.')) || line.starts_with(USER_PANEL) {
        return rows;
    }
    let mut rest = line;
    let mut offset = 0;
    let mut hits = Vec::new();
    while let Some(i) = rest.find("http") {
        let (prefix, tail) = rest.split_at(i);
        if !tail.starts_with("https://") && !tail.starts_with("http://") {
            offset += plain(&rest[..i + 4]).width();
            rest = &tail[4..];
            continue;
        }
        let mut start = offset + plain(prefix).width();
        offset = start;
        let mut depth = 0;
        let stop = tail
            .find(|c: char| match c {
                '(' => {
                    depth += 1;
                    false
                }
                ')' if depth > 0 => {
                    depth -= 1;
                    false
                }
                _ => {
                    c.is_whitespace() || c.is_control() || "<>\"'\x60)}，。；！？、）】".contains(c)
                }
            })
            .unwrap_or(tail.len());
        let target = tail[..stop].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        rest = &tail[target.len()..];
        offset += target.width();
        if target.len() > 8192 || target.contains('\\') {
            continue;
        }
        let Ok(url) = url::Url::parse(target) else {
            continue;
        };
        if url.host().is_none() || !url.username().is_empty() || url.password().is_some() {
            continue;
        }
        if let Some(before) = prefix.strip_suffix("\x1b[0m\x1b[2m (")
            && let Some((_, label)) = before.rsplit_once("\x1b[4;36m")
            && !label.contains('\x1b')
        {
            start = start.saturating_sub(label.width() + 2);
        } else if let Some(before) = prefix.strip_suffix("](")
            && let Some((_, label)) = before.rsplit_once('[')
        {
            start = start.saturating_sub(label.width() + 2);
        }
        hits.push(Hit {
            cells: start..offset,
            url: Arc::from(url.as_str()),
        });
    }
    if line
        .split('.')
        .skip(1)
        .any(|tail| tail.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic))
    {
        file_hits(line, &mut hits);
    }
    if hits.is_empty() {
        return rows;
    }
    let mut base = 0;
    let mut first = 0;
    for row in &mut rows {
        let end = base + plain(&row.text).width();
        while first < hits.len() && hits[first].cells.end <= base {
            first += 1;
        }
        for hit in hits[first..].iter().take_while(|h| h.cells.start < end) {
            row.links.push(Hit {
                cells: hit.cells.start.saturating_sub(base) + 1..hit.cells.end.min(end) - base + 1,
                url: hit.url.clone(),
            });
        }
        base = end;
    }
    rows
}

fn file_hits(line: &str, hits: &mut Vec<Hit>) {
    let mut rest = line;
    let mut cell = 0;
    // Keep inline code boundaries without counting ANSI escapes as terminal cells.
    while let Some((prefix, tail)) = rest.split_once("\x1b[36m")
        && let Some((code, after)) = tail.split_once("\x1b[0m")
    {
        cell = text_hits(&plain(prefix), cell, hits);
        if crate::file_link::supported(code) {
            hits.push(Hit {
                cells: cell..cell + code.width(),
                url: format!("local:{code}").into(),
            });
        }
        cell += code.width();
        rest = after;
    }
    text_hits(&plain(rest), cell, hits);
    hits.sort_by_key(|hit| hit.cells.start);
}

fn text_hits(mut rest: &str, mut cell: usize, hits: &mut Vec<Hit>) -> usize {
    while !rest.is_empty() {
        let first = rest.chars().next().unwrap();
        let (name, consumed, pad) = if matches!(first, '`' | '"' | '\'')
            && let Some((name, _)) = rest[1..].split_once(first)
        {
            (name, name.len() + 2, 1)
        } else if first == '['
            && let Some((label, after)) = rest[1..].split_once(['[', ']'])
            && rest.as_bytes()[1 + label.len()] == b']'
            && let Some(tail) = after.strip_prefix('(')
            && let Some(end) = crate::markdown::link_end(tail)
        {
            (&tail[..end], label.len() + end + 4, 0)
        } else {
            let len = rest
                .find(|c: char| c.is_whitespace() || "，。；：、！？（）【】<>[]()`'\"".contains(c))
                .unwrap_or(rest.len());
            (&rest[..len], len.max(first.len_utf8()), 0)
        };
        let width = rest[..consumed].width();
        let name = name.trim_end_matches(['.', ',', ';']);
        if crate::file_link::supported(name) {
            hits.push(Hit {
                cells: cell + pad..cell + width - pad,
                url: format!("local:{name}").into(),
            });
        }
        cell += width;
        rest = &rest[consumed..];
    }
    cell
}

#[test]
fn file_targets_keep_spaces_and_soft_wrap_coordinates() {
    let output = crate::markdown::inline(
        "看 `a b.mp4` 和 [图](img.png) 和 x.pdf",
        crate::markdown::Style { color: true },
    );
    let lines = rows(&output, wrap_live(&output, 6));
    let at = |r: usize, c| {
        lines[r]
            .links
            .iter()
            .find(|h| h.cells.contains(&c))
            .map(|h| h.url.as_ref())
    };
    assert_eq!(at(0, 4), Some("local:a b.mp4"));
    assert_eq!(at(1, 1), Some("local:a b.mp4"));
    let pos = lines
        .iter()
        .enumerate()
        .find_map(|(r, row)| {
            let text = plain(&row.text);
            text.split_once('图')
                .map(|(before, _)| (r, before.width() + 1))
        })
        .unwrap();
    assert_eq!(at(pos.0, pos.1), Some("local:img.png"));
    assert!(
        lines
            .iter()
            .flat_map(|l| &l.links)
            .any(|h| &*h.url == "local:x.pdf")
    );
}

#[test]
fn live_and_restored_links_follow_wrapped_chinese_labels() {
    let raw = "你好 [Relay 工作区](https://example.org/a(b)?x=1#c \"Docs\")。";
    for saved in [true, false] {
        let mut h = History::new(12);
        if saved {
            h.restore(
                vec![vec![SavedMessage {
                    text: raw.into(),
                    is_user: false,
                    group: None,
                }]],
                vec![],
                true,
            );
        } else {
            h.push(crate::markdown::inline(
                raw,
                crate::markdown::Style { color: true },
            ));
        }
        h.paint(&mut Vec::new(), 12, 12).unwrap();
        let y = h
            .screen
            .iter()
            .position(|line| line.contains("Relay"))
            .unwrap()
            + 1;
        assert_eq!(h.link_at(y, 5), None);
        for (r, c) in [(y, 6), (y + 1, 1), (y + 2, 2)] {
            assert_eq!(
                h.link_at(r, c).as_deref(),
                Some("https://example.org/a(b)?x=1#c")
            );
        }
    }
}
