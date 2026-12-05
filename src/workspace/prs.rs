//! The right panel's PRs page: the repository's pull requests on GitHub,
//! through the GitHub CLI (`gh`) the user is signed into. The current
//! branch's PR, or a way to open one, then the rest; each can be opened on
//! GitHub, checked out, or merged.
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
};
use std::process::Command;

/// A pull request, as `gh` lists it.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Pr {
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub head_ref_name: String,
    #[serde(default)]
    pub base_ref_name: String,
    #[serde(default)]
    pub is_draft: bool,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub review_decision: Option<String>,
    #[serde(default)]
    pub author: Option<Author>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub(super) struct Author {
    pub login: String,
}

/// What the page knows of a repository's PRs.
#[derive(Clone, Default)]
pub(super) struct Prs {
    pub loading: bool,
    pub list: Option<Result<Vec<Pr>, String>>,
    /// The checked-out branch's PR, if it has one.
    pub current: Option<Pr>,
}

const FIELDS: &str = "number,title,url,headRefName,baseRefName,isDraft,state,reviewDecision,author";

/// `gh` in `root`, with the shell's PATH so it's found from the Dock too.
fn gh(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new("gh");
    cmd.current_dir(root).args(args).env("GH_PROMPT_DISABLED", "1").env("NO_COLOR", "1");
    if let Some(path) = crate::agent::shell_path() {
        cmd.env("PATH", path);
    }
    let out = cmd.output().map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { "The GitHub CLI (gh) isn't installed. Install it with `brew install gh`, then `gh auth login`.".into() } else { e.to_string() })?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() { "gh failed".into() } else { err })
    }
}

/// The open PRs, and the current branch's PR (open or not).
fn load(root: &Path) -> (Result<Vec<Pr>, String>, Option<Pr>) {
    let list = gh(root, &["pr", "list", "--json", FIELDS, "--limit", "50"])
        .and_then(|out| serde_json::from_slice::<Vec<Pr>>(&out).map_err(|e| e.to_string()));
    let current = gh(root, &["pr", "view", "--json", FIELDS]).ok().and_then(|out| serde_json::from_slice::<Pr>(&out).ok());
    (list, current)
}

/// Something done to PRs, run off the main thread.
#[derive(Clone)]
enum Act {
    /// Push the current branch and open a PR for it, from its commits.
    Create { draft: bool },
    Checkout(u64),
    Merge(u64, &'static str),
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
            gh(root, &args).map(|out| String::from_utf8_lossy(&out).trim().to_string())
        }
        Act::Checkout(n) => gh(root, &["pr", "checkout", &n.to_string()]).map(|_| format!("Checked out #{n}")),
        Act::Merge(n, how) => gh(root, &["pr", "merge", &n.to_string(), how]).map(|_| format!("Merged #{n}")),
    }
}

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
            let (list, current) = cx.background_executor().spawn(async move { load(&job) }).await;
            let _ = this.update(cx, |s, cx| {
                s.prs.insert(root, Prs { loading: false, list: Some(list), current });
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
        let mine = match &state.current {
            Some(pr) => self.pr_row(colors, pr, true, busy, cx).into_any_element(),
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
                for pr in prs.iter().filter(|p| state.current.as_ref().is_none_or(|c| c.number != p.number)) {
                    list = list.child(self.pr_row(colors, pr, false, busy, cx));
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
    fn pr_row(&self, colors: Palette, pr: &Pr, current: bool, busy: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let n = pr.number;
        let url = pr.url.clone();
        let review = match pr.review_decision.as_deref() {
            Some("APPROVED") => Some(("Approved", colors.green)),
            Some("CHANGES_REQUESTED") => Some(("Changes requested", colors.red)),
            Some("REVIEW_REQUIRED") => Some(("Review required", colors.amber)),
            _ => None,
        };
        let merge = |id: &'static str, text: &'static str, how: &'static str| {
            Button::new((id, n as usize)).xsmall().ghost().label(text).disabled(busy || pr.is_draft || pr.state != "OPEN").on_click(cx.listener(move |s, _, _, cx| s.pr_act(Act::Merge(n, how), cx)))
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
                    .children(review.map(|(text, hue)| div().flex_shrink_0().text_color(rgb(hue)).child(text))),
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
                    .when(!current, |s| {
                        s.child(
                            Button::new(("pr-checkout", n as usize))
                                .xsmall()
                                .ghost()
                                .label("Check out")
                                .tooltip("Switch to this PR's branch")
                                .disabled(busy)
                                .on_click(cx.listener(move |s, _, _, cx| s.pr_act(Act::Checkout(n), cx))),
                        )
                    })
                    .child(div().flex_1())
                    .child(merge("pr-squash", "Squash", "--squash"))
                    .child(merge("pr-merge", "Merge", "--merge"))
                    .child(merge("pr-rebase", "Rebase", "--rebase")),
            )
    }
}
