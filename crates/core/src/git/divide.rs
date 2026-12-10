//! Divide & commit: every uncommitted change as lines that can be picked
//! into separate commits. A commit is built in a scratch index from HEAD plus
//! the lines picked, so the working tree is never touched and the real index
//! only moves for what was committed: whatever was staged and not committed
//! stays staged.
//!
//! A line is known by its `LineKey`: its file, whether it was added or
//! removed, its text, and which of that file's lines with the same sign and
//! text it is. Keys outlive edits elsewhere in the file and commits of other
//! lines, which is how picks are kept as the changes move under them.
use super::{checked, command, run, snapshot};
use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};
use std::{
    collections::{HashMap, HashSet},
    io::Write as _,
    path::{Path, PathBuf},
    process::Stdio,
};

/// One changed line, or a whole file that can't be split.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LineKey {
    pub path: String,
    /// `+` added, `-` removed, `*` the whole file.
    pub sign: char,
    pub text: String,
    /// Which of the file's lines with this sign and text it is, from 0.
    pub nth: u32,
}

/// How a file changed, which says whether it can be split.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileKind {
    Edited,
    Added,
    Deleted,
    /// Moved from the path given; taken as a whole.
    Renamed(PathBuf),
    /// Not text (or too unusual to split): taken as a whole.
    Binary,
}

/// A row of a file's diff, as the tab draws it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// Unchanged, shown around changes: its line in HEAD and now, from 1.
    Context { old: u32, new: u32, text: String },
    Removed { old: u32, text: String, key: LineKey },
    Added { new: u32, text: String, key: LineKey },
}

impl Row {
    pub fn key(&self) -> Option<&LineKey> {
        match self {
            Row::Removed { key, .. } | Row::Added { key, .. } => Some(key),
            Row::Context { .. } => None,
        }
    }
}

/// A file's uncommitted changes.
#[derive(Clone, Debug)]
pub struct FileChanges {
    pub path: PathBuf,
    pub kind: FileKind,
    /// The diff's rows, a few lines of context around each run of changes;
    /// empty for a file taken whole.
    pub rows: Vec<Row>,
    /// The rows of each hunk, a run of changes with its context.
    pub hunks: Vec<std::ops::Range<usize>>,
    /// The key that stands for the whole file, when it can't be split.
    pub whole: Option<LineKey>,
    /// Lines changed in the file, added and removed.
    pub adds: usize,
    pub dels: usize,
    /// The file at HEAD and on disk, for a file split by lines; for drawing.
    pub texts: Option<(String, String)>,
}

impl FileChanges {
    /// Every key in the file: its lines, or the one for the whole file.
    pub fn keys(&self) -> impl Iterator<Item = &LineKey> {
        self.whole.iter().chain(self.rows.iter().filter_map(Row::key))
    }
}

/// Everything uncommitted, as lines to pick, and which of them are staged.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    pub root: PathBuf,
    /// HEAD when read, so a commit made from it can tell HEAD hasn't moved.
    pub head: String,
    pub files: Vec<FileChanges>,
    /// Keys whose change is already in the index.
    pub staged: HashSet<LineKey>,
}

impl Changes {
    pub fn keys(&self) -> impl Iterator<Item = &LineKey> {
        self.files.iter().flat_map(FileChanges::keys)
    }
}

/// Lines of context kept around each run of changes.
const CONTEXT: usize = 3;
/// Bigger than this, a file is taken whole rather than read line by line.
const MAX_SPLIT_BYTES: usize = 2_000_000;

