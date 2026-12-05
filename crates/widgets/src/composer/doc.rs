//! What the composer holds: text in which each chip is one object-replacement
//! character, and the chips in the order they appear. A chip is a single
//! character to everything that moves the caret or edits, so it can't be
//! entered or split.
use std::ops::Range;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

/// Stands for a chip in the text.
pub const OBJ: char = '\u{fffc}';
pub const OBJ_STR: &str = "\u{fffc}";
const OBJ_LEN: usize = OBJ.len_utf8();
/// Undo steps kept.
const HISTORY: usize = 200;
/// Typing within this long of the last keystroke undoes with it.
const COALESCE: Duration = Duration::from_millis(1000);

#[derive(Clone, Debug, PartialEq)]
pub struct Content<C> {
    pub text: String,
    pub chips: Vec<C>,
}

impl<C> Default for Content<C> {
    fn default() -> Self {
        Self { text: String::new(), chips: Vec::new() }
    }
}

impl<C: Clone> Content<C> {
    pub fn plain(text: &str) -> Self {
        Self { text: strip(text), chips: Vec::new() }
    }

    pub fn chip(chip: C) -> Self {
        Self { text: OBJ_STR.to_string(), chips: vec![chip] }
    }

    pub fn push_text(&mut self, text: &str) {
        self.text.push_str(&strip(text));
    }

