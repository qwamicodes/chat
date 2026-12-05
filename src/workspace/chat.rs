//! The pinned chat tab: the thread's transcript above the composer.
use gpui_component::tooltip::Tooltip;
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use gpui_component::{IconName, scroll::ScrollableElement};

/// The transcript and composer share one readable column.
pub(super) const COLUMN: f32 = 760.;
/// The chat column, which takes files dropped on it, and its composer, which shows it will.
pub(super) const CHAT_DROP: &str = "chat-drop";

impl Workspace {
    /// What a finished turn left behind, with the way into reviewing it.
/// What of a thread's changes is still uncommitted, as the Changes page
    /// counts it: the files it touched (seen by its turn snapshots, so edits
    /// made any way, and as its agent reported them) that Git still sees
    /// changed. Reverted or committed, they no longer count. `None` when
    /// nothing is left, or the files it touched are still being read.
    fn thread_uncommitted(&self, thread: &Thread, cx: &mut Context<Self>) -> Option<(usize, usize, usize)> {
        let mut touched: HashSet<PathBuf> = thread.changes().into_iter().map(|c| c.path).collect();
        for block in &thread.blocks {
            let Block::TurnEnded { changes: Some(c), .. } = block else { continue };
            match self.turn_files(c, cx) {
                Some(Ok(files)) => touched.extend(files.into_iter().map(|(f, _)| c.root.join(f))),
                Some(Err(_)) => {}
                None => return None,
            }
        }
        if touched.is_empty() {
            return None;
        }
        let (mut files, mut adds, mut dels) = (0, 0, 0);
        let mut seen = false;
        // A checkout can be read under more than one name: each file counts once.
        let mut counted: HashSet<PathBuf> = HashSet::new();
        for snapshot in self.git_snapshots.values().filter_map(|s| s.as_ref().ok()) {
            seen = true;
            for entry in &snapshot.entries {
                let path = snapshot.root.join(&entry.path);
                if !touched.contains(&path) || !counted.insert(path) {
                    continue;
                }
                files += 1;
                for (a, d) in [entry.staged_stat, entry.unstaged_stat].into_iter().flatten() {
                    adds += a as usize;
                    dels += d as usize;
                }
            }
        }
        // Outside Git there's no status to check: what the agent reported.
        if !seen {
            let changes = thread.changes();
            let (a, d) = changes.iter().fold((0, 0), |(a, d), c| (a + c.adds, d + c.dels));
            (files, adds, dels) = (changes.len(), a, d);
        }
        (files > 0).then_some((files, adds, dels))
    }

