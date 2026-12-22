//! Working on Chat in Chat: when one of the projects is Chat's own repository,
//! a button on the rail builds and installs it, then restarts into the new build.
use super::*;
use crate::git;
use gpui_component::IconName;
use std::process::{Command, Stdio};

/// Chat's own repository, as a remote's URL ends (SSH, HTTPS, or an SSH
/// host alias such as `git@personal:blackmann/chat`).
const CHAT_REPO: &str = "blackmann/chat";

/// A remote's URL, without a trailing slash or `.git`.
fn remote_url(folder: &Path, remote: &str) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(folder).args(["remote", "get-url", remote]).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&out.stdout).trim().trim_end_matches('/').to_string();
    Some(url.strip_suffix(".git").map(str::to_string).unwrap_or(url))
}

/// Whether `url` names Chat's own repository.
fn is_chat_url(url: &str) -> bool {
    url.strip_suffix(CHAT_REPO).is_some_and(|rest| rest.ends_with(':') || rest.ends_with('/'))
}

/// How a checkout of Chat is set up: straight from Chat's repository, or a
/// fork that takes Chat's changes from another remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OwnRepo {
    pub(super) path: PathBuf,
    /// The remote that is Chat's repository, when `origin` is a fork: its
    /// `main` is merged in before each build.
    pub(super) chat_remote: Option<String>,
}

/// Whether `folder` is a checkout of Chat itself, or of a fork of it. Only
/// on the Mac, which the install script builds for.
fn own_repo(folder: &Path) -> Option<OwnRepo> {
    if !cfg!(target_os = "macos") || !folder.join("scripts/install-app.sh").is_file() {
        return None;
    }
    if remote_url(folder, "origin").is_some_and(|u| is_chat_url(&u)) {
        return Some(OwnRepo { path: folder.to_path_buf(), chat_remote: None });
    }
    let out = Command::new("git").arg("-C").arg(folder).arg("remote").stderr(Stdio::null()).output().ok()?;
    let remotes = String::from_utf8_lossy(&out.stdout).to_string();
    let chat = remotes.lines().map(str::trim).find(|r| remote_url(folder, r).is_some_and(|u| is_chat_url(&u)))?;
    Some(OwnRepo { path: folder.to_path_buf(), chat_remote: Some(chat.to_string()) })
}

/// Where the install script puts the app, as it decides it.
fn installed_app() -> PathBuf {
    std::env::var_os("CHAT_INSTALL_DIR").map_or_else(|| PathBuf::from("/Applications"), PathBuf::from).join("Chat.app")
}

/// The commit this build was made from, if it was made in a Git checkout.
const BUILT_FROM: &str = env!("CHAT_COMMIT");

/// How far Chat's repository has moved past this build: commits checked out
/// since it was made, commits a fetch found on the remote not yet pulled,
/// and, in a fork, Chat's own commits not yet merged in.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Update {
    pub(super) new: usize,
    pub(super) upstream: usize,
    pub(super) chat: usize,
}

/// Count the commits `range` covers, if Git can.
fn count(repo: &Path, range: &str) -> Option<usize> {
    let out = Command::new("git").arg("-C").arg(repo).args(["rev-list", "--count", range]).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().parse().ok()).flatten()
}

/// Where `repo` stands against this build.
fn update_in(repo: &OwnRepo) -> Update {
    let chat = repo.chat_remote.as_ref().and_then(|r| count(&repo.path, &format!("HEAD..{r}/main"))).unwrap_or(0);
    let repo = repo.path.as_path();
    let upstream = count(repo, "HEAD..@{u}").unwrap_or(0);
    if BUILT_FROM.is_empty() {
        return Update { new: 0, upstream, chat };
    }
    let head = Command::new("git").arg("-C").arg(repo).args(["rev-parse", "HEAD"]).output().ok();
    let head = head.filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let new = match head {
        Some(head) if head == BUILT_FROM => 0,
        // A commit this checkout doesn't have (built elsewhere, or rebased
        // away) still differs: one new build to install.
        Some(_) => count(repo, &format!("{BUILT_FROM}..HEAD")).filter(|n| *n > 0).unwrap_or(1),
        None => 0,
    };
    Update { new, upstream, chat }
}

