use super::*;

impl ToolPanel {
    pub(super) fn hit(&mut self, hit: ToolHit, column: usize) {
        self.manual = true;
        match hit {
            ToolHit::CopyShell(id) => {
                if let Some(command) = self.log.command(id) {
                    self.copy_status =
                        Some((id, crate::clipboard::write_markdown(&command).is_ok()));
                }
            }
            ToolHit::Group => {
                self.selected_file = None;
                self.open = !self.open;
                if self.open {
                    self.list_page = usize::MAX;
                    self.selected = None;
                }
            }
            ToolHit::File(id, index) => {
                self.selected = Some(id);
                self.selected_file = Some((id, index));
                self.detail_page = 0;
            }
            ToolHit::Item(id) => {
                self.selected_file = None;
                self.copy_status = None;
                self.selected = (self.selected != Some(id)).then_some(id);
                self.detail_page = if self.log.live_shell(id) {
                    usize::MAX
                } else {
                    0
                };
            }
            ToolHit::Page(current, pages) => {
                let divider =
                    7 + unicode_width::UnicodeWidthStr::width(crate::labels::DIFF[0].as_str());
                self.scroll(current, pages, if column <= divider { -1 } else { 1 });
            }
        }
    }
    pub(super) fn scroll(&mut self, current: usize, pages: usize, delta: i8) {
        self.manual = true;
        let page = if self.selected.is_some() {
            &mut self.detail_page
        } else {
            &mut self.list_page
        };
        *page = current
            .saturating_add_signed(isize::from(delta))
            .min(pages.saturating_sub(1));
    }
}

impl Ui {
    pub fn active_step(&self) -> u64 {
        self.tools.current_step
    }
    pub fn mark_tool_input(&mut self, text: &str, queued: bool) -> io::Result<()> {
        let last = self.tools.log.last_number();
        let count = last.saturating_sub(self.tools.previous_turn);
        if count == 0 || self.mode.is_none() && self.history.is_none() {
            return Ok(());
        }
        self.clear()?;
        let labels = &*crate::labels::UI;
        let label = if queued {
            &labels.queued_input
        } else {
            &labels.user_input
        };
        let title = crate::console_tools::group_title(count, false);
        if let Some(id) = self.live_tool_group.take()
            && let Some(history) = &mut self.history
        {
            let mut log = self.tools.log.snapshot_since(self.tools.previous_turn);
            let mut preview = String::new();
            for (index, part) in text.trim().graphemes(true).enumerate() {
                if preview.len() + part.len() > 240 || index >= 60 {
                    preview.push('…');
                    break;
                }
                if part.contains(char::is_control) {
                    preview.push(' ');
                } else {
                    preview.push_str(part);
                }
            }
            log.input_note = Some((label, preview));
            history.update_group(id, format!("  ▸ {title} · ↳ {label}"));
            history.remember_group(id, log);
        } else {
            self.text(&format!("  {title} · ↳ {label}\n"))?;
        }
        // Split the display only: keep step numbering and pending calls intact.
        self.reset_group_view();
        self.draw()
    }

    pub fn show_tool_views(&mut self, views: crate::console_tools::ToolViews) -> io::Result<()> {
        self.tools.log.skip_evicted(views.skipped);
        self.tools.folds += views.folds;
        self.tool_events(views.into_events())
    }

