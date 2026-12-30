use super::*;

// Only decorate at paint time: selection, hit testing and clipping use plain text.
impl ToolRow {
    pub(crate) fn highlight(rows: &[Self], index: usize, line: &str) -> Option<String> {
        let row = rows.get(index)?;
        let (other, color, marker, opposite) = match row.color {
            "\x1b[31m" => (index + 1, "\x1b[32m", "- ", "+ "),
            "\x1b[32m" => (index.checked_sub(1)?, "\x1b[31m", "+ ", "- "),
            _ => return None,
        };
        let peer = rows.get(other)?;
        if peer.color != color || line != row.text {
            return None;
        }
        // Two spaces of panel padding, then the line numbers and sign.
        let text = line.get(18..)?.strip_prefix(marker)?;
        let pair = peer.text.get(18..)?.strip_prefix(opposite)?;
        let common = |a: &str, b: &str| {
            a.graphemes(true)
                .zip(b.graphemes(true))
                .take_while(|(l, r)| l == r)
                .map(|(l, _)| l.len())
                .sum::<usize>()
        };
        let start = common(text, pair);
        let tail = text[start..]
            .graphemes(true)
            .rev()
            .zip(pair[start..].graphemes(true).rev())
            .take_while(|(l, r)| l == r)
            .map(|(l, _)| l.len())
            .sum::<usize>();
        let end = text.len() - tail;
        if start == end || (start == 0 && tail == 0) {
            return None;
        }
        Some(format!(
            "{}\x1b[7m{}\x1b[27m{}",
            &line[..20 + start],
            &text[start..end],
            &text[end..]
        ))
    }
}

#[test]
fn intra_line_diff_keeps_graphemes_and_plain_selection() {
    let mut rows = Vec::new();
    wrap_tool_row(
        "        1       - 名字：小👩‍💻。",
        80,
        2,
        "\x1b[31m",
        &mut rows,
    );
    wrap_tool_row(
        "              1 + 名字：小👩‍🔬。",
        80,
        2,
        "\x1b[32m",
        &mut rows,
    );
    for (i, glyph) in ["👩‍💻", "👩‍🔬"].iter().enumerate() {
        let painted = ToolRow::highlight(&rows, i, &rows[i].text).unwrap();
        assert!(painted.contains(&format!("\x1b[7m{glyph}\x1b[27m")));
        assert!(!rows[i].text.contains('\x1b'));
        assert!(ToolRow::highlight(&rows, i, "clipped").is_none());
    }
}

impl ToolPanel {
    pub(super) fn group_label(&self, open: bool) -> Option<String> {
        if self.log.changes_only {
            return Some(self.log.changes_title(open));
        }
        let mut items = self.log.list_since(self.previous_turn);
        let retained = items.len();
        let (_, _, latest) = items.next()?;
        let count = if self.archived {
            retained
        } else {
            self.log.last_number().saturating_sub(self.previous_turn)
        };
        let mut suffix = if retained < count {
            format!(
                " ({})",
                crate::labels::GROUP[4].replace("{count}", &retained.to_string())
            )
        } else {
            String::new()
        };
        if self.folds > 0 {
            suffix.push_str(" · ");
            suffix.push_str(
                &crate::labels::UI
                    .context_folds
                    .replace("{count}", &self.folds.to_string()),
            );
        }
        Some(format!(
            "  {} {}{suffix} · {}{}",
            if open { "▾" } else { "▸" },
            crate::console_tools::group_title(count, self.archived),
            if !self.mouse_mode.enabled(true) {
                format!("{} · ", crate::labels::GROUP[5])
            } else {
                String::new()
            },
            self.log
                .input_note
                .as_ref()
                .map_or(latest, |(label, _)| (*label).to_owned())
        ))
    }

