//! The diff, ready for ggd's own viewer. git produces it, delta renders it
//! when delta is the pager (else it keeps git's colours), one section per
//! file. `e` in the viewer asks for a file again with every line of
//! context: `whole_file`, and `find_line` to land on the line being read.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};

use crate::pager;

/// Context lines for the expanded view: more than any file has.
const WHOLE_FILE: &str = "-U999999";

/// Where a file's diff came from, enough to ask git for it again whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Commit(String),
    Staged,
    Unstaged,
    Untracked,
}

impl Source {
    /// git's arguments for this file with every line of context, coloured.
    fn whole_file_args(&self, path: &str) -> Vec<String> {
        let mut args: Vec<String> = match self {
            Source::Commit(h) => vec!["show".into(), "--format=".into(), h.clone()],
            Source::Staged => vec!["diff".into(), "--cached".into()],
            Source::Unstaged => vec!["diff".into()],
            Source::Untracked => vec!["diff".into(), "--no-index".into()],
        };
        args.push(WHOLE_FILE.into());
        args.push("--".into());
        if *self == Source::Untracked {
            args.push("/dev/null".into());
        }
        args.push(path.into());
        args
    }
}

/// One stretch of the diff as git gave it: a commit header, a section
/// title, or one file's diff (the only kind `e` can expand).
struct Piece {
    raw: Vec<u8>,
    file: Option<(Source, String)>,
}

/// One stretch rendered: escape-coded text, and the file it is about.
pub struct Section {
    pub text: Vec<u8>,
    pub file: Option<(Source, String)>,
}

pub enum Diff {
    /// For ggd's viewer.
    Sections(Vec<Section>),
    /// The user chose a pager ggd does not know: it gets the text.
    External(Vec<u8>),
}

/// What git would use, sorted into what ggd does with it.
enum Pager {
    /// delta renders, ggd shows.
    Delta(String),
    /// less or nothing configured: git's own colours, ggd shows.
    Plain,
    Other,
}

/// ggd's own choice of pager (`GGD_PAGER`, or delta
/// when git has none configured), else git's.
fn pager() -> Pager {
    let cmd = match pager::own_pager() {
        Some(p) => p,
        None => {
            let out = Command::new("git").args(["var", "GIT_PAGER"]).output();
            match out {
                Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
                _ => "less".to_string(),
            }
        }
    };
    let first = cmd.split_whitespace().next().unwrap_or("");
    let name = Path::new(first).file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name.contains("delta") {
        Pager::Delta(cmd)
    } else if name == "less" {
        Pager::Plain
    } else {
        Pager::Other
    }
}