    pub fn tool_events(&mut self, events: VecDeque<serde_json::Value>) -> io::Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        // Keep recording and forwarding events; focus-in draws the latest state.
        let redraw = !self.unfocused && events.iter().any(|e| e["type"] != "lifecycle");
        if redraw {
            self.clear()?;
        }
        let mut changes_updated = false;
        for mut event in events {
            if event["type"] == "reasoning_summary" {
                if let Some(text) = event["text"].as_str()
                    && let Some(history) = &mut self.history
                {
                    let body: String = text
                        .chars()
                        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                        .collect();
                    history.push_paste(&crate::labels::WORK[0], &body, self.markdown);
                }
                continue;
            }
            // Partial local stdout is not a Share event or part of saved history.
            if event["type"] == "shell_preview" {
                self.tools.log.apply(event);
                continue;
            }
            if event["type"] == "tool" {
                event["step"] = serde_json::Value::from(self.tools.current_step);
            }
            #[cfg(unix)]
            if let Some(host) = self.publisher.upgrade()
                && let Ok(mut state) = host.lock()
            {
                let mut tool = event.clone();
                // Inferred shell snapshots are for the local owner only.
                if tool["name"] == "shell" && tool["display"]["diff"].is_object() {
                    tool["display"]["diff"] = serde_json::Value::Null;
                }
                let _ = state.emit(crate::share::HostEvent::Tool { tool });
            }
            let automatic = !self.tools.manual
                && self.tools.selection.is_none()
                && self.tools.press.is_none()
                && self.saved_tools.is_none()
                && self.picker.is_none()
                && !self.history.as_ref().is_some_and(History::is_scrolled);
            match event["type"].as_str() {
                Some("lifecycle") if event["phase"] == "context.folded" => self.tools.folds += 1,
                Some("lifecycle") => continue,
                Some("step") => {
                    if let Some(step) = event["step"].as_u64() {
                        // Steps label individual calls, not transcript boundaries.
                        self.tools.current_step = step;
                    }
                }
                Some("tool") => {
                    let editing = event["name"] == "edit";
                    let progress = if automatic
                        && !matches!(event["name"].as_str(), Some("ask_user" | "ask_user_async"))
                    {
                        self.history
                            .as_mut()
                            .and_then(|h| h.mark_progress(self.tools.log.last_number() + 1))
                    } else {
                        None
                    };
                    let reveal = automatic
                        && !self.tools.open
                        && event["name"] == "shell"
                        && event["arguments"]
                            .as_str()
                            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                            .is_some_and(|args| {
                                args["command"].is_string()
                                    && args["description"]
                                        .as_str()
                                        .is_none_or(|d| d.trim().is_empty())
                            });
                    if self.live_tool_group.is_none() && self.history.is_some() {
                        self.finish_tail()?;
                        self.live_tool_group = self.history.as_mut().map(History::new_group);
                    }
                    self.tools.log.apply(event);
                    if let Some(text) = progress {
                        self.tools.log.attach_progress(text);
                    }
                    if automatic && editing {
                        self.tools.open = true;
                        self.tools.selected = Some(self.tools.log.last_number());
                        self.tools.detail_page = 0;
                    } else if reveal {
                        self.tools.open = true;
                        self.tools.auto_shell = Some(self.tools.log.last_number());
                        self.tools.selected = self.tools.auto_shell;
                        self.tools.detail_page = usize::MAX;
                    }
                }
                Some("tool_result") => {
                    let diff = event["display"]["diff"].is_object();
                    let number = self.tools.log.pending_number(&event["id"]);
                    if diff && let Some(n) = number {
                        self.turn_changes.record(n, &event["display"]["diff"]);
                        changes_updated = true;
                    }
                    self.tools.log.apply(event);
                    if automatic
                        && diff
                        && let Some(number) = number.filter(|id| *id > self.tools.previous_turn)
                    {
                        self.tools.open = true;
                        self.tools.selected = Some(number);
                        self.tools.detail_page = 0;
                    }
                    if let Some(id) = self.tools.auto_shell
                        && self.tools.log.settled_success(id)
                    {
                        self.tools.auto_shell = None;
                        if automatic && !diff && self.tools.selected == Some(id) {
                            self.tools.open = false;
                            self.tools.selected = None;
                        }
                    }
                    if automatic
                        && !self.tools.open
                        && let Some(number) = self
                            .tools
                            .log
                            .latest_failed()
                            .filter(|n| *n > self.tools.previous_turn)
                    {
                        self.tools.open = true;
                        self.tools.selected = Some(number);
                        self.tools.detail_page = usize::MAX;
                    }
                }
                _ => {
                    self.tools.log.apply(event);
                }
            }
        }
        if changes_updated {
            self.publish_changes()?;
        }
        if redraw { self.draw() } else { Ok(()) }
    }
    pub fn tool_log(&self) -> &ToolLog {
        &self.tools.log
    }

    pub fn open_saved_tools(&mut self, group: usize) -> io::Result<bool> {
        let Some(log) = self
            .history
            .as_ref()
            .and_then(|history| history.group_log(group))
            .or_else(|| self.inline_saved.as_ref()?.group_log(group))
        else {
            return Ok(false);
        };
        let Ok(log) = log else {
            self.note("[Saved tool details unavailable. Resume to refresh.]")?;
            return Ok(true);
        };
        self.open_tool_panel(group, log)
    }

    pub(super) fn toggle_inline_changes(&mut self) -> io::Result<()> {
        if self
            .saved_tools
            .as_ref()
            .is_some_and(|(_, p)| p.log.changes_only)
        {
            self.close_saved_tools()?;
        } else if let Some((_, log)) = &self.inline_changes {
            self.open_tool_panel(0, log.clone())?;
        }
        Ok(())
    }

    fn open_tool_panel(&mut self, group: usize, log: ToolLog) -> io::Result<bool> {
        let mut panel = ToolPanel {
            log,
            open: true,
            archived: true,
            list_page: usize::MAX,
            ..ToolPanel::default()
        };
        if panel.log.changes_only {
            panel.list_page = 0;
            if let [(id, index, _)] = panel.log.file_entries_since(0).as_slice() {
                panel.hit(ToolHit::File(*id, *index), 0);
            }
        }
        self.clear()?;
        if let Some(history) = &mut self.history {
            self.tools.open = false;
            history.focus_group(group);
        }
        self.saved_tools = Some((group, panel));
        self.draw()?;
        Ok(true)
    }

    pub fn close_saved_tools(&mut self) -> io::Result<bool> {
        let Some((id, _)) = self.saved_tools.take() else {
            return Ok(false);
        };
        if let Some(history) = &mut self.history {
            history.pin_visible_group(id);
        }
        self.clear()?;
        self.draw()?;
        Ok(true)
    }

    pub(super) fn displayed_tools(&mut self) -> &mut ToolPanel {
        self.saved_tools
            .as_mut()
            .map_or(&mut self.tools, |(_, panel)| panel)
    }
    pub fn interrupt_tools(&mut self) {
        self.tools.log.interrupt_pending();
    }
    pub fn reset_tools(&mut self) -> io::Result<()> {
        self.clear()?;
        self.archive_turn_end()?;
        self.archive_live_group();
        self.tools.log = ToolLog::default();
        self.reset_tool_view();
        self.draw()
    }
    pub fn begin_tool_turn(&mut self) -> io::Result<()> {
        self.clear()?;
        self.archive_turn_end()?;
        self.reset_tool_view();
        self.draw()
    }
    pub fn finish_tool_turn(&mut self) -> io::Result<()> {
        if self.mode.is_none() && self.history.is_none() {
            return self.note("[Turn finished]");
        }
        self.clear()?;
        self.task_finished = true;
        if !self.tools.manual
            && self.tools.selection.is_none()
            && self.tools.press.is_none()
            && self.saved_tools.is_none()
            && let Some(history) = &mut self.history
            && !history.is_scrolled()
        {
            let last = self.tools.log.last_number();
            let retained = self.tools.log.list_since(self.tools.previous_turn).len();
            history.fold_progress(last + 1 - retained, last);
            // A successful shell already closed on its result. Leave the last
            // edit visible even if the answer and diff arrive in one draw.
        }
        self.finish_tool_changes()
    }

    pub fn finish_tool_changes(&mut self) -> io::Result<()> {
        self.publish_changes()?;
        self.turn_changes = Default::default();
        self.live_changes_group = None;
        self.draw()
    }

    fn publish_changes(&mut self) -> io::Result<()> {
        let Some(log) = self.turn_changes.snapshot() else {
            return Ok(());
        };
        let title = log.changes_title(false);
        if self.history.is_some() && self.live_changes_group.is_none() {
            self.finish_tail()?;
        }
        // File indices can shift when a later call adds an earlier path.
        if let Some((id, panel)) = &mut self.saved_tools
            && panel.log.changes_only
            && *id == self.live_changes_group.unwrap_or(0)
        {
            if let Some(selected) = panel.selected_file {
                panel.selected_file = log.remap_file(&panel.log, selected);
                panel.selected = panel.selected_file.map(|(n, _)| n);
            }
            panel.log = log.clone();
        }
        if let Some(history) = &mut self.history {
            let group = *self
                .live_changes_group
                .get_or_insert_with(|| history.new_group());
            history.update_group(group, title);
            history.remember_group(group, log);
        } else {
            self.inline_changes = Some((title, log));
        }
        Ok(())
    }
    pub(super) fn archive_turn_end(&mut self) -> io::Result<()> {
        if std::mem::take(&mut self.task_finished) {
            self.finish_tail()?;
            let count = self
                .tools
                .log
                .last_number()
                .saturating_sub(self.tools.previous_turn);
            if count > 0 && self.live_tool_group.is_none() {
                let title = crate::console_tools::group_title(count, false);
                self.text(&format!("  {title}\n"))?;
            }
            self.text(&format!("[{}]\n", crate::labels::WORK[4]))?;
        }
        Ok(())
    }
    pub(super) fn reset_tool_view(&mut self) {
        self.live_changes_group = None;
        self.inline_changes = None;
        self.inline_changes_hit = None;
        self.turn_changes = Default::default();
        self.archive_live_group();
        self.saved_tools = None;
        self.tools.current_step = 0;
        self.tools.awaiting = None;
        self.reset_group_view();
    }

    fn reset_group_view(&mut self) {
        if let Some(history) = &mut self.history {
            history.discard_progress_marker();
        }
        self.tools.manual = false;
        self.tools.auto_shell = None;
        self.tools.folds = 0;
        self.tools.previous_turn = self.tools.log.last_number();
        self.tools.copy_status = None;
        self.tools.open = false;
        self.tools.selected = None;
        self.tools.list_page = 0;
        self.tools.detail_page = 0;
    }

    pub(super) fn archive_live_group(&mut self) {
        if let Some(id) = self.live_tool_group.take()
            && let Some(history) = &mut self.history
        {
            if let Some(label) = self.tools.group_label(false) {
                history.update_group(id, label);
            }
            history.remember_group(id, self.tools.log.snapshot_since(self.tools.previous_turn));
        }
    }
}

