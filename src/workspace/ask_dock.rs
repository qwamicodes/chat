//! The question dock: a waiting question takes the composer's place, asked one
//! at a time, and gives it back once answered. Its look, keys and motion follow
//! OpenCode's question dock.
use super::ask::choice_values;
use super::chat::COLUMN;
use super::transcript::mark;
use super::ui::*;
use super::*;
use crate::agent::QuestionKind;
use crate::model::{Ask, AskPage};
use gpui_component::{IconName, tooltip::Tooltip};
use std::cell::Cell;
use std::time::Instant;

/// How long the composer and the dock take to turn into each other, and the
/// dock to fold, as springs that don't overshoot.
const MORPH: f32 = 0.4;
const FOLD: f32 = 0.3;
/// The face going away is gone before the new one has settled.
const LEAVE: Duration = Duration::from_millis(150);
/// Feedback to a click; none to a key, which should feel instant.
const FEEDBACK: Duration = Duration::from_millis(120);
const REVEAL: Duration = Duration::from_millis(180);
/// How far the arriving face rises, and a turned page slides.
const RISE: f32 = 6.;
const SLIDE: f32 = 12.;
/// Past this many questions, or in a narrow chat, a count stands in for the dashes.
const MOST_DASHES: usize = 8;

/// A question set, by thread and id.
type AskKey = (usize, u64);

#[derive(Default)]
pub(super) struct AskDock {
    /// Folded to its question, with the composer under it.
    pub folded: Option<AskKey>,
    /// When the last question came, and whether the dock was used since.
    pub arrived: Option<(AskKey, Instant)>,
    pub engaged: bool,
    /// Pages turned, which names each slide, when the last was, and whether it went back.
    turns: usize,
    turned: Option<Instant>,
    back: bool,
    /// Choices of this page whose pick changed: only those fade.
    pub touched: HashSet<usize>,
    /// The last pick came from the keyboard.
    pub by_key: bool,
    /// Typed answers set aside for a pick: kept, not sent.
    pub unused: HashSet<(usize, u64, String)>,
    /// The beat a pick shows for before the next question.
    pub confirming: Option<Task<()>>,
    pub scroll: ScrollHandle,
    motion: RefCell<Motion>,
}

impl AskDock {
    /// Another page is about to show.
    pub fn turn(&mut self, back: bool, now: Instant) {
        self.turns += 1;
        self.turned = Some(now);
        self.back = back;
        self.touched.clear();
        self.scroll = ScrollHandle::new();
    }

    /// Part of a page just turned to, sliding in from the side it's on. Later
    /// it's drawn plain, or folding the dock would slide it again.
    fn slide(&self, name: &'static str, el: Div, cx: &App) -> AnyElement {
        let since = self.turned.map(|at| cx.background_executor().now().saturating_duration_since(at));
        if since.is_none_or(|t| t.as_secs_f32() > FOLD * 1.5) {
            return el.into_any_element();
        }
        let away = if self.back { -SLIDE } else { SLIDE };
        el.relative()
            .with_animation((name, self.turns), spring(FOLD), move |el, t| el.opacity(t).left(px(away * (1. - t))))
            .into_any_element()
    }
}

/// What stands at the foot of the chat.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Face {
    Composer,
    /// The question's heading over the composer.
    Folded(u64),
    /// The question set, at a page.
    Open(u64, usize),
}

/// The change from one face to the next.
#[derive(Default)]
struct Motion {
    face: Option<(usize, Face)>,
    /// What's drawn now: its height as shown and in full, and the chat's width.
    shown: Rc<Cell<f32>>,
    full: Rc<Cell<f32>>,
    width: Rc<Cell<f32>>,
    /// Names this change to GPUI; when it began, from what height, how fast.
    epoch: usize,
    began: Option<Instant>,
    from: f32,
    speed: f32,
    /// The face it replaced, while it fades.
    leaving: Option<Face>,
    /// The new face fades in; else it's the same one, changing size.
    arrives: bool,
    /// The composer stays put, as when a question folds in over it.
    hold_bottom: bool,
    /// The dock's text field, to draw it leaving after it's settled.
    input: Option<Entity<TextareaState>>,
}

