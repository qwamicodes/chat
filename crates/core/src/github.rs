//! Pull requests through the GitHub CLI (`gh`) the user is signed into:
//! listing them, telling which are stacked on one another, and publishing,
//! syncing and merging stacks. GitHub's own stacks go through its `gh stack`
//! extension; without it PRs are still made one into the other.
use crate::git::stack::{self, Cleaned, Rung, Stack};
use serde::Deserialize;
use std::{
    collections::HashSet,
    path::Path,
    process::Command,
    time::Duration,
};

/// The extension that knows GitHub's stacks.
pub const STACK_EXTENSION: &str = "github/gh-stack";

/// A pull request, as `gh` lists it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Pr {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub head_ref_name: String,
    pub head_ref_oid: String,
    pub base_ref_name: String,
    pub is_draft: bool,
    pub is_cross_repository: bool,
    pub state: String,
    pub review_decision: Option<String>,
    pub author: Option<Author>,
    pub status_check_rollup: Option<Vec<Check>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Author {
    pub login: String,
}

/// A check run or a commit status on a PR's last commit.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Check {
    pub status: Option<String>,
    pub conclusion: Option<String>,
    pub state: Option<String>,
}

/// How a PR's checks stand together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checks {
    Passed,
    Running,
    Failed,
}

impl Pr {
    /// `owner/repo` it's in, for `gh`'s `GH_REPO`.
    pub fn repo(&self) -> Option<String> {
        let (repo, _) = self.url.strip_prefix("https://")?.split_once("/pull/")?;
        Some(repo.strip_prefix("github.com/").unwrap_or(repo).to_owned())
    }

    /// Its checks at a glance; `None` when there are none.
    pub fn checks(&self) -> Option<Checks> {
        let all = self.status_check_rollup.as_deref().filter(|c| !c.is_empty())?;
        let said = |c: &Check| c.conclusion.clone().filter(|s| !s.is_empty()).or(c.state.clone()).or(c.status.clone()).unwrap_or_default();
        let any = |words: &[&str]| all.iter().any(|c| words.contains(&said(c).as_str()));
        Some(if any(&["FAILURE", "ERROR", "TIMED_OUT", "CANCELLED", "ACTION_REQUIRED", "STARTUP_FAILURE"]) {
            Checks::Failed
        } else if all.iter().all(|c| matches!(said(c).as_str(), "SUCCESS" | "NEUTRAL" | "SKIPPED")) {
            Checks::Passed
        } else {
            Checks::Running
        })
    }
}

const FIELDS: &str = "number,title,url,headRefName,headRefOid,baseRefName,isDraft,isCrossRepository,state,reviewDecision,author,statusCheckRollup";

/// What a failed `gh` said, and its exit code.
#[derive(Clone, Debug)]
pub struct Failed {
    pub code: Option<i32>,
    pub said: String,
}

impl From<Failed> for String {
    fn from(f: Failed) -> String {
        f.said
    }
}

/// `gh` in `root`, about `repo` when given, with the shell's PATH so it's
/// found from the Dock too. Returns what it printed, warnings included when
/// it printed nothing else.
fn call(root: &Path, repo: Option<&str>, args: &[&str]) -> Result<Vec<u8>, Failed> {
    // Tests stand in for it with a script of their own.
    let mut cmd = Command::new(std::env::var_os("CHAT_GH").unwrap_or_else(|| "gh".into()));
    cmd.current_dir(root).args(args).stdin(std::process::Stdio::null()).env("GH_PROMPT_DISABLED", "1").env("NO_COLOR", "1").env("GIT_TERMINAL_PROMPT", "0");
    if let Some(repo) = repo {
        cmd.env("GH_REPO", repo);
    }
    if let Some(path) = crate::agent::shell_path() {
        cmd.env("PATH", path);
    }
    let out = cmd.output().map_err(|e| Failed {
        code: None,
        said: if e.kind() == std::io::ErrorKind::NotFound { "The GitHub CLI (gh) isn't installed. Install it with `brew install gh`, then `gh auth login`.".into() } else { e.to_string() },
    })?;
    if out.status.success() {
        return Ok(if out.stdout.is_empty() { out.stderr } else { out.stdout });
    }
    let said = [&out.stderr, &out.stdout].map(|b| String::from_utf8_lossy(b).trim().to_string()).into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
    Err(Failed { code: out.status.code(), said: if said.is_empty() { "gh failed".into() } else { said } })
}

