//! The diff on ggd's own screen. delta (or git) has already rendered every
//! section; this scrolls through them, jumps from file to file, and swaps a
//! file's hunks for the whole file and back, in place.
//!
//! It writes to the terminal directly, the way a pager does: the rendered
//! lines go out as they are, and a scroll asks the terminal to shift what is
//! on screen and sends only the lines that came into view.

use std::io::{Write, stdout};

use anyhow::Result;
use ratatui::crossterm::cursor::MoveTo;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::crossterm::queue;
use ratatui::crossterm::terminal::{self, BeginSynchronizedUpdate, EndSynchronizedUpdate};
use unicode_width::UnicodeWidthStr;

use crate::diffview::{self, Section, Source};

/// One section as shown: its lines, and for a file the other rendering
/// (hunks or whole file) once it has been asked for.
struct Part {
    lines: Vec<Vec<u8>>,
    file: Option<(Source, String)>,
    whole: bool,
    other: Option<Vec<Vec<u8>>>,
}

pub struct Viewer {
    parts: Vec<Part>,
    /// The line at the top of the screen, counted through all parts.
    top: usize,
    /// Rows for the diff; the row below them is the footer.
    height: usize,
    width: u16,
    dark: bool,
    status: String,
    /// What the screen shows: the top line and size it was painted for.
    /// None when it has to be painted afresh.
    painted: Option<(usize, usize, u16)>,
}

fn lines(text: &[u8]) -> Vec<Vec<u8>> {
    let text = text.strip_suffix(b"\n").unwrap_or(text);
    text.split(|&b| b == b'\n').map(<[u8]>::to_vec).collect()
}

impl Viewer {
    pub fn new(sections: Vec<Section>, width: u16, dark: bool) -> Self {
        let parts = sections
            .into_iter()
            .map(|s| Part { lines: lines(&s.text), file: s.file, whole: false, other: None })
            .collect();
        Viewer { parts, top: 0, height: 1, width, dark, status: String::new(), painted: None }
    }

    fn total(&self) -> usize {
        self.parts.iter().map(|p| p.lines.len()).sum()
    }

    /// The line each part starts on.
    fn starts(&self) -> Vec<usize> {
        self.parts
            .iter()
            .scan(0, |at, p| {
                let start = *at;
                *at += p.lines.len();
                Some(start)
            })
            .collect()
    }

    /// The parts that are files, with their start lines.
    fn files(&self) -> Vec<(usize, usize)> {
        self.starts().into_iter().enumerate().filter(|(i, _)| self.parts[*i].file.is_some()).collect()
    }

    /// The file being read: the last one starting at or above the top of
    /// the screen, or the first one while still above them all.
    fn current(&self) -> Option<usize> {
        let files = self.files();
        files.iter().rev().find(|(_, start)| *start <= self.top).or(files.first()).map(|(i, _)| *i)
    }

    fn scroll(&mut self, by: isize) {
        let bottom = self.total().saturating_sub(self.height);
        let to = self.top.saturating_add_signed(by);
        // a file jump may stand past the bottom; scrolling does not go there
        self.top = if by > 0 { to.min(bottom.max(self.top)) } else { to };
    }

    /// The next file's first line to the top of the screen, or the previous
    /// one's; above the first file is the top of the diff.
    fn jump_file(&mut self, forward: bool) {
        let files = self.files();
        if forward {
            if let Some((_, start)) = files.iter().find(|(_, start)| *start > self.top) {
                self.top = *start;
            }
        } else {
            self.top = files.iter().rev().find(|(_, start)| *start < self.top).map_or(0, |(_, start)| *start);
        }
    }

    /// Swap the current file between its hunks and the whole file, staying
    /// on the code that was at the top. `fetch` renders the whole file.
    fn toggle(&mut self, fetch: impl FnOnce(&Source, &str) -> Result<Vec<u8>>) -> Result<()> {
        let Some(i) = self.current() else { return Ok(()) };
        let start = self.starts()[i];
        let part = &mut self.parts[i];
        let other = match part.other.take() {
            Some(lines) => lines,
            None => {
                let (source, path) = part.file.as_ref().expect("current() is a file");
                lines(&fetch(source, path)?)
            }
        };
        let reading = self.top.saturating_sub(start).min(part.lines.len().saturating_sub(1));
        let target = diffview::find_line(&part.lines[reading..], &other).unwrap_or(0);
        part.other = Some(std::mem::replace(&mut part.lines, other));
        part.whole = !part.whole;
        self.top = start + target;
        self.painted = None; // different text on screen
        Ok(())
    }

