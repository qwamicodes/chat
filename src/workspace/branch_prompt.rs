//! A message that starts with `%` runs on a new branch: the default agent
//! names it from the message (`feat-user-authentication`, `fix-pin-sheet-failure`),
//! the thread's checkout switches to it, and then the message is sent. While
//! typing, a chip above the composer shows a quick guess at the name and the
//! branch it starts from, which is pulled first so the new one starts current.
use super::ui::*;
use super::*;
use crate::{git, icons::Glyph};
use gpui_component::{
    IconName, Sizable,
    button::{Button, ButtonVariants},
};

pub(super) use chat_widgets::composer::mark_range;

/// Whether the message is marked `%%`: its branch goes in a new worktree.
pub(super) fn wants_worktree(text: &str) -> bool {
    mark_range(text).is_some_and(|r| &text[r] == "%%")
}

/// Where a `%` message goes once its branch is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// The thread it was typed in, its checkout switched to the branch.
    Here,
    /// A new thread in the same checkout, switched to the branch.
    Thread,
    /// A new worktree, with a new thread there.
    Worktree,
}

/// A message that runs on a new branch, without its `%`, a command used in
/// it leading as the agent needs: `fix the login % /review` comes back as
/// `/review fix the login`. `None` for a message with no `%` marking it.
pub(super) fn unmark(text: &str, commands: &[String]) -> Option<String> {
    let range = mark_range(text)?;
    let rest = format!("{} {}", text[..range.start].trim_end(), text[range.end..].trim_start());
    Some(super::commands::lead_with_command(rest.trim(), commands))
}

/// What a branch is named from: the message without a leading command,
/// which says how to work, not what about.
fn about(message: &str) -> &str {
    match message.trim_start().strip_prefix('/') {
        Some(rest) => rest.split_once(char::is_whitespace).map_or("", |(_, words)| words.trim_start()),
        None => message,
    }
}

/// The kinds of change branch names start with.
const TYPES: [&str; 11] = ["feat", "fix", "docs", "refactor", "perf", "test", "build", "ci", "chore", "style", "revert"];

/// How long the agent gets to name the branch before the guess is used.
const NAMING_WAIT: Duration = Duration::from_secs(30);

/// Words that say little about the change, left out of a guessed name.
const FILLER: &[&str] = &[
    "a", "an", "the", "to", "for", "of", "and", "or", "in", "on", "at", "with", "that", "this", "these", "is", "are", "be", "it", "its",
    "should", "make", "please", "can", "could", "you", "we", "i", "me", "my", "our", "when", "so", "from", "into", "by", "as", "add",
    "implement", "create", "update", "fix", "bug", "let", "lets", "let's", "want", "need", "now", "also", "some", "all", "just",
];

/// A quick name from the message alone: its kind from words like "fix" or
/// "docs", then its first telling words.
pub(super) fn guess(message: &str) -> String {
    // A pasted issue: its first line is its title.
    let first = message.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let words: Vec<String> = first
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    let has = |stems: &[&str]| words.iter().any(|w| stems.iter().any(|s| w.starts_with(s)));
    let kind = if has(&["fix", "bug", "broken", "crash", "error", "fail", "issue", "wrong"]) {
        "fix"
    } else if has(&["doc", "readme", "comment"]) {
        "docs"
    } else if has(&["refactor", "clean", "rename", "restructur", "tidy", "simplif"]) {
        "refactor"
    } else if has(&["test", "spec"]) {
        "test"
    } else if has(&["perf", "faster", "speed", "optimi", "slow"]) {
        "perf"
    } else if has(&["bump", "upgrade", "depend", "deps"]) {
        "build"
    } else {
        "feat"
    };
    let telling: Vec<&str> = words
        .iter()
        .map(|w| w.trim_matches('\''))
        .filter(|w| w.len() > 1 && !FILLER.contains(w))
        .take(4)
        .collect();
    let slug = if telling.is_empty() { "change".to_string() } else { telling.join("-") };
    tidy(&format!("{kind}-{slug}")).unwrap_or_else(|| format!("{kind}-change"))
}

