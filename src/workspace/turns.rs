//! What each agent turn changed, from the checkpoints taken as it began and
//! ended (see `git::checkpoint`): a card under the turn listing its files,
//! each opening the turn's diff, and staging the turn's changes alone, so a
//! turn can be committed apart from the others, like a cherry-pick.
use super::panes::{LineSource, pane_header};
use super::ui::*;
use super::*;
use crate::{git, icons::Glyph, model::{Block, TurnChanges}};
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
};

/// A turn's files, with lines added and removed: `None` while being read.
pub(super) type TurnFiles = Option<Result<Vec<(PathBuf, Option<(u32, u32)>)>, String>>;

/// A file that wouldn't stage (or unstage) on its own: what would take it.
pub(super) enum Overlap {
    Looking(#[allow(dead_code)] Task<()>),
    /// Joining on these turns would: their start and end checkpoints, said in words.
    Fits { span: (String, String), label: String, unstage: bool },
    /// Nothing would, short of the Changes panel.
    NoFit { unstage: bool },
}

/// How tall a file being edited in a review is; it scrolls inside.
const EDIT_HEIGHT: f32 = 460.;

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

    /// The turns of the thread `c` belongs to, in order, each with the start
    /// of the message that began it, and where `c` starts and ends among
    /// them (they differ when `c` covers a run of turns).
    fn thread_turns(&self, c: &TurnChanges) -> Option<(Vec<(TurnChanges, String)>, usize, usize)> {
        for t in self.projects.iter().flat_map(|p| &p.threads) {
            let mut turns = Vec::new();
            let mut asked = String::new();
            for block in &t.blocks {
                match block {
                    Block::User(m) => asked = m.text.lines().next().unwrap_or_default().chars().take(48).collect(),
                    Block::TurnEnded { changes: Some(ch), .. } if ch.root == c.root => turns.push((ch.clone(), asked.clone())),
                    _ => {}
                }
            }
            let first = turns.iter().position(|(ch, _)| ch.start == c.start);
            let last = turns.iter().position(|(ch, _)| ch.end == c.end);
            if let (Some(first), Some(last)) = (first, last) {
                return Some((turns, first, last));
            }
        }
        None
    }

    /// Stage (or unstage) only this turn's changes: to `files`, or to every
    /// file when none are given. Files that overlap another turn's change are
    /// left alone, and the smallest run of turns that would take them is
    /// looked for, to offer under each in the review. `origin` is the turn the
    /// review shows, when `c` is a wider run picked to get past an overlap.
    /// Changes shown only to read: a stash's.
    fn read_only_changes(&self, c: &TurnChanges) -> bool {
        matches!(self.section_diffs.get(&(c.start.clone(), c.end.clone())), Some(SectionDiff::Stash(_)))
    }

    fn stage_turn(&mut self, c: TurnChanges, unstage: bool, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.stage_turn_from(c.clone(), c, unstage, files, cx)
    }

