//! Stacks: divided changes committed on a chain of new branches, each made
//! into a pull request against the one below it. Commits only ever go on top
//! of what's there: no commit is rewritten, and the working tree is left as it
//! is but for bringing in newer commits of the base, which Git refuses where
//! they'd touch a file with changes. Before anything, commits, index and
//! files are backed up under `refs/chat/backup/`.
//!
//! What each branch is stacked on is kept in the repository's config as
//! `branch.<name>.chatbase`, which Git drops along with the branch.
use super::divide::{self, LineKey};
use super::{checked, command, joining, parse_worktrees, path, run, update_branch};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

/// Branches people share: never a pull request of a stack themselves.
const SHARED: &[&str] = &["main", "master", "trunk", "develop", "development", "dev", "staging", "production", "release"];

const BACKUPS: &str = "refs/chat/backup/";
/// Backups kept in a repository; older ones go as new ones are made.
const KEEP_BACKUPS: usize = 20;

/// A branch to make, with its commits: what each says and the lines it takes.
#[derive(Clone, Debug)]
pub struct Layer {
    pub name: String,
    pub title: String,
    pub body: String,
    pub commits: Vec<(String, HashSet<LineKey>)>,
}

/// A branch of a made stack, and what its pull request says.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rung {
    pub name: String,
    pub title: String,
    pub body: String,
    /// Its pull request's address, once there is one.
    #[serde(default)]
    pub url: Option<String>,
}

/// How to take a stack back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Undo {
    /// The branch that was checked out; `None` when detached.
    branch: Option<String>,
    /// The commit that was checked out.
    head: String,
    /// Where the first new branch starts, and the index there, as a tree.
    start: String,
    index: String,
    /// The branches made, lowest first, and the top one's last commit.
    made: Vec<String>,
    top: String,
    /// The branch that was given a base because the stack sits on it.
    adopted: Option<String>,
}

/// A stack as made here: its branches and how far publishing them has got.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stack {
    /// The branch the lowest pull request goes into.
    pub base: String,
    /// Every branch, lowest first, those already there included.
    pub rungs: Vec<Rung>,
    pub undo: Undo,
    pub backup: String,
    /// Worth telling: what couldn't be brought up to date, and so on.
    #[serde(default)]
    pub notes: Vec<String>,
    /// The branches are on the remote: too late to take it all back.
    #[serde(default)]
    pub pushed: bool,
    /// Every pull request is open.
    #[serde(default)]
    pub published: bool,
}

fn text(root: &Path, args: &[&str]) -> Result<String, String> {
    run(root, args).map(|o| String::from_utf8_lossy(o.trim_ascii_end()).into_owned())
}

fn top(dir: &Path) -> Result<PathBuf, String> {
    run(dir, &["rev-parse", "--show-toplevel"]).map(|o| path(o.trim_ascii_end()))
}

fn commit(root: &Path, rev: &str) -> Option<String> {
    text(root, &["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")]).ok()
}

fn local(root: &Path, branch: &str) -> Option<String> {
    commit(root, &format!("refs/heads/{branch}"))
}

fn checked_out(root: &Path) -> Option<String> {
    text(root, &["symbolic-ref", "-q", "--short", "HEAD"]).ok()
}

fn ancestor(root: &Path, a: &str, b: &str) -> bool {
    run(root, &["merge-base", "--is-ancestor", a, b]).is_ok()
}

fn count(root: &Path, args: &[&str]) -> usize {
    text(root, &[&["rev-list", "--count"], args].concat()).ok().and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// `wanted`, or `wanted-2`, `-3`… when there's a branch of the name here, on
/// `remote`, or among `taken`.
fn free_name(root: &Path, wanted: &str, remote: Option<&str>, taken: &[String]) -> Result<String, String> {
    (1..100)
        .map(|n| if n == 1 { wanted.to_owned() } else { format!("{wanted}-{n}") })
        .find(|n| !taken.contains(n) && local(root, n).is_none() && remote.is_none_or(|r| commit(root, &format!("refs/remotes/{r}/{n}")).is_none()))
        .ok_or_else(|| format!("Every name like {wanted} is taken."))
}

/// What `branch` is stacked on, when it was made as part of a stack.
fn base_of(root: &Path, branch: &str) -> Option<String> {
    text(root, &["config", "--get", &format!("branch.{branch}.chatbase")]).ok().filter(|b| !b.is_empty())
}

fn set_base(root: &Path, branch: &str, base: &str) -> Result<(), String> {
    run(root, &["config", &format!("branch.{branch}.chatbase"), base]).map(|_| ())
}

/// The branches stacked directly on `branch`.
fn stacked_on(root: &Path, branch: &str) -> Vec<String> {
    let listed = text(root, &["config", "--get-regexp", r"^branch\..*\.chatbase$"]).unwrap_or_default();
    listed
        .lines()
        .filter_map(|l| l.split_once(' '))
        .filter(|(_, base)| *base == branch)
        .filter_map(|(key, _)| key.strip_prefix("branch.")?.strip_suffix(".chatbase").map(str::to_owned))
        .filter(|b| local(root, b).is_some())
        .collect()
}

/// The stack `branch` tops, lowest first, and the branch it all goes into.
fn chain(root: &Path, branch: &str) -> Option<(Vec<String>, String)> {
    let mut names = vec![branch.to_owned()];
    let mut base = base_of(root, branch)?;
    // A base merged and deleted since isn't part of the stack any more.
    while let Some(below) = base_of(root, &base).filter(|_| local(root, &base).is_some() && !names.contains(&base)) {
        names.push(std::mem::replace(&mut base, below));
    }
    names.reverse();
    Some((names, base))
}

/// What a stack made now would sit on: the branches already there, lowest
/// first, that get pull requests too, and the branch it all goes into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Footing {
    pub below: Vec<String>,
    pub base: String,
    /// Commits here that no remote's `base` has, on `base` itself: they go
    /// in the first pull request.
    pub unpushed: usize,
}