/// A git command that never stops to ask: no prompt nobody can see, no editor.
fn quiet_git(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("GIT_MERGE_AUTOEDIT", "no")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .stdin(Stdio::null());
    cmd
}

/// Why the new build couldn't be made.
#[derive(Debug)]
enum Stopped {
    /// Chat's `main`, by its remote's name, conflicts with this branch in these files.
    Conflict { with: String, files: Vec<String> },
    Failed(String),
}

impl From<String> for Stopped {
    fn from(why: String) -> Self {
        Stopped::Failed(why)
    }
}

/// What an agent is asked when Chat's `main` can't be merged by Git alone.
fn merge_prompt(with: &str, files: &[String]) -> String {
    format!(
        "Updating Chat stopped: merging `{with}` into this branch conflicts, and the merge was undone.\n\n\
Conflicting files:\n{}\n\n\
Please run `git merge {with}` here and settle each conflict so both sides' work is kept. Check the code builds and its tests pass, \
then commit the merge with Git's own message and push this branch to the remote it tracks, never to `{with}` and never by force. \
A test that fails the same way without the merge needn't hold it up, but name it; if the merge broke something you can't fix, \
don't commit or push. Don't drop either side's changes to make it fit: if two can't both stay, ask me before committing. Tell me how you settled each file, and I'll build again from the rail.",
        files.iter().map(|f| format!("- {f}")).collect::<Vec<_>>().join("\n")
    )
}

/// In a fork, fetch Chat's repository and merge its `main` into the branch
/// checked out, with Git's own merge message. A merge that conflicts is
/// undone, leaving the branch as it was, for a merge by hand.
fn merge_chat(repo: &OwnRepo) -> Result<(), Stopped> {
    let Some(remote) = &repo.chat_remote else { return Ok(()) };
    let path = repo.path.as_path();
    let fetched = quiet_git(path).args(["fetch", "--quiet", remote]).output().map_err(|e| e.to_string())?;
    if !fetched.status.success() {
        return Err(format!("Couldn't fetch {remote}: {}", tail(&String::from_utf8_lossy(&fetched.stderr), 4)).into());
    }
    let wanted = format!("{remote}/main");
    if count(path, &format!("HEAD..{wanted}")).unwrap_or(0) == 0 {
        return Ok(());
    }
    let merged = quiet_git(path).args(["merge", "--no-edit", &wanted]).output().map_err(|e| e.to_string())?;
    if merged.status.success() {
        return Ok(());
    }
    let text = format!("{}{}", String::from_utf8_lossy(&merged.stdout), String::from_utf8_lossy(&merged.stderr));
    let files = quiet_git(path).args(["diff", "--name-only", "--diff-filter=U"]).output().map_err(|e| e.to_string())?;
    let files: Vec<String> = String::from_utf8_lossy(&files.stdout).lines().map(str::to_string).collect();
    if !files.is_empty() {
        let _ = quiet_git(path).args(["merge", "--abort"]).output();
        return Err(Stopped::Conflict { with: wanted, files });
    }
    if text.contains("would be overwritten by merge") {
        return Err(format!("{wanted} changes files you have uncommitted work in. Commit or stash it, then try again.").into());
    }
    Err(format!("Couldn't merge {wanted}: {}", tail(&text, 4)).into())
}

/// The script's output, cut to its last lines: errors come at the end.
fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.trim_end().lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

