//! Notes at the foot of the thread list: ideas and fixes that come up while
//! an agent works, jotted down to prompt later. Each project keeps its own,
//! in settings; a note can be rewritten, put into the composer to send on its
//! own or picked with others to send together, or let go.
use super::ui::*;
use super::*;
use crate::{icons::Glyph, settings::Note};
use gpui_component::{
    IconName, Sizable,
    button::{Button, ButtonVariants},
    input::{Enter, InputEvent, Textarea},
};

/// How tall the list of notes grows before it scrolls.
const NOTES_HEIGHT: f32 = 220.;

/// Notes sent together, in the order they're listed: one alone as it is,
/// more as a list.
fn combined(notes: &[&str]) -> String {
    match notes {
        [one] => one.to_string(),
        _ => notes.iter().map(|n| format!("- {}", n.replace('\n', "\n  "))).collect::<Vec<_>>().join("\n"),
    }
}

impl Workspace {
    /// The rewrite field keeps the change when you look away. Enter in either
    /// field is caught by `note_enter` before it reaches the input.
    pub(super) fn observe_note_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let edit = self.note_edit_input.clone();
        cx.subscribe_in(&edit, window, |s, _, event: &InputEvent, _, cx| {
            if let InputEvent::Blur = event {
                s.finish_note_edit(true, None, cx);
            }
        })
        .detach();
    }

    /// Enter keeps the note (a new one, or the rewrite); Shift+Enter goes on to
    /// the input and starts a new line.
    fn note_enter(&mut self, action: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if action.secondary || window.modifiers().shift {
            return;
        }
        cx.stop_propagation();
        if self.editing_note.is_some() {
            self.finish_note_edit(true, Some(window), cx);
            return;
        }
        let text = self.note_input.read(cx).value().trim().to_string();
        if !text.is_empty() {
            self.add_note(text, cx);
            self.note_input.update(cx, |i, cx| i.set_value("", window, cx));
        }
    }

    fn notes(&self) -> &[Note] {
        self.settings.notes.get(&self.current_project().key()).map_or(&[], Vec::as_slice)
    }

    fn save_notes(&mut self, notes: Vec<Note>, cx: &mut Context<Self>) {
        let key = self.current_project().key();
        if notes.is_empty() {
            self.settings.notes.remove(&key);
        } else {
            self.settings.notes.insert(key, notes);
        }
        let _ = self.settings.save();
        cx.notify();
    }

    fn add_note(&mut self, text: String, cx: &mut Context<Self>) {
        let mut notes = self.notes().to_vec();
        notes.insert(0, Note { text, at: crate::model::now_ms() });
        self.notes_folded = false;
        self.save_notes(notes, cx);
    }

    /// Let go of the notes noted at `at`, giving back their text in list order.
    fn take_notes(&mut self, at: &std::collections::BTreeSet<i64>, cx: &mut Context<Self>) -> Vec<String> {
        let (taken, kept): (Vec<Note>, Vec<Note>) = self.notes().iter().cloned().partition(|n| at.contains(&n.at));
        self.picked_notes.retain(|a| !at.contains(a));
        if self.editing_note.is_some_and(|a| at.contains(&a)) {
            self.editing_note = None;
        }
        if !taken.is_empty() {
            self.save_notes(kept, cx);
        }
        taken.into_iter().map(|n| n.text).collect()
    }

    /// Put notes in the composer to send, and let them go from the list.
    fn prompt_notes(&mut self, at: std::collections::BTreeSet<i64>, cx: &mut Context<Self>) {
        let texts = self.take_notes(&at, cx);
        if texts.is_empty() {
            return;
        }
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        // After whatever is typed already, never in its place.
        let notes = combined(&texts);
        self.composer.update(cx, |c, cx| {
            let end = c.content().text.len();
            let gap = match c.content().text.as_str() {
                "" => "",
                typed if typed.ends_with("\n\n") => "",
                typed if typed.ends_with('\n') => "\n",
                _ => "\n\n",
            };
            c.replace(end..end, composer::Draft::plain(&format!("{gap}{notes}")), cx);
        });
        self.active = 0;
        cx.notify();
    }

    fn toggle_note_pick(&mut self, at: i64, cx: &mut Context<Self>) {
        if !self.picked_notes.remove(&at) {
            self.picked_notes.insert(at);
        }
        cx.notify();
    }

    /// Open a note's text to rewrite in place.
    fn start_note_edit(&mut self, at: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.notes().iter().find(|n| n.at == at).map(|n| n.text.clone()) else { return };
        self.editing_note = Some(at);
        self.note_edit_input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Keep the rewritten text (left empty, the note goes), or drop it.
    /// With a window, focus goes back to the composer.
    fn finish_note_edit(&mut self, keep: bool, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(at) = self.editing_note.take() else { return };
        if keep {
            let text = self.note_edit_input.read(cx).value().trim().to_string();
            let mut notes = self.notes().to_vec();
            if text.is_empty() {
                notes.retain(|n| n.at != at);
                self.picked_notes.remove(&at);
            } else if let Some(note) = notes.iter_mut().find(|n| n.at == at) {
                note.text = text;
            }
            self.save_notes(notes, cx);
        }
        if let Some(window) = window {
            self.composer.update(cx, |c, cx| c.focus(window, cx));
        }
        cx.notify();
    }

    /// The Notes section under the threads: its count and a fold, the field
    /// to jot in, what's picked to send together, and the notes, newest first.
    /// A click picks a note; a double click or the pencil rewrites it.
    pub(super) fn notes_view(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let notes = self.notes();
        let open = !self.notes_folded;
        let now = chrono::Local::now();
        let picked: std::collections::BTreeSet<i64> = notes.iter().map(|n| n.at).filter(|a| self.picked_notes.contains(a)).collect();
        let header = row()
            .id("notes-header")
            .h(px(30.))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors.hover)))
            .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(12.)).text_color(rgb(colors.muted)))
            .child(icon(Glyph::Pencil).size(px(12.)).text_color(rgb(colors.muted)))
            .child(div().text_size(px(crate::theme::scaled_ui(12.))).font_weight(FontWeight::MEDIUM).text_color(rgb(colors.muted)).child("Notes"))
            .when(!notes.is_empty(), |s| s.child(count_badge(colors, notes.len())))
            .on_click(cx.listener(|s, _, _, cx| {
                s.notes_folded = !s.notes_folded;
                cx.notify();
            }));
        let picked_bar = (!picked.is_empty()).then(|| {
            let send = picked.clone();
            row()
                .mx_2()
                .mb_1()
                .pl_2()
                .gap_1()
                .h(px(28.))
                .rounded(px(5.))
                .bg(rgb(colors.selected))
                .child(div().flex_1().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.text)).child(format!("{} picked", picked.len())))
                .child(
                    Button::new("notes-clear-picks")
                        .xsmall()
                        .ghost()
                        .label("Clear")
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.picked_notes.clear();
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("notes-prompt-picks")
                        .xsmall()
                        .primary()
                        .icon(IconName::ArrowUp)
                        .label(if picked.len() == 1 { "Prompt" } else { "Prompt together" })
                        .tooltip("Put them in the message box to send as one")
                        .on_click(cx.listener(move |s, _, _, cx| s.prompt_notes(send.clone(), cx))),
                )
        });
        let mut list = col().pb_1();
        for (i, note) in notes.iter().enumerate() {
            let at = note.at;
            let group = SharedString::from(format!("note-{i}"));
            let when = super::transcript::clock(at, now);
            let is_picked = picked.contains(&at);
            if self.editing_note == Some(at) {
                list = list.child(
                    div()
                        .id(("note", i))
                        .mx_2()
                        .my(px(2.))
                        .px_2()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(rgb(colors.blue))
                        .bg(rgb(colors.background))
                        // Escape leaves the note as it was, and goes no further.
                        .on_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| {
                            if e.keystroke.key == "escape" {
                                cx.stop_propagation();
                                s.finish_note_edit(false, Some(window), cx);
                            }
                        }))
                        .key_context("Notes")
                        .capture_action(cx.listener(Self::note_enter))
                        .child(Textarea::new(&self.note_edit_input).small().appearance(false)),
                );
                continue;
            }
            let marker = if is_picked {
                div().mt(px(2.)).size(px(13.)).flex_shrink_0().flex().items_center().justify_center().child(icon(IconName::CircleCheck).size(px(13.)).text_color(rgb(colors.blue)))
            } else {
                div().mt(px(2.)).size(px(13.)).flex_shrink_0().flex().items_center().justify_center().child(div().size(px(5.)).rounded_full().bg(rgb(colors.amber)))
            };
            list = list.child(
                row()
                    .id(("note", i))
                    .group(group.clone())
                    .items_start()
                    .mx_1()
                    .px_2()
                    .py(px(5.))
                    .gap_2()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(is_picked, |s| s.bg(rgb(colors.selected)))
                    .when(!is_picked, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                    // The first click of a double click picked it; the second
                    // puts that back and opens it to rewrite.
                    .on_click(cx.listener(move |s, e: &ClickEvent, window, cx| {
                        s.toggle_note_pick(at, cx);
                        if e.click_count() == 2 {
                            s.start_note_edit(at, window, cx);
                        }
                    }))
                    .child(marker)
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(div().text_size(px(crate::theme::scaled_ui(12.5))).line_height(relative(1.4)).text_color(rgb(colors.text)).child(note.text.clone()))
                            .child(div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child(when)),
                    )
                    .child(
                        row()
                            .flex_shrink_0()
                            .opacity(0.)
                            .group_hover(group.clone(), |s| s.opacity(1.))
                            .child(
                                Button::new(("note-edit", i))
                                    .xsmall()
                                    .ghost()
                                    .icon(Glyph::Pencil)
                                    .tooltip("Rewrite it")
                                    .on_click(cx.listener(move |s, _, window, cx| {
                                        cx.stop_propagation();
                                        s.start_note_edit(at, window, cx);
                                    })),
                            )
                            .child(
                                Button::new(("note-prompt", i))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::ArrowUp)
                                    .tooltip("Put it in the message box to send")
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        cx.stop_propagation();
                                        s.prompt_notes([at].into(), cx);
                                    })),
                            )
                            .child(
                                Button::new(("note-delete", i))
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Delete)
                                    .tooltip("Let it go")
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        cx.stop_propagation();
                                        s.take_notes(&[at].into(), cx);
                                    })),
                            ),
                    ),
            );
        }
        col()
            .flex_shrink_0()
            .border_t_1()
            .border_color(rgb(colors.border))
            .child(header)
            .when(open, |s| {
                s.child(
                    div()
                        .mx_2()
                        .mb_1()
                        .px_2()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .bg(rgb(colors.background))
                        .key_context("Notes")
                        .capture_action(cx.listener(Self::note_enter))
                        .child(Textarea::new(&self.note_input).small().appearance(false)),
                )
                .children(picked_bar)
                .child(div().id("notes-list").max_h(px(NOTES_HEIGHT)).overflow_y_scroll().child(list))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::combined;

    #[test]
    fn one_note_goes_as_it_is_and_more_as_a_list() {
        assert_eq!(combined(&["fix the header"]), "fix the header");
        assert_eq!(combined(&["fix the header", "add dark mode"]), "- fix the header\n- add dark mode");
        assert_eq!(combined(&["fix the header\nand the footer", "add dark mode"]), "- fix the header\n  and the footer\n- add dark mode");
    }
}
