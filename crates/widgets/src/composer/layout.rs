//! Where everything in the composer goes: text broken into rows that fit the
//! width, with chips laid out among the words as boxes of their own width.
//! Measuring is passed in, so this is the same with or without a window.
use super::doc::OBJ;
use gpui::{Pixels, px};
use std::ops::Range;

/// A run of text or a chip, on one row.
#[derive(Clone, Debug)]
pub struct Fragment {
    pub range: Range<usize>,
    /// From the row's left edge.
    pub x: Pixels,
    pub width: Pixels,
    /// For a chip, its index among the chips.
    pub chip: Option<usize>,
    /// For text, the x of each character boundary from `range.start` to
    /// `range.end`, from the fragment's left edge.
    pub xs: Vec<(usize, Pixels)>,
}

#[derive(Clone, Debug)]
pub struct Row {
    /// Without the newline that ends a line.
    pub range: Range<usize>,
    pub fragments: Vec<Fragment>,
    pub width: Pixels,
    /// It ends where the text wrapped, not at a newline or the end.
    pub soft: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub rows: Vec<Row>,
    pub line_height: Pixels,
}

/// A word with the spaces after it, or a chip: the pieces rows are made of.
enum Item {
    Text { range: Range<usize>, xs: Vec<(usize, Pixels)>, visible: Pixels },
    Chip { byte: usize, index: usize, width: Pixels },
}

/// Lay out `text` in rows no wider than `wrap` (where they can be).
/// `measure` gives the x of each character boundary of a run of text, one
/// more than it has characters; `chip` the width of a chip by its index.
pub fn layout(
    text: &str,
    wrap: Option<Pixels>,
    line_height: Pixels,
    measure: &mut dyn FnMut(&str) -> Vec<Pixels>,
    chip: &mut dyn FnMut(usize) -> Pixels,
) -> Layout {
    let mut rows = Vec::new();
    let mut chips = 0;
    let mut start = 0;
    for line in text.split('\n') {
        let items = items(text, start..start + line.len(), &mut chips, measure, chip);
        place(start..start + line.len(), items, wrap, &mut rows);
        start += line.len() + 1;
    }
    Layout { rows, line_height }
}

fn items(
    text: &str,
    line: Range<usize>,
    chips: &mut usize,
    measure: &mut dyn FnMut(&str) -> Vec<Pixels>,
    chip: &mut dyn FnMut(usize) -> Pixels,
) -> Vec<Item> {
    let mut items = Vec::new();
    let mut run = line.start;
    let mut flush = |run: Range<usize>, items: &mut Vec<Item>| {
        if run.is_empty() {
            return;
        }
        let s = &text[run.clone()];
        let xs = measure(s);
        let bounds: Vec<usize> = s.char_indices().map(|(i, _)| run.start + i).chain([run.end]).collect();
        debug_assert_eq!(xs.len(), bounds.len());
        // Words with their trailing spaces.
        let mut word = 0;
        let mut seen_space = false;
        let chars: Vec<char> = s.chars().collect();
        for (k, c) in chars.iter().enumerate() {
            let space = c.is_whitespace();
            if !space && seen_space {
                items.push(word_item(&bounds, &xs, &chars, word, k));
                word = k;
                seen_space = false;
            }
            seen_space |= space;
        }
        items.push(word_item(&bounds, &xs, &chars, word, chars.len()));
    };
    for (i, c) in text[line.clone()].char_indices() {
        if c == OBJ {
            let at = line.start + i;
            flush(run..at, &mut items);
            items.push(Item::Chip { byte: at, index: *chips, width: chip(*chips) });
            *chips += 1;
            run = at + OBJ.len_utf8();
        }
    }
    flush(run..line.end, &mut items);
    items
}

fn word_item(bounds: &[usize], xs: &[Pixels], chars: &[char], from: usize, to: usize) -> Item {
    let left = xs[from];
    let visible_end = (from..to).rev().find(|&k| !chars[k].is_whitespace()).map_or(from, |k| k + 1);
    Item::Text {
        range: bounds[from]..bounds[to],
        xs: (from..=to).map(|k| (bounds[k], xs[k] - left)).collect(),
        visible: xs[visible_end] - left,
    }
}