impl Workspace {
    /// Look for Chat's own repository among the projects, off the main thread.
    pub(super) fn find_own_repo(&mut self, cx: &mut Context<Self>) {
        let folders: Vec<PathBuf> = self.projects.iter().filter_map(|p| p.path.clone()).collect();
        cx.spawn(async move |this, cx| {
            let found = cx.background_executor().spawn(async move { folders.into_iter().find_map(|f| own_repo(&f)) }).await;
            let _ = this.update(cx, |s, cx| {
                s.own_repo = found;
                s.check_for_update(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Work out how far Chat's repository has moved past this build, fetching
    /// its remote first when that's due (as the Changes page does for the
    /// repository it shows). Called as Git changes and now and then besides.
    pub(super) fn check_for_update(&mut self, cx: &mut Context<Self>) {
        const FETCH_EVERY: Duration = Duration::from_secs(180);
        let Some(repo) = self.own_repo.clone() else { return };
        if self.update_checking {
            return;
        }
        let fetch = self.window_active && self.git_fetched.get(&repo.path).is_none_or(|at| at.elapsed() >= FETCH_EVERY);
        if fetch {
            self.git_fetched.insert(repo.path.clone(), std::time::Instant::now());
        }
        self.update_checking = true;
        cx.spawn(async move |this, cx| {
            let update = cx
                .background_executor()
                .spawn(async move {
                    if fetch {
                        let _ = git::fetch_quietly(&repo.path);
                        if let Some(remote) = &repo.chat_remote {
                            let _ = quiet_git(&repo.path).args(["fetch", "--quiet", remote]).output();
                        }
                    }
                    update_in(&repo)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.update_checking = false;
                if s.update != update {
                    s.update = update;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Build and install Chat from its repository, then quit and open the new
    /// build: at once when no turn is running, else when the last one ends.
    pub(super) fn install_and_restart(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.own_repo.clone() else { return };
        if self.installing {
            return;
        }
        // A build already waiting on turns: a second click stops waiting.
        if self.restart_pending {
            return self.restart(cx);
        }
        self.installing = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let built = cx
                .background_executor()
                .spawn(async move {
                    // A fork takes Chat's latest first, so the build has it.
                    merge_chat(&repo)?;
                    let repo = repo.path;
                    let mut cmd = Command::new(repo.join("scripts/install-app.sh"));
                    cmd.current_dir(&repo).stdin(Stdio::null());
                    // cargo lives on the shell's PATH, not the bare one an app from the Dock starts with.
                    if let Some(path) = crate::agent::shell_path() {
                        cmd.env("PATH", path);
                    }
                    match cmd.output() {
                        Ok(out) if out.status.success() => Ok(()),
                        Ok(out) => {
                            let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
                            Err(tail(&text, 6).into())
                        }
                        Err(e) => Err(Stopped::Failed(e.to_string())),
                    }
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.installing = false;
                cx.notify();
                match built {
                    Ok(()) => {}
                    Err(Stopped::Conflict { with, files }) => {
                        let n = files.len();
                        let detail = format!("It conflicts with your branch in {n} file{}. Nothing was changed or built.", if n == 1 { "" } else { "s" });
                        let action = super::toast::ToastAction::ResolveUpdate { prompt: merge_prompt(&with, &files) };
                        s.show_toast(format!("Couldn't merge {with}"), Some(detail.into()), Some(action), cx);
                        return;
                    }
                    Err(Stopped::Failed(why)) => {
                        s.show_toast("Couldn't install Chat", Some(why.into()), None, cx);
                        return;
                    }
                }
                // Restarting would cut short the turns still running: wait for the last one.
                if s.any_thread_busy() {
                    s.restart_pending = true;
                    s.show_toast("Installed the new build", Some("Chat restarts once the last turn ends.".into()), None, cx);
                    return;
                }
                s.restart(cx);
            });
        })
        .detach();
    }

    /// Have an agent merge Chat's `main` in Chat's own repository, in a thread of its own.
    pub(super) fn resolve_update(&mut self, prompt: String, cx: &mut Context<Self>) {
        let Some(repo) = self.own_repo.clone() else { return };
        let Some(project) = self.projects.iter().position(|p| p.path.as_ref() == Some(&repo.path)) else { return };
        if project != self.project {
            self.select_project(project, cx);
        }
        self.start_thread(cx);
        let Some(id) = self.current_thread().map(|t| t.id) else { return };
        self.send_prompt(id, "fix: merge chat's latest".into(), prompt.clone(), prompt, cx);
    }

    fn any_thread_busy(&self) -> bool {
        self.projects.iter().flat_map(|p| &p.threads).any(|t| t.state.busy())
    }

    /// The restart a build left waiting on running turns, once none is left.
    pub(super) fn restart_when_idle(&mut self, cx: &mut Context<Self>) {
        if self.restart_pending && !self.any_thread_busy() {
            self.restart(cx);
        }
    }

    /// Quit and open the installed build.
    fn restart(&mut self, cx: &mut Context<Self>) {
        self.restart_pending = false;
        cx.notify();
        // Edits left for ⌘ S would be lost: keep this build running for them.
        if self.edits.keys().any(|p| self.needs_asking(p)) {
            self.show_toast(
                "Installed the new build",
                Some("Save or close your unsaved files, then quit and reopen Chat to use it.".into()),
                None,
                cx,
            );
            return;
        }
        self.save_all_edits(cx);
        // Open the new build once this one has gone.
        let script = "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; open \"$2\"";
        let reopen = Command::new("sh")
            .args(["-c", script, "sh", &std::process::id().to_string()])
            .arg(installed_app())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match reopen {
            Ok(waiting) => {
                // Quitting stops what the app started: not this.
                crate::reap::spare(waiting.id());
                cx.quit()
            }
            Err(e) => self.show_toast("Installed, but couldn't restart", Some(e.to_string().into()), None, cx),
        }
    }

    /// The rail's button for it, when a project is Chat's own repository.
    pub(super) fn install_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.own_repo.as_ref()?;
        let colors = palette(cx);
        let cap = super::chrome::Cap::Top;
        if self.installing {
            // The loader turns while the build runs.
            let button = div().with_animation("install-spin", Animation::new(Duration::from_secs(1)).repeat(), move |d, t| {
                let glyph = gpui_component::Icon::new(IconName::LoaderCircle).rotate(percentage(t));
                d.child(super::chrome::rail_button(colors, "install-restart", glyph, true, 0, Some("Building and installing…"), cap))
            });
            return Some(button.into_any_element());
        }
        let Update { new, upstream, chat } = self.update;
        let commits = |n: usize| format!("{n} commit{}", if n == 1 { "" } else { "s" });
        let (lit, count, tip) = if self.restart_pending {
            (true, 0, "Installed: restarts once the last turn ends. Click to restart now".to_string())
        } else {
            let mut tip = match (new, chat) {
                (0, 0) => "Build, install and restart Chat".to_string(),
                (0, _) => "Merge, build, install and restart Chat".to_string(),
                (n, 0) => format!("{} since this build: build, install and restart Chat", commits(n)),
                (n, _) => format!("{} since this build: merge, build, install and restart Chat", commits(n)),
            };
            if chat > 0 {
                let remote = self.own_repo.as_ref().and_then(|r| r.chat_remote.clone()).unwrap_or_default();
                tip += &format!("\n{} new on {remote}/main, merged in first", commits(chat));
            }
            if upstream > 0 {
                tip += &format!("\n{} on the remote to pull first", commits(upstream));
            }
            (new + chat > 0, new + upstream + chat, tip)
        };
        // A build waiting to restart into is blue, as lit rail buttons are; new commits are rose.
        let accent = if self.restart_pending { colors.blue } else { colors.rose };
        let button = super::chrome::tinted_rail_button(colors, accent, "install-restart", IconName::ArrowDown, lit, count, None, cap)
            .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(w, cx))
            .on_click(cx.listener(|s, _, _, cx| s.install_and_restart(cx)));
        Some(button.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, git, is_chat_url, merge_chat, own_repo, tail, update_in};
    use std::path::{Path, PathBuf};

    #[test]
    fn knows_chat_by_any_remote_url() {
        assert!(is_chat_url("git@github.com:blackmann/chat"));
        assert!(is_chat_url("https://github.com/blackmann/chat"));
        assert!(is_chat_url("git@personal:blackmann/chat"));
        assert!(!is_chat_url("git@personal:qwamicodes/chat"));
        assert!(!is_chat_url("https://github.com/notblackmann/chat"));
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// Chat's repository at `<tmp>/blackmann/chat`, and a fork of it whose
    /// `origin` is elsewhere and whose `upstream` is Chat's.
    fn fork(name: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("chat-self-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let chat = base.join("blackmann/chat");
        std::fs::create_dir_all(chat.join("scripts")).unwrap();
        git(&chat, &["init", "-q", "-b", "main"]);
        std::fs::write(chat.join("scripts/install-app.sh"), "").unwrap();
        std::fs::write(chat.join("a.txt"), "one\n").unwrap();
        git(&chat, &["add", "."]);
        git(&chat, &["commit", "-q", "-m", "one"]);
        let mine = base.join("qwamicodes/chat");
        std::fs::create_dir_all(&mine).unwrap();
        git(&base, &["clone", "-q", chat.to_str().unwrap(), mine.to_str().unwrap()]);
        git(&mine, &["remote", "rename", "origin", "upstream"]);
        git(&mine, &["remote", "add", "origin", "git@personal:qwamicodes/chat.git"]);
        git(&mine, &["checkout", "-q", "-b", "mine"]);
        (chat, mine)
    }

    #[test]
    fn a_fork_merges_chats_main_before_building() {
        let (chat, mine) = fork("merge");
        let repo = own_repo(&mine).expect("a fork of Chat is Chat's own repo");
        assert_eq!(repo.chat_remote.as_deref(), Some("upstream"));
        std::fs::write(mine.join("b.txt"), "mine\n").unwrap();
        git(&mine, &["add", "."]);
        git(&mine, &["commit", "-q", "-m", "mine"]);
        std::fs::write(chat.join("c.txt"), "theirs\n").unwrap();
        git(&chat, &["add", "."]);
        git(&chat, &["commit", "-q", "-m", "theirs"]);
        merge_chat(&repo).unwrap();
        assert!(mine.join("b.txt").is_file() && mine.join("c.txt").is_file(), "both sides' commits");
        assert_eq!(update_in(&repo).chat, 0, "nothing left to merge");
        let _ = std::fs::remove_dir_all(chat.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_conflicting_merge_is_undone() {
        let (chat, mine) = fork("conflict");
        let repo = own_repo(&mine).unwrap();
        std::fs::write(mine.join("a.txt"), "mine\n").unwrap();
        git(&mine, &["commit", "-q", "-am", "mine"]);
        std::fs::write(chat.join("a.txt"), "theirs\n").unwrap();
        git(&chat, &["commit", "-q", "-am", "theirs"]);
        let err = merge_chat(&repo).unwrap_err();
        let super::Stopped::Conflict { with, files } = err else { panic!("{err:?}") };
        assert_eq!((with.as_str(), files.as_slice()), ("upstream/main", &["a.txt".to_string()][..]));
        let prompt = super::merge_prompt(&with, &files);
        assert!(prompt.contains("- a.txt"));
        assert!(prompt.contains("push this branch to the remote it tracks, never to `upstream/main`"), "{prompt}");
        assert_eq!(std::fs::read_to_string(mine.join("a.txt")).unwrap(), "mine\n", "left as it was");
        assert_eq!(git::conflicted(&mine), 0);
        let _ = std::fs::remove_dir_all(chat.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn uncommitted_work_in_the_way_is_said_plainly() {
        let (chat, mine) = fork("dirty");
        let repo = own_repo(&mine).unwrap();
        std::fs::write(chat.join("a.txt"), "theirs\n").unwrap();
        git(&chat, &["commit", "-q", "-am", "theirs"]);
        std::fs::write(mine.join("a.txt"), "unsaved\n").unwrap();
        let super::Stopped::Failed(why) = merge_chat(&repo).unwrap_err() else { panic!("not a conflict") };
        assert!(why.contains("uncommitted"), "{why}");
        assert_eq!(std::fs::read_to_string(mine.join("a.txt")).unwrap(), "unsaved\n");
        let _ = std::fs::remove_dir_all(chat.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn keeps_the_last_lines() {
        assert_eq!(tail("a\nb\nc\nd\n", 2), "c\nd");
        assert_eq!(tail("only", 6), "only");
    }
}