    pub(super) fn rows(&self, width: usize, height: usize) -> Vec<ToolRow> {
        if height == 0 {
            return Vec::new();
        }
        let Some(text) = self.group_label(self.open) else {
            return Vec::new();
        };
        let mut rows = vec![ToolRow {
            text,
            hit: Some(ToolHit::Group),
            color: DIM,
        }];
        if !self.open || height < 4 {
            return rows;
        }
        let mut page_bar = None;
        let mut items = self.log.list_since(self.previous_turn);
        if let Some((id, index)) = self.selected_file
            && self.selected == Some(id)
            && let Some((path, chunks)) = self.log.file_details(self.previous_turn, id, index)
        {
            rows.push(ToolRow {
                text: format!("    ▾ [{}] {path}", crate::labels::WORK[1]),
                hit: Some(ToolHit::Item(id)),
                color: ATTENTION,
            });
            rows.extend(file_page(chunks, width, height - 3, self.detail_page));
            return rows;
        }
        if let Some(id) = self.selected
            && let Some(offset) = self.log.last_number().checked_sub(id)
            && offset < items.len()
            && let Some(details) = self.log.details(id, false)
        {
            let (_, step, label) = items.nth(offset).unwrap();
            let step_label = if step > 0 {
                format!("{} {step} · ", crate::labels::UI.timing.step)
            } else {
                String::new()
            };
            let label = if self.log.changes_only {
                self.selected_file
                    .and_then(|selected| {
                        self.log
                            .file_entries_since(0)
                            .into_iter()
                            .find(|(n, i, _)| (*n, *i) == selected)
                            .map(|(_, _, path)| path)
                    })
                    .unwrap_or_else(|| crate::labels::WORK[1].clone())
            } else if details.starts_with(&format!("#{id} shell\n")) {
                label
                    .split_once(" · ")
                    .map_or(label.as_str(), |(name, _)| name)
                    .to_owned()
            } else {
                label
            };
            rows.push(ToolRow {
                text: format!("    ▾ {step_label}{label}"),
                hit: Some(ToolHit::Item(id)),
                color: DIM,
            });
            let mut rendered = Vec::new();
            let mut changes = false;
            let mut command = false;
            let shell = format!("  {}:", crate::labels::ACTIVITY.shell_command);
            let diff = format!("  {}:", crate::labels::WORK[1]);
            for text in details.lines().skip(1) {
                if text == shell && width >= 25 {
                    let action = match self.copy_status.filter(|(n, _)| *n == id) {
                        Some((_, true)) => &crate::labels::DIFF[3],
                        Some(_) => &crate::labels::UI.failed,
                        None => &crate::labels::DIFF[2],
                    };
                    rendered.push(ToolRow {
                        text: format!("    Shell: [{action}]"),
                        hit: Some(ToolHit::CopyShell(id)),
                        color: "",
                    });
                    command = true;
                    changes = false;
                    continue;
                }
                // Headings have exactly two spaces; untrusted output is indented by four.
                if text.strip_prefix("  ").is_some_and(|s| !s.starts_with(' ')) {
                    changes = text.starts_with(&diff);
                    command = text == shell;
                }
                let color = if command {
                    SHELL_STYLE
                } else if changes && text.as_bytes().get(16) == Some(&b'+') {
                    "\x1b[32m"
                } else if changes && text.as_bytes().get(16) == Some(&b'-') {
                    "\x1b[31m"
                } else {
                    ""
                };
                wrap_tool_row(text, width, 2, color, &mut rendered);
            }
            let per_page = height - 3;
            let pages = rendered.len().div_ceil(per_page).max(1);
            let page = self.detail_page.min(pages - 1);
            rows.extend(
                rendered
                    .into_iter()
                    .skip(page * per_page)
                    .take(height - 2 - usize::from(pages > 1)),
            );
            if pages > 1 {
                page_bar = Some((page, pages));
            }
        } else {
            let per_page = (height - 2 - usize::from(self.log.input_note.is_some())).min(12);
            let (item_count, files) = if self.log.changes_only {
                (0, self.log.file_entries_since(self.previous_turn))
            } else {
                (items.len(), Vec::new())
            };
            let pages = (item_count + files.len()).div_ceil(per_page);
            let page = self.list_page.min(pages - 1);
            rows.extend(
                items
                    .rev()
                    .take(item_count)
                    .map(|(id, _, label)| ToolRow {
                        text: format!("    ▸ {label}"),
                        hit: Some(ToolHit::Item(id)),
                        color: DIM,
                    })
                    .chain(files.into_iter().map(|(id, index, path)| ToolRow {
                        text: format!("    ▸ [{}] {path}", crate::labels::WORK[1]),
                        hit: Some(ToolHit::File(id, index)),
                        color: ATTENTION,
                    }))
                    .skip(page * per_page)
                    .take(per_page),
            );
            if page + 1 == pages
                && let Some((label, preview)) = &self.log.input_note
            {
                rows.push(ToolRow {
                    text: format!("      {label}: {preview}"),
                    hit: None,
                    color: ATTENTION,
                });
            }
            if pages > 1 {
                page_bar = Some((page, pages));
            }
        }
        if let Some((page, pages)) = page_bar {
            rows.push(page_row(page, pages));
        }
        rows
    }
}