fn lossy(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Text that can be split by line: UTF-8, no NULs, not huge.
fn as_text(bytes: Option<Vec<u8>>) -> Option<String> {
    let bytes = bytes.unwrap_or_default();
    if bytes.len() > MAX_SPLIT_BYTES || bytes.iter().take(8000).any(|b| *b == 0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// A blob's bytes: `rev` is `HEAD:path` or `:path` for the index.
fn blob(root: &Path, rev: &str) -> Option<Vec<u8>> {
    run(root, &["cat-file", "blob", rev]).ok()
}

fn head(root: &Path) -> Result<String, String> {
    run(root, &["rev-parse", "--verify", "-q", "HEAD"])
        .map(|o| String::from_utf8_lossy(o.trim_ascii_end()).into_owned())
        .map_err(|_| "Make a first commit before dividing changes into more.".to_string())
}

/// The keys of the changes from `old` to `new`, in order, with the change's tag.
fn keyed<'a>(file: &str, old: &'a str, new: &'a str) -> Vec<(ChangeTag, &'a str, Option<LineKey>)> {
    let diff = TextDiff::from_lines(old, new);
    let mut seen: HashMap<(char, &str), u32> = HashMap::new();
    let mut out = Vec::new();
    for change in diff.iter_all_changes() {
        let value = change.value();
        let key = match change.tag() {
            ChangeTag::Equal => None,
            tag => {
                let sign = if tag == ChangeTag::Insert { '+' } else { '-' };
                let text = value.trim_end_matches(['\n', '\r']);
                let n = seen.entry((sign, text)).or_insert(0);
                let key = LineKey { path: file.to_owned(), sign, text: text.to_owned(), nth: *n };
                *n += 1;
                Some(key)
            }
        };
        out.push((change.tag(), value, key));
    }
    out
}

/// `old` with the changes toward `new` whose keys `chosen` takes, and no others.
pub fn build(file: &str, old: &str, new: &str, chosen: impl Fn(&LineKey) -> bool) -> String {
    let mut out = String::with_capacity(new.len().max(old.len()));
    let mut push = |line: &str| {
        // A line that ended the file without a newline, followed by another.
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(line);
    };
    for (tag, value, key) in keyed(file, old, new) {
        let take = key.as_ref().is_some_and(&chosen);
        match tag {
            ChangeTag::Equal => push(value),
            ChangeTag::Delete if !take => push(value),
            ChangeTag::Insert if take => push(value),
            _ => {}
        }
    }
    out
}

/// The rows a diff from `old` to `new` shows, with the hunks they make.
fn rows(file: &str, old: &str, new: &str) -> (Vec<Row>, Vec<std::ops::Range<usize>>, usize, usize) {
    let all = keyed(file, old, new);
    // Line numbers per change, from 1.
    let (mut o, mut n) = (0u32, 0u32);
    let numbered: Vec<(u32, u32)> = all
        .iter()
        .map(|(tag, _, _)| {
            match tag {
                ChangeTag::Equal => {
                    o += 1;
                    n += 1;
                }
                ChangeTag::Delete => o += 1,
                ChangeTag::Insert => n += 1,
            }
            (o, n)
        })
        .collect();
    let changed: Vec<usize> = all.iter().enumerate().filter(|(_, c)| c.0 != ChangeTag::Equal).map(|(i, _)| i).collect();
    let (mut rows, mut hunks) = (Vec::new(), Vec::new());
    let (mut adds, mut dels) = (0, 0);
    let mut i = 0;
    while i < changed.len() {
        // A hunk: changes no more than twice the context apart.
        let start = changed[i].saturating_sub(CONTEXT);
        let mut end = changed[i];
        while i + 1 < changed.len() && changed[i + 1] <= end + 2 * CONTEXT + 1 {
            i += 1;
            end = changed[i];
        }
        let end = (end + CONTEXT + 1).min(all.len());
        let first = rows.len();
        for j in start..end {
            let (tag, value, key) = &all[j];
            let text = value.trim_end_matches(['\n', '\r']).to_owned();
            let (old, new) = numbered[j];
            rows.push(match (tag, key) {
                (ChangeTag::Delete, Some(key)) => {
                    dels += 1;
                    Row::Removed { old, text, key: key.clone() }
                }
                (ChangeTag::Insert, Some(key)) => {
                    adds += 1;
                    Row::Added { new, text, key: key.clone() }
                }
                _ => Row::Context { old, new, text },
            });
        }
        hunks.push(first..rows.len());
        i += 1;
    }
    (rows, hunks, adds, dels)
}

/// How many of each (sign, text) a diff holds, to tell which of a file's
/// changes are already staged.
fn counts(file: &str, old: &str, new: &str) -> HashMap<(char, String), u32> {
    let mut out = HashMap::new();
    for (_, _, key) in keyed(file, old, new) {
        if let Some(k) = key {
            *out.entry((k.sign, k.text)).or_insert(0) += 1;
        }
    }
    out
}

/// Every uncommitted change in the checkout `dir` is in, as lines to pick.
pub fn changes(dir: &Path) -> Result<Changes, String> {
    let snap = snapshot(dir)?;
    let root = snap.root.clone();
    let head = head(&root)?;
    if snap.entries.iter().any(|e| e.conflict()) {
        return Err("Settle the conflicts before dividing changes.".into());
    }
    let mut files = Vec::new();
    let mut staged = HashSet::new();
    for entry in &snap.entries {
        let name = lossy(&entry.path);
        let on_disk = std::fs::symlink_metadata(root.join(&entry.path)).ok();
        let deleted = on_disk.is_none();
        let symlink = on_disk.as_ref().is_some_and(|m| m.file_type().is_symlink());
        let in_head = run(&root, &["cat-file", "-e", &format!("HEAD:{name}")]).is_ok();
        let whole_key = |sign| LineKey { path: name.clone(), sign, text: String::new(), nth: 0 };
        let whole = |kind: FileKind| FileChanges {
            path: entry.path.clone(),
            kind,
            rows: Vec::new(),
            hunks: Vec::new(),
            whole: Some(whole_key('*')),
            adds: entry.unstaged_stat.or(entry.staged_stat).map_or(0, |s| s.0 as usize),
            dels: entry.unstaged_stat.or(entry.staged_stat).map_or(0, |s| s.1 as usize),
            texts: None,
        };
        // Fully staged, a whole file's change counts as staged.
        let index_matches_disk = entry.worktree == b'.' && !entry.untracked();
        if let Some(from) = &entry.original {
            files.push(whole(FileKind::Renamed(from.clone())));
            if index_matches_disk {
                staged.insert(whole_key('*'));
            }
            continue;
        }
        if deleted {
            files.push(whole(FileKind::Deleted));
            if index_matches_disk || entry.index == b'D' {
                staged.insert(whole_key('*'));
            }
            continue;
        }
        let old = if in_head { as_text(blob(&root, &format!("HEAD:{name}"))) } else { Some(String::new()) };
        let new = if symlink { None } else { as_text(std::fs::read(root.join(&entry.path)).ok()) };
        let (Some(old), Some(new)) = (old, new) else {
            files.push(whole(FileKind::Binary));
            if index_matches_disk {
                staged.insert(whole_key('*'));
            }
            continue;
        };
        let (rows, hunks, adds, dels) = rows(&name, &old, &new);
        if rows.is_empty() {
            // Only its mode changed, or line endings Git reads alike.
            files.push(whole(FileKind::Binary));
            continue;
        }
        // Which changes the index has: as many of each line as its diff holds.
        if !entry.untracked() && entry.index != b'.' {
            let index = as_text(blob(&root, &format!(":{name}"))).unwrap_or_default();
            let mut left = counts(&name, &old, &index);
            for key in rows.iter().filter_map(Row::key) {
                if let Some(n) = left.get_mut(&(key.sign, key.text.clone()))
                    && *n > 0
                {
                    *n -= 1;
                    staged.insert(key.clone());
                }
            }
        }
        let kind = if in_head { FileKind::Edited } else { FileKind::Added };
        files.push(FileChanges { path: entry.path.clone(), kind, rows, hunks, whole: None, adds, dels, texts: Some((old, new)) });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Changes { root, head, files, staged })
}

/// Runs git with `input` on stdin, in the scratch index `index` when given.
fn feed(root: &Path, index: Option<&Path>, args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    let mut cmd = command(root);
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().ok_or("No stdin for git.")?;
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = child.wait_with_output();
    let _ = writer.join();
    checked(output)
}

fn trimmed(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(bytes.trim_ascii_end()).into_owned()
}

/// A file's mode in HEAD, else the one it would get from disk.
fn mode(root: &Path, file: &str) -> String {
    let listed = run(root, &["ls-tree", "HEAD", "--", file]).ok().map(trimmed).unwrap_or_default();
    if let Some(mode) = listed.split_whitespace().next() {
        return mode.to_owned();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(root.join(file)).is_ok_and(|m| m.permissions().mode() & 0o111 != 0) {
            return "100755".into();
        }
    }
    "100644".into()
}

/// What a commit made from picked lines did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    pub commit: String,
    /// HEAD before it.
    pub parent: String,
    pub files: usize,
}

/// Commit the changes whose keys are in `chosen`, and nothing else, on top of
/// HEAD in the checkout `dir` is in. The working tree isn't touched; in the
/// index, the committed files move with the commit and whatever else was
/// staged in them stays staged.
pub fn commit_lines(dir: &Path, chosen: &HashSet<LineKey>, message: &str) -> Result<Made, String> {
    if message.trim().is_empty() {
        return Err("Give the commit a message.".into());
    }
    let now = changes(dir)?;
    let root = now.root.clone();
    let parent = now.head.clone();
    let touched: Vec<&FileChanges> = now.files.iter().filter(|f| f.keys().any(|k| chosen.contains(k))).collect();
    if touched.is_empty() {
        return Err("None of these lines are changed any more.".into());
    }
    let scratch = std::env::temp_dir().join(format!("chat-divide-{}-{}", std::process::id(), rand::random::<u64>()));
    let result = (|| -> Result<Made, String> {
        let with = |args: &[&str]| checked(command(&root).env("GIT_INDEX_FILE", &scratch).args(args).output());
        with(&["read-tree", &parent])?;
        for file in &touched {
            let name = lossy(&file.path);
            match &file.kind {
                FileKind::Deleted => {
                    with(&["update-index", "--force-remove", "--", &name])?;
                }
                FileKind::Renamed(from) => {
                    with(&["update-index", "--force-remove", "--", &lossy(from)])?;
                    with(&["update-index", "--add", "--", &name])?;
                }
                // Taken whole from disk: its bytes, mode and links as they are.
                FileKind::Binary => {
                    with(&["update-index", "--add", "--", &name])?;
                }
                FileKind::Edited | FileKind::Added => {
                    let old = if file.kind == FileKind::Edited { as_text(blob(&root, &format!("{parent}:{name}"))).unwrap_or_default() } else { String::new() };
                    let new = std::fs::read_to_string(root.join(&file.path)).map_err(|e| format!("{name}: {e}"))?;
                    let text = build(&name, &old, &new, |k| chosen.contains(k));
                    let sha = trimmed(feed(&root, Some(&scratch), &["hash-object", "-w", "--stdin", "--path", &name], text.as_bytes())?);
                    with(&["update-index", "--add", "--cacheinfo", &format!("{},{sha},{name}", mode(&root, &name))])?;
                }
            }
        }
        let tree = trimmed(with(&["write-tree"])?);
        let before = trimmed(run(&root, &["rev-parse", &format!("{parent}^{{tree}}")])?);
        if tree == before {
            return Err("These lines add up to no change.".into());
        }
        let commit = trimmed(feed(&root, None, &["commit-tree", &tree, "-p", &parent, "-F", "-"], message.as_bytes())?);
        let subject = message.lines().next().unwrap_or_default();
        // Only if HEAD is still where the changes were read from.
        run(&root, &["update-ref", "-m", &format!("commit (divide): {subject}"), "HEAD", &commit, &parent])?;
        Ok(Made { commit, parent: parent.clone(), files: touched.len() })
    })();
    let _ = std::fs::remove_file(&scratch);
    let made = result?;
    restage(&root, &made, &touched);
    Ok(made)
}

/// After a commit of picked lines, bring the index along for the files it
/// touched: one with nothing staged now matches the commit; one with staged
/// changes keeps those, less what was committed. Where that can't be worked
/// out cleanly, the file is left unstaged against the new commit.
fn restage(root: &Path, made: &Made, touched: &[&FileChanges]) {
    let mut reset: Vec<String> = Vec::new();
    for file in touched {
        let name = lossy(&file.path);
        let old_paths: Vec<String> = match &file.kind {
            FileKind::Renamed(from) => vec![lossy(from), name.clone()],
            _ => vec![name.clone()],
        };
        let index = blob(root, &format!(":{name}"));
        let before = blob(root, &format!("{}:{name}", made.parent));
        let after = blob(root, &format!("{}:{name}", made.commit));
        // Nothing staged in it (or only what was committed): the index takes the commit.
        if index == before || index == after || index.is_none() || !matches!(file.kind, FileKind::Edited | FileKind::Added) {
            reset.extend(old_paths);
            continue;
        }
        let dir = std::env::temp_dir().join(format!("chat-restage-{}-{}", std::process::id(), rand::random::<u64>()));
        let merged = (|| -> Option<Vec<u8>> {
            std::fs::create_dir_all(&dir).ok()?;
            let write = |n: &str, b: &[u8]| std::fs::write(dir.join(n), b).ok().map(|_| dir.join(n));
            let ours = write("ours", index.as_deref()?)?;
            let base = write("base", before.as_deref().unwrap_or_default())?;
            let theirs = write("theirs", after.as_deref()?)?;
            let out = std::process::Command::new("git").args(["merge-file", "-p", "-q"]).arg(&ours).arg(&base).arg(&theirs).output().ok()?;
            out.status.success().then_some(out.stdout)
        })();
        let _ = std::fs::remove_dir_all(&dir);
        let staged = merged.and_then(|bytes| {
            let sha = trimmed(feed(root, None, &["hash-object", "-w", "--stdin", "--path", &name], &bytes).ok()?);
            run(root, &["update-index", "--cacheinfo", &format!("{},{sha},{name}", mode(root, &name))]).ok()
        });
        if staged.is_none() {
            reset.push(name);
        }
    }
    if !reset.is_empty() {
        let mut args = vec!["reset", "-q", "--"];
        args.extend(reset.iter().map(String::as_str));
        let _ = run(root, &args);
    }
}

/// The real index as a tree, to put back on undo.
pub fn index_tree(dir: &Path) -> Result<String, String> {
    run(dir, &["write-tree"]).map(trimmed)
}

/// Whether `commit` is already on the branch's remote, so taking it back
/// would rewrite what others may have.
pub fn pushed(dir: &Path, commit: &str) -> bool {
    run(dir, &["merge-base", "--is-ancestor", commit, "@{upstream}"]).is_ok()
}

/// Take back commits made by dividing: HEAD returns to `before` and the index
/// to `index`, the tree it was. Only while HEAD is still `last`, the last of
/// them, and none of them is pushed. The working tree isn't touched.
pub fn undo(dir: &Path, before: &str, index: &str, last: &str) -> Result<(), String> {
    let now = head(dir)?;
    if now != last {
        return Err("Something else was committed since, so these can't be taken back here.".into());
    }
    if pushed(dir, last) {
        return Err("These commits are pushed already.".into());
    }
    run(dir, &["update-ref", "-m", "reset (divide): undo", "HEAD", before, last])?;
    run(dir, &["read-tree", index])?;
    Ok(())
}

/// A group of lines to commit together, with its message.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    /// Stable across reordering; picks its colour.
    pub id: u64,
    pub message: String,
    pub keys: std::collections::BTreeSet<LineKey>,
}