/// Work out the footing for a stack into `base` from what's checked out.
pub fn footing(dir: &Path, base: &str) -> Result<Footing, String> {
    let root = top(dir)?;
    let head = commit(&root, "HEAD").ok_or("Make a first commit before stacking branches.")?;
    let own = |base: &str| {
        let glob = format!("--glob=refs/remotes/*/{base}");
        let known = !text(&root, &["for-each-ref", "--count=1", "--format=x", &format!("refs/remotes/*/{base}")]).unwrap_or_default().is_empty();
        if known { count(&root, &[&head, "--not", &glob]) } else { local(&root, base).map_or(0, |b| count(&root, &[&format!("{b}..{head}")])) }
    };
    let Some(current) = checked_out(&root) else {
        let own = own(base);
        return if own > 0 { Err(format!("No branch is checked out, and {own} commits here aren't on {base}. Make a branch for them first.")) } else { Ok(Footing { below: Vec::new(), base: base.into(), unpushed: 0 }) };
    };
    if let Some((below, into)) = chain(&root, &current) {
        let above = stacked_on(&root, &current);
        if let Some(above) = above.first() {
            return Err(format!("{current} is in the middle of a stack: {above} is on top of it. Switch to the top branch to add more."));
        }
        return Ok(Footing { below, base: into, unpushed: 0 });
    }
    let own = own(base);
    if current == base {
        return Ok(Footing { below: Vec::new(), base: base.into(), unpushed: own });
    }
    if own > 0 && SHARED.contains(&current.as_str()) {
        return Err(format!("You're on {current}, which has {own} commit{} {base} doesn't. Start from {current}, or switch to a branch of your own first.", if own == 1 { "" } else { "s" }));
    }
    Ok(Footing { below: if own > 0 { vec![current] } else { Vec::new() }, base: base.into(), unpushed: 0 })
}

/// Save commits, index and every file Git doesn't ignore as a commit under
/// `refs/chat/backup/`, touching none of them. Returns the ref.
pub fn backup(dir: &Path) -> Result<String, String> {
    let root = top(dir)?;
    let head = commit(&root, "HEAD").ok_or("There's nothing committed to back up yet.")?;
    let index = divide::index_tree(&root)?;
    let scratch = std::env::temp_dir().join(format!("chat-backup-{}-{}", std::process::id(), rand::random::<u64>()));
    let tree = (|| {
        let with = |args: &[&str]| checked(command(&root).env("GIT_INDEX_FILE", &scratch).args(args).output());
        with(&["read-tree", &index])?;
        with(&["add", "-A", "--", "."])?;
        with(&["write-tree"]).map(|o| String::from_utf8_lossy(o.trim_ascii_end()).into_owned())
    })();
    let _ = std::fs::remove_file(&scratch);
    let tree = tree?;
    let who = ["-c", "user.name=Chat", "-c", "user.email=chat@localhost"];
    // The message's second line is the branch, read back by `restore`.
    let branch = checked_out(&root).unwrap_or_default();
    let staged = text(&root, &[&who[..], &["commit-tree", &index, "-p", &head, "-m", "chat backup: index"]].concat())?;
    let saved = text(&root, &[&who[..], &["commit-tree", &tree, "-p", &head, "-p", &staged, "-m", &format!("chat backup\n{branch}")]].concat())?;
    let name = format!("{BACKUPS}{}-{:04x}", chrono::Local::now().format("%Y%m%d-%H%M%S"), rand::random::<u16>());
    run(&root, &["update-ref", &name, &saved])?;
    let all = text(&root, &["for-each-ref", "--sort=-refname", "--format=%(refname)", BACKUPS]).unwrap_or_default();
    for old in all.lines().skip(KEEP_BACKUPS) {
        let _ = run(&root, &["update-ref", "-d", old]);
    }
    Ok(name)
}

