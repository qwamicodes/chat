//! Divide & commit: a tab that splits every uncommitted change in a checkout
//! into groups, down to single lines, each committed on its own. The agent
//! can propose the groups and write their messages; lines move between
//! groups by selecting them and pressing a group's number. See
//! `git::divide` for how a commit is made from picked lines.
//!
//! The groups go on branches, one on top of the other, and by default become
//! a stack of small pull requests: see `stack_view` for that side of the tab.
use super::ui::*;
use super::*;
use crate::git;
use crate::git::divide::{self as core, Changes, FileKind, LineKey, Plan, Row};
use gpui::{KeyDownEvent, ListSizingBehavior, UniformListScrollHandle, uniform_list};
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
    input::Textarea,
};
use std::collections::BTreeSet;

/// The line between the groups and the diff, while it is dragged. Nothing follows the cursor.
#[derive(Clone)]
struct DivideEdge;
impl Render for DivideEdge {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// A file's syntax colours at HEAD and on disk.
type Colours = (Option<Rc<syntax::Highlights>>, Option<Rc<syntax::Highlights>>);

/// A folder being divided.
pub(super) struct Divide {
    /// The changes as last read, or why they couldn't be.
    pub changes: Option<Result<Rc<Changes>, String>>,
    /// Each split file's syntax colours, before and after, by path.
    colours: HashMap<PathBuf, Colours>,
    reading: Option<Task<()>>,
    /// Read again once the current read is done.
    reread: bool,
    pub plan: Plan,
    /// Lines that left their groups because they changed, for the banner.
    dropped: usize,
    pub selected: BTreeSet<LineKey>,
    /// The row a shift-click selects from, in the list as shown.
    anchor: Option<usize>,
    /// The group shown alone and whose message is being edited, by id.
    pub open: Option<u64>,
    /// Groups picked to commit together (⇧/⌘-click), by id.
    pub picked: BTreeSet<u64>,
    /// The group a ⇧-click picks from, by place.
    group_anchor: Option<usize>,
    pub(super) suggesting: Option<Task<()>>,
    /// Ask the agent for groups once the changes are read: set on opening
    /// while no group has a message yet.
    suggest_after_read: bool,
    writing: HashMap<u64, Task<()>>,
    breaking: HashMap<u64, Task<()>>,
    pub committing: bool,
    /// Where a stack's branches are pushed, once GitHub has said.
    pub target: Option<Result<crate::github::Target, String>>,
    pub targeting: Option<Task<()>>,
    /// What a stack made now would sit on, as of the last read.
    pub footing: Option<Result<git::stack::Footing, String>>,
    /// The stack's branches are being pushed and its pull requests opened.
    pub publishing: bool,
    /// Why publishing the last stack stopped.
    pub publish_error: Option<String>,
    /// Suggested groups with too many files, for the agent to break down.
    large: Vec<u64>,
    pub focus: FocusHandle,
    list: UniformListScrollHandle,
}

/// One row of the tab's diff list.
#[derive(Clone, Copy)]
enum Item {
    File(usize),
    /// A hunk's header: file, hunk.
    Hunk(usize, usize),
    /// A row of a file: file, row.
    Line(usize, usize),
    /// A file taken whole.
    Whole(usize),
}

/// Lines in more than this many, the agent groups whole files instead.
const SPLIT_LIMIT: usize = 1500;

/// Files the agent is told only the name and size of.
fn generated(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let locks = ["cargo.lock", "package-lock.json", "yarn.lock", "pnpm-lock.yaml", "bun.lockb", "bun.lock", "gemfile.lock", "poetry.lock", "composer.lock", "go.sum", "podfile.lock"];
    locks.contains(&name.as_str())
        || name.ends_with(".min.js")
        || name.ends_with(".min.css")
        || name.ends_with(".map")
        || path.components().any(|c| matches!(c.as_os_str().to_str(), Some("dist" | "build" | "target" | "node_modules" | ".next" | "out")))
}

/// A group's colour, by its id.
fn group_color(colors: Palette, id: u64) -> u32 {
    colors.lanes[id as usize % colors.lanes.len()]
}

/// A colour faded into the background, for a line's tint.
fn tint(colors: Palette, color: u32, amount: f32) -> u32 {
    let mix = |a: u32, b: u32, shift: u32| {
        let (a, b) = (((a >> shift) & 0xff) as f32, ((b >> shift) & 0xff) as f32);
        ((a + (b - a) * amount).round() as u32) << shift
    };
    mix(colors.background, color, 16) | mix(colors.background, color, 8) | mix(colors.background, color, 0)
}

/// What the agent reads of the changes: every changed line, numbered, by
/// file; generated files only by name. With too many lines, files are listed
/// whole, with a few lines each to say what they are about.
/// The changes numbered for the agent; with `only`, just those lines.
fn digest(changes: &Changes, only: Option<&BTreeSet<LineKey>>) -> (String, Vec<Vec<LineKey>>, bool) {
    let wanted = |k: &LineKey| only.is_none_or(|o| o.contains(k));
    let total: usize = changes.files.iter().filter(|f| !generated(&f.path)).map(|f| f.rows.iter().filter_map(|r| r.key()).filter(|k| wanted(k)).count()).sum();
    let by_file = total > SPLIT_LIMIT;
    let mut text = String::new();
    // What each number stands for: one line, or a whole file.
    let mut numbered: Vec<Vec<LineKey>> = Vec::new();
    for file in &changes.files {
        let name = file.path.to_string_lossy();
        let keys: Vec<LineKey> = file.keys().filter(|k| wanted(k)).cloned().collect();
        if keys.is_empty() {
            continue;
        }
        if by_file || file.whole.is_some() || generated(&file.path) {
            numbered.push(keys);
            let what = match &file.kind {
                FileKind::Deleted => "deleted".to_string(),
                FileKind::Renamed(from) => format!("renamed from {}", from.display()),
                FileKind::Binary => "binary".to_string(),
                _ if generated(&file.path) => format!("generated, +{} -{}", file.adds, file.dels),
                _ => format!("+{} -{}", file.adds, file.dels),
            };
            text += &format!("[{}] {name} (whole file, {what})\n", numbered.len());
            if by_file && !generated(&file.path) {
                for row in file.rows.iter().filter(|r| r.key().is_some_and(|k| wanted(k))).take(6) {
                    if let Some(key) = row.key() {
                        text += &format!("      {}{}\n", key.sign, key.text.chars().take(120).collect::<String>());
                    }
                }
            }
            continue;
        }
        text += &format!("--- {name}\n");
        for row in &file.rows {
            match row {
                Row::Context { text: t, .. } => text += &format!("      {}\n", t.chars().take(160).collect::<String>()),
                Row::Removed { key, .. } | Row::Added { key, .. } if !wanted(key) => {}
                Row::Removed { key, .. } | Row::Added { key, .. } => {
                    numbered.push(vec![key.clone()]);
                    text += &format!("[{}] {}{}\n", numbered.len(), key.sign, key.text.chars().take(160).collect::<String>());
                }
            }
        }
    }
    (text, numbered, by_file)
}

fn suggest_prompt(digest: &str, rules: Option<&str>, template: Option<&str>, by_file: bool) -> String {
    let rules = match rules {
        Some(rules) => format!("Write each commit message, and each pull request's title and body, following these rules exactly (ignore anything they say about staging or replies):\n<rules>\n{rules}\n</rules>"),
        None => "Write each commit message in Conventional Commits form: `type(scope): summary`, imperative, lowercase, no period, at most 72 characters; a body after a blank line only when the subject can't carry the why. Write each pull request's title the same way, and its body as a sentence or two on what it does and why, then a short list of the changes.".into(),
    };
    let template = template.map(|t| format!("\nLay each pull request's body out by this template, leaving out sections with nothing to say:\n<template>\n{t}\n</template>")).unwrap_or_default();
    let unit = if by_file { "Each numbered item is a whole file; there are too many lines to split files." } else { "Each numbered item is one changed line (+ added, - removed) or a whole file." };
    format!(
        "Split these uncommitted changes into a stack of small pull requests that are easy to review, each a branch holding small, focused commits. \
{unit} Put every numbered item in exactly one commit, and every commit on exactly one branch. Keep a line removed and the line that replaced it together. \
Each branch is about one feature, fix or other purpose, with related commits together, and changes at most {MAX_FILES} files, not counting lockfiles and generated files. \
Don't split what only makes sense together just to have more branches; one branch is fine for one small change. \
Each branch is stacked on the one before it, so order branches, and commits within them, so nothing depends on a later one: what uses something another adds comes after it. \
Name each branch with one of feat, fix, docs, refactor, perf, test, build, ci, chore, style, revert, then two to five lowercase words, all joined by hyphens, at most 50 characters, like feat-user-authentication. \
Never claim something was tested unless the changes show it. \
{rules}{template}\n\nAnswer from the changes alone; don't run tools or read files. Reply with JSON only, no code fences, shaped like \
{{\"branches\":[{{\"name\":\"feat-user-authentication\",\"title\":\"feat: ...\",\"body\":\"...\",\"groups\":[{{\"message\":\"feat: ...\",\"items\":[1,2,\"5-9\"]}}]}}]}}, \
where each group is a commit.\n\n<changes>\n{digest}</changes>"
    )
}

fn break_down_prompt(digest: &str, message: &str, rules: Option<&str>, by_file: bool) -> String {
    let rules = match rules {
        Some(rules) => format!("Write each message following these rules exactly (ignore anything they say about staging or replies):\n<rules>\n{rules}\n</rules>"),
        None => "Write each message in Conventional Commits form: `type(scope): summary`, imperative, lowercase, no period, at most 72 characters.".into(),
    };
    let unit = if by_file { "Each numbered item is a whole file." } else { "Each numbered item is one changed line (+ added, - removed) or a whole file." };
    let was = if message.trim().is_empty() { String::new() } else { format!("It was going to be one commit: \"{}\". ", message.lines().next().unwrap_or_default()) };
    format!(
        "These changes are one commit's worth that is too big to review or revert comfortably. {was}\
Break them into at least two smaller commits along natural lines: by module, package, directory or area of the code, \
keeping a change and what it needs together. {unit} Put every numbered item in exactly one group. \
Keep a line removed and the line that replaced it together. Order the groups so nothing depends on a later one. \
{rules}\n\nAnswer from the changes alone; don't run tools or read files. Reply with JSON only, no code fences, shaped like \
{{\"groups\":[{{\"message\":\"feat: ...\",\"items\":[1,2,\"5-9\"]}}]}}.\n\n<changes>\n{digest}</changes>"
    )
}

/// The most files a branch of a stack changes, as far as that can be helped.
pub(super) const MAX_FILES: usize = 15;

/// Whether a file doesn't count towards `MAX_FILES`: nobody reviews it.
pub(super) fn uncounted(path: &str) -> bool {
    generated(Path::new(path))
}

fn files_in(keys: &BTreeSet<LineKey>) -> usize {
    keys.iter().map(|k| k.path.as_str()).filter(|p| !uncounted(p)).collect::<HashSet<_>>().len()
}

/// Name the branches that have no name yet from their first commit's message.
pub(super) fn name_branches(plan: &mut Plan) {
    for i in 0..plan.branches.len() {
        if !plan.branches[i].name.trim().is_empty() {
            continue;
        }
        let id = plan.branches[i].id;
        let Some(name) = plan.on_branch(id).find_map(|g| super::branch_prompt::name_for(&g.message)) else { continue };
        let free = (1..).map(|n| if n == 1 { name.clone() } else { format!("{name}-{n}") }).find(|n| plan.branches.iter().all(|b| b.name != *n));
        plan.branches[i].name = free.unwrap_or(name);
    }
}

/// Branches small enough to review, each with a name.
fn tidy_branches(plan: &mut Plan) {
    plan.split_large(MAX_FILES, uncounted);
    name_branches(plan);
}

/// A branch as the agent suggests it: its groups' messages, and their items by number.
#[derive(Debug, Default, PartialEq, Eq)]
struct Suggested {
    name: String,
    title: String,
    body: String,
    groups: Vec<(String, Vec<usize>)>,
}

/// The branches in the agent's reply. One that only lists groups is one branch.
fn read_branches(reply: &str) -> Option<Vec<Suggested>> {
    let value: serde_json::Value = serde_json::from_str(reply.get(reply.find('{')?..=reply.rfind('}')?)?).ok()?;
    let Some(branches) = value.get("branches").and_then(|b| b.as_array()) else {
        return Some(vec![Suggested { groups: read_groups(reply)?, ..Default::default() }]);
    };
    let text = |b: &serde_json::Value, key: &str| b.get(key).and_then(|v| v.as_str()).unwrap_or_default().trim().to_string();
    let read = branches.iter().map(|b| Suggested { name: text(b, "name"), title: text(b, "title"), body: text(b, "body"), groups: groups_of(b).unwrap_or_default() });
    Some(read.filter(|b| !b.groups.is_empty()).collect())
}

/// The groups in the agent's reply, as item numbers.
fn read_groups(reply: &str) -> Option<Vec<(String, Vec<usize>)>> {
    let start = reply.find('{')?;
    let end = reply.rfind('}')?;
    groups_of(&serde_json::from_str(&reply[start..=end]).ok()?)
}

fn groups_of(value: &serde_json::Value) -> Option<Vec<(String, Vec<usize>)>> {
    let mut out = Vec::new();
    for group in value.get("groups")?.as_array()? {
        let message = group.get("message").and_then(|m| m.as_str()).unwrap_or_default().trim().to_string();
        let mut items = Vec::new();
        for item in group.get("items").and_then(|i| i.as_array()).into_iter().flatten() {
            match item {
                serde_json::Value::Number(n) => items.extend(n.as_u64().map(|n| n as usize)),
                serde_json::Value::String(s) => {
                    let (a, b) = s.split_once('-').unwrap_or((s, s));
                    if let (Ok(a), Ok(b)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                        items.extend(a..=b.min(a + 100_000));
                    }
                }
                _ => {}
            }
        }
        out.push((message, items));
    }
    Some(out)
}

/// A group's change as a diff the commit message writer reads: its lines,
/// with what stays around them as context.
fn group_patch(changes: &Changes, keys: &BTreeSet<LineKey>) -> String {
    let mut out = String::new();
    for file in &changes.files {
        if !file.keys().any(|k| keys.contains(k)) {
            continue;
        }
        let name = file.path.to_string_lossy();
        if file.whole.is_some() {
            out += &format!("{name}: {:?}, whole file\n", file.kind);
            continue;
        }
        out += &format!("--- a/{name}\n+++ b/{name}\n");
        for hunk in &file.hunks {
            if !file.rows[hunk.clone()].iter().filter_map(Row::key).any(|k| keys.contains(k)) {
                continue;
            }
            out += "@@\n";
            for row in &file.rows[hunk.clone()] {
                match row {
                    Row::Context { text, .. } => out += &format!(" {text}\n"),
                    // A removal left out stays in the file: context.
                    Row::Removed { text, key, .. } => out += &format!("{}{text}\n", if keys.contains(key) { '-' } else { ' ' }),
                    Row::Added { text, key, .. } if keys.contains(key) => out += &format!("+{text}\n"),
                    Row::Added { .. } => {}
                }
            }
        }
    }
    out
}

impl Workspace {
    /// Open the Divide & commit tab for the checkout the Changes page shows.
    pub(super) fn open_divide(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.git_snapshot().map(|s| s.root.clone()) else { return };
        if !self.divides.contains_key(&root) {
            let plan = Plan::load(&root);
            self.divides.insert(
                root.clone(),
                Divide {
                    changes: None,
                    colours: HashMap::new(),
                    reading: None,
                    reread: false,
                    plan,
                    dropped: 0,
                    selected: BTreeSet::new(),
                    anchor: None,
                    open: None,
                    picked: BTreeSet::new(),
                    group_anchor: None,
                    suggesting: None,
                    suggest_after_read: false,
                    writing: HashMap::new(),
                    breaking: HashMap::new(),
                    committing: false,
                    target: None,
                    targeting: None,
                    footing: None,
                    publishing: false,
                    publish_error: None,
                    large: Vec::new(),
                    focus: cx.focus_handle(),
                    list: UniformListScrollHandle::new(),
                },
            );
        }
        // Nothing named yet: start with the agent's groups.
        if let Some(state) = self.divides.get_mut(&root)
            && state.suggesting.is_none()
            && state.plan.groups.iter().all(|g| g.message.trim().is_empty())
        {
            state.suggest_after_read = true;
        }
        self.find_stack_target(&root, cx);
        self.read_divide(root.clone(), cx);
        self.open(TabKind::Divide(root), cx);
    }