    fn changes_card(&self, colors: Palette, files: usize, adds: usize, dels: usize, all_turns: Option<TabKind>, cx: &mut Context<Self>) -> Div {
        card(colors).mt_2().child(
            row()
                .h(px(40.))
                .pl_3()
                .pr_2()
                .gap_2()
                .child(icon(Glyph::FileDiff).text_color(rgb(colors.amber)))
                .child(div().font_weight(FontWeight::MEDIUM).child(format!("{files} file{} changed", if files == 1 { "" } else { "s" })))
                .child(stat(colors, adds as u32, dels as u32))
                .child(div().flex_1())
                .children(all_turns.map(|tab| {
                    row()
                        .id("see-all-turns")
                        .h(px(26.))
                        .px(px(10.))
                        .rounded(px(5.))
                        .text_size(px(crate::theme::scaled_ui(12.5)))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)))
                        .child("See diff")
                        .tooltip(|w, cx| Tooltip::new("Every turn's changes in this thread, to review and stage").build(w, cx))
                        .on_click(cx.listener(move |s, _, _, cx| s.open(tab.clone(), cx)))
                }))
                // Opens the Changes page; already showing, there's nothing to open.
                .when(!(self.side_open && self.side == Side::Changes), |s| s.child(
                    row()
                        .id("review-changes")
                        .h(px(26.))
                        .px(px(10.))
                        .rounded(px(5.))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .text_size(px(crate::theme::scaled_ui(12.5)))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)))
                        .child("Review changes")
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.side = Side::Changes;
                            s.side_open = true;
                            cx.notify();
                        })),
                )),
        )
    }

    pub(super) fn chat_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(thread) = self.current_thread() else {
            return empty(colors, Glyph::Message, "No thread selected", "Pick a thread on the left, or start a new one with ⌘ N.").into_any_element();
        };
        // The column gets its width in pixels, from the last frame's bounds. With a
        // percentage width GPUI sized the column before its text had wrapped, so the
        // scroll range stopped short of the last lines.
        let available = self.transcript.bounds().size.width;
        // Where the selection was last painted, for its "Add to chat" button,
        // before text records where it lands this time.
        // A comment being written shows by its quote, in place of the button.
        let comment = self.comment.as_ref().filter(|c| c.in_transcript());
        let selection_ends = {
            let selection = self.selection.borrow();
            match comment.and_then(|c| c.span()) {
                Some(span) => Some(selection.ends_of(span)),
                None => (!selection.is_empty() && !selection.dragging).then(|| selection.ends()),
            }
        };
        // Built before the segments are forgotten: it counts matches in them.
        let find_bar = self.thread_find_open.then(|| self.thread_find_bar(colors, cx));
        // A long thread lays out its latest page, with "Show earlier" above it.
        let from = self.page_from(thread);
        self.keep_place_after_earlier(window);
        // A picked search result is found among them too.
        self.resolve_reveal(window, colors);
        self.selection.borrow_mut().forget_layout();
        self.mark_quotes(thread.id, colors, cx);
        let mut list = col().px_5().pt_3().pb_5().gap(px(6.)).map(|s| {
            if available > px(0.) { s.w(available.min(px(COLUMN))) } else { s.w_full().max_w(px(COLUMN)) }
        });
        if from > 0 {
            list = list.child(self.show_earlier(colors, thread.id, from, cx));
        }
        list = list.children(self.block_rows(window, colors, thread.id, &thread.blocks, from, thread.is_active(), true, cx));
        for (n, queued) in thread.queued.iter().enumerate() {
            list = list.child(self.queued_block(colors, n, &queued.shown));
        }
        if thread.state == ThreadState::Running {
            list = list.child(
                row()
                    .h(px(28.))
                    .gap_2()
                    .text_size(px(crate::theme::scaled_ui(12.5)))
                    .text_color(rgb(colors.muted))
                    .child(spinner(colors))
                    .child(if thread.ready { "Working…" } else { "Starting the agent…" })
                    .child(div().text_color(rgb(colors.quiet)).child("esc to interrupt")),
            );
        }
        if let Some(problem) = &thread.problem {
            list = list.child(
                row()
                    .items_start()
                    .py(px(4.))
                    .gap_2()
                    .text_size(px(crate::theme::scaled_ui(12.5)))
                    .child(row().h(px(19.)).child(icon(IconName::TriangleAlert).size(px(13.)).text_color(rgb(colors.red))))
                    .child(div().flex_1().min_w_0().line_height(relative(1.5)).child(problem.clone())),
            );
        }
        if thread.state == ThreadState::Done
            && let Some((files, adds, dels)) = self.thread_uncommitted(thread, cx)
        {
            // Every turn at once: from before the first to after the latest.
            let snapshots: Vec<&crate::model::TurnChanges> = thread
                .blocks
                .iter()
                .filter_map(|b| match b {
                    Block::TurnEnded { changes: Some(c), .. } => Some(c),
                    _ => None,
                })
                .collect();
            let span = match (snapshots.first(), snapshots.last()) {
                (Some(first), Some(last)) if first.root == last.root => {
                    Some(TabKind::TurnDiff { root: last.root.clone(), start: first.start.clone(), end: last.end.clone(), path: None })
                }
                _ => None,
            };
            list = list.child(self.changes_card(colors, files, adds, dels, span, cx));
        }
        let transcript = if thread.blocks.is_empty() && thread.problem.is_none() {
            col()
                .flex_1()
                .size_full()
                .items_center()
                .justify_center()
                .p_6()
                .child(super::retro_mac::RetroMac::new(colors, self.composer.read(cx).value().replace(super::composer::doc::OBJ, "")))
                .into_any_element()
        } else {
            let transcript = div()
                .id("transcript")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.transcript)
                // A sideways swipe belongs to the code block under it. Unrestricted,
                // gpui turns a purely sideways delta into an up-and-down one here,
                // and the transcript jumps away from the block being scrolled.
                .map(|mut d| {
                    d.style().restrict_scroll_to_axis = Some(true);
                    d
                })
                // Any scroll up lets go of the end; reaching it again takes hold.
                .on_scroll_wheel(cx.listener(|s, e: &ScrollWheelEvent, _, _| {
                    let dy = e.delta.pixel_delta(px(16.)).y;
                    if dy > px(0.) {
                        s.follow = false;
                    } else if dy < px(0.) {
                        let end = -s.transcript.max_offset().height;
                        s.follow = s.transcript.offset().y + dy <= end + px(2.);
                    }
                }))
                // Dragging over text selects it; ⌘ C copies it.
                .on_mouse_down(MouseButton::Left, cx.listener(|s, e: &MouseDownEvent, window, cx| {
                    s.line_selection = None;
                    if s.selection.borrow_mut().press(e.position, e.click_count, e.modifiers.shift) {
                        // Away from the composer, so ⌘ C reaches the transcript.
                        s.focus.focus(window);
                    }
                    cx.notify();
                }))
                .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
                    if e.pressed_button == Some(MouseButton::Left) && s.selection.borrow_mut().drag(e.position) {
                        cx.notify();
                    }
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(|s, _, _, cx| {
                    s.selection.borrow_mut().dragging = false;
                    cx.notify();
                }))
                .on_mouse_up_out(MouseButton::Left, cx.listener(|s, _, _, cx| {
                    s.selection.borrow_mut().dragging = false;
                    cx.notify();
                }))
                .child(list.mx_auto());
            // The scrollbar moves the view without wheel events: a drag that ends
            // off the end lets go of it, and one that ends at the end takes hold.
            // A click that doesn't move the view leaves `follow` as it was.
            let release = |s: &mut Self, cx: &mut Context<Self>| {
                let Some(pressed) = s.holding_transcript.take() else { return };
                let now = s.transcript.offset().y;
                if now != pressed {
                    s.follow = now <= -s.transcript.max_offset().height + px(2.);
                }
                if s.follow {
                    s.transcript.scroll_to_bottom();
                }
                cx.notify();
            };
            div()
                .relative()
                .size_full()
                .capture_any_mouse_down(cx.listener(|s, _, _, _| s.holding_transcript = Some(s.transcript.offset().y)))
                .capture_any_mouse_up(cx.listener(move |s, _, _, cx| release(s, cx)))
                .on_mouse_up_out(MouseButton::Left, cx.listener(move |s, _, _, cx| release(s, cx)))
                .child(transcript)
                .vertical_scrollbar(&self.transcript)
                .into_any_element()
        };
        col()
            .group(CHAT_DROP)
            .size_full()
            .debug_selector(|| "chat".into())
            // Files dropped anywhere on the chat, transcript or composer, go into the message.
            .on_drop(cx.listener(|s, paths: &ExternalPaths, window, cx| {
                s.insert_dropped_paths(paths.paths(), window, cx);
            }))
            .child(div().relative().flex_1().min_h_0().child(transcript).children(find_bar).when_some(selection_ends, |s, (start, end)| {
                // Below the selection's last line; above its first when the end is
                // scrolled away; in the transcript's corner when both are.
                let view = self.transcript.bounds();
                let visible = |p: &Point<Pixels>| p.y >= view.top() && p.y <= view.bottom();
                let (corner, at) = match (end.filter(visible), start.filter(visible)) {
                    (Some(end), _) => (Corner::TopLeft, point(end.x, end.y + px(6.))),
                    (None, Some(start)) => (Corner::BottomLeft, point(start.x, start.y - px(6.))),
                    (None, None) => (Corner::BottomRight, view.bottom_right() - point(px(16.), px(12.))),
                };
                s.child(
                    deferred(
                        anchored()
                            .anchor(corner)
                            .position(at)
                            .snap_to_window_with_margin(px(8.))
                            .child(match comment {
                                Some(pending) => self.comment_box(pending, cx).into_any_element(),
                                None => self.add_to_chat_button("add-selection", cx).into_any_element(),
                            }),
                    )
                    .with_priority(1),
                )
            }))
            .child(div().flex_shrink_0().w_full().child(self.composer_view(colors, thread, window, cx)))
            .into_any_element()
    }
}