/// Put commits, index and files back as `backup` has them. What's there now
/// is backed up first. The branch that was checked out is again if it hasn't
/// moved; otherwise its old commits get a branch of their own. Returns the
/// branch it ended on.
pub fn restore(dir: &Path, backup_ref: &str) -> Result<String, String> {
    let root = top(dir)?;
    let tree = |rev: &str| text(&root, &["rev-parse", "--verify", "-q", &format!("{rev}^{{tree}}")]).map_err(|_| "That backup is gone.".to_string());
    let (files, staged) = (tree(backup_ref)?, tree(&format!("{backup_ref}^2"))?);
    let head = commit(&root, &format!("{backup_ref}^1")).ok_or("That backup is gone.")?;
    let branch = text(&root, &["log", "-1", "--format=%B", backup_ref])?.lines().nth(1).unwrap_or_default().to_owned();
    let now = backup(&root)?;
    let (now_files, now_staged) = (tree(&now)?, tree(&format!("{now}^2"))?);
    // With the index saying what's on disk, Git moves the files from one to the other.
    let moved = run(&root, &["read-tree", &now_files]).and_then(|_| {
        let _ = run(&root, &["update-index", "-q", "--refresh"]);
        run(&root, &["read-tree", "-m", "-u", &now_files, &files])
    });
    if let Err(error) = moved {
        let _ = run(&root, &["read-tree", &now_staged]);
        return Err(error);
    }
    let elsewhere = |b: &str| {
        run(&root, &["worktree", "list", "--porcelain"]).is_ok_and(|out| parse_worktrees(&out).iter().any(|w| w.branch.as_deref() == Some(b) && w.path.canonicalize().ok() != root.canonicalize().ok()))
    };
    let on = if !branch.is_empty() && local(&root, &branch).as_deref() == Some(&head) && !elsewhere(&branch) {
        branch
    } else {
        let name = free_name(&root, &format!("restored-{}", if branch.is_empty() { "work" } else { &branch }), None, &[])?;
        run(&root, &["branch", "--no-track", &name, &head])?;
        name
    };
    run(&root, &["symbolic-ref", "-m", "chat: restore backup", "HEAD", &format!("refs/heads/{on}")])?;
    run(&root, &["read-tree", &staged])?;
    let _ = run(&root, &["update-index", "-q", "--refresh"]);
    Ok(on)
}

