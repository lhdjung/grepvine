# grepvine

Search everything in a folder (text, PDFs, Word and other office files, e-books, archives) from one fast terminal UI. Matching files appear on the left as you type, and the matches inside the selected file on the right. Press Enter to open a file; grepvine stays open so you can keep going.

![grepvine searching for "grape" in contents and names](docs/screenshot.png)

grepvine is built on [ripgrep-all](https://github.com/phiresky/ripgrep-all) (`rga`), so it reads every format rga can read.

## Install

grepvine runs on macOS and Linux (not Windows). It needs `rga` and `rg` on your PATH:

```sh
brew install ripgrep-all ripgrep    # macOS
```

On Linux, see [rga's install instructions](https://github.com/phiresky/ripgrep-all#installation). Optionally install `pdfinfo` (part of poppler) to see page counts for PDFs.

Then install grepvine with Rust's `cargo`:

```sh
cargo install grepvine
```

Or build it from a checkout of this repository with `cargo install --path .`.

## Usage

```sh
grepvine                  # start empty, then type
grepvine "invoice 2024"   # start with a query
grepvine -n report        # search file names
grepvine -g '*.pdf' tax   # search only PDFs
grepvine -g .rs           # list all Rust files
vim "$(grepvine)"         # pick a file for another command
```

When grepvine's output goes to a pipe or a `$(…)`, Enter prints the selected path and quits instead of opening the file, as fzf does. Quitting without choosing exits with status 130, so `f=$(grepvine) && vim "$f"` does nothing then.

| Flag | |
|---|---|
| `-c`, `--contents` | search file contents (default) |
| `-n`, `--names` | search file and folder names |
| `-b`, `--both` | search both (same as `-c -n`) |
| `-a`, `--all` | include ignored and hidden files |
| `-F`, `--fixed-strings` | match the query as plain text, not as a regular expression |
| `-s`, `--case-sensitive` | match case (otherwise case is ignored) |
| `-w`, `--word-regexp` | match whole words only |
| `-g`, `--glob GLOB` | search only files matching GLOB, e.g. `'*.pdf'`; `'!*.log'` skips files (see "Which files") |
| `--sort KEY` | `hits` (default), `name`, `path`, `type`, `modified` or `size` |
| `-r`, `--reverse` | reverse the sort order |
| `--theme NAME` | `grape` (default), `lagoon`, `vintage`, `brass` or `terminal` |

Options can also be written as `--sort=size`, and short ones combined: `-nr`, `-g*.pdf`.

## Searching

- **What to search:** Contents, Names or Both, shown in the menu at the top right. Switch with Tab / Shift-Tab or a click. Results you switch away from are kept: switching back with the same query shows them again instantly.
- **Queries** are regular expressions, as in ripgrep: `grape|wine`, `report.*2024`, `\bvine\b`. Matching ignores case. A space is just a character: `invoice 2024` finds that phrase, not files with both words.
- **Plain text:** press Ctrl-O then `r`, click `.*`, or start with `-F` to match the query literally, so `(draft)` or `c++` find exactly that. The `.*` pill is lit while the query is a regular expression. If the query isn't a valid regular expression, the search bar turns red and the list says why.
- **Match case, whole words:** Ctrl-O then `c` (or a click on `Aa`, or `-s`) matches case, so `Plan` doesn't find `plan`. Ctrl-O then `w` (or a click on `ab`, or `-w`) finds whole words only, so `plan` doesn't find `plans` or `explanation`. Both are off at start and lit while on; in a narrow window, their pills only show while they're on.
- **Filtering the results:** Ctrl-F moves the cursor to the filter at the bottom of the list, which narrows the results without searching again. It matches letters in order anywhere in the path, as in fzf: `rdmp` finds `plans/ROADMAP.md`; several words must all match. Ctrl-F goes back to the query and keeps the filter; Esc clears it. The right end of the field says so while it has the cursor.
- **Name search** matches the file or folder name, not the folders above it. End the query with `/` to find only folders: `plan/` finds `plans/`, and `/` alone lists all folders. Selecting a folder previews the files inside it. To stay fast, name search reuses the list of files for 30 seconds, so a file created meanwhile can take that long to show up by name.
- **Which files:** like ripgrep, grepvine skips files listed in `.gitignore` and hidden files (names starting with a dot). Press Ctrl-O then `a`, click "all files", or start with `-a` to include them. `.git` folders always stay out. When a name search (Names or Both) leaves out matches that are ignored or hidden, the top of the list says how many, e.g. `+1 in ignored or hidden files ^o a` (in a narrow window `+1 skipped ^o a` or just `+1 ^o a`). Matches in the contents of such files aren't counted.
- **File patterns:** Ctrl-G moves the cursor to "files" at the bottom of the search bar (or start with `-g`). Patterns there limit the search to matching files, in contents and names: `*.pdf` searches only PDFs, `*.pdf *.docx` both, `!*.log` everything but log files, `!old/` skips folders named `old`. They're globs as in `.gitignore`, separated by spaces, ignoring case; a bare extension like `.pdf` means `*.pdf`. With an empty query they list every matching file, so `.rs` alone shows all Rust files (folders aren't listed then). Unlike the filter, they make a search faster, because other files aren't read at all. Ctrl-G goes back to the query; Esc clears them. The right end of the field says so while it has the cursor.

When nothing is found, the list suggests what to try: ignoring case or matching parts of words (if those are on), another mode, including ignored and hidden files, or changing the file patterns.

The preview shows up to 300 matching lines with 3 lines of context around each; Shift-↓ and Shift-↑ jump to the next and previous match. Its top border shows how many hits the file has and which matching line you're at, e.g. `12 hits · 3/9` (lines, so it can be fewer than the hits), or `first 300 lines` when the preview stops short. Very long lines (minified code, for example) are cut to 4 KB around their first match. For a file that only matched by name, it shows the start of the file. The bar at the bottom shows the file type, size, number of lines (text) or pages (PDF), and the path.

If rga can't read some files, for example because `pdftotext` isn't installed or a PDF is broken, the bar at the bottom says so after the search. Ctrl-X (or a click on that message) lists every such file with the reason, e.g. pdftotext's "Couldn't read xref table"; Esc closes the list. The preview of such a file says why too.

While a new search runs, the previous results stay until the first new one comes in. A long search can be stopped with Ctrl-C (the list title says "searching… ^c stops"); what was found so far stays. Ctrl-C again quits.

## Opening files

Enter (or a double-click) opens the selected file in its default app (`open` on macOS, `xdg-open` on Linux), or a folder in Finder or your file manager. Markdown notes inside an [Obsidian](https://obsidian.md) vault open in Obsidian instead, since vault notes aren't meant to be opened on their own. grepvine finds vaults by their `.obsidian` folder.

Ctrl-V opens the selected file in your editor (`$VISUAL`, else `$EDITOR`, else `vi`) at the match the preview's border counts as current, so Shift-↓ to a match, then Ctrl-V. grepvine passes the line as `FILE:LINE` to fresh, Helix, Sublime Text and Zed, as `-g FILE:LINE` to VS Code and Cursor, and as `+LINE` to the rest (vi, Vim, Neovim, nano, Emacs, micro, …). A terminal editor takes over the window; grepvine comes back when you quit it.

## In yazi

A plugin for the file manager [yazi](https://yazi-rs.github.io) opens grepvine in the current folder; Enter then takes yazi to the selected file or into the selected folder. Install it with `ya pkg add lhdjung/grepvine:grepvine`, then add the keys from [its README](https://github.com/lhdjung/grepvine/tree/master/grepvine.yazi).

## Keys

| Key | |
|---|---|
| Enter, double-click | open the selected file (print its path and quit, when the output is piped) |
| Ctrl-V | open the selected file in your editor, at the current match |
| ↑ ↓ (or Ctrl-P, Ctrl-N) | select the previous or next result |
| ⌥↑ ⌥↓ (Alt-↑ Alt-↓) | scroll the list; the selection stays unless it would scroll out of view |
| Shift-↓ Shift-↑ | jump to the next or previous match in the preview |
| PgUp, PgDn | scroll the preview |
| Ctrl-F | filter the results (again: back to the query; Esc clears the filter) |
| Ctrl-G | edit the file patterns (again: back to the query; Esc clears them) |
| Ctrl-O, then `c` `w` `r` `a` | toggle match case (`Aa`), whole words (`ab`), regular expression (`.*`), all files; while it waits for the letter, each toggle shows its letter, and Esc cancels |
| Tab, Shift-Tab | switch between Contents, Names and Both |
| Ctrl-L | repaint the screen |
| Ctrl-X | list the files rga couldn't read |
| Ctrl-S | next sort order |
| Ctrl-R | reverse the sort order |
| Ctrl-T | next color theme |
| Shift-← → | make the file list narrower or wider |
| Esc, Ctrl-C | quit (Esc clears the filter or the file patterns first while they have the cursor; Ctrl-C stops a running search first); Ctrl-D quits too while the query is empty |

**Editing the query** (or the filter, or the file patterns) works like a text field:

| | macOS | Linux |
|---|---|---|
| move by character | ← → | ← → |
| move by word | ⌥← ⌥→ | Ctrl-← Ctrl-→ |
| delete the word before the cursor | ⌥⌫ | Ctrl-Backspace, Ctrl-W |
| delete to the start | ⌘⌫ | Ctrl-U |
| delete the character after the cursor | Fn-⌫, Ctrl-D | Delete, Ctrl-D |
| delete to the end | Ctrl-K | Ctrl-K |
| jump to the start or end | ⌘← ⌘→, Home, End | Home, End |

Pasting puts the text into the field with the cursor; line breaks and tabs in it become spaces, so a pasted line never opens a file.

Readline keys work everywhere: Ctrl-A, Ctrl-E, Ctrl-U, Ctrl-K, Ctrl-W, Ctrl-D, Alt-B, Alt-F, Alt-D. On macOS, the ⌥ and ⌘ shortcuts depend on the terminal translating them into those keys. Ghostty does this by default for ⌘⌫, ⌘←/→ and ⌥←/→; if ⌥⌫ deletes only one character, add `keybind = alt+backspace=text:\x1b\x7f` to Ghostty's config. In iTerm2 and Terminal.app, set Option to act as Meta (Esc+) for the ⌥ shortcuts; ⌘ shortcuts there need custom key mappings, so use Ctrl-U, Ctrl-A and Ctrl-E instead. If Backspace deletes a whole word, your terminal sends Ctrl-H for it (which is Ctrl-Backspace on Linux); set it to send `^?` (DEL) for Backspace.

**Mouse:** click a result to select it, double-click to open it; click Contents, Names, Both, `Aa`, `ab`, `.*`, "all files" or the sort label to change them; click an error at the bottom to list the files rga couldn't read; drag the line between the two panels to resize them; scroll the list or the preview with the wheel or touchpad (scrolling the list keeps the selection, as ⌥↑ ⌥↓ do). To select text, e.g. a path in the bottom bar, hold Shift while dragging (Option in iTerm2, Fn in Terminal.app), as grepvine takes over the mouse otherwise.

## Settings

- **Sorting:** by number of hits (default), name, path, type (folders first, then by extension), last modified (newest first) or size (largest first). Sorting by date or size shows it in the list in place of the hit count (the preview's border still shows the hits). The selection stays on its file when the order changes.
- **Themes:** `grape` (deep purple, matches in red), `lagoon`, `vintage` and `brass` are made for dark terminals; in terminals without true color they're approximated with 256 colors. `terminal` uses the terminal's own 16 colors instead, so it follows its color scheme, light or dark (how good it looks depends on that scheme; dim text uses "bright black", which a few schemes make nearly invisible). In narrow terminals the menu at the top drops its key hints to leave room for the query.
- **Remembered between runs:** whatever you change in grepvine: the theme (Ctrl-T), sort order (Ctrl-S, Ctrl-R), what to search (Tab), the toggles (`Aa`, `ab`, `.*`, "all files") and the width of the panels, in `~/.config/grepvine/` (or `$XDG_CONFIG_HOME/grepvine/`). Options given on the command line (`--theme`, `$GREPVINE_THEME`, `--sort`, `-c`, `-n`, `-b`, `-a`, `-F`, `-s`, `-w`) apply to that run only and aren't remembered. The query, filter and file patterns aren't remembered.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

grepvine runs `rga` and `rg` as separate programs and doesn't include their code; they keep their own licenses.
