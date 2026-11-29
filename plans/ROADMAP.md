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

## Status

1. ✅ Query box → rga → file list (with hit counts) → quit.
2. ✅ File name search: `-c`/`-n`/`-b` flags (they add up: `-c -n` = `-b`); a "Search in: Contents | Names | Both" menu in the search box, switched with Tab / Shift-Tab; name matches highlighted.
3. ✅ Preview pane: per-file `rga --json -n -C 3 -m 300` for the selected file (debounced 50 ms), hits highlighted, `┈` between non-adjacent lines, PgUp/PgDn scroll. Name-only matches preview the start of the extracted text (`-e ^`).
4. ✅ Enter opens the selected file without quitting; Markdown inside an Obsidian vault opens via `obsidian://`.
5. ✅ Info bar: type badge, name, size, lines (text) or pages (PDF via `pdfinfo`), path; key hints / messages on the right. Type badges also in the list.
6. ✅ Look & feel: truecolor themes (grape = default: deep purple, soft violet, matches in red like rga; also lagoon, vintage, brass), switchable with `--theme`, `$GREPVINE_THEME` or Ctrl-T (remembered in `~/.config/grepvine/theme`), xterm-256 fallback; rounded borders, pill titles; mode menu sits right next to its `tab` hint and is clickable; text-field editing in the query (←/→, Home/End; macOS: ⌥←/→ ⌥⌫ word-wise, ⌘⌫ to line start; Linux: Ctrl+←/→ Ctrl+Backspace; readline Ctrl-A/E/U/K/W, Alt-B/F/D); resizable panels (drag the divider or Shift-←/→); mouse wheel scrolls list/preview; long paths are shortened from the left so the file name stays visible.
7. ✅ Sorting (hits, name, path, type, modified, size; Ctrl-S, click, `--sort`; Ctrl-R / `-r` reverses; remembered in `~/.config/grepvine/sort`) and per-mode result cache (switching back restores a finished search instantly).
8. ✅ Directories in name search (` DIR ` badge; a trailing `/` in the query, e.g. `plan/`, limits name search to folders, hinted on the empty screen; the preview lists the files inside; Enter opens it in Finder / the file manager). `-a`/`--all` and Ctrl-O (or a click on "all files") include ignored and hidden files, `.git` excluded. Startup check for `rga`/`rg` with install hint.
9. ✅ Polish: Shift-↓/↑ jump between hits in the preview (plain n/N would type into the query); Ctrl-L / `-F` / a click on `.*` matches the query as plain text; Ctrl-F fuzzy-filters the result list (fzf-style, in the list's bottom border; Esc clears it); double-click opens; sorting by size or date shows that column in the list instead of hit counts.
10. ✅ File patterns (`-g` / Ctrl-G, `--iglob` each, in the search bar's bottom border; bad globs turn it red); Ctrl-C stops a running search and keeps what it found; Ctrl-X / a click on the footer error lists every file rga couldn't read, with why; invalid regexes and empty results explain themselves in the list (with what to try next); preview wraps with continuation rows indented past the line numbers; brighter selection bar.
11. ✅ Editor-style match toggles, both off at start: `Aa` match case (Ctrl-Y, `-s`; off = always ignore case, replacing smart case) and `ab` whole words (Ctrl-D, `-w`), as pills next to `.*`.
12. ✅ Focused fields say how to leave them (`^g back to query · esc clear`, shorter when narrow); ⌥↑/↓ and the wheel scroll the list without moving the selection unless it would leave the view.
13. ✅ `terminal` theme (the terminal's 16 colors, for light backgrounds and custom schemes); everything changed in the TUI is remembered (mode, toggles, panel width, besides theme and sort), command-line options only for one run; tests no longer write the user's config.
14. ✅ The preview's top border counts hits (`12 hits · 3/9`, or `first 300 lines` at the cap), whatever the sort; field hints sit right after the field's text instead of at the far right.
15. ✅ Preview lines over 4 KB are cut around their first hit (a minified file's 5 MB line took 100 ms per frame, now 0.3 ms); mouse movement no longer redraws.

## Name

**grepvine** ("heard it through the grepvine"), chosen 2026-11-29. Published on crates.io as `grepvine` 0.1.0 the same day.