    fn stage_turn_from(&mut self, origin: TurnChanges, c: TurnChanges, unstage: bool, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.git_busy {
            return;
        }
        self.git_busy = true;
        self.turn_staging = Some(key(&origin));
        // Staging one file read part-way down: once it folds, the next file
        // starts at the top, rather than wherever the old offset now lands.
        let follow = match (unstage, files.as_slice()) {
            (false, [file]) => match self.turn_files(&origin, cx) {
                Some(Ok(all)) => all.iter().position(|(p, _)| p == file).filter(|&i| {
                    let top = self.turn_scroll.bounds().top() - self.turn_scroll.offset().y;
                    self.turn_scroll.bounds_for_item(i).is_some_and(|b| b.top() < top - px(1.))
                }).map(|i| if i + 1 < all.len() { i + 1 } else { i }),
                _ => None,
            },
            _ => None,
        };
        cx.notify();
        let what = if unstage { "Unstage turn" } else { "Stage turn" };
        cx.spawn(async move |this, cx| {
            let root = c.root.clone();
            let (job, job_files) = (c.clone(), files.clone());
            let result = cx
                .background_executor()
                .spawn(async move { git::stage_turn(&job.root, &job.start, &job.end, unstage, &job_files) })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.git_busy = false;
                s.turn_staging = None;
                s.git_revision += 1;
                match result {
                    Ok(outcome) => {
                        let folded = !outcome.done.is_empty();
                        s.staged_turn(&origin, &c, unstage, outcome, cx);
                        if let Some(at) = follow.filter(|_| folded) {
                            s.turn_scroll.scroll_to_top_of_item(at);
                        }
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

    /// After staging: fold what went in (as GitHub folds a viewed file), say
    /// what happened, and for each file that overlapped, find what would take it.
    fn staged_turn(&mut self, origin: &TurnChanges, c: &TurnChanges, unstage: bool, outcome: git::StageOutcome, cx: &mut Context<Self>) {
        let k = key(origin);
        for path in &outcome.done {
            self.turn_overlaps.remove(&(k.0.clone(), k.1.clone(), path.clone()));
            let fold = (k.0.clone(), k.1.clone(), path.clone());
            if unstage {
                self.turn_folded.remove(&fold);
            } else {
                self.turn_folded.insert(fold);
            }
        }
        let verb = if unstage { "unstaged" } else { "staged" };
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        match (outcome.done.len(), outcome.overlapping.len()) {
            (0, 0) => {}
            (d, 0) => {
                let detail = if d == 1 { format!("{} is {verb}.", outcome.done[0].display()) } else { format!("Only these changes are {verb}.") };
                self.show_notice(super::toast::ToastKind::Success, format!("{d} file{} {verb}", plural(d)), Some(detail.into()), None, cx);
            }
            (d, o) => self.show_notice(
                super::toast::ToastKind::Info,
                if d == 0 { format!("Not {verb}: overlaps other turns") } else { format!("{d} {verb}, {o} overlap other turns") },
                Some(format!("{o} file{} share lines with another turn's change. The review says what would take {}.", plural(o), if o == 1 { "it" } else { "them" }).into()),
                None,
                cx,
            ),
        }
        if outcome.overlapping.is_empty() {
            return;
        }
        // The runs of turns to try, smallest first: earlier turns joined on
        // to stage; later ones joined on to unstage.
        let (spans, labels): (Vec<(String, String)>, Vec<String>) = match self.thread_turns(c) {
            Some((turns, first, last)) => {
                let number = |i: usize, asked: &str| if asked.is_empty() { format!("turn {}", i + 1) } else { format!("turn {} (\u{201c}{asked}\u{201d})", i + 1) };
                if unstage {
                    (last + 1..turns.len())
                        .map(|j| ((c.start.clone(), turns[j].0.end.clone()), format!("{} up to {}", number(first, &turns[first].1), number(j, &turns[j].1))))
                        .unzip()
                } else {
                    (0..first)
                        .rev()
                        .map(|j| ((turns[j].0.start.clone(), c.end.clone()), format!("{} up to {}", number(j, &turns[j].1), number(last, &turns[last].1))))
                        .unzip()
                }
            }
            None => (Vec::new(), Vec::new()),
        };
        for path in outcome.overlapping {
            let note = (k.0.clone(), k.1.clone(), path.clone());
            let (root, spans_for, labels_for) = (c.root.clone(), spans.clone(), labels.clone());
            let task = cx.spawn({
                let note = note.clone();
                async move |this, cx| {
                    let (job_root, job_path, job_spans) = (root.clone(), path.clone(), spans_for.clone());
                    let fit = cx.background_executor().spawn(async move { git::fitting_span(&job_root, &job_path, &job_spans, unstage) }).await;
                    let _ = this.update(cx, |s, cx| {
                        let found = fit.map(|i| Overlap::Fits { span: spans_for[i].clone(), label: labels_for[i].clone(), unstage });
                        s.turn_overlaps.insert(note, found.unwrap_or(Overlap::NoFit { unstage }));
                        cx.notify();
                    });
                }
            });
            self.turn_overlaps.insert(note, Overlap::Looking(task));
        }
    }

    /// Under a file that overlapped: why, and what would take it.
    fn overlap_note(&self, colors: Palette, origin: &TurnChanges, n: usize, path: &Path, cx: &mut Context<Self>) -> Option<Div> {
        let k = key(origin);
        let note = (k.0.clone(), k.1.clone(), path.to_owned());
        let overlap = self.turn_overlaps.get(&note)?;
        let dismiss = {
            let note = note.clone();
            Button::new(("overlap-dismiss", n)).xsmall().ghost().label("Dismiss").on_click(cx.listener(move |s, _, _, cx| {
                s.turn_overlaps.remove(&note);
                cx.notify();
            }))
        };
        let (text, action): (String, Option<AnyElement>) = match overlap {
            Overlap::Looking(_) => ("This file shares lines with another turn's change. Looking for the turns that would take it…".into(), None),
            Overlap::Fits { span, label, unstage } => {
                let (origin, span, unstage) = (origin.clone(), span.clone(), *unstage);
                let path = path.to_owned();
                let verb = if unstage { "Unstage" } else { "Stage" };
                (
                    if unstage {
                        format!("A later turn's change to the same lines is staged on top of this one, so it can't come out alone. {verb} {label} together.")
                    } else {
                        format!("This change builds on an earlier turn's change to the same lines, so it can't go in alone. {verb} {label} together.")
                    },
                    Some(
                        Button::new(("overlap-fix", n))
                            .xsmall()
                            .label(format!("{verb} together"))
                            .disabled(self.git_busy)
                            .on_click(cx.listener(move |s, _, _, cx| {
                                let wider = TurnChanges { root: origin.root.clone(), start: span.0.clone(), end: span.1.clone(), reverted: false };
                                s.stage_turn_from(origin.clone(), wider, unstage, vec![path.clone()], cx);
                            }))
                            .into_any_element(),
                    ),
                )
            }
            Overlap::NoFit { unstage } => (
                format!(
                    "Git can't {} this file's change apart from what's in the staging area. Use the Changes panel to stage it by hand, or {} the other changes to it first.",
                    if *unstage { "unstage" } else { "stage" },
                    if *unstage { "unstage" } else { "stage" }
                ),
                None,
            ),
        };
        Some(
            row()
                .items_start()
                .mx_3()
                .my_2()
                .p_2()
                .gap_2()
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(colors.amber))
                .bg(rgb(colors.hover))
                .child(icon(IconName::TriangleAlert).size(px(13.)).mt(px(2.)).flex_shrink_0().text_color(rgb(colors.amber)))
                .child(div().flex_1().min_w_0().text_size(px(crate::theme::scaled_ui(12.5))).line_height(relative(1.45)).child(text))
                .children(action)
                .child(dismiss),
        )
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

    /// A file's header in the turn tab: its checkbox, fold arrow, path and
    /// counts. Clicking folds it; right-clicking copies its path. `sticky`
    /// draws the copy pinned over the top while its file is read.
    #[allow(clippy::too_many_arguments)]
    fn turn_file_header(&self, colors: Palette, c: &TurnChanges, n: usize, path: &Path, counts: Option<(u32, u32)>, stage: Option<git::TurnStage>, sticky: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let k = key(c);
        let busy = self.git_busy;
        let staged = stage == Some(git::TurnStage::Staged);
        let open = !self.turn_folded.contains(&(k.0.clone(), k.1.clone(), path.to_owned()));
        let tag = if sticky { "sticky" } else { "file" };
        // A stash's changes are only to read: nothing to stage or edit.
        let readonly = self.read_only_changes(c);
        // Ticked: this turn's change to the file is staged, as in the Changes page.
        let checkbox = {
            let (c, path) = (c.clone(), path.to_owned());
            super::git_panel::tick(colors, (SharedString::from(format!("turn-{tag}-tick")), n), staged, !busy)
                .tooltip(move |w, cx| {
                    gpui_component::tooltip::Tooltip::new(if staged { "Unstage this turn's changes to this file" } else { "Stage only this turn's changes to this file" })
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
        let full = path.to_string_lossy().into_owned();
        let (name, dir) = split_path(&full);
        let toggle = {
            let fold = (k.0.clone(), k.1.clone(), path.to_owned());
            cx.listener(move |s, _, _, cx| {
                if !s.turn_folded.remove(&fold) {
                    s.turn_folded.insert(fold.clone());
                }
                cx.notify();
            })
        };
        // As in Zed: a right-click on the path copies it, to mention in the chat.
        let copy = {
            let full = full.clone();
            cx.listener(move |s, _: &MouseDownEvent, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(full.clone()));
                s.show_notice(super::toast::ToastKind::Success, "Path copied", Some(full.clone().into()), None, cx);
            })
        };
        row()
            .id((SharedString::from(format!("turn-{tag}")), n))
            .h(px(32.))
            .px_3()
            .gap_2()
            .bg(rgb(colors.panel))
            .border_b_1()
            .when(n > 0 || sticky, |s| s.border_t_1())
            .border_color(rgb(colors.border))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors.hover)))
            .when(!readonly, |s| s.child(checkbox))
            .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(13.)).flex_shrink_0().text_color(rgb(colors.muted)))
            .child(
                row().flex_1().min_w_0().child(
                    // The path alone: dashed underneath on hover, saying it can be copied.
                    row()
                        .id((SharedString::from(format!("turn-{tag}-path")), n))
                        .min_w_0()
                        .gap_1()
                        .border_b_1()
                        .border_dashed()
                        .border_color(transparent_black())
                        .hover(|s| s.border_color(rgb(colors.muted)))
                        .font_family(crate::theme::mono())
                        .text_size(px(crate::theme::mono_size()))
                        .child(div().flex_shrink_0().text_color(rgb(colors.text)).child(name.to_string()))
                        .child(div().min_w_0().truncate().text_color(rgb(colors.quiet)).child(dir.to_string()))
                        .tooltip(|w, cx| gpui_component::tooltip::Tooltip::new("Right-click to copy the path").build(w, cx))
                        .on_mouse_down(MouseButton::Right, copy),
                ),
            )
            .children(counts.map(|(a, d)| stat(colors, a, d)))
            .when(stage == Some(git::TurnStage::Unclear), |s| s.child(pill("Partly staged", colors.amber, colors.hover)))
            // Edit it here, in place of its diff.
            .when(!readonly, |s| s.child({
                let (c, path) = (c.clone(), path.to_owned());
                let editing = self.turn_editing.contains_key(&(k.0.clone(), k.1.clone(), path.clone()));
                Button::new((SharedString::from(format!("turn-{tag}-edit")), n))
                    .xsmall()
                    .map(|b| if editing { b.label("Done").icon(IconName::Check) } else { b.ghost().icon(Glyph::Pencil) })
                    .tooltip(if editing { "Save and show the diff again" } else { "Edit this file right here" })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        // Not the header's own click, which folds the file.
                        cx.stop_propagation();
                        s.toggle_turn_edit(&c, &path, cx);
                    }))
            }))
            // The file itself, at the first of this turn's changes.
            .child({
                let (c, path) = (c.clone(), path.to_owned());
                Button::new((SharedString::from(format!("turn-{tag}-open")), n))
                    .xsmall()
                    .ghost()
                    .icon(IconName::ExternalLink)
                    .tooltip("Open the file at this turn's first change")
                    .on_click(cx.listener(move |s, _, _, cx| {
                        // Not the header's own click, which folds the file.
                        cx.stop_propagation();
                        s.open_turn_file(&c, &path, cx);
                    }))
            })
            .on_click(toggle)
    }

    /// Open a turn's file in the editor, scrolled to where the turn's first
    /// change starts and lit up for a moment; the editor's gutter marks show
    /// what's changed in it.
    fn open_turn_file(&mut self, c: &TurnChanges, path: &Path, cx: &mut Context<Self>) {
        let range = self.first_change(c, path);
        self.open_at(c.root.join(path), range, cx);
    }

    /// The first run of lines a turn changed in a file, 1-based, by their
    /// numbers after the turn; only removals give the line after them.
    fn first_change(&self, c: &TurnChanges, path: &Path) -> Option<(usize, usize)> {
        let k = (c.start.clone(), c.end.clone(), path.to_owned());
        let cached = self.turn_texts.borrow().get(&k).cloned().flatten();
        let (old, new) = cached.unwrap_or_else(|| (git::checkpoint_text(&c.root, &c.start, path), git::checkpoint_text(&c.root, &c.end, path)));
        // The first run of changed lines, by their line numbers after the turn.
        let lines = super::panes::diff_lines(&old, &new, super::syntax::tab_width());
        let first = lines.iter().position(|l| matches!(l.kind, super::panes::LineKind::Add | super::panes::LineKind::Del));
        let range = first.map(|at| {
            let run: Vec<_> = lines[at..].iter().take_while(|l| matches!(l.kind, super::panes::LineKind::Add | super::panes::LineKind::Del)).collect();
            // Only removals: the line after them, where they were.
            let after = lines[at + run.len()..].iter().find_map(|l| l.new);
            let added: Vec<usize> = run.iter().filter_map(|l| l.new).collect();
            match (added.first(), added.last()) {
                (Some(a), Some(b)) => (*a, *b),
                _ => {
                    let line = after.unwrap_or(1);
                    (line, line)
                }
            }
        });
        range
    }

    /// Edit a turn's file right in its review, in the same editor a file tab
    /// has, at the turn's first change; again, save it and show the diff.
    fn toggle_turn_edit(&mut self, c: &TurnChanges, path: &Path, cx: &mut Context<Self>) {
        let k = (c.start.clone(), c.end.clone(), path.to_owned());
        let full = c.root.join(path);
        if self.turn_editing.remove(&k).is_some() {
            self.save_edit(&full, cx);
            // Let it go unless a tab or window still shows it.
            if !self.turn_editing.values().any(|p| *p == full) {
                self.forget_file(&full, cx);
            }
            cx.notify();
            return;
        }
        if !full.is_file() {
            self.show_notice(super::toast::ToastKind::Info, "Nothing to edit", Some("This file isn't there any more.".into()), None, cx);
            return;
        }
        if !self.files.contains_key(&full) {
            self.files.insert(full.clone(), super::read_lines(&full));
            self.load_file_git(full.clone(), cx);
        }
        // Open at the turn's change, lit up for a moment.
        if let Some((first, last)) = self.first_change(c, path) {
            let end = self.files.get(&full).and_then(|f| f.as_ref().ok()).map_or(0, |f| f.lines.len().saturating_sub(1));
            let (first, last) = (first.saturating_sub(1).min(end), last.saturating_sub(1).min(end));
            self.reveal_line(&full, first, cx);
            self.flash = Some(super::Flash { path: full.clone(), rows: first..=last.max(first), at: std::time::Instant::now() });
        }
        // Shown open, with its editor in place of the diff.
        self.turn_folded.remove(&k);
        self.turn_editing.insert(k, full);
        cx.notify();
    }

    /// Everything a turn (or a run of turns) changed in one tab, as GitHub
    /// reviews show it: every file stacked, each drawn as the Changes page
    /// draws a diff, its header pinned while it's read, folded once staged.
    pub(super) fn turn_all_view(&self, root: &Path, start: &str, end: &str, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let c = TurnChanges { root: root.to_owned(), start: start.to_owned(), end: end.to_owned(), reverted: false };
        let files = match self.turn_files(&c, cx) {
            None => return label(colors, "Reading the changes…").p_3().into_any_element(),
            Some(Err(error)) => return empty(colors, Glyph::FileDiff, "No changes to show", error).into_any_element(),
            Some(Ok(files)) if files.is_empty() => return empty(colors, Glyph::FileDiff, "No changes", "Nothing changed here.").into_any_element(),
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
            let header = self.turn_file_header(colors, &c, n, path, *counts, stage, false, cx);
            let full = path.to_string_lossy().into_owned();
            let editing = self.turn_editing.get(&(k.0.clone(), k.1.clone(), path.clone()));
            let body = (!folded(path)).then(|| match counts {
                // Being edited: the file's own editor, with its change marks.
                _ if editing.is_some() => {
                    let full = editing.cloned().unwrap_or_default();
                    match self.edits.get(&full) {
                        Some(edit) => {
                            let decorations = self.decorations(&full, edit, cx);
                            edit.input.update(cx, |s, _| s.decorations = decorations);
                            div()
                                .h(px(EDIT_HEIGHT))
                                .border_b_1()
                                .border_color(rgb(colors.row_border))
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::mono_size()))
                                .child(gpui_component::input::Input::new(&edit.input).appearance(false).h_full())
                                .into_any_element()
                        }
                        None => label(colors, "Opening the editor…").px_3().py_2().into_any_element(),
                    }
                }
                None => label(colors, "Binary file: its change can't be shown as text.").px_3().py_2().into_any_element(),
                Some(_) => match self.turn_texts(root, start, end, path, cx) {
                    None => label(colors, "Loading…").px_3().py_2().into_any_element(),
                    Some((old, new)) => {
                        // Staged, its changed lines are drawn lighter, as Zed shows staged hunks.
                        let faded = stages.get(path) == Some(&git::TurnStage::Staged);
                        let decor = super::panes::Decor { symbol: None, link: None, tints: super::panes::tints(colors), faded };
                        let code = super::select::Shared::default();
                        // Each file scrolls sideways on its own, as a diff pane does.
                        let side = SharedString::from(format!("turn-side-{}-{full}", c.end));
                        let offset = self.sideways_offset(&side);
                        let shown = super::panes::diff_shown_now(&full, &old, &new);
                        if shown.rows.lines.is_empty() {
                            label(colors, "No changes in this file.").px_3().py_2().into_any_element()
                        } else {
                            // Stacked, every row is drawn: the list scrolls them, not the pane.
                            let (rows, longest, gutter) = super::panes::diff_body(colors, &shown, (0., f32::MAX), offset, None, decor, &code, None, window);
                            self.scroll_sideways(side, longest, gutter, super::panes::editor_glyph_width(window), div().py_1().child(rows), cx).h_auto().into_any_element()
                        }
                    }
                },
            });
            let note = self.overlap_note(colors, &c, n, path, cx);
            blocks.push(col().child(header).children(note).children(body).into_any_element());
        }
        // The header of the file being read stays at the top, as on GitHub:
        // the file whose block started above the view and still fills its top.
        // Item bounds are laid out unscrolled: the view's top, in their terms,
        // is its top less the scroll offset (negative once scrolled down).
        let top = self.turn_scroll.bounds().top() - self.turn_scroll.offset().y;
        let pinned = (0..files.len()).find(|&i| {
            self.turn_scroll.bounds_for_item(i).is_some_and(|b| b.top() < top - px(1.) && b.bottom() > top + px(32.))
        });
        let sticky = pinned.map(|i| {
            let (path, counts) = &files[i];
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .shadow_sm()
                .child(self.turn_file_header(colors, &c, i, path, *counts, stages.get(path).copied(), true, cx))
        });
        let fold_all = {
            let (k, paths) = (k.clone(), paths.clone());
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
                &format!("{} file{} changed", files.len(), if files.len() == 1 { "" } else { "s" }),
                row()
                    .gap_3()
                    .font_family(crate::theme::ui_font())
                    .child(stat(colors, adds, dels))
                    .when(!self.read_only_changes(&c), |s| s.child({
                        // Every file: ticked when all of it is staged.
                        let all = !paths.is_empty() && paths.iter().all(|p| stages.get(p) == Some(&git::TurnStage::Staged));
                        let c = c.clone();
                        row()
                            .id("turn-all-tick")
                            .gap(px(6.))
                            .when(!busy, |s| s.cursor_pointer())
                            .child(super::git_panel::tick(colors, "turn-all-tick-box", all, !busy))
                            .child(div().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.muted)).child("All files"))
                            .when(!busy, |s| s.on_click(cx.listener(move |s, _, _, cx| s.stage_turn(c.clone(), all, Vec::new(), cx))))
                    }))
                    .child(
                        Button::new("turn-fold-all")
                            .xsmall()
                            .ghost()
                            .label(if all_folded { "Expand all" } else { "Collapse all" })
                            .on_click(fold_all),
                    ),
            ))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("turn-all")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.turn_scroll)
                            // The pinned header follows the scroll.
                            .on_scroll_wheel(cx.listener(|_, _, _, cx| cx.notify()))
                            .children(blocks),
                    )
                    .children(sticky),
            )
            .into_any_element()
    }
}
