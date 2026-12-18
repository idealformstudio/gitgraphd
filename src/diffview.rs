//! The diff view. git produces the diff, delta renders it when delta is the
//! pager, and less pages the result from a file rather than a pipe. Paging
//! from a file is what lets `e` work: less is told that `e` runs its
//! "editor", the editor is ggd itself with `--expand-diff`, and that second
//! ggd looks up which file sits at the top of the screen, asks git for the
//! same file with every line of context, and pages it. When that view
//! quits, the outer less carries on where it was.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};

use crate::pager;

/// Context lines for the expanded view: more than any file has.
const WHOLE_FILE: &str = "-U999999";

/// A compiled lesskey file: `e` runs less's `visual` action (the one that
/// runs `LESSEDIT`), Tab and Shift+Tab step through less's tags, which ggd
/// sets to the lines where files start. Produced once with
/// `printf '#command\ne visual\n\\t next-tag\n\\e[Z prev-tag\n' | lesskey -o - -`;
/// shipped compiled because the less on macOS predates reading lesskey
/// source files (less 582), while every less reads this.
const LESSKEY: &[u8] = &[
    0x00, b'M', b'+', b'G', // magic
    b'c', 11, 0, // command section
    b'e', 0, 0x20, // "e" -> A_VISUAL
    b'\t', 0, 0x35, // Tab -> A_NEXT_TAG
    0x1b, b'[', b'Z', 0, 0x36, // Shift+Tab -> A_PREV_TAG
    b'e', 0, 0, // line-editing section, empty
    b'v', 0, 0, // variables section, empty
    b'x', b'E', b'n', b'd',
];

/// Where a file's diff came from, enough to ask git for it again whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Commit(String),
    Staged,
    Unstaged,
    Untracked,
}

impl Source {
    fn encode(&self) -> String {
        match self {
            Source::Commit(h) => format!("commit {h}"),
            Source::Staged => "staged".into(),
            Source::Unstaged => "unstaged".into(),
            Source::Untracked => "untracked".into(),
        }
    }

