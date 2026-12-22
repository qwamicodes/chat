//! The stack side of Divide & commit: the branches its groups go on, each to
//! be a pull request into the one below; the branch it all goes into; making
//! the stack, publishing it, and taking it back. See `git::stack` for how
//! it's made, and `github` for how it's published.
use super::divide::{Divide, MAX_FILES, name_branches, uncounted};
use super::toast::ToastKind;
use super::ui::*;
use super::*;
use crate::{
    git::stack::{self, Footing, Layer},
    github,
    icons::Glyph,
};
use gpui_component::{
    Disableable, IconName, Selectable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, Textarea},
};

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else if one.ends_with("ch") { "es" } else { "s" })
}

impl Workspace {
    /// What a repository's stack base is remembered under: its main checkout,
    /// so worktrees share it.
    fn stack_key(&self, root: &Path) -> PathBuf {
        self.snapshot_of(root).filter(|s| super::git_panel::same_dir(&s.root, root)).and_then(|s| s.worktrees.first()).map_or_else(|| root.to_path_buf(), |w| w.path.clone())
    }

    /// The branch stacks from `root` go into: the one picked, else the
    /// repository's default once GitHub has said what that is.
    pub(super) fn stack_base(&self, root: &Path) -> Option<String> {
        let picked = self.settings.stack_bases.get(&self.stack_key(root)).cloned();
        picked.or_else(|| self.divides.get(root)?.target.as_ref()?.as_ref().ok().map(|t| t.default_branch.clone()))
    }

    /// Ask GitHub where this repository's stacks can go.
    pub(super) fn find_stack_target(&mut self, root: &Path, cx: &mut Context<Self>) {
        let key = root.to_path_buf();
        let Some(state) = self.divides.get_mut(root) else { return };
        if state.targeting.is_some() || matches!(state.target, Some(Ok(_))) {
            return;
        }
        state.targeting = Some(cx.spawn(async move |this, cx| {
            let job = key.clone();
            let found = cx.background_executor().spawn(async move { github::target(&job) }).await;
            let _ = this.update(cx, |s, cx| {
                if let Some(state) = s.divides.get_mut(&key) {
                    state.targeting = None;
                    state.target = Some(found);
                }
                // The default branch may be another than the one guessed.
                s.read_divide(key, cx);
                cx.notify();
            });
        }));
    }

    /// A branch on top of the others, holding the picked groups if any.
    pub(super) fn stack_new_branch(&mut self, root: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.divide_mut(root) else { return };
        let id = state.plan.add_branch("");
        let picked: Vec<u64> = state.plan.groups.iter().map(|g| g.id).filter(|g| state.picked.contains(g)).collect();
        for group in picked {
            state.plan.put_on_branch(group, id);
        }
        state.picked.clear();
        name_branches(&mut state.plan);
        self.stack_open_branch(root, Some(id), window, cx);
        self.divide_changed(root, cx);
    }

    /// Edit branch `id`'s name and pull request; `None` closes the editor.
    fn stack_open_branch(&mut self, root: &Path, id: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        // Nothing is being edited while the boxes are filled, so filling them edits nothing.
        self.stack_editing = None;
        self.divide_open_group(root, None, window, cx);
        let branch = id.and_then(|id| self.divides.get(root)?.plan.branches.iter().find(|b| b.id == id)).cloned();
        if let Some(branch) = branch {
            self.stack_name.update(cx, |i, cx| i.set_value(branch.name, window, cx));
            self.stack_title.update(cx, |i, cx| i.set_value(branch.title, window, cx));
            self.stack_body.update(cx, |i, cx| i.set_value(branch.body, window, cx));
            self.stack_editing = Some((root.to_path_buf(), branch.id));
        }
        cx.notify();
    }

