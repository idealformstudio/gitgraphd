# Changelog

## v0.3.0

- **The command is now `ggd`**, not `gg`: Oh My Zsh's git plugin aliases
  `gg` to `git gui citool`, which hid the program. `GG_THEME`, `GG_PAGER`,
  `GG_INSTALL_DIR` and `GG_VERSION` are `GGD_...` accordingly, and release archives are
  `ggd-<target>.tar.gz`. After upgrading, delete the old `gg` binary.
- **Diffs open in ggd's own viewer**, no longer in less. delta still
  renders them, so they look the same. Keys: `j`/`k`, `d`/`u`, Space/`w`,
  `g`/`G`; Tab and Shift+Tab put the next or previous file at the top;
  `e` swaps the file you are in for the whole file and back, in place.
  The files a commit touches are listed above their diffs, and the status
  line names the file you are in. A pager that is neither delta nor less
  still gets the screen itself.
- Ctrl+Shift+T (Ctrl+T) opens a shell in the repository; leaving it
  returns to the graph, reloaded.
- Compact rows, more room for the message: hashes show 4 characters (H
  still copies the full one), columns sit one space apart, and the author
  column is as wide as the longest name in the history. On narrow panes it
  shows initials instead of disappearing.
- Ctrl+Shift+E opens [csf](https://github.com/idealformstudio/ctrlshiftf) on its
  tree, Ctrl+Shift+F on its search (Alt+E, and Alt+F or Ctrl+F, where the
  terminal sends those). When csf started ggd, these go straight back to it.
- Works out of the box: each release carries a build of delta, and
  install.sh installs it next to ggd unless delta is already there.
- ggd uses delta on its own when git has no pager configured, so installing
  delta is enough; no `git config` needed.
- Prebuilt binaries for Linux (x86_64, aarch64) and Apple-silicon Macs
  only. Intel Macs are dropped; `cargo install gitgraphd` still works there.
- The repository moved to github.com/idealformstudio/gitgraphd.
- A successful fetch no longer has its summary replaced by the hint to
  install delta.
- The uncommitted-changes row no longer starts scrolled off the top when
  the history loads before the first frame.

## v0.2.0

- Uncommitted changes show as a dotted row above HEAD. Space there pages
  one diff of the whole tree: staged, then not staged, then each untracked
  file as an addition. gg polls `git status` every two seconds so the row
  follows work in other windows; `--no-status` turns that off.
- Colours stay put across a fetch: a new branch or a new commit on top of
  a known branch no longer shifts the colours of lines already on screen.
- Backups `git filter-branch` leaves under `refs/original/`, and git notes,
  are no longer drawn, so rewritten history drops out of the graph.
- Prebuilt binaries for Linux (x86_64, aarch64) and macOS (Intel, Apple
  silicon) on every release, with an `install.sh` that picks the right one.

## v0.1.0

First release: the graph, Space for the diff, checkout, branch delete,
fetch, clipboard, compact ages.