    /// Read the changes of every folder being divided again, as Git moves.
    pub(super) fn reread_divides(&mut self, cx: &mut Context<Self>) {
        let open: Vec<PathBuf> = self.tabs.iter().filter_map(|t| if let TabKind::Divide(root) = &t.kind { Some(root.clone()) } else { None }).collect();
        for root in open {
            self.read_divide(root, cx);
        }
    }

    pub(super) fn read_divide(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let base = self.stack_base(&root);
        let Some(state) = self.divides.get_mut(&root) else { return };
        if state.reading.is_some() {
            state.reread = true;
            return;
        }
        let job = root.clone();
        state.reading = Some(cx.spawn(async move |this, cx| {
            let tab = syntax::tab_width();
            let read = cx
                .background_executor()
                .spawn(async move {
                    let changes = core::changes(&job)?;
                    let base = base.or_else(|| git::stack::default_branch(&job, None)).unwrap_or_else(|| "main".into());
                    let footing = git::stack::footing(&job, &base);
                    // Coloured off the UI thread, as the turn diff is.
                    let parsed: Vec<(PathBuf, Option<syntax::Parsed>, Option<syntax::Parsed>)> = changes
                        .files
                        .iter()
                        .filter_map(|f| {
                            let (old, new) = f.texts.as_ref()?;
                            let name = f.path.to_string_lossy();
                            Some((f.path.clone(), syntax::parse_text(&name, old, tab), syntax::parse_text(&name, new, tab)))
                        })
                        .collect();
                    Ok::<_, String>((changes, parsed, footing))
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(state) = s.divides.get_mut(&root) else { return };
                state.reading = None;
                match read {
                    Ok((changes, parsed, footing)) => {
                        state.footing = Some(footing);
                        let rc = |p: Option<syntax::Parsed>| p.map(|p| Rc::new(syntax::Highlights::from(p)));
                        state.colours = parsed.into_iter().map(|(path, old, new)| (path, (rc(old), rc(new)))).collect();
                        state.dropped += state.plan.reconcile(&changes);
                        name_branches(&mut state.plan);
                        // Selected lines that are gone can't be moved.
                        let now: HashSet<&LineKey> = changes.keys().collect();
                        state.selected.retain(|k| now.contains(k));
                        // Undo stays offered only while HEAD is its last commit.
                        if state.plan.undo.as_ref().is_some_and(|u| u.last != changes.head) {
                            state.plan.undo = None;
                        }
                        state.plan.save(&root);
                        state.changes = Some(Ok(Rc::new(changes)));
                    }
                    Err(error) => state.changes = Some(Err(error)),
                }
                let suggest = !state.reread && std::mem::take(&mut state.suggest_after_read)
                    && state.changes.as_ref().is_some_and(|c| c.as_ref().is_ok_and(|c| !c.files.is_empty()));
                if std::mem::take(&mut state.reread) {
                    s.read_divide(root, cx);
                } else if suggest {
                    s.divide_suggest(&root, cx);
                }
                cx.notify();
            });
        }));
    }

