//! Slash command suggestions for the chat composer.
use super::{ui::*, *};
use gpui_component::input::{Enter, Escape, IndentInline, InputEvent, MoveDown, MoveUp};

/// The word being typed at `cursor`, when it starts with `/`: where it
/// starts, and what follows the `/`. A command can be typed anywhere a word
/// starts, not only at the start of the message.
fn command_prefix(text: &str, cursor: usize) -> Option<(usize, &str)> {
    let before = text.get(..cursor)?;
    let start = before.rfind(char::is_whitespace).map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8));
    let prefix = before[start..].strip_prefix('/')?;
    Some((start, prefix))
}

/// Where each known command in `text` is, `/` included: a word that's a
/// command the agent or the app knows, wherever it stands.
pub(super) fn command_ranges(text: &str, known: &[String]) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut at = 0;
    for word in text.split_inclusive(char::is_whitespace) {
        let bare = word.trim_end();
        if let Some(name) = bare.strip_prefix('/')
            && known.iter().any(|k| k == name)
        {
            out.push(at..at + bare.len());
        }
        at += word.len();
    }
    out
}

/// A message with a command used mid-way: the command moved to the front,
/// where agents run it, with what was around it as its words. A message
/// already leading with one, or with none, comes back as it was.
pub(super) fn lead_with_command(text: &str, known: &[String]) -> String {
    let Some(range) = command_ranges(text, known).into_iter().next() else { return text.to_string() };
    if text[..range.start].trim().is_empty() {
        return text.to_string();
    }
    let rest = format!("{} {}", text[..range.start].trim_end(), text[range.end..].trim_start());
    format!("{} {}", &text[range], rest.trim())
}

#[cfg(test)]
mod command_tests {
    use super::{command_prefix, command_ranges, lead_with_command};

    #[test]
    fn a_command_can_start_any_word() {
        assert_eq!(command_prefix("/rev", 4), Some((0, "rev")));
        assert_eq!(command_prefix("please /rev", 11), Some((7, "rev")));
        assert_eq!(command_prefix("please rev", 10), None);
    }

    #[test]
    fn a_command_mid_message_moves_to_the_front() {
        let known = vec!["review".to_string()];
        assert_eq!(lead_with_command("check the login flow /review carefully", &known), "/review check the login flow carefully");
        assert_eq!(lead_with_command("/review the login", &known), "/review the login");
        assert_eq!(lead_with_command("see /other thing", &known), "see /other thing");
        assert_eq!(command_ranges("a /review b", &known), vec![2..9]);
    }
}