/// A spring's way from 0 to 1 without overshoot, over an animation half as
/// long again as its `response`, by when it's all but there.
fn settle(t: f32) -> f32 {
    let x = t * 1.5 * std::f32::consts::TAU;
    1. - (1. + x) * (-x).exp()
}

fn spring(response: f32) -> Animation {
    Animation::new(Duration::from_secs_f32(response * 1.5)).with_easing(settle)
}

/// What a page asks, and a note under it.
fn asks(ask: &Ask, question: usize, several: bool) -> (String, Option<String>) {
    let q = &ask.questions[question];
    let prompt = q.prompt.clone().filter(|p| !p.trim().is_empty());
    let message = Some(ask.message.clone()).filter(|m| !m.trim().is_empty());
    if several {
        return (prompt.unwrap_or_else(|| Ask::label(q)), None);
    }
    let main = message.or_else(|| prompt.clone()).unwrap_or_else(|| Ask::label(q));
    let note = prompt.filter(|p| *p != main);
    (main, note)
}

impl Workspace {
    /// Whether the chat in this window asks this question in its dock.
    pub(super) fn asked_in_dock(&self, thread: usize, ask: u64, window: &Window) -> bool {
        self.main_window.is_none_or(|w| w == window.window_handle())
            && self.tabs.get(self.active).is_some_and(|t| t.kind == TabKind::Chat)
            && self.waiting_ask().is_some_and(|(t, a)| (t, a.id) == (thread, ask))
    }