    fn save_divide_width(&mut self) {
        if std::mem::take(&mut self.divide_width_unsaved) {
            let _ = self.settings.save();
        }
    }

    pub(super) fn divide_mut(&mut self, root: &Path) -> Option<&mut Divide> {
        self.divides.get_mut(root)
    }

    /// Save the plan and redraw, after any change to it.
    pub(super) fn divide_changed(&mut self, root: &Path, cx: &mut Context<Self>) {
        if let Some(state) = self.divides.get(root) {
            state.plan.save(root);
        }
        cx.notify();
    }

    /// Move the selected lines to group `to` (by place), or out of every group.
    fn divide_move(&mut self, root: &Path, to: Option<usize>, cx: &mut Context<Self>) {
        let Some(state) = self.divide_mut(root) else { return };
        if state.selected.is_empty() {
            return;
        }
        let keys = std::mem::take(&mut state.selected);
        state.plan.assign(&keys, to);
        state.anchor = None;
        self.divide_changed(root, cx);
    }

    /// A new group holding the selected lines, if any.
    pub(super) fn divide_new_group(&mut self, root: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.divide_mut(root) else { return };
        let i = state.plan.add_group("");
        let keys = std::mem::take(&mut state.selected);
        state.plan.assign(&keys, Some(i));
        let id = state.plan.groups[i].id;
        self.divide_open_group(root, Some(id), window, cx);
        self.divide_changed(root, cx);
    }

    /// Show group `id` alone and edit its message; `None` shows everything.
    pub(super) fn divide_open_group(&mut self, root: &Path, id: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.divide_mut(root) else { return };
        state.open = id;
        state.anchor = None;
        if id.is_some() {
            self.stack_editing = None;
        }
        let Some(state) = self.divide_mut(root) else { return };
        let message = id.and_then(|id| state.plan.groups.iter().find(|g| g.id == id)).map(|g| g.message.clone()).unwrap_or_default();
        self.divide_editing = id.map(|id| (root.to_path_buf(), id));
        self.divide_message.update(cx, |input, cx| input.set_value(message, window, cx));
        cx.notify();
    }

    /// The message box changed: keep it in the group being edited.
    pub(super) fn divide_message_changed(&mut self, cx: &mut Context<Self>) {
        let Some((root, id)) = self.divide_editing.clone() else { return };
        let text = self.divide_message.read(cx).value().to_string();
        let Some(state) = self.divide_mut(&root) else { return };
        if let Some(group) = state.plan.groups.iter_mut().find(|g| g.id == id)
            && group.message != text
        {
            group.message = text;
            state.plan.save(&root);
            cx.notify();
        }
    }

    /// Whether an agent is at work in `root`, when nothing may be committed.
    pub(super) fn agent_working_in(&self, root: &Path) -> bool {
        self.projects.iter().enumerate().any(|(p, project)| {
            project.threads.iter().any(|t| t.is_active() && self.thread_checkout(p, t).is_some_and(|dir| super::git_panel::same_dir(&dir, root)))
        })
    }

    /// Have the agent propose groups for every change, replacing the ones there.
    fn divide_suggest(&mut self, root: &Path, cx: &mut Context<Self>) {
        let Some(state) = self.divides.get_mut(root) else { return };
        if state.suggesting.take().is_some() {
            cx.notify();
            return;
        }
        let Some(Ok(changes)) = state.changes.clone() else { return };
        let Some(spec) = self.settings.agents.get(self.settings.agent).cloned() else { return };
        let rules = self.settings.commit_instructions_text();
        let (key, root, dir) = (root.to_path_buf(), root.to_path_buf(), root.to_path_buf());
        let task = cx.spawn(async move |this, cx| {
            let (text, numbered, by_file) = digest(&changes, None);
            let prompt = suggest_prompt(&text, rules.as_deref(), git::stack::pr_template(&dir).as_deref(), by_file);
            let reply = cx.background_executor().spawn(crate::agent::ask_once(spec, dir, prompt, Vec::new())).await;
            let _ = this.update(cx, |s, cx| {
                let Some(state) = s.divides.get_mut(&root) else { return };
                state.suggesting = None;
                let branches = reply.as_deref().ok().and_then(read_branches);
                let Some(branches) = branches.filter(|b| !b.is_empty()) else {
                    let why = reply.err().unwrap_or_else(|| "The agent's reply wasn't a list of groups.".into());
                    s.show_toast("Couldn't suggest groups", Some(why.into()), None, cx);
                    cx.notify();
                    return;
                };
                let (undo, stack) = (state.plan.undo.take(), state.plan.stack.take());
                state.plan = Plan::default();
                (state.plan.undo, state.plan.stack) = (undo, stack);
                for branch in branches {
                    state.plan.add_branch(super::branch_prompt::tidy(&branch.name).unwrap_or_default());
                    if let Some(b) = state.plan.branches.last_mut() {
                        (b.title, b.body) = (branch.title, branch.body);
                    }
                    for (message, items) in branch.groups {
                        let i = state.plan.add_group(message);
                        let keys: Vec<LineKey> = items.iter().filter_map(|n| numbered.get(n.wrapping_sub(1))).flatten().cloned().collect();
                        state.plan.assign(&keys, Some(i));
                    }
                }
                state.plan.groups.retain(|g| !g.keys.is_empty());
                state.plan.prune_branches();
                tidy_branches(&mut state.plan);
                state.large = state.plan.groups.iter().filter(|g| files_in(&g.keys) > MAX_FILES).map(|g| g.id).collect();
                state.selected.clear();
                let first = state.plan.groups.first().map(|g| g.id);
                let note = if by_file { Some("There were too many lines to split, so whole files were grouped.".into()) } else { None };
                let title = format!("Suggested {} branch{}", state.plan.branches.len(), if state.plan.branches.len() == 1 { "" } else { "es" });
                s.stack_editing = None;
                s.show_notice(super::toast::ToastKind::Success, title, note, None, cx);
                // Opened on the next frame, which has the window the message box needs.
                s.divide_open_pending = Some((root.clone(), first));
                s.divide_changed(&root, cx);
            });
        });
        if let Some(state) = self.divides.get_mut(&key) {
            state.suggesting = Some(task);
        }
        cx.notify();
    }

