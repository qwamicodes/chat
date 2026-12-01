//! What each agent turn changed, from the checkpoints taken as it began and
//! ended (see `git::checkpoint`): a card under the turn listing its files,
//! each opening the turn's diff, and staging the turn's changes alone, so a
//! turn can be committed apart from the others, like a cherry-pick.
use super::panes::{LineSource, pane_header};
use super::ui::*;
use super::*;
use crate::{git, icons::Glyph, model::TurnChanges};
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
};

/// A turn's files, with lines added and removed: `None` while being read.
pub(super) type TurnFiles = Option<Result<Vec<(PathBuf, Option<(u32, u32)>)>, String>>;

/// The most files a card lists before saying how many more there are.
const FILES_SHOWN: usize = 12;

fn key(c: &TurnChanges) -> (String, String) {
    (c.start.clone(), c.end.clone())
}

impl Workspace {
    /// The turn's files, read in the background the first time they're asked for.
    pub(super) fn turn_files(&self, c: &TurnChanges, cx: &mut Context<Self>) -> TurnFiles {
        if let Some(files) = self.turn_files.borrow().get(&key(c)) {
            return files.clone();
        }
        self.turn_files.borrow_mut().insert(key(c), None);
        let (cache, c) = (self.turn_files.clone(), c.clone());
        cx.spawn(async move |this, cx| {
            let k = key(&c);
            let files = cx.background_executor().spawn(async move { git::turn_files(&c.root, &c.start, &c.end) }).await;
            cache.borrow_mut().insert(k, Some(files));
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        None
    }

    /// The card under a turn: the files it changed, and staging them.
    pub(super) fn turn_card(&self, colors: Palette, c: &TurnChanges, cx: &mut Context<Self>) -> Option<AnyElement> {
        let files = match self.turn_files(c, cx) {
            None => return Some(label(colors, "Reading this turn's changes…").px_1().into_any_element()),
            Some(Err(_)) => return None,
            Some(Ok(files)) if files.is_empty() => return None,
            Some(Ok(files)) => files,
        };
        let (adds, dels) = files.iter().filter_map(|(_, s)| *s).fold((0, 0), |(a, d), (x, y)| (a + x, d + y));
        let busy = self.git_busy;
        let running = self.turn_staging.as_ref() == Some(&key(c));
        let id = SharedString::from(format!("turn-{}", c.end));
        let action = |name: &'static str, text: &'static str, tip: &'static str, unstage: bool, cx: &mut Context<Self>| {
            let c = c.clone();
            Button::new(SharedString::from(format!("{name}-{}", c.end)))
                .xsmall()
                .label(text)
                .tooltip(tip)
                .disabled(busy)
                .loading(running && !unstage)
                .on_click(cx.listener(move |s, _, _, cx| s.stage_turn(c.clone(), unstage, Vec::new(), cx)))
        };
        let header = row()
            .h(px(32.))
            .px_3()
            .gap_2()
            .child(icon(Glyph::FileDiff).size(px(13.)).text_color(rgb(colors.muted)))
            .child(
                div()
                    .text_size(px(crate::theme::scaled_ui(12.5)))
                    .text_color(rgb(colors.text))
                    .child(format!("{} file{} changed", files.len(), if files.len() == 1 { "" } else { "s" })),
            )
            .when(!c.reverted, |s| s.child(stat(colors, adds, dels)))
            .when(c.reverted, |s| s.child(pill("Reverted", colors.amber, colors.hover)))
            .child(div().flex_1())
            // Reverted, there's nothing in the files to look at.
            .when(!c.reverted, |s| s.child({
                let c = c.clone();
                Button::new(SharedString::from(format!("turn-see-{}", c.end)))
                    .xsmall()
                    .ghost()
                    .label("See diff")
                    .tooltip("Every file this turn changed, in one tab")
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.open(TabKind::TurnDiff { root: c.root.clone(), start: c.start.clone(), end: c.end.clone(), path: None }, cx)
                    }))
            }))
            .when(c.reverted, |s| {
                let c = c.clone();
                s.child(
                    Button::new(SharedString::from(format!("turn-reapply-{}", c.end)))
                        .xsmall()
                        .label("Reapply")
                        .tooltip("Put this turn's changes back in your files")
                        .disabled(busy)
                        .on_click(cx.listener(move |s, _, _, cx| s.revert_turn(c.clone(), true, cx))),
                )
            })
            .when(!c.reverted, |s| s.child({
                // Revert: a first click arms it, the second undoes the turn in the files.
                let armed = self.turn_revert_armed.as_ref() == Some(&key(c));
                let c = c.clone();
                Button::new(SharedString::from(format!("turn-revert-{}", c.end)))
                    .xsmall()
                    .ghost()
                    .map(|b| if armed { b.label("Revert?").danger() } else { b.label("Revert") })
                    .tooltip(if armed {
                        "Click again to undo this turn's changes in your files, keeping later changes"
                    } else {
                        "Undo this turn's changes in your files"
                    })
                    .disabled(busy)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if s.turn_revert_armed.as_ref() == Some(&key(&c)) {
                            s.revert_turn(c.clone(), false, cx);
                        } else {
                            s.turn_revert_armed = Some(key(&c));
                            cx.notify();
                        }
                    }))
            }))
            .when(!c.reverted, |s| {
                s.child(action("turn-unstage", "Unstage", "Take this turn's changes back out of the staging area", true, cx).ghost())
                    .child(action("turn-stage", "Stage turn", "Stage only what this turn changed, leaving other turns' changes unstaged", false, cx))
            });
        let mut list = col().pb_1();
        for (n, (path, counts)) in files.iter().take(FILES_SHOWN).enumerate() {
            let (c, path) = (c.clone(), path.clone());
            let name = path.to_string_lossy().into_owned();
            list = list.child(
                row()
                    .id((id.clone(), n))
                    .h(px(26.))
                    .mx_1()
                    .px_2()
                    .gap_2()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .child(div().flex_1().min_w_0().truncate().font_family(crate::theme::mono()).text_size(px(crate::theme::scaled_mono(12.))).child(name))
                    .children(counts.map(|(a, d)| stat(colors, a, d)))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        // Shown open, and scrolled to.
                        s.turn_folded.remove(&(c.start.clone(), c.end.clone(), path.clone()));
                        *s.turn_reveal.borrow_mut() = Some((key(&c), path.clone()));
                        s.open(TabKind::TurnDiff { root: c.root.clone(), start: c.start.clone(), end: c.end.clone(), path: None }, cx)
                    })),
            );
        }
        if files.len() > FILES_SHOWN {
            list = list.child(label(colors, format!("{} more", files.len() - FILES_SHOWN)).px_3().py_1());
        }
        // Reverted, its changes aren't in the files: just the line that says so.
        if c.reverted {
            return Some(card(colors).my_1().opacity(0.7).child(header).into_any_element());
        }
        Some(card(colors).my_1().child(header).child(div().h(px(1.)).bg(rgb(colors.row_border))).child(list).into_any_element())
    }

    /// Undo a turn's changes in the working files, keeping what changed
    /// since; with `reapply`, put a reverted turn's changes back the same way.
    fn revert_turn(&mut self, c: TurnChanges, reapply: bool, cx: &mut Context<Self>) {
        self.turn_revert_armed = None;
        if self.git_busy {
            return;
        }
        // Not while an agent is at work in the same checkout.
        let working = self.projects.iter().flat_map(|p| &p.threads).any(|t| {
            t.is_active() && matches!(&t.checkpoint, Some(crate::model::TurnCheckpoint::Taken { root, .. }) if *root == c.root)
        });
        if working {
            self.show_notice(super::toast::ToastKind::Info, "Can't revert yet", Some("An agent is working in this checkout. Wait for its turn to end.".into()), None, cx);
            return;
        }
        self.git_busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (root, k) = (c.root.clone(), key(&c));
            // Reapplying is reverting the other way: from the turn's start to its end.
            let result = cx
                .background_executor()
                .spawn(async move { if reapply { git::revert_turn(&c.root, &c.end, &c.start) } else { git::revert_turn(&c.root, &c.start, &c.end) } })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.git_busy = false;
                s.git_revision += 1;
                match result {
                    Ok(files) => {
                        // The turn's card says so, and offers the way back.
                        for block in s.projects.iter_mut().flat_map(|p| &mut p.threads).flat_map(|t| &mut t.blocks) {
                            if let Block::TurnEnded { changes: Some(c), .. } = block
                                && key(c) == k
                            {
                                c.reverted = !reapply;
                            }
                        }
                        s.save_soon(cx);
                        let n = files.len();
                        let plural = if n == 1 { "" } else { "s" };
                        s.show_notice(
                            super::toast::ToastKind::Success,
                            if reapply { "Turn reapplied" } else { "Turn reverted" },
                            Some(if reapply { format!("{n} file{plural} have this turn's changes again.") } else { format!("{n} file{plural} put back as before this turn.") }.into()),
                            None,
                            cx,
                        )
                    }
                    Err(error) => s.git_failed(root, if reapply { "Reapply turn" } else { "Revert turn" }, error, cx),
                }
                s.git_diffs.clear();
                s.refresh_git(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Stage (or unstage) only this turn's changes: to `files`, or to every file when none are given.
    fn stage_turn(&mut self, c: TurnChanges, unstage: bool, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.git_busy {
            return;
        }
        self.git_busy = true;
        self.turn_staging = Some(key(&c));
        cx.notify();
        let what = if unstage { "Unstage turn" } else { "Stage turn" };
        // One file: its name says what was staged.
        let one = (files.len() == 1).then(|| files[0].to_string_lossy().into_owned());
        cx.spawn(async move |this, cx| {
            let root = c.root.clone();
            let result = cx.background_executor().spawn(async move { git::stage_turn(&c.root, &c.start, &c.end, unstage, &files) }).await;
            let _ = this.update(cx, |s, cx| {
                s.git_busy = false;
                s.turn_staging = None;
                s.git_revision += 1;
                match result {
                    Ok(()) => {
                        let (title, detail) = match (&one, unstage) {
                            (Some(file), false) => ("File staged".to_string(), format!("This turn's changes to {file} are staged.")),
                            (Some(file), true) => ("File unstaged".to_string(), format!("This turn's changes to {file} are unstaged again.")),
                            (None, false) => ("Turn staged".to_string(), "Only this turn's changes are staged.".to_string()),
                            (None, true) => ("Turn unstaged".to_string(), "Its changes are unstaged again.".to_string()),
                        };
                        s.show_notice(super::toast::ToastKind::Success, title, Some(detail.into()), None, cx)
                    }
                    Err(error) => s.git_failed(root, what, error, cx),
                }
                s.git_diffs.clear();
                s.refresh_git(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether each of a turn's files has its change staged, worked out in
    /// the background and again whenever the checkout's Git status changes.
    fn turn_stages(&self, c: &TurnChanges, files: &[PathBuf], cx: &mut Context<Self>) -> HashMap<PathBuf, git::TurnStage> {
        // What the index holds now, as the last status read saw it.
        let status = self
            .git_snapshots
            .values()
            .filter_map(|s| s.as_ref().ok())
            .find(|s| s.root == c.root)
            .map(|s| s.entries.iter().map(|e| format!("{}{}{:?}{:?}", e.path.display(), e.index as char, e.staged_stat, e.unstaged_stat)).collect::<Vec<_>>().join("|"))
            .unwrap_or_default();
        let k = key(c);
        if let Some((seen, stages)) = self.turn_stage.borrow().get(&k)
            && *seen == status
        {
            return stages.clone().unwrap_or_default();
        }
        let stale = self.turn_stage.borrow().get(&k).and_then(|(_, s)| s.clone()).unwrap_or_default();
        self.turn_stage.borrow_mut().insert(k.clone(), (status.clone(), Some(stale.clone())));
        let (cache, c, files) = (self.turn_stage.clone(), c.clone(), files.to_vec());
        cx.spawn(async move |this, cx| {
            let stages = cx.background_executor().spawn(async move { git::turn_stages(&c.root, &c.start, &c.end, &files) }).await;
            cache.borrow_mut().insert(k, (status, Some(stages.into_iter().collect())));
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        stale
    }

    /// A file as a turn changed it: its text at the turn's start and end.
    pub(super) fn turn_diff_view(&self, root: &Path, start: &str, end: &str, path: &Path, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let header = |extra: Div| pane_header(colors, Glyph::FileDiff, &path.to_string_lossy(), extra);
        let Some((old, new)) = self.turn_texts(root, start, end, path, cx) else {
            return col().size_full().child(header(row())).child(label(colors, "Loading…").p_3()).into_any_element();
        };
        col()
            .size_full()
            .child(header(row().child(label(colors, "This turn's change"))))
            .child(div().flex_1().min_h_0().child(self.diff_pane(
                SharedString::from(format!("turn-diff-{end}-{}", path.display())),
                LineSource::Commit(root.to_owned(), end.to_owned(), path.to_owned()),
                &old,
                &new,
                window,
                cx,
            )))
            .into_any_element()
    }

    /// A file's text at a turn's start and end, read in the background the
    /// first time it's asked for; `None` until then.
    fn turn_texts(&self, root: &Path, start: &str, end: &str, path: &Path, cx: &mut Context<Self>) -> Option<(String, String)> {
        let k = (start.to_owned(), end.to_owned(), path.to_owned());
        if let Some(texts) = self.turn_texts.borrow().get(&k) {
            return texts.clone();
        }
        self.turn_texts.borrow_mut().insert(k.clone(), None);
        let (cache, root, start, end, path) = (self.turn_texts.clone(), root.to_owned(), start.to_owned(), end.to_owned(), path.to_owned());
        cx.spawn(async move |this, cx| {
            let texts = cx
                .background_executor()
                .spawn(async move { (git::checkpoint_text(&root, &start, &path), git::checkpoint_text(&root, &end, &path)) })
                .await;
            cache.borrow_mut().insert(k, Some(texts));
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        None
    }

    /// Everything a turn changed in one tab, as T3 Code shows it: every file
    /// stacked, each drawn as the Changes page draws a diff (colours, change
    /// bars, line numbers), under a header that folds it away.
    pub(super) fn turn_all_view(&self, root: &Path, start: &str, end: &str, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let c = TurnChanges { root: root.to_owned(), start: start.to_owned(), end: end.to_owned(), reverted: false };
        let files = match self.turn_files(&c, cx) {
            None => return label(colors, "Reading this turn's changes…").p_3().into_any_element(),
            Some(Err(error)) => return empty(colors, Glyph::FileDiff, "No changes to show", error).into_any_element(),
            Some(Ok(files)) if files.is_empty() => return empty(colors, Glyph::FileDiff, "No changes", "This turn didn't change any files.").into_any_element(),
            Some(Ok(files)) => files,
        };
        let k = key(&c);
        let (adds, dels) = files.iter().filter_map(|(_, s)| *s).fold((0, 0), |(a, d), (x, y)| (a + x, d + y));
        let folded = |path: &Path| self.turn_folded.contains(&(k.0.clone(), k.1.clone(), path.to_owned()));
        let all_folded = files.iter().all(|(p, _)| folded(p));
        // A file picked in the turn's card: scroll to it once.
        if let Some(path) = self.turn_reveal.borrow_mut().take_if(|(key, _)| *key == k).map(|(_, p)| p)
            && let Some(at) = files.iter().position(|(p, _)| *p == path)
        {
            self.turn_scroll.scroll_to_item(at);
        }
        let paths: Vec<PathBuf> = files.iter().map(|(p, _)| p.clone()).collect();
        let stages = self.turn_stages(&c, &paths, cx);
        let busy = self.git_busy;
        let mut blocks: Vec<AnyElement> = Vec::new();
        for (n, (path, counts)) in files.iter().enumerate() {
            let stage = stages.get(path).copied();
            let staged = stage == Some(git::TurnStage::Staged);
            // Ticked: this turn's change to the file is staged, as in the Changes page.
            let checkbox = {
                let (c, path) = (c.clone(), path.clone());
                super::git_panel::tick(colors, ("turn-file-tick", n), staged, !busy)
                    .tooltip(move |w, cx| {
                        gpui_component::tooltip::Tooltip::new(if staged {
                            "Unstage this turn's changes to this file"
                        } else {
                            "Stage only this turn's changes to this file"
                        })
                        .build(w, cx)
                    })
                    .when(!busy, |s| {
                        s.on_click(cx.listener(move |s, _, _, cx| {
                            // Not the header's own click, which folds the file.
                            cx.stop_propagation();
                            s.stage_turn(c.clone(), staged, vec![path.clone()], cx);
                        }))
                    })
            };
            let open = !folded(path);
            let full = path.to_string_lossy().into_owned();
            let (name, dir) = split_path(&full);
            let toggle = {
                let fold = (k.0.clone(), k.1.clone(), path.clone());
                cx.listener(move |s, _, _, cx| {
                    if !s.turn_folded.remove(&fold) {
                        s.turn_folded.insert(fold.clone());
                    }
                    cx.notify();
                })
            };
            let header = row()
                .id(("turn-file", n))
                .h(px(32.))
                .px_3()
                .gap_2()
                .bg(rgb(colors.panel))
                .border_b_1()
                .when(n > 0, |s| s.border_t_1())
                .border_color(rgb(colors.border))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)))
                .child(checkbox)
                .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(13.)).flex_shrink_0().text_color(rgb(colors.muted)))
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
                .children(counts.map(|(a, d)| stat(colors, a, d)))
                .when(stage == Some(git::TurnStage::Unclear), |s| {
                    s.child(pill("Partly staged", colors.amber, colors.hover))
                })
                .on_click(toggle);
            let body = open.then(|| match counts {
                None => label(colors, "Binary file: its change can't be shown as text.").px_3().py_2().into_any_element(),
                Some(_) => match self.turn_texts(root, start, end, path, cx) {
                    None => label(colors, "Loading…").px_3().py_2().into_any_element(),
                    Some((old, new)) => {
                        let decor = super::panes::Decor { symbol: None, link: None, tints: super::panes::tints(colors) };
                        let code = super::select::Shared::default();
                        match super::panes::diff_body(colors, &full, &old, &new, px(0.), None, decor, &code, None, window) {
                            Some((rows, _, _)) => div().py_1().overflow_hidden().child(rows).into_any_element(),
                            None => label(colors, "No changes in this file.").px_3().py_2().into_any_element(),
                        }
                    }
                },
            });
            blocks.push(col().child(header).children(body).into_any_element());
        }
        let fold_all = {
            let (k, paths) = (k.clone(), files.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>());
            cx.listener(move |s, _, _, cx| {
                for path in &paths {
                    let fold = (k.0.clone(), k.1.clone(), path.clone());
                    if all_folded {
                        s.turn_folded.remove(&fold);
                    } else {
                        s.turn_folded.insert(fold);
                    }
                }
                cx.notify();
            })
        };
        col()
            .size_full()
            .child(pane_header(
                colors,
                Glyph::FileDiff,
                &format!("{} file{} changed in this turn", files.len(), if files.len() == 1 { "" } else { "s" }),
                row()
                    .gap_3()
                    .font_family(crate::theme::ui_font())
                    .child(stat(colors, adds, dels))
                    .child({
                        // Every file: ticked when all of the turn is staged.
                        let all = !paths.is_empty() && paths.iter().all(|p| stages.get(p) == Some(&git::TurnStage::Staged));
                        let c = c.clone();
                        row()
                            .id("turn-all-tick")
                            .gap(px(6.))
                            .when(!busy, |s| s.cursor_pointer())
                            .child(super::git_panel::tick(colors, "turn-all-tick-box", all, !busy))
                            .child(div().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.muted)).child("All files"))
                            .when(!busy, |s| s.on_click(cx.listener(move |s, _, _, cx| s.stage_turn(c.clone(), all, Vec::new(), cx))))
                    })
                    .child(
                        Button::new("turn-fold-all")
                            .xsmall()
                            .ghost()
                            .label(if all_folded { "Expand all" } else { "Collapse all" })
                            .on_click(fold_all),
                    ),
            ))
            .child(div().id("turn-all").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.turn_scroll).children(blocks))
            .into_any_element()
    }
}