fn place(line: Range<usize>, items: Vec<Item>, wrap: Option<Pixels>, rows: &mut Vec<Row>) {
    let wrap = wrap.unwrap_or(Pixels::MAX);
    let mut row = Row { range: line.start..line.start, fragments: Vec::new(), width: px(0.), soft: false };
    let mut x = px(0.);
    let push_row = |row: &mut Row, x: &mut Pixels, next: usize, rows: &mut Vec<Row>| {
        let done = std::mem::replace(row, Row { range: next..next, fragments: Vec::new(), width: px(0.), soft: false });
        rows.push(Row { soft: true, ..done });
        *x = px(0.);
    };
    for item in items {
        match item {
            Item::Chip { byte, index, width } => {
                if x > px(0.) && x + width > wrap {
                    push_row(&mut row, &mut x, byte, rows);
                }
                row.fragments.push(Fragment { range: byte..byte + OBJ.len_utf8(), x, width, chip: Some(index), xs: Vec::new() });
                x += width;
                row.range.end = byte + OBJ.len_utf8();
                row.width = x;
            }
            Item::Text { range, xs, visible } => {
                if x > px(0.) && x + visible > wrap {
                    push_row(&mut row, &mut x, range.start, rows);
                }
                if visible <= wrap - x {
                    add_text(&mut row, &mut x, xs);
                    continue;
                }
                // Longer than a row: break it between characters.
                let mut from = 0;
                while from < xs.len() - 1 {
                    let left = xs[from].1;
                    let mut to = from + 1;
                    while to + 1 < xs.len() && xs[to + 1].1 - left <= wrap - x {
                        to += 1;
                    }
                    add_text(&mut row, &mut x, xs[from..=to].iter().map(|(b, p)| (*b, *p - left)).collect());
                    from = to;
                    if from < xs.len() - 1 {
                        push_row(&mut row, &mut x, xs[from].0, rows);
                    }
                }
            }
        }
    }
    row.range.end = line.end;
    rows.push(row);
}

fn add_text(row: &mut Row, x: &mut Pixels, xs: Vec<(usize, Pixels)>) {
    let (start, end) = (xs[0].0, xs[xs.len() - 1].0);
    let width = xs[xs.len() - 1].1;
    match row.fragments.last_mut() {
        // Words of one run sit together as one piece of text.
        Some(last) if last.chip.is_none() && last.range.end == start => {
            let shift = last.width;
            last.xs.extend(xs.into_iter().skip(1).map(|(b, p)| (b, p + shift)));
            last.range.end = end;
            last.width += width;
        }
        _ => row.fragments.push(Fragment { range: start..end, x: *x, width, chip: None, xs }),
    }
    *x += width;
    row.range.end = end;
    row.width = *x;
}

impl Fragment {
    fn x_of(&self, byte: usize) -> Option<Pixels> {
        if !(self.range.start..=self.range.end).contains(&byte) {
            return None;
        }
        Some(match self.chip {
            Some(_) => self.x + if byte == self.range.start { px(0.) } else { self.width },
            None => self.x + self.xs.iter().find(|(b, _)| *b >= byte).map_or(self.width, |(_, x)| *x),
        })
    }

    fn closest(&self, x: Pixels) -> usize {
        let x = x - self.x;
        match self.chip {
            Some(_) => if x < self.width / 2. { self.range.start } else { self.range.end },
            None => {
                let mut best = (self.range.start, Pixels::MAX);
                for (b, p) in &self.xs {
                    let d = (*p - x).abs();
                    if d < best.1 {
                        best = (*b, d);
                    }
                }
                best.0
            }
        }
    }
}

impl Layout {
    pub fn height(&self) -> Pixels {
        self.line_height * self.rows.len().max(1) as f32
    }

    /// The row the caret shows on at `byte`: at a wrap, the one after it.
    pub fn row_of(&self, byte: usize) -> usize {
        let last = self.rows.len().saturating_sub(1);
        self.rows
            .iter()
            .position(|r| byte < r.range.end || (byte == r.range.end && !r.soft))
            .unwrap_or(last)
    }

    pub fn x_of(&self, row: usize, byte: usize) -> Pixels {
        let Some(r) = self.rows.get(row) else { return px(0.) };
        r.fragments.iter().find_map(|f| f.x_of(byte)).unwrap_or(if byte <= r.range.start { px(0.) } else { r.width })
    }

    /// Where the caret at `byte` is drawn: its row's top-left, from the text's.
    pub fn point_of(&self, byte: usize) -> (Pixels, Pixels) {
        let row = self.row_of(byte);
        (self.x_of(row, byte), self.line_height * row as f32)
    }

