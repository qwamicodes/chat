//! (chat) Line commands for the code editor: move lines up and down, copy
//! them up and down, and toggle comments. Each is one replacement, so one undo
//! takes it back.
use std::ops::Range;

use gpui::{Context, Window};

use crate::{
    RopeExt,
    input::{
        CopyLineDown, CopyLineUp, InputState, MoveLineDown, MoveLineUp, ToggleComment,
        cursor::Selection, mode::InputMode,
    },
};

/// How a language comments a line: what goes before it, and after it for
/// languages that only have block comments.
fn comment_style(language: &str) -> Option<(&'static str, Option<&'static str>)> {
    Some(match language {
        "rust" | "rs" | "c" | "h" | "cc" | "cpp" | "c++" | "cxx" | "hh" | "hpp" | "hxx" | "cs"
        | "csharp" | "go" | "golang" | "java" | "javascript" | "javascriptreact" | "js" | "jsx"
        | "mjs" | "cjs" | "typescript" | "typescriptreact" | "ts" | "tsx" | "mts" | "cts"
        | "jsonc" | "swift" | "scala" | "sc" | "zig" | "proto" | "protobuf" | "prisma" | "m"
        | "mm" | "objective-c" | "scss" | "less" | "hcl" | "terraform" | "tf" => ("//", None),
        "python" | "py" | "pyi" | "ruby" | "rb" | "rake" | "gemspec" | "bash" | "sh" | "shell"
        | "zsh" | "console" | "toml" | "yaml" | "yml" | "make" | "makefile" | "mk"
        | "gnumakefile" | "cmake" | "elixir" | "ex" | "exs" | "graphql" | "gql"
        | "terraform-vars" | "tfvars" => ("#", None),
        "sql" => ("--", None),
        "css" => ("/*", Some("*/")),
        "html" | "htm" | "markdown" | "md" | "mdx" | "ejs" | "erb" => ("<!--", Some("-->")),
        _ => return None,
    })
}

/// A change within one line: at byte `col`, `removed` bytes give way to `inserted`.
#[derive(Clone, Copy)]
struct Edit {
    col: usize,
    removed: usize,
    inserted: usize,
}

impl InputState {
    /// The rows the selection covers. A selection ending at the very start of
    /// a line doesn't take that line in.
    fn selected_rows(&self) -> (usize, usize) {
        let range = self.selected_range;
        let start = self.text.offset_to_point(range.start.min(range.end));
        let end = self.text.offset_to_point(range.start.max(range.end));
        let last = if end.row > start.row && end.column == 0 { end.row - 1 } else { end.row };
        (start.row, last)
    }

    fn rows_range(&self, first: usize, last: usize) -> Range<usize> {
        self.text.line_start_offset(first)..self.text.line_start_offset(last) + self.text.line_len(last)
    }

    /// Put `new_text` over `range` as one change and select `selection`.
    fn replace_lines(
        &mut self,
        range: Range<usize>,
        new_text: &str,
        selection: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reversed = self.selection_reversed;
        self.replace_text_in_range_silent(Some(self.range_to_utf16(&range)), new_text, window, cx);
        let len = self.text.len();
        self.selected_range = Selection::new(selection.start.min(len), selection.end.min(len));
        self.selection_reversed = reversed;
        self.update_preferred_column();
        self.scroll_to(self.cursor(), None, cx);
        cx.notify();
    }

    fn line_commands_apply(&self) -> bool {
        self.mode.is_code_editor() && self.mode.is_multi_line() && !self.disabled
    }

    pub(super) fn move_line_up(&mut self, _: &MoveLineUp, window: &mut Window, cx: &mut Context<Self>) {
        if !self.line_commands_apply() {
            return cx.propagate();
        }
        let (first, last) = self.selected_rows();
        if first == 0 {
            return;
        }
        let block = self.text.slice_lines(first..last + 1).to_string();
        let above = self.text.slice_line(first - 1).to_string();
        let shift = above.len() + 1;
        let range = self.rows_range(first - 1, last);
        let selection = self.selected_range.start - shift..self.selected_range.end - shift;
        self.replace_lines(range, &format!("{block}\n{above}"), selection, window, cx);
    }

    pub(super) fn move_line_down(&mut self, _: &MoveLineDown, window: &mut Window, cx: &mut Context<Self>) {
        if !self.line_commands_apply() {
            return cx.propagate();
        }
        let (first, last) = self.selected_rows();
        if last + 1 >= self.text.lines_len() {
            return;
        }
        let block = self.text.slice_lines(first..last + 1).to_string();
        let below = self.text.slice_line(last + 1).to_string();
        let shift = below.len() + 1;
        let range = self.rows_range(first, last + 1);
        let selection = self.selected_range.start + shift..self.selected_range.end + shift;
        self.replace_lines(range, &format!("{below}\n{block}"), selection, window, cx);
    }

