//! The thread's plan in a tab of its own: every step in full with its
//! status, what the agent said when it made the plan, and explanations of
//! the plan or one step (what it does, which files, how the result will
//! look) from a helper agent of their own, shown here, not in the chat.
use super::ui::*;
use super::*;
use crate::{
    agent::Step,
    icons::Glyph,
    model::Block,
};
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
};

/// What a helper agent made of the plan or a step: being worked out, the
/// answer, or why there isn't one.
pub(super) enum Explained {
    Working(#[allow(dead_code)] Task<()>),
    Done(String),
    Failed(String),
}

/// An explanation's key: the thread, and the step's text (none for the plan).
pub(super) type ExplainKey = (usize, Option<String>);

fn explain_prompt(digest: &str, plan: &[(Step, String)], step: Option<(usize, &str)>) -> String {
    let steps: String = plan
        .iter()
        .enumerate()
        .map(|(i, (s, t))| {
            let mark = match s {
                Step::Done => "done",
                Step::Doing => "in progress",
                Step::Todo => "to do",
            };
            format!("{}. [{mark}] {t}\n", i + 1)
        })
        .collect();
    let ask = match step {
        Some((n, text)) => format!(
            "Explain step {n} of the plan, \u{201c}{text}\u{201d}: what it will do and why, which files or parts of the code it \
touches, how it fits with the other steps, and what the result will look like once it's done."
        ),
        None => "Explain the plan: what it's about and why, what each step will do and which files or parts of the code it \
touches, and what the result will look like once it's all done."
            .to_string(),
    };
    format!(
        "A developer is working with a coding agent in this project, and the agent made the plan below. You're helping \
the developer understand it; you are not the one carrying it out. Read files in the project if it helps you be specific, \
but don't change anything and don't run commands that change anything.\n\n{ask}\n\nAnswer in Markdown with short \
sections: **What it does**, **Files**, **Result**. Be concrete and brief.\n\n<plan>\n{steps}</plan>\n\n\
<conversation>\n{digest}\n</conversation>"
    )
}

impl Workspace {
    /// Have a helper agent of the thread's kind explain its plan, or one step
    /// (1-based), with the conversation so far for context. The answer shows
    /// in the Plan tab; the thread itself isn't touched.
    fn explain_plan(&mut self, step: Option<(usize, String)>, cx: &mut Context<Self>) {
        let Some(t) = self.current_thread() else { return };
        let (id, agent) = (t.id, t.agent);
        let Some(spec) = self.settings.agents.get(agent).cloned() else { return };
        let name = spec.name.clone();
        let Some(dir) = self.thread_checkout(self.project, t).or_else(|| Some(Settings::scratch())) else { return };
        let digest = crate::model::brief(&t.blocks, &t.plan, &name, "a helper explaining the plan");
        let prompt = explain_prompt(&digest, &t.plan, step.as_ref().map(|(n, text)| (*n, text.as_str())));
        let key: ExplainKey = (id, step.map(|(_, text)| text));
        let task = cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                let reply = cx.background_executor().spawn(crate::agent::ask_once(spec, dir, prompt, Vec::new())).await;
                let _ = this.update(cx, |s, cx| {
                    s.plan_explains.insert(
                        key,
                        match reply {
                            Ok(text) if !text.trim().is_empty() => Explained::Done(text.trim().to_string()),
                            Ok(_) => Explained::Failed("The helper didn't say anything.".into()),
                            Err(error) => Explained::Failed(error),
                        },
                    );
                    cx.notify();
                });
            }
        });
        // A new ask replaces an answer, or one still being worked out.
        self.plan_explains.insert(key, Explained::Working(task));
        cx.notify();
    }

    /// An explanation under the plan or a step: working, the answer, or why not.
    fn explanation(&self, colors: Palette, key: &ExplainKey, step: Option<(usize, String)>, cx: &mut Context<Self>) -> Option<Div> {
        let explained = self.plan_explains.get(key)?;
        let id = SharedString::from(format!("explain-{}-{}", key.0, key.1.as_deref().unwrap_or("")));
        let close = {
            let key = key.clone();
            Button::new(SharedString::from(format!("{id}-close")))
                .xsmall()
                .ghost()
                .icon(IconName::Close)
                .tooltip("Close this explanation")
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.plan_explains.remove(&key);
                    cx.notify();
                }))
        };
        let again = Button::new(SharedString::from(format!("{id}-again")))
            .xsmall()
            .ghost()
            .label("Ask again")
            .on_click(cx.listener(move |s, _, _, cx| s.explain_plan(step.clone(), cx)));
        let body = match explained {
            Explained::Working(_) => row()
                .gap_2()
                .child(spinner(colors))
                .child(label(colors, "Explaining… a helper agent is reading the plan and the code."))
                .into_any_element(),
            Explained::Done(text) => md::render(id.clone(), text, md::Breaks::Soft, colors, crate::theme::mono(), px(crate::theme::mono_size()), None, None),
            Explained::Failed(error) => label(colors, format!("Couldn't explain it: {error}")).into_any_element(),
        };
        let working = matches!(explained, Explained::Working(_));
        Some(
            col()
                .mx_4()
                .my_2()
                .p_3()
                .gap_2()
                .rounded(px(8.))
                .border_1()
                .border_color(rgb(colors.border))
                .bg(rgb(colors.panel))
                .child(
                    row()
                        .gap_2()
                        .child(icon(Glyph::Sparkle).size(px(13.)).text_color(rgb(colors.blue)))
                        .child(div().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.muted)).child("Explanation"))
                        .child(div().flex_1())
                        .when(!working, |s| s.child(again))
                        .child(close),
                )
                .child(body),
        )
    }

    pub(super) fn plan_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(thread) = self.current_thread() else {
            return empty(colors, Glyph::CircleDashed, "No thread", "Pick a thread to see its plan.").into_any_element();
        };
        if thread.plan.is_empty() {
            return empty(colors, Glyph::CircleDashed, "No plan yet", "Ask the agent to make a plan; its steps show here.").into_any_element();
        }
        let total = thread.plan.len();
        let done = thread.plan.iter().filter(|(step, _)| *step == Step::Done).count();
        let busy = thread.state.busy();

        let mut steps = col().py_1();
        for (i, (step, text)) in thread.plan.iter().enumerate() {
            let n = i + 1;
            let mark = match step {
                Step::Done => icon(IconName::CircleCheck).size(px(14.)).text_color(rgb(colors.green)).into_any_element(),
                Step::Doing if busy => spinner(colors).into_any_element(),
                Step::Doing => icon(Glyph::CircleDashed).size(px(14.)).text_color(rgb(colors.blue)).into_any_element(),
                Step::Todo => icon(Glyph::CircleDashed).size(px(14.)).text_color(rgb(colors.quiet)).into_any_element(),
            };
            let status = match step {
                Step::Done => ("Done", colors.green),
                Step::Doing => ("In progress", colors.blue),
                Step::Todo => ("To do", colors.quiet),
            };
            let key: ExplainKey = (thread.id, Some(text.clone()));
            let working = matches!(self.plan_explains.get(&key), Some(Explained::Working(_)));
            let ask = {
                let text = text.clone();
                Button::new(("plan-explain-step", i))
                    .xsmall()
                    .ghost()
                    .label("Explain")
                    .tooltip("A helper agent explains what this step does, which files it touches and how the result will look")
                    .disabled(working)
                    .on_click(cx.listener(move |s, _, _, cx| s.explain_plan(Some((n, text.clone())), cx)))
            };
            steps = steps.child(
                row()
                    .items_start()
                    .mx_2()
                    .px_2()
                    .py(px(8.))
                    .gap_3()
                    .rounded(px(6.))
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .child(div().w(px(18.)).flex_shrink_0().pt(px(2.)).text_color(rgb(colors.quiet)).text_size(px(crate::theme::scaled_ui(12.))).child(format!("{n}.")))
                    .child(div().flex_shrink_0().pt(px(2.)).child(mark))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().text_color(rgb(if *step == Step::Done { colors.muted } else { colors.text })).line_height(relative(1.45)).child(text.clone()))
                            .child(div().text_size(px(crate::theme::scaled_ui(11.5))).text_color(rgb(status.1)).child(status.0)),
                    )
                    .child(ask),
            );
            steps = steps.children(self.explanation(colors, &key, Some((n, text.clone())), cx));
        }

        // What the agent wrote in the turn it made or last changed the plan.
        let said: Vec<String> = thread
            .plan_turn
            .map(|start| {
                thread
                    .blocks
                    .iter()
                    .skip(start)
                    .take_while(|b| !matches!(b, Block::TurnEnded { .. }))
                    .filter_map(|b| match b {
                        Block::Text(t) if !t.trim().is_empty() => Some(t.trim().to_string()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let about = if said.is_empty() {
            label(colors, "The agent didn't say more about this plan when it made it. Use Explain plan to ask.").px_4().py_2().into_any_element()
        } else {
            div()
                .px_4()
                .py_2()
                .child(md::render(
                    SharedString::from(format!("plan-said-{}", thread.id)),
                    &said.join("\n\n"),
                    md::Breaks::Soft,
                    colors,
                    crate::theme::mono(),
                    px(crate::theme::mono_size()),
                    None,
                    None,
                ))
                .into_any_element()
        };
        let _ = window;

        col()
            .size_full()
            .child(
                row()
                    .h(px(40.))
                    .flex_shrink_0()
                    .px_4()
                    .gap_3()
                    .border_b_1()
                    .border_color(rgb(colors.row_border))
                    .child(icon(Glyph::CircleDashed).size(px(14.)).text_color(rgb(colors.muted)))
                    .child(div().font_weight(FontWeight::MEDIUM).child("Plan"))
                    .child(label(colors, format!("{done} of {total} done")))
                    .child(div().flex_1())
                    .child(
                        Button::new("plan-explain")
                            .small()
                            .label("Explain plan")
                            .tooltip("A helper agent explains what the plan is about, what each step will do and how the result will look")
                            .disabled(matches!(self.plan_explains.get(&(thread.id, None)), Some(Explained::Working(_))))
                            .on_click(cx.listener(|s, _, _, cx| s.explain_plan(None, cx))),
                    ),
            )
            .child(
                div()
                    .id("plan-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(self.explanation(colors, &(thread.id, None), None, cx))
                    .child(section(colors, "Steps", Some(total)))
                    .child(steps)
                    .child(section(colors, "What the agent said", None))
                    .child(about),
            )
            .into_any_element()
    }
}