    /// Have the agent break down the suggested groups that change too many files.
    pub(super) fn divide_break_down_large(&mut self, root: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let large = self.divides.get_mut(root).map(|s| std::mem::take(&mut s.large)).unwrap_or_default();
        for id in large {
            self.divide_break_down(root, id, window, cx);
        }
    }

    /// Have the agent split group `id` into smaller groups, in its place.
    fn divide_break_down(&mut self, root: &Path, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.divides.get_mut(root) else { return };
        if state.breaking.remove(&id).is_some() {
            cx.notify();
            return;
        }
        let Some(Ok(changes)) = state.changes.clone() else { return };
        let Some(group) = state.plan.groups.iter().find(|g| g.id == id) else { return };
        let (keys, message) = (group.keys.clone(), group.message.clone());
        let Some(spec) = self.settings.agents.get(self.settings.agent).cloned() else { return };
        let rules = self.settings.commit_instructions_text();
        let (key, root, dir) = (root.to_path_buf(), root.to_path_buf(), root.to_path_buf());
        let task = cx.spawn_in(window, async move |this, cx| {
            let (text, numbered, by_file) = digest(&changes, Some(&keys));
            let prompt = break_down_prompt(&text, &message, rules.as_deref(), by_file);
            let reply = cx.background_executor().spawn(crate::agent::ask_once(spec, dir, prompt, Vec::new())).await;
            let _ = this.update_in(cx, |s, window, cx| {
                let Some(state) = s.divides.get_mut(&root) else { return };
                if state.breaking.remove(&id).is_none() {
                    return;
                }
                let groups = reply.as_deref().ok().and_then(read_groups);
                let Some(groups) = groups.filter(|g| g.len() > 1) else {
                    let why = match reply {
                        Err(why) => why,
                        Ok(_) => "The agent didn't find a way to split it.".into(),
                    };
                    s.show_toast("Couldn't break the group down", Some(why.into()), None, cx);
                    cx.notify();
                    return;
                };
                let parts = groups
                    .into_iter()
                    .map(|(message, items)| (message, items.iter().filter_map(|n| numbered.get(n.wrapping_sub(1))).flatten().cloned().collect()))
                    .collect();
                let made = state.plan.split_group(id, parts);
                if made.len() < 2 {
                    s.show_toast("Couldn't break the group down", Some("The agent put everything back in one group.".into()), None, cx);
                    s.divide_changed(&root, cx);
                    return;
                }
                tidy_branches(&mut state.plan);
                state.picked.remove(&id);
                state.selected.clear();
                let open = state.open == Some(id);
                s.show_notice(super::toast::ToastKind::Success, format!("Split into {} commits", made.len()), None, None, cx);
                if open {
                    s.divide_open_group(&root, made.first().copied(), window, cx);
                }
                s.divide_changed(&root, cx);
            });
        });
        if let Some(state) = self.divides.get_mut(&key) {
            state.breaking.insert(id, task);
        }
        cx.notify();
    }

    /// Have the agent write group `id`'s message from its lines.
    fn divide_write_message(&mut self, root: &Path, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.divides.get_mut(root) else { return };
        if state.writing.remove(&id).is_some() {
            cx.notify();
            return;
        }
        let (Some(Ok(changes)), Some(group)) = (state.changes.clone(), state.plan.groups.iter().find(|g| g.id == id)) else { return };
        let Some(spec) = self.settings.agents.get(self.settings.agent).cloned() else { return };
        let patch = group_patch(&changes, &group.keys);
        if patch.is_empty() {
            return;
        }
        let prompt = match self.settings.commit_instructions_text() {
            Some(rules) => super::git_panel::commit_prompt_with(&rules, &patch),
            None => super::git_panel::commit_prompt(&patch),
        };
        let (key, root, dir) = (root.to_path_buf(), root.to_path_buf(), root.to_path_buf());
        let task = cx.spawn_in(window, async move |this, cx| {
            let reply = cx.background_executor().spawn(crate::agent::ask_once(spec, dir, prompt, Vec::new())).await;
            let _ = this.update_in(cx, |s, window, cx| {
                let Some(state) = s.divides.get_mut(&root) else { return };
                state.writing.remove(&id);
                match reply.map(|r| super::git_panel::tidy_commit_message(&r)) {
                    Ok(Some(message)) => {
                        if let Some(group) = state.plan.groups.iter_mut().find(|g| g.id == id) {
                            group.message = message.clone();
                        }
                        if s.divide_editing.as_ref().is_some_and(|(r, g)| *r == root && *g == id) {
                            s.divide_message.update(cx, |input, cx| input.set_value(message, window, cx));
                        }
                        s.divide_changed(&root, cx);
                    }
                    Ok(None) => s.show_toast("Couldn't write the message", Some("The agent didn't write one.".into()), None, cx),
                    Err(error) => s.show_toast("Couldn't write the message", Some(error.into()), None, cx),
                }
                cx.notify();
            });
        });
        if let Some(state) = self.divides.get_mut(&key) {
            state.writing.insert(id, task);
        }
        cx.notify();
    }

    /// A click on the group at place `at`: open it (or close it, when it's
    /// open), or with ⇧ pick every group from the last one clicked to it, or
    /// with ⌘ add it to the picked ones or take it out, to commit them together.
    pub(super) fn divide_click_group(&mut self, root: &Path, at: usize, modifiers: Modifiers, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.divides.get_mut(root) else { return };
        let Some(id) = state.plan.groups.get(at).map(|g| g.id) else { return };
        if modifiers.shift || modifiers.platform {
            if modifiers.shift {
                let from = state.group_anchor.filter(|a| *a < state.plan.groups.len()).unwrap_or(at);
                let (a, b) = (from.min(at), from.max(at));
                state.picked = state.plan.groups[a..=b].iter().map(|g| g.id).collect();
            } else if !state.picked.remove(&id) {
                state.picked.insert(id);
            }
            if !modifiers.shift {
                state.group_anchor = Some(at);
            }
            cx.notify();
            return;
        }
        state.picked.clear();
        state.group_anchor = Some(at);
        self.divide_open_group(root, if open { None } else { Some(id) }, window, cx);
    }

