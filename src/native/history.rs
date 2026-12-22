//! A fresh, bounded recorder for each dispatch, including warm leases.
use super::{Agent, ToolEvent, ToolState, codex, stdio};
use crate::{ChangeKind, ToolKind, ToolOutcome, TurnDiff, TurnPart, TurnParts};
use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};

const MAX_ITEMS: usize = 256;
const MAX_TEXT: usize = 64 * 1024;
const MAX_PATHS: usize = 256;

type TitleSink = Arc<dyn Fn(&str, &str) + Send + Sync>;
type SummarySink = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone, Default)]
pub(super) struct Capture {
    data: Arc<Mutex<Record>>,
    summary: Option<SummarySink>,
    title: Option<TitleSink>,
}

#[derive(Default)]
struct Record {
    root: PathBuf,
    parts: TurnParts,
    tools: HashMap<String, usize>,
    last_summary: Option<(String, u64)>,
    bytes: usize,
    paths: usize,
    // Kept in memory only until settlement. Avoid parsing large diffs on the read loop.
    snapshot: Option<String>,
}

impl Agent {
    /// Receive a private, single-line ACP session title and native ID.
    /// An empty title denotes a clear. Keep this callback nonblocking.
    pub fn with_session_title(mut self, send: impl Fn(&str, &str) + Send + Sync + 'static) -> Self {
        self.callbacks.capture.get_or_insert_default().title = Some(Arc::new(send));
        self
    }

    /// Opt in to structured completed history, replacing the native detail handler.
    /// Only published summaries, tool categories, outcomes and relative paths are stored.
    pub fn with_history_parts(mut self) -> Self {
        self.callbacks.capture.get_or_insert_default();
        self
    }

    /// Deliver the same bounded public summary deltas live, separately from the reply.
    pub fn with_summary(mut self, send: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.callbacks.capture.get_or_insert_default().summary = Some(Arc::new(send));
        self
    }
}

impl Capture {
    pub(super) fn prepare(&self, root: &Path, sink: &mut Option<super::interaction::ToolSink>) {
        self.data.lock().unwrap().root = root.to_owned();
        let next = sink.take();
        let data = self.data.clone();
        *sink = Some(Arc::new(move |event| {
            data.lock().unwrap().tool(&event);
            if let Some(next) = &next {
                next(event);
            }
        }));
    }

    pub(super) fn take(&self) -> TurnParts {
        let mut record = std::mem::take(&mut *self.data.lock().unwrap());
        if let Some(diff) = record.snapshot {
            record.parts.files = file_headers(&record.root, &diff);
            if record.parts.files.is_none() {
                record.parts.truncated = true;
            }
        }
        record.parts
    }

    fn summary(&self, id: &str, index: u64, delta: &str) {
        let n = self.data.lock().unwrap().summary(id, index, delta);
        if n > 0
            && let Some(send) = &self.summary
        {
            send(&delta[..n]);
        }
    }

    pub(super) fn acp(
        services: stdio::ClientServices,
        current: impl Fn() -> Option<Self> + Send + Sync + Clone + 'static,
    ) -> stdio::ClientServices {
        let thoughts = current.clone();
        let titles = current.clone();
        services
            .on_session_title(move |id, title| {
                if let Some(sink) = titles().and_then(|s| s.title) {
                    sink(id, &super::controls::clean_title(title.unwrap_or_default()));
                }
            })
            .on_agent_thought(move |text| {
                if let Some(s) = thoughts() {
                    s.summary("", 0, text)
                }
            })
            .on_tool_diffs(move |snapshot| {
                if let Some(s) = current() {
                    let mut r = s.data.lock().unwrap();
                    r.replace(
                        &snapshot.tool_call_id.to_string(),
                        snapshot.diffs.iter().map(|d| {
                            (
                                &*d.path,
                                if d.old_text.is_none() {
                                    ChangeKind::Add
                                } else {
                                    ChangeKind::Edit
                                },
                            )
                        }),
                    );
                }
            })
    }

