use anyhow::{Result, bail, ensure};
use std::borrow::Cow;

pub use i_protocol::{clip, clipped_len, image_mime};
pub fn replace_once(
    text: &str,
    old: &str,
    new: &str,
    line_number: Option<usize>,
) -> Result<String> {
    ensure!(!old.is_empty(), "old text cannot be empty");
    let crlf = (old.contains('\n') || new.contains('\n'))
        && text.contains("\r\n")
        && text
            .bytes()
            .enumerate()
            .all(|(i, b)| b != b'\n' || (i > 0 && text.as_bytes()[i - 1] == b'\r'));
    let old = match_line_endings(old, crlf);
    let new = match_line_endings(new, crlf);
    let old = old.as_ref();
    let (begin, end) = if let Some(line) = line_number {
        let mut lines = text.split_inclusive('\n');
        let mut begin = 0;
        let mut span = None;
        for (index, current) in lines.by_ref().enumerate() {
            if index + 1 == line {
                span = Some((begin, begin + current.len()));
                break;
            }
            begin += current.len();
        }
        let Some((begin, end)) = span else {
            bail!(
                "line_number {line} out of range (current file has {} lines); read the current file range",
                text.lines().count()
            );
        };
        // Include enough following bytes for a multiline match, but limit its start to this line.
        let last = (end - 1).saturating_add(old.len()).min(text.len());
        (begin, text.floor_char_boundary(last))
    } else {
        (0, text.len())
    };
    let scope = &text[begin..end];
    match (scope.find(old), scope.rfind(old)) {
        (Some(first), Some(last)) if first == last => {
            let start = begin + first;
            let mut result = text.to_owned();
            result.replace_range(start..start + old.len(), &new);
            Ok(result)
        }
        (Some(_), _) if line_number.is_some() => bail!(
            "multiple exact matches start on line {}; include more surrounding text to select one",
            line_number.unwrap_or_default()
        ),
        (Some(first), Some(last)) if !text.as_bytes()[first..last].contains(&b'\n') => {
            let line = text.as_bytes()[..first]
                .iter()
                .filter(|&&b| b == b'\n')
                .count()
                + 1;
            bail!(
                "multiple exact matches start on line {line}; include more surrounding text to select one"
            )
        }
        (Some(_), _) => {
            let (lines, more) = candidate_lines(scope, old);
            bail!(
                "multiple exact matches start on lines {}{}; use line_number for the intended start or include more surrounding text",
                lines.join(", "),
                if more { ", ..." } else { "" }
            )
        }
        (None, _) => {
            if let Some(line) = line_number
                && text.contains(old)
            {
                let (lines, more) = candidate_lines(text, old);
                bail!(
                    "no exact match starts on line {line}; exact matches start on {}{}",
                    lines.join(", "),
                    if more { ", ..." } else { "" }
                );
            }
            let anchor = old
                .lines()
                .map(str::trim)
                .find(|line| line.chars().count() >= 5);
            let nearby = anchor.map_or_else(Vec::new, |anchor| {
                text.lines()
                    .enumerate()
                    .filter(|(_, line)| line.trim() == anchor)
                    .take(5)
                    .map(|(i, _)| (i + 1).to_string())
                    .collect::<Vec<_>>()
            });
            let hint = if nearby.is_empty() {
                "use read or search to get the current text; use a smaller exact block".into()
            } else {
                format!(
                    "a line from old text appears near lines {}; read that range and copy the exact current text",
                    nearby.join(", ")
                )
            };
            if let Some(line) = line_number {
                bail!("old text has no exact match starting on line {line}; {hint}");
            }
            bail!("old text has no exact match; {hint}");
        }
    }
}

fn match_line_endings(text: &str, crlf: bool) -> Cow<'_, str> {
    if !crlf || !text.contains('\n') {
        return Cow::Borrowed(text);
    }
    let mut result = String::new();
    for line in text.split_inclusive('\n') {
        if let Some(line) = line.strip_suffix('\n') {
            result.push_str(line.strip_suffix('\r').unwrap_or(line));
            result.push_str("\r\n");
        } else {
            result.push_str(line);
        }
    }
    Cow::Owned(result)
}

fn candidate_lines(text: &str, old: &str) -> (Vec<String>, bool) {
    let mut lines = Vec::new();
    let (mut offset, mut line) = (0, 1);
    while let Some(found) = text[offset..].find(old) {
        if lines.len() == 5 {
            return (lines, true);
        }
        let start = offset + found;
        line += text.as_bytes()[offset..start]
            .iter()
            .filter(|&&b| b == b'\n')
            .count();
        lines.push(line.to_string());
        // Advance over one character rather than one match so overlaps remain ambiguous.
        offset = start
            + text[start..]
                .chars()
                .next()
                .expect("nonempty match")
                .len_utf8();
        line += usize::from(text.as_bytes()[start] == b'\n');
    }
    (lines, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_edits_target_the_indicated_start_and_report_alternatives() {
        let text = "标题\nfirst\nsecond\nfirst\nsecond\n";
        assert_eq!(
            replace_once(text, "first\nsecond", "changed", Some(4)).unwrap(),
            "标题\nfirst\nsecond\nchanged\n"
        );
        assert!(
            replace_once(text, "first\nsecond", "changed", Some(3))
                .unwrap_err()
                .to_string()
                .contains("exact matches start on 2, 4")
        );
        assert!(
            replace_once(text, "first\nsecond", "changed", None)
                .unwrap_err()
                .to_string()
                .contains("start on lines 2, 4")
        );
    }

    #[test]
    fn stale_text_and_overlapping_duplicates_have_different_errors() {
        let text = "start\n  unchanged anchor\nnew value\n";
        let missing = replace_once(text, "unchanged anchor\nold value", "result", None)
            .unwrap_err()
            .to_string();
        assert!(missing.contains("no exact match") && missing.contains("near lines 2"));
        assert!(!missing.contains("old value"));
        let repeated = replace_once("标题\naaa", "aa", "b", None)
            .unwrap_err()
            .to_string();
        assert!(repeated.contains("multiple exact matches start on line 2"));
    }

    #[test]
    fn lf_patches_preserve_uniform_crlf_and_do_not_guess_on_mixed_input() {
        assert_eq!(
            replace_once("a\r\nb\r\nc\r\n", "b\nc", "x\ny", Some(2)).unwrap(),
            "a\r\nx\r\ny\r\n"
        );
        assert!(replace_once("a\r\nb\nc\r\n", "a\nb", "x", None).is_err());
    }
}