    /// The foot of the chat: the composer, or the question that waits, and the
    /// way from one to the other.
    pub(super) fn composer_or_ask(&self, colors: Palette, thread: &Thread, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let face = match self.ask_position() {
            None => Face::Composer,
            Some((t, id, _, _)) if self.ask_dock.folded == Some((t, id)) => Face::Folded(id),
            Some((_, id, page, _)) => Face::Open(id, page),
        };
        let now = cx.background_executor().now();
        let mut motion = self.ask_dock.motion.borrow_mut();
        let was = motion.face.replace((thread.id, face));
        match was {
            Some((t, was)) if t == thread.id && was != face => {
                motion.epoch += 1;
                motion.began = Some(now).filter(|_| !cx.reduce_motion());
                motion.from = motion.shown.get();
                motion.arrives = !matches!((was, face), (Face::Open(..), Face::Open(..)) | (Face::Composer, Face::Folded(_)) | (Face::Folded(_), Face::Composer));
                motion.hold_bottom = matches!((was, face), (Face::Composer, Face::Folded(_)) | (Face::Folded(_), Face::Composer));
                motion.speed = if matches!(face, Face::Folded(_)) || matches!(was, Face::Folded(_)) { FOLD } else { MORPH };
                motion.leaving = matches!((was, face), (Face::Composer, Face::Open(..)) | (Face::Open(..), Face::Composer)).then_some(was);
            }
            Some((t, _)) if t == thread.id => {}
            // Another thread shows as it stands.
            _ => (motion.began, motion.leaving, motion.arrives) = (None, None, false),
        }
        let since = motion.began.map(|at| now.saturating_duration_since(at));
        let moving = since.is_some_and(|t| t.as_secs_f32() < motion.speed * 1.5);
        if since.is_none_or(|t| t >= LEAVE) {
            motion.leaving = None;
        }
        match face {
            Face::Open(..) => motion.input = self.ask_page_input().map(|(_, i)| i),
            _ if motion.leaving.is_none() => motion.input = None,
            _ => {}
        }
        let (epoch, arrives, speed, from, hold_bottom, leaving) = (motion.epoch, motion.arrives, motion.speed, motion.from, motion.hold_bottom, motion.leaving);
        let (shown, full, width) = (motion.shown.clone(), motion.full.clone(), motion.width.clone());
        let left_input = motion.input.clone();
        drop(motion);

        let arrive = |el: Div| match arrives {
            true => el
                .relative()
                .with_animation(("ask-arrive", epoch), spring(speed), |el, t| el.opacity(t).top(px(RISE * (1. - t))))
                .into_any_element(),
            false => el.into_any_element(),
        };
        let content = match face {
            Face::Composer => arrive(col().w_full().child(self.composer_view(colors, thread, window, cx))),
            Face::Folded(id) => {
                let ask = self.waiting_ask().map(|(_, a)| a).filter(|a| a.id == id);
                let page = self.ask_position().map_or(0, |(_, _, p, _)| p);
                let heading = ask.and_then(|a| Some(self.ask_heading(colors, a, page, *a.pages().get(page)?, true, cx)));
                col()
                    .w_full()
                    .children(heading.map(|h| dock_column().pb(px(8.)).child(dock_card(colors).child(h))))
                    .child(arrive(col().w_full().child(self.composer_view(colors, thread, window, cx))))
                    .into_any_element()
            }
            Face::Open(_, page) => match self.waiting_ask() {
                Some((_, ask)) => arrive(self.ask_open(colors, thread.id, ask, page, self.ask_page_input().map(|(_, i)| i), true, window, cx)),
                None => Empty.into_any_element(),
            },
        };
        let gone = leaving.and_then(|face| match face {
            Face::Composer => Some(col().w_full().child(self.composer_view(colors, thread, window, cx))),
            Face::Open(id, page) => {
                let ask = thread.blocks.iter().find_map(|b| match b {
                    Block::Ask(a) if a.id == id => Some(a),
                    _ => None,
                })?;
                Some(self.ask_open(colors, thread.id, ask, page, left_input, false, window, cx))
            }
            Face::Folded(_) => None,
        });

        // The face as tall as it wants to be, measured for the way there.
        let measured = {
            let (shown, full) = (shown.clone(), full.clone());
            div().relative().w_full().child(content).child(
                gpui::canvas(
                    move |bounds, window, _| {
                        let height = f32::from(bounds.size.height);
                        width.set(f32::from(bounds.size.width));
                        if !moving {
                            shown.set(height);
                        } else if full.get() != height {
                            // Known only now it's laid out: the next frame heads there.
                            window.request_animation_frame();
                        }
                        full.set(height);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
        };
        if !moving {
            return div().flex_shrink_0().w_full().child(measured).into_any_element();
        }
        let omega = std::f32::consts::TAU / speed;
        let config = SpringConfig::new(omega * omega, 2. * omega, 1.);
        div()
            .relative()
            .flex_shrink_0()
            .w_full()
            .overflow_hidden()
            .children(gone.map(|g| {
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .child(g)
                    .with_animation(("ask-leave", epoch), Animation::new(LEAVE), |el, t| el.opacity(1. - t))
            }))
            .child(measured.absolute().left_0().right_0().map(|s| if hold_bottom { s.bottom_0() } else { s.top_0() }))
            .with_spring(("ask-morph", epoch), SpringAnimation::new(config).to(full.get()).from(from), move |el, height: f32| {
                shown.set(height);
                el.h(px(height.max(0.)))
            })
            .into_any_element()
    }

    /// A page of the questions: what's asked and its choices on a card, and
    /// under it the typed answer with the button that goes on.
    #[allow(clippy::too_many_arguments)]
    fn ask_open(&self, colors: Palette, thread: usize, ask: &Ask, page: usize, input: Option<Entity<TextareaState>>, live: bool, window: &Window, cx: &mut Context<Self>) -> Div {
        let pages = ask.pages();
        let Some(at) = pages.get(page).copied() else { return div() };
        let q = &ask.questions[at.question];
        let multi = matches!(q.kind, QuestionKind::Multi(_));
        let typing = input.as_ref().is_some_and(|i| i.read(cx).focus_handle(cx).is_focused(window));
        let typed = input.as_ref().is_some_and(|i| !i.read(cx).value().trim().is_empty());
        let used = typed && at.input.is_some_and(|i| !self.ask_dock.unused.contains(&(thread, ask.id, ask.questions[i].field.clone())));
        let choices: Vec<(String, Option<String>)> = match &q.kind {
            QuestionKind::Single(c) | QuestionKind::Multi(c) => c.iter().map(|c| (c.label.clone(), c.description.clone())).collect(),
            QuestionKind::Yes => vec![("Yes".into(), None), ("No".into(), None)],
            _ => Vec::new(),
        };
        let count = choices.len();
        let values = choice_values(&q.kind);
        let picked: Vec<bool> = values.iter().map(|v| ask.picks.get(&q.field).is_some_and(|p| p.contains(v))).collect();
        let here = self.ask_position().map(|(_, _, _, c)| c).filter(|_| live && !typing);
        // A tall set of choices scrolls inside the card, which leaves the
        // transcript its share of the window.
        let most = (f32::from(window.viewport_size().height) * 0.6).max(240.);
        let list = (count > 0).then(|| {
            div()
                .id("ask-choices")
                .min_h_0()
                .flex_shrink(1.)
                .overflow_y_scroll()
                .track_scroll(&self.ask_dock.scroll)
                .flex()
                .flex_col()
                .gap(px(1.))
                .px(px(6.))
                .children(choices.into_iter().enumerate().map(|(n, (name, about))| {
                    let joins = (n > 0 && picked[n] && picked[n - 1], picked[n] && picked.get(n + 1) == Some(&true));
                    self.ask_choice(colors, n, name, about, multi, picked[n], live, here == Some(n), joins, cx)
                }))
        });
        let body = dock_card(colors)
            .max_h(px(most))
            .child(self.ask_heading(colors, ask, page, at, false, cx))
            .children(list.map(|l| {
                let list = col().min_h_0().flex_shrink(1.).pb(px(6.)).child(l);
                if live { self.ask_dock.slide("ask-turn", list, cx) } else { list.into_any_element() }
            }));

        let last = page + 1 == pages.len();
        let next = row()
            .id("ask-next")
            .debug_selector(|| "ask-next".into())
            .h(px(30.))
            .px(px(13.))
            .flex_shrink_0()
            .rounded(px(8.))
            .bg(rgb(colors.blue))
            .text_color(rgb(colors.primary_text))
            .text_size(px(crate::theme::scaled_ui(12.5)))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .hover(|s| s.opacity(0.9))
            .active(|s| s.opacity(0.8))
            .child(if last { "Send" } else { "Next" })
            .tooltip(move |w, cx| Tooltip::new(if last { chat_core::text!("Send the answers · {}", keys("secondary-enter")) } else { chat_core::text!("Next question · {}", keys("secondary-enter")) }).build(w, cx))
            .on_click(cx.listener(|s, _, window, cx| {
                cx.stop_propagation();
                s.ask_dock.engaged = true;
                s.ask_dock.confirming = None;
                s.ask_advance(window, cx)
            }));
        let footer = match input {
            Some(input) => {
                // Beside choices to pick several of, a typed one has a box too,
                // which slides in once there's something to tick.
                let boxed = (multi && count > 0).then(|| {
                    let shows = typing || typed;
                    let tick = row()
                        .id("ask-typed-mark")
                        .debug_selector(|| "ask-typed-mark".into())
                        .h(px(34.))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .child(div().pl(px(8.)).child(mark(colors, true, used)))
                        .when(shows, |s| s.cursor_pointer())
                        .on_click(cx.listener(|s, _, _, cx| {
                            cx.stop_propagation();
                            s.ask_toggle_typed(cx)
                        }));
                    let wide = |el: Stateful<Div>, t: f32| el.w(px(22. * t)).opacity(t);
                    match self.ask_dock.engaged {
                        // Not asked of it yet: nothing to slide away from.
                        false => wide(tick, if shows { 1. } else { 0. }).into_any_element(),
                        true => tick
                            .with_animation(
                                ("ask-typed-reveal", usize::from(shows)),
                                Animation::new(REVEAL).with_easing(gpui::ease_out_quint()),
                                move |el, t| wide(el, if shows { t } else { 1. - t }),
                            )
                            .into_any_element(),
                    }
                });
                let field = div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "ask-typed".into())
                    .when(typed && !used, |s| s.opacity(0.5))
                    .child(Textarea::new(&input).appearance(false).p_0());
                dock_card(colors)
                    .id("ask-foot")
                    .p(px(8.))
                    .cursor_text()
                    .when(typing, |s| s.border_color(rgb(colors.blue)))
                    .on_click(cx.listener(|s, _, window, cx| {
                        if let Some((_, input)) = s.ask_page_input() {
                            input.update(cx, |i, cx| i.focus(window, cx));
                        }
                    }))
                    .child(row().items_end().gap(px(4.)).children(boxed).child(field).child(row().h(px(34.)).child(next)))
                    .into_any_element()
            }
            None => row().justify_end().child(next).into_any_element(),
        };
        let dock = dock_column().pb(px(12.)).gap(px(8.)).debug_selector(|| "ask-dock".into()).child(body).child(footer);
        if !live {
            return dock;
        }
        dock.key_context("Ask")
            .track_focus(&self.ask_focus)
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| s.ask_key(e, window, cx)))
            .capture_any_mouse_down(cx.listener(|s, _, _, _| s.ask_dock.engaged = true))
    }