    pub(super) fn codex(&self, event: codex::TurnDetail<'_>) {
        match event.detail {
            codex::Detail::Summary {
                item_id,
                index,
                delta,
            } => self.summary(item_id, index, delta),
            codex::Detail::Diff { diff } => {
                let mut r = self.data.lock().unwrap();
                if diff.len() <= 2 * 1024 * 1024 {
                    r.snapshot = Some(diff.to_owned())
                } else {
                    r.snapshot = None;
                    r.parts.truncated = true;
                }
            }
            codex::Detail::FileChanges { item_id, changes } => {
                use codex::PatchKind;
                let mut r = self.data.lock().unwrap();
                r.replace(
                    item_id,
                    changes.into_iter().map(|c| {
                        (
                            Path::new(c.path),
                            match c.kind {
                                PatchKind::Add => ChangeKind::Add,
                                PatchKind::Delete => ChangeKind::Delete,
                                PatchKind::Update {
                                    move_path: Some(to),
                                } => ChangeKind::Move { to: to.to_owned() },
                                PatchKind::Update { move_path: None } => ChangeKind::Edit,
                            },
                        )
                    }),
                );
            }
            _ => {}
        }
    }
}

// Accept only unambiguous Git headers. A partial list is not a whole-turn snapshot.
// Never infer changes from hunk text, commands, or a later working-tree diff.
fn file_headers(root: &Path, diff: &str) -> Option<Vec<TurnDiff>> {
    if !diff.is_empty() && !diff.starts_with("diff --git ") {
        return None;
    }
    let mut files = Vec::new();
    let mut lines = diff.lines().peekable();
    while let Some(line) = lines.next() {
        if !line.starts_with("diff --git ") {
            continue;
        }
        let pair = line.strip_prefix("diff --git a/")?;
        let (left, right) = pair.split_once(" b/")?;
        if right.contains(" b/")
            || files.len() >= MAX_PATHS
            || left.starts_with('/')
            || right.starts_with('/')
        {
            return None;
        }
        let path = relative(root, Path::new(left))?;
        let new = relative(root, Path::new(right))?;
        let operation = lines.peek().copied().unwrap_or_default();
        let change = if path != new {
            if !operation.starts_with("similarity index ") {
                return None;
            }
            lines.next();
            if lines.next()?.strip_prefix("rename from ")? != left
                || lines.next()?.strip_prefix("rename to ")? != right
            {
                return None;
            }
            ChangeKind::Move { to: new }
        } else if operation.starts_with("new file mode ") {
            ChangeKind::Add
        } else if operation.starts_with("deleted file mode ") {
            ChangeKind::Delete
        } else {
            ChangeKind::Edit
        };
        files.push(TurnDiff { path, change });
    }
    (!files.is_empty() || diff.is_empty()).then_some(files)
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if text.len() > 1024 || text.chars().any(char::is_control) {
        return None;
    }
    // A Windows extended drive path and a DOS path can name the same root.
    // Never reinterpret an extended UNC or device path as a relative filename.
    fn drive_form(path: &Path) -> Option<&Path> {
        let Some(short) = path.to_str()?.strip_prefix(r"\\?\") else {
            return Some(path);
        };
        let short = Path::new(short);
        short.is_absolute().then_some(short)
    }
    let path = drive_form(path)?;
    let root = drive_form(root)?;
    let path = if path.is_absolute() {
        path.strip_prefix(root).ok()?
    } else {
        path
    };
    #[cfg(not(windows))]
    if path.to_str()?.contains('\\') {
        return None;
    }
    let text = path.to_str()?.replace('\\', "/");
    if text.starts_with('/') || text.contains(':') || text.split('/').any(|s| s == "..") {
        return None;
    }
    let mut parts = Vec::new();
    for c in Path::new(&text).components() {
        match c {
            Component::Normal(name) => parts.push(name.to_str()?),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

impl Record {
    fn summary(&mut self, id: &str, index: u64, delta: &str) -> usize {
        if delta.is_empty() {
            return 0;
        }
        let n = delta.floor_char_boundary((MAX_TEXT - self.bytes).min(delta.len()));
        if n < delta.len() {
            self.parts.truncated = true
        }
        if n == 0 {
            return 0;
        }
        if self
            .last_summary
            .as_ref()
            .is_none_or(|(key, i)| key != id || *i != index)
        {
            if id.len() > 512 || self.parts.items.len() >= MAX_ITEMS {
                self.parts.truncated = true;
                return 0;
            }
            self.last_summary = Some((id.into(), index));
            self.parts.items.push(TurnPart::Summary {
                text: String::new(),
            });
        }
        if let Some(TurnPart::Summary { text }) = self.parts.items.last_mut() {
            text.push_str(&delta[..n]);
            self.bytes += n;
        }
        n
    }

    fn slot(&mut self, id: &str) -> Option<usize> {
        if let Some(ix) = self.tools.get(id) {
            return Some(*ix);
        }
        if id.is_empty() || id.len() > 512 || self.parts.items.len() >= MAX_ITEMS {
            self.parts.truncated = true;
            return None;
        }
        self.last_summary = None;
        let ix = self.parts.items.len();
        self.tools.insert(id.into(), ix);
        self.parts.items.push(TurnPart::Tool {
            kind: ToolKind::Other,
            outcome: ToolOutcome::Unconfirmed,
            changes: Vec::new(),
        });
        Some(ix)
    }

    fn tool(&mut self, e: &ToolEvent) {
        let Some(ix) = self.slot(&e.id) else { return };
        let TurnPart::Tool {
            kind,
            outcome,
            changes,
        } = &mut self.parts.items[ix]
        else {
            return;
        };
        if let Some(k) = e.kind.as_deref() {
            *kind = match k {
                "Read" | "imageView" => ToolKind::Read,
                "Edit" | "Delete" | "Move" | "fileChange" => ToolKind::Edit,
                "Search" | "webSearch" => ToolKind::Search,
                "Execute" | "commandExecution" => ToolKind::Execute,
                "mcpToolCall" => ToolKind::Mcp,
                _ => ToolKind::Other,
            };
        }
        if e.kind.as_deref() == Some("Delete") {
            for file in changes {
                file.change = ChangeKind::Delete;
            }
        }
        if let Some(state) = e.state {
            *outcome = match state {
                ToolState::Completed => ToolOutcome::Completed,
                ToolState::Failed => ToolOutcome::Failed,
                ToolState::Running | ToolState::Unconfirmed => ToolOutcome::Unconfirmed,
            }
        }
    }

    fn replace<'a>(&mut self, id: &str, files: impl Iterator<Item = (&'a Path, ChangeKind)>) {
        let Some(ix) = self.slot(id) else { return };
        let TurnPart::Tool { changes, .. } = &mut self.parts.items[ix] else {
            return;
        };
        self.paths -= changes.len();
        changes.clear();
        for (file, mut change) in files.take(MAX_PATHS + 1) {
            if self.paths >= MAX_PATHS {
                self.parts.truncated = true;
                break;
            }
            let Some(path) = relative(&self.root, file) else {
                self.parts.truncated = true;
                continue;
            };
            if let ChangeKind::Move { to } = &mut change {
                let Some(destination) = relative(&self.root, Path::new(to)) else {
                    self.parts.truncated = true;
                    continue;
                };
                *to = destination;
            }
            changes.push(TurnDiff { path, change });
            self.paths += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths_require_a_complete_in_scope_snapshot_and_last_update_wins() {
        let root = std::env::current_dir().unwrap();
        assert_eq!(
            relative(&root, &root.join("src").join("a.rs")).as_deref(),
            Some("src/a.rs")
        );
        for p in [
            "../secret",
            "a/../../outside",
            "..\\outside",
            "/outside",
            "C:\\secret",
            "name:stream",
            "a\nb",
        ] {
            assert_eq!(relative(&root, Path::new(p)), None, "{p}");
        }
        let diff = "diff --git a/old b/new\nsimilarity index 100%\nrename from old\nrename to new\ndiff --git a/add b/add\nnew file mode 100644\n+diff --git a/fake b/fake\ndiff --git a/del b/del\ndeleted file mode 100644\n";
        let files = file_headers(&root, diff).unwrap();
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].change, ChangeKind::Move { to: "new".into() });
        assert_eq!(files[1].change, ChangeKind::Add);
        assert_eq!(files[2].change, ChangeKind::Delete);
        assert!(
            file_headers(&root, &format!("{diff}diff --git a/../other b/../other\n")).is_none()
        );
        let mut r = Record {
            root,
            ..Default::default()
        };
        r.replace("edit", std::iter::once((Path::new("a"), ChangeKind::Add)));
        r.replace("edit", std::iter::empty());
        assert!(
            matches!(&r.parts.items[0],TurnPart::Tool{changes,outcome:ToolOutcome::Unconfirmed,..} if changes.is_empty())
        );
        r.summary("s", 0, &"测".repeat(MAX_TEXT));
        assert!(r.parts.truncated && r.bytes <= MAX_TEXT);
    }
}