/// Fetch one branch of `remote`, asking nobody for a password.
fn fetch_branch(root: &Path, remote: &str, branch: &str) -> Result<(), String> {
    let mut cmd = command(root);
    cmd.env("GIT_TERMINAL_PROMPT", "0").env("GIT_ASKPASS", "").env("SSH_ASKPASS", "").env("SSH_ASKPASS_REQUIRE", "never");
    cmd.args(["-c", "core.askPass=", "fetch", "--quiet", "--end-of-options", remote, &format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}")]);
    checked(cmd.output()).map(|_| ())
}

/// Commit `layers` on new branches, one on top of the other, over what's
/// checked out. All of it is made, or none: any failure puts back the branch,
/// index and files there were. Ends with the top branch checked out. With
/// `remote`, the base is brought up to date from it first.
pub fn build(dir: &Path, base: &str, remote: Option<&str>, layers: &[Layer]) -> Result<Stack, String> {
    let root = top(dir)?;
    if layers.is_empty() || layers.iter().any(|l| l.commits.is_empty()) {
        return Err("There's nothing to commit.".into());
    }
    if let Some(l) = layers.iter().find(|l| !super::valid_branch_name(&l.name)) {
        return Err(format!("“{}” can't be a branch name.", l.name));
    }
    if layers.iter().flat_map(|l| &l.commits).any(|(message, _)| message.trim().is_empty()) {
        return Err("Every commit needs a message.".into());
    }
    let git_dir = path(run(&root, &["rev-parse", "--absolute-git-dir"])?.trim_ascii_end());
    if let Some(state) = super::in_progress(&git_dir) {
        return Err(format!("Finish or abort the {} first.", state.name()));
    }
    // Refused before anything changes.
    footing(&root, base)?;
    let backup = backup(&root).map_err(|e| format!("Nothing was changed: the backup couldn't be made. {e}"))?;

    let mut notes = Vec::new();
    if let Some(remote) = remote {
        if let Err(e) = fetch_branch(&root, remote, base) {
            if commit(&root, &format!("refs/remotes/{remote}/{base}")).is_none() {
                return Err(format!("{base} isn't on {remote}, so nothing can be merged into it. Push it first. {e}"));
            }
            notes.push(format!("Couldn't check {remote} for a newer {base}, so the stack starts from your copy."));
        }
        // The local copy too, files and all when it's checked out.
        if local(&root, base).is_some()
            && let Err(e) = update_branch(&root, base)
        {
            notes.push(format!("{base} wasn't updated first: {}", e.lines().next().unwrap_or(&e)));
        }
    }
    let Footing { below, base, unpushed } = footing(&root, base)?;
    if unpushed > 0 {
        notes.push(format!("{unpushed} commit{} of yours on {base} {} in the first pull request.", if unpushed == 1 { "" } else { "s" }, if unpushed == 1 { "is" } else { "are" }));
    }
    let branch = checked_out(&root);
    let head = commit(&root, "HEAD").ok_or("Make a first commit before stacking branches.")?;
    let mut names: Vec<String> = Vec::new();
    for layer in layers {
        names.push(free_name(&root, &layer.name, remote, &names)?);
    }

    // The first branch: where we are, or on the newest base when nothing here
    // is missing from it and no changed file differs there.
    let mut started = false;
    if below.is_empty() && unpushed == 0 {
        let newest = remote.and_then(|r| commit(&root, &format!("refs/remotes/{r}/{base}"))).or_else(|| local(&root, &base));
        if let Some(newest) = newest.filter(|n| *n != head && ancestor(&root, &head, n)) {
            let mut cmd = command(&root);
            cmd.args(["switch", "-q", "--no-track", "-c", &names[0], &newest]);
            started = checked(cmd.output()).is_ok();
            if !started {
                notes.push(format!("{base} has newer commits that touch files you've changed, so the stack starts from where you were. GitHub shows any conflict on the pull request."));
            }
        }
    }
    let index = divide::index_tree(&root);
    let mut undo = Undo { branch, start: commit(&root, "HEAD").unwrap_or_else(|| head.clone()), head, index: index.clone().unwrap_or_default(), made: Vec::new(), top: String::new(), adopted: None };
    if started {
        undo.made.push(names[0].clone());
    }
    let made = (|| -> Result<(), String> {
        index?;
        for (i, (layer, name)) in layers.iter().zip(&names).enumerate() {
            if i > 0 || !started {
                run(&root, &["branch", "--no-track", name, "HEAD"])?;
                undo.made.push(name.clone());
                run(&root, &["symbolic-ref", "-m", "chat: stack", "HEAD", &format!("refs/heads/{name}")])?;
            }
            for (message, keys) in &layer.commits {
                divide::commit_lines(&root, keys, message)?;
            }
            let on = if i > 0 { &names[i - 1] } else { below.last().unwrap_or(&base) };
            set_base(&root, name, on)?;
        }
        if let [only] = &below[..]
            && base_of(&root, only).is_none()
        {
            set_base(&root, only, &base)?;
            undo.adopted = Some(only.clone());
        }
        undo.top = commit(&root, "HEAD").ok_or("The stack's last commit is missing.")?;
        Ok(())
    })();
    if let Err(error) = made {
        return Err(match take_back(&root, &undo) {
            Ok(()) => error,
            Err(e) => format!("{error}\nPutting things back also failed: {e}\nYour work is saved in {backup}."),
        });
    }
    let below = below.into_iter().map(|name| Rung { name, ..Default::default() });
    let new = layers.iter().zip(names).map(|(l, name)| {
        let commits: Vec<&str> = l.commits.iter().map(|(m, _)| m.trim()).collect();
        let (title, body) = pr_text(&name, &l.title, &l.body, &commits);
        Rung { name, title, body, url: None }
    });
    Ok(Stack { base, rungs: below.chain(new).collect(), undo, backup, notes, pushed: false, published: false })
}

/// A pull request's title and description: what was written, else what its commits say.
pub fn pr_text(branch: &str, title: &str, body: &str, commits: &[&str]) -> (String, String) {
    let subject = |m: &str| m.lines().next().unwrap_or_default().trim().to_owned();
    let title = match (title.trim(), commits) {
        ("", [only]) => subject(only),
        ("", _) => match branch.split_once('-') {
            Some((kind, rest)) => format!("{kind}: {}", rest.replace('-', " ")),
            None => branch.to_owned(),
        },
        (title, _) => title.to_owned(),
    };
    let body = match (body.trim(), commits) {
        ("", [only]) => only.split_once('\n').map(|(_, b)| b.trim().to_owned()).unwrap_or_default(),
        ("", _) => commits.iter().map(|m| format!("- {}", subject(m))).collect::<Vec<_>>().join("\n"),
        (body, _) => body.to_owned(),
    };
    (title, body)
}

/// Back to the branch, index and files from before `undo`'s branches, which go.
fn take_back(root: &Path, undo: &Undo) -> Result<(), String> {
    // Let go of the top branch first, so moving HEAD moves no branch.
    run(root, &["update-ref", "-m", "reset (chat): undo stack", "--no-deref", "HEAD", &undo.start])?;
    let original = match &undo.branch {
        Some(b) => format!("refs/heads/{b}"),
        None => String::new(),
    };
    if !undo.index.is_empty() {
        run(root, &["read-tree", &undo.index])?;
        let _ = run(root, &["update-index", "-q", "--refresh"]);
    }
    if undo.start != undo.head {
        // HEAD is loose at the start now: a real switch takes the files back too.
        let mut args = vec!["switch", "-q"];
        match &undo.branch {
            Some(b) => args.push(b),
            None => args.extend(["--detach", undo.head.as_str()]),
        }
        run(root, &args)?;
    } else if !original.is_empty() {
        run(root, &["symbolic-ref", "-m", "chat: undo stack", "HEAD", &original])?;
    }
    for name in undo.made.iter().rev() {
        run(root, &["branch", "-q", "-D", name])?;
    }
    if let Some(name) = &undo.adopted {
        let _ = run(root, &["config", "--unset", &format!("branch.{name}.chatbase")]);
    }
    Ok(())
}

/// Take a stack back while nothing has been added to it and it isn't pushed:
/// its changes are uncommitted again, staged as they were.
pub fn undo(dir: &Path, stack: &Stack) -> Result<(), String> {
    let root = top(dir)?;
    let undo = &stack.undo;
    if stack.pushed || undo.made.iter().any(|b| !text(&root, &["for-each-ref", "--count=1", "--format=x", &format!("refs/remotes/*/{b}")]).unwrap_or_default().is_empty()) {
        return Err("The branches are pushed already.".into());
    }
    if checked_out(&root).as_ref() != undo.made.last() || commit(&root, "HEAD").as_ref() != Some(&undo.top) {
        return Err("Something was committed or switched since, so the stack can't be taken back here.".into());
    }
    if let Some(b) = &undo.branch
        && local(&root, b).as_ref() != Some(&undo.head)
    {
        return Err(format!("{b} has moved since, so the stack can't be taken back here."));
    }
    take_back(&root, undo)
}

/// Push the stack's branches together: all of them, or none.
pub fn push(dir: &Path, remote: &str, branches: &[String]) -> Result<(), String> {
    let root = top(dir)?;
    let mut cmd = command(&root);
    cmd.env("GIT_TERMINAL_PROMPT", "0").args(["push", "--atomic", "-u", remote]);
    cmd.args(branches.iter().map(|b| format!("refs/heads/{b}:refs/heads/{b}")));
    checked(cmd.output()).map(|_| ())
}

/// The messages of `branch`'s own commits, over `base` here or on `remote`, oldest first.
pub fn messages(dir: &Path, base: &str, branch: &str, remote: &str) -> Vec<String> {
    let base = [format!("refs/remotes/{remote}/{base}"), format!("refs/heads/{base}")].into_iter().find(|b| commit(dir, b).is_some());
    let Some(base) = base else { return Vec::new() };
    let out = text(dir, &["log", "--reverse", "--no-merges", "--format=%B%x00", &format!("{base}..refs/heads/{branch}")]).unwrap_or_default();
    out.split('\0').map(|m| m.trim().to_owned()).filter(|m| !m.is_empty()).collect()
}

/// The branch checked out in `dir`.
pub fn current(dir: &Path) -> Option<String> {
    checked_out(dir)
}

pub fn is_local(dir: &Path, branch: &str) -> bool {
    local(dir, branch).is_some()
}

/// Whether tracked files have no uncommitted changes.
pub fn clean(dir: &Path) -> bool {
    text(dir, &["status", "--porcelain", "--untracked-files=no"]).is_ok_and(|s| s.is_empty())
}

/// What became of a merged stack's branches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cleaned {
    pub deleted: Vec<String>,
    /// Branches still here, and why.
    pub kept: Vec<(String, String)>,
    pub on: Option<String>,
}

