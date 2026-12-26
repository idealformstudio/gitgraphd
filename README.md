# gitgraphd

`ggd` is the smallest useful slice of tig: a commit graph drawn like VS Code's
Git Graph extension, tig-style navigation, and `Space` to open the selected
commit in [delta](https://github.com/dandavison/delta). Nothing else.

The diffs below are rendered by [delta](https://github.com/dandavison/delta),
which does the hard part of making a diff readable. If you like what you
see, give delta a star; ggd just puts a tree on top of it. The screenshots
show ggd's own history, with two demo branches added for the graph.

![ggd showing its own history, with two branches merged into each other](docs/graph.png)

`Space` on a commit shows its diff, rendered by delta:

![the selected commit's diff rendered by delta](docs/diff.png)

## Install

Linux (x86_64, aarch64) or macOS on Apple silicon:

```
curl -fsSL https://raw.githubusercontent.com/idealformstudio/gitgraphd/main/install.sh | sh
```

That fetches the build for your machine from the [latest
release](https://github.com/idealformstudio/gitgraphd/releases/latest),
checks it against `SHA256SUMS`, and puts `ggd` in `~/.local/bin`
(`GGD_INSTALL_DIR` picks another directory, `GGD_VERSION=v0.3.0` another
release). Each release carries a build of delta too, and the script installs
it next to `ggd` unless you already have delta, so diffs look right from the
first `Space` with nothing to configure. The tarballs are there to download
by hand as well.

Intel Macs are left out on purpose; `cargo install gitgraphd` still works
there.

With a Rust toolchain:

```
cargo install gitgraphd
```

or from a checkout, `cargo install --path .`; then the binary is `ggd` in
`~/.cargo/bin`. It needs `git` on the PATH. Diffs are rendered by delta when
delta is installed (or is git's pager), and shown in ggd's own viewer.
Without delta they keep git's own colours, and ggd says so once in the
status line. To add delta yourself:

```
cargo install git-delta
```

## Status

Version 0.2. Built and used daily on Ubuntu 26.04 inside tmux with
Alacritty. It only talks to `git`, the pager and the terminal, so it should
work on any Linux and on Apple-silicon Macs, but those are untested; reports
welcome. Needs Rust 1.88 or newer to build.

## Why

tig does a lot; Git Graph in VS Code draws the nicest commit tree; delta
renders the best diffs. `ggd` is just those two pictures glued together with
tig's keys, in one small binary that shells out to git and never touches
your repository.

## Use

Run `ggd` inside a repository. It shows every branch, like Git Graph;
`ggd --head` shows only the checked-out history, like tig. Every ref counts
except the backups `git filter-branch` leaves under `refs/original/` and
git notes, so rewritten history drops out of the graph once nothing but a
backup ref points at it (the reflog still has it).

| key                   | action                               |
|-----------------------|--------------------------------------|
| `j` / `↓`             | next commit                          |
| `k` / `↑`             | previous commit                      |
| `d` / `Ctrl-d`        | half page down                       |
| `u` / `Ctrl-u`        | half page up                         |
| `g` / `Home`          | first commit                         |
| `G` / `End`           | last commit                          |
| `Space` / `Enter`     | show the diff (git + delta, in ggd's viewer) |
| `Ctrl+Shift+T` (`Ctrl+T`) | a shell here; `exit` returns to the graph, reloaded |
| `C`                   | check out the branch here, or commit |
| `X`                   | delete the local branch here (asks)  |
| `T`                   | toggle compact age / full timestamp  |
| `H`                   | copy the full hash to the clipboard  |
| `F`                   | `git fetch --all --prune`, reload    |
| `q`                   | quit                                 |

`C` checks out the local branch on the selected commit; with only a remote
branch there it creates the tracking branch the way `git checkout name`
does; with no branch at all it checks out the commit detached. The graph
reloads so HEAD moves. git's own message, or error, shows in the status line.

`X` offers to delete a local branch on the selected commit and waits for `y`.
It runs `git branch -d`, the safe form, so a branch with unmerged work is
refused with git's message; delete those from the shell if you mean it.
Remote branches are never deleted, since that is a push.

`H` uses wl-copy, xclip, xsel or pbcopy when one is installed, and otherwise
the OSC 52 escape, which most terminals and tmux pass on to the clipboard.

The mouse wheel or trackpad scrolls the list and the diff, and a click
selects a row. Because the terminal is in mouse mode, hold Shift to select
text while ggd is running.

### In the diff

The diff opens in ggd's own viewer. The files a commit touches are listed
above their diffs, and the status line says which file you are in.

| Key                         | Action                                  |
|-----------------------------|-----------------------------------------|
| `j` / `k`, arrows           | line down / up                          |
| `d` / `u`                   | half a page down / up                   |
| `Space` / `w`, `PgDn` / `PgUp` | page down / up                       |
| `g` / `G`                   | top / bottom                            |
| `Tab` / `Shift+Tab`         | next / previous file, at the top of the screen |
| `e`                         | the file you are in as a whole file, and back |
| `q`, `Esc`                  | back to the graph                       |

`e` shows the same change with every unchanged line around it, still
rendered by delta, and stays on the code you were reading. `e` again
returns to the hunks.

While the working tree has anything uncommitted, a dotted node sits above
HEAD: `Uncommitted changes  2 staged · 3 modified · 1 untracked`. `Space`
there shows one diff in three parts, staged first, then not staged, then
each untracked file as an addition, so the whole state of the tree scrolls
past in one go. ggd runs `git status` every two seconds, so the row appears,
updates and disappears as you work in another window. `--no-status` leaves
the row out and stops the polling, for a tree where `git status` is slow.

Dates are committer dates, which is what the default date order sorts by.
The line above the key hints shows the position and the selected commit's
full subject, in case the row cut it off. The full message is part of what
`Space` shows. On the root commit, `Space` shows the message and the list of
files it added instead of the full diff, which would be the entire import.

The date column is a compact age (`34s`, `2h`, `9d`, `2w`, `3mo`, `1y`);
`T` switches to the full timestamp, and `--date=<format>` shows git's own
date string instead. The author column shows the full name on a wide pane,
the first name on a medium one, and nothing on a narrow one. Long ref names
are cut with an ellipsis.

Flags: `--head`, `-n N`, `--order=date|author-date|topo` (date is the default,
as in Git Graph; topo keeps merged branches' commits together but opens far
more lanes on busy repositories), `--date=<git date format>`, `--ascii` for
terminals without box-drawing glyphs, `--thin` for thin rounded lines instead
of the heavy square ones, `--no-status` to skip the uncommitted-changes row,
and an optional repository path.

`GGD_PAGER` chooses what renders the diff, for ggd only: `GGD_PAGER=delta`
(or a wrapper around it), or `GGD_PAGER=less` for git's own colours. Any
other pager is run as it is and takes the screen itself.

## Colours

Graph colours follow lines, as in Git Graph: a line is a commit and its
first-parent chain until it ends by merging into another line. A feature
branch sitting directly on top of dev is the same line as dev and shares its
colour; one that diverged gets its own. A new line takes the lowest colour
no live line is using, from Git Graph's default twelve colours, and a reload
after `F` keeps the colours lines had before, so main and dev do not swap:
a branch the fetch brought in takes a colour none of them had, and commits
fetched on top of a branch stay in that branch's colour.

Ref pills take the colour of the line their commit is on, as in Git Graph,
and follow its label rules: a local branch and its remote on the same commit
are one pill (`dev │ origin`); a local branch whose remote is on another
commit is a plain filled pill; a remote with no local counterpart is a filled
`origin/feature` pill; a branch that exists on no remote at all, and the
stash, are drawn as a frame, `[ wip ]`, so purely local things stand out.
The checked-out branch comes first, bold and underlined. Tags are prefixed
with `tag:`. The selection
colour follows the desktop light/dark setting on GNOME and macOS; set
`GGD_THEME=light` or `GGD_THEME=dark` to override, or anywhere else.
