# Roadmap

This project wraps ripgrep-all (rga) in a full-fledged TUI. rga itself is great, but it doesn't offer good ergonomics interactively; it just prints to the terminal.

## General

The TUI searches text files, PDFs, office docs, and so on, just like rga. It has a selector interface that shows the documents with hits on the left and the text with highlighted hits on the right, broadly similar to the fzf integrations on the rga readme page: https://github.com/phiresky/ripgrep-all

Manually integrating rga with fzf is clunky. `ff.sh` holds the Bash function this replaces (now patched so Enter opens a file without closing fzf). It has a special carveout for Obsidian, because Obsidian notes are not meant to be opened individually from outside Obsidian. The TUI needs that carveout too.

## Wishlist

1. Nice, stylish TUI for an extremely fast search through all docs in the current directory.
2. Search using rga or better.
3. Selector interface broadly similar to fzf though not tied to specifics.
4. Display info about the selected file: name, type, size, length (lines for text files, pages for PDFs), possibly more. File type must stay visible even when the name is truncated.
5. Search file names as well as file contents. Mode chosen by CLI flag and switchable inside the TUI: names only, contents only, or both.
6. Opening a file must not close the TUI.
7. Startup time must not be noticeable.

## Decisions

- **Language/framework:** Rust + Ratatui (crossterm backend). Rust starts in a few ms; the real latency is rga itself. No async runtime: one reader thread per subprocess, results over `std::sync::mpsc`.
- **Content search:** spawn rga instead of reimplementing extraction, so we get every rga adapter plus rga's extraction cache for free. The search runs `rga --count-matches --null` (file and hit count only: `--json` would also print every matching line, gigabytes for a common letter over a big folder); the preview runs `rga --json -n` on the selected file alone for the lines and match offsets. PDF lines come prefixed with `Page N:`.
- **Name search:** `rg --files` (same file set as rga: respects .gitignore, skips hidden), filtered in-process by the `regex` crate on the basename, matching like rga (case ignored unless `-s`, whole words with `-w`).
- **rga is run, not bundled:** it shells out to pdftotext, pandoc etc. anyway, has no stable library API, and is AGPL. grepvine checks PATH for `rga`/`rg` at startup instead.
- **Process handling:** debounce typing (100 ms), tag results with a search generation, and kill the previous search's whole process group (rga spawns rg, which spawns rga-preproc).
- **Icons:** terminals can't draw bundled images without kitty/sixel; use colored text badges (` PDF `), optionally Nerd Font glyphs.
- **Obsidian:** detect vaults by walking up to a `.obsidian/` directory instead of treating every `*.md` as a vault note; open via `obsidian://open?path=…`.
- **Page counts:** `pdfinfo` for the selected PDF only; none for office docs.
- **Keys:** no Alt+letter shortcuts: on macOS, Option types characters (on a German layout ⌥L is `@`, ⌥8 `[`), and the user keeps it that way. The match toggles, rarely used, sit behind Ctrl-O (then `c` `w` `r` `a`); Ctrl-D and Ctrl-L keep their shell meanings (delete forward or quit, repaint). The README is the one list of keys; `--help` lists the flags and links to it.

## Status

Everything in the wishlist is done, plus two rounds of review fixes. The README says what grepvine does, `git log` when and why each part came. Nothing is planned; ask the user before starting something new.

## Name

**grepvine** ("heard it through the grepvine"), chosen 2026-11-29. Published on crates.io as `grepvine` 0.1.0 the same day.