/// What "Undo these N commits" takes back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoPoint {
    /// HEAD before the first of them.
    pub before: String,
    /// The index before them, as a tree.
    pub index: String,
    /// The last of them; undo only works while HEAD is still here.
    pub last: String,
    pub count: usize,
}

/// How a folder's changes are being divided: its groups, top to bottom in
/// commit order. Saved per folder until the changes are committed or gone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub groups: Vec<Group>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<UndoPoint>,
    #[serde(default)]
    next_id: u64,
}

/// Where a folder's plan is kept.
fn plan_file(root: &Path) -> Option<PathBuf> {
    use sha2::Digest;
    let hash = hex::encode(&sha2::Sha256::digest(root.to_string_lossy().as_bytes())[..8]);
    Some(crate::settings::dir()?.join("divide").join(format!("{hash}.json")))
}

impl Plan {
    pub fn load(root: &Path) -> Plan {
        plan_file(root).and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, root: &Path) {
        let Some(file) = plan_file(root) else { return };
        if self.groups.is_empty() && self.undo.is_none() {
            let _ = std::fs::remove_file(file);
            return;
        }
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(self) {
            let _ = std::fs::write(file, bytes);
        }
    }

    /// Add an empty group at the end; returns its place.
    pub fn add_group(&mut self, message: impl Into<String>) -> usize {
        self.next_id = self.next_id.max(self.groups.iter().map(|g| g.id + 1).max().unwrap_or(0));
        self.groups.push(Group { id: self.next_id, message: message.into(), keys: Default::default() });
        self.next_id += 1;
        self.groups.len() - 1
    }