#[cfg(all(test, unix))]
#[test]
fn tool_publication_withholds_previews_and_shell_diffs_but_keeps_local_changes()
-> anyhow::Result<()> {
    use i_session::share::{Access, Events, HostEvent, Request, Response, local::LocalHost};
    use serde_json::json;
    let dir = tempfile::tempdir()?;
    let host = LocalHost::bind(&dir.path().join("share"))?;
    let cursor = host.state()?.cursor();
    let mut ui = tests::decoder();
    ui.publisher = host.publisher();
    ui.history = Some(History::new(100));
    ui.unfocused = true;
    ui.tool_events([
        json!({"type":"step","step":3}),
        json!({"type":"tool","name":"shell","id":"s","arguments":"{}"}),
        json!({"type":"shell_preview","delta":"local stdout"}),
        json!({"type":"reasoning_summary","text":"local summary\u{1b}"}),
        json!({"type":"tool_result","name":"shell","id":"s","display":{"diff":{"path":"local.txt","added":2,"removed":0}}}),
    ].into())?;
    assert_eq!(ui.active_step(), 3);
    assert!(ui.tool_log().changes_since(0).contains("local.txt +2 -0"));
    let Response::Events {
        page: Events::Page { events, .. },
    } = host
        .session()
        .dispatch(Access::Owner, Request::Events { cursor })?
    else {
        anyhow::bail!("missing share events")
    };
    let payloads = events
        .iter()
        .map(|event| {
            let HostEvent::Tool { tool } = event.payload.as_ref() else {
                panic!("unexpected event")
            };
            tool
        })
        .collect::<Vec<_>>();
    assert_eq!(payloads.len(), 3);
    assert_eq!(payloads[1]["step"], 3);
    assert_eq!(payloads[2]["type"], "tool_result");
    assert!(payloads[2]["display"]["diff"].is_null());
    assert!(!serde_json::to_string(&payloads)?.contains("local"));
    Ok(())
}