pub fn gh(root: &Path, repo: Option<&str>, args: &[&str]) -> Result<Vec<u8>, String> {
    call(root, repo, args).map_err(String::from)
}

fn words(out: Vec<u8>) -> String {
    String::from_utf8_lossy(&out).trim().to_string()
}

fn list(root: &Path, repo: Option<&str>) -> Result<Vec<Pr>, String> {
    gh(root, repo, &["pr", "list", "--state", "open", "--json", FIELDS, "--limit", "100"]).and_then(|out| serde_json::from_slice(&out).map_err(|e| e.to_string()))
}

/// Where a stack goes: the first remote the user may push to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub remote: String,
    pub repo: String,
    pub default_branch: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepoView {
    name_with_owner: String,
    viewer_permission: String,
    default_branch_ref: Option<Named>,
}
#[derive(Deserialize)]
struct Named {
    name: String,
}

/// Find where stacks go for the repository at `root`.
pub fn target(root: &Path) -> Result<Target, String> {
    let mut why = "This repository has no GitHub remote.".to_string();
    for (remote, url) in stack::remotes(root) {
        let Some(repo) = stack::repo_name(&url) else { continue };
        let view = gh(root, None, &["repo", "view", &repo, "--json", "nameWithOwner,viewerPermission,defaultBranchRef"]).and_then(|o| serde_json::from_slice::<RepoView>(&o).map_err(|e| e.to_string()));
        match view {
            Ok(v) if matches!(v.viewer_permission.as_str(), "ADMIN" | "MAINTAIN" | "WRITE") => {
                // The host, when it isn't github.com, was in the remote's own name.
                let host = repo.strip_suffix(&v.name_with_owner).unwrap_or_default();
                let default_branch = v.default_branch_ref.map(|b| b.name).filter(|b| !b.is_empty()).or_else(|| stack::default_branch(root, Some(&remote))).unwrap_or_else(|| "main".into());
                return Ok(Target { remote, repo: format!("{host}{}", v.name_with_owner), default_branch });
            }
            Ok(v) => why = format!("You can't push to {}.", v.name_with_owner),
            Err(e) => why = e,
        }
    }
    Err(why)
}

/// A repository's open PRs, for the PRs page.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub prs: Vec<Pr>,
    /// The checked-out branch's PR, open or not.
    pub current: Option<Pr>,
    /// Who's signed in.
    pub me: Option<String>,
    /// Whether the `gh stack` extension is installed.
    pub stacks: bool,
}

/// The open PRs of the repository `gh` picks, and those of the one stacks are
/// pushed to when that's another, as with a fork.
pub fn load(root: &Path) -> Result<Listing, String> {
    std::thread::scope(|s| {
        let first = s.spawn(|| list(root, None));
        let current = s.spawn(|| gh(root, None, &["pr", "view", "--json", FIELDS]).ok().and_then(|out| serde_json::from_slice::<Pr>(&out).ok()));
        let me = s.spawn(|| gh(root, None, &["api", "user", "--jq", ".login"]).ok().map(words));
        let stacks = s.spawn(|| has_stacks(root));
        let origin = stack::remotes(root).into_iter().find_map(|(_, url)| stack::repo_name(&url));
        let own = s.spawn(move || origin.and_then(|repo| list(root, Some(&repo)).ok()).unwrap_or_default());
        let own = own.join().unwrap_or_default();
        let mut prs = match first.join().unwrap_or_else(|_| Err("gh failed".into())) {
            Err(_) if !own.is_empty() => Vec::new(),
            other => other?,
        };
        let seen: HashSet<String> = prs.iter().map(|p| p.url.clone()).collect();
        prs.extend(own.into_iter().filter(|p| !seen.contains(&p.url)));
        Ok(Listing { prs, current: current.join().ok().flatten(), me: me.join().ok().flatten(), stacks: stacks.join().unwrap_or(false) })
    })
}