/// A name from a commit message or PR title: `feat(auth): add login` becomes
/// `feat-login`. `None` for an empty one.
pub(super) fn name_for(message: &str) -> Option<String> {
    let subject = message.lines().map(str::trim).find(|l| !l.is_empty())?;
    let kind = subject.split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or_default().to_lowercase();
    let Some((_, rest)) = subject.split_once(": ").filter(|_| TYPES.contains(&kind.as_str())) else { return Some(guess(subject)) };
    let words: Vec<String> = rest.to_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| w.len() > 1 && !FILLER.contains(w)).take(5).map(str::to_owned).collect();
    tidy(&format!("{kind}-{}", words.join("-"))).or_else(|| Some(format!("{kind}-change")))
}

/// A branch name in the expected shape, from an agent's reply or a guess:
/// lowercase words joined by hyphens, starting with a known kind, nothing else.
pub(super) fn tidy(reply: &str) -> Option<String> {
    let line = reply.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.trim_matches(|c: char| c == '`' || c == '"' || c == '\'' || c == '.');
    let mut name = String::new();
    for c in line.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c);
        } else if !name.ends_with('-') && !name.is_empty() {
            // Slashes, spaces and anything else become a single hyphen.
            name.push('-');
        }
    }
    let mut name = name.trim_matches('-').split('-').take(6).collect::<Vec<_>>().join("-");
    if name.len() > 50 {
        name.truncate(50);
        name = name.trim_end_matches(|c: char| c != '-').trim_end_matches('-').to_string();
    }
    let (kind, rest) = name.split_once('-')?;
    (TYPES.contains(&kind) && !rest.is_empty()).then_some(name)
}

/// The most of a message the agent reads to name its branch: a whole pasted
/// issue says no more about the name than its start.
const NAMING_CHARS: usize = 4_000;

/// How long typing pauses before the agent is asked to name the branch.
const NAMING_PAUSE: Duration = Duration::from_millis(1200);

/// What the agent is asked while a `%` message is typed: a few names to pick from.
fn suggestions_prompt(message: &str) -> String {
    let message: String = message.chars().take(NAMING_CHARS).collect();
    format!(
        "Suggest three git branch names for the task below, the best first, one per line and nothing else. Each is \
one of {} for the kind of change, then a hyphen and two to five lowercase words summing up what the whole task is \
about, all joined by hyphens. No slashes, no user name, at most 50 characters. For example feat-user-authentication \
or fix-pin-sheet-failure. Don't run tools or read files.\n\n<task>\n{message}\n</task>",
        TYPES.join(", ")
    )
}

/// The names in an agent's reply, tidied, each once.
fn suggestions(reply: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in reply.lines() {
        // Lists come numbered or bulleted sometimes.
        let line = line.trim().trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | ')' | '-' | '*' | ' '));
        if let Some(name) = tidy(line)
            && !out.contains(&name)
        {
            out.push(name);
        }
    }
    out.truncate(3);
    out
}