// One wrapped row of lookahead suffices for Next. Keep only the requested
// page (or the final page after resize), never the entire turn's diff.
fn file_page(
    chunks: impl Iterator<Item = String>,
    width: usize,
    limit: usize,
    requested: usize,
) -> Vec<ToolRow> {
    let mut page = 0;
    let mut visible = Vec::new();
    let mut wrapped = Vec::new();
    for chunk in chunks {
        for line in chunk.lines() {
            let color = match line.as_bytes().get(16) {
                Some(b'+') => "\x1b[32m",
                Some(b'-') => "\x1b[31m",
                _ => "",
            };
            wrap_tool_row(line, width, 2, color, &mut wrapped);
            for row in wrapped.drain(..) {
                if visible.len() == limit {
                    if page == requested {
                        visible.push(ToolRow {
                            text: page_text(page, "…"),
                            hit: Some(ToolHit::Page(page, page + 2)),
                            color: DIM,
                        });
                        return visible;
                    }
                    visible.clear();
                    page += 1;
                }
                visible.push(row);
            }
        }
    }
    if page > 0 {
        visible.push(page_row(page, page + 1));
    }
    visible
}

#[test]
fn diff_pages_stop_after_lookahead_and_clamp_after_resize() {
    let seen = std::cell::Cell::new(0);
    let chunks = || {
        (0..100).map(|i| {
            seen.set(seen.get() + 1);
            format!("row {i}\n")
        })
    };
    let first = file_page(chunks(), 80, 4, 0);
    assert_eq!(seen.get(), 5);
    assert_eq!(first[0].text.trim(), "row 0");
    assert!(matches!(first[4].hit, Some(ToolHit::Page(0, 2))));
    let last = file_page(chunks(), 80, 4, 100);
    assert_eq!(last[3].text.trim(), "row 99");
    assert!(matches!(last[4].hit, Some(ToolHit::Page(24, 25))));
}

pub(super) fn page_text(page: usize, total: impl std::fmt::Display) -> String {
    format!(
        "    < {} | {} >  {}/{total}",
        crate::labels::DIFF[0],
        crate::labels::DIFF[1],
        page + 1
    )
}

fn page_row(page: usize, pages: usize) -> ToolRow {
    ToolRow {
        text: page_text(page, pages),
        hit: Some(ToolHit::Page(page, pages)),
        color: DIM,
    }
}

fn wrap_tool_row(
    text: &str,
    width: usize,
    indent: usize,
    color: &'static str,
    rows: &mut Vec<ToolRow>,
) {
    let padding = " ".repeat(indent);
    let mut line = padding.clone();
    let mut used = indent;
    // Match streamed output before measuring rows; leave literal backslashes alone.
    let expanded;
    let text = if text.contains('\t') {
        expanded = text.replace('\t', "    ");
        &expanded
    } else {
        text
    };
    for cluster in text.graphemes(true) {
        let (glyph, cells) = glyph(cluster);
        if used + cells >= width && used > indent {
            rows.push(ToolRow {
                text: std::mem::replace(&mut line, padding.clone()),
                hit: None,
                color,
            });
            used = indent;
        }
        if used + cells < width {
            used += cells;
            line.push_str(&glyph);
        }
    }
    rows.push(ToolRow {
        text: line,
        hit: None,
        color,
    });
}

#[test]
fn tool_tabs_expand_before_wrapping_without_unescaping_source() {
    let mut rows = Vec::new();
    wrap_tool_row("658 \t\treturn", 80, 2, DIM, &mut rows);
    assert_eq!(rows[0].text, "  658         return");
    wrap_tool_row(r"C:\temp\new", 80, 2, DIM, &mut rows);
    assert_eq!(rows[1].text, r"  C:\temp\new");
    let page = file_page(std::iter::once("中\t文\r\n\t末".into()), 8, 3, 0);
    assert_eq!(page[0].text, "  中   ");
    assert_eq!(page[1].text, "   文");
    assert_eq!(page[2].text, "      ");
    assert!(matches!(page[3].hit, Some(ToolHit::Page(0, 2))));
    wrap_tool_row("\t\x1b[2J", 80, 2, DIM, &mut rows);
    assert_eq!(rows[2].text, r"      \u{1b}[2J");
}