impl Workspace {
    pub(super) fn observe_command_draft(&mut self, cx: &mut Context<Self>) {
        cx.subscribe(&self.composer, |s, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change | InputEvent::Blur) {
                s.command_index = 0;
                s.command_scroll.set_offset(point(px(0.), px(0.)));
                s.commands_dismissed = false;
                cx.notify();
            }
        })
        .detach();
    }

    /// The agent's commands and the app's own that start with what's typed.
    pub(super) fn command_matches(&self, window: &Window, cx: &App) -> Vec<(String, String)> {
        let input = self.composer.read(cx);
        if self.commands_dismissed
            || self.popup.is_some()
            || !input.is_focused(window)
        {
            return vec![];
        }
        let Some((_, prefix)) = command_prefix(input.value(), input.cursor()) else {
            return vec![];
        };
        let prefix = prefix.to_lowercase();
        let Some(thread) = self.current_thread() else { return vec![] };
        // The app's own: expanded when sent, so any agent understands them.
        let app = [(crate::canvas::COMMAND.to_string(), crate::canvas::COMMAND_SUMMARY.to_string())];
        app.into_iter()
            .filter(|(name, _)| !thread.commands.iter().any(|(n, _)| n == name))
            .chain(thread.commands.iter().cloned())
            .filter(|(name, _)| name.to_lowercase().starts_with(&prefix))
            .collect()
    }

    fn fill_command(&self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |input, cx| {
            let draft = input.value().to_string();
            // The word being typed, wherever it is in the message.
            let start = command_prefix(&draft, input.cursor()).map_or(0, |(start, _)| start);
            let end = draft[start..].find(char::is_whitespace).map_or(draft.len(), |i| start + i);
            // Include the separator in the edit so the cursor lands where arguments begin.
            let separator = draft[end..].chars().next();
            let (end, separator) = match separator {
                Some(c) => (end + c.len_utf8(), c),
                None => (end, ' '),
            };
            input.replace(start..end, super::composer::Draft::plain(&format!("/{name}{separator}")), cx);
            input.focus(window, cx);
        });
    }

    fn step_command(&mut self, delta: isize, window: &Window, cx: &mut Context<Self>) {
        let count = self.command_matches(window, cx).len();
        if count != 0 {
            self.command_index = (self.command_index.min(count - 1) as isize + delta)
                .rem_euclid(count as isize) as usize;
            self.command_scroll.scroll_to_item(self.command_index);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn accept_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let matches = self.command_matches(window, cx);
        if let Some((name, _)) =
            matches.get(self.command_index.min(matches.len().saturating_sub(1)))
        {
            let name = name.clone();
            self.fill_command(&name, window, cx);
            self.commands_dismissed = true;
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub(super) fn with_command_menu(
        &self,
        composer: Div,
        colors: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        // Let the composer know the commands, to show a typed one in pink.
        let names: Vec<String> = self
            .current_thread()
            .map(|t| {
                std::iter::once(crate::canvas::COMMAND.to_string())
                    .chain(t.commands.iter().map(|(n, _)| n.clone()))
                    .collect()
            })
            .unwrap_or_default();
        self.composer.update(cx, |c, _| {
            if c.commands != names {
                c.commands = names;
            }
        });
        let matches = self.command_matches(window, cx);
        if matches.is_empty() {
            return composer;
        }

        let active = self.command_index.min(matches.len() - 1);
        let menu = col()
            .id("slash-commands")
            .occlude()
            .p_1()
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(10.))
            .shadow_lg()
            .text_color(rgb(colors.text));
        let mut rows = col()
            .id("slash-command-rows")
            .max_h(px(168.))
            .overflow_y_scroll()
            .track_scroll(&self.command_scroll);
        for (i, (name, description)) in matches.into_iter().enumerate() {
            let name = name.clone();
            rows = rows.child(
                row()
                    .id(("slash-command", i))
                    .h(px(28.))
                    .flex_shrink_0()
                    .px_2()
                    .gap_3()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(i == active, |row| row.bg(rgb(colors.selected)))
                    .hover(|row| row.bg(rgb(colors.popover_hover)))
                    .child(
                        div()
                            .font_family(mono())
                            .text_size(px(crate::theme::mono_size()))
                            .child(format!("/{name}")),
                    )
                    .child(
                        one_line(description.clone(), 18.)
                            .flex_1()
                            .min_w_0()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .text_color(rgb(colors.muted)),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, window, cx| {
                            s.fill_command(&name, window, cx);
                            s.commands_dismissed = true;
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    ),
            );
        }
        composer
            .relative()
            .capture_action(cx.listener(|s, _: &MoveDown, w, cx| s.step_command(1, w, cx)))
            .capture_action(cx.listener(|s, _: &MoveUp, w, cx| s.step_command(-1, w, cx)))
            .capture_action(cx.listener(|s, action: &Enter, w, cx| {
                if !action.secondary {
                    s.accept_command(w, cx);
                }
            }))
            // Enter is bound to sending in the composer: with the menu open it picks instead.
            .capture_action(cx.listener(|s, _: &Submit, w, cx| s.accept_command(w, cx)))
            .capture_action(cx.listener(|s, _: &IndentInline, w, cx| s.accept_command(w, cx)))
            .capture_action(cx.listener(|s, _: &Escape, _, cx| {
                s.commands_dismissed = true;
                cx.stop_propagation();
                cx.notify();
            }))
            .child(
                deferred(
                    div()
                        .absolute()
                        .bottom_full()
                        .left_0()
                        .ml_2()
                        .mb_2()
                        .w_full()
                        .max_w(px(460.))
                        .child(menu.child(rows)),
                )
                .with_priority(1),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::command_prefix;

    #[test]
    fn command_prefix_checks_the_word_at_the_cursor() {
        assert_eq!(command_prefix("/", 1), Some((0, "")));
        assert_eq!(command_prefix("/compact argument", 3), Some((0, "co")));
        // A command can start any word, not only the message.
        assert_eq!(command_prefix("hello /co", 9), Some((6, "co")));
        assert_eq!(command_prefix("/compact argument", 17), None);
    }
}