    /// The branch editor changed: keep it in the plan.
    pub(super) fn stack_branch_changed(&mut self, cx: &mut Context<Self>) {
        let Some((root, id)) = self.stack_editing.clone() else { return };
        let name = self.stack_name.read(cx).value().trim().to_string();
        let title = self.stack_title.read(cx).value().to_string();
        let body = self.stack_body.read(cx).value().to_string();
        let Some(branch) = self.divide_mut(&root).and_then(|s| s.plan.branches.iter_mut().find(|b| b.id == id)) else { return };
        if (&branch.name, &branch.title, &branch.body) != (&name, &title, &body) {
            (branch.name, branch.title, branch.body) = (name, title, body);
            self.divide_changed(&root, cx);
        }
    }

    /// Commit every group on its branch, then push the branches and open
    /// their pull requests. Nothing changes unless all the commits can be made.
    pub(super) fn stack_create(&mut self, root: &Path, cx: &mut Context<Self>) {
        let base = self.stack_base(root);
        let working = self.agent_working_in(root);
        let Some(state) = self.divides.get_mut(root) else { return };
        let Some(Ok(target)) = state.target.clone() else { return };
        if working || state.committing || state.publishing {
            return;
        }
        name_branches(&mut state.plan);
        let layers: Vec<Layer> = state
            .plan
            .branches
            .iter()
            .map(|b| Layer {
                name: b.name.clone(),
                title: b.title.clone(),
                body: b.body.clone(),
                commits: state.plan.on_branch(b.id).filter(|g| !g.keys.is_empty()).map(|g| (g.message.clone(), g.keys.iter().cloned().collect())).collect(),
            })
            .filter(|l| !l.commits.is_empty())
            .collect();
        if let Some(l) = layers.iter().find(|l| l.commits.iter().any(|(m, _)| m.trim().is_empty())) {
            let why = format!("A commit on {} needs a message first. Write one, or have the agent write it.", if l.name.is_empty() { "a branch" } else { &l.name });
            self.show_toast("Nothing was committed", Some(why.into()), None, cx);
            return;
        }
        let base = base.unwrap_or_else(|| target.default_branch.clone());
        state.committing = true;
        state.publish_error = None;
        // A suggestion still being written is about lines that won't be here.
        state.suggesting = None;
        let root = root.to_path_buf();
        cx.spawn(async move |this, cx| {
            let job = root.clone();
            let built = cx.background_executor().spawn(async move { stack::build(&job, &base, Some(&target.remote), &layers) }).await;
            let _ = this.update(cx, |s, cx| {
                let Some(state) = s.divides.get_mut(&root) else { return };
                state.committing = false;
                match built {
                    Ok(stack) => {
                        state.plan.groups.clear();
                        state.plan.branches.clear();
                        state.plan.undo = None;
                        state.plan.stack = Some(stack);
                        state.picked.clear();
                        state.open = None;
                        s.divide_editing = None;
                        s.stack_editing = None;
                        s.divide_changed(&root, cx);
                        s.stack_publish(&root, cx);
                    }
                    Err(error) => s.git_failed(root.clone(), "Making the stack", error, cx),
                }
                s.stack_settled(root, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Git moved: read what shows it again.
    fn stack_settled(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.git_revision += 1;
        self.git_diffs.clear();
        self.refresh_git(cx);
        self.read_divide(root, cx);
        cx.notify();
    }

    /// Push the last stack made and open its pull requests, or do what's left of it.
    fn stack_publish(&mut self, root: &Path, cx: &mut Context<Self>) {
        let draft = !self.settings.stack_ready;
        let Some(state) = self.divides.get_mut(root) else { return };
        let (Some(mut stack), Some(Ok(target))) = (state.plan.stack.clone(), state.target.clone()) else { return };
        if state.publishing {
            return;
        }
        state.publishing = true;
        state.publish_error = None;
        let root = root.to_path_buf();
        cx.spawn(async move |this, cx| {
            let job = root.clone();
            let (stack, done) = cx
                .background_executor()
                .spawn(async move {
                    let done = github::publish(&job, &mut stack, &target, draft);
                    (stack, done)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                let n = stack.rungs.len();
                if let Some(state) = s.divides.get_mut(&root) {
                    state.publishing = false;
                    state.plan.stack = Some(stack);
                    state.publish_error = done.as_ref().err().cloned();
                }
                match done {
                    Ok(()) => s.show_notice(ToastKind::Success, format!("Stacked {}", plural(n, "pull request")), None, None, cx),
                    Err(error) => s.git_failed(root.clone(), "Publishing the stack", error, cx),
                }
                s.divide_changed(&root, cx);
                s.refresh_prs(cx);
                s.stack_settled(root, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Take the last stack back while it isn't pushed.
    fn stack_undo(&mut self, root: &Path, cx: &mut Context<Self>) {
        let Some(state) = self.divides.get_mut(root) else { return };
        let Some(stack) = state.plan.stack.clone().filter(|_| !state.publishing && !state.committing) else { return };
        state.committing = true;
        let root = root.to_path_buf();
        cx.spawn(async move |this, cx| {
            let job = root.clone();
            let done = cx.background_executor().spawn(async move { stack::undo(&job, &stack) }).await;
            let _ = this.update(cx, |s, cx| {
                if let Some(state) = s.divides.get_mut(&root) {
                    state.committing = false;
                    if done.is_ok() {
                        state.plan.stack = None;
                        state.publish_error = None;
                    }
                }
                match done {
                    Ok(()) => s.show_notice(ToastKind::Success, "Stack taken back", Some("The changes are uncommitted again, staged as they were.".into()), None, cx),
                    Err(error) => s.show_toast("Couldn't undo", Some(error.into()), None, cx),
                }
                s.divide_changed(&root, cx);
                s.stack_settled(root, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Put commits and files back as they were before the last stack, once asked.
    fn stack_restore(&mut self, root: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(backup) = self.divides.get(root).and_then(|s| s.plan.stack.as_ref()).map(|s| s.backup.clone()) else { return };
        let detail = "Your commits and files go back to how they were just before the stack was made. What's here now is backed up first. The stack's branches and pull requests stay.";
        let answer = window.prompt(PromptLevel::Warning, "Restore the backup?", Some(detail), &["Restore", "Cancel"], cx);
        let root = root.to_path_buf();
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let job = root.clone();
            let done = cx.background_executor().spawn(async move { stack::restore(&job, &backup) }).await;
            let _ = this.update(cx, |s, cx| {
                match done {
                    Ok(on) => s.show_notice(ToastKind::Success, "Backup restored", Some(format!("You're on {on}, with your changes uncommitted.").into()), None, cx),
                    Err(error) => s.git_failed(root.clone(), "Restoring the backup", error, cx),
                }
                s.stack_settled(root, cx);
            });
        })
        .detach();
    }

    /// "into main ▾": the branch the lowest pull request goes into.
    pub(super) fn stack_base_row(&self, colors: Palette, root: &Path, state: &Divide, cx: &mut Context<Self>) -> Div {
        let line = row().gap_1().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.muted));
        let name = |text: String| div().min_w_0().truncate().font_family(crate::theme::mono()).text_color(rgb(colors.blue)).child(text);
        let footing = match &state.footing {
            // Already in a stack: its base is settled.
            Some(Ok(f)) if f.below.len() > 1 => return line.child("Adds to your stack into").child(name(f.base.clone())),
            other => other.as_ref(),
        };
        let base = self.stack_base(root).or_else(|| footing.and_then(|f| f.as_ref().ok()).map(|f| f.base.clone()));
        let Some(base) = base else { return line.child("Finding the default branch…") };
        let trigger = row()
            .id("stack-base")
            .debug_selector(|| "stack-base".into())
            .min_w_0()
            .gap(px(3.))
            .px(px(5.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
            .child("from")
            .child(name(base.clone()))
            .child(icon(IconName::ChevronDown).size(px(10.)))
            .tooltip(|w, cx| gpui_component::tooltip::Tooltip::new("The branch the stack starts from and merges into, brought up to date first").build(w, cx));
        let root = root.to_path_buf();
        let picker = self.popover_trigger("stack-base", trigger, Anchor::BottomLeft, 260., Some("Start from a branch…"), move |s, weak, _| {
            use crate::menu::{Entry, Item};
            let Some(snapshot) = s.snapshot_of(&root) else { return Vec::new() };
            let target = s.divides.get(&root).and_then(|d| d.target.as_ref()?.as_ref().ok().cloned());
            // Pull requests go into branches the remote has.
            let mut names: Vec<String> = match &target {
                Some(t) => snapshot.remote_branches.iter().filter_map(|b| b.strip_prefix(&format!("{}/", t.remote))).filter(|b| *b != "HEAD").map(str::to_owned).collect(),
                None => snapshot.local_branches.clone(),
            };
            let default = target.map(|t| t.default_branch);
            names.sort_by_key(|n| (Some(n) != default.as_ref(), !["main", "master", "staging", "development", "develop", "dev"].contains(&n.as_str())));
            let mut entries = vec![Entry::Label("Start from, and merge into".into())];
            for branch in names {
                let (weak, root, pick) = (weak.clone(), root.clone(), branch.clone());
                let mut item = Item::new(branch.clone()).icon(Glyph::Branch).checked(branch == base);
                if Some(&branch) == default.as_ref() {
                    item = item.detail("default");
                }
                entries.push(Entry::Item(item.on_click(move |_, cx| {
                    let _ = weak.update(cx, |s, cx| {
                        let key = s.stack_key(&root);
                        s.settings.stack_bases.insert(key, pick.clone());
                        let _ = s.settings.save();
                        s.read_divide(root.clone(), cx);
                        cx.notify();
                    });
                })));
            }
            entries
        }, cx);
        line.child(picker)
    }

    /// The last stack made: how publishing it went, its pull requests, and ways back.
    pub(super) fn stack_banner(&self, colors: Palette, root: &Path, state: &Divide, busy: bool, cx: &mut Context<Self>) -> Option<Div> {
        let stack = state.plan.stack.as_ref()?;
        let n = stack.rungs.len();
        let r = || root.to_path_buf();
        let small = px(crate::theme::scaled_ui(12.));
        let (title, tone) = if state.publishing {
            (format!("Pushing, and opening {}…", plural(n, "pull request")), colors.blue_tint)
        } else if stack.published {
            (format!("Stacked {} into {}", plural(n, "pull request"), stack.base), colors.blue_tint)
        } else if stack.pushed {
            ("The branches are pushed, but not every pull request is open".into(), colors.amber_tint)
        } else {
            (format!("Made {}, not pushed yet", plural(stack.rungs.len(), "branch")), colors.amber_tint)
        };
        let mut banner = col().gap_1().px_2().py(px(6.)).rounded(px(5.)).bg(rgb(tone)).text_size(small).child(
            row().gap_2().items_start().when(state.publishing, |s| s.child(spinner(colors))).child(div().flex_1().min_w_0().child(title)).when(stack.published && !state.publishing, |s| {
                let root = r();
                s.child(Button::new("stack-dismiss").xsmall().ghost().icon(IconName::Close).tooltip("Dismiss").on_click(cx.listener(move |s, _, _, cx| {
                    if let Some(state) = s.divides.get_mut(&root) {
                        state.plan.stack = None;
                    }
                    s.divide_changed(&root, cx);
                })))
            }),
        );
        for (i, rung) in stack.rungs.iter().enumerate() {
            let number = rung.url.as_deref().and_then(|u| u.rsplit('/').next()).map(|n| format!("#{n}"));
            let url = rung.url.clone();
            banner = banner.child(
                row()
                    .id(("stack-rung", i))
                    .gap_2()
                    .child(div().flex_shrink_0().text_color(rgb(colors.muted)).child(number.unwrap_or_else(|| format!("{}.", i + 1))))
                    .child(div().min_w_0().truncate().font_family(crate::theme::mono()).child(rung.name.clone()))
                    .when_some(url, |s, url| s.cursor_pointer().hover(|s| s.text_color(rgb(colors.blue))).on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url)))),
            );
        }
        if let Some(error) = state.publish_error.as_ref().filter(|_| !state.publishing) {
            banner = banner.child(div().text_color(rgb(colors.red)).line_clamp(4).child(error.clone()));
        }
        for note in &stack.notes {
            banner = banner.child(div().text_color(rgb(colors.muted)).child(note.clone()));
        }
        if state.publishing {
            return Some(banner);
        }
        let mut actions = row().gap_1().flex_wrap();
        if !stack.published {
            let root = r();
            let can = matches!(state.target, Some(Ok(_)));
            actions = actions.child(
                Button::new("stack-retry")
                    .debug_selector(|| "stack-retry".into())
                    .xsmall()
                    .primary()
                    .label(if state.publish_error.is_some() { "Retry" } else { "Publish" })
                    .disabled(busy || !can)
                    .tooltip("Do what's left: push, and open the pull requests that aren't")
                    .on_click(cx.listener(move |s, _, _, cx| s.stack_publish(&root, cx))),
            );
        }
        if !stack.pushed {
            let root = r();
            actions = actions.child(
                Button::new("stack-undo")
                    .debug_selector(|| "stack-undo".into())
                    .xsmall()
                    .label("Undo")
                    .disabled(busy)
                    .tooltip("Take the branches and commits back; the changes stay, uncommitted")
                    .on_click(cx.listener(move |s, _, _, cx| s.stack_undo(&root, cx))),
            );
        } else {
            let root = r();
            actions = actions.child(
                Button::new("stack-restore")
                    .xsmall()
                    .ghost()
                    .label("Restore backup…")
                    .disabled(busy)
                    .tooltip("Put your commits and files back as they were before the stack")
                    .on_click(cx.listener(move |s, _, window, cx| s.stack_restore(&root, window, cx))),
            );
            if stack.published {
                actions = actions.child(Button::new("stack-prs").xsmall().ghost().label("Show in PRs").on_click(cx.listener(|s, _, _, cx| s.show_side(Side::Prs, cx))));
            }
        }
        Some(banner.child(actions))
    }

    /// The branches the new ones would go on top of.
    pub(super) fn stack_below(&self, colors: Palette, state: &Divide) -> Option<Div> {
        if state.plan.groups.is_empty() {
            return None;
        }
        let small = px(crate::theme::scaled_ui(12.));
        match state.footing.as_ref()? {
            Err(why) => Some(div().px_2().py(px(5.)).rounded(px(5.)).bg(rgb(colors.amber_tint)).text_size(small).child(why.clone())),
            Ok(Footing { below, base, unpushed }) => {
                if below.is_empty() && *unpushed == 0 {
                    return None;
                }
                let mut list = col().gap_1().text_size(small).text_color(rgb(colors.muted));
                for (i, name) in below.iter().enumerate() {
                    list = list.child(pr_line(colors, i + 1, name).child(div().flex_shrink_0().child("yours, as it is")));
                }
                if *unpushed > 0 {
                    list = list.child(format!("{} on {base} not pushed yet: in the first pull request.", plural(*unpushed, "commit")));
                }
                Some(list)
            }
        }
    }

    /// Branch `n` of the plan, above its groups: its pull request, how big it
    /// is, and moving it up or down the stack.
    pub(super) fn stack_branch_header(&self, colors: Palette, root: &Path, state: &Divide, n: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let plan = &state.plan;
        let branch = &plan.branches[n];
        let id = branch.id;
        let holds = |b: u64| plan.on_branch(b).any(|g| !g.keys.is_empty());
        let footing = state.footing.as_ref().and_then(|f| f.as_ref().ok());
        let below = footing.map_or(&[][..], |f| &f.below[..]);
        let place = below.len() + plan.branches[..n].iter().filter(|b| holds(b.id)).count() + 1;
        let into = plan.branches[..n]
            .iter()
            .rev()
            .find(|b| holds(b.id))
            .map(|b| b.name.clone())
            .or_else(|| below.last().cloned())
            .or_else(|| self.stack_base(root))
            .or_else(|| footing.map(|f| f.base.clone()))
            .unwrap_or_default();
        let open = self.stack_editing.as_ref().is_some_and(|(r, b)| r == root && *b == id);
        let files = plan.branch_files(id, uncounted);
        let r = || root.to_path_buf();
        let (or, ur, dr, xr) = (r(), r(), r(), r());
        let name = if branch.name.is_empty() { "unnamed".to_string() } else { branch.name.clone() };
        let title = branch.title.lines().next().unwrap_or_default().to_string();
        let shift = |id_: &'static str, glyph: IconName, off: bool, tip: &'static str, root: PathBuf, earlier: bool, cx: &mut Context<Self>| {
            Button::new((id_, id)).xsmall().ghost().icon(glyph).disabled(off).tooltip(tip).on_click(cx.listener(move |s, _, _, cx| {
                cx.stop_propagation();
                if let Some(state) = s.divides.get_mut(&root) {
                    state.plan.shift_branch(id, earlier);
                }
                s.divide_changed(&root, cx);
            }))
        };
        col()
            .id(("stack-branch", id))
            .mt_1()
            .px_2()
            .py(px(5.))
            .gap(px(2.))
            .rounded(px(6.))
            .bg(rgb(if open { colors.selected } else { colors.panel }))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors.hover)))
            .on_click(cx.listener(move |s, _, window, cx| s.stack_open_branch(&or, (!open).then_some(id), window, cx)))
            .child(
                pr_line(colors, place, &name)
                    .child(shift("stack-down", IconName::ChevronUp, n == 0, "Lower in the stack: merged earlier", ur, true, cx))
                    .child(shift("stack-up", IconName::ChevronDown, n + 1 >= plan.branches.len(), "Higher in the stack: merged later", dr, false, cx))
                    .when(plan.branches.len() > 1, |s| {
                        s.child(Button::new(("stack-remove", id)).xsmall().ghost().icon(IconName::Close).tooltip("Remove the branch; its commits join the one beside it").on_click(cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(state) = s.divides.get_mut(&xr) {
                                state.plan.remove_branch(id);
                            }
                            if s.stack_editing.as_ref().is_some_and(|(_, b)| *b == id) {
                                s.stack_editing = None;
                            }
                            s.divide_changed(&xr, cx);
                        })))
                    }),
            )
            .child(
                row()
                    .gap_2()
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .text_color(rgb(colors.muted))
                    .child(div().flex_1().min_w_0().truncate().font_family(crate::theme::mono()).child(format!("→ {into}")))
                    .child(if files > MAX_FILES {
                        div()
                            .id(("stack-large", id))
                            .flex_shrink_0()
                            .text_color(rgb(colors.amber))
                            .child(format!("{files} files, over {MAX_FILES}"))
                            .tooltip(|w, cx| gpui_component::tooltip::Tooltip::new("Big to review. Break its commits down, or move some to another branch").build(w, cx))
                            .into_any_element()
                    } else {
                        div().flex_shrink_0().child(plural(files, "file")).into_any_element()
                    }),
            )
            .when(!title.is_empty(), |s| s.child(div().truncate().text_size(px(crate::theme::scaled_ui(11.5))).child(title)))
    }

    /// The branch being edited: its name, and what its pull request says.
    pub(super) fn stack_editor(&self, colors: Palette, root: &Path, state: &Divide) -> Option<Div> {
        let (at, id) = self.stack_editing.as_ref()?;
        if at != root || !state.plan.branches.iter().any(|b| b.id == *id) {
            return None;
        }
        let head = |text: &'static str| div().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.muted)).child(text);
        Some(
            col()
                .gap_1()
                .pt_2()
                .border_t_1()
                .border_color(rgb(colors.row_border))
                .child(head("Branch"))
                .child(Input::new(&self.stack_name).small())
                .child(head("Pull request"))
                .child(Input::new(&self.stack_title).small())
                .child(Textarea::new(&self.stack_body).appearance(true)),
        )
    }

    /// Making the stack: how its pull requests open, and the button.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn stack_create_row(&self, colors: Palette, root: &Path, state: &Divide, primary: bool, busy: bool, loose: usize, cx: &mut Context<Self>) -> Option<Div> {
        let new = state.plan.branches.iter().filter(|b| state.plan.on_branch(b.id).any(|g| !g.keys.is_empty())).count();
        if new == 0 {
            return None;
        }
        let below = state.footing.as_ref().and_then(|f| f.as_ref().ok()).map_or(0, |f| f.below.len());
        let ready = self.settings.stack_ready;
        let small = px(crate::theme::scaled_ui(11.5));
        let unpublished = state.plan.stack.as_ref().is_some_and(|s| !s.published);
        // Why it can't be made, if it can't.
        let blocked: Option<String> = match (&state.target, &state.footing) {
            _ if self.agent_working_in(root) => Some("An agent is working in this folder.".into()),
            _ if unpublished => Some("Publish or undo the last stack first.".into()),
            (None, _) => Some("Asking GitHub where the pull requests can go…".into()),
            (Some(Err(why)), _) => Some(why.clone()),
            (_, Some(Err(_))) => Some("See the note above the branches.".into()),
            _ => None,
        };
        let kind = if ready { "" } else { "draft " };
        let mut says = match &state.target {
            Some(Ok(t)) => format!("{} in {}", plural(new, &format!("new {kind}pull request")), t.repo),
            _ => plural(new, &format!("new {kind}pull request")),
        };
        if below > 0 {
            says += &format!(", on top of {}", plural(below, "branch"));
        }
        if loose > 0 {
            says += &format!(" · {} left out", plural(loose, "line"));
        }
        let mode = |id: &'static str, text: &'static str, to: bool, tip: &'static str, cx: &mut Context<Self>| {
            Button::new(id).xsmall().ghost().label(text).selected(ready == to).when(ready == to, |b| b.bg(rgb(colors.selected))).tooltip(tip).on_click(cx.listener(move |s, _, _, cx| {
                s.settings.stack_ready = to;
                let _ = s.settings.save();
                cx.notify();
            }))
        };
        let (sr, tr) = (root.to_path_buf(), root.to_path_buf());
        let failed = matches!(state.target, Some(Err(_)));
        Some(
            col()
                .gap_1()
                .pt_2()
                .child(
                    row()
                        .gap_1()
                        .text_size(small)
                        .text_color(rgb(colors.muted))
                        .child(div().flex_1().child("Open pull requests"))
                        .child(mode("stack-draft", "As drafts", false, "Reviewers aren't asked until you mark them ready", cx))
                        .child(mode("stack-ready", "Ready", true, "Ready for review straight away", cx)),
                )
                .child(
                    Button::new("stack-create")
                        .debug_selector(|| "stack-create".into())
                        .small()
                        .when(primary, |b| b.primary())
                        .w_full()
                        .loading(state.committing)
                        .label("Create stack")
                        .disabled(busy || state.publishing || blocked.is_some())
                        .tooltip("Commit each group on its branch, push the branches, and open a pull request for each into the one below. Your files stay as they are.")
                        .on_click(cx.listener(move |s, _, _, cx| s.stack_create(&sr, cx))),
                )
                .child(
                    row()
                        .gap_1()
                        .text_size(small)
                        .text_color(rgb(colors.muted))
                        .child(div().flex_1().min_w_0().child(blocked.unwrap_or(says)))
                        .when(failed, |s| {
                            s.child(Button::new("stack-target-again").xsmall().ghost().label("Try again").loading(state.targeting.is_some()).on_click(cx.listener(move |s, _, _, cx| s.find_stack_target(&tr, cx))))
                        }),
                ),
        )
    }
}

/// `PR 2  fix-pin-sheet`, to add buttons to.
fn pr_line(colors: Palette, place: usize, name: &str) -> Div {
    row()
        .gap_1()
        .child(div().flex_shrink_0().pr_1().text_size(px(crate::theme::scaled_ui(11.5))).text_color(rgb(colors.muted)).child(format!("PR {place}")))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(crate::theme::mono())
                .text_size(px(crate::theme::scaled_ui(12.)))
                .text_color(rgb(colors.text))
                .child(name.to_string()),
        )
}
