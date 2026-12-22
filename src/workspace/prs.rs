//! The right panel's PRs page: the repository's pull requests on GitHub,
//! through the GitHub CLI (`gh`) the user is signed into. The current
//! branch's PR, or a way to open one, then the rest; each can be opened on
//! GitHub, checked out, or merged. PRs stacked on one another show as one
//! card, reviewed, synced and merged together.
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
};
use crate::github::{self, Checks, Pr, SyncError};
use std::process::Command;

/// What the page knows of a repository's PRs.
#[derive(Clone, Default)]
pub(super) struct Prs {
    pub loading: bool,
    pub list: Option<Result<Vec<Pr>, String>>,
    /// The checked-out branch's PR, if it has one.
    pub current: Option<Pr>,
    /// Who's signed in, to tell their PRs from others'.
    pub me: Option<String>,
    /// Whether `gh` has its stack extension.
    pub stacks: bool,
}

/// Something done to PRs, run off the main thread.
#[derive(Clone)]
enum Act {
    /// Push the current branch and open a PR for it, from its commits.
    Create { draft: bool },
    Checkout(Pr),
    Merge(Pr, &'static str),
    /// To a whole stack, lowest first, all in the repository named.
    Ready(String, Vec<u64>),
    Approve(String, Vec<u64>),
    /// Add GitHub's stacks to `gh`.
    Install,
}

fn numbers(prs: &[u64]) -> String {
    prs.iter().map(|n| format!("#{n}")).collect::<Vec<_>>().join(", ")
}

fn act(root: &Path, act: &Act) -> Result<String, String> {
    match act {
        Act::Create { draft } => {
            // The branch has to be on GitHub first, tracked so later pushes follow.
            let push = Command::new("git").current_dir(root).env("GIT_TERMINAL_PROMPT", "0").args(["push", "-u", "origin", "HEAD"]).output().map_err(|e| e.to_string())?;
            if !push.status.success() {
                return Err(String::from_utf8_lossy(&push.stderr).trim().to_string());
            }
            let mut args = vec!["pr", "create", "--fill"];
            if *draft {
                args.push("--draft");
            }
            github::gh(root, None, &args).map(|out| String::from_utf8_lossy(&out).trim().to_string())
        }
        Act::Checkout(pr) => github::gh(root, pr.repo().as_deref(), &["pr", "checkout", &pr.number.to_string()]).map(|_| format!("Checked out #{}", pr.number)),
        Act::Merge(pr, how) => github::gh(root, pr.repo().as_deref(), &["pr", "merge", &pr.number.to_string(), how]).map(|_| format!("Merged #{}", pr.number)),
        Act::Ready(repo, prs) => github::ready(root, repo, prs).map(|_| numbers(prs)),
        Act::Approve(repo, prs) => github::approve(root, repo, prs).map(|_| numbers(prs)),
        Act::Install => github::install_stacks(root).map(|_| "Stacks can be synced and merged here now.".into()),
    }
}

/// How a stack is merged: what `gh` calls it, and what people do.
const MERGES: [(&str, &str, &str); 3] = [
    ("--merge", "Merge commit", "Keeps every commit as it is"),
    ("--squash", "Squash", "One commit for each pull request"),
    ("--rebase", "Rebase", "Every commit, replayed with no merge commits"),
];

impl Workspace {
    /// Read the repository's PRs again in the background.
    pub(super) fn refresh_prs(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.git_snapshot().map(|s| s.root.clone()) else { return };
        let state = self.prs.entry(root.clone()).or_default();
        if state.loading {
            return;
        }
        state.loading = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let job = root.clone();
            let read = cx.background_executor().spawn(async move { github::load(&job) }).await;
            let _ = this.update(cx, |s, cx| {
                let prs = match read {
                    Ok(l) => Prs { loading: false, list: Some(Ok(l.prs)), current: l.current, me: l.me, stacks: l.stacks },
                    Err(error) => Prs { list: Some(Err(error)), ..Default::default() },
                };
                s.prs.insert(root, prs);
                cx.notify();
            });
        })
        .detach();
    }

    fn pr_act(&mut self, what: Act, cx: &mut Context<Self>) {
        let Some(root) = self.git_snapshot().map(|s| s.root.clone()) else { return };
        if self.git_busy {
            return;
        }
        self.git_busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (job, job_act) = (root.clone(), what.clone());
            let done = cx.background_executor().spawn(async move { act(&job, &job_act) }).await;
            let _ = this.update(cx, |s, cx| {
                s.git_busy = false;
                match done {
                    Ok(said) => {
                        let title = match what {
                            Act::Create { .. } => "Pull request opened",
                            Act::Checkout(_) => "Checked out",
                            Act::Merge(..) => "Pull request merged",
                            Act::Ready(..) => "Ready for review",
                            Act::Approve(..) => "Approved",
                            Act::Install => "Installed gh stack",
                        };
                        s.show_notice(super::toast::ToastKind::Success, title, Some(said.into()), None, cx);
                    }
                    Err(error) => s.git_failed(root.clone(), "GitHub", error, cx),
                }
                s.git_revision += 1;
                s.refresh_git(cx);
                s.refresh_prs(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Bring a stack up to date: each branch rebased onto the one below, and pushed.
    fn stack_sync(&mut self, prs: Vec<Pr>, cx: &mut Context<Self>) {
        let (Some(root), Some(repo)) = (self.git_snapshot().map(|s| s.root.clone()), prs.first().and_then(Pr::repo)) else { return };
        if self.git_busy {
            return;
        }
        if self.agent_working_in(&root) {
            self.show_notice(super::toast::ToastKind::Info, "Not while an agent works", Some("Syncing rebases the branches in this folder.".into()), None, cx);
            return;
        }
        self.git_busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (job, of, stack) = (root.clone(), repo.clone(), prs.clone());
            let done = cx.background_executor().spawn(async move { github::sync(&job, &of, &stack) }).await;
            let _ = this.update(cx, |s, cx| {
                s.git_busy = false;
                match done {
                    Ok(_) => s.show_notice(super::toast::ToastKind::Success, "Stack synced", Some("Every branch is up to date and pushed.".into()), None, cx),
                    Err(SyncError::Conflict(what)) => {
                        let names: Vec<&str> = prs.iter().map(|p| p.head_ref_name.as_str()).collect();
                        let base = prs.first().map_or("", |p| p.base_ref_name.as_str());
                        let prompt = format!(
                            "Bringing my stack of branches up to date hit a conflict, and everything was put back as it was.\n\n\
Stack, lowest first: {} (into {base})\nConflict: {what}\n\n\
Please run `GH_REPO={repo} gh stack rebase` in this folder, settle each conflict so both sides' intent is kept, and carry on with \
`GH_REPO={repo} gh stack rebase --continue` until it's done. Check the code still builds. Don't push: tell me how you settled each \
conflict, and I'll sync the stack from the PRs page.",
                            names.join(", ")
                        );
                        s.show_toast("The stack has a conflict", Some(format!("{what}. Nothing was changed or pushed.").into()), Some(super::toast::ToastAction::ResolveStack { root: root.clone(), prompt }), cx);
                    }
                    Err(SyncError::Other(error)) => s.git_failed(root.clone(), "Syncing the stack", error, cx),
                }
                s.prs_moved(cx);
            });
        })
        .detach();
    }

    /// Start a thread in the stack's checkout to settle a conflict.
    pub(super) fn resolve_stack(&mut self, root: &Path, prompt: String, cx: &mut Context<Self>) {
        let beside = self.current_thread().map(|t| t.id);
        let Some(id) = beside.and_then(|b| self.start_beside(b, root, cx)).or(beside) else { return };
        self.send_prompt(id, "fix: stack conflict".into(), prompt.clone(), prompt, cx);
    }

    /// Merge a whole stack, or none of it, once asked; then its branches go.
    fn stack_merge(&mut self, prs: Vec<Pr>, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(root), Some(repo)) = (self.git_snapshot().map(|s| s.root.clone()), prs.first().and_then(Pr::repo)) else { return };
        if self.git_busy {
            return;
        }
        let (how, called, _) = self.stack_merge_method();
        let base = prs[0].base_ref_name.clone();
        let list = prs.iter().map(|p| format!("#{} {}", p.number, p.title)).collect::<Vec<_>>().join("\n");
        let detail = format!("{list}\n\n{called}. All of them merge, or none. Then their branches are deleted here and on GitHub; one with work that wasn't merged is kept.");
        let answer = window.prompt(PromptLevel::Warning, &format!("Merge {} pull requests into {base} in {repo}?", prs.len()), Some(&detail), &["Merge stack", "Cancel"], cx);
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = this.update(cx, |s, cx| {
                s.git_busy = true;
                cx.notify();
            });
            let job = root.clone();
            let done = cx.background_executor().spawn(async move { github::merge(&job, &repo, &prs, how) }).await;
            let _ = this.update(cx, |s, cx| {
                s.git_busy = false;
                match done {
                    Ok(github::Merged::Queued) => s.show_notice(super::toast::ToastKind::Info, "Merging the stack", Some("GitHub hasn't finished, or has it in a merge queue. The branches stay until you delete them.".into()), None, cx),
                    Ok(github::Merged::Done(Ok(cleaned))) => {
                        let gone = cleaned.deleted.len();
                        let mut said = format!("Deleted {gone} branch{}.", if gone == 1 { "" } else { "es" });
                        if let Some(on) = &cleaned.on {
                            said += &format!(" You're on {on}, up to date.");
                        }
                        for (name, why) in &cleaned.kept {
                            said += &format!(" Kept {name}: {why}.");
                        }
                        s.show_notice(if cleaned.kept.is_empty() { super::toast::ToastKind::Success } else { super::toast::ToastKind::Info }, format!("Stack merged into {base}"), Some(said.into()), None, cx);
                    }
                    Ok(github::Merged::Done(Err(error))) => s.git_failed(root.clone(), "The stack merged, but cleaning up", error, cx),
                    Err(error) => s.git_failed(root.clone(), "Merging the stack", error, cx),
                }
                s.prs_moved(cx);
            });
        })
        .detach();
    }

    fn stack_merge_method(&self) -> (&'static str, &'static str, &'static str) {
        MERGES.into_iter().find(|(how, ..)| Some(*how) == self.settings.stack_merge.as_deref()).unwrap_or(MERGES[0])
    }

    /// PRs and branches changed: read both again.
    fn prs_moved(&mut self, cx: &mut Context<Self>) {
        self.git_revision += 1;
        self.git_diffs.clear();
        self.refresh_git(cx);
        self.reread_divides(cx);
        self.refresh_prs(cx);
        cx.notify();
    }

    /// A stack: its PRs lowest first, and what's done to all of them together.
    fn stack_card(&self, colors: Palette, prs: Vec<Pr>, state: &Prs, index: usize, busy: bool, cx: &mut Context<Self>) -> Div {
        let base = prs[0].base_ref_name.clone();
        let repo = prs[0].repo().unwrap_or_default();
        let numbers: Vec<u64> = prs.iter().map(|p| p.number).collect();
        let drafts: Vec<u64> = prs.iter().filter(|p| p.is_draft).map(|p| p.number).collect();
        let by = |p: &Pr| p.author.as_ref().map(|a| a.login.clone());
        // GitHub doesn't let anyone approve their own.
        let others = state.me.is_some() && prs.iter().all(|p| by(p) != state.me);
        let here = self.git_snapshot().map(|s| s.branch.clone()).unwrap_or_default();
        let on_it = prs.iter().any(|p| p.head_ref_name == here);
        let mut card = col().mx_2().my_2().py_1().rounded(px(6.)).border_1().border_color(rgb(if on_it { colors.blue } else { colors.border })).child(
            row()
                .px_2()
                .py_1()
                .gap_2()
                .text_size(px(crate::theme::scaled_ui(12.)))
                .child(icon(Glyph::Rows).size(px(12.)).text_color(rgb(colors.blue)))
                .child(div().flex_shrink_0().font_weight(FontWeight::MEDIUM).child(format!("Stack of {}", prs.len())))
                .child(div().min_w_0().truncate().text_color(rgb(colors.muted)).child(format!("into {base} · {repo}"))),
        );
        for pr in &prs {
            card = card.child(self.pr_row(colors, pr, false, true, busy, cx));
        }
        let mut actions = row().px_2().py_1().gap_1().flex_wrap();
        if !drafts.is_empty() {
            let (repo, drafts) = (repo.clone(), drafts.clone());
            actions = actions.child(
                Button::new(("stack-ready-all", index))
                    .xsmall()
                    .label("Mark all ready")
                    .tooltip("Take them out of draft, so they can be reviewed and merged")
                    .disabled(busy)
                    .on_click(cx.listener(move |s, _, _, cx| s.pr_act(Act::Ready(repo.clone(), drafts.clone()), cx))),
            );
        }
        if others && prs.iter().any(|p| p.review_decision.as_deref() != Some("APPROVED")) {
            let repo = repo.clone();
            actions = actions.child(
                Button::new(("stack-approve-all", index))
                    .xsmall()
                    .label("Approve all")
                    .disabled(busy)
                    .on_click(cx.listener(move |s, _, _, cx| s.pr_act(Act::Approve(repo.clone(), numbers.clone()), cx))),
            );
        }
        if !state.stacks {
            return card.child(
                actions.child(div().text_size(px(crate::theme::scaled_ui(11.5))).text_color(rgb(colors.muted)).child("Syncing and merging a stack needs GitHub's gh stack extension.")).child(
                    Button::new(("stack-install", index)).xsmall().label("Install gh stack").tooltip("gh extension install github/gh-stack").disabled(busy).on_click(cx.listener(|s, _, _, cx| s.pr_act(Act::Install, cx))),
                ),
            );
        }
        let (sync, merge) = (prs.clone(), prs);
        let (how, called, _) = self.stack_merge_method();
        card.child(
            actions
                .child(div().flex_1())
                .child(
                    Button::new(("stack-sync", index))
                        .xsmall()
                        .ghost()
                        .label("Sync stack")
                        .tooltip(if on_it { "Rebase each branch onto the one below and the newest base, and push them" } else { "Check out one of its branches first" })
                        .disabled(busy || !on_it)
                        .on_click(cx.listener(move |s, _, _, cx| s.stack_sync(sync.clone(), cx))),
                ),
        )
        .child(
            row()
                .px_2()
                .pb_1()
                .gap_1()
                .child(div().flex_1())
                .child(
                    // Each press moves on to the next way.
                    Button::new(("stack-merge-how", index))
                        .xsmall()
                        .ghost()
                        .label(called)
                        .tooltip("How stacks are merged; click for the next way: merge commit, squash, rebase")
                        .on_click(cx.listener(move |s, _, _, cx| {
                            let at = MERGES.iter().position(|(h, ..)| *h == how).unwrap_or(0);
                            let next = MERGES[(at + 1) % MERGES.len()].0;
                            s.settings.stack_merge = (next != MERGES[0].0).then(|| next.to_string());
                            let _ = s.settings.save();
                            cx.notify();
                        })),
                )
                .child(
                    Button::new(("stack-merge", index))
                        .xsmall()
                        .primary()
                        .label("Merge stack")
                        .tooltip(if drafts.is_empty() { format!("Merge all of them at once, or none ({}), then delete their branches", called.to_lowercase()) } else { "Mark them ready first".to_string() })
                        .disabled(busy || !drafts.is_empty())
                        .on_click(cx.listener(move |s, _, window, cx| s.stack_merge(merge.clone(), window, cx))),
                ),
        )
    }

    /// The PRs page: the current branch's PR (or opening one), then the rest.
    pub(super) fn prs_page(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let Some(snapshot) = self.git_snapshot().cloned() else {
            return col().child(empty(colors, Glyph::Branch, "No Git repository", "Open a project in Git to see its pull requests."));
        };
        // Read once a repository's page is first shown.
        if !self.prs.contains_key(&snapshot.root) && self.prs_asked.borrow_mut().insert(snapshot.root.clone()) {
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |s, cx| s.refresh_prs(cx));
            })
            .detach();
        }
        let state = self.prs.get(&snapshot.root).cloned().unwrap_or_default();
        let busy = self.git_busy;
        let header = row()
            .h(px(34.))
            .flex_shrink_0()
            .pl_3()
            .pr_1()
            .gap_2()
            .border_b_1()
            .border_color(rgb(colors.row_border))
            .child(div().text_size(px(crate::theme::scaled_ui(12.))).font_weight(FontWeight::MEDIUM).text_color(rgb(colors.muted)).child("Pull requests"))
            .when(state.loading, |s| s.child(spinner(colors)))
            .child(div().flex_1())
            .child(
                Button::new("prs-refresh")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Redo)
                    .tooltip("Read them again from GitHub")
                    .disabled(state.loading)
                    .on_click(cx.listener(|s, _, _, cx| s.refresh_prs(cx))),
            );
        // This branch: its PR, or opening one.
        let listed: &[Pr] = state.list.as_ref().and_then(|l| l.as_ref().ok()).map_or(&[], |l| &l[..]);
        let stacks = github::stacks(listed);
        let stacked: HashSet<&str> = stacks.iter().flatten().map(|i| listed[*i].url.as_str()).collect();
        let in_stack = stacked.iter().any(|u| listed.iter().any(|p| p.url == **u && p.head_ref_name == snapshot.branch));
        let mine = match &state.current {
            // Shown in its stack, below.
            _ if in_stack => div().into_any_element(),
            Some(pr) => self.pr_row(colors, pr, true, false, busy, cx).into_any_element(),
            None if snapshot.upstream.is_none() && snapshot.last_commit.is_none() => div().into_any_element(),
            None => col()
                .mx_2()
                .my_2()
                .p_2()
                .gap_2()
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(colors.border))
                .child(
                    row().gap_2().child(branch_chip(colors, snapshot.branch.clone())).child(label(colors, "has no pull request")),
                )
                .child(
                    row()
                        .gap_1()
                        .child(
                            Button::new("pr-create")
                                .xsmall()
                                .label("Create pull request")
                                .tooltip("Push this branch and open a PR from its commits")
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, _, cx| s.pr_act(Act::Create { draft: false }, cx))),
                        )
                        .child(
                            Button::new("pr-create-draft")
                                .xsmall()
                                .ghost()
                                .label("As draft")
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, _, cx| s.pr_act(Act::Create { draft: true }, cx))),
                        ),
                )
                .into_any_element(),
        };
        let mut list = col().py_1();
        match &state.list {
            None => list = list.child(label(colors, "Reading pull requests…").px_3().py_2()),
            Some(Err(error)) => list = list.child(label(colors, error.clone()).px_3().py_2()),
            Some(Ok(prs)) if prs.is_empty() => list = list.child(label(colors, "No open pull requests.").px_3().py_2()),
            Some(Ok(prs)) => {
                for (i, run) in stacks.iter().enumerate() {
                    list = list.child(self.stack_card(colors, run.iter().map(|i| prs[*i].clone()).collect(), &state, i, busy, cx));
                }
                for pr in prs.iter().filter(|p| !stacked.contains(p.url.as_str()) && state.current.as_ref().is_none_or(|c| c.url != p.url)) {
                    list = list.child(self.pr_row(colors, pr, false, false, busy, cx));
                }
            }
        }
        col()
            .size_full()
            .child(header)
            .child(mine)
            .child(section(colors, "Open", state.list.as_ref().and_then(|l| l.as_ref().ok()).map(Vec::len)))
            .child(div().id("prs-list").flex_1().min_h_0().overflow_y_scroll().child(list))
    }

    /// One PR: number, title, branches, author and review, and what can be done.
    /// In a stack, it's merged with the rest rather than alone.
    fn pr_row(&self, colors: Palette, pr: &Pr, current: bool, stacked: bool, busy: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let n = pr.number;
        let url = pr.url.clone();
        let review = match pr.review_decision.as_deref() {
            Some("APPROVED") => Some(("Approved", colors.green)),
            Some("CHANGES_REQUESTED") => Some(("Changes requested", colors.red)),
            Some("REVIEW_REQUIRED") => Some(("Review required", colors.amber)),
            _ => None,
        };
        let checks = pr.checks().map(|c| match c {
            Checks::Passed => ("Checks passed", colors.green),
            Checks::Running => ("Checks running", colors.amber),
            Checks::Failed => ("Checks failed", colors.red),
        });
        let checkout = pr.clone();
        let merge = |id: &'static str, text: &'static str, how: &'static str| {
            let pr = pr.clone();
            Button::new((id, n as usize)).xsmall().ghost().label(text).disabled(busy || pr.is_draft || pr.state != "OPEN").on_click(cx.listener(move |s, _, _, cx| s.pr_act(Act::Merge(pr.clone(), how), cx)))
        };
        col()
            .id(("pr", n as usize))
            .mx_1()
            .px_2()
            .py(px(6.))
            .gap(px(3.))
            .rounded(px(6.))
            .when(current, |s| s.mx_2().my_2().border_1().border_color(rgb(colors.blue)))
            .hover(|s| s.bg(rgb(colors.hover)))
            .child(
                row()
                    .gap_2()
                    .child(div().flex_shrink_0().text_color(rgb(colors.quiet)).child(format!("#{n}")))
                    .child(div().flex_1().min_w_0().truncate().text_color(rgb(colors.text)).child(pr.title.clone()))
                    .when(pr.is_draft, |s| s.child(pill("Draft", colors.muted, colors.hover)))
                    .when(pr.state != "OPEN" && !pr.state.is_empty(), |s| s.child(pill(pr.state.to_lowercase(), colors.muted, colors.hover))),
            )
            .child(
                row()
                    .gap_2()
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .text_color(rgb(colors.muted))
                    .child(div().min_w_0().truncate().font_family(crate::theme::mono()).child(format!("{} → {}", pr.head_ref_name, pr.base_ref_name)))
                    .children(pr.author.as_ref().map(|a| div().flex_shrink_0().child(a.login.clone())))
                    .children(review.map(|(text, hue)| div().flex_shrink_0().text_color(rgb(hue)).child(text)))
                    .children(checks.map(|(text, hue)| div().flex_shrink_0().text_color(rgb(hue)).child(text))),
            )
            .child(
                row()
                    .gap_1()
                    .child(
                        Button::new(("pr-open", n as usize))
                            .xsmall()
                            .ghost()
                            .icon(IconName::ExternalLink)
                            .tooltip("Open on GitHub")
                            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url))),
                    )
                    .when(!current && self.git_snapshot().is_none_or(|s| s.branch != pr.head_ref_name), |s| {
                        s.child(
                            Button::new(("pr-checkout", n as usize))
                                .xsmall()
                                .ghost()
                                .label("Check out")
                                .tooltip("Switch to this PR's branch")
                                .disabled(busy)
                                .on_click(cx.listener(move |s, _, _, cx| s.pr_act(Act::Checkout(checkout.clone()), cx))),
                        )
                    })
                    .child(div().flex_1())
                    .when(!stacked, |s| s.child(merge("pr-squash", "Squash", "--squash")).child(merge("pr-merge", "Merge", "--merge")).child(merge("pr-rebase", "Rebase", "--rebase"))),
            )
    }
}