/// The stacks among `prs`: runs of two or more, each into the branch of the
/// one before it, lowest first, by place in `prs`. A run ends where two PRs
/// go into the same branch.
pub fn stacks(prs: &[Pr]) -> Vec<Vec<usize>> {
    let same = |a: &Pr, b: &Pr| a.repo() == b.repo() && !a.is_cross_repository && !b.is_cross_repository;
    let below = |i: usize| prs.iter().position(|p| same(p, &prs[i]) && p.head_ref_name == prs[i].base_ref_name);
    let above = |i: usize| -> Vec<usize> { (0..prs.len()).filter(|j| same(&prs[*j], &prs[i]) && prs[*j].base_ref_name == prs[i].head_ref_name).collect() };
    let mut out = Vec::new();
    for i in 0..prs.len() {
        // A run starts at a PR that isn't the only one on the one below it.
        if below(i).is_some_and(|b| above(b).len() == 1) {
            continue;
        }
        let mut run = vec![i];
        while let [next] = above(run[run.len() - 1])[..] {
            if run.contains(&next) {
                break;
            }
            run.push(next);
        }
        if run.len() > 1 {
            out.push(run);
        }
    }
    out
}

/// Whether the `gh stack` extension is installed.
pub fn has_stacks(root: &Path) -> bool {
    call(root, None, &["stack", "--version"]).is_ok()
}

pub fn install_stacks(root: &Path) -> Result<(), String> {
    gh(root, None, &["extension", "install", STACK_EXTENSION]).map(|_| ())
}

fn number(url: &str) -> Option<&str> {
    url.trim_end_matches('/').rsplit('/').next().filter(|n| n.chars().all(|c| c.is_ascii_digit()) && !n.is_empty())
}

/// Push `stack`'s branches and open a PR for each that has none, one into the
/// next. What got done is kept in `stack`, so after a failure the same call
/// does only what's left. Ends by making it a stack on GitHub where it can.
pub fn publish(root: &Path, stack: &mut Stack, target: &Target, draft: bool) -> Result<(), String> {
    let names: Vec<String> = stack.rungs.iter().map(|r| r.name.clone()).collect();
    if !stack.pushed {
        stack::push(root, &target.remote, &names)?;
        stack.pushed = true;
    }
    let repo = Some(target.repo.as_str());
    let open = list(root, repo)?;
    for i in 0..stack.rungs.len() {
        if stack.rungs[i].url.is_some() {
            continue;
        }
        let base = if i == 0 { stack.base.clone() } else { names[i - 1].clone() };
        if let Some(pr) = open.iter().find(|p| p.head_ref_name == names[i] && !p.is_cross_repository) {
            stack.rungs[i].url = Some(pr.url.clone());
            continue;
        }
        let rung = &mut stack.rungs[i];
        if rung.title.trim().is_empty() {
            // A branch from before the stack: its commits say what it is.
            let commits = stack::messages(root, &base, &rung.name, &target.remote);
            let commits: Vec<&str> = commits.iter().map(String::as_str).collect();
            let (title, body) = stack::pr_text(&rung.name, "", &rung.body, &commits);
            (rung.title, rung.body) = (title, body);
        }
        let Rung { name, title, body, .. } = rung.clone();
        let mut args = vec!["pr", "create", "--head", &name, "--base", &base, "--title", &title, "--body", &body];
        if draft {
            args.push("--draft");
        }
        let said = words(gh(root, repo, &args)?);
        let url = said.lines().rev().map(str::trim).find(|l| l.starts_with("https://")).ok_or_else(|| format!("GitHub didn't say where {name}'s pull request is: {said}"))?;
        rung.url = Some(url.to_owned());
    }
    stack.published = true;
    let numbers: Vec<&str> = stack.rungs.iter().filter_map(|r| number(r.url.as_deref()?)).collect();
    if numbers.len() < 2 {
        return Ok(());
    }
    // The PRs are chained whatever happens here; this is GitHub's own view of it.
    if !has_stacks(root) {
        stack.notes.push("Each pull request goes into the one below. Install the gh stack extension from the PRs page to sync and merge them together.".into());
        return Ok(());
    }
    let mut args = vec!["stack", "link", "--remote", &target.remote, "--base", &stack.base];
    args.extend(&numbers);
    if let Err(e) = call(root, repo, &args) {
        let why = if e.code == Some(9) { "stacks aren't available for this repository".to_string() } else { last_line(&e.said) };
        stack.notes.push(format!("Each pull request goes into the one below, but GitHub didn't make them a stack: {why}"));
        return Ok(());
    }
    // So `gh stack` in a terminal knows it too; one that's tracked already refuses.
    let mut args = vec!["stack", "init", "--base", &stack.base];
    args.extend(names.iter().map(String::as_str));
    let _ = call(root, repo, &args);
    Ok(())
}