    /// The group each key is in, by place.
    pub fn assignments(&self) -> HashMap<&LineKey, usize> {
        let mut out = HashMap::new();
        for (i, group) in self.groups.iter().enumerate() {
            for key in &group.keys {
                out.entry(key).or_insert(i);
            }
        }
        out
    }

    /// Put `keys` in group `to`, or in no group when `None`, out of any other.
    pub fn assign<'a>(&mut self, keys: impl IntoIterator<Item = &'a LineKey>, to: Option<usize>) {
        let keys: Vec<LineKey> = keys.into_iter().cloned().collect();
        for group in &mut self.groups {
            for key in &keys {
                group.keys.remove(key);
            }
        }
        if let Some(group) = to.and_then(|i| self.groups.get_mut(i)) {
            group.keys.extend(keys);
        }
    }

    /// Hold the plan to the changes as they are now: keys no longer among
    /// them leave their groups. Returns how many did. With no groups yet,
    /// what's already staged starts as a group of its own.
    pub fn reconcile(&mut self, changes: &Changes) -> usize {
        let now: HashSet<&LineKey> = changes.keys().collect();
        let mut dropped = 0;
        for group in &mut self.groups {
            let before = group.keys.len();
            group.keys.retain(|k| now.contains(k));
            dropped += before - group.keys.len();
        }
        if self.groups.is_empty() && !changes.staged.is_empty() {
            let i = self.add_group("");
            self.groups[i].keys = changes.staged.iter().cloned().collect();
        }
        dropped
    }

    /// Replace group `id` with `parts`, in its place. Parts only take keys
    /// the group had; whatever none of them took goes to the first part.
    /// Empty parts are dropped. Returns the new groups' ids.
    pub fn split_group(&mut self, id: u64, parts: Vec<(String, Vec<LineKey>)>) -> Vec<u64> {
        let Some(at) = self.groups.iter().position(|g| g.id == id) else { return Vec::new() };
        let mut left = self.groups[at].keys.clone();
        let mut made: Vec<Group> = Vec::new();
        for (message, keys) in parts {
            let keys: std::collections::BTreeSet<LineKey> = keys.into_iter().filter(|k| left.remove(k)).collect();
            made.push(Group { id: 0, message, keys });
        }
        if let Some(first) = made.first_mut() {
            first.keys.extend(std::mem::take(&mut left));
        }
        made.retain(|g| !g.keys.is_empty());
        if made.is_empty() {
            return Vec::new();
        }
        self.next_id = self.next_id.max(self.groups.iter().map(|g| g.id + 1).max().unwrap_or(0));
        for group in &mut made {
            group.id = self.next_id;
            self.next_id += 1;
        }
        let ids = made.iter().map(|g| g.id).collect();
        self.groups.splice(at..=at, made);
        ids
    }

    /// Move group `from` to place `to`.
    pub fn move_group(&mut self, from: usize, to: usize) {
        if from < self.groups.len() && to < self.groups.len() {
            let group = self.groups.remove(from);
            self.groups.insert(to, group);
        }
    }
}