/// After `merged` (branches, each with the commit that was merged) went into
/// `base`: bring `base` up to date, switch to it if one of them is checked
/// out, and delete them here and on `remote`. One with commits that weren't
/// merged is kept, and so are uncommitted changes. `needed` are branches
/// other pull requests go into, which stay on the remote.
pub fn clean_up(dir: &Path, base: &str, remote: &str, merged: &[(String, String)], needed: &HashSet<String>) -> Result<Cleaned, String> {
    let root = top(dir)?;
    fetch_branch(&root, remote, base)?;
    let newest = format!("refs/remotes/{remote}/{base}");
    let tip = commit(&root, &newest).ok_or_else(|| format!("{base} isn't on {remote}."))?;
    let mut out = Cleaned::default();
    let current = checked_out(&root);
    let mut stay: Option<String> = None;
    match local(&root, base) {
        Some(old) if old != tip && ancestor(&root, &old, &tip) => {
            let at = run(&root, &["worktree", "list", "--porcelain"]).ok().and_then(|o| parse_worktrees(&o).into_iter().find(|w| w.branch.as_deref() == Some(base)).map(|w| w.path));
            let moved = match at {
                Some(at) => checked(joining(&at).args(["merge", "--ff-only", "-q", "--end-of-options", &newest]).output()).map(|_| ()),
                None => run(&root, &["update-ref", "-m", "chat: stack merged", &format!("refs/heads/{base}"), &tip, &old]).map(|_| ()),
            };
            if let Err(e) = moved {
                stay = Some(format!("your {base} couldn't be updated: {}", e.lines().next().unwrap_or(&e)));
            }
        }
        // Without the merge in it, switching would put the old files back.
        Some(old) if !ancestor(&root, &tip, &old) => stay = Some(format!("your {base} has commits {remote}'s doesn't")),
        _ => {}
    }
    if let Some(on) = current.filter(|c| merged.iter().any(|(b, _)| b == c)) {
        if stay.is_none() {
            let switched = if local(&root, base).is_some() { run(&root, &["switch", "-q", base]) } else { run(&root, &["switch", "-q", "-c", base, "--track", &format!("{remote}/{base}")]) };
            match switched {
                Ok(_) => out.on = Some(base.to_owned()),
                Err(_) => stay = Some(format!("your uncommitted changes don't fit on {base} yet")),
            }
        }
        if let Some(why) = &stay {
            out.kept.push((on, why.clone()));
        }
    }
    for (name, was) in merged {
        if out.kept.iter().any(|(b, _)| b == name) {
            continue;
        }
        if let Some(now) = local(&root, name) {
            if now != *was && !ancestor(&root, &now, was) {
                out.kept.push((name.clone(), "it has commits that weren't merged".into()));
                continue;
            }
            if let Err(e) = run(&root, &["branch", "-q", "-D", name]) {
                out.kept.push((name.clone(), e.lines().next().unwrap_or(&e).to_owned()));
                continue;
            }
        }
        if needed.contains(name) {
            out.kept.push((format!("{remote}/{name}"), "another pull request goes into it".into()));
            continue;
        }
        // Only if the remote's is still what was merged. GitHub may have deleted it already.
        let mut cmd = command(&root);
        cmd.env("GIT_TERMINAL_PROMPT", "0").args(["push", "-q", &format!("--force-with-lease=refs/heads/{name}:{was}"), remote, &format!(":refs/heads/{name}")]);
        match checked(cmd.output()) {
            Err(_) if checked(command(&root).env("GIT_TERMINAL_PROMPT", "0").args(["ls-remote", "--exit-code", remote, &format!("refs/heads/{name}")]).output()).is_ok() => {
                out.kept.push((format!("{remote}/{name}"), "it changed after the merge".into()));
                continue;
            }
            _ => {
                let _ = run(&root, &["update-ref", "-d", &format!("refs/remotes/{remote}/{name}")]);
            }
        }
        out.deleted.push(name.clone());
    }
    Ok(out)
}

