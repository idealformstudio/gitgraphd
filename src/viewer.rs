//! The diff on ggd's own screen. delta (or git) has already rendered every
//! section; this scrolls through them, jumps from file to file, and swaps a
//! file's hunks for the whole file and back, in place.

use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::ansi;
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
    height: usize,
    width: u16,
    dark: bool,
    status: String,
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
        Viewer { parts, top: 0, height: 1, width, dark, status: String::new() }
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

    fn draw(&mut self, frame: &mut Frame) {
        let [list, status, hints] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1), Constraint::Length(1)]).areas(frame.area());
        self.height = list.height as usize;
        let width = list.width as usize;
        let shown: Vec<Line> = self
            .parts
            .iter()
            .flat_map(|p| p.lines.iter())
            .skip(self.top)
            .take(self.height)
            .map(|l| ansi::line(l, width))
            .collect();
        frame.render_widget(Paragraph::new(shown), list);

        // Which file, of how many, and whether it is shown whole.
        let files = self.files();
        let text = if !self.status.is_empty() {
            self.status.clone()
        } else {
            match self.current().and_then(|i| Some((files.iter().position(|(f, _)| *f == i)?, &self.parts[i]))) {
                Some((n, part)) => {
                    let path = part.file.as_ref().map_or("", |(_, p)| p.as_str());
                    let whole = if part.whole { "  whole file" } else { "" };
                    format!("[file {}/{}]  {path}{whole}", n + 1, files.len())
                }
                None => String::new(),
            }
        };
        let total = self.total();
        let place = format!(" {}/{total} ", (self.top + 1).min(total));
        let reversed = Style::new().add_modifier(Modifier::REVERSED);
        let [left, right] = Layout::horizontal([Constraint::Fill(1), Constraint::Length(place.len() as u16)]).areas(status);
        frame.render_widget(Paragraph::new(text).style(reversed), left);
        frame.render_widget(Paragraph::new(place).style(reversed), right);
        let dim = if self.dark { Color::Gray } else { Color::DarkGray };
        frame.render_widget(
            Line::styled(
                " j/k line  d/u half page  Space/w page  g/G ends  Tab/Shift+Tab file  e whole file  q back",
                Style::new().fg(dim),
            ),
            hints,
        );
    }
}

/// Show the diff until the reader leaves it.
pub fn run(terminal: &mut crate::Term, mut viewer: Viewer) -> Result<()> {
    loop {
        terminal.draw(|frame| viewer.draw(frame))?;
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