    fn decode(s: &str) -> Option<Source> {
        Some(match s {
            "staged" => Source::Staged,
            "unstaged" => Source::Unstaged,
            "untracked" => Source::Untracked,
            _ => Source::Commit(s.strip_prefix("commit ")?.to_string()),
        })
    }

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

/// One stretch of the view: a commit header, a section title, or one
/// file's diff (the only kind `e` can expand).
struct Piece {
    raw: Vec<u8>,
    file: Option<(Source, String)>,
}

/// A line in the map file: where a file's rendered diff starts.
#[derive(Debug, PartialEq, Eq)]
struct Entry {
    start: usize, // 1-based line in the rendered view
    source: Source,
    path: String,
}

/// What git would use, sorted into what ggd can do with it.
enum Pager {
    Cat,
    Delta(String),
    Less(String),
    Other,
}

/// The same pager `pager::show` uses: ggd's own choice (`GGD_PAGER`, or delta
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
    if cmd.trim() == "cat" {
        Pager::Cat
    } else if name.contains("delta") {
        Pager::Delta(cmd)
    } else if name == "less" {
        Pager::Less(cmd)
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

/// Page one commit's diff.
pub fn show_commit(hash: &str) -> Result<()> {
    let raw = git(&strs(&["show", hash]))?;
    let (head, files) = split_diff(&raw);
    let mut pieces = vec![Piece { raw: head, file: None }];
    // the files it touches, before their diffs
    pieces.push(Piece { raw: git(&strs(&["show", "--stat", "--format=", hash]))?, file: None });
    pieces.extend(files.into_iter().map(|(path, raw)| Piece { raw, file: Some((Source::Commit(hash.into()), path)) }));
    show(pieces)
}

const MAX_UNTRACKED_DIFFS: usize = 50;

/// Page the staged diff, the unstaged diff and every untracked file as an
/// addition, in that order, each under a header.
pub fn show_worktree(untracked: &[String]) -> Result<()> {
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
    show(pieces)
}

/// Render the pieces and page them, with `e` wired up where the pager
/// allows it.
fn show(pieces: Vec<Piece>) -> Result<()> {
    let pager = pager();
    let rendered = render(&pieces, &pager);
    let mut text = Vec::new();
    let mut map = String::new();
    let mut starts = vec![1]; // the top, then each file: where Tab stops
    for (piece, out) in pieces.iter().zip(&rendered) {
        if let Some((source, path)) = &piece.file {
            let start = 1 + text.iter().filter(|&&b| b == b'\n').count();
            map.push_str(&format!("{start}\t{}\t{path}\n", source.encode()));
            starts.push(start);
        }
        text.extend_from_slice(out);
        if !out.ends_with(b"\n") {
            text.push(b'\n');
        }
    }
    match pager {
        Pager::Cat => Ok(std::io::stdout().write_all(&text)?),
        Pager::Other => pager::page(&text),
        Pager::Delta(_) | Pager::Less(_) => {
            let dir = TempDir::new()?;
            let file = dir.path.join("diff");
            std::fs::write(&file, &text)?;
            std::fs::write(map_path(&file), map)?;
            std::fs::write(dir.path.join("lesskey"), LESSKEY)?;
            // less steps through a ctags file: one tag, `f`, at every stop
            starts.dedup();
            let tags: String = starts.iter().map(|line| format!("f\t{}\t{line}\n", file.display())).collect();
            let tags_file = dir.path.join("tags");
            std::fs::write(&tags_file, tags)?;
            let mut cmd = less(&pager);
            // `-t f` opens the diff at the first tag, the top
            cmd.env("LESSKEY", dir.path.join("lesskey")).env("LESSEDIT", lessedit()?);
            cmd.arg("-T").arg(&tags_file).args(["-t", "f"]);
            run(cmd)
        }
    }
}

/// The hidden side of `e`: less calls `ggd --expand-diff FILE LINE` with
/// the file it is showing and the line at the top of its screen.
pub fn expand(file: &Path, top: usize) -> Result<()> {
    let entries = parse_map(&std::fs::read_to_string(map_path(file)).unwrap_or_default());
    let Some(i) = entries.iter().rposition(|e| e.start <= top).or(if entries.is_empty() { None } else { Some(0) })
    else {
        return Ok(()); // nothing expandable in this view
    };
    let entry = &entries[i];
    let raw = git(&entry.source.whole_file_args(&entry.path))?;
    if raw.is_empty() {
        bail!("no diff for {}", entry.path);
    }
    let pager = pager();
    let piece = Piece { raw, file: None };
    let full = render(std::slice::from_ref(&piece), &pager).remove(0);

    let view = std::fs::read(file).unwrap_or_default();
    let lines: Vec<&[u8]> = view.split(|&b| b == b'\n').collect();
    let end = entries.get(i + 1).map(|e| e.start - 1).unwrap_or(lines.len());
    let from = top.max(entry.start) - 1;
    let outer: Vec<String> = lines[from.min(end)..end].iter().map(|l| code_key(l)).collect();
    let inner: Vec<String> = full.split(|&b| b == b'\n').map(code_key).collect();
    let target = find_target(&outer, &inner).map(|i| i + 1).unwrap_or(1);

    let dir = TempDir::new()?;
    let path = dir.path.join("diff");
    std::fs::write(&path, &full)?;
    let mut cmd = less(&pager);
    // inside the expanded view, `e` is less's own again
    cmd.env_remove("LESSKEY").env_remove("LESSEDIT").arg(format!("+{target}")).arg(&path);
    run(cmd)
}

/// Each piece through delta, or as git coloured it. delta costs about
/// 50 ms to start, so the pieces go through in a few runs rather than
/// one each, separated by a marker line delta passes through untouched;
/// the output is cut at those markers again.
fn render(pieces: &[Piece], pager: &Pager) -> Vec<Vec<u8>> {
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
            s.spawn(move || *out[i].lock().unwrap() = render_chunk(cmd, chunk, marker));
        }
    });
    out.into_iter().flat_map(|m| m.into_inner().unwrap()).collect()
}

