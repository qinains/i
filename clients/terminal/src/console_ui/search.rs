use super::*;
pub(super) type Results = Vec<(String, String)>;

fn results(source: &str, query: &str) -> Results {
    let Ok(data) = i_services::public_search(source, query) else {
        return vec![(
            "Search failed. Check source, network and /proxy search.".into(),
            String::new(),
        )];
    };
    let mut rows = Vec::new();
    for item in data["results"].as_array().into_iter().flatten() {
        let Some(url) = item["url"].as_str().and_then(|s| url::Url::parse(s).ok()) else {
            continue;
        };
        let Some(host) = url.host_str() else { continue };
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            continue;
        }
        let label = format!(
            "{host} · {} · {}",
            item["title"].as_str().unwrap_or(""),
            item["snippet"].as_str().unwrap_or("")
        );
        rows.push((
            label.graphemes(true).map(|g| glyph(g).0).collect(),
            url.to_string(),
        ));
    }
    if rows.is_empty() {
        rows.push(("No results".into(), String::new()));
    }
    rows
}

impl Ui {
    pub(super) fn link_at(&self, row: usize, column: usize) -> Option<Arc<str>> {
        self.tools
            .search_rows
            .iter()
            .find(|(r, w, _)| row == *r && column <= *w)
            .map(|(_, _, url)| url.clone())
            .or_else(|| self.history.as_ref()?.link_at(row, column))
    }
    pub(super) fn search_public(&mut self) -> io::Result<()> {
        if self.editor.approval_pending
            || !self.images.is_empty()
            || self.local_shell.is_some()
            || !matches!(
                self.picker_kind(),
                None | Some(PickerKind::Search | PickerKind::Inspect)
            )
        {
            return self.note("[search not sent; finish the active prompt or remove attachments]");
        }
        if self.search.is_some() {
            return Ok(());
        }
        let line = self.editor.submit_with_images(&[]).0;
        let rest = line.trim().strip_prefix("/search").unwrap_or("").trim();
        let (source, query) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if !matches!(
            source,
            "github" | "wikipedia" | "wikipedia-zh" | "configured"
        ) || query.trim().is_empty()
            || query.contains(['\n', '\r'])
        {
            self.close_picker()?;
            return self.inspect("Search","/search github QUERY\n/search wikipedia QUERY\n/search wikipedia-zh QUERY\n/search configured QUERY\n/proxy search PORT");
        }
        let (tx, rx) = mpsc::channel();
        let wake = self.wake.clone();
        let (source, query) = (source.to_owned(), query.to_owned());
        thread::Builder::new()
            .name("i-search".into())
            .spawn(move || {
                let _ = tx.send(results(&source, &query));
                wake.signal();
            })?;
        self.search = Some(rx);
        self.open_picker(
            PickerKind::Search,
            vec![("Searching...".into(), String::new())],
            0,
        )
    }
    pub(super) fn poll_search(&mut self) -> io::Result<()> {
        let Some(search) = &self.search else {
            return Ok(());
        };
        let results = match search.try_recv() {
            Ok(rows) => rows,
            Err(mpsc::TryRecvError::Empty) => return Ok(()),
            Err(_) => vec![("Search worker stopped".into(), String::new())],
        };
        self.search = None;
        if self.picker_kind() == Some(PickerKind::Search) {
            self.open_picker(PickerKind::Search, results, 0)?;
        }
        Ok(())
    }
}