/// `git <args>`, coloured, with fixed `a/` and `b/` prefixes so the paths
/// can be read back from the headers. The first argument is the subcommand.
fn git(args: &[String]) -> Result<Vec<u8>> {
    let (sub, rest) = args.split_first().context("git subcommand")?;
    let out = Command::new("git")
        .args(["-c", "color.ui=always", sub, "--color=always", "--src-prefix=a/", "--dst-prefix=b/"])
        .args(rest)
        .output()
        .context("could not run git")?;
    // --no-index exits 1 whenever the files differ; show/diff fail loudly
    if !out.status.success() && out.stdout.is_empty() {
        bail!(
            "git {} failed: {}",
            args.first().map(String::as_str).unwrap_or(""),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

fn strs(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

/// One commit's diff, rendered `width` columns wide. With `stat`, only its
/// message and the list of files (the root commit, whose diff is the whole
/// initial import).
pub fn commit(hash: &str, stat: bool, width: u16) -> Result<Diff> {
    if stat {
        return build(vec![Piece { raw: git(&strs(&["show", "--stat", hash]))?, file: None }], width);
    }
    let raw = git(&strs(&["show", hash]))?;
    let (head, files) = split_diff(&raw);
    let mut pieces = vec![Piece { raw: head, file: None }];
    // the files it touches, before their diffs
    pieces.push(Piece { raw: git(&strs(&["show", "--stat", "--format=", hash]))?, file: None });
    pieces.extend(files.into_iter().map(|(path, raw)| Piece { raw, file: Some((Source::Commit(hash.into()), path)) }));
    build(pieces, width)
}

const MAX_UNTRACKED_DIFFS: usize = 50;

/// The staged diff, the unstaged diff and every untracked file as an
/// addition, in that order, each under a header.
pub fn worktree(untracked: &[String], width: u16) -> Result<Diff> {
    fn header(pieces: &mut Vec<Piece>, title: &str) {
        let gap = if pieces.is_empty() { "" } else { "\n" };
        pieces.push(Piece { raw: format!("{gap}\x1b[1m────  {title}  ────\x1b[0m\n\n").into_bytes(), file: None });
    }
    let mut pieces = Vec::new();
    for (args, source, title) in [
        (strs(&["diff", "--cached"]), Source::Staged, "staged"),
        (strs(&["diff"]), Source::Unstaged, "not staged"),
    ] {
        let (_, files) = split_diff(&git(&args)?);
        if !files.is_empty() {
            header(&mut pieces, title);
            let mut stat = args.clone();
            stat.push("--stat".into());
            pieces.push(Piece { raw: git(&stat)?, file: None });
            pieces.extend(files.into_iter().map(|(path, raw)| Piece { raw, file: Some((source.clone(), path)) }));
        }
    }
    if !untracked.is_empty() {
        header(&mut pieces, "untracked");
        // One git per file; a tree full of untracked build output would
        // take ages and nobody reads a thousand added files anyway.
        for path in untracked.iter().take(MAX_UNTRACKED_DIFFS) {
            let raw = git(&strs(&["diff", "--no-index", "--", "/dev/null", path]))?;
            pieces.push(Piece { raw, file: Some((Source::Untracked, path.clone())) });
        }
        if untracked.len() > MAX_UNTRACKED_DIFFS {
            let note = format!("\n... and {} more untracked files\n", untracked.len() - MAX_UNTRACKED_DIFFS);
            pieces.push(Piece { raw: note.into_bytes(), file: None });
        }
    }
    if pieces.is_empty() {
        pieces.push(Piece { raw: b"nothing uncommitted\n".to_vec(), file: None });
    }
    build(pieces, width)
}

/// Render the pieces and page them, with `e` wired up where the pager
/// allows it.
fn build(pieces: Vec<Piece>, width: u16) -> Result<Diff> {
    let pager = pager();
    if matches!(pager, Pager::Other) {
        return Ok(Diff::External(pieces.into_iter().flat_map(|p| p.raw).collect()));
    }
    let rendered = render(&pieces, &pager, width);
    Ok(Diff::Sections(pieces.into_iter().zip(rendered).map(|(p, text)| Section { text, file: p.file }).collect()))
}

/// One file's diff with every line of context, rendered like the rest.
pub fn whole_file(source: &Source, path: &str, width: u16) -> Result<Vec<u8>> {
    let raw = git(&source.whole_file_args(path))?;
    if raw.is_empty() {
        bail!("no diff for {path}");
    }
    let piece = Piece { raw, file: None };
    Ok(render(std::slice::from_ref(&piece), &pager(), width).remove(0))
}

/// The line of `new` (0-based) showing the same code as the top of `old`:
/// where to stand after swapping one rendering of a file for the other.
pub fn find_line(old: &[Vec<u8>], new: &[Vec<u8>]) -> Option<usize> {
    let key = |lines: &[Vec<u8>]| lines.iter().map(|l| code_key(l)).collect::<Vec<_>>();
    find_target(&key(old), &key(new))
}

/// Each piece through delta, or as git coloured it. delta costs about
/// 50 ms to start, so the pieces go through in a few runs rather than
/// one each, separated by a marker line delta passes through untouched;
/// the output is cut at those markers again.
fn render(pieces: &[Piece], pager: &Pager, width: u16) -> Vec<Vec<u8>> {
    let Pager::Delta(cmd) = pager else {
        return pieces.iter().map(|p| p.raw.clone()).collect();
    };
    if pieces.is_empty() {
        return Vec::new();
    }
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).min(8);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let marker = format!("ggd-split-{}-{nanos}", std::process::id());
    let chunks: Vec<&[Piece]> = pieces.chunks(pieces.len().div_ceil(workers)).collect();
    let out: Vec<Mutex<Vec<Vec<u8>>>> = chunks.iter().map(|_| Mutex::new(Vec::new())).collect();
    std::thread::scope(|s| {
        for (i, chunk) in chunks.iter().enumerate() {
            let (out, marker) = (&out, &marker);
            s.spawn(move || *out[i].lock().unwrap() = render_chunk(cmd, chunk, marker, width));
        }
    });
    out.into_iter().flat_map(|m| m.into_inner().unwrap()).collect()
}

fn render_chunk(cmd: &str, chunk: &[Piece], marker: &str, width: u16) -> Vec<Vec<u8>> {
    // A file with no hunk (binary, mode change, pure rename) leaves delta
    // waiting for one, and it swallows the marker line; those few lines
    // keep git's own colours instead.
    let through_delta = |p: &Piece| p.file.is_none() || has_hunk(&p.raw);
    let mut input = Vec::new();
    for piece in chunk.iter().filter(|p| through_delta(p)) {
        input.extend_from_slice(&piece.raw);
        if !input.ends_with(b"\n") {
            input.push(b'\n');
        }
        input.extend_from_slice(marker.as_bytes());
        input.push(b'\n');
    }
    let wanted = chunk.iter().filter(|p| through_delta(p)).count();
    let mut parts = if input.is_empty() { Vec::new() } else { delta(cmd, &input, width).map(|out| split_at_marker(&out, marker)).unwrap_or_default() };
    if parts.len() != wanted {
        // delta refused, or did not pass the markers through: one run per piece
        parts = chunk.iter().filter(|p| through_delta(p)).map(|p| delta(cmd, &p.raw, width).unwrap_or_else(|| p.raw.clone())).collect();
    }
    let mut parts = parts.into_iter();
    chunk.iter().map(|p| if through_delta(p) { parts.next().unwrap_or_else(|| p.raw.clone()) } else { p.raw.clone() }).collect()
}

/// Whether a file's diff has a hunk header (git colours them, so look
/// past the escape sequences).
fn has_hunk(raw: &[u8]) -> bool {
    raw.split(|&b| b == b'\n').any(|l| l.contains(&b'@') && strip_ansi(l).starts_with("@@"))
}

/// The parts before each marker line (styled or not); whatever follows
/// the last marker is dropped.
fn split_at_marker(out: &[u8], marker: &str) -> Vec<Vec<u8>> {
    let mut parts = Vec::new();
    let mut part = Vec::new();
    for line in out.split_inclusive(|&b| b == b'\n') {
        let is_marker = line.windows(marker.len()).any(|w| w == marker.as_bytes()) && strip_ansi(line).trim() == marker;
        if is_marker {
            parts.push(std::mem::take(&mut part));
        } else {
            part.extend_from_slice(line);
        }
    }
    parts
}

/// delta reads `delta.*` git config, which is how it is told not to page
/// and how wide the viewer is.
fn delta(cmd: &str, raw: &[u8], width: u16) -> Option<Vec<u8>> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .env("GIT_CONFIG_PARAMETERS", format!("'delta.paging=never' 'delta.width={width}'"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let raw = raw.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&raw);
    });
    let out = child.wait_with_output().ok()?;
    let _ = writer.join();
    (out.status.success() && !out.stdout.is_empty()).then_some(out.stdout)
}

/// Split git's output into what comes before the first file and one chunk
/// per file, each with the path it is about.
fn split_diff(raw: &[u8]) -> (Vec<u8>, Vec<(String, Vec<u8>)>) {
    let mut head = Vec::new();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut pos = 0;
    while pos < raw.len() {
        let end = raw[pos..].iter().position(|&b| b == b'\n').map(|i| pos + i + 1).unwrap_or(raw.len());
        let line = &raw[pos..end];
        let plain = strip_ansi(line);
        if let Some(rest) = plain.strip_prefix("diff --git ") {
            files.push((git_path(rest.trim_end()), Vec::new()));
        } else if let Some(rest) = plain.strip_prefix("diff --cc ").or_else(|| plain.strip_prefix("diff --combined ")) {
            files.push((rest.trim_end().to_string(), Vec::new()));
        } else if let Some((path, _)) = files.last_mut()
            && let Some(p) = header_path(&plain)
        {
            *path = p;
        }
        match files.last_mut() {
            Some((_, chunk)) => chunk.extend_from_slice(line),
            None => head.extend_from_slice(line),
        }
        pos = end;
    }
    (head, files)
}

/// The path from a `--- a/x` or `+++ b/x` line; the `+++` side wins, so a
/// rename reports its new name and a deletion its old one.
fn header_path(plain: &str) -> Option<String> {
    let (prefix, name) = if let Some(n) = plain.strip_prefix("+++ ") {
        ("b/", n)
    } else if let Some(n) = plain.strip_prefix("--- ") {
        ("a/", n)
    } else {
        return None;
    };
    let name = name.trim_end().trim_matches('"');
    if name == "/dev/null" {
        return None;
    }
    Some(name.strip_prefix(prefix).unwrap_or(name).to_string())
}

/// The path from `a/x b/x`, for files with no `---`/`+++` lines (binary,
/// mode-only changes).
fn git_path(rest: &str) -> String {
    let rest = rest.trim_matches('"');
    for (i, _) in rest.match_indices(" b/") {
        let (a, b) = (&rest[..i], &rest[i + 3..]);
        if a.strip_prefix("a/") == Some(b) {
            return b.to_string();
        }
    }
    rest.to_string()
}

/// Text without escape sequences: CSI (`ESC [ ... final`) and OSC
/// (`ESC ] ... BEL` or `ESC \`), the two kinds git and delta emit.
fn strip_ansi(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'[' => {
                    i += 2;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    i += 1;
                }
                b']' => {
                    i += 2;
                    while i < bytes.len() && bytes[i] != 0x07 && !(bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\')) {
                        i += 1;
                    }
                    i += if i < bytes.len() && bytes[i] == 0x07 { 1 } else { 2 };
                }
                _ => i += 1,
            }
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A line reduced to what is the same in the overview and the whole-file
/// view: no colours, no line-number gutter (digits, `⋮`, `│`), no
/// trailing space.
fn code_key(line: &[u8]) -> String {
    let plain = strip_ansi(line);
    plain
        .trim_start_matches(|c: char| c.is_whitespace() || c.is_ascii_digit() || matches!(c, '⋮' | '│' | '|'))
        .trim_end()
        .to_string()
}

/// Enough text to be worth matching on: not a brace, not `end`.
fn distinctive(key: &str) -> bool {
    key.chars().filter(|c| c.is_alphanumeric()).count() >= 5
}

/// The line in `inner` (0-based) showing the same code as the first
/// distinctive line of `outer` that occurs in `inner` at all (a hunk
/// header has no twin there, the code under it does). Where that text
/// occurs more than once, the occurrence whose following lines also
/// match wins.
fn find_target(outer: &[String], inner: &[String]) -> Option<usize> {
    for (first, key) in outer.iter().enumerate().filter(|(_, k)| distinctive(k)).take(10) {
        let candidates: Vec<usize> = inner.iter().enumerate().filter(|(_, k)| *k == key).map(|(i, _)| i).collect();
        let best = candidates.into_iter().max_by_key(|&c| {
            let run = outer[first..]
                .iter()
                .take(6)
                .enumerate()
                .take_while(|(j, k)| inner.get(c + j) == Some(k))
                .count();
            // stable max_by_key returns the last maximum; prefer the first
            (run, std::cmp::Reverse(c))
        });
        if best.is_some() {
            return best;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOW: &str = "\x1b[33mcommit abc\x1b[m\nAuthor: me\n\n    subject\n\n\
\x1b[1mdiff --git a/src/a.rs b/src/a.rs\x1b[m\nindex 1..2 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-x\n+y\n\
diff --git a/old.txt b/old.txt\ndeleted file mode 100644\n--- a/old.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n\
diff --git a/pic.png b/pic.png\nBinary files a/pic.png and b/pic.png differ\n";

    #[test]
    fn split_keeps_header_and_names_each_file() {
        let (head, files) = split_diff(SHOW.as_bytes());
        assert!(String::from_utf8_lossy(&head).contains("subject"));
        let names: Vec<&str> = files.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(names, ["src/a.rs", "old.txt", "pic.png"]);
        assert!(String::from_utf8_lossy(&files[1].1).contains("-gone"));
        let total: usize = head.len() + files.iter().map(|(_, c)| c.len()).sum::<usize>();
        assert_eq!(total, SHOW.len());
    }

    #[test]
    fn split_handles_renames_and_combined_diffs() {
        let raw = "diff --git a/a.txt b/b.txt\nsimilarity index 90%\nrename from a.txt\nrename to b.txt\n--- a/a.txt\n+++ b/b.txt\n\
diff --cc merged.rs\nindex 1,2..3\n";
        let (_, files) = split_diff(raw.as_bytes());
        let names: Vec<&str> = files.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(names, ["b.txt", "merged.rs"]);
    }

    #[test]
    fn git_path_survives_spaces() {
        assert_eq!(git_path("a/my file.txt b/my file.txt"), "my file.txt");
        assert_eq!(git_path("a/b/c.txt b/b/c.txt"), "b/c.txt");
    }

    #[test]
    fn code_key_drops_colours_and_gutter() {
        let delta_line = b"\x1b[34m  12\x1b[0m \xe2\x8b\xae \x1b[34m 13\x1b[0m \xe2\x94\x82 \x1b[1mfn main()\x1b[0m   ";
        assert_eq!(code_key(delta_line), "fn main()");
        assert_eq!(code_key(b"+    return 42"), "+    return 42");
        assert_eq!(code_key(b"\x1b]8;;file:///x\x07link\x1b]8;;\x07"), "link");
    }

    #[test]
    fn target_prefers_the_occurrence_whose_neighbours_match() {
        let outer: Vec<String> = ["}", "let value = compute();", "emit(value);"].iter().map(|s| s.to_string()).collect();
        let inner: Vec<String> =
            ["let value = compute();", "other();", "{", "let value = compute();", "emit(value);"].iter().map(|s| s.to_string()).collect();
        assert_eq!(find_target(&outer, &inner), Some(3));
        assert_eq!(find_target(&["}".to_string()], &inner), None);
        assert_eq!(find_target(&outer, &["nothing here".to_string()]), None);
        // a hunk header at the top has no twin; the code under it does
        let hunk: Vec<String> = [": fn header_line()", "emit(value);"].iter().map(|s| s.to_string()).collect();
        assert_eq!(find_target(&hunk, &inner), Some(4));
    }

    #[test]
    fn hunks_are_found_under_git_colours() {
        assert!(has_hunk(b"diff --git a/x b/x\n\x1b[36m@@ -1 +1 @@\x1b[m\n-a\n"));
        assert!(!has_hunk(b"diff --git a/x b/x\nBinary files a/x and b/x differ\n"));
        assert!(!has_hunk(b"+email@example.com\n"));
    }

    #[test]
    fn marker_lines_cut_the_output_and_are_dropped() {
        let out = b"a\nb\n\x1b[1mggd-split-1-2\x1b[0m\nc\nggd-split-1-2\ntrailing";
        let parts = split_at_marker(out, "ggd-split-1-2");
        assert_eq!(parts, [b"a\nb\n".to_vec(), b"c\n".to_vec()]);
    }

    #[test]
    fn whole_file_args_name_the_right_diff() {
        assert_eq!(Source::Staged.whole_file_args("x"), ["diff", "--cached", WHOLE_FILE, "--", "x"]);
        assert_eq!(Source::Untracked.whole_file_args("x"), ["diff", "--no-index", WHOLE_FILE, "--", "/dev/null", "x"]);
        assert_eq!(Source::Commit("h".into()).whole_file_args("x"), ["show", "--format=", "h", WHOLE_FILE, "--", "x"]);
    }
}