/// The line that says what went wrong: `gh stack` marks it with a cross.
fn last_line(said: &str) -> String {
    let lines = || said.lines().map(str::trim).filter(|l| !l.is_empty());
    lines().find_map(|l| l.strip_prefix('✗')).or_else(|| lines().next_back()).unwrap_or(said).trim().to_owned()
}

/// Take every draft among `prs` out of draft.
pub fn ready(root: &Path, repo: &str, prs: &[u64]) -> Result<(), String> {
    prs.iter().try_for_each(|n| gh(root, Some(repo), &["pr", "ready", &n.to_string()]).map(|_| ()))
}

pub fn approve(root: &Path, repo: &str, prs: &[u64]) -> Result<(), String> {
    prs.iter().try_for_each(|n| gh(root, Some(repo), &["pr", "review", &n.to_string(), "--approve"]).map(|_| ()))
}

fn remote_of(root: &Path, repo: &str) -> Result<String, String> {
    stack::remotes(root).into_iter().find(|(_, url)| stack::repo_name(url).is_some_and(|r| r.eq_ignore_ascii_case(repo))).map(|(n, _)| n).ok_or_else(|| format!("No remote here is {repo}."))
}

/// Why a stack couldn't be brought up to date.
#[derive(Clone, Debug)]
pub enum SyncError {
    /// Branches overlap; everything was put back.
    Conflict(String),
    Other(String),
}

/// Rebase each of `prs` (lowest first) onto the one below it and the newest
/// base, and push them, with one of their branches checked out.
pub fn sync(root: &Path, repo: &str, prs: &[Pr]) -> Result<String, SyncError> {
    let other = SyncError::Other;
    let remote = remote_of(root, repo).map_err(other)?;
    let (first, last) = (prs.first(), prs.last());
    let (Some(first), Some(last)) = (first, last) else { return Err(other("There's nothing to sync.".into())) };
    if !stack::clean(root) {
        return Err(other("Commit or stash your changes first: syncing rebases the branches.".into()));
    }
    let names: Vec<&str> = prs.iter().map(|p| p.head_ref_name.as_str()).collect();
    if !names.contains(&stack::current(root).unwrap_or_default().as_str()) {
        return Err(other("Check out one of the stack's branches first.".into()));
    }
    // Known to the extension already, or made known: from the branches here, else from GitHub.
    if call(root, Some(repo), &["stack", "view", "--json"]).is_err() {
        let known = if names.iter().all(|n| stack::is_local(root, n)) {
            let mut args = vec!["stack", "init", "--base", first.base_ref_name.as_str()];
            args.extend(&names);
            call(root, Some(repo), &args)
        } else {
            call(root, Some(repo), &["stack", "checkout", &last.number.to_string()])
        };
        known.map_err(|e| other(last_line(&e.said)))?;
    }
    match call(root, Some(repo), &["stack", "sync", "--remote", &remote]) {
        Ok(out) => Ok(words(out)),
        Err(e) if e.code == Some(3) => Err(SyncError::Conflict(last_line(&e.said))),
        Err(e) => Err(other(e.said)),
    }
}

/// What merging a stack did.
#[derive(Clone, Debug)]
pub enum Merged {
    /// Merged, and its branches cleaned up (or why they weren't).
    Done(Result<Cleaned, String>),
    /// The base has a merge queue, which has it now.
    Queued,
}