/// The remotes to push a stack to, likeliest first, with their addresses.
pub fn remotes(dir: &Path) -> Vec<(String, String)> {
    let Ok(root) = top(dir) else { return Vec::new() };
    let preferred = text(&root, &["config", "--get", "remote.pushDefault"]).unwrap_or_else(|_| "origin".into());
    let mut names: Vec<String> = text(&root, &["remote"]).unwrap_or_default().lines().map(str::to_owned).collect();
    names.sort_by_key(|n| (*n != preferred, n != "origin"));
    // As written: a rewritten address (`insteadOf`) may no longer say whose repository it is.
    let written = |n: &str| ["pushurl", "url"].iter().find_map(|k| text(&root, &["config", "--get", &format!("remote.{n}.{k}")]).ok());
    names.into_iter().filter_map(|n| written(&n).map(|url| (n, url))).collect()
}

/// `owner/repo` (or `host/owner/repo` off github.com) in a remote's address.
/// A host with no dot is an ssh alias, taken to be GitHub.
pub fn repo_name(url: &str) -> Option<String> {
    let web = super::web_base(url)?;
    let (host, path) = web.strip_prefix("https://")?.split_once('/')?;
    if path.split('/').count() != 2 {
        return None;
    }
    Some(if host == "github.com" || !host.contains('.') { path.to_owned() } else { format!("{host}/{path}") })
}

/// The branch `remote` calls its default, as last heard, else a usual name that's there.
pub fn default_branch(dir: &Path, remote: Option<&str>) -> Option<String> {
    let root = top(dir).ok()?;
    let said = remote.and_then(|r| text(&root, &["symbolic-ref", "-q", "--short", &format!("refs/remotes/{r}/HEAD")]).ok()?.strip_prefix(&format!("{r}/")).map(str::to_owned));
    said.or_else(|| ["main", "master"].into_iter().find(|b| local(&root, b).is_some()).map(str::to_owned)).or_else(|| checked_out(&root))
}

