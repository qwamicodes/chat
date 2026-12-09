//! Naming a thread again from what it's about, by the rules the user's own
//! chat title script keeps: `category: short description`, all lowercase,
//! at most 80 characters. A helper agent of the thread's kind writes it from
//! a digest of the conversation; the thread itself isn't touched.
use super::*;

/// Whether `title` is in the shape the title script accepts: a category of
/// lowercase words, a colon and a space, then a lowercase description.
pub(super) fn valid_title(title: &str) -> bool {
    if title.len() > 80 || title != title.trim() || title != title.to_lowercase() || title.contains(['\n', '\r']) {
        return false;
    }
    let Some((category, description)) = title.split_once(": ") else { return false };
    let category_ok = category.starts_with(|c: char| c.is_ascii_lowercase())
        && category.split([' ', '-']).all(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
    let description_ok = description.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit());
    category_ok && description_ok
}

/// The title in an agent's reply: its first line, quotes and a trailing
/// period taken off, if it's in the right shape.
fn tidy_title(reply: &str) -> Option<String> {
    let line = reply.lines().map(str::trim).find(|l| !l.is_empty())?;
    // Quotes and a closing period, in whichever order they come.
    let mut line = line;
    for _ in 0..2 {
        line = line.trim().trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '*')).trim_end_matches('.');
    }
    let line = line.trim().to_lowercase();
    valid_title(&line).then_some(line)
}

fn title_prompt(digest: &str) -> String {
    format!(
        "Name this chat thread. Reply with the title only, in the form `category: short description`, all lowercase, \
a colon then one space, at most 80 characters. The category is one or two short words for the kind of work, such as \
build, fix, debug, design, plan, review, refactor, research, setup or automation; pick what fits. The description is \
brief and specific to what the thread is about, for example `fix: payer phone validation` or `setup: expo setup`. \
Don't run tools or read files.\n\n<conversation>\n{digest}\n</conversation>"
    )
}

/// The most of a message the helper reads to name a thread after it.
const REQUEST_CHARS: usize = 2000;

/// The ask for a title after a new message: a fresh one when there's none
/// yet or the message moves on to something else, the current one back when
/// it's more of the same.
fn follow_up_prompt(current: Option<&str>, request: &str) -> String {
    let request: String = request.chars().take(REQUEST_CHARS).collect();
    let current = match current {
        Some(title) => format!(
            "The thread is called `{title}`. If the new message carries on with that (a follow-up, a clarification, \
a status check, a small tweak to the same work), reply with that title exactly as it is. If it changes the main \
topic or task, reply with a new title for what it asks now.\n\n"
        ),
        None => "This is the thread's first message; name the thread after what it asks for.\n\n".into(),
    };
    format!(
        "Name this chat thread. Reply with the title only, in the form `category: short description`, all lowercase, \
a colon then one space, at most 80 characters. The category is one or two short words for the kind of work, such as \
build, fix, debug, design, plan, review, refactor, research, setup or automation; pick what fits. The description is \
brief and specific, for example `fix: payer phone validation` or `setup: expo setup`. Don't run tools or read files.\n\n\
{current}<message>\n{request}\n</message>"
    )
}

