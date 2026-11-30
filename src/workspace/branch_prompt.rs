//! A message that starts with `%` runs on a new branch: the default agent
//! names it from the message (`feat-user-authentication`, `fix-pin-sheet-failure`),
//! the thread's checkout switches to it, and then the message is sent. While
//! typing, a chip above the composer shows a quick guess at the name.
use super::ui::*;
use super::*;
use crate::{git, icons::Glyph};

/// What starts a message that runs on a new branch.
pub(super) const MARK: char = '%';

/// The kinds of change branch names start with.
const TYPES: [&str; 11] = ["feat", "fix", "docs", "refactor", "perf", "test", "build", "ci", "chore", "style", "revert"];

/// How long the agent gets to name the branch before the guess is used.
const NAMING_WAIT: Duration = Duration::from_secs(30);

/// Words that say little about the change, left out of a guessed name.
const FILLER: &[&str] = &[
    "a", "an", "the", "to", "for", "of", "and", "or", "in", "on", "at", "with", "that", "this", "these", "is", "are", "be", "it", "its",
    "should", "make", "please", "can", "could", "you", "we", "i", "me", "my", "our", "when", "so", "from", "into", "by", "as", "add",
    "implement", "create", "update", "fix", "bug", "let", "lets", "let's", "want", "need", "now", "also", "some", "all", "just",
];

/// A quick name from the message alone: its kind from words like "fix" or
/// "docs", then its first telling words.
pub(super) fn guess(message: &str) -> String {
    // A pasted issue: its first line is its title.
    let first = message.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let words: Vec<String> = first
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    let has = |stems: &[&str]| words.iter().any(|w| stems.iter().any(|s| w.starts_with(s)));
    let kind = if has(&["fix", "bug", "broken", "crash", "error", "fail", "issue", "wrong"]) {
        "fix"
    } else if has(&["doc", "readme", "comment"]) {
        "docs"
    } else if has(&["refactor", "clean", "rename", "restructur", "tidy", "simplif"]) {
        "refactor"
    } else if has(&["test", "spec"]) {
        "test"
    } else if has(&["perf", "faster", "speed", "optimi", "slow"]) {
        "perf"
    } else if has(&["bump", "upgrade", "depend", "deps"]) {
        "build"
    } else {
        "feat"
    };
    let telling: Vec<&str> = words
        .iter()
        .map(|w| w.trim_matches('\''))
        .filter(|w| w.len() > 1 && !FILLER.contains(w))
        .take(4)
        .collect();
    let slug = if telling.is_empty() { "change".to_string() } else { telling.join("-") };
    tidy(&format!("{kind}-{slug}")).unwrap_or_else(|| format!("{kind}-change"))
}

/// A branch name in the expected shape, from an agent's reply or a guess:
/// lowercase words joined by hyphens, starting with a known kind, nothing else.
fn tidy(reply: &str) -> Option<String> {
    let line = reply.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.trim_matches(|c: char| c == '`' || c == '"' || c == '\'' || c == '.');
    let mut name = String::new();
    for c in line.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c);
        } else if !name.ends_with('-') && !name.is_empty() {
            // Slashes, spaces and anything else become a single hyphen.
            name.push('-');
        }
    }
    let mut name = name.trim_matches('-').split('-').take(6).collect::<Vec<_>>().join("-");
    if name.len() > 50 {
        name.truncate(50);
        name = name.trim_end_matches(|c: char| c != '-').trim_end_matches('-').to_string();
    }
    let (kind, rest) = name.split_once('-')?;
    (TYPES.contains(&kind) && !rest.is_empty()).then_some(name)
}

/// The most of a message the agent reads to name its branch: a whole pasted
/// issue says no more about the name than its start.
const NAMING_CHARS: usize = 4_000;

fn naming_prompt(message: &str) -> String {
    let message: String = message.chars().take(NAMING_CHARS).collect();
    format!(
        "Name a git branch for the task below. Reply with the name only: one of {} for the kind of change, \
then a hyphen and two to five lowercase words saying what the task is about, all joined by hyphens. \
No slashes, no user name, at most 50 characters. For example feat-user-authentication or fix-pin-sheet-failure. \
Don't run tools or read files.\n\n<task>\n{message}\n</task>",
        TYPES.join(", ")
    )
}

/// A `%` message waiting on its branch.
pub(super) struct Pending {
    pub thread: usize,
    /// What was typed, `%` and all, to put back if the branch can't be made.
    draft: super::composer::Draft,
    title: String,
    shown: String,
    text: String,
    _task: Task<()>,
}

