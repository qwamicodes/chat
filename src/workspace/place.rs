//! Opening where things were left: the project on show, each project's
//! thread and tabs, and the panels, kept in settings as they change and
//! brought back at start.
use super::*;
use crate::settings::{LastPlace, LastTab, LastView};

fn side_name(side: Side) -> &'static str {
    match side {
        Side::Context => "context",
        Side::Changes => "changes",
        Side::Files => "files",
        Side::Prs => "prs",
    }
}

fn side_from(name: &str) -> Option<Side> {
    Side::ALL.into_iter().find(|s| side_name(*s) == name)
}

/// A tab as kept; the chat and tabs not worth keeping give none.
fn keep(kind: &TabKind) -> Option<LastTab> {
    Some(match kind {
        TabKind::File(path) => LastTab::File { path: path.clone() },
        TabKind::Diff(path) => LastTab::Diff { path: path.clone() },
        TabKind::GitDiff(path, staged) => LastTab::GitDiff { path: path.clone(), staged: *staged },
        TabKind::Terminal(cwd) => LastTab::Terminal { cwd: cwd.clone() },
        TabKind::Commits(root) => LastTab::Commits { root: root.clone() },
        TabKind::Divide(root) => LastTab::Divide { root: root.clone() },
        TabKind::TurnDiff { root, start, end, path } => {
            LastTab::TurnDiff { root: root.clone(), start: start.clone(), end: end.clone(), path: path.clone() }
        }
        TabKind::Plan => LastTab::Plan,
        TabKind::Chat | TabKind::ServerLog(..) | TabKind::GitOutput(_) | TabKind::Browser(_) | TabKind::CommitMessage | TabKind::CommitDiff(..) | TabKind::Subagent(_) | TabKind::Thread(_) | TabKind::Search => return None,
    })
}

/// A kept tab back as one, if what it shows is still there.
fn reopen(tab: &LastTab) -> Option<TabKind> {
    Some(match tab {
        LastTab::File { path } => TabKind::File(path.clone()).filter_exists(path)?,
        LastTab::Diff { path } => TabKind::Diff(path.clone()),
        LastTab::GitDiff { path, staged } => TabKind::GitDiff(path.clone(), *staged),
        LastTab::Terminal { cwd } => TabKind::Terminal(cwd.clone()).filter_exists(cwd)?,
        LastTab::Commits { root } => TabKind::Commits(root.clone()).filter_exists(root)?,
        LastTab::Divide { root } => TabKind::Divide(root.clone()).filter_exists(root)?,
        LastTab::Plan => TabKind::Plan,
        LastTab::TurnDiff { root, start, end, path } => {
            TabKind::TurnDiff { root: root.clone(), start: start.clone(), end: end.clone(), path: path.clone() }.filter_exists(root)?
        }
    })
}

trait FilterExists: Sized {
    fn filter_exists(self, path: &Path) -> Option<Self>;
}
impl FilterExists for TabKind {
    fn filter_exists(self, path: &Path) -> Option<Self> {
        path.exists().then_some(self)
    }
}

impl Workspace {
    /// Note where things are now, in settings, so the next start opens here.
    pub(super) fn remember_place(&mut self) {
        let view = |tabs: &[Tab], active: usize, thread: Option<i64>| {
            let mut kept = Vec::new();
            let mut shown = 0;
            for (i, tab) in tabs.iter().enumerate() {
                if let Some(tab) = keep(&tab.kind) {
                    kept.push(tab);
                    if i == active {
                        shown = kept.len();
                    }
                }
            }
            LastView { thread, tabs: kept, active: shown }
        };
        let stored = |project: usize, id: Option<usize>| {
            let id = id?;
            self.projects.get(project)?.threads.iter().find(|t| t.id == id)?.stored
        };
        let mut views = std::collections::BTreeMap::new();
        // Views are kept by project id; the store's threads, by project index.
        for (&id, v) in &self.views {
            if let Some(p) = self.projects.iter().position(|project| project.id == id) {
                views.insert(self.projects[p].key(), view(&v.tabs, v.active, stored(p, v.thread)));
            }
        }
        let current = self.current_thread().map(|t| t.id);
        views.insert(self.current_project().key(), view(&self.tabs, self.active, stored(self.project, current)));
        let last = LastPlace {
            project: self.current_project().key(),
            side: side_name(self.side).into(),
            side_open: self.side_open,
            threads_open: self.threads_open,
            views,
        };
        // Written only when something changed, as it's called on every switch.
        let before = self.settings.last.as_ref().map(|l| serde_json::to_string(l).unwrap_or_default());
        if before.as_deref() != Some(serde_json::to_string(&last).unwrap_or_default().as_str()) {
            self.settings.last = Some(last);
            let _ = self.settings.save();
        }
    }

    /// Open where things were left, if the settings say. False when they
    /// don't, for the usual start.
    pub(super) fn restore_place(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(last) = self.settings.last.clone() else { return false };
        let Some(project) = self.projects.iter().position(|p| p.key() == last.project) else { return false };
        self.side = side_from(&last.side).unwrap_or(self.side);
        self.side_open = last.side_open;
        self.threads_open = last.threads_open;
        let thread_id = |s: &Self, p: usize, view: &LastView| {
            let stored = view.thread?;
            s.projects[p].threads.iter().find(|t| t.stored == Some(stored)).map(|t| t.id)
        };
        // Other projects: their tabs wait, and open when the project is shown.
        for (p, other) in self.projects.iter().enumerate() {
            if p == project {
                continue;
            }
            let Some(view) = last.views.get(&other.key()) else { continue };
            let mut tabs = vec![Tab { id: self.next_tab, kind: TabKind::Chat, pinned: false }];
            self.next_tab += 1;
            let mut active = 0;
            for (i, tab) in view.tabs.iter().enumerate() {
                if let Some(kind) = reopen(tab) {
                    tabs.push(Tab { id: self.next_tab, kind, pinned: false });
                    self.next_tab += 1;
                    if view.active == i + 1 {
                        active = tabs.len() - 1;
                    }
                }
            }
            let thread = thread_id(self, p, view);
            let id = self.projects[p].id;
            self.views.insert(id, ProjectView { tabs, active, expanded: HashSet::new(), terminals: Terminals::new(), thread, git_repo: None });
        }
        // The project on show: its thread, then its tabs, as they were.
        self.project = project;
        let view = last.views.get(&last.project).cloned().unwrap_or_default();
        match thread_id(self, project, &view).and_then(|id| self.current_project().threads.iter().position(|t| t.id == id)) {
            Some(at) => self.select_thread(at, cx),
            None if self.current_project().threads.is_empty() => self.start_thread(cx),
            None => self.select_thread(self.first_listed(), cx),
        }
        let mut active = 0;
        for (i, tab) in view.tabs.iter().enumerate() {
            if let Some(kind) = reopen(tab) {
                self.open(kind, cx);
                if view.active == i + 1 {
                    active = self.active;
                }
            }
        }
        self.active = active.min(self.tabs.len().saturating_sub(1));
        true
    }

    /// Terminals in tabs a restored project kept, started when it's shown.
    pub(super) fn reopen_terminals(&mut self, cx: &mut Context<Self>) {
        let missing: Vec<PathBuf> = self
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::Terminal(cwd) if !self.terminals.contains_key(cwd) => Some(cwd.clone()),
                _ => None,
            })
            .collect();
        for cwd in missing {
            let view = terminal::TerminalView::new(cwd.clone(), cx).map_err(|e| SharedString::from(e.to_string()));
            self.terminals.insert(cwd, view);
        }
    }
}
