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

impl Workspace {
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
            let reply = cx.background_executor().spawn(crate::agent::ask_once(spec, dir, title_prompt(&digest))).await;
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
    use super::{tidy_title, valid_title};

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
}