    /// What's asked, how far along it is, and the buttons to fold or skip it.
    fn ask_heading(&self, colors: Palette, ask: &Ask, page: usize, at: AskPage, folded: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let total = ask.pages().len();
        let several = total > 1;
        let (main, note) = asks(ask, at.question, several);
        let small = px(crate::theme::scaled_ui(12.));
        let title = ask.questions[at.question].title.clone().filter(|t| several && *t != main);
        let problem = self.waiting_ask().and_then(|(t, a)| self.ask_errors.get(&(t, a.id)).filter(|_| a.id == ask.id && !folded).cloned());
        let words = col()
            .gap(px(3.))
            .children(title.filter(|_| !folded).map(|t| div().text_size(small).text_color(rgb(colors.muted)).child(t)))
            .child(
                div()
                    .text_size(px(crate::theme::scaled_ui(13.)))
                    .font_weight(FontWeight::MEDIUM)
                    .line_height(relative(1.4))
                    .when(folded, |s| s.line_clamp(2))
                    .child(main),
            )
            .children(note.filter(|_| !folded).map(|n| div().text_size(small).line_height(relative(1.4)).text_color(rgb(colors.muted)).child(n)))
            .children(problem.map(|p| div().text_size(small).text_color(rgb(colors.red)).debug_selector(|| "ask-problem".into()).child(p)));
        let words = match self.waiting_ask().is_some_and(|(_, a)| a.id == ask.id) {
            true => self.ask_dock.slide("ask-turn-words", words, cx),
            false => words.into_any_element(),
        };
        let button = |id: &'static str, tip: &'static str| {
            row()
                .id(id)
                .debug_selector(move || id.into())
                .size(px(24.))
                .flex_shrink_0()
                .justify_center()
                .rounded(px(6.))
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)))
                .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
        };
        // The chevron points where the card goes, and turns as it does.
        let chevron = {
            let omega = std::f32::consts::TAU / FOLD;
            icon(IconName::ChevronDown)
                .with_spring("ask-chevron", SpringAnimation::new(SpringConfig::new(omega * omega, 2. * omega, 1.)).to(if folded { 1f32 } else { 0. }), |i, t: f32| {
                    i.rotate(gpui::radians(t * std::f32::consts::PI))
                })
        };
        let fold = button("ask-fold", if folded { "Show the question" } else { "Fold away to write a message" }).child(chevron).on_click(cx.listener(
            move |s, _, window, cx| {
                cx.stop_propagation();
                s.ask_fold(!folded, window, cx)
            },
        ));
        let width = self.ask_dock.motion.borrow().width.get();
        let compact = total > MOST_DASHES || (width > 0. && width < 300. + total as f32 * 22.);
        let progress = several.then(|| self.ask_progress(colors, page, total, compact, cx));
        let actions = row().flex_shrink_0().gap(px(4.)).children(progress).child(fold).child(
            button("ask-skip", "Skip the questions").child(icon(IconName::Close)).on_click(cx.listener(|s, _, window, cx| {
                cx.stop_propagation();
                s.ask_skip(window, cx)
            })),
        );
        let stacked = width > 0. && width < 320.;
        div()
            .id("ask-heading")
            .flex_shrink_0()
            .flex()
            .map(|s| if stacked { s.flex_col_reverse() } else { s.items_start() })
            .gap(px(12.))
            .pl(px(16.))
            .pr(px(8.))
            .py(px(8.))
            .cursor_pointer()
            .on_click(cx.listener(move |s, _, window, cx| s.ask_fold(!folded, window, cx)))
            .child(
                div()
                    .id("ask-words")
                    .flex_1()
                    .min_w_0()
                    .py(px(3.))
                    .max_h(px(crate::theme::scaled_ui(13.) * 14.))
                    .overflow_y_scroll()
                    .child(words),
            )
            .child(actions)
    }

    /// A dash for each question to go to, or where there are too many, a count to step.
    fn ask_progress(&self, colors: Palette, page: usize, total: usize, compact: bool, cx: &mut Context<Self>) -> Div {
        if compact {
            let step = |id: &'static str, glyph: IconName, to: Option<usize>| {
                row()
                    .id(id)
                    .debug_selector(move || id.into())
                    .size(px(20.))
                    .justify_center()
                    .rounded(px(4.))
                    .text_color(rgb(if to.is_some() { colors.muted } else { colors.quiet }))
                    .child(icon(glyph).size(px(12.)))
                    .on_click(cx.listener(move |s, _, window, cx| {
                        cx.stop_propagation();
                        if let Some(to) = to {
                            s.ask_go(to, window, cx)
                        }
                    }))
                    .when(to.is_some(), |s| s.cursor_pointer().hover(|s| s.bg(rgb(colors.hover))))
            };
            return row()
                .h(px(24.))
                .child(step("ask-previous", IconName::ChevronLeft, page.checked_sub(1)))
                .child(
                    row()
                        .min_w(px(12. + 14. * total.to_string().len() as f32))
                        .justify_center()
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .text_color(rgb(colors.muted))
                        .child(format!("{} / {total}", page + 1)),
                )
                .child(step("ask-following", IconName::ChevronRight, Some(page + 1).filter(|p| *p < total)));
        }
        row().h(px(24.)).gap(px(2.)).children((0..total).map(|n| {
            let color = if n == page {
                colors.muted
            } else if self.ask_answered(n, cx) {
                colors.blue
            } else {
                colors.quiet
            };
            let open = n != page && color == colors.quiet;
            row()
                .id(("ask-dash", n))
                .debug_selector(move || format!("ask-dash-{n}"))
                .size(px(20.))
                .justify_center()
                .cursor_pointer()
                .group("ask-dash")
                .child(div().w(px(14.)).h(px(2.)).rounded(px(1.)).bg(rgb(color)).when(open, |s| s.opacity(0.5)).group_hover("ask-dash", |s| s.opacity(1.).bg(rgb(colors.text))))
                .on_click(cx.listener(move |s, _, window, cx| {
                    cx.stop_propagation();
                    s.ask_go(n, window, cx)
                }))
        }))
    }

    /// One choice: a fill under the pointer or the keys, a stronger one once picked.
    #[allow(clippy::too_many_arguments)]
    fn ask_choice(&self, colors: Palette, n: usize, name: String, about: Option<String>, multi: bool, on: bool, live: bool, here: bool, joins: (bool, bool), cx: &mut Context<Self>) -> Stateful<Div> {
        let moved = live && self.ask_dock.touched.contains(&n) && !self.ask_dock.by_key;
        // Fades between picked and not after a click, and is just there otherwise.
        let faded = move |el: Div, id: &'static str| match (moved, on) {
            (true, _) => Some(
                el.with_animation((id, n * 2 + usize::from(on)), Animation::new(FEEDBACK).with_easing(gpui::ease_in_out), move |el, t| {
                    el.opacity(if on { t } else { 1. - t })
                })
                .into_any_element(),
            ),
            (false, true) => Some(el.into_any_element()),
            (false, false) => None,
        };
        let corner = |joined: bool| px(if joined { 0. } else { 6. });
        let round = |s: Div| s.rounded_t(corner(joins.0)).rounded_b(corner(joins.1));
        let line = px(crate::theme::scaled_ui(20.));
        let key = |on: bool| {
            row()
                .size(px(18.))
                .justify_center()
                .rounded(px(4.))
                .text_size(px(crate::theme::scaled_ui(11.)))
                .map(|s| if on { s.bg(rgb(colors.blue)).text_color(rgb(colors.primary_text)) } else { s.bg(rgb(colors.popover_hover)).text_color(rgb(colors.muted)) })
                .child((n + 1).to_string())
        };
        div()
            .id(("ask-choice", n))
            .debug_selector(move || format!("ask-choice-{n}"))
            .relative()
            .flex_shrink_0()
            .flex()
            .items_start()
            .gap(px(10.))
            .min_h(px(34.))
            .px(px(10.))
            .py(px(7.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(here, |s| s.bg(rgb(colors.popover_hover).opacity(0.6)))
            .children(faded(round(div().absolute().inset_0().bg(rgb(colors.popover_hover))), "ask-pick"))
            .when(multi, |s| {
                s.child(row().relative().h(line).child(mark(colors, true, false)).children(faded(div().absolute().left_0().top(px((f32::from(line) - 13.) / 2.)).child(mark(colors, true, true)), "ask-mark")))
            })
            .child(
                col()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_size(px(crate::theme::scaled_ui(13.))).line_height(line).child(name))
                    .children(about.map(|d| {
                        div().text_size(px(crate::theme::scaled_ui(12.))).line_height(px(crate::theme::scaled_ui(16.))).text_color(rgb(colors.muted)).child(d)
                    })),
            )
            .when(n < 9, |s| s.child(row().relative().h(line).child(key(false)).children(faded(div().absolute().left_0().top(px((f32::from(line) - 18.) / 2.)).child(key(true)), "ask-key"))))
            .on_hover(cx.listener(move |s, inside: &bool, window, cx| {
                if *inside
                    && s.ask_dock.confirming.is_none()
                    && !s.ask_input_focused(window, cx)
                    && let Some((thread, id, page, _)) = s.ask_position()
                {
                    s.ask_cursor = Some((thread, id, page, n));
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |s, _, window, cx| s.ask_choose(n, false, window, cx)))
    }
}

/// The dock keeps to the transcript's column.
fn dock_column() -> Div {
    col().w_full().max_w(px(COLUMN)).mx_auto().px(px(12.)).pt(px(4.))
}

fn dock_card(colors: Palette) -> Div {
    col()
        .w_full()
        .rounded(px(12.))
        .border_1()
        .border_color(rgb(colors.popover_border))
        .bg(rgb(if colors.dark { colors.panel } else { 0xffffff }))
        .shadow_sm()
}