#[test]
fn overflowing_tool_views_preserve_steps_and_match_reversed_results() -> io::Result<()> {
    use crate::console_tools::{LIMIT, ToolViews};
    use serde_json::json;
    let mut ui = tests::decoder();
    let mut views = ToolViews::default();
    let total = LIMIT * 3;
    for id in 1..=total {
        views.push(json!({"type":"step","step":id}));
        views.push(json!({"type":"tool","name":"shell","id":id,"arguments":"{}"}));
        assert!(views.frames.len() <= LIMIT * 2);
    }
    for id in (1..=total).rev() {
        views.push(
            json!({"type":"tool_result","id":id,"display":{"output":format!("reply-{id}!")}}),
        );
        assert!(views.frames.len() <= LIMIT * 2);
    }
    // Late results and trailing metadata must not displace any retained pair.
    views.push(json!({"type":"lifecycle","phase":"context.folded"}));
    views.push(json!({"type":"step","step":501}));
    views.push(json!({"type":"step","step":502}));
    ui.show_tool_views(views)?;
    assert_eq!(ui.active_step(), 502);
    assert_eq!(ui.tools.folds, 1);
    assert!(
        ui.tools
            .group_label(false)
            .unwrap()
            .contains(&crate::console_tools::group_title(total, false))
    );
    let log = ui.tool_log();
    assert_eq!(log.last_number(), total);
    assert_eq!(log.list_since(0).len(), LIMIT);
    for (number, step, _) in log.list_since(0) {
        assert_eq!(step, number as u64);
        assert!(
            log.details(number, false)
                .unwrap()
                .contains(&format!("reply-{number}!"))
        );
    }
    Ok(())
}