    /// Commit groups `ids`, top to bottom. With `all`, an undo point is kept
    /// so they can be taken back together.
    pub(super) fn divide_commit(&mut self, root: &Path, ids: Vec<u64>, all: bool, cx: &mut Context<Self>) {
        let Some(state) = self.divides.get_mut(root) else { return };
        if state.committing || ids.is_empty() {
            return;
        }
        let mut work: Vec<(u64, String, HashSet<LineKey>)> = Vec::new();
        for id in &ids {
            let Some((n, group)) = state.plan.groups.iter().enumerate().find(|(_, g)| g.id == *id) else { continue };
            if group.keys.is_empty() {
                continue;
            }
            if group.message.trim().is_empty() {
                let why = format!("Group {} needs a message first. Write one, or have the agent write it.", n + 1);
                self.show_toast("Nothing was committed", Some(why.into()), None, cx);
                return;
            }
            work.push((*id, group.message.clone(), group.keys.iter().cloned().collect()));
        }
        if work.is_empty() {
            return;
        }
        state.committing = true;
        let root = root.to_path_buf();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let job = root.clone();
            let (done, undo, error) = cx
                .background_executor()
                .spawn(async move {
                    // Where to take back to, before the first of them.
                    let start = all.then(|| Some((core::changes(&job).ok()?.head, core::index_tree(&job).ok()?))).flatten();
                    let mut done: Vec<(u64, core::Made)> = Vec::new();
                    for (id, message, keys) in work {
                        match core::commit_lines(&job, &keys, &message) {
                            Ok(made) => done.push((id, made)),
                            Err(error) => return (done, start, Some(error)),
                        }
                    }
                    (done, start, None)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(state) = s.divides.get_mut(&root) else { return };
                state.committing = false;
                let committed: HashSet<u64> = done.iter().map(|(id, _)| *id).collect();
                state.plan.groups.retain(|g| !committed.contains(&g.id));
                state.plan.prune_branches();
                state.picked.retain(|id| !committed.contains(id));
                state.group_anchor = None;
                if let (Some((before, index)), Some((_, last))) = (undo, done.last())
                    && done.len() > 1
                {
                    state.plan.undo = Some(core::UndoPoint { before, index, last: last.commit.clone(), count: done.len() });
                }
                if state.open.is_some_and(|id| committed.contains(&id)) {
                    state.open = None;
                    s.divide_editing = None;
                }
                match (error, done.len()) {
                    (Some(error), 0) => s.show_toast("Nothing was committed", Some(error.into()), None, cx),
                    (Some(error), n) => s.show_toast(format!("Committed {n}, then stopped"), Some(error.into()), None, cx),
                    (None, 1) => s.show_notice(super::toast::ToastKind::Success, "Committed", done.first().map(|(_, m)| format!("{} file{}", m.files, if m.files == 1 { "" } else { "s" }).into()), None, cx),
                    (None, n) => s.show_notice(super::toast::ToastKind::Success, format!("Made {n} commits"), Some("Undo takes them all back until you push.".into()), None, cx),
                }
                s.divide_changed(&root, cx);
                s.git_revision += 1;
                s.git_diffs.clear();
                s.refresh_git(cx);
                s.read_divide(root.clone(), cx);
            });
        })
        .detach();
    }

    /// Take back the commits the last Commit all made.
    fn divide_undo(&mut self, root: &Path, cx: &mut Context<Self>) {
        let Some(undo) = self.divides.get(root).and_then(|s| s.plan.undo.clone()) else { return };
        let job = root.to_path_buf();
        let root = root.to_path_buf();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { core::undo(&job, &undo.before, &undo.index, &undo.last) }).await;
            let _ = this.update(cx, |s, cx| {
                if let Some(state) = s.divides.get_mut(&root) {
                    state.plan.undo = None;
                }
                match result {
                    Ok(()) => s.show_notice(super::toast::ToastKind::Success, "Commits taken back", Some("The changes are uncommitted again, staged as they were.".into()), None, cx),
                    Err(error) => s.show_toast("Couldn't undo", Some(error.into()), None, cx),
                }
                s.divide_changed(&root, cx);
                s.git_revision += 1;
                s.git_diffs.clear();
                s.refresh_git(cx);
                s.read_divide(root.clone(), cx);
            });
        })
        .detach();
    }

    /// The rows the diff list shows: every file, or only group `open`'s lines.
    fn divide_items(changes: &Changes, plan: &Plan, open: Option<u64>) -> Vec<Item> {
        let keys = open.and_then(|id| plan.groups.iter().find(|g| g.id == id)).map(|g| &g.keys);
        let mut items = Vec::new();
        for (f, file) in changes.files.iter().enumerate() {
            if keys.is_some_and(|keys| !file.keys().any(|k| keys.contains(k))) {
                continue;
            }
            items.push(Item::File(f));
            if file.whole.is_some() {
                items.push(Item::Whole(f));
                continue;
            }
            for (h, hunk) in file.hunks.iter().enumerate() {
                if keys.is_some_and(|keys| !file.rows[hunk.clone()].iter().filter_map(Row::key).any(|k| keys.contains(k))) {
                    continue;
                }
                items.push(Item::Hunk(f, h));
                items.extend(hunk.clone().map(|r| Item::Line(f, r)));
            }
        }
        items
    }

    /// The keys an item stands for: a line's, a hunk's, a file's.
    fn item_keys(changes: &Changes, item: Item) -> Vec<LineKey> {
        match item {
            Item::File(f) | Item::Whole(f) => changes.files[f].keys().cloned().collect(),
            Item::Hunk(f, h) => {
                let file = &changes.files[f];
                file.rows[file.hunks[h].clone()].iter().filter_map(Row::key).cloned().collect()
            }
            Item::Line(f, r) => changes.files[f].rows[r].key().cloned().into_iter().collect(),
        }
    }

    /// A click on item `at`: pick it, add it with ⌘, or pick up to it with ⇧.
    fn divide_click(&mut self, root: &Path, items: &[Item], at: usize, modifiers: Modifiers, cx: &mut Context<Self>) {
        let Some(state) = self.divides.get_mut(root) else { return };
        let Some(Ok(changes)) = state.changes.clone() else { return };
        let keys = Self::item_keys(&changes, items[at]);
        if keys.is_empty() {
            return;
        }
        if modifiers.shift
            && let Some(anchor) = state.anchor.filter(|a| *a < items.len())
        {
            let (a, b) = (anchor.min(at), anchor.max(at));
            state.selected = items[a..=b].iter().flat_map(|i| Self::item_keys(&changes, *i)).collect();
        } else if modifiers.platform {
            let all_in = keys.iter().all(|k| state.selected.contains(k));
            for key in keys {
                if all_in {
                    state.selected.remove(&key);
                } else {
                    state.selected.insert(key);
                }
            }
            state.anchor = Some(at);
        } else {
            let same = state.selected.len() == keys.len() && keys.iter().all(|k| state.selected.contains(k));
            state.selected = if same { BTreeSet::new() } else { keys.into_iter().collect() };
            state.anchor = Some(at);
        }
        cx.notify();
    }

    fn divide_key(&mut self, root: &Path, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &event.keystroke.modifiers;
        if m.platform || m.control || m.alt {
            return;
        }
        let key = event.keystroke.key.as_str();
        match key {
            "escape" => {
                if let Some(state) = self.divide_mut(root) {
                    state.selected.clear();
                    state.anchor = None;
                }
                cx.notify();
            }
            "n" => self.divide_new_group(root, window, cx),
            "0" => self.divide_move(root, None, cx),
            _ => {
                if let Ok(n) = key.parse::<usize>()
                    && (1..=9).contains(&n)
                {
                    let count = self.divides.get(root).map_or(0, |s| s.plan.groups.len());
                    if n <= count {
                        self.divide_move(root, Some(n - 1), cx);
                    }
                }
            }
        }
    }

    pub(super) fn divide_view(&self, root: &Path, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(state) = self.divides.get(root) else {
            return empty(colors, IconName::Github, "Nothing to divide", "Open Divide & commit from the Changes page.").into_any_element();
        };
        let changes = match &state.changes {
            None => return col().size_full().items_center().justify_center().child(spinner(colors)).into_any_element(),
            Some(Err(error)) => return empty(colors, IconName::TriangleAlert, "Can't divide these changes", error.clone()).into_any_element(),
            Some(Ok(changes)) => changes.clone(),
        };
        let groups_panel = self.divide_groups(colors, root, state, &changes, window, cx);
        let body = if changes.files.is_empty() {
            col().flex_1().child(empty(colors, IconName::CircleCheck, "Nothing uncommitted", "Every change is committed.")).into_any_element()
        } else {
            self.divide_diff(colors, root, state, &changes, cx)
        };
        let root_key = root.to_path_buf();
        // Drag the line between the columns to resize them; double-click it for the default.
        let edge = div()
            .id("divide-edge")
            .flex_shrink_0()
            .w(px(6.))
            .ml(px(-3.))
            .mr(px(-3.))
            .h_full()
            .cursor_col_resize()
            .hover(|s| s.bg(rgb(colors.border)))
            .on_drag(DivideEdge, |edge, _, _, cx| cx.new(|_| edge.clone()))
            .on_click(cx.listener(|s, e: &ClickEvent, _, cx| {
                if e.click_count() == 2 {
                    s.settings.divide_groups_width = None;
                    let _ = s.settings.save();
                    cx.notify();
                }
            }));
        row()
            .id("divide-tab")
            .size_full()
            .items_start()
            .on_drag_move(cx.listener(|s, e: &DragMoveEvent<DivideEdge>, window, cx| {
                // The groups' left edge stays put; the diff keeps room to read.
                let max = (f32::from(e.bounds.size.width) - 280.).max(crate::settings::DIVIDE_GROUPS_MIN);
                let w = f32::from(e.event.position.x - e.bounds.left()).clamp(crate::settings::DIVIDE_GROUPS_MIN, max).round();
                let _ = window;
                if s.settings.divide_groups_width != Some(w) {
                    s.settings.divide_groups_width = Some(w);
                    s.divide_width_unsaved = true;
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|s, _, _, _| s.save_divide_width()))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|s, _, _, _| s.save_divide_width()))
            .track_focus(&state.focus)
            .key_context("Divide")
            .on_key_down(cx.listener(move |s, e: &KeyDownEvent, window, cx| s.divide_key(&root_key, e, window, cx)))
            .child(groups_panel)
            .child(edge)
            .child(col().flex_1().min_w_0().h_full().children(self.divide_selection_bar(colors, root, state, cx)).child(body))
            .into_any_element()
    }

    /// Above the diff, while lines are selected: where they can go.
    fn divide_selection_bar(&self, colors: Palette, root: &Path, state: &Divide, cx: &mut Context<Self>) -> Option<Div> {
        if state.selected.is_empty() {
            return None;
        }
        let n = state.selected.len();
        let mut bar = row()
            .flex_shrink_0()
            .flex_wrap()
            .gap_1()
            .px_3()
            .py(px(6.))
            .border_b_1()
            .border_color(rgb(colors.row_border))
            .bg(rgb(colors.panel))
            .text_size(px(crate::theme::scaled_ui(12.)))
            .child(label(colors, format!("{n} line{} selected · move to", if n == 1 { "" } else { "s" })));
        for (i, group) in state.plan.groups.iter().enumerate().take(9) {
            let root = root.to_path_buf();
            bar = bar.child(
                row()
                    .id(("divide-to", group.id))
                    .gap(px(4.))
                    .px(px(6.))
                    .h(px(20.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .child(div().size(px(8.)).rounded_full().bg(rgb(group_color(colors, group.id))))
                    .child(format!("{}", i + 1))
                    .on_click(cx.listener(move |s, _, _, cx| s.divide_move(&root, Some(i), cx))),
            );
        }
        let (new_root, none_root) = (root.to_path_buf(), root.to_path_buf());
        Some(
            bar.child(Button::new("divide-to-new").xsmall().ghost().label("New group  N").on_click(cx.listener(move |s, _, window, cx| s.divide_new_group(&new_root, window, cx))))
                .child(Button::new("divide-to-none").xsmall().ghost().label("Not in a commit  0").on_click(cx.listener(move |s, _, _, cx| s.divide_move(&none_root, None, cx)))),
        )
    }

    /// The groups down the left: each with its number, colour, message and
    /// Commit button; then the lines in none; then the open group's message.
    fn divide_groups(&self, colors: Palette, root: &Path, state: &Divide, changes: &Rc<Changes>, _window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let busy = state.committing || self.agent_working_in(root);
        let counts: Vec<(usize, usize)> = state
            .plan
            .groups
            .iter()
            .map(|g| (g.keys.len(), changes.files.iter().filter(|f| f.keys().any(|k| g.keys.contains(k))).count()))
            .collect();
        let assigned = state.plan.assignments();
        let loose = changes.keys().filter(|k| !assigned.contains_key(k)).count();
        let r = |root: &Path| root.to_path_buf();
        let mut panel = col()
            .id("divide-groups")
            .w(px(self.settings.divide_groups_width.unwrap_or(crate::settings::DIVIDE_GROUPS_WIDTH)))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(rgb(colors.row_border))
            .p_3()
            .gap_2();
        // Head: what this is, and the agent.
        let suggesting = state.suggesting.is_some();
        let sr = r(root);
        panel = panel.child(
            row()
                .gap_2()
                .child(div().flex_shrink_0().font_weight(FontWeight::SEMIBOLD).child("Divide & commit"))
                .child(div().flex_1())
                .child(
                    Button::new("divide-suggest")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Bot)
                        .loading(suggesting)
                        .label(if suggesting { "Suggesting…" } else { "Suggest" })
                        .tooltip("Have the agent split every change into branches and commits, and write the messages and pull requests. Replaces what's here.")
                        .on_click(cx.listener(move |s, _, _, cx| s.divide_suggest(&sr, cx))),
                ),
        );
        panel = panel.child(self.stack_base_row(colors, root, state, cx));
        panel = panel.children(self.stack_banner(colors, root, state, busy, cx));
        if state.dropped > 0 {
            let dr = r(root);
            panel = panel.child(
                row()
                    .gap_2()
                    .px_2()
                    .py(px(5.))
                    .rounded(px(5.))
                    .bg(rgb(colors.amber_tint))
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .child(div().flex_1().child(format!("{} line{} changed since you grouped them, so they're back in no commit.", state.dropped, if state.dropped == 1 { "" } else { "s" })))
                    .child(Button::new("divide-dropped-ok").xsmall().ghost().icon(IconName::Close).on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(state) = s.divides.get_mut(&dr) {
                            state.dropped = 0;
                        }
                        cx.notify();
                    }))),
            );
        }
        if let Some(undo) = &state.plan.undo {
            let ur = r(root);
            panel = panel.child(
                row()
                    .gap_2()
                    .px_2()
                    .py(px(5.))
                    .rounded(px(5.))
                    .bg(rgb(colors.blue_tint))
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .child(div().flex_1().child(format!("Made {} commits.", undo.count)))
                    .child(
                        Button::new("divide-undo")
                            .xsmall()
                            .label(format!("Undo these {}", undo.count))
                            .tooltip("Take them back: the changes stay, staged as they were before")
                            .on_click(cx.listener(move |s, _, _, cx| s.divide_undo(&ur, cx))),
                    ),
            );
        }
        panel = panel.children(self.stack_below(colors, state));
        let mut branches = state.plan.branches.iter().enumerate().peekable();
        for (i, group) in state.plan.groups.iter().enumerate() {
            // The headers up to this group's branch, empty branches' included.
            let at = state.plan.branches.iter().position(|b| b.id == group.branch).unwrap_or(0);
            while let Some((n, _)) = branches.next_if(|(n, _)| *n <= at) {
                panel = panel.child(self.stack_branch_header(colors, root, state, n, cx));
            }
            let (lines, files) = counts[i];
            let id = group.id;
            let open = state.open == Some(id);
            let picked = state.picked.contains(&id);
            let subject = group.message.lines().next().unwrap_or_default().to_string();
            let writing = state.writing.contains_key(&id);
            let breaking = state.breaking.contains_key(&id);
            let (or, cr, ur, dr, xr, br) = (r(root), r(root), r(root), r(root), r(root), r(root));
            panel = panel.child(
                col()
                    .id(("divide-group", id))
                    .ml(px(12.))
                    .gap_1()
                    .p_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(if open || picked { group_color(colors, id) } else { colors.border }))
                    .when(open, |s| s.bg(rgb(tint(colors, group_color(colors, id), 0.08))))
                    .when(picked, |s| s.bg(rgb(colors.selected)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |s, e: &ClickEvent, window, cx| s.divide_click_group(&or, i, e.modifiers(), open, window, cx)))
                    .child(
                        row()
                            .gap_2()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(18.))
                                    .rounded(px(4.))
                                    .bg(rgb(group_color(colors, id)))
                                    .text_color(rgb(colors.primary_text))
                                    .text_size(px(crate::theme::scaled_ui(11.)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(format!("{}", i + 1)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(subject.is_empty(), |s| s.text_color(rgb(colors.quiet)))
                                    .child(if breaking { "Breaking down…".to_string() } else if writing { "Writing the message…".to_string() } else if subject.is_empty() { "No message yet".to_string() } else { subject }),
                            )
                            .child(
                                Button::new(("divide-break", id))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Bot)
                                    .loading(breaking)
                                    .disabled(lines < 2 || busy)
                                    .tooltip(if breaking { "Breaking down… click to stop" } else { "Break down: have the agent split this into smaller commits, by module or area" })
                                    .on_click(cx.listener(move |s, _, window, cx| s.divide_break_down(&br, id, window, cx))),
                            )
                            .child(
                                Button::new(("divide-up", id))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::ChevronUp)
                                    .disabled(!state.plan.can_shift(i, true))
                                    .tooltip("Commit earlier; the first on its branch moves to the one before")
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        if let Some(state) = s.divides.get_mut(&ur) {
                                            state.plan.shift_group(i, true);
                                        }
                                        s.divide_changed(&ur, cx);
                                    })),
                            )
                            .child(
                                Button::new(("divide-down", id))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::ChevronDown)
                                    .disabled(!state.plan.can_shift(i, false))
                                    .tooltip("Commit later; the last on its branch moves to the one after")
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        if let Some(state) = s.divides.get_mut(&dr) {
                                            state.plan.shift_group(i, false);
                                        }
                                        s.divide_changed(&dr, cx);
                                    })),
                            )
                            .child(
                                Button::new(("divide-remove", id))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Close)
                                    .tooltip("Remove the group; its lines go back to no commit")
                                    .on_click(cx.listener(move |s, _, window, cx| {
                                        if let Some(state) = s.divides.get_mut(&xr) {
                                            state.plan.groups.retain(|g| g.id != id);
                                        }
                                        if open {
                                            s.divide_open_group(&xr, None, window, cx);
                                        }
                                        s.divide_changed(&xr, cx);
                                    })),
                            ),
                    )
                    .child(
                        row()
                            .gap_2()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .text_color(rgb(colors.muted))
                            .child(div().flex_1().child(format!("{lines} line{} · {files} file{}", if lines == 1 { "" } else { "s" }, if files == 1 { "" } else { "s" })))
                            .child(
                                Button::new(("divide-commit", id))
                                    .xsmall()
                                    .label("Commit")
                                    .disabled(busy || lines == 0)
                                    .tooltip(if busy { "Wait for the agent or the commit to finish" } else { "Commit this group's lines alone" })
                                    .on_click(cx.listener(move |s, _, _, cx| s.divide_commit(&cr, vec![id], false, cx))),
                            ),
                    ),
            );
        }
        for (n, _) in branches {
            panel = panel.child(self.stack_branch_header(colors, root, state, n, cx));
        }
        let (nr, nbr) = (r(root), r(root));
        panel = panel.child(
            row()
                .gap_1()
                .flex_wrap()
                .child(Button::new("divide-add").xsmall().ghost().icon(IconName::Plus).label("New group").on_click(cx.listener(move |s, _, window, cx| s.divide_new_group(&nr, window, cx))))
                .child(
                    Button::new("stack-add-branch")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Plus)
                        .label("New branch")
                        .tooltip("A branch on top of the others; picked groups move to it")
                        .on_click(cx.listener(move |s, _, window, cx| s.stack_new_branch(&nbr, window, cx))),
                )
                .child(div().flex_1())
                .child(label(colors, format!("{loose} line{} in no commit", if loose == 1 { "" } else { "s" }))),
        );
        let ids: Vec<u64> = state.plan.groups.iter().filter(|g| !g.keys.is_empty()).map(|g| g.id).collect();
        let picked_any = state.picked.iter().any(|id| ids.contains(id));
        // Groups picked with ⇧/⌘-click, in commit order.
        let picked: Vec<u64> = state.plan.groups.iter().filter(|g| state.picked.contains(&g.id) && !g.keys.is_empty()).map(|g| g.id).collect();
        if !picked.is_empty() {
            let (pr, clr) = (r(root), r(root));
            let n = picked.len();
            panel = panel.child(
                row()
                    .gap_2()
                    .child(
                        Button::new("divide-commit-picked")
                            .small()
                            .primary()
                            .flex_1()
                            .loading(state.committing)
                            .label(format!("Commit {n} selected"))
                            .disabled(busy)
                            .tooltip("Commit the picked groups, top to bottom, each as its own commit")
                            .on_click(cx.listener(move |s, _, _, cx| s.divide_commit(&pr, picked.clone(), true, cx))),
                    )
                    .child(Button::new("divide-unpick").small().ghost().label("Clear").on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(state) = s.divides.get_mut(&clr) {
                            state.picked.clear();
                            state.group_anchor = None;
                        }
                        cx.notify();
                    }))),
            );
        }
        panel = panel.children(self.stack_create_row(colors, root, state, !picked_any, busy, loose, cx));
        let ar = r(root);
        panel = panel.child(
            Button::new("divide-commit-all")
                .small()
                .ghost()
                .w_full()
                .label(if ids.len() > 1 { format!("Commit all {} to this branch only", ids.len()) } else { "Commit to this branch only".to_string() })
                .disabled(busy || ids.is_empty())
                .tooltip(if self.agent_working_in(root) { "An agent is working in this folder" } else { "Commit every group, top to bottom, on the branch that's checked out: no new branches or pull requests" })
                .on_click(cx.listener(move |s, _, _, cx| s.divide_commit(&ar, ids.clone(), true, cx))),
        );
        // The open group's message.
        if let Some(id) = state.open.filter(|id| state.plan.groups.iter().any(|g| g.id == *id)) {
            let writing = state.writing.contains_key(&id);
            let wr = r(root);
            panel = panel.child(
                col()
                    .gap_1()
                    .pt_2()
                    .border_t_1()
                    .border_color(rgb(colors.row_border))
                    .child(
                        row()
                            .child(div().flex_1().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.muted)).child("Commit message"))
                            .child(
                                Button::new("divide-write")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Bot)
                                    .loading(writing)
                                    .label(if writing { "Writing…" } else { "Write message" })
                                    .on_click(cx.listener(move |s, _, window, cx| s.divide_write_message(&wr, id, window, cx))),
                            ),
                    )
                    .child(Textarea::new(&self.divide_message).appearance(true)),
            );
        }
        panel = panel.children(self.stack_editor(colors, root, state));
        panel.child(
            div()
                .pt_2()
                .text_size(px(crate::theme::scaled_ui(11.5)))
                .text_color(rgb(colors.quiet))
                .line_height(relative(1.45))
                .child("Click lines (⇧ for a range, ⌘ to add), then press a group's number, N for a new group or 0 for none. Click a group to see only its lines; ⇧ or ⌘-click groups to commit several together."),
        )
    }

    /// The changes, each line tinted by its group, for picking.
    fn divide_diff(&self, colors: Palette, root: &Path, state: &Divide, changes: &Rc<Changes>, cx: &mut Context<Self>) -> AnyElement {
        let items = Rc::new(Self::divide_items(changes, &state.plan, state.open));
        if items.is_empty() {
            return col().flex_1().child(empty(colors, IconName::Inbox, "No lines in this group", "Select lines in all changes and press its number.")).into_any_element();
        }
        let height = crate::theme::editor_line_height().max(20.);
        let changes = changes.clone();
        let root = root.to_path_buf();
        uniform_list(
            SharedString::from(format!("divide-{}", root.display())),
            items.len(),
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                let colors = palette(cx);
                let Some(state) = s.divides.get(&root) else { return Vec::new() };
                let assigned = state.plan.assignments();
                let group_of = |key: &LineKey| assigned.get(key).map(|i| state.plan.groups[*i].id);
                range
                    .map(|at| {
                        let item = items[at];
                        let (items, root) = (items.clone(), root.clone());
                        let click = cx.listener(move |s, e: &ClickEvent, window, cx| {
                            // Keys go to the tab, for moving what's picked.
                            if let Some(focus) = s.divides.get(&root).map(|d| d.focus.clone()) {
                                window.focus(&focus, cx);
                            }
                            s.divide_click(&root, &items, at, e.modifiers(), cx)
                        });
                        let base = row().id(("divide-row", at)).h(px(height)).w_full().cursor_pointer().on_click(click);
                        match item {
                            Item::File(f) => {
                                let file = &changes.files[f];
                                let picked = file.keys().all(|k| state.selected.contains(k));
                                let full = file.path.to_string_lossy().into_owned();
                                let (name, dir) = split_path(&full);
                                // As the See diff tab heads each file.
                                base.px_3()
                                    .gap_2()
                                    .bg(rgb(if picked { colors.selected } else { colors.panel }))
                                    .when(at > 0, |s| s.border_t_1())
                                    .border_b_1()
                                    .border_color(rgb(colors.border))
                                    .hover(|s| s.bg(rgb(colors.hover)))
                                    .child(
                                        row()
                                            .flex_1()
                                            .min_w_0()
                                            .gap_1()
                                            .font_family(crate::theme::mono())
                                            .text_size(px(crate::theme::mono_size()))
                                            .child(div().flex_shrink_0().text_color(rgb(colors.text)).child(name.to_string()))
                                            .child(div().min_w_0().truncate().text_color(rgb(colors.quiet)).child(dir.to_string())),
                                    )
                                    .child(stat(colors, file.adds as u32, file.dels as u32))
                                    .into_any_element()
                            }
                            Item::Hunk(f, h) => {
                                let file = &changes.files[f];
                                let rows = &file.rows[file.hunks[h].clone()];
                                let first = rows.first().map(|r| match r {
                                    Row::Context { new, .. } | Row::Added { new, .. } => *new,
                                    Row::Removed { old, .. } => *old,
                                });
                                let picked = rows.iter().filter_map(Row::key).all(|k| state.selected.contains(k));
                                // The quiet band the See diff tab draws between hunks; a click picks the hunk.
                                base.px_3()
                                    .gap_2()
                                    .bg(rgb(if picked { colors.selected } else { colors.chrome }))
                                    .border_y_1()
                                    .border_color(rgb(colors.row_border))
                                    .text_size(px(crate::theme::scaled_ui(11.)))
                                    .text_color(rgb(colors.quiet))
                                    .child(format!("line {}", first.unwrap_or(1)))
                                    .child(div().flex_1())
                                    .child(div().text_color(rgb(colors.muted)).child("click to pick the hunk"))
                                    .into_any_element()
                            }
                            Item::Whole(f) => {
                                let file = &changes.files[f];
                                let key = file.whole.clone().unwrap_or_else(|| LineKey { path: String::new(), sign: '*', text: String::new(), nth: 0 });
                                let what = match &file.kind {
                                    FileKind::Deleted => "Deleted".to_string(),
                                    FileKind::Renamed(from) => format!("Renamed from {}", from.display()),
                                    _ => "Binary or not splittable".to_string(),
                                };
                                let group = group_of(&key);
                                let picked = state.selected.contains(&key);
                                base.pl(px(10.))
                                    .gap_2()
                                    .bg(rgb(if picked { colors.selected } else { group.map_or(colors.background, |g| tint(colors, group_color(colors, g), 0.12)) }))
                                    .child(div().w(px(4.)).h_full().when_some(group, |s, g| s.bg(rgb(group_color(colors, g)))))
                                    .child(div().text_color(rgb(colors.muted)).child(format!("{what} · taken as a whole")))
                                    .into_any_element()
                            }
                            Item::Line(f, r) => {
                                let file = &changes.files[f];
                                let row_data = &file.rows[r];
                                let (old_n, new_n, text, kind) = match row_data {
                                    Row::Context { old, new, text } => (Some(*old), Some(*new), text, 0),
                                    Row::Removed { old, text, .. } => (Some(*old), None, text, -1),
                                    Row::Added { new, text, .. } => (None, Some(*new), text, 1),
                                };
                                let text = syntax::expand_tabs_to(text, syntax::tab_width());
                                // Syntax colours from the side the line is on, as the See diff tab draws them.
                                let colours = state.colours.get(&file.path);
                                let side = match kind {
                                    -1 => colours.and_then(|c| c.0.as_ref()).zip(old_n),
                                    _ => colours.and_then(|c| c.1.as_ref()).zip(new_n),
                                };
                                let marks = side
                                    .and_then(|(styles, n)| styles.line(colors.dark, (n as usize).saturating_sub(1)))
                                    .filter(|marks| marks.iter().all(|(r, _)| r.end <= text.len() && text.is_char_boundary(r.end)))
                                    .unwrap_or_default();
                                let key = row_data.key();
                                let group = key.and_then(group_of);
                                let picked = key.is_some_and(|k| state.selected.contains(k));
                                let bg = match kind {
                                    _ if picked => Some(colors.selected),
                                    1 => Some(colors.green_tint),
                                    -1 => Some(colors.red_tint),
                                    _ => None,
                                };
                                let bar = match kind {
                                    1 => Some(colors.green),
                                    -1 => Some(colors.red),
                                    _ => None,
                                };
                                base.font_family(crate::theme::editor_family())
                                    .text_size(px(crate::theme::editor_size()))
                                    .when_some(bg, |s, bg| s.bg(rgb(bg)))
                                    .when(key.is_none(), |s| s.cursor_default())
                                    // The group the line is in: its colour down the edge and behind the number.
                                    .child(div().w(px(4.)).h_full().flex_shrink_0().when_some(group, |s, g| s.bg(rgb(group_color(colors, g)))))
                                    .child(div().w(px(3.)).h_full().flex_shrink_0().when_some(bar, |s, c| s.bg(rgb(c))))
                                    .child(
                                        div()
                                            .w(px(52.))
                                            .h_full()
                                            .flex_shrink_0()
                                            .pr_3()
                                            .flex()
                                            .items_center()
                                            .justify_end()
                                            .when_some(group, |s, g| s.bg(rgb(tint(colors, group_color(colors, g), 0.22))))
                                            .text_color(rgb(colors.quiet))
                                            // Removed lines have no place in the new file, so no number.
                                            .children(new_n.map(|n| n.to_string())),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .pl_2()
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .text_color(rgb(colors.text))
                                            .child(StyledText::new(SharedString::from(text)).with_highlights(marks)),
                                    )
                                    .into_any_element()
                            }
                        }
                    })
                    .collect()
            }),
        )
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .track_scroll(&state.list)
        .flex_1()
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Suggested, read_branches, read_groups, suggest_prompt};

    #[test]
    fn reads_the_agents_groups() {
        let reply = "Here you go:\n{\"groups\":[{\"message\":\"feat: a\",\"items\":[1,\"3-5\"]},{\"message\":\"fix: b\",\"items\":[2]}]}";
        let groups = read_groups(reply).unwrap();
        assert_eq!(groups, vec![("feat: a".to_string(), vec![1, 3, 4, 5]), ("fix: b".to_string(), vec![2])]);
        assert!(read_groups("no json").is_none());
        assert!(suggest_prompt("[1] +x\n", None, None, false).contains("[1] +x"));
    }

    #[test]
    fn reads_the_agents_branches() {
        let reply = r#"{"branches":[{"name":"feat-a","title":"feat: a","body":"why","groups":[{"message":"feat: a","items":[1,"3-4"]}]},{"name":"empty","groups":[]}]}"#;
        assert_eq!(read_branches(reply).unwrap(), [Suggested { name: "feat-a".into(), title: "feat: a".into(), body: "why".into(), groups: vec![("feat: a".into(), vec![1, 3, 4])] }]);
        let flat = read_branches(r#"{"groups":[{"message":"fix: b","items":[2]}]}"#).unwrap();
        assert_eq!((flat.len(), flat[0].groups.len()), (1, 1), "groups alone are one branch");
        assert!(read_branches("}no{").is_none());
    }
}