fn render_chunk(cmd: &str, chunk: &[Piece], marker: &str) -> Vec<Vec<u8>> {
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
    let mut parts = if input.is_empty() { Vec::new() } else { delta(cmd, &input).map(|out| split_at_marker(&out, marker)).unwrap_or_default() };
    if parts.len() != wanted {
        // delta refused, or did not pass the markers through: one run per piece
        parts = chunk.iter().filter(|p| through_delta(p)).map(|p| delta(cmd, &p.raw).unwrap_or_else(|| p.raw.clone())).collect();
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

fn delta(cmd: &str, raw: &[u8]) -> Option<Vec<u8>> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .env("GIT_CONFIG_PARAMETERS", "'delta.paging=never'")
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

/// less with ggd's usual settings: colours, mouse, and the user's own LESS.
fn less(pager: &Pager) -> Command {
    let mut cmd = match pager {
        // the user's own less command line, with our arguments after it
        Pager::Less(line) => {
            let mut c = Command::new("sh");
            c.arg("-c").arg(format!("{line} \"$@\"")).arg("sh");
            c
        }
        _ => Command::new("less"),
    };
    let less = std::env::var("LESS").unwrap_or_default();
    let mouse = if pager::less_supports_mouse() { " --mouse" } else { "" };
    cmd.env("LESS", format!("{less} -R{mouse}").trim().to_string());
    cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    cmd
}

fn run(mut cmd: Command) -> Result<()> {
    let status = cmd.status().context("could not run less")?;
    if !status.success() {
        bail!("less exited with {status}");
    }
    Ok(())
}

/// What less runs for `e`: this binary, the file (shell-quoted by less),
/// and the line at the top of the screen.
fn lessedit() -> Result<String> {
    let exe = std::env::current_exe().context("own path")?;
    Ok(format!("'{}' --expand-diff %g ?lt%lt:1.", prompt_quote(&exe.to_string_lossy())))
}

/// A path as it must stand inside single quotes in a less prompt string.
/// less reads `? : . % \` in `LESSEDIT` as prompt syntax, so each needs a
/// backslash: without it the dot in `~/.cargo/bin/ggd` silently disappears.
fn prompt_quote(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 8);
    for c in path.chars() {
        match c {
            '\'' => out.push_str("'\\\\''"),
            '?' | ':' | '.' | '%' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

fn map_path(file: &Path) -> PathBuf {
    let mut p = file.as_os_str().to_owned();
    p.push(".map");
    PathBuf::from(p)
}

fn parse_map(text: &str) -> Vec<Entry> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            let start = f.next()?.parse().ok()?;
            let source = Source::decode(f.next()?)?;
            let path = f.next()?.to_string();
            Some(Entry { start, source, path })
        })
        .collect()
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Result<Self> {
        let path = std::env::temp_dir().join(format!("ggd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir(&path).with_context(|| format!("could not create {}", path.display()))?;
        Ok(TempDir { path })
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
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

    #[test]
    fn prompt_quote_escapes_what_less_would_eat() {
        assert_eq!(prompt_quote("/home/u/.cargo/bin/ggd"), r"/home/u/\.cargo/bin/ggd");
        assert_eq!(prompt_quote("a%b?c:d"), r"a\%b\?c\:d");
        assert_eq!(prompt_quote("it's"), r"it'\\''s");
    }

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
    fn map_round_trips() {
        let text = "1\tcommit abc\tsrc/a.rs\n40\tuntracked\tnew file.txt\nbad line\n";
        let entries = parse_map(text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0], Entry { start: 1, source: Source::Commit("abc".into()), path: "src/a.rs".into() });
        assert_eq!(entries[1].source, Source::Untracked);
        assert_eq!(entries[1].path, "new file.txt");
        assert_eq!(Source::decode(&Source::Staged.encode()), Some(Source::Staged));
    }

    #[test]
    fn whole_file_args_name_the_right_diff() {
        assert_eq!(Source::Staged.whole_file_args("x"), ["diff", "--cached", WHOLE_FILE, "--", "x"]);
        assert_eq!(Source::Untracked.whole_file_args("x"), ["diff", "--no-index", WHOLE_FILE, "--", "/dev/null", "x"]);
        assert_eq!(Source::Commit("h".into()).whole_file_args("x"), ["show", "--format=", "h", WHOLE_FILE, "--", "x"]);
    }
}