    pub fn push_chip(&mut self, chip: C) {
        self.text.push(OBJ);
        self.chips.push(chip);
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The text with each chip written as `f` says.
    pub fn render(&self, mut f: impl FnMut(&C) -> String) -> String {
        let mut out = String::with_capacity(self.text.len());
        let mut chips = self.chips.iter();
        for piece in self.text.split_inclusive(OBJ) {
            match piece.strip_suffix(OBJ) {
                Some(before) => {
                    out.push_str(before);
                    if let Some(chip) = chips.next() {
                        out.push_str(&f(chip));
                    }
                }
                None => out.push_str(piece),
            }
        }
        out
    }

    /// What's in `range`, chips and all.
    pub fn slice(&self, range: Range<usize>) -> Self {
        let first = chips_before(&self.text, range.start);
        let count = self.text[range.clone()].matches(OBJ).count();
        Self { text: self.text[range].to_string(), chips: self.chips[first..first + count].to_vec() }
    }

    /// Leading and trailing whitespace off; chips are never whitespace.
    pub fn trimmed(&self) -> Self {
        let start = self.text.len() - self.text.trim_start().len();
        let end = self.text.trim_end().len().max(start);
        self.slice(start..end)
    }
}

/// Text from outside, with any stray object characters taken out.
pub fn strip(text: &str) -> String {
    text.replace(OBJ, "").replace("\r\n", "\n").replace('\r', "\n")
}

fn chips_before(text: &str, byte: usize) -> usize {
    text[..byte].matches(OBJ).count()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EditKind {
    /// Typing a character; runs of it undo together.
    Typing,
    /// Deleting a character at a time; runs of it undo together.
    Deleting,
    /// Anything else is its own step.
    Other,
}

#[derive(Clone)]
struct Snapshot<C> {
    content: Content<C>,
    selection: Range<usize>,
    reversed: bool,
}

/// The composer's content, selection and history.
pub struct Doc<C> {
    content: Content<C>,
    /// In bytes, on character boundaries; `start <= end`.
    selection: Range<usize>,
    /// The caret is at `start` rather than `end`.
    reversed: bool,
    /// Text the input method is composing.
    pub marked: Option<Range<usize>>,
    undo: Vec<Snapshot<C>>,
    redo: Vec<Snapshot<C>>,
    last_edit: Option<(EditKind, Instant, usize)>,
}

impl<C: Clone> Default for Doc<C> {
    fn default() -> Self {
        Self { content: Content::default(), selection: 0..0, reversed: false, marked: None, undo: Vec::new(), redo: Vec::new(), last_edit: None }
    }
}

impl<C: Clone> Doc<C> {
    pub fn text(&self) -> &str {
        &self.content.text
    }

    pub fn chips(&self) -> &[C] {
        &self.content.chips
    }

    pub fn content(&self) -> &Content<C> {
        &self.content
    }

    pub fn selection(&self) -> Range<usize> {
        self.selection.clone()
    }

    pub fn reversed(&self) -> bool {
        self.reversed
    }

    pub fn cursor(&self) -> usize {
        if self.reversed { self.selection.start } else { self.selection.end }
    }

    /// The end of the selection that doesn't move.
    pub fn anchor(&self) -> usize {
        if self.reversed { self.selection.end } else { self.selection.start }
    }

    /// Replace everything, forgetting the history.
    pub fn set(&mut self, content: Content<C>) {
        let end = content.text.len();
        self.content = content;
        self.selection = end..end;
        self.reversed = false;
        self.marked = None;
        self.undo.clear();
        self.redo.clear();
        self.last_edit = None;
    }

    fn clamp(&self, byte: usize) -> usize {
        let text = &self.content.text;
        let mut byte = byte.min(text.len());
        while !text.is_char_boundary(byte) {
            byte -= 1;
        }
        byte
    }

    pub fn select(&mut self, anchor: usize, head: usize) {
        let (anchor, head) = (self.clamp(anchor), self.clamp(head));
        self.reversed = head < anchor;
        self.selection = anchor.min(head)..anchor.max(head);
        self.last_edit = None;
    }

    pub fn move_to(&mut self, byte: usize) {
        self.select(byte, byte);
    }

    /// Move the caret, keeping the anchor where it is.
    pub fn select_to(&mut self, byte: usize) {
        self.select(self.anchor(), byte);
    }

    pub fn select_all(&mut self) {
        self.select(0, self.content.text.len());
    }

    fn snapshot(&self) -> Snapshot<C> {
        Snapshot { content: self.content.clone(), selection: self.selection.clone(), reversed: self.reversed }
    }

    fn restore(&mut self, s: Snapshot<C>) {
        self.content = s.content;
        self.selection = s.selection;
        self.reversed = s.reversed;
        self.marked = None;
        self.last_edit = None;
    }

    /// Put `with` in place of `range`, leaving the caret after it.
    pub fn replace(&mut self, range: Range<usize>, with: Content<C>, kind: EditKind) {
        let range = self.clamp(range.start)..self.clamp(range.end);
        let range = range.start.min(range.end)..range.start.max(range.end);
        // Typing on from where the last keystroke left off undoes with it.
        let continues = self.last_edit.is_some_and(|(k, at, end)| {
            k == kind && kind != EditKind::Other && at.elapsed() < COALESCE && (end == range.end || end == range.start)
        });
        // Each word typed is its own step, starting after the space before it.
        let breaks = kind == EditKind::Typing
            && with.text.chars().next().is_some_and(|c| !c.is_whitespace())
            && self.content.text[..range.start].chars().next_back().is_some_and(char::is_whitespace);
        // Finishing a composition: undo already returns to before it began.
        let composing = self.marked.is_some();
        if (!continues || breaks) && !composing {
            self.undo.push(self.snapshot());
            if self.undo.len() > HISTORY {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.splice(range.clone(), with);
        let caret = self.selection.end;
        self.last_edit = (kind != EditKind::Other).then(|| (kind, Instant::now(), if kind == EditKind::Deleting { range.start } else { caret }));
    }

    /// The edit itself, without history: the caret lands after what went in.
    fn splice(&mut self, range: Range<usize>, with: Content<C>) {
        let first = chips_before(&self.content.text, range.start);
        let removed = self.content.text[range.clone()].matches(OBJ).count();
        debug_assert_eq!(with.text.matches(OBJ).count(), with.chips.len());
        self.content.chips.splice(first..first + removed, with.chips);
        self.content.text.replace_range(range.clone(), &with.text);
        let caret = range.start + with.text.len();
        self.selection = caret..caret;
        self.reversed = false;
        self.marked = None;
    }

    /// Typed or pasted text in place of the selection.
    pub fn insert(&mut self, text: &str, kind: EditKind) {
        self.replace(self.selection(), Content::plain(text), kind);
    }

    /// The selection, or else what's between the caret and `to`, removed.
    pub fn delete_to(&mut self, to: usize) -> bool {
        let range = if self.selection.is_empty() { self.cursor().min(to)..self.cursor().max(to) } else { self.selection() };
        if range.is_empty() {
            return false;
        }
        self.replace(range, Content::default(), EditKind::Deleting);
        true
    }

    /// Text the input method is composing, in place of `range`, marked.
    pub fn compose(&mut self, range: Range<usize>, text: &str, selected: Option<Range<usize>>) {
        let text = strip(text);
        // Composition is one step: what was there before it is what undo returns to.
        if self.marked.is_none() {
            self.undo.push(self.snapshot());
            self.redo.clear();
        }
        let start = self.clamp(range.start.min(range.end));
        self.splice(start..self.clamp(range.end.max(range.start)), Content::plain(&text));
        self.marked = (!text.is_empty()).then(|| start..start + text.len());
        if let Some(sel) = selected {
            let a = self.clamp(start + sel.start);
            let b = self.clamp(start + sel.end);
            self.selection = a.min(b)..a.max(b);
        }
        self.last_edit = None;
    }

    pub fn undo(&mut self) -> bool {
        let Some(s) = self.undo.pop() else { return false };
        self.redo.push(self.snapshot());
        self.restore(s);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(s) = self.redo.pop() else { return false };
        self.undo.push(self.snapshot());
        self.restore(s);
        true
    }

    /// The grapheme boundary before `byte`.
    pub fn prev_char(&self, byte: usize) -> usize {
        let text = &self.content.text;
        text[..byte].grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
    }

    /// The grapheme boundary after `byte`.
    pub fn next_char(&self, byte: usize) -> usize {
        let text = &self.content.text;
        text[byte..].graphemes(true).next().map_or(text.len(), |g| byte + g.len())
    }

    /// Where the word before `byte` starts: past any spaces, then a run of one
    /// kind of character. A chip is a word to itself.
    pub fn prev_word(&self, byte: usize) -> usize {
        let text = &self.content.text[..byte];
        let mut chars = text.char_indices().rev().skip_while(|(_, c)| c.is_whitespace()).peekable();
        let Some(&(i, first)) = chars.peek() else { return 0 };
        if first == OBJ {
            return i;
        }
        let kind = class(first);
        let mut start = i;
        for (i, c) in chars {
            if class(c) != kind {
                break;
            }
            start = i;
        }
        start
    }

    /// Where the word after `byte` ends.
    pub fn next_word(&self, byte: usize) -> usize {
        let text = &self.content.text;
        let mut chars = text[byte..].char_indices().map(|(i, c)| (byte + i, c)).skip_while(|(_, c)| c.is_whitespace()).peekable();
        let Some(&(i, first)) = chars.peek() else { return text.len() };
        if first == OBJ {
            return i + OBJ_LEN;
        }
        let kind = class(first);
        let mut end = i;
        for (i, c) in chars {
            if class(c) != kind {
                break;
            }
            end = i + c.len_utf8();
        }
        end
    }

    /// The word, chip or run of spaces around `byte`, for a double click.
    pub fn word_around(&self, byte: usize) -> Range<usize> {
        let text = &self.content.text;
        let Some(c) = text[byte..].chars().next().or_else(|| text[..byte].chars().next_back()) else { return byte..byte };
        let at = if text[byte..].is_empty() { byte - c.len_utf8() } else { byte };
        if c == OBJ {
            return at..at + OBJ_LEN;
        }
        let kind = class(c);
        let start = text[..at].char_indices().rev().take_while(|(_, c)| *c != OBJ && class(*c) == kind).last().map_or(at, |(i, _)| i);
        let end = text[at..].char_indices().find(|(_, c)| *c == OBJ || class(*c) != kind).map_or(text.len(), |(i, _)| at + i);
        start..end
    }

    /// The line around `byte`, without its newline, for a triple click.
    pub fn line_around(&self, byte: usize) -> Range<usize> {
        let text = &self.content.text;
        let start = text[..byte].rfind('\n').map_or(0, |i| i + 1);
        let end = text[byte..].find('\n').map_or(text.len(), |i| byte + i);
        start..end
    }
}

#[derive(PartialEq, Eq)]
enum Class {
    Space,
    Word,
    Punct,
}

fn class(c: char) -> Class {
    if c.is_whitespace() {
        Class::Space
    } else if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punct
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str) -> Doc<&'static str> {
        let mut d = Doc::default();
        // `#` stands for a chip in these tests.
        let mut c = Content::default();
        let mut names = ["a", "b", "c", "d"].into_iter();
        for (i, part) in text.split('#').enumerate() {
            if i > 0 {
                c.push_chip(names.next().unwrap());
            }
            c.push_text(part);
        }
        d.set(c);
        d
    }

    #[test]
    fn chips_follow_edits() {
        let mut d = doc("x # y # z");
        assert_eq!(d.chips(), ["a", "b"]);
        // Delete the first chip by selecting over it.
        let first = d.text().find(OBJ).unwrap();
        d.select(first, first + OBJ_LEN);
        d.delete_to(first);
        assert_eq!(d.chips(), ["b"]);
        d.move_to(0);
        d.replace(0..0, Content::chip("new"), EditKind::Other);
        assert_eq!(d.chips(), ["new", "b"]);
        assert_eq!(d.content().render(|c| format!("[{c}]")), "[new]x  y [b] z");
    }

    #[test]
    fn a_chip_is_one_step() {
        let d = doc("ab#cd");
        let at = 2;
        assert_eq!(d.next_char(at), at + OBJ_LEN);
        assert_eq!(d.prev_char(at + OBJ_LEN), at);
        assert_eq!(d.prev_word(at + OBJ_LEN), at);
        assert_eq!(d.next_word(at), at + OBJ_LEN);
        assert_eq!(d.word_around(at), at..at + OBJ_LEN);
        assert_eq!(d.word_around(0), 0..2);
    }

    #[test]
    fn words() {
        let d = doc("foo.bar  baz");
        assert_eq!(d.prev_word(12), 9);
        assert_eq!(d.prev_word(9), 4);
        assert_eq!(d.next_word(0), 3);
        assert_eq!(d.next_word(3), 4);
        assert_eq!(d.next_word(7), 12);
    }

    #[test]
    fn typing_undoes_by_word() {
        let mut d = doc("");
        for c in "hi there".chars() {
            d.insert(&c.to_string(), EditKind::Typing);
        }
        assert_eq!(d.text(), "hi there");
        d.undo();
        assert_eq!(d.text(), "hi ");
        d.undo();
        assert_eq!(d.text(), "");
        d.redo();
        assert_eq!(d.text(), "hi ");
    }

    #[test]
    fn undo_brings_chips_back() {
        let mut d = doc("see #");
        d.select_all();
        d.delete_to(0);
        assert!(d.chips().is_empty());
        d.undo();
        assert_eq!(d.chips(), ["a"]);
    }

    #[test]
    fn pasted_text_cannot_forge_chips() {
        let mut d = doc("");
        d.insert("a\u{fffc}b\r\nc", EditKind::Other);
        assert_eq!(d.text(), "ab\nc");
        assert!(d.chips().is_empty());
    }

    #[test]
    fn slices_and_trims_keep_chips() {
        let d = doc("  one # two #  ");
        let t = d.content().trimmed();
        assert_eq!(t.chips, ["a", "b"]);
        assert!(t.text.starts_with("one") && t.text.ends_with(OBJ));
        let s = d.content().slice(d.text().find("two").unwrap()..d.text().len());
        assert_eq!(s.chips, ["b"]);
    }

    #[test]
    fn composition_replaces_itself() {
        let mut d = doc("");
        d.compose(0..0, "n", None);
        let marked = d.marked.clone().unwrap();
        d.compose(marked, "ni", None);
        assert_eq!(d.text(), "ni");
        let marked = d.marked.clone().unwrap();
        d.replace(marked, Content::plain("你"), EditKind::Other);
        assert_eq!(d.text(), "你");
        assert!(d.marked.is_none());
        d.undo();
        assert_eq!(d.text(), "");
    }
}