/// Where the agent's names for the `%` message being typed stand.
pub(super) enum Naming {
    /// Waiting for typing to pause.
    Waiting(#[allow(dead_code)] Task<()>),
    Asking(#[allow(dead_code)] Task<()>),
    Ready(Vec<String>),
    Failed,
}

/// A branch made for a `%` message sent before the agent had named it: its
/// quick name, and the agent's names to rename it to once they're in.
pub(super) struct Rename {
    thread: usize,
    dir: PathBuf,
    /// What the branch is called now; empty until it's made.
    branch: String,
    message: String,
    /// The agent's names; `None` while it's still at it.
    names: Option<Vec<String>>,
    _asking: Option<Task<()>>,
}

/// A `%` message waiting on its branch.
pub(super) struct Pending {
    pub thread: usize,
    /// What was typed, `%` and all, to put back if the branch can't be made.
    draft: super::composer::Draft,
    title: String,
    shown: String,
    text: String,
    /// The branch it starts from, being brought up to date first.
    base: Option<String>,
    _task: Task<()>,
}

/// How bringing the base up to date went, for the note once the branch is made.
fn base_note(base: &str, updated: &Result<git::Updated, String>) -> Option<String> {
    match updated {
        Ok(git::Updated::Pulled(n)) => Some(format!("Pulled {n} new commit{} into {base} first.", if *n == 1 { "" } else { "s" })),
        Ok(_) => None,
        Err(error) => Some(format!("Couldn't update {base} first, so it starts from your copy: {}", error.lines().next().unwrap_or(error))),
    }
}

impl Workspace {
    /// Where the `%` message `typed` goes: `%%` asks for a worktree, else the
    /// place last picked on the chip.
    pub(super) fn branch_place(&self, typed: &str) -> Place {
        if wants_worktree(typed) || self.settings.branch_as_worktree {
            Place::Worktree
        } else if self.settings.branch_in_new_thread {
            Place::Thread
        } else {
            Place::Here
        }
    }

    /// Name the branch of a `%` message as it's typed: once typing pauses,
    /// the agent reads all of it and suggests a few names.
    pub(super) fn observe_branch_draft(&mut self, cx: &mut Context<Self>) {
        cx.subscribe(&self.composer, |s, _, event: &gpui_component::input::InputEvent, cx| {
            if matches!(event, gpui_component::input::InputEvent::Change) {
                s.branch_draft_changed(cx);
            }
        })
        .detach();
    }

    /// The `%` message being typed, by what it's about; `None` without a `%`.
    fn branch_message(&self, cx: &App) -> Option<String> {
        let composer = self.composer.read(cx);
        unmark(composer.value(), &composer.commands).map(|m| about(&m).trim().to_string()).filter(|m| !m.is_empty())
    }

    fn branch_draft_changed(&mut self, cx: &mut Context<Self>) {
        let Some(message) = self.branch_message(cx) else {
            self.branch_naming = None;
            return;
        };
        if self.branch_naming.as_ref().is_some_and(|(m, _)| *m == message) {
            return;
        }
        // Each change starts the wait again; a name asked for earlier is dropped.
        let wait = cx.spawn({
            let message = message.clone();
            async move |this, cx| {
                cx.background_executor().timer(NAMING_PAUSE).await;
                let _ = this.update(cx, |s, cx| {
                    if s.branch_naming.as_ref().is_some_and(|(m, _)| *m == message) {
                        let ask = s.ask_branch_names(message.clone(), cx);
                        s.branch_naming = Some((message, ask.map_or(Naming::Failed, Naming::Asking)));
                        cx.notify();
                    }
                });
            }
        });
        self.branch_naming = Some((message, Naming::Waiting(wait)));
        cx.notify();
    }

    /// Ask the agent for names for `message`. They go to the message being
    /// typed, or to the branch already made for it, whichever is waiting.
    fn ask_branch_names(&mut self, message: String, cx: &mut Context<Self>) -> Option<Task<()>> {
        let spec = self.settings.agents.get(self.settings.agent).cloned()?;
        let dir = self.current_thread().and_then(|t| self.thread_checkout(self.project, t)).unwrap_or_else(Settings::scratch);
        Some(cx.spawn(async move |this, cx| {
            let reply = cx.background_executor().spawn(crate::agent::ask_once(spec, dir, suggestions_prompt(&message), Vec::new()));
            let wait = cx.background_executor().timer(NAMING_WAIT);
            let names = match futures::future::select(reply, wait).await {
                futures::future::Either::Left((Ok(reply), _)) => suggestions(&reply),
                _ => Vec::new(),
            };
            let _ = this.update(cx, |s, cx| {
                if s.branch_naming.as_ref().is_some_and(|(m, _)| *m == message) {
                    let state = if names.is_empty() { Naming::Failed } else { Naming::Ready(names.clone()) };
                    s.branch_naming = Some((message.clone(), state));
                }
                if let Some(rename) = s.branch_rename.as_mut().filter(|r| r.message == message) {
                    rename.names = Some(names);
                    rename._asking = None;
                }
                cx.notify();
            });
        }))
    }

    /// A `%` message sent: make its branch now and send it, so the agent
    /// starts at once, already on it. The agent's name is used if it's in;
    /// otherwise a quick one, with the agent's offered as renames when ready.
    pub(super) fn send_on_new_branch(&mut self, draft: super::composer::Draft, title: String, shown: String, text: String, place: Place, cx: &mut Context<Self>) {
        let Some(t) = self.current_thread() else { return };
        let id = t.id;
        if t.is_active() {
            self.show_notice(super::toast::ToastKind::Info, "Not mid-turn", Some("A new branch waits for the agent to finish its turn.".into()), None, cx);
            return;
        }
        let Some(dir) = self.thread_checkout(self.project, t) else {
            self.show_notice(super::toast::ToastKind::Info, "No Git folder", Some("Messages marked with % run on a new branch, which needs a project in Git.".into()), None, cx);
            return;
        };
        let message = about(&text).trim().to_string();
        let naming = self.branch_naming.take().filter(|(m, _)| *m == message).map(|(_, n)| n);
        let name = match &naming {
            Some(Naming::Ready(names)) if !names.is_empty() => {
                self.branch_rename = None;
                names[0].clone()
            }
            _ => {
                // Not named yet: a quick name now, the agent's to rename to later.
                let asking = match naming {
                    Some(Naming::Asking(task)) => Some(task),
                    _ => self.ask_branch_names(message.clone(), cx),
                };
                let names = asking.is_none().then(Vec::new);
                self.branch_rename = Some(Rename { thread: id, dir: dir.clone(), branch: String::new(), message: message.clone(), names, _asking: asking });
                guess(&message)
            }
        };
        // Where it starts: the branch picked, else the one checked out, pulled
        // first so the new branch starts from what the remote has.
        let base = self.branch_base_for(&dir);
        let job_base = base.clone();
        let task = if place == Place::Worktree {
            // In a worktree of its own, with a thread of its own there.
            let folder = self.current_project().path.clone();
            cx.spawn(async move |this, cx| {
                let (made, note) = cx
                    .background_executor()
                    .spawn(async move {
                        let note = job_base.as_deref().and_then(|b| base_note(b, &git::update_branch(&dir, b)));
                        (git::new_worktree_branch(&dir, &name, job_base.as_deref()), note)
                    })
                    .await;
                let _ = this.update(cx, |s, cx| s.worktree_made(id, folder, made, note, cx));
            })
        } else {
            // A new thread works in the same checkout as this one.
            let to_new = (place == Place::Thread).then(|| dir.clone());
            cx.spawn(async move |this, cx| {
                let (made, note) = cx
                    .background_executor()
                    .spawn(async move {
                        let note = job_base.as_deref().and_then(|b| base_note(b, &git::update_branch(&dir, b)));
                        (git::new_branch(&dir, &name, job_base.as_deref()), note)
                    })
                    .await;
                let _ = this.update(cx, |s, cx| s.branch_made(id, made, note, to_new, cx));
            })
        };
        self.branch_pending = Some(Pending { thread: id, draft, title, shown, text, base, _task: task });
        self.clear_composer = true;
        cx.notify();
    }

    /// The branch for a `%` message is made, or couldn't be: send the
    /// message on it, in this thread or a new one in checkout `to_new`, or
    /// give the text back to try again.
    fn branch_made(&mut self, thread: usize, made: Result<String, String>, note: Option<String>, to_new: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(pending) = self.branch_pending.take().filter(|p| p.thread == thread) else { return };
        self.git_revision += 1;
        self.refresh_git(cx);
        match made {
            Ok(name) => {
                // A new thread can't be had (its project closed): this one, then.
                let target = to_new.and_then(|dir| self.start_beside(thread, &dir, cx)).unwrap_or(thread);
                if let Some(rename) = self.branch_rename.as_mut().filter(|r| r.thread == thread) {
                    rename.thread = target;
                    rename.branch = name.clone();
                }
                let sent = if target == thread { "Your message was sent on it." } else { "Your message was sent on it in a new thread." };
                let detail = match note {
                    Some(note) => format!("{note} {sent}"),
                    None => sent.into(),
                };
                self.show_notice(super::toast::ToastKind::Success, format!("On new branch {name}"), Some(detail.into()), None, cx);
                self.send_prompt(target, pending.title, pending.shown, pending.text, cx);
            }
            Err(error) => {
                self.branch_rename = None;
                self.refill_composer = Some(pending.draft);
                self.show_toast("Couldn't make the branch", Some(error.into()), None, cx);
            }
        }
        cx.notify();
    }

    /// Start a thread working in `dir`, the checkout of thread `beside`, in
    /// its project, and show it. Its id; `None` if that project is gone.
    pub(super) fn start_beside(&mut self, beside: usize, dir: &Path, cx: &mut Context<Self>) -> Option<usize> {
        let project = self.projects.iter().position(|p| p.threads.iter().any(|t| t.id == beside))?;
        if project != self.project {
            self.select_project(project, cx);
        }
        let folder = self.projects[project].path.clone()?;
        if super::git_panel::same_dir(&folder, dir) {
            self.start_thread(cx);
        } else {
            // This thread works in a worktree: the new one does too.
            self.start_in_worktree(folder, dir.to_path_buf(), cx);
        }
        self.current_thread().map(|t| t.id).filter(|id| *id != beside)
    }

    /// The worktree for a `%%` message is made, or couldn't be: start a
    /// thread in it and send the message there, or give the text back.
    fn worktree_made(&mut self, thread: usize, folder: Option<PathBuf>, made: Result<(PathBuf, String), String>, note: Option<String>, cx: &mut Context<Self>) {
        let Some(pending) = self.branch_pending.take().filter(|p| p.thread == thread) else { return };
        match (made, folder) {
            (Ok((path, name)), Some(folder)) => {
                self.start_in_worktree(folder, path.clone(), cx);
                let Some(new) = self.current_thread().map(|t| t.id) else { return };
                if let Some(rename) = self.branch_rename.as_mut().filter(|r| r.thread == thread) {
                    rename.thread = new;
                    rename.dir = path;
                    rename.branch = name.clone();
                }
                let detail = match note {
                    Some(note) => format!("{note} Your message was sent in a new thread there."),
                    None => "Your message was sent in a new thread there.".into(),
                };
                self.show_notice(super::toast::ToastKind::Success, format!("New worktree on {name}"), Some(detail.into()), None, cx);
                self.send_prompt(new, pending.title, pending.shown, pending.text, cx);
            }
            (Ok(_), None) => {
                self.branch_rename = None;
                self.refill_composer = Some(pending.draft);
            }
            (Err(error), _) => {
                self.branch_rename = None;
                self.refill_composer = Some(pending.draft);
                self.show_toast("Couldn't make the worktree", Some(error.into()), None, cx);
            }
        }
        self.git_revision += 1;
        self.refresh_git(cx);
        cx.notify();
    }

    /// What Git last said about checkout `dir`, else about the folder on show.
    pub(super) fn snapshot_of(&self, dir: &Path) -> Option<&git::Snapshot> {
        let seen = self.git_snapshots.values().filter_map(|s| s.as_ref().ok());
        seen.into_iter().find(|s| super::git_panel::same_dir(&s.root, dir)).or(self.git_snapshot())
    }

    /// The branch a `%` message in checkout `dir` starts from: the one picked
    /// while it's still there, else the one checked out. `None` when detached.
    fn branch_base_for(&self, dir: &Path) -> Option<String> {
        let snapshot = self.snapshot_of(dir);
        let picked = self.branch_base.clone().filter(|b| snapshot.is_none_or(|s| s.local_branches.contains(b)));
        picked.or_else(|| snapshot.map(|s| s.branch.clone()).filter(|b| !b.is_empty() && b != "HEAD"))
    }

    /// "from main ▾" on the `%` chip: the branch the new one starts from, and
    /// a list of the others to start from instead.
    fn branch_base_picker(&self, colors: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let dir = self.current_thread().and_then(|t| self.thread_checkout(self.project, t))?;
        let base = self.branch_base_for(&dir)?;
        let trigger = row()
            .id("branch-base")
            .flex_shrink_0()
            .gap(px(3.))
            .px(px(5.))
            .rounded(px(4.))
            .cursor_pointer()
            .text_color(rgb(colors.muted))
            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
            .child("from")
            .child(div().font_family(crate::theme::mono()).text_color(rgb(colors.blue)).child(base.clone()))
            .child(icon(IconName::ChevronDown).size(px(10.)))
            .tooltip(|w, cx| gpui_component::tooltip::Tooltip::new("The branch to start from; it's pulled first").build(w, cx));
        Some(self.popover_trigger("branch-base", trigger, Anchor::BottomLeft, 260., Some("Start from a branch…"), move |s, weak, _| {
            use crate::menu::{Entry, Item};
            let Some(snapshot) = s.snapshot_of(&dir) else { return Vec::new() };
            let mut entries = vec![Entry::Label("Start the new branch from".into())];
            for branch in &snapshot.local_branches {
                let (weak, pick) = (weak.clone(), branch.clone());
                let mut item = Item::new(branch.clone()).icon(Glyph::Branch).checked(*branch == base);
                if *branch == snapshot.branch {
                    item = item.detail("checked out");
                }
                entries.push(Entry::Item(item.on_click(move |_, cx| {
                    let _ = weak.update(cx, |s, cx| {
                        s.branch_base = Some(pick.clone());
                        cx.notify();
                    });
                })));
            }
            entries
        }, cx))
    }

    /// Rename the branch made for a `%` message to one of the agent's names.
    fn rename_new_branch(&mut self, to: String, cx: &mut Context<Self>) {
        let Some(rename) = self.branch_rename.take() else { return };
        let (dir, from) = (rename.dir.clone(), rename.branch.clone());
        cx.spawn(async move |this, cx| {
            let (job_to, job_from) = (to.clone(), from.clone());
            let done = cx.background_executor().spawn(async move { git::rename_branch(&dir, &job_from, &job_to) }).await;
            let _ = this.update(cx, |s, cx| {
                match done {
                    Ok(()) => s.show_notice(super::toast::ToastKind::Success, format!("Renamed to {to}"), Some(format!("The branch was {from}.").into()), None, cx),
                    Err(error) => s.show_toast("Couldn't rename the branch", Some(error.into()), None, cx),
                }
                s.git_revision += 1;
                s.refresh_git(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Above the composer: the branch a `%` message will run on; the one
    /// being made for the message just sent; or, once the agent has named
    /// it, its names to rename that branch to.
    pub(super) fn branch_prompt_chip(&self, colors: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let current = self.current_thread().map(|t| t.id);
        let chip = |content: Div| {
            content
                .min_h(px(26.))
                .mx(px(10.))
                .mt(px(8.))
                .px_2()
                .py(px(3.))
                .gap_2()
                .flex_wrap()
                .rounded(px(5.))
                .bg(rgb(colors.blue_tint))
                .text_size(px(crate::theme::scaled_ui(12.)))
        };
        let mark = |working: bool| if working { spinner(colors).into_any_element() } else { icon(Glyph::Branch).size(px(12.)).text_color(rgb(colors.blue)).into_any_element() };
        let mono = |text: String| div().font_family(crate::theme::mono()).text_color(rgb(colors.blue)).child(text);
        if let Some(p) = self.branch_pending.as_ref().filter(|p| Some(p.thread) == current) {
            let doing = match &p.base {
                Some(base) => format!("Pulling {base}, then making the branch from it…"),
                None => "Making the branch, and switching to it or opening a worktree…".into(),
            };
            return Some(chip(row()).child(mark(true)).child(label(colors, doing)));
        }
        // A message being typed with `%`.
        if let Some(message) = self.branch_message(cx) {
            let (name, note, working) = match &self.branch_naming {
                Some((m, Naming::Ready(names))) if *m == message => (names.first().cloned().unwrap_or_else(|| guess(&message)), "Named from your message", false),
                Some((m, Naming::Asking(_))) if *m == message => (guess(&message), "The agent is naming it… send any time, it can be renamed", true),
                _ => (guess(&message), "The agent names it once you pause typing", false),
            };
            // Where it goes: this thread, a new thread in this folder, or a
            // new worktree with a thread of its own.
            let typed = self.composer.read(cx).value().to_string();
            let forced = wants_worktree(&typed);
            let current = self.branch_place(&typed);
            let place = |id: &'static str, text: &'static str, to: Place| {
                let on = current == to;
                div()
                    .id(id)
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .when(on, |s| s.bg(rgb(colors.blue)).text_color(rgb(colors.primary_text)))
                    .when(!on, |s| s.text_color(rgb(colors.muted)))
                    .when(!forced && !on, |s| {
                        s.cursor_pointer().hover(|s| s.bg(rgb(colors.hover))).on_click(cx.listener(move |s, _, _, cx| {
                            s.settings.branch_as_worktree = to == Place::Worktree;
                            s.settings.branch_in_new_thread = to == Place::Thread;
                            let _ = s.settings.save();
                            cx.notify();
                        }))
                    })
                    .child(text)
            };
            let switch = row()
                .flex_shrink_0()
                .gap(px(2.))
                .p(px(1.))
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(colors.border))
                .child(place("branch-here", "This thread", Place::Here))
                .child(place("branch-thread", "New thread", Place::Thread))
                .child(place("branch-worktree", "New worktree", Place::Worktree))
                .id("branch-place")
                .when(forced, |s| s.tooltip(|w, cx| gpui_component::tooltip::Tooltip::new("%% asks for a new worktree").build(w, cx)))
                .into_any_element();
            return Some(
                chip(row())
                    .child(mark(working))
                    .child(mono(name))
                    .children(self.branch_base_picker(colors, cx))
                    .child(div().flex_1().min_w_0().truncate().text_color(rgb(colors.muted)).child(note))
                    .child(switch),
            );
        }
        // A branch made before the agent named it: its names, to rename to.
        let rename = self.branch_rename.as_ref().filter(|r| Some(r.thread) == current && !r.branch.is_empty())?;
        let dismiss = Button::new("rename-dismiss").xsmall().ghost().icon(IconName::Close).tooltip("Keep this name").on_click(cx.listener(|s, _, _, cx| {
            s.branch_rename = None;
            cx.notify();
        }));
        let row = chip(row()).child(mark(rename.names.is_none())).child(label(colors, "On")).child(mono(rename.branch.clone()));
        Some(match &rename.names {
            None => row.child(label(colors, "· the agent is suggesting a better name…")).child(div().flex_1()).child(dismiss),
            Some(names) => {
                let others: Vec<String> = names.iter().filter(|n| **n != rename.branch).cloned().collect();
                if others.is_empty() {
                    return None;
                }
                let mut row = row.child(label(colors, "· rename to"));
                for (i, name) in others.into_iter().enumerate() {
                    let pick = name.clone();
                    row = row.child(
                        Button::new(("rename-to", i))
                            .xsmall()
                            .label(name)
                            .tooltip("Rename the branch; your files and the agent's work stay as they are")
                            .on_click(cx.listener(move |s, _, _, cx| s.rename_new_branch(pick.clone(), cx))),
                    );
                }
                row.child(div().flex_1()).child(dismiss)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{guess, tidy};

    #[test]
    fn guesses_name_by_kind_and_words() {
        assert_eq!(guess("add user authentication with email"), "feat-user-authentication-email");
        assert_eq!(guess("the pin sheet fails to open"), "fix-pin-sheet-fails-open");
        assert_eq!(guess("update the README for setup"), "docs-readme-setup");
        // A pasted issue is named from its first line.
        assert_eq!(guess("Login button does nothing\n\nSteps: open the app, tap login, wait forever, then crash"), "feat-login-button-does-nothing");
    }

    #[test]
    fn names_a_branch_from_a_commit_message() {
        assert_eq!(super::name_for("feat(auth): add a login form\n\n- why: x").as_deref(), Some("feat-login-form"));
        assert_eq!(super::name_for("fix!: `Cart` total in the drawer").as_deref(), Some("fix-cart-total-drawer"));
        assert_eq!(super::name_for("the pin sheet fails").as_deref(), Some("fix-pin-sheet-fails"));
        assert_eq!(super::name_for("  "), None);
    }

    #[test]
    fn the_mark_can_stand_anywhere() {
        let known = vec!["review".to_string()];
        assert_eq!(super::unmark("% fix it", &known).as_deref(), Some("fix it"));
        assert_eq!(super::unmark("%fix it", &known).as_deref(), Some("fix it"));
        assert_eq!(super::unmark("/review % the login", &known).as_deref(), Some("/review the login"));
        // Anywhere, as a word of its own; a command still leads.
        assert_eq!(super::unmark("fix the login %", &known).as_deref(), Some("fix the login"));
        assert_eq!(super::unmark("fix the login % /review", &known).as_deref(), Some("/review fix the login"));
        assert_eq!(super::unmark("50% done", &known), None);
        assert_eq!(super::unmark("got to 100%", &known), None);
        // `%%` asks for a worktree, wherever `%` could go.
        assert_eq!(super::unmark("%% fix it", &known).as_deref(), Some("fix it"));
        assert_eq!(super::unmark("fix it %%", &known).as_deref(), Some("fix it"));
        assert!(super::wants_worktree("%% fix it") && super::wants_worktree("fix it %%"));
        assert!(!super::wants_worktree("% fix it") && !super::wants_worktree("50%% off"));
        assert_eq!(super::about("/review the login screen"), "the login screen");
    }

    #[test]
    fn reads_suggestions() {
        let reply = "1. feat-user-authentication\n2. feat/email-login\n- `feat-user-authentication`\n3. fix-login\n4. chore-extra";
        assert_eq!(super::suggestions(reply), ["feat-user-authentication", "feat-email-login", "fix-login"]);
    }

    #[test]
    fn tidies_agent_replies() {
        assert_eq!(tidy("feat/user-authentication").as_deref(), Some("feat-user-authentication"));
        assert_eq!(tidy("`fix-pin-sheet-failure`\n").as_deref(), Some("fix-pin-sheet-failure"));
        assert_eq!(tidy("Fix Pin Sheet Failure").as_deref(), Some("fix-pin-sheet-failure"));
        assert_eq!(tidy("user-authentication"), None, "needs a kind first");
        assert_eq!(tidy("feat"), None);
        assert_eq!(tidy("feat-one-two-three-four-five-six-seven").as_deref(), Some("feat-one-two-three-four-five"), "six words at most");
    }
}