impl Workspace {
    /// Name thread `id` after the message just sent in it: a first title, or a
    /// new one when the message changes the subject. Quiet: a failure leaves
    /// the title as it was, and so does a rename made while the helper worked.
    pub(super) fn retitle_for(&mut self, id: usize, request: &str, cx: &mut Context<Self>) {
        if self.retitling.contains(&id) || request.trim().is_empty() {
            return;
        }
        let Some((p, t)) = self.projects.iter().enumerate().find_map(|(p, project)| project.threads.iter().find(|t| t.id == id).map(|t| (p, t))) else { return };
        let Some(spec) = self.settings.agents.get(t.agent).cloned() else { return };
        let dir = self.thread_checkout(p, t).unwrap_or_else(Settings::scratch);
        // Only a title in the right shape is one to keep; anything else is the
        // first message's opening line, standing in until this names it.
        let before = t.title.clone();
        let current = valid_title(&before).then_some(before.as_ref());
        let prompt = follow_up_prompt(current, request);
        self.retitling.insert(id);
        cx.spawn(async move |this, cx| {
            let reply = cx.background_executor().spawn(crate::agent::ask_once(spec, dir, prompt, Vec::new())).await;
            let _ = this.update(cx, |s, cx| {
                s.retitling.remove(&id);
                let Some(title) = reply.ok().and_then(|r| tidy_title(&r)) else { return };
                let Some(t) = s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == id) else { return };
                // The thread's own agent may have named it meanwhile; its word stands.
                if t.title != before || t.title.as_ref() == title {
                    return;
                }
                t.title = title.into();
                s.save_soon(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Have a helper agent name thread `id` again from what it's about.
    pub(super) fn regenerate_title(&mut self, id: usize, cx: &mut Context<Self>) {
        if self.retitling.contains(&id) {
            return;
        }
        let Some((p, t)) = self.projects.iter().enumerate().find_map(|(p, project)| project.threads.iter().find(|t| t.id == id).map(|t| (p, t))) else { return };
        if t.is_blank() {
            self.show_notice(super::toast::ToastKind::Info, "Nothing to name yet", Some("Send a message first; the title comes from what the thread is about.".into()), None, cx);
            return;
        }
        let Some(spec) = self.settings.agents.get(t.agent).cloned() else { return };
        let dir = self.thread_checkout(p, t).unwrap_or_else(Settings::scratch);
        // A thread put away has its transcript read back for the digest.
        let blocks_loaded = !t.unloaded;
        if !blocks_loaded
            && let (Some(store), Some(t)) = (&self.store, self.projects[p].threads.iter_mut().find(|t| t.id == id))
        {
            store.load_blocks(t);
        }
        let Some(t) = self.projects[p].threads.iter().find(|t| t.id == id) else { return };
        let digest = crate::model::brief(&t.blocks, &t.plan, &spec.name, "a helper naming the thread");
        self.retitling.insert(id);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let reply = cx.background_executor().spawn(crate::agent::ask_once(spec, dir, title_prompt(&digest), Vec::new())).await;
            let _ = this.update(cx, |s, cx| {
                s.retitling.remove(&id);
                match reply.map(|r| tidy_title(&r)) {
                    Ok(Some(title)) => {
                        if let Some(t) = s.projects.iter_mut().flat_map(|p| &mut p.threads).find(|t| t.id == id) {
                            t.title = title.clone().into();
                        }
                        s.save_soon(cx);
                        s.show_notice(super::toast::ToastKind::Success, "Thread renamed", Some(title.into()), None, cx);
                    }
                    Ok(None) => s.show_toast("Couldn't name the thread", Some("The agent's reply wasn't a title in the right shape.".into()), None, cx),
                    Err(error) => s.show_toast("Couldn't name the thread", Some(error.into()), None, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{follow_up_prompt, tidy_title, valid_title};

    #[test]
    fn titles_take_the_script_shape() {
        assert!(valid_title("fix: payer phone validation"));
        assert!(valid_title("setup: expo setup"));
        assert!(valid_title("plan: t3 code features for chat"));
        assert!(!valid_title("Fix: payer phone"), "lowercase only");
        assert!(!valid_title("fix payer phone"), "needs a category");
        assert!(!valid_title(&format!("fix: {}", "a".repeat(80))), "80 characters at most");
        assert_eq!(tidy_title("`Review: Turn Staging UX`.\n").as_deref(), Some("review: turn staging ux"));
        assert_eq!(tidy_title("Here's a title"), None);
    }

    #[test]
    fn follow_ups_offer_the_current_title_to_keep() {
        let first = follow_up_prompt(None, "add dark mode");
        assert!(first.contains("first message") && first.contains("add dark mode"));
        let next = follow_up_prompt(Some("build: dark mode"), "now fix the login crash");
        assert!(next.contains("`build: dark mode`") && next.contains("exactly as it is"));
        let long = follow_up_prompt(None, &"x".repeat(10_000));
        assert!(long.len() < 10_000, "a long message is cut down");
    }
}