/// The repository's pull request template, if it has one.
pub fn pr_template(root: &Path) -> Option<String> {
    [".github", "", "docs"]
        .iter()
        .filter_map(|d| std::fs::read_dir(root.join(d)).ok())
        .flat_map(|d| d.flatten())
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case("pull_request_template.md") && e.path().is_file())
        .and_then(|e| std::fs::read_to_string(e.path()).ok())
        .filter(|t| !t.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Repo(PathBuf);
    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl Repo {
        /// A clone of a bare remote, with one commit on main in both.
        fn new() -> Repo {
            let base = std::env::temp_dir().join(format!("chat-stack-test-{}-{:x}", std::process::id(), rand::random::<u64>()));
            std::fs::create_dir_all(&base).unwrap();
            let repo = Repo(base.canonicalize().unwrap());
            run(&repo.0, &["init", "-q", "--bare", "-b", "main", "remote.git"]).unwrap();
            run(&repo.0, &["clone", "-q", "remote.git", "work"]).unwrap();
            repo.setup("work");
            repo.write("a.txt", "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n");
            repo.write("b.txt", "bee\n");
            repo.git(&["switch", "-q", "-C", "main"]);
            repo.commit("first");
            repo.git(&["push", "-q", "-u", "origin", "main"]);
            repo
        }
        fn setup(&self, dir: &str) {
            for (k, v) in [("user.email", "t@t"), ("user.name", "t"), ("commit.gpgsign", "false")] {
                run(&self.0.join(dir), &["config", k, v]).unwrap();
            }
        }
        fn dir(&self) -> PathBuf {
            self.0.join("work")
        }
        fn git(&self, args: &[&str]) -> String {
            text(&self.dir(), args).unwrap()
        }
        fn write(&self, name: &str, body: &str) {
            std::fs::write(self.dir().join(name), body).unwrap();
        }
        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.dir().join(name)).unwrap()
        }
        fn commit(&self, message: &str) {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "-m", message]);
        }
        /// Someone else pushes `body` as `name` to main.
        fn elsewhere(&self, name: &str, body: &str) {
            let _ = std::fs::remove_dir_all(self.0.join("other"));
            run(&self.0, &["clone", "-q", "remote.git", "other"]).unwrap();
            self.setup("other");
            let other = self.0.join("other");
            std::fs::write(other.join(name), body).unwrap();
            run(&other, &["add", "-A"]).unwrap();
            run(&other, &["commit", "-q", "-m", "theirs"]).unwrap();
            run(&other, &["push", "-q", "origin", "main"]).unwrap();
        }
        /// Everything that must come back: branch, commit, status, files.
        fn state(&self) -> (String, String, String, String, String) {
            (self.git(&["rev-parse", "--abbrev-ref", "HEAD"]), self.git(&["rev-parse", "HEAD"]), self.git(&["status", "--porcelain"]), self.git(&["branch", "--format=%(refname) %(objectname)"]), self.git(&["diff"]))
        }
        fn layer(&self, name: &str, commits: &[(&str, &[&str])]) -> Layer {
            let changes = divide::changes(&self.dir()).unwrap();
            let commits = commits.iter().map(|(m, texts)| (m.to_string(), changes.keys().filter(|k| texts.iter().any(|t| k.text == *t || k.path == *t)).cloned().collect())).collect();
            Layer { name: name.into(), title: String::new(), body: String::new(), commits }
        }
    }

    /// Two edits in one file, one staged, and a new file.
    fn edited() -> (Repo, Vec<Layer>) {
        let repo = Repo::new();
        repo.write("a.txt", "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n");
        repo.git(&["add", "a.txt"]);
        repo.write("a.txt", "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\nEIGHT\n");
        repo.write("new.txt", "fresh\n");
        let layers = layers(&repo);
        (repo, layers)
    }

    fn layers(repo: &Repo) -> Vec<Layer> {
        vec![repo.layer("feat-one", &[("feat: one", &["one", "ONE"]), ("feat: new\n\nwhy", &["new.txt"])]), repo.layer("fix-eight", &[("fix: eight", &["eight", "EIGHT"])])]
    }

    #[test]
    fn stacks_branches_and_takes_them_back() {
        let (repo, layers) = edited();
        let before = repo.state();
        let mut stack = build(&repo.dir(), "main", Some("origin"), &layers).unwrap();
        assert_eq!(stack.rungs.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["feat-one", "fix-eight"]);
        assert_eq!((stack.rungs[0].title.as_str(), stack.rungs[0].body.as_str()), ("feat: one", "- feat: one\n- feat: new"));
        assert_eq!(stack.rungs[1].title, "fix: eight");
        assert_eq!(repo.git(&["rev-parse", "--abbrev-ref", "HEAD"]), "fix-eight");
        assert_eq!(repo.git(&["status", "--porcelain"]), "", "all of it is committed");
        assert_eq!(repo.git(&["log", "--format=%s", "main..HEAD"]), "fix: eight\nfeat: new\nfeat: one");
        assert_eq!(repo.git(&["log", "--format=%s", "main..feat-one"]), "feat: new\nfeat: one");
        assert!(repo.git(&["show", "feat-one:a.txt"]).ends_with("eight"), "the top's change isn't in the lower branch");
        assert_eq!(repo.read("a.txt"), "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\nEIGHT\n");

        undo(&repo.dir(), &stack).unwrap();
        assert_eq!(repo.state(), before, "undo leaves no trace");

        // Pushed, it can't be undone, but the backup still has everything.
        stack = build(&repo.dir(), "main", Some("origin"), &layers).unwrap();
        push(&repo.dir(), "origin", &["feat-one".into(), "fix-eight".into()]).unwrap();
        assert!(undo(&repo.dir(), &stack).is_err());
        repo.write("later.txt", "after the backup\n");
        assert_eq!(restore(&repo.dir(), &stack.backup).unwrap(), "main");
        let after = repo.state();
        assert_eq!((&after.0, &after.1, &after.2, &after.4), (&before.0, &before.1, &before.2, &before.4));
        assert!(!repo.dir().join("later.txt").exists(), "it wasn't there then");
        let newest = repo.git(&["for-each-ref", "--sort=-creatordate", "--format=%(refname)", BACKUPS]);
        assert!(newest.lines().any(|r| run(&repo.dir(), &["cat-file", "-e", &format!("{r}:later.txt")]).is_ok()), "but it was backed up before restoring");
    }

    #[test]
    fn your_own_commits_stay_as_the_bottom() {
        let repo = Repo::new();
        repo.git(&["switch", "-q", "-c", "feat-x"]);
        repo.write("x.txt", "x\n");
        repo.commit("feat: x");
        let tip = repo.git(&["rev-parse", "feat-x"]);
        repo.write("a.txt", "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\nEIGHT\n");
        let layers = vec![repo.layer("feat-one", &[("feat: one", &["one", "ONE"])])];
        let stack = build(&repo.dir(), "main", Some("origin"), &layers).unwrap();
        assert_eq!(stack.rungs.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["feat-x", "feat-one"]);
        assert_eq!(repo.git(&["rev-parse", "feat-x"]), tip, "its commits aren't touched");
        assert_eq!(repo.git(&["rev-parse", "feat-one^"]), tip);
        assert_eq!(repo.git(&["status", "--porcelain"]), " M a.txt", "what no commit took stays uncommitted");

        // More on top joins the same stack, whatever base is picked.
        let more = vec![repo.layer("fix-eight", &[("fix: eight", &["eight", "EIGHT"])])];
        let stack = build(&repo.dir(), "main", Some("origin"), &more).unwrap();
        assert_eq!(stack.rungs.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["feat-x", "feat-one", "fix-eight"]);
        // From the middle, it's refused.
        repo.git(&["switch", "-q", "feat-one"]);
        assert!(footing(&repo.dir(), "main").unwrap_err().contains("fix-eight"));
    }

    #[test]
    fn a_shared_branch_never_becomes_a_pull_request() {
        let repo = Repo::new();
        repo.git(&["push", "-q", "origin", "main:staging"]);
        repo.write("b.txt", "bees\n");
        repo.commit("on main");
        repo.git(&["fetch", "-q"]);
        assert!(footing(&repo.dir(), "staging").unwrap_err().contains("You're on main"));
        // On the base itself, its unpushed commits are carried and told about.
        assert_eq!(footing(&repo.dir(), "main").unwrap(), Footing { below: vec![], base: "main".into(), unpushed: 1 });
    }

    #[test]
    fn a_failure_puts_everything_back() {
        let (repo, mut layers) = edited();
        // The second branch wants a line the first already took.
        layers[1] = repo.layer("fix-eight", &[("fix: again", &["one", "ONE"])]);
        let before = repo.state();
        assert!(build(&repo.dir(), "main", Some("origin"), &layers).is_err());
        assert_eq!(repo.state(), before);
        // The same after moving to a newer base.
        repo.elsewhere("c.txt", "sea\n");
        repo.git(&["switch", "-q", "-c", "scratch"]);
        let before = repo.state();
        assert!(build(&repo.dir(), "main", Some("origin"), &layers).is_err());
        let after = repo.state();
        assert_eq!((&after.0, &after.1, &after.2, &after.4), (&before.0, &before.1, &before.2, &before.4));
        assert!(!repo.dir().join("c.txt").exists());
        assert!(!after.3.contains("feat-one"));
    }

    #[test]
    fn starts_from_the_newest_base_unless_it_overlaps() {
        let (repo, layers) = edited();
        repo.elsewhere("c.txt", "sea\n");
        let before = repo.state();
        let stack = build(&repo.dir(), "main", Some("origin"), &layers).unwrap();
        assert_eq!(repo.read("c.txt"), "sea\n");
        assert!(stack.notes.is_empty(), "{:?}", stack.notes);
        undo(&repo.dir(), &stack).unwrap();
        assert_eq!(repo.git(&["diff"]), before.4);

        let (repo, layers) = edited();
        repo.elsewhere("a.txt", "theirs\n");
        let old = repo.git(&["rev-parse", "HEAD"]);
        let stack = build(&repo.dir(), "main", Some("origin"), &layers).unwrap();
        assert_eq!(repo.git(&["rev-parse", "feat-one~2"]), old, "from where it was");
        assert!(!stack.notes.is_empty());
        assert!(repo.read("a.txt").starts_with("ONE\n"));
    }

    #[test]
    fn cleans_up_only_what_was_merged() {
        let (repo, layers) = edited();
        build(&repo.dir(), "main", Some("origin"), &layers).unwrap();
        let names = ["feat-one".to_string(), "fix-eight".to_string()];
        push(&repo.dir(), "origin", &names).unwrap();
        let merged: Vec<(String, String)> = names.iter().map(|n| (n.clone(), repo.git(&["rev-parse", n]))).collect();
        // GitHub merges it; then a commit goes on the lower branch here.
        repo.git(&["push", "-q", "origin", "fix-eight:main"]);
        repo.git(&["branch", "-q", "-f", "feat-one", "fix-eight"]);
        repo.write("wip.txt", "still going\n");
        let done = clean_up(&repo.dir(), "main", "origin", &merged, &HashSet::new()).unwrap();
        assert_eq!(done.on.as_deref(), Some("main"));
        assert_eq!(done.deleted, ["fix-eight"]);
        assert_eq!(done.kept[0].0, "feat-one");
        assert_eq!(repo.read("wip.txt"), "still going\n");
        assert_eq!(repo.git(&["rev-parse", "main"]), merged[1].1);
        assert_eq!(repo.git(&["ls-remote", "origin", "refs/heads/fix-eight"]), "");
        assert!(!repo.git(&["ls-remote", "origin", "refs/heads/feat-one"]).is_empty());
    }

    #[test]
    fn keeps_the_checkout_when_the_base_lacks_the_merge() {
        let (repo, layers) = edited();
        build(&repo.dir(), "main", Some("origin"), &layers).unwrap();
        push(&repo.dir(), "origin", &["feat-one".into(), "fix-eight".into()]).unwrap();
        let merged: Vec<(String, String)> = ["feat-one", "fix-eight"].iter().map(|n| (n.to_string(), repo.git(&["rev-parse", n]))).collect();
        repo.git(&["push", "-q", "origin", "fix-eight:main"]);
        // Main here has a commit of its own the remote lacks.
        let loose = repo.git(&["commit-tree", "main^{tree}", "-p", "main", "-m", "mine"]);
        repo.git(&["update-ref", "refs/heads/main", &loose]);
        let done = clean_up(&repo.dir(), "main", "origin", &merged, &HashSet::new()).unwrap();
        assert_eq!((done.on, done.kept[0].0.as_str()), (None, "fix-eight"));
        assert_eq!(done.deleted, ["feat-one"]);
        assert_eq!(repo.read("new.txt"), "fresh\n");
    }

    #[test]
    fn reads_repositories_from_remotes() {
        for (url, name) in [("git@personal:me/chat.git", Some("me/chat")), ("https://github.com/o/r", Some("o/r")), ("git@ghe.corp.com:o/r.git", Some("ghe.corp.com/o/r")), ("/tmp/remote.git", None)] {
            assert_eq!(repo_name(url).as_deref(), name, "{url}");
        }
    }
}