/// Merge all of `prs` (lowest first) at once, or none, then clean up their
/// branches. `how` is `--merge`, `--squash` or `--rebase`.
pub fn merge(root: &Path, repo: &str, prs: &[Pr], how: &str) -> Result<Merged, String> {
    let remote = remote_of(root, repo)?;
    let (Some(first), Some(last)) = (prs.first(), prs.last()) else { return Err("There's nothing to merge.".into()) };
    if let Err(e) = call(root, Some(repo), &["stack", "merge", &last.number.to_string(), "--yes", how]) {
        // PRs chained by hand, or before the extension: make them a stack, then try again.
        if e.code != Some(2) {
            return Err(e.said);
        }
        let numbers: Vec<String> = prs.iter().map(|p| p.number.to_string()).collect();
        let mut args = vec!["stack", "link", "--remote", &remote, "--base", &first.base_ref_name];
        args.extend(numbers.iter().map(String::as_str));
        gh(root, Some(repo), &args)?;
        gh(root, Some(repo), &["stack", "merge", &last.number.to_string(), "--yes", how])?;
    }
    // Only what GitHub itself says is merged is cleaned up.
    let state = |n: u64| gh(root, Some(repo), &["pr", "view", &n.to_string(), "--json", "state,headRefName,headRefOid"]).ok().and_then(|o| serde_json::from_slice::<Pr>(&o).ok()).filter(|p| p.state == "MERGED");
    let mut merged = Vec::new();
    for attempt in 0..5 {
        merged = prs.iter().filter_map(|p| state(p.number)).map(|p| (p.head_ref_name, p.head_ref_oid)).collect();
        if merged.len() == prs.len() {
            break;
        }
        if attempt < 4 {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    if merged.len() < prs.len() {
        return Ok(Merged::Queued);
    }
    // Deleting a branch another PR goes into would close that PR.
    let cleaned = list(root, Some(repo)).and_then(|open| {
        let needed: HashSet<String> = open.into_iter().map(|p| p.base_ref_name).collect();
        stack::clean_up(root, &first.base_ref_name, &remote, &merged, &needed)
    });
    Ok(Merged::Done(cleaned))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(number: u64, head: &str, base: &str) -> Pr {
        Pr { number, head_ref_name: head.into(), base_ref_name: base.into(), url: format!("https://github.com/o/r/pull/{number}"), ..Default::default() }
    }

    #[test]
    fn finds_stacks_among_pull_requests() {
        let prs = [pr(3, "c", "b"), pr(1, "a", "main"), pr(9, "alone", "main"), pr(2, "b", "a")];
        assert_eq!(stacks(&prs), [vec![1, 3, 0]]);
        // Two on the same branch: neither is part of the run below.
        let forked = [pr(1, "a", "main"), pr(2, "b", "a"), pr(3, "c", "a"), pr(4, "d", "c")];
        assert_eq!(stacks(&forked), [vec![2, 3]]);
        // A fork's branch of the same name isn't the one a PR goes into.
        let mut theirs = pr(1, "a", "main");
        theirs.is_cross_repository = true;
        assert!(stacks(&[theirs, pr(2, "b", "a")]).is_empty());
        assert!(stacks(&[pr(1, "a", "b"), pr(2, "b", "a")]).is_empty(), "a loop isn't a stack");
    }

    #[test]
    fn sums_up_checks() {
        let with = |json: &str| Pr { status_check_rollup: serde_json::from_str(json).unwrap(), ..Default::default() }.checks();
        assert_eq!(with("[]"), None);
        assert_eq!(with(r#"[{"status":"COMPLETED","conclusion":"SUCCESS"},{"state":"SUCCESS"}]"#), Some(Checks::Passed));
        assert_eq!(with(r#"[{"status":"IN_PROGRESS","conclusion":""},{"state":"SUCCESS"}]"#), Some(Checks::Running));
        assert_eq!(with(r#"[{"status":"IN_PROGRESS"},{"state":"FAILURE"}]"#), Some(Checks::Failed));
    }
}