    /// False when the key closes the viewer.
    fn key(&mut self, k: KeyEvent) -> bool {
        self.status.clear();
        let page = self.height.saturating_sub(1).max(1) as isize;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('q') | KeyCode::Esc => return false,
            KeyCode::Char('c') if ctrl => return false,
            KeyCode::Char('j') | KeyCode::Down | KeyCode::Enter => self.scroll(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll(-1),
            KeyCode::Char('d') => self.scroll(page / 2),
            KeyCode::Char('u') => self.scroll(-(page / 2)),
            KeyCode::Char(' ' | 'f') | KeyCode::PageDown => self.scroll(page),
            KeyCode::Char('w' | 'b') | KeyCode::PageUp => self.scroll(-page),
            KeyCode::Char('g') | KeyCode::Home => self.top = 0,
            KeyCode::Char('G') | KeyCode::End => self.top = self.total().saturating_sub(self.height),
            KeyCode::Tab => self.jump_file(true),
            KeyCode::BackTab => self.jump_file(false),
            KeyCode::Char('e') => {
                let width = self.width;
                if let Err(e) = self.toggle(|source, path| diffview::whole_file(source, path, width)) {
                    self.status = format!("{e:#}");
                }
            }
            _ => {}
        }
        true
    }

    /// Bring the screen up to date. After a scroll of less than a screen
    /// the terminal shifts its rows and only the new ones are written;
    /// anything else is a full repaint.
    fn paint(&mut self, out: &mut impl Write, cols: u16, rows: u16) -> std::io::Result<()> {
        self.height = rows.saturating_sub(1) as usize;
        self.width = cols;
        let height = self.height;
        let fresh = match self.painted {
            Some((was, h, w)) if h == height && w == cols && was.abs_diff(self.top) < height => {
                let by = was.abs_diff(self.top);
                if by > 0 {
                    // scroll only the diff's rows, not the footer
                    write!(out, "\x1b[1;{height}r")?;
                    if self.top > was { write!(out, "\x1b[{by}S")? } else { write!(out, "\x1b[{by}T")? }
                    write!(out, "\x1b[r")?;
                }
                if self.top > was { height - by..height } else { 0..by }
            }
            _ => 0..height,
        };
        let mut lines = self.parts.iter().flat_map(|p| p.lines.iter()).skip(self.top + fresh.start);
        for row in fresh {
            queue!(out, MoveTo(0, row as u16))?;
            out.write_all(b"\x1b[0m\x1b[2K")?;
            if let Some(line) = lines.next() {
                out.write_all(line.strip_suffix(b"\r").unwrap_or(line))?;
                out.write_all(b"\x1b[0m")?;
            }
        }
        self.painted = Some((self.top, height, cols));
        queue!(out, MoveTo(0, height as u16))?;
        out.write_all(b"\x1b[0m\x1b[2K")?;
        out.write_all(self.footer(cols as usize).as_bytes())
    }

    /// One quiet line: which file of how many, the keys, the position.
    fn footer(&self, cols: usize) -> String {
        let total = self.total();
        let place = format!(" {}/{total} ", (self.top + 1).min(total));
        let room = cols.saturating_sub(place.len());
        let grey = if self.dark { "\x1b[37m" } else { "\x1b[90m" };
        let (bold, plain) = if !self.status.is_empty() {
            (String::new(), format!("\x1b[31m {}", clip(&self.status, room.saturating_sub(1))))
        } else {
            let files = self.files();
            let file = match self.current().and_then(|i| Some((files.iter().position(|(f, _)| *f == i)?, &self.parts[i]))) {
                Some((n, part)) => {
                    let path = part.file.as_ref().map_or("", |(_, p)| p.as_str());
                    let whole = if part.whole { " (whole file)" } else { "" };
                    format!(" {}/{} {path}{whole}  ", n + 1, files.len())
                }
                None => " ".into(),
            };
            let file = clip(&file, room);
            let keys = "j/k line  d/u half page  Space/w page  g/G ends  Tab/Shift+Tab file  e whole file  q back";
            let keys = clip(keys, room - file.width());
            (file, format!("{grey}{keys}"))
        };
        let used = bold.width() + clip(&strip(&plain), usize::MAX).width();
        format!("\x1b[1m{bold}\x1b[0m{plain}\x1b[0m{}{grey}{place}\x1b[0m", " ".repeat(room.saturating_sub(used)))
    }
}

/// `text` cut to `width` columns.
fn clip(text: &str, width: usize) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if out.width() + c.to_string().width() > width {
            break;
        }
        out.push(c);
    }
    out
}

