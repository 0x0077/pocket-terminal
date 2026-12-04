use std::{collections::VecDeque, num::NonZeroU16};
use vt100::capture::{BasicFormattedCaptureState, RowContents};

pub const HISTORY_LINES: usize = 600;
const CLEAR_SCROLLBACK: &[u8] = b"\x1b[3J";

#[derive(Default)]
pub struct History {
    lines: VecDeque<String>,
    added: u64,
    generation: u64,
}

impl vt100::Callbacks for History {
    fn on_scroll(&mut self, row: RowContents<'_>, alternate_screen: bool) {
        if alternate_screen {
            return;
        }
        let mut line = String::new();
        let _ = row.write_formatted_basic(&mut line, &mut BasicFormattedCaptureState::new());
        if self.lines.len() == HISTORY_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
        self.added += 1;
    }
}

pub struct Term {
    parser: vt100::Parser<History>,
}

fn nz(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value.max(1)).unwrap()
}

impl Term {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            parser: vt100::Parser::new_with_callbacks(nz(rows), nz(cols), 0, History::default()),
        }
    }

    // Programs that clear scrollback reprint their transcript, so keeping old lines would duplicate it.
    pub fn process(&mut self, bytes: &[u8]) {
        if bytes
            .windows(CLEAR_SCROLLBACK.len())
            .any(|w| w == CLEAR_SCROLLBACK)
        {
            let history = self.parser.callbacks_mut();
            history.lines.clear();
            history.generation += 1;
        }
        self.parser.process(bytes);
    }

    pub fn set_size(&mut self, rows: u16, cols: u16) {
        self.parser.set_size(nz(rows), nz(cols));
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    pub fn history(&self) -> impl ExactSizeIterator<Item = &str> {
        self.parser.callbacks().lines.iter().map(String::as_str)
    }

    pub fn restore_history(&mut self, lines: Vec<String>) {
        let history = self.parser.callbacks_mut();
        history.added = lines.len() as u64;
        history.lines = lines.into();
        history.generation += 1;
    }

    pub fn history_mark(&self) -> (u64, u64) {
        let history = self.parser.callbacks();
        (history.generation, history.added)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolled_lines_are_kept_with_their_colors() {
        let mut term = Term::new(2, 20);
        term.process(b"one\r\n\x1b[31mtwo\x1b[0m\r\nthree\r\nfour");
        let history: Vec<_> = term.history().collect();
        assert_eq!(history.len(), 2);
        assert!(history[0].contains("one"));
        assert!(history[1].contains("\x1b[31m") && history[1].contains("two"));
    }

    #[test]
    fn clearing_scrollback_drops_history_and_alternate_screen_is_ignored() {
        let mut term = Term::new(2, 20);
        term.process(b"a\r\nb\r\nc\r\n");
        assert!(term.history().len() > 0);
        term.process(b"\x1b[2J\x1b[3J\x1b[H");
        assert_eq!(term.history().len(), 0);
        term.process(b"\x1b[?1049hx\r\ny\r\nz\r\n");
        assert_eq!(term.history().len(), 0);
    }

    #[test]
    fn history_is_bounded() {
        let mut term = Term::new(2, 10);
        for i in 0..HISTORY_LINES + 50 {
            term.process(format!("{i}\r\n").as_bytes());
        }
        assert_eq!(term.history().len(), HISTORY_LINES);
    }

    #[test]
    fn shrinking_keeps_rows_pushed_off_the_top() {
        let mut term = Term::new(4, 20);
        term.process(b"one\r\ntwo\r\nthree\r\nfour");
        term.set_size(2, 20);
        assert_eq!(term.history().count(), 2);
        assert!(term.history().next().unwrap().contains("one"));
        assert!(term.screen().contents().starts_with("three"));
    }
}