#[test]
fn overflowing_shell_previews_do_not_hide_the_final_result_or_the_next_step() -> io::Result<()> {
    use crate::console_tools::{LIMIT, ToolViews};
    use serde_json::json;
    let mut ui = tests::decoder();
    let mut views = ToolViews::default();
    views.push(json!({"type":"step","step":9}));
    views.push(json!({"type":"tool","name":"shell","id":"a","arguments":"{}"}));
    for _ in 0..500 {
        views.push(json!({"type":"shell_preview","delta":"still running"}));
    }
    views.push(json!({"type":"tool_result","id":"a","text":"ERROR: denied"}));
    views.push(json!({"type":"step","step":10}));
    views.push(json!({"type":"tool","name":"read","id":"b"}));
    assert_eq!(views.frames.len(), LIMIT * 2);
    ui.show_tool_views(views)?;
    let log = ui.tool_log();
    assert_eq!(log.last_number(), 2);
    assert_eq!(log.pending_number(&json!("a")), None);
    let failed = log.list_since(0).next_back().unwrap();
    assert_eq!(failed.0, 1);
    assert!(
        failed
            .2
            .contains(&format!("[{}]", crate::labels::UI.failed))
    );
    let details = log.details(1, false).unwrap();
    assert!(details.contains("denied") && !details.contains("still running"));
    assert_eq!(log.pending_number(&json!("b")), Some(2));
    assert_eq!(
        log.list_since(0)
            .map(|(_, step, _)| step)
            .collect::<Vec<_>>(),
        [10, 9]
    );
    Ok(())
}

#[test]
fn interrupted_group_remains_settled_when_a_stale_diff_arrives_during_review() -> io::Result<()> {
    use serde_json::json;
    let mut ui = tests::decoder();
    ui.history = Some(History::new(80));
    ui.tool_events(
        [
            json!({"type":"lifecycle","phase":"context.folded"}),
            json!({"type":"tool","name":"shell","id":"s","arguments":"{}"}),
        ]
        .into(),
    )?;
    assert_eq!(ui.tools.folds, 1);
    let group = ui.live_tool_group.unwrap();
    ui.mark_tool_input(&"x".repeat(62), true)?;
    ui.interrupt_tools();
    assert!(ui.open_saved_tools(group)?);
    ui.tool_events(
        [
            json!({"type":"tool_result","id":"s","display":{"diff":{"path":"stale"}}}),
            json!({"type":"tool","name":"read","id":"r"}),
            json!({"type":"tool_result","id":"r","text":"ERROR: unavailable"}),
        ]
        .into(),
    )?;
    let panel = ui.displayed_tools();
    assert!(panel.archived);
    assert_eq!(
        panel.log.input_note.as_ref().unwrap().1,
        format!("{}…", "x".repeat(60))
    );
    assert!(!panel.log.settled_success(1));
    assert!(panel.log.changes_since(0).is_empty());
    panel.hit(ToolHit::Page(1, 3), 1);
    assert_eq!(panel.list_page, 0);
    panel.hit(ToolHit::Item(1), 1);
    panel.hit(ToolHit::Page(1, 3), 100);
    assert_eq!((panel.list_page, panel.detail_page), (0, 2));
    assert!(ui.turn_changes.snapshot().is_none());
    assert!(ui.close_saved_tools()?);
    assert!(!ui.close_saved_tools()?);
    assert!(!ui.open_saved_tools(999)?);
    ui.tool_events(
        [
            json!({"type":"tool","name":"read","id":"new"}),
            json!({"type":"tool_result","id":"new","text":"ERROR: missing"}),
        ]
        .into(),
    )?;
    assert!(ui.tools.open);
    assert_eq!(ui.tools.selected, Some(3));
    ui.reset_tools()?;
    assert_eq!(ui.tool_log().last_number(), 0);
    assert!(!ui.tools.open);
    Ok(())
}