/// `text` without the colour codes the footer itself adds.
fn strip(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Show the diff until the reader leaves it. The screen is the viewer's own
/// meanwhile; the caller repaints its own afterwards.
pub fn run(mut viewer: Viewer) -> Result<()> {
    let mut out = stdout().lock();
    // Lines wider than the screen are cut by the terminal, not wrapped.
    out.write_all(b"\x1b[?7l")?;
    let result = (|| -> Result<()> {
        loop {
            let (cols, rows) = terminal::size()?;
            // One frame at a time on the glass, where the terminal can.
            queue!(out, BeginSynchronizedUpdate)?;
            viewer.paint(&mut out, cols, rows)?;
            queue!(out, EndSynchronizedUpdate)?;
            out.flush()?;
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => {
                    if !viewer.key(k) {
                        return Ok(());
                    }
                }
                Event::Mouse(m) => match m.kind {
                    MouseEventKind::ScrollDown => viewer.scroll(3),
                    MouseEventKind::ScrollUp => viewer.scroll(-3),
                    _ => {}
                },
                _ => {}
            }
        }
    })();
    out.write_all(b"\x1b[0m\x1b[?7h")?;
    out.flush()?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(text: &str, file: Option<&str>) -> Section {
        Section { text: text.as_bytes().to_vec(), file: file.map(|f| (Source::Staged, f.to_string())) }
    }

    /// A header of 2 lines, a.rs of 4, b.rs of 3: files start on 2 and 6.
    fn viewer() -> Viewer {
        let mut v = Viewer::new(
            vec![
                section("commit\nmessage\n", None),
                section("a.rs\n@@ hunk\n fn alpha() {}\n fn beta() {}\n", Some("a.rs")),
                section("b.rs\n@@ hunk\n fn gamma() {}\n", Some("b.rs")),
            ],
            80,
            true,
        );
        v.height = 4;
        v
    }

    fn key(v: &mut Viewer, code: KeyCode) -> bool {
        v.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn scrolling_stops_at_the_bottom_and_the_top() {
        let mut v = viewer();
        assert_eq!(v.total(), 9);
        key(&mut v, KeyCode::Char('G'));
        assert_eq!(v.top, 5);
        key(&mut v, KeyCode::Char('j'));
        assert_eq!(v.top, 5);
        key(&mut v, KeyCode::Char('w'));
        key(&mut v, KeyCode::Char('w'));
        assert_eq!(v.top, 0);
        assert!(!key(&mut v, KeyCode::Char('q')));
    }

    #[test]
    fn tab_puts_each_file_at_the_top_even_a_short_last_one() {
        let mut v = viewer();
        assert_eq!(v.current(), Some(1), "above the files, the first one is current");
        key(&mut v, KeyCode::Tab);
        assert_eq!((v.top, v.current()), (2, Some(1)));
        key(&mut v, KeyCode::Tab);
        assert_eq!((v.top, v.current()), (6, Some(2)), "past the normal bottom, so e means this file");
        key(&mut v, KeyCode::Tab);
        assert_eq!(v.top, 6);
        key(&mut v, KeyCode::Char('j'));
        assert_eq!(v.top, 6, "scrolling does not go further");
        key(&mut v, KeyCode::BackTab);
        key(&mut v, KeyCode::BackTab);
        assert_eq!(v.top, 0);
    }

    #[test]
    fn a_scroll_shifts_the_screen_and_writes_only_the_new_rows() {
        let mut v = viewer();
        let mut first = Vec::new();
        v.paint(&mut first, 40, 5).unwrap(); // 4 rows of diff, 1 of footer
        let first = String::from_utf8_lossy(&first).into_owned();
        assert!(first.contains("commit") && first.contains("@@ hunk") && !first.contains("\x1b[1S"));
        v.scroll(1);
        let mut next = Vec::new();
        v.paint(&mut next, 40, 5).unwrap();
        let next = String::from_utf8_lossy(&next).into_owned();
        assert!(next.contains("\x1b[1;4r\x1b[1S\x1b[r"), "the terminal scrolls the four diff rows by one");
        assert!(next.contains("fn alpha") && !next.contains("message") && !next.contains("@@ hunk"), "only the new row is sent");
        v.scroll(-1);
        let mut back = Vec::new();
        v.paint(&mut back, 40, 5).unwrap();
        let back = String::from_utf8_lossy(&back).into_owned();
        assert!(back.contains("\x1b[1T") && back.contains("commit") && !back.contains("fn alpha"));
        v.top = 5; // a jump of more than a screen is painted afresh
        let mut far = Vec::new();
        v.paint(&mut far, 40, 5).unwrap();
        assert!(!String::from_utf8_lossy(&far).contains("\x1b[1;4r"));
    }

    #[test]
    fn the_footer_fits_the_width_it_is_given() {
        let mut v = viewer();
        v.top = 2;
        let wide = strip(&v.footer(120));
        assert!(wide.starts_with(" 1/2 a.rs  j/k line") && wide.ends_with(" 3/9 "));
        assert_eq!(wide.width(), 120);
        assert_eq!(strip(&v.footer(20)).width(), 20);
    }

    #[test]
    fn e_swaps_hunks_for_the_whole_file_and_back_on_the_same_code() {
        let mut v = viewer();
        v.top = 4; // reading " fn alpha() {}" in a.rs
        let whole = "a.rs\n use x;\n use y;\n fn first() {}\n fn alpha() {}\n fn beta() {}\n fn last() {}\n";
        v.toggle(|_, path| {
            assert_eq!(path, "a.rs");
            Ok(whole.as_bytes().to_vec())
        })
        .unwrap();
        assert!(v.parts[1].whole);
        assert_eq!(v.top, 2 + 4, "on fn alpha in the whole file");
        assert_eq!(v.files()[1].1, 9, "b.rs moved down by the three extra lines");
        v.toggle(|_, _| panic!("the hunks are remembered")).unwrap();
        assert_eq!((v.parts[1].whole, v.top), (false, 4));
    }
}
