# AGENTS.md

**grepvine** is a terminal UI for interactively searching documents (text, PDF, office files, …) in the current directory, built on ripgrep-all (`rga`). It replaces a clunky fzf+rga shell function (`plans/ff.sh`). Full goals, decisions and status: `plans/ROADMAP.md`. Read it first.

## Layout

- `src/main.rs`: the whole app (Ratatui + crossterm). Keep it one file until it clearly hurts.
- `src/tests.rs`: its tests.
- `grepvine.yazi/`: the yazi plugin (Lua). It runs grepvine with stdout piped and goes to the printed path, so it depends on that and on exit code 130. `ya pkg` needs its `LICENSE`, `README.md` and `main.lua` to exist. Written for yazi 26.9.1; later versions may break it: in yazi's development version (December 2026), the bundled `fzf.lua`, which does the same job, uses `cx.tab` for `cx.active`, `fs.stat` for `fs.cha` and `spec.is_regular` for `spec.is_virtual`. Compare with that file when it breaks.
- `plans/`: roadmap and the old `ff` shell function.
- `README.md`: user-facing docs (install, flags, keys, settings), `docs/screenshot.png`. Update it with every user-visible change.

## How it works

Only what the code doesn't make obvious, and why. Read `main.rs` for the rest.

- **Content search** runs `rga --count-matches --null` (`PATH\0COUNT` lines), not `--json`, which prints every matching line (4.9 GB for `e` over 40k files). The preview runs `rga --json -n -C 3` on the selected file only. The match toggles go to rga as explicit flags both ways (`match_args`), so a ripgrep config with `--smart-case` can't change them.
- **Name search** filters the basenames of `rg --files` with the `regex` crate; folders are derived from those paths, so ignored ones stay out. The listing is reused for 30 s (`LISTING_TTL`). An empty query with file patterns lists the matching files (`browse`). Once a name search is done, `count_skipped` counts the matches among ignored and hidden files for the list's title; names only, as searching those files' contents is the slow part the default avoids.
- **Processes:** every child runs in its own process group (`Group`, killed on drop: rga → rg → rga-preproc) and is reaped in a thread, so one stuck in I/O can't freeze typing. Every job has an id; messages from replaced jobs are dropped. The groups don't get the terminal's SIGHUP, so `on_quit_signal` kills them, then dies at once on SIGHUP: crossterm 0.29 spins forever reading a closed tty.
- **The UI draws on `/dev/tty`**, not stdout, so `vim "$(grepvine)"` works: with stdout piped, Enter prints the path and quits (exit 130 when nothing was chosen). Don't call `Terminal::clear`: it asks the terminal for the cursor position (times out under pyte, slow over ssh). A new `Terminal` repaints everything instead (see `run_editor`).
- **State to keep consistent:** the results live in `results::Results`, whose fields are private so they only change through its methods (files append-only, `index` path → position, `order` and `view` indices into them). The list's selection counts its rows, so go through `selected()`. The per-mode cache is keyed by `search_key` (query, file patterns, toggles): a new setting that changes results goes there. The previous results stay on screen (`stale`) until the new search finds something; `searched` and `searched_args` are the query and match flags of the results shown (the preview uses them), `searching` those of the running search.
- **Speed (tested with 200k results):** new results are appended unsorted and re-sorted at most every 4× the last sort's cost; only the visible rows are built; preview lines over 4 KB are cut (`clip_line`: a 5 MB minified line took 100 ms per frame); the preview is wrapped once per preview, width and theme (`wrapped`: 2,000 long lines took 120 ms per frame) and only its visible rows are drawn; the loop redraws only when something changed (`dirty`, not on mouse movement). Keep all of these, or typing lags.
- **Keys:** crossterm reads ⌥↓ sent as `Esc Esc [ B` (Option as Meta) as Esc, `[`, `B`, and Esc quits, so an Esc in the same read as another key becomes Alt+that key (`csi_key`). Text fields follow macOS (⌥ word-wise, ⌘ line-wise) and Linux (Ctrl word-wise), plus the readline keys terminals translate those into (`mac_and_linux_editing_keys` test). No Alt+letter shortcuts (see ROADMAP's decisions): the toggles are behind Ctrl-O (`choosing`). Keys are listed in the README only, not in `USAGE`.
- **rga's stderr** is boiled down by `read_errors` for the footer and the Ctrl-X list. Errors show even when there are results, or unreadable PDFs would vanish silently.
- **Settings** changed in the TUI are saved one word at a time (`remember`), so command-line options, which apply to one run, never get saved. `config_file` is None in tests, so they can't touch the user's settings.
- **Look:** `THEMES` at the top of `main.rs`; grape (the default) is the user's pick. The user wants it colorful and stylish (Bubble Tea-like), not grey, and not a copy of Charm's pink/purple. A new theme is one more `Theme` entry. Narrow windows drop menu hints, columns and titles in steps rather than squeeze the query or paths under 16 cells.
- Non-UTF-8 file names aren't found by name: output lines that aren't UTF-8 are skipped.

## What's next

Nothing is planned. Ask the user before starting anything new.

## Conventions

- Minimal dependencies (currently ratatui, serde_json, regex, libc, unicode-width). Don't reimplement what rga already does.
- Startup time matters; no async runtime.
- `cargo test` and `cargo clippy` must be clean (CI runs both on macOS and Linux: `.github/workflows/ci.yml`). Let chains need Rust 1.88 (`rust-version`). Tests that run child processes take `serial()`: the quit-signal test kills every registered process group. The TUI can be smoke-tested by driving the release binary through a pty (e.g. Python's `pty.fork()`; set a window size with `TIOCSWINSZ`, a 0×0 pty draws nothing; keep reading the pty, also while waiting for it to exit, or the app blocks on output): send keys, render with `pyte` (and PIL for a PNG to actually look at colors), check for no leftover `rga`/`rg` processes. Stub `open` on PATH and point `EDITOR` at a stub so tests don't launch apps.
- Requires `rga` and `rg` on PATH (`pdfinfo` optional, for PDF page counts); `main` checks PATH for them before starting the TUI (a few stat calls, unmeasurable). They are run, not bundled: rga needs external tools (pdftotext, pandoc) anyway, isn't built as a library, and is AGPL.