    pub(super) fn copy_line_up(&mut self, _: &CopyLineUp, window: &mut Window, cx: &mut Context<Self>) {
        if !self.line_commands_apply() {
            return cx.propagate();
        }
        let (first, last) = self.selected_rows();
        let block = self.text.slice_lines(first..last + 1).to_string();
        let at = self.text.line_start_offset(first);
        // The selection stays on the copy above, which is where the lines were.
        let selection = self.selected_range.start..self.selected_range.end;
        self.replace_lines(at..at, &format!("{block}\n"), selection, window, cx);
    }

    pub(super) fn copy_line_down(&mut self, _: &CopyLineDown, window: &mut Window, cx: &mut Context<Self>) {
        if !self.line_commands_apply() {
            return cx.propagate();
        }
        let (first, last) = self.selected_rows();
        let block = self.text.slice_lines(first..last + 1).to_string();
        let at = self.rows_range(first, last).end;
        let shift = block.len() + 1;
        let selection = self.selected_range.start + shift..self.selected_range.end + shift;
        self.replace_lines(at..at, &format!("\n{block}"), selection, window, cx);
    }

    pub(super) fn toggle_comment(&mut self, _: &ToggleComment, window: &mut Window, cx: &mut Context<Self>) {
        if !self.line_commands_apply() {
            return cx.propagate();
        }
        let InputMode::CodeEditor { language, .. } = &self.mode else { return };
        let Some((open, close)) = comment_style(language) else { return };
        let (first, last) = self.selected_rows();
        let lines: Vec<String> = (first..=last).map(|row| self.text.slice_line(row).to_string()).collect();
        // A line's text without its `\r`, and where its indentation ends.
        let body = |line: &str| line.strip_suffix('\r').unwrap_or(line).len();
        let indent = |line: &str| line.len() - line.trim_start().len();
        let filled: Vec<bool> = lines.iter().map(|l| !l.trim().is_empty()).collect();
        if !filled.contains(&true) {
            return;
        }
        let commented = lines.iter().zip(&filled).filter(|(_, f)| **f).all(|(l, _)| {
            let text = l[..body(l)].trim();
            text.starts_with(open) && close.is_none_or(|c| text.ends_with(c))
        });
        let min_indent = lines.iter().zip(&filled).filter(|(_, f)| **f).map(|(l, _)| indent(l)).min().unwrap_or(0);

        // Each line's edits, left to right, and its new text.
        let mut edits: Vec<Vec<Edit>> = Vec::with_capacity(lines.len());
        let mut out: Vec<String> = Vec::with_capacity(lines.len());
        for (line, filled) in lines.iter().zip(filled) {
            if !filled {
                edits.push(Vec::new());
                out.push(line.clone());
                continue;
            }
            let end = body(line);
            let (text, cr) = line.split_at(end);
            let mut line_edits = Vec::new();
            let new_text = if commented {
                let start = indent(text);
                let mut removed = open.len();
                if text[start + removed..].starts_with(' ') {
                    removed += 1;
                }
                line_edits.push(Edit { col: start, removed, inserted: 0 });
                let mut rest = text[start + removed..].to_string();
                if let Some(c) = close {
                    let trimmed = rest.trim_end().len();
                    let mut cut = trimmed.saturating_sub(c.len());
                    if rest[..cut].ends_with(' ') {
                        cut -= 1;
                    }
                    line_edits.push(Edit { col: start + removed + cut, removed: rest.len() - cut, inserted: 0 });
                    rest.truncate(cut);
                }
                format!("{}{rest}", &text[..start])
            } else {
                let opening = format!("{open} ");
                line_edits.push(Edit { col: min_indent, removed: 0, inserted: opening.len() });
                let mut new_text = format!("{}{opening}{}", &text[..min_indent], &text[min_indent..]);
                if let Some(c) = close {
                    let closing = format!(" {c}");
                    line_edits.push(Edit { col: text.len(), removed: 0, inserted: closing.len() });
                    new_text.push_str(&closing);
                }
                new_text
            };
            edits.push(line_edits);
            out.push(format!("{new_text}{cr}"));
        }

        let range = self.rows_range(first, last);
        let deltas: Vec<isize> =
            edits.iter().map(|e| e.iter().map(|e| e.inserted as isize - e.removed as isize).sum()).collect();
        // Where an offset ends up once the edits are made.
        let map = |offset: usize| -> usize {
            let point = self.text.offset_to_point(offset);
            if point.row < first {
                return offset;
            }
            if point.row > last {
                return (offset as isize + deltas.iter().sum::<isize>()) as usize;
            }
            let i = point.row - first;
            let before: isize = deltas[..i].iter().sum();
            let mut col = point.column as isize;
            let mut shift = 0isize;
            for e in &edits[i] {
                let (at, removed) = (e.col as isize, e.removed as isize);
                if col < at {
                    break;
                }
                if col < at + removed {
                    col = at;
                } else {
                    shift += e.inserted as isize - removed;
                }
            }
            (self.text.line_start_offset(point.row) as isize + before + col + shift).max(0) as usize
        };
        let selection = map(self.selected_range.start)..map(self.selected_range.end);
        self.replace_lines(range, &out.join("\n"), selection, window, cx);
    }
}
