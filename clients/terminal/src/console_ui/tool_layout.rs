use super::*;

impl ToolPanel {
    pub(super) fn group_label(&self, open: bool) -> Option<String> {
        let mut items = self.log.list_since(self.previous_turn);
        let retained = items.len();
        let (_, _, latest) = items.next()?;
        let count = if self.archived {
            retained
        } else {
            self.log.last_number().saturating_sub(self.previous_turn)
        };
        let suffix = if retained < count {
            format!(" (last {retained})")
        } else {
            String::new()
        };
        Some(format!(
            "  {} {} {}tool {}{suffix} · {}{}",
            if open { "▼" } else { "▸" },
            count,
            if self.archived { "saved " } else { "" },
            if count == 1 { "call" } else { "calls" },
            if !self.mouse_mode.enabled(true) {
                "Esc for mouse · "
            } else {
                ""
            },
            self.log
                .input_note
                .as_ref()
                .map_or(latest, |(label, _)| format!("↳ {label}"))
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
        if let Some(id) = self.selected
            && let Some(offset) = self.log.last_number().checked_sub(id)
            && offset < items.len()
            && let Some(details) = self.log.details(id, false)
        {
            let (_, step, label) = items.nth(offset).unwrap();
            let step_label = if step > 0 {
                format!("Step {step} · ")
            } else {
                String::new()
            };
            let label = if details.starts_with(&format!("#{id} shell\n")) {
                label
                    .split_once(" · ")
                    .map_or(label.as_str(), |(name, _)| name)
                    .to_owned()
            } else {
                label
            };
            rows.push(ToolRow {
                text: format!("    ▼ {step_label}{label}"),
                hit: Some(ToolHit::Item(id)),
                color: DIM,
            });
            let mut rendered = Vec::new();
            let mut changes = false;
            let mut command = false;
            for text in details.lines().skip(1) {
                if text == "  Shell command:" && width >= 25 {
                    let action = match self.copy_status.filter(|(n, _)| *n == id) {
                        Some((_, true)) => "Copied",
                        Some(_) => "Failed",
                        None => "Copy",
                    };
                    rendered.push(ToolRow {
                        text: format!("    Shell command: [{action}]"),
                        hit: Some(ToolHit::CopyShell(id)),
                        color: "",
                    });
                    command = true;
                    changes = false;
                    continue;
                }
                if text.starts_with("  Changes:") {
                    changes = true;
                } else if matches!(text, "  Arguments:" | "  Result:" | "  Shell command:")
                    || text.starts_with("  Duration:")
                {
                    changes = false;
                    command = text == "  Shell command:";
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
            let pages = items.len().div_ceil(per_page);
            let page = self.list_page.min(pages - 1);
            rows.extend(
                items
                    .rev()
                    .skip(page * per_page)
                    .take(per_page)
                    .map(|(id, _, label)| ToolRow {
                        text: format!("    ▸ {label}"),
                        hit: Some(ToolHit::Item(id)),
                        color: DIM,
                    }),
            );
            if page + 1 == pages
                && let Some((label, preview)) = &self.log.input_note
            {
                rows.push(ToolRow {
                    text: format!("    ↳ {label}: {preview}"),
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

fn page_row(page: usize, pages: usize) -> ToolRow {
    ToolRow {
        text: format!("    < Prev | Next >  {}/{pages}", page + 1),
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
