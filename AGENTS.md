# AGENTS.md

**grepvine** is a terminal UI for interactively searching documents (text, PDF, office files, …) in the current directory, built on ripgrep-all (`rga`). It replaces a clunky fzf+rga shell function (`plans/ff.sh`). Full goals, decisions and status: `plans/ROADMAP.md`. Read it first.

## Layout

- `src/main.rs`: the whole app (Ratatui + crossterm). Keep it one file until it clearly hurts.
- `plans/`: roadmap and the old `ff` shell function.

## How it works

- Content search spawns `rga --json -- <query>` (only the per-file `end` records are parsed); name search spawns `rg --files` and filters basenames with a smart-case `regex`. Both stream into one list keyed by path.
- The preview runs a separate `rga --json -n -C 3` on the selected file only, so memory stays bounded and rga's cache keeps it fast.
- Every subprocess is wrapped in `Group`, whose `Drop` kills the whole process group (rga → rg → rga-preproc). Every job has an id; messages from replaced jobs are dropped.
- Results carry size and mtime (stat'ed in the reader threads) for sorting: hits (default), name, path, type, modified, size; Ctrl-S / click on the list title / `--sort`; Ctrl-R / `-r` reverses. The order is remembered in `~/.config/grepvine/sort` (`--sort` overrides it for one run). The selection follows its file across re-sorts once the user has moved it (`touched`), else stays on top.
- A finished search is cached per mode (`cache`); switching back with the same query restores it instead of searching again.
- Typing is debounced 100 ms, preview 50 ms. Event loop polls every 30 ms and drains all pending events per frame.
- Mouse capture is on (divider drag, pill clicks, wheel). Rects from the last draw are stored on `App` for hit-testing.
- Look: `THEMES` at the top of `main.rs` (truecolor roles: accent, hit, title, …; downsampled to xterm-256 when `COLORTERM` isn't truecolor). Built-in themes: grape (default, the user's pick: deep purple, matches in red like rga), lagoon, vintage, brass. Chosen via `--theme` > `$GREPVINE_THEME` > `~/.config/grepvine/theme` (written by Ctrl-T). The user wants it colorful and stylish (Bubble Tea-like), not grey, and not a copy of Charm's pink/purple. A new theme is just one more `Theme` entry.
- Query editing follows macOS text fields (⌥ word-wise, ⌘ line-wise) and Linux (Ctrl word-wise), plus the readline keys macOS terminals translate those into (Esc b/f, Esc DEL, Ctrl-U/W/K/A/E). Covered by the `mac_and_linux_editing_keys` test.

## What's next

Steps 1–7 of "Status" in `plans/ROADMAP.md` are done. Remaining items there are optional polish (hit navigation, fixed-string toggle, fuzzy filtering, …); ask the user before starting them.

## Conventions

- Minimal dependencies (currently ratatui, serde_json, regex, libc, unicode-width). Don't reimplement what rga already does.
- Startup time matters; no async runtime.
- `cargo test` and `cargo clippy` must be clean. The TUI can be smoke-tested by driving the release binary through a pty (e.g. Python's `pty.fork()`): send keys, render with `pyte` (and PIL for a PNG to actually look at colors), check for no leftover `rga`/`rg` processes. Stub `open` on PATH so tests don't launch apps.
- Requires `rga` and `rg` on PATH (`pdfinfo` optional, for PDF page counts).
