//! Escape-coded text, as git and delta write it, into lines ratatui can
//! draw. Only what those two emit is understood: SGR colours and
//! attributes, and "erase to end of line", which delta uses to run a
//! line's background to the edge. Everything else is skipped.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// One line of escape-coded text, `width` columns wide where it asks for
/// its background to run to the edge.
pub fn line(bytes: &[u8], width: usize) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut style = Style::default();
    let mut fill = None;
    let mut text = Vec::new();
    let flush = |text: &mut Vec<u8>, style: Style, spans: &mut Vec<Span<'static>>| {
        if !text.is_empty() {
            spans.push(Span::styled(String::from_utf8_lossy(text).replace('\t', "    "), style));
            text.clear();
        }
    };
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0x1b {
            if bytes[i] != b'\r' {
                text.push(bytes[i]);
            }
            i += 1;
            continue;
        }
        flush(&mut text, style, &mut spans);
        match bytes.get(i + 1) {
            // CSI: parameters, then one final byte that says what it is
            Some(b'[') => {
                let start = i + 2;
                let end = bytes[start..].iter().position(|b| (0x40..=0x7e).contains(b)).map_or(bytes.len(), |p| start + p);
                match bytes.get(end) {
                    Some(b'm') => style = sgr(style, &bytes[start..end]),
                    Some(b'K') => fill = Some(style),
                    _ => {}
                }
                i = end + 1;
            }
            // OSC (hyperlinks): up to BEL or ESC \
            Some(b']') => {
                i += 2;
                while i < bytes.len() && bytes[i] != 0x07 && !(bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\')) {
                    i += 1;
                }
                i += if bytes.get(i) == Some(&0x07) { 1 } else { 2 };
            }
            _ => i += 2,
        }
    }
    flush(&mut text, style, &mut spans);
    if let Some(style) = fill {
        let used: usize = spans.iter().map(|s| s.content.width()).sum();
        if used < width {
            spans.push(Span::styled(" ".repeat(width - used), style));
        }
    }
    Line::from(spans)
}

/// `style` after the SGR parameters `params` (`1;38;2;10;20;30`).
fn sgr(mut style: Style, params: &[u8]) -> Style {
    let mut codes = params.split(|&b| b == b';').map(|p| std::str::from_utf8(p).ok().and_then(|s| s.parse::<u16>().ok()).unwrap_or(0));
    while let Some(code) = codes.next() {
        style = match code {
            0 => Style::default(),
            1 => style.add_modifier(Modifier::BOLD),
            2 => style.add_modifier(Modifier::DIM),
            3 => style.add_modifier(Modifier::ITALIC),
            4 => style.add_modifier(Modifier::UNDERLINED),
            7 => style.add_modifier(Modifier::REVERSED),
            9 => style.add_modifier(Modifier::CROSSED_OUT),
            22 => style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => style.remove_modifier(Modifier::ITALIC),
            24 => style.remove_modifier(Modifier::UNDERLINED),
            27 => style.remove_modifier(Modifier::REVERSED),
            29 => style.remove_modifier(Modifier::CROSSED_OUT),
            30..=37 => style.fg(Color::Indexed(code as u8 - 30)),
            90..=97 => style.fg(Color::Indexed(code as u8 - 90 + 8)),
            40..=47 => style.bg(Color::Indexed(code as u8 - 40)),
            100..=107 => style.bg(Color::Indexed(code as u8 - 100 + 8)),
            39 => Style { fg: None, ..style },
            49 => Style { bg: None, ..style },
            38 | 48 => {
                let colour = match codes.next() {
                    Some(5) => codes.next().map(|n| Color::Indexed(n as u8)),
                    Some(2) => {
                        let mut part = || codes.next().unwrap_or(0) as u8;
                        Some(Color::Rgb(part(), part(), part()))
                    }
                    _ => None,
                };
                match (code, colour) {
                    (38, Some(c)) => style.fg(c),
                    (48, Some(c)) => style.bg(c),
                    _ => style,
                }
            }
            _ => style,
        };
    }
    style
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(l: &Line) -> Vec<(String, Style)> {
        l.spans.iter().map(|s| (s.content.to_string(), s.style)).collect()
    }

    #[test]
    fn colours_and_attributes_carry_until_reset() {
        let l = line(b"\x1b[1;34mdef\x1b[0m f(\x1b[38;2;1;2;3;48;5;7mx\x1b[39m)", 80);
        let bold_blue = Style::default().add_modifier(Modifier::BOLD).fg(Color::Indexed(4));
        assert_eq!(
            parts(&l),
            [
                ("def".into(), bold_blue),
                (" f(".into(), Style::default()),
                ("x".into(), Style::default().fg(Color::Rgb(1, 2, 3)).bg(Color::Indexed(7))),
                (")".into(), Style::default().bg(Color::Indexed(7))),
            ]
        );
    }

    #[test]
    fn erase_to_end_of_line_runs_the_background_to_the_edge() {
        let l = line(b"\x1b[48;5;22m+x\x1b[0K\x1b[0m", 6);
        let green = Style::default().bg(Color::Indexed(22));
        assert_eq!(parts(&l), [("+x".into(), green), ("    ".into(), green)]);
    }

    #[test]
    fn links_and_unknown_sequences_leave_no_trace() {
        let l = line(b"\x1b]8;;http://x\x1b\\name\x1b]8;;\x1b\\ \x1b[2J\x1b[91mred\r", 80);
        assert_eq!(l.spans.iter().map(|s| s.content.as_ref()).collect::<String>(), "name red");
        assert_eq!(l.spans.last().unwrap().style.fg, Some(Color::Indexed(9)));
    }
}
