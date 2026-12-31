//! One line of editable text: caret, selection and the keys that move them. No Wayland here.

#[derive(Debug, Default, Clone)]
pub struct Field {
    pub text: String,
    /// Byte position of the caret.
    pub caret: usize,
    /// The other end of the selection.
    anchor: Option<usize>,
}

impl Field {
    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor.filter(|&a| a != self.caret)?;
        Some((anchor.min(self.caret), anchor.max(self.caret)))
    }

    pub fn selected(&self) -> Option<&str> {
        self.selection().map(|(a, b)| &self.text[a..b])
    }

    pub fn clear(&mut self) {
        *self = Field::default();
    }

    /// Empty it and overwrite what it held, on a best-effort basis.
    pub fn wipe(&mut self) {
        // SAFETY: zeros are valid UTF-8.
        unsafe { self.text.as_bytes_mut() }.fill(0);
        std::hint::black_box(&self.text);
        self.text.clear();
        (self.caret, self.anchor) = (0, None);
    }

    /// The same length, caret and selection, with an `x` for each character: for showing dots.
    pub fn masked(&self) -> Field {
        let place = |at: usize| self.text[..at].chars().count();
        Field { text: "x".repeat(place(self.text.len())), caret: place(self.caret), anchor: self.anchor.map(place) }
    }

    pub fn select_all(&mut self) {
        (self.anchor, self.caret) = (Some(0), self.text.len());
    }

    /// Type or paste; line breaks and control characters do not go in.
    pub fn insert(&mut self, text: &str) {
        let text: String = text.chars().map(|c| if c == '\n' || c == '\t' { ' ' } else { c }).filter(|c| !c.is_control()).collect();
        if text.is_empty() {
            return;
        }
        self.remove_selection();
        // Enough for any entry, and keeps a huge paste out.
        let room = 500_usize.saturating_sub(self.text.chars().count());
        let text: String = text.chars().take(room).collect();
        self.text.insert_str(self.caret, &text);
        self.caret += text.len();
        self.anchor = None;
    }

    pub fn remove_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection() else { return false };
        self.text.replace_range(a..b, "");
        (self.caret, self.anchor) = (a, None);
        true
    }

    fn previous(&self) -> usize {
        self.text[..self.caret].char_indices().next_back().map_or(0, |(i, _)| i)
    }

    fn next(&self) -> usize {
        self.text[self.caret..].chars().next().map_or(self.caret, |c| self.caret + c.len_utf8())
    }

    pub fn backspace(&mut self) {
        if !self.remove_selection() {
            let at = self.previous();
            self.text.replace_range(at..self.caret, "");
            (self.caret, self.anchor) = (at, None);
        }
    }

    pub fn delete(&mut self) {
        if !self.remove_selection() {
            let to = self.next();
            self.text.replace_range(self.caret..to, "");
            self.anchor = None;
        }
    }

    fn go(&mut self, to: usize, select: bool) {
        self.anchor = select.then(|| self.anchor.unwrap_or(self.caret));
        self.caret = to;
    }

    pub fn left(&mut self, select: bool) {
        let to = self.selection().filter(|_| !select).map_or_else(|| self.previous(), |s| s.0);
        self.go(to, select);
    }

    pub fn right(&mut self, select: bool) {
        let to = self.selection().filter(|_| !select).map_or_else(|| self.next(), |s| s.1);
        self.go(to, select);
    }

    pub fn home(&mut self, select: bool) {
        self.go(0, select);
    }

    pub fn end(&mut self, select: bool) {
        self.go(self.text.len(), select);
    }

    /// Put the caret at a character boundary, as a click does.
    pub fn place(&mut self, at: usize) {
        (self.caret, self.anchor) = (at.min(self.text.len()), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_text_of_more_than_one_byte() {
        let mut f = Field::default();
        f.insert("reunión mañana");
        f.left(false);
        f.backspace();
        assert_eq!(f.text, "reunión mañaa");
        f.insert("n");
        assert_eq!(f.text, "reunión mañana");
        f.home(false);
        for _ in 0..5 {
            f.right(false);
        }
        f.right(true);
        f.right(true);
        assert_eq!(f.selected(), Some("ón"));
        f.insert("ó\n");
        assert_eq!(f.text, "reunió  mañana");
        f.end(true);
        f.delete();
        assert_eq!(f.text, "reunió ");
        f.select_all();
        f.backspace();
        assert_eq!((f.text.as_str(), f.caret), ("", 0));
        f.delete();
        f.backspace();
        f.insert(&"ñ".repeat(900));
        assert_eq!(f.text.chars().count(), 500);
    }
}
