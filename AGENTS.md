# AGENTS.md

**grepvine** is a terminal UI for interactively searching documents (text, PDF, office files, …) in the current directory, built on ripgrep-all (`rga`). It replaces a clunky fzf+rga shell function (`plans/ff.sh`). Full goals, decisions and status: `plans/ROADMAP.md`. Read it first.

## Layout

- `src/main.rs`: the whole app (Ratatui + crossterm). Keep it one file until it clearly hurts.
- `plans/`: roadmap and the old `ff` shell function.
- `README.md`: user-facing docs (install, flags, keys, settings), `docs/screenshot.png`. Update it with every user-visible change.

## How it works

- Content search spawns `rga --count-matches --null -- <query>` (`PATH\0COUNT` lines; `--json` would also print every matching line, 4.9 GB for `e` over 40k files); name search filters the basenames of `rg --files` with a smart-case `regex`. The listing is kept in `listing` for 30 s (`LISTING_TTL`; Ctrl-O drops it): the next name searches filter it in a thread (`filter_listing`, stops once `current` moves on) instead of walking again; directories are derived from those paths (each ancestor once), so ignored ones stay out. A trailing `/` in the query limits name search to folders (contents search still gets the literal query, so `https://` works). Both stream into one list keyed by path. `--all` / Ctrl-O adds `--no-ignore --hidden --glob=!.git` to both, and the file patterns (`globs`, `-g` / Ctrl-G, split on spaces) add an `--iglob` each (see `App::command`). rg's stderr is read too, but only for a bad glob (`GLOB_ERROR`; `glob_cause` turns it into `glob_error`); otherwise it just lists unreadable dirs.
- The preview runs a separate `rga --json -n -C 3` on the selected file only, so memory stays bounded and rga's cache keeps it fast. For a directory it lists the files inside (`rg --files DIR`, capped at 1000).
- Ctrl-C while `pending > 0` stops the search (`stop_search`: kills the jobs, new search id so late messages are dropped, `stopped` keeps the partial results out of the mode cache); otherwise it quits.
- Every subprocess is wrapped in `Group`, whose `Drop` kills the whole process group (rga → rg → rga-preproc). Every job has an id; messages from replaced jobs are dropped.
- Signals: the groups don't get the terminal's SIGHUP, so `on_quit_signal` kills the registered groups (`GROUPS`) itself. On SIGHUP it then dies at once: crossterm 0.29's mio source spins forever reading a closed tty, so the event loop can never be relied on after a hangup. SIGTERM/SIGINT set `QUIT` and exit through the loop, restoring the terminal.
- `files` is append-only (so `index`, path → position, never changes); sorting sorts `order`, indices into `files`.
- Results carry size and mtime (stat'ed in the reader threads) for sorting: hits (default), name, path, type, modified, size; Ctrl-S / click on the list title / `--sort`; Ctrl-R / `-r` reverses. The order is remembered in `~/.config/grepvine/sort` (`--sort` overrides it for one run). The selection follows its file across re-sorts once the user has moved it (`touched`), else stays on top.
- A finished search is cached per mode (`cache`); switching back with the same query restores it instead of searching again. Ctrl-O and Ctrl-L (fixed strings, `-F`) clear the cache.
- The list shows `view`: indices into `files` that pass the fuzzy filter (`fuzzy_match`, fzf-style subsequence per word, smart case), rebuilt after every sort and filter edit; new results are appended to it. `list`'s selection and offset count rows of `view`, so go through `selected()`.
- Shift-↓/↑ jump between hit lines in the preview (`jump_to_hit` counts rows of `preview_rows`, which wraps lines itself (`wrap`) so continuation rows stay right of the line numbers; Paragraph's wrapping can't indent). Double-click opens. Sorting by size or date shows that column instead of hit counts (`short_date`: `ls -l` style, via `localtime_r`).
- Big result sets (tested with 200k): new results are appended unsorted and re-sorted at most every 4× the last sort's cost while a search runs (`unsorted`, `sort_cost`); `draw_list` builds only the visible rows. Keep both, or typing lags.
- Typing is debounced 100 ms, preview 50 ms (300 ms while a search streams in and the untouched top row keeps changing). The event loop polls every 30 ms, drains all pending events, and redraws only when something changed (`dirty`: an event, a job message, a started search/preview, an expiring note). Idle, it only wakes for the 30 ms poll; it draws and writes nothing.
- rga's stderr is read; `read_errors` boils it down to "couldn't read FILE and N more files: CAUSE" (the innermost "Caused by" line that says something) or the last line, and lists every unread file with what its tool said last (else its innermost cause) as `Msg::Unread` → `unread`, shown over the panels by Ctrl-X or a click on the footer error (`draw_unread`, modal: arrows scroll, other keys close it and still act). It's shown in the footer after every search that had errors (with results too, or unreadable PDFs would vanish silently), and in the preview pane when the preview is empty. Footer messages: `notify` (expires after 3 s) or `error` (stays until the next search).
- Output lines that aren't UTF-8 are skipped (only `rg --files` prints raw bytes), so non-UTF-8 file names aren't found by name.
- The search bar's menu (`search_menu`) gets narrower in steps so the query keeps at least 16 cells (8 before the menu goes): key hints go first, then "all files" becomes "all". Its click areas (`buttons`) are measured from the spans actually drawn.
- The list drops the date/size/hit column when it would leave the path under 16 cells, and the sort order in its title when it would crowd out the count. A finished search with nothing to show says so ("No matches." / "Nothing passes the filter.").
- Mouse capture is on (divider drag, pill clicks, wheel). Rects from the last draw are stored on `App` for hit-testing.
- Look: `THEMES` at the top of `main.rs` (truecolor roles: accent, hit, title, …; downsampled to xterm-256 when `COLORTERM` isn't truecolor). Built-in themes: grape (default, the user's pick: deep purple, matches in red like rga), lagoon, vintage, brass. Chosen via `--theme` > `$GREPVINE_THEME` > `~/.config/grepvine/theme` (written by Ctrl-T). The user wants it colorful and stylish (Bubble Tea-like), not grey, and not a copy of Charm's pink/purple. A new theme is just one more `Theme` entry.
- An invalid query (`query_error`, checked once with the `regex` crate in `start_search`) or glob turns the search bar (or its "files" field) red, and `empty_list_note` says why in the list. It also suggests what to try after a search that found nothing (other mode, Ctrl-O, the globs).
- Text fields are `Input`s (the query, the list filter that Ctrl-F focuses and the globs that Ctrl-G focuses, both in a panel's bottom border via `field_title` / `draw_field`; `focus`); keys the app doesn't claim go to `Input::edit`. Editing follows macOS text fields (⌥ word-wise, ⌘ line-wise) and Linux (Ctrl word-wise), plus the readline keys macOS terminals translate those into (Esc b/f, Esc DEL, Ctrl-U/W/K/A/E). Covered by the `mac_and_linux_editing_keys` test.

## What's next

Everything in "Status" in `plans/ROADMAP.md` is done. Ask the user before starting anything new.

## Conventions

- Minimal dependencies (currently ratatui, serde_json, regex, libc, unicode-width). Don't reimplement what rga already does.
- Startup time matters; no async runtime.
- `cargo test` and `cargo clippy` must be clean (CI runs both on macOS and Linux: `.github/workflows/ci.yml`). Let chains need Rust 1.88 (`rust-version`). Tests that run child processes take `serial()`: the quit-signal test kills every registered process group. The TUI can be smoke-tested by driving the release binary through a pty (e.g. Python's `pty.fork()`; set a window size with `TIOCSWINSZ`, a 0×0 pty draws nothing; keep reading the pty or the app blocks on output): send keys, render with `pyte` (and PIL for a PNG to actually look at colors), check for no leftover `rga`/`rg` processes. Stub `open` on PATH so tests don't launch apps.
- Requires `rga` and `rg` on PATH (`pdfinfo` optional, for PDF page counts); `main` checks PATH for them before starting the TUI (a few stat calls, unmeasurable). They are run, not bundled: rga needs external tools (pdftotext, pandoc) anyway, isn't built as a library, and is AGPL.