    /// The character boundary nearest `x` on `row`.
    pub fn offset_in_row(&self, row: usize, x: Pixels, text: &str) -> usize {
        let Some(r) = self.rows.get(row) else { return text.len() };
        if r.fragments.is_empty() {
            return r.range.start;
        }
        if x >= r.width {
            // Past the end of a wrapped row: before its last space, or the
            // caret would show at the start of the next row.
            if r.soft && text[r.range.clone()].ends_with(char::is_whitespace) {
                let last = text[r.range.clone()].chars().next_back().map_or(0, char::len_utf8);
                return r.range.end - last;
            }
            return r.range.end;
        }
        let f = r.fragments.iter().find(|f| x < f.x + f.width).unwrap_or(&r.fragments[r.fragments.len() - 1]);
        f.closest(x)
    }

    /// The character boundary nearest a point, from the text's top-left.
    pub fn offset_at(&self, x: Pixels, y: Pixels, text: &str) -> usize {
        if y < px(0.) {
            return 0;
        }
        let row = (y / self.line_height).floor() as usize;
        if row >= self.rows.len() {
            return text.len();
        }
        self.offset_in_row(row, x, text)
    }

    /// Rectangles covering `range`, one per row: (row, left, right).
    pub fn rects(&self, range: Range<usize>, newline: Pixels) -> Vec<(usize, Pixels, Pixels)> {
        let mut out = Vec::new();
        for (i, r) in self.rows.iter().enumerate() {
            if range.end < r.range.start || range.start > r.range.end || (range.start == r.range.end && r.soft) {
                continue;
            }
            let from = range.start.max(r.range.start);
            let to = range.end.min(r.range.end);
            let left = self.x_of(i, from);
            let mut right = if to == r.range.end { r.width } else { self.x_of(i, to) };
            // Running on to the next line: show the newline as selected.
            if range.end > r.range.end && !r.soft {
                right += newline;
            }
            if right > left {
                out.push((i, left, right));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character 10px wide; every chip 30px.
    fn lay(text: &str, wrap: f32) -> Layout {
        let text = text.replace('#', "\u{fffc}");
        layout(&text, Some(px(wrap)), px(20.), &mut |s| (0..=s.chars().count()).map(|i| px(i as f32 * 10.)).collect(), &mut |_| px(30.))
    }

    fn rows(text: &str, wrap: f32) -> Vec<String> {
        let l = lay(text, wrap);
        let text = text.replace('#', "\u{fffc}");
        l.rows.iter().map(|r| text[r.range.clone()].replace('\u{fffc}', "#")).collect()
    }

    #[test]
    fn wraps_between_words() {
        assert_eq!(rows("hello world foo", 120.), ["hello world ", "foo"]);
        assert_eq!(rows("hello world", 1000.), ["hello world"]);
        assert_eq!(rows("a\n\nb", 1000.), ["a", "", "b"]);
    }

    #[test]
    fn chips_wrap_whole() {
        // "seeing " is 70px and the chip 30: they can't share 75px, but the chip and " now" can.
        assert_eq!(rows("seeing # now", 75.), ["seeing ", "# now"]);
        let l = lay("seeing # now", 75.);
        assert_eq!(l.rows[1].fragments[0].chip, Some(0));
        assert_eq!(l.rows[1].fragments[1].x, px(30.));
    }

    #[test]
    fn breaks_long_words() {
        assert_eq!(rows("abcdefghij", 40.), ["abcd", "efgh", "ij"]);
    }

    #[test]
    fn carets_at_wraps_go_to_the_next_row() {
        let l = lay("hello world", 80.);
        assert_eq!(l.row_of(6), 1);
        assert_eq!(l.point_of(6), (px(0.), px(20.)));
        assert_eq!(l.point_of(11), (px(50.), px(20.)));
        assert_eq!(l.point_of(3), (px(30.), px(0.)));
    }

    #[test]
    fn hits_land_on_boundaries_and_chip_sides() {
        let text = "ab#cd".replace('#', "\u{fffc}");
        let l = lay("ab#cd", 1000.);
        assert_eq!(l.offset_at(px(14.), px(5.), &text), 1);
        // The chip runs 20 to 50: left half before it, right half after.
        assert_eq!(l.offset_at(px(30.), px(5.), &text), 2);
        assert_eq!(l.offset_at(px(40.), px(5.), &text), 5);
        assert_eq!(l.offset_at(px(500.), px(5.), &text), text.len());
        assert_eq!(l.offset_at(px(5.), px(500.), &text), text.len());
        // Past a wrapped row's end: before its trailing space.
        let l = lay("hello world", 80.);
        assert_eq!(l.offset_at(px(79.), px(5.), "hello world"), 5);
    }

    #[test]
    fn selection_rects() {
        let l = lay("hello world\nnext", 80.);
        let r = l.rects(3..14, px(4.));
        assert_eq!(r, [(0, px(30.), px(60.)), (1, px(0.), px(54.)), (2, px(0.), px(20.))]);
    }
}