impl Workspace {
    /// Make the branch for a `%` message, then send it. `text` and the rest
    /// come without the `%`; `draft` is the composer's content as typed.
    pub(super) fn send_on_new_branch(&mut self, draft: super::composer::Draft, title: String, shown: String, text: String, cx: &mut Context<Self>) {
        let Some(t) = self.current_thread() else { return };
        let id = t.id;
        if t.is_active() {
            self.show_notice(super::toast::ToastKind::Info, "Not mid-turn", Some("A new branch waits for the agent to finish its turn.".into()), None, cx);
            return;
        }
        let Some(dir) = self.thread_checkout(self.project, t) else {
            self.show_notice(super::toast::ToastKind::Info, "No Git folder", Some("Messages starting with % run on a new branch, which needs a project in Git.".into()), None, cx);
            return;
        };
        let spec = self.settings.agents.get(self.settings.agent).cloned();
        let fallback = guess(&text);
        let message = text.clone();
        let task = cx.spawn(async move |this, cx| {
            // The agent names it, unless it fails or takes too long.
            let named = match spec {
                Some(spec) => {
                    let ask = cx.background_executor().spawn(crate::agent::ask_once(spec, dir.clone(), naming_prompt(&message)));
                    let wait = cx.background_executor().timer(NAMING_WAIT);
                    match futures::future::select(ask, wait).await {
                        futures::future::Either::Left((Ok(reply), _)) => tidy(&reply),
                        _ => None,
                    }
                }
                None => None,
            };
            let wanted = named.unwrap_or(fallback);
            let made = cx.background_executor().spawn(async move { git::new_branch(&dir, &wanted) }).await;
            let _ = this.update(cx, |s, cx| s.branch_made(id, made, cx));
        });
        self.branch_pending = Some(Pending { thread: id, draft, title, shown, text, _task: task });
        self.clear_composer = true;
        cx.notify();
    }

    /// The branch for a `%` message is made, or couldn't be: send the
    /// message on it, or give the text back to try again.
    fn branch_made(&mut self, thread: usize, made: Result<String, String>, cx: &mut Context<Self>) {
        let Some(pending) = self.branch_pending.take().filter(|p| p.thread == thread) else { return };
        self.git_revision += 1;
        self.refresh_git(cx);
        match made {
            Ok(name) => {
                self.show_notice(super::toast::ToastKind::Success, format!("On new branch {name}"), Some("Your message was sent on it.".into()), None, cx);
                self.send_prompt(thread, pending.title, pending.shown, pending.text, cx);
            }
            Err(error) => {
                self.refill_composer = Some(pending.draft);
                self.show_toast("Couldn't make the branch", Some(error.into()), None, cx);
            }
        }
        cx.notify();
    }

    /// Above the composer: the branch a `%` message will run on, or the one
    /// being made for the message just sent.
    pub(super) fn branch_prompt_chip(&self, colors: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let current = self.current_thread().map(|t| t.id);
        let (name, note, working) = match &self.branch_pending {
            Some(p) if Some(p.thread) == current => (guess(&p.text), "Naming the branch and switching to it…", true),
            _ => {
                let typed = self.composer.read(cx).value();
                let message = typed.trim_start().strip_prefix(MARK)?;
                (guess(message), "New branch · named from your message when sent", false)
            }
        };
        Some(
            row()
                .h(px(26.))
                .mx(px(10.))
                .mt(px(8.))
                .px_2()
                .gap_2()
                .rounded(px(5.))
                .bg(rgb(colors.blue_tint))
                .text_size(px(crate::theme::scaled_ui(12.)))
                .child(if working { spinner(colors).into_any_element() } else { icon(Glyph::Branch).size(px(12.)).text_color(rgb(colors.blue)).into_any_element() })
                .child(div().font_family(crate::theme::mono()).text_color(rgb(colors.blue)).child(name))
                .child(div().min_w_0().truncate().text_color(rgb(colors.muted)).child(note)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{guess, tidy};

    #[test]
    fn guesses_name_by_kind_and_words() {
        assert_eq!(guess("add user authentication with email"), "feat-user-authentication-email");
        assert_eq!(guess("the pin sheet fails to open"), "fix-pin-sheet-fails-open");
        assert_eq!(guess("update the README for setup"), "docs-readme-setup");
        // A pasted issue is named from its first line.
        assert_eq!(guess("Login button does nothing\n\nSteps: open the app, tap login, wait forever, then crash"), "feat-login-button-does-nothing");
    }

    #[test]
    fn tidies_agent_replies() {
        assert_eq!(tidy("feat/user-authentication").as_deref(), Some("feat-user-authentication"));
        assert_eq!(tidy("`fix-pin-sheet-failure`\n").as_deref(), Some("fix-pin-sheet-failure"));
        assert_eq!(tidy("Fix Pin Sheet Failure").as_deref(), Some("fix-pin-sheet-failure"));
        assert_eq!(tidy("user-authentication"), None, "needs a kind first");
        assert_eq!(tidy("feat"), None);
        assert_eq!(tidy("feat-one-two-three-four-five-six-seven").as_deref(), Some("feat-one-two-three-four-five"), "six words at most");
    }
}
