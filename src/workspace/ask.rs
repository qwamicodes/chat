//! The agent's questions: picking and typing answers, sending them, and the
//! keys that do it in the dock (drawn in `ask_dock.rs`).
use super::*;
use crate::agent::QuestionKind;
use crate::model::AskPage;
use gpui_component::input::InputEvent;

/// How long a picked answer shows as picked before the next question comes.
const PICK_BEAT: Duration = Duration::from_millis(120);
/// How long a question that just arrived ignores keys that answer it: they
/// were meant for whatever had the keys before.
const ARRIVAL_GUARD: Duration = Duration::from_millis(800);

impl Workspace {
    /// Pick or unpick one choice of a question the agent asked.
    pub(super) fn pick(&mut self, thread: usize, ask: u64, field: String, value: String, cx: &mut Context<Self>) {
        let Some((p, i)) = self.thread_at(thread) else { return };
        let thread = &mut self.projects[p].threads[i];
        let id = thread.id;
        for block in &mut thread.blocks {
            if let Block::Ask(a) = block
                && a.id == ask
                && a.outcome.is_none()
            {
                a.toggle(&field, &value);
            }
        }
        self.ask_errors.remove(&(id, ask));
        cx.notify();
    }
    /// Send the answers to a set of questions, or with `skip`, decline them.
    pub(super) fn reply(&mut self, thread: usize, ask: u64, skip: bool, cx: &mut Context<Self>) {
        let Some((p, i)) = self.thread_at(thread) else { return };
        let id = thread;
        let typed = self.ask_typed(id, ask, cx);
        let thread = &mut self.projects[p].threads[i];
        let Some(a) = thread.blocks.iter_mut().find_map(|b| match b {
            Block::Ask(a) if a.id == ask && a.outcome.is_none() => Some(a),
            _ => None,
        }) else {
            return;
        };
        let replies = if skip {
            None
        } else {
            match a.replies(|field| typed.get(field).cloned().unwrap_or_default()) {
                Ok(replies) => Some(replies),
                Err(error) => {
                    self.ask_errors.insert((id, ask), error);
                    cx.notify();
                    return;
                }
            }
        };
        a.outcome = Some(match &replies {
            Some(replies) => crate::model::AskOutcome::Answered(a.shown(replies)),
            None => crate::model::AskOutcome::Skipped,
        });
        thread.send(Command::Reply { id: ask, replies });
        if !thread.awaiting_user() && thread.state == ThreadState::Waiting {
            thread.state = ThreadState::Running;
        }
        self.ask_errors.remove(&(id, ask));
        self.ask_inputs.retain(|(t, a, _), _| !(*t == id && *a == ask));
        self.save_soon(cx);
        cx.notify();
    }
    /// The showing thread's first unanswered set of questions, which takes keys.
    pub(super) fn waiting_ask(&self) -> Option<(usize, &crate::model::Ask)> {
        let thread = self.current_thread()?;
        thread.blocks.iter().find_map(|b| match b {
            Block::Ask(a) if a.outcome.is_none() => Some((thread.id, a)),
            _ => None,
        })
    }
    /// What's typed in a question set's fields, less what a pick replaced.
    pub(super) fn ask_typed(&self, thread: usize, ask: u64, cx: &App) -> HashMap<String, String> {
        self.ask_inputs
            .iter()
            .filter(|(key, _)| key.0 == thread && key.1 == ask && !self.ask_dock.unused.contains(*key))
            .map(|((_, _, field), input)| (field.clone(), input.read(cx).value().to_string()))
            .collect()
    }
    /// Where the keys are in the waiting questions, made to fit them: the page
    /// and choice. One past the last choice is the typed answer.
    pub(super) fn ask_position(&self) -> Option<(usize, u64, usize, usize)> {
        let (thread, ask) = self.waiting_ask()?;
        let pages = ask.pages();
        let (page, choice) = match self.ask_cursor {
            Some((t, a, p, c)) if t == thread && a == ask.id && p < pages.len() => (p, c),
            _ => (0, 0),
        };
        let at = pages.get(page)?;
        let places = choice_count(&ask.questions[at.question].kind) + usize::from(at.input.is_some());
        Some((thread, ask.id, page, choice.min(places.saturating_sub(1))))
    }
    /// The page showing: whose it is, which, and the questions on it.
    fn ask_here(&self) -> Option<(usize, &crate::model::Ask, usize, AskPage)> {
        let (_, _, page, _) = self.ask_position()?;
        let (thread, ask) = self.waiting_ask()?;
        Some((thread, ask, page, *ask.pages().get(page)?))
    }
    /// The showing page's text field.
    pub(super) fn ask_page_input(&self) -> Option<((usize, u64, String), Entity<TextareaState>)> {
        let (thread, ask, _, at) = self.ask_here()?;
        let key = (thread, ask.id, ask.questions[at.input?].field.clone());
        let input = self.ask_inputs.get(&key)?.clone();
        Some((key, input))
    }
    /// Whether the showing page's text field has the keys.
    pub(super) fn ask_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.ask_page_input().is_some_and(|(_, i)| i.read(cx).focus_handle(cx).is_focused(window))
    }
    /// Put the cursor where the page's answer is: its picked choice, its typed
    /// answer, or its first choice.
    pub(super) fn ask_cursor_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, ask, page, at)) = self.ask_here() else { return };
        let (id, q) = (ask.id, &ask.questions[at.question]);
        let values = choice_values(&q.kind);
        let picked = ask.picks.get(&q.field).and_then(|p| p.first()).and_then(|p| values.iter().position(|v| v == p));
        let count = values.len();
        let typed = self
            .ask_page_input()
            .is_some_and(|(key, input)| !self.ask_dock.unused.contains(&key) && !input.read(cx).value().trim().is_empty());
        let choice = picked.unwrap_or(if typed { count } else { 0 });
        self.ask_cursor = Some((thread, id, page, choice));
        self.focus_ask_cursor(window, cx);
    }
    /// Give the keys to the cursor's place: the text field, or the choices.
    fn focus_ask_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, ask, _, at)) = self.ask_here() else { return };
        let count = choice_count(&ask.questions[at.question].kind);
        let choice = self.ask_position().map_or(0, |(_, _, _, c)| c);
        match self.ask_page_input().filter(|_| choice >= count) {
            Some((_, input)) => input.update(cx, |i, cx| i.focus(window, cx)),
            None => {
                self.ask_focus.focus(window, cx);
                self.ask_dock.scroll.scroll_to_item(choice);
            }
        }
        cx.notify();
    }
    fn ask_move(&mut self, choice: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, id, page, _)) = self.ask_position() else { return };
        self.ask_dock.engaged = true;
        self.ask_dock.confirming = None;
        self.ask_cursor = Some((thread, id, page, choice));
        self.focus_ask_cursor(window, cx);
    }
    /// Whether keys may answer yet: not in a question's first moments, unless
    /// the dock was used already.
    pub(super) fn ask_ready(&self, cx: &App) -> bool {
        let Some((thread, id, _, _)) = self.ask_position() else { return false };
        let fresh = self.ask_dock.arrived.is_some_and(|(key, at)| {
            key == (thread, id) && cx.background_executor().now().saturating_duration_since(at) < ARRIVAL_GUARD
        });
        self.ask_dock.engaged || !fresh
    }
    /// Arrows: the next or previous choice, and past the last, the typed answer.
    pub(super) fn ask_step(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, _, _, choice)) = self.ask_position() else { return cx.propagate() };
        if self.ask_input_focused(window, cx) {
            // Up from the field's first line; every other arrow stays the field's.
            let top = self.ask_page_input().is_some_and(|(_, i)| i.read(cx).cursor_position().line == 0);
            if down || !top || choice == 0 {
                return cx.propagate();
            }
            return self.ask_move(choice - 1, window, cx);
        }
        if !self.ask_focus.is_focused(window) {
            return cx.propagate();
        }
        self.ask_move(if down { choice + 1 } else { choice.saturating_sub(1) }, window, cx);
    }
    /// Home and End: the first or last choice.
    pub(super) fn ask_edge(&mut self, last: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ask_focus.is_focused(window) {
            return cx.propagate();
        }
        let Some((_, ask, _, at)) = self.ask_here() else { return };
        let count = choice_count(&ask.questions[at.question].kind);
        self.ask_move(if last { count.saturating_sub(1) } else { 0 }, window, cx);
    }
    /// Tab or →: into the typed answer.
    pub(super) fn ask_type(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ask_page_input().is_some() && self.ask_focus.is_focused(window) {
            self.ask_move(usize::MAX, window, cx);
        }
    }
    /// Esc or Tab in the typed answer: back to the choices, what's typed kept.
    pub(super) fn ask_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, ask, _, at)) = self.ask_here() else { return cx.propagate() };
        let count = choice_count(&ask.questions[at.question].kind);
        if !self.ask_input_focused(window, cx) {
            return cx.propagate();
        }
        if count > 0 {
            self.ask_move(count - 1, window, cx);
        }
    }
    /// Space: pick or unpick the choice under the cursor, and stay.
    pub(super) fn ask_pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ask_focus.is_focused(window) {
            return cx.propagate();
        }
        if let Some((_, _, _, choice)) = self.ask_position()
            && self.ask_ready(cx)
        {
            self.ask_dock.by_key = true;
            self.ask_toggle(choice, cx);
        }
    }
    /// Enter: take the choice under the cursor and go on. With several to
    /// choose from, go on with those picked, or pick a first one.
    pub(super) fn ask_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // In the text field it's been taken already, and let go on it would type a line break.
        if !self.ask_focus.is_focused(window) || !self.ask_ready(cx) {
            return;
        }
        let Some((_, _, page, choice)) = self.ask_position() else { return };
        let Some((_, ask, _, at)) = self.ask_here() else { return };
        let multi = matches!(ask.questions[at.question].kind, QuestionKind::Multi(_));
        if multi && self.ask_answered(page, cx) {
            self.ask_advance(window, cx);
        } else {
            self.ask_choose(choice, true, window, cx);
        }
    }
    /// A key typed at the choices: a number takes that choice, anything else
    /// starts the typed answer.
    pub(super) fn ask_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &e.keystroke;
        if !self.ask_focus.is_focused(window) || key.modifiers.control || key.modifiers.platform || key.modifiers.function {
            return;
        }
        let text = key.key_char.clone().or_else(|| (key.key.chars().count() == 1).then(|| key.key.clone()));
        let Some(text) = text.filter(|t| !t.is_empty() && !t.chars().any(char::is_control)) else { return };
        let Some((_, ask, _, at)) = self.ask_here() else { return };
        let count = choice_count(&ask.questions[at.question].kind);
        if let Some(n) = text.parse::<usize>().ok().filter(|n| (1..=count.min(9)).contains(n)) {
            cx.stop_propagation();
            if self.ask_ready(cx) {
                self.ask_choose(n - 1, true, window, cx);
            }
            return;
        }
        if let Some((_, input)) = self.ask_page_input() {
            cx.stop_propagation();
            self.ask_move(usize::MAX, window, cx);
            input.update(cx, |i, cx| i.insert(text, window, cx));
        }
    }
    /// Pick or unpick a choice of the showing page. One picked where only one
    /// can be sets aside a typed answer, and is remembered as moving.
    fn ask_toggle(&mut self, choice: usize, cx: &mut Context<Self>) {
        let Some((thread, ask, page, at)) = self.ask_here() else { return };
        let q = &ask.questions[at.question];
        let Some(value) = choice_values(&q.kind).get(choice).cloned() else { return };
        let (id, field, multi) = (ask.id, q.field.clone(), matches!(q.kind, QuestionKind::Multi(_)));
        let was = ask.picks.get(&field).and_then(|p| p.first()).and_then(|p| choice_values(&q.kind).iter().position(|v| v == p));
        self.ask_dock.engaged = true;
        self.ask_dock.touched.insert(choice);
        if !multi {
            // The one it replaces fades out.
            self.ask_dock.touched.extend(was);
            if let Some((key, input)) = self.ask_page_input()
                && !input.read(cx).value().trim().is_empty()
            {
                self.ask_dock.unused.insert(key);
            }
        }
        self.ask_cursor = Some((thread, id, page, choice));
        self.pick(thread, id, field, value, cx);
    }
    /// Take a choice, by click, number or Enter. Where only one can be picked,
    /// that answers the question: it shows for a beat, then the next one comes.
    pub(super) fn ask_choose(&mut self, choice: usize, by_key: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, ask, page, at)) = self.ask_here() else { return };
        // Already going on with one.
        if self.ask_dock.confirming.is_some() {
            return;
        }
        let q = &ask.questions[at.question];
        let id = ask.id;
        let Some(value) = choice_values(&q.kind).get(choice).cloned() else { return };
        let multi = matches!(q.kind, QuestionKind::Multi(_));
        let picked = ask.picks.get(&q.field).is_some_and(|p| p.contains(&value));
        self.ask_dock.by_key = by_key;
        self.ask_focus.focus(window, cx);
        if multi || !picked {
            self.ask_toggle(choice, cx);
        } else {
            self.ask_dock.engaged = true;
            self.ask_cursor = Some((thread, id, page, choice));
        }
        if multi {
            return;
        }
        self.ask_dock.confirming = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(PICK_BEAT).await;
            let _ = this.update_in(cx, |s, window, cx| {
                s.ask_dock.confirming = None;
                if s.ask_position().is_some_and(|(t, a, p, _)| (t, a, p) == (thread, id, page)) {
                    s.ask_advance(window, cx);
                }
            });
        }));
        cx.notify();
    }
    /// Whether a page has an answer.
    pub(super) fn ask_answered(&self, page: usize, cx: &App) -> bool {
        let Some((thread, ask)) = self.waiting_ask() else { return false };
        let typed = self.ask_typed(thread, ask.id, cx);
        let Some(at) = ask.pages().get(page).copied() else { return false };
        // A number that isn't one is still an answer: Next says what's wrong with it.
        [Some(at.question), at.input].into_iter().flatten().any(|q| {
            !matches!(ask.reply_to(&ask.questions[q], |f| typed.get(f).cloned().unwrap_or_default()), Ok(None))
        })
    }
    /// What keeps a page from being done: a required answer missing, or a number that isn't one.
    fn ask_problem(&self, page: usize, cx: &App) -> Option<String> {
        let (thread, ask) = self.waiting_ask()?;
        let typed = self.ask_typed(thread, ask.id, cx);
        let at = *ask.pages().get(page)?;
        for q in [Some(at.question), at.input].into_iter().flatten() {
            if let Err(problem) = ask.reply_to(&ask.questions[q], |f| typed.get(f).cloned().unwrap_or_default()) {
                return Some(problem);
            }
        }
        (ask.questions[at.question].required && !self.ask_answered(page, cx)).then(|| "This one needs an answer".into())
    }
    /// Go to a page, sliding from the side it's on.
    pub(super) fn ask_go(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, id, at, _)) = self.ask_position() else { return };
        self.ask_dock.engaged = true;
        self.ask_dock.confirming = None;
        if page != at {
            self.ask_errors.remove(&(thread, id));
            self.ask_dock.turn(page < at, cx.background_executor().now());
        }
        self.ask_cursor = Some((thread, id, page, 0));
        self.ask_cursor_start(window, cx);
    }
    pub(super) fn ask_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, _, page, _)) = self.ask_position()
            && page > 0
        {
            self.ask_go(page - 1, window, cx);
        }
    }
    /// Next, or on the last question, Send: then on to a next set of questions,
    /// or back to the composer.
    pub(super) fn ask_advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, id, page, _)) = self.ask_position() else { return };
        let count = self.waiting_ask().map_or(0, |(_, a)| a.pages().len());
        if let Some(problem) = self.ask_problem(page, cx) {
            self.ask_errors.insert((thread, id), problem);
            return cx.notify();
        }
        if page + 1 < count {
            return self.ask_go(page + 1, window, cx);
        }
        // One skipped over on the way needs its answer first.
        if let Some((page, problem)) = (0..count).find_map(|p| Some((p, self.ask_problem(p, cx)?))) {
            self.ask_go(page, window, cx);
            self.ask_errors.insert((thread, id), problem);
            return;
        }
        self.reply(thread, id, false, cx);
        self.ask_settled(id, window, cx);
    }
    pub(super) fn ask_skip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, id, _, _)) = self.ask_position() else { return };
        self.reply(thread, id, true, cx);
        self.ask_settled(id, window, cx);
    }
    /// Once `id` is answered, hand the keys on.
    fn ask_settled(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        match self.waiting_ask().map(|(t, a)| (t, a.id)) {
            Some((_, next)) if next == id => {}
            Some((thread, next)) => {
                self.ask_cursor = Some((thread, next, 0, 0));
                self.ask_dock.turn(false, cx.background_executor().now());
                self.ask_cursor_start(window, cx);
            }
            None => {
                self.ask_cursor = None;
                self.composer.update(cx, |c, cx| c.focus(window, cx));
            }
        }
    }
    /// Fold the question away to write a message, or bring it back.
    pub(super) fn ask_fold(&mut self, fold: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, id, _, _)) = self.ask_position() else { return };
        self.ask_dock.confirming = None;
        self.ask_dock.engaged = true;
        self.ask_dock.folded = fold.then_some((thread, id));
        self.ask_dock.touched.clear();
        if fold {
            self.composer.update(cx, |c, cx| c.focus(window, cx));
        } else {
            self.ask_cursor_start(window, cx);
        }
        cx.notify();
    }
    /// The dock's typed answer changed, or took the keys: with something in it,
    /// it's the answer, and where only one can be, it replaces the pick.
    fn ask_typing(&mut self, cx: &mut Context<Self>) {
        let Some((key, input)) = self.ask_page_input() else { return };
        self.ask_dock.engaged = true;
        self.ask_dock.confirming = None;
        self.ask_errors.remove(&(key.0, key.1));
        if let Some((thread, ask, page, at)) = self.ask_here() {
            let (id, q) = (ask.id, &ask.questions[at.question]);
            let (field, multi) = (q.field.clone(), matches!(q.kind, QuestionKind::Multi(_)));
            self.ask_cursor = Some((thread, id, page, usize::MAX));
            if !input.read(cx).value().trim().is_empty() {
                self.ask_dock.unused.remove(&key);
                if !multi && let Some((p, i)) = self.thread_at(thread) {
                    for block in &mut self.projects[p].threads[i].blocks {
                        if let Block::Ask(a) = block
                            && a.id == id
                        {
                            a.picks.remove(&field);
                        }
                    }
                }
            }
        }
        cx.notify();
    }
    /// Use the typed answer beside the picks, or leave it out.
    pub(super) fn ask_toggle_typed(&mut self, cx: &mut Context<Self>) {
        let Some((key, input)) = self.ask_page_input() else { return };
        if input.read(cx).value().trim().is_empty() {
            return;
        }
        self.ask_dock.by_key = false;
        if !self.ask_dock.unused.remove(&key) {
            self.ask_dock.unused.insert(key);
        }
        cx.notify();
    }
    /// Before each frame: the dock takes the keys when a question arrives, and
    /// whenever it stands where the composer had them.
    pub(super) fn prepare_ask_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let arrived = std::mem::take(&mut self.focus_ask);
        self.ask_dock.unused.retain(|key| self.ask_inputs.contains_key(key));
        let composer = self.composer.read(cx).focus_handle(cx).is_focused(window);
        let Some((thread, id, _, _)) = self.ask_position() else {
            // Answered from elsewhere, as from the phone.
            if self.ask_focus.is_focused(window) {
                self.composer.update(cx, |c, cx| c.focus(window, cx));
            }
            return;
        };
        if arrived && self.ask_dock.arrived.is_none_or(|(key, _)| key != (thread, id)) {
            self.ask_dock.arrived = Some(((thread, id), cx.background_executor().now()));
            self.ask_dock.engaged = false;
            // A message being written isn't taken away: the question waits, folded, above it.
            let writing = composer && !self.composer.read(cx).value().trim().is_empty();
            self.ask_dock.folded = writing.then_some((thread, id));
        }
        let open = self.ask_dock.folded != Some((thread, id));
        let chat = self.tabs.get(self.active).is_some_and(|t| t.kind == TabKind::Chat);
        let idle = arrived && (self.focus.is_focused(window) || self.ask_focus.is_focused(window));
        if open && chat && (composer || idle) {
            self.ask_cursor_start(window, cx);
        }
    }
    /// Give each text field of the showing thread's waiting questions an input,
    /// and let go of those whose questions are settled.
    pub(super) fn prepare_ask_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The thread in the chat, and those open in tabs beside it.
        let mut shown: Vec<usize> = self.current_thread().map(|t| t.id).into_iter().collect();
        let rows: Vec<i64> = self.child_inputs.keys().copied().chain(self.popout_threads().map(|(row, _)| row)).collect();
        shown.extend(rows.into_iter().filter_map(|row| self.thread_by_row_anywhere(row)).map(|(p, i)| self.projects[p].threads[i].id));
        for id in shown {
            self.prepare_ask_inputs_for(id, window, cx);
        }
    }
    fn prepare_ask_inputs_for(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((p, i)) = self.thread_at(id) else { return };
        let thread = &self.projects[p].threads[i];
        let docked = self.current_thread().is_some_and(|t| t.id == id);
        let mut wanted = Vec::new();
        let mut own = HashSet::new();
        for block in &thread.blocks {
            if let Block::Ask(a) = block
                && a.outcome.is_none()
            {
                if docked {
                    own.extend(a.pages().iter().filter(|p| p.input == Some(p.question)).map(|p| (a.id, a.questions[p.question].field.clone())));
                }
                for q in &a.questions {
                    if matches!(q.kind, agent::QuestionKind::Text | agent::QuestionKind::Number { .. }) {
                        wanted.push((a.id, q.field.clone(), q.prompt.clone()));
                    }
                }
            }
        }
        self.ask_inputs.retain(|(t, a, f), _| *t != id || wanted.iter().any(|(w, g, _)| w == a && g == f));
        for (ask, field, prompt) in wanted {
            let key = (id, ask, field);
            if self.ask_inputs.contains_key(&key) {
                continue;
            }
            // The dock asks the prompt itself, unless the field goes with choices.
            let own = own.contains(&(ask, key.2.clone()));
            let placeholder = prompt.filter(|_| !own).unwrap_or_else(|| "Type your answer…".into());
            let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 6).submit_on_enter(true).placeholder(placeholder));
            let field = key.clone();
            cx.subscribe_in(&input, window, move |s, _, e: &InputEvent, window, cx| {
                let docked = s.ask_page_input().is_some_and(|(key, _)| key == field);
                match e {
                    InputEvent::PressEnter { shift: false, .. } if docked => s.ask_advance(window, cx),
                    InputEvent::PressEnter { shift: false, .. } => s.reply(id, ask, false, cx),
                    InputEvent::Change | InputEvent::Focus if docked => s.ask_typing(cx),
                    _ => {}
                }
            })
            .detach();
            self.ask_inputs.insert(key, input);
        }
    }
}

/// How many choices a question offers the cursor; none for a typed answer.
fn choice_count(kind: &agent::QuestionKind) -> usize {
    choice_values(kind).len()
}

/// The values of a question's choices, in the order they're drawn.
pub(super) fn choice_values(kind: &agent::QuestionKind) -> Vec<String> {
    match kind {
        agent::QuestionKind::Single(c) | agent::QuestionKind::Multi(c) => c.iter().map(|c| c.value.clone()).collect(),
        agent::QuestionKind::Yes => vec!["true".into(), "false".into()],
        _ => Vec::new(),
    }
}