/// A key as the agent reads it: `path:+text`, or the file for a whole one.
pub fn describe(key: &LineKey) -> String {
    match key.sign {
        '*' => format!("{} (whole file)", key.path),
        sign => format!("{}:{sign}{}", key.path, key.text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        trimmed(run(dir, args).unwrap())
    }

    fn repo() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("chat-divide-test-{}-{}", std::process::id(), rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        for args in [&["init", "-q"][..], &["config", "user.email", "t@t"], &["config", "user.name", "t"], &["config", "commit.gpgsign", "false"]] {
            git(&dir, args);
        }
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n").unwrap();
        std::fs::write(dir.join("gone.txt"), "bye\n").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "first"]);
        dir
    }

    fn key(path: &str, sign: char, text: &str) -> LineKey {
        LineKey { path: path.into(), sign, text: text.into(), nth: 0 }
    }

    #[test]
    fn builds_a_file_from_picked_lines() {
        let (old, new) = ("a\nb\nc\n", "a\nB\nc\nd");
        let all = |_: &LineKey| true;
        assert_eq!(build("f", old, new, all), new);
        assert_eq!(build("f", old, new, |_| false), old);
        // Only the new last line, which has no newline.
        assert_eq!(build("f", old, new, |k| k.text == "d"), "a\nb\nc\nd");
        // The removal without its replacement.
        assert_eq!(build("f", old, new, |k| k.sign == '-'), "a\nc\n");
        // Repeated lines are told apart by which one they are.
        let keys: Vec<LineKey> = keyed("f", "", "x\nx\n").into_iter().filter_map(|c| c.2).collect();
        assert_eq!(keys.iter().map(|k| k.nth).collect::<Vec<_>>(), [0, 1]);
    }

    #[test]
    fn commits_picked_lines_and_keeps_the_rest() {
        let dir = repo();
        std::fs::write(dir.join("a.txt"), "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nTEN\n").unwrap();
        std::fs::write(dir.join("new.txt"), "fresh\n").unwrap();
        std::fs::remove_file(dir.join("gone.txt")).unwrap();
        let all = changes(&dir).unwrap();
        assert_eq!(all.files.len(), 3);
        let a = all.files.iter().find(|f| f.path == Path::new("a.txt")).unwrap();
        assert_eq!((a.adds, a.dels, a.hunks.len()), (2, 2, 2), "two hunks far apart");
        assert_eq!(all.files.iter().find(|f| f.path == Path::new("gone.txt")).unwrap().kind, FileKind::Deleted);

        // Stage the TEN change by hand: it should stay staged after committing ONE.
        std::fs::write(dir.join("stage.txt"), "").unwrap();
        let staged_text = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nTEN\n";
        let sha = trimmed(feed(&dir, None, &["hash-object", "-w", "--stdin"], staged_text.as_bytes()).unwrap());
        git(&dir, &["update-index", "--cacheinfo", &format!("100644,{sha},a.txt")]);
        std::fs::remove_file(dir.join("stage.txt")).unwrap();
        let all = changes(&dir).unwrap();
        assert!(all.staged.contains(&key("a.txt", '+', "TEN")) && !all.staged.contains(&key("a.txt", '+', "ONE")));

        let index_before = index_tree(&dir).unwrap();
        let picked: HashSet<LineKey> = [key("a.txt", '-', "one"), key("a.txt", '+', "ONE"), key("gone.txt", '*', "")].into_iter().collect();
        let made = commit_lines(&dir, &picked, "fix: shout one").unwrap();
        assert_eq!(git(&dir, &["show", "HEAD:a.txt"]).lines().next(), Some("ONE"));
        assert!(git(&dir, &["show", "HEAD:a.txt"]).ends_with("ten"), "TEN wasn't committed");
        assert!(run(&dir, &["cat-file", "-e", "HEAD:gone.txt"]).is_err(), "the deletion was");
        assert!(run(&dir, &["cat-file", "-e", "HEAD:new.txt"]).is_err(), "the new file wasn't");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap().lines().last(), Some("TEN"), "the working tree is untouched");
        // TEN is still staged; ONE is in the commit, so not a staged change any more.
        assert_eq!(git(&dir, &["diff", "--cached", "--name-only"]), "a.txt");
        assert!(git(&dir, &["diff", "--cached"]).contains("+TEN"));
        assert!(git(&dir, &["diff"]).is_empty(), "nothing else left unstaged in a.txt");

        // A second commit of the rest, then undo both.
        let rest: HashSet<LineKey> = changes(&dir).unwrap().keys().cloned().collect();
        let second = commit_lines(&dir, &rest, "feat: the rest").unwrap();
        assert_eq!(git(&dir, &["status", "--porcelain"]), "");
        undo(&dir, &made.parent, &index_before, &second.commit).unwrap();
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]), made.parent);
        assert_eq!(index_tree(&dir).unwrap(), index_before, "the index is as it was");
        assert!(git(&dir, &["diff", "--cached"]).contains("+TEN"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_plan_follows_the_changes() {
        let dir = repo();
        std::fs::write(dir.join("a.txt"), "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nTEN\n").unwrap();
        git(&dir, &["add", "a.txt"]);
        let all = changes(&dir).unwrap();
        let mut plan = Plan::default();
        assert_eq!(plan.reconcile(&all), 0);
        assert_eq!(plan.groups.len(), 1, "what was staged starts as a group");
        assert_eq!(plan.groups[0].keys.len(), 4);
        let second = plan.add_group("feat: ten");
        let ten = [key("a.txt", '-', "ten"), key("a.txt", '+', "TEN")];
        plan.assign(&ten, Some(second));
        assert_eq!(plan.assignments()[&ten[0]], 1);
        assert_eq!(plan.groups[0].keys.len(), 2, "moved out of the first");
        // ONE is undone on disk: its lines leave their group.
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nTEN\n").unwrap();
        assert_eq!(plan.reconcile(&changes(&dir).unwrap()), 2);
        assert!(plan.groups[0].keys.is_empty() && plan.groups[1].keys.len() == 2);
        plan.move_group(1, 0);
        assert_eq!(plan.groups[0].message, "feat: ten");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_big_group_breaks_down_in_place() {
        let mut plan = Plan::default();
        let (a, b, c) = (plan.add_group("feat: a"), plan.add_group("feat: big"), plan.add_group("feat: c"));
        let ks: Vec<LineKey> = (0..4).map(|n| key("x.rs", '+', &format!("l{n}"))).collect();
        let other = key("y.rs", '+', "elsewhere");
        plan.assign(&ks, Some(b));
        plan.assign([&other], Some(a));
        let big = plan.groups[b].id;
        // The agent forgets l3 and tries to take a line from another group.
        let ids = plan.split_group(
            big,
            vec![
                ("feat(x): first".into(), vec![ks[0].clone(), ks[1].clone(), other.clone()]),
                ("feat(x): second".into(), vec![ks[2].clone()]),
                ("feat(x): empty".into(), vec![]),
            ],
        );
        assert_eq!(ids.len(), 2);
        let messages: Vec<&str> = plan.groups.iter().map(|g| g.message.as_str()).collect();
        assert_eq!(messages, ["feat: a", "feat(x): first", "feat(x): second", "feat: c"]);
        assert_eq!(plan.groups[1].keys.len(), 3, "l0, l1 and the forgotten l3");
        assert!(plan.groups[0].keys.contains(&other), "other groups keep their lines");
        assert!(!ids.contains(&big));
        let _ = c;
    }
}
