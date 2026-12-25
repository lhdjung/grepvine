# grepvine.yazi

Search the current folder with [grepvine](https://github.com/lhdjung/grepvine) from inside [yazi](https://yazi-rs.github.io) (26.9.1 or later): file names, and the contents of text, PDFs, office files and more. Enter takes yazi to the selected file, or into the selected folder; Esc goes back to where you were.

Yazi's plugin functions still change between versions, so a yazi release after 26.9.1 may break this plugin. If that happens, run `ya pkg upgrade` to get the latest version of it, or [open an issue](https://github.com/lhdjung/grepvine/issues).

## Install

[Install grepvine](https://github.com/lhdjung/grepvine#install) first, then:

```sh
ya pkg add lhdjung/grepvine:grepvine
```

Then add keys to `~/.config/yazi/keymap.toml`. These replace yazi's own `s` and `S` searches:

```toml
[[mgr.prepend_keymap]]
on   = "s"
run  = "plugin grepvine -- --names"
desc = "Search files by name via grepvine"

[[mgr.prepend_keymap]]
on   = "S"
run  = "plugin grepvine -- --contents"
desc = "Search files by content via grepvine"
```

Yazi's own searches list all their hits inside yazi, for selecting several at once; grepvine returns one. To keep both, pick other keys.

After `--`, you can use grepvine's long options, such as `--both`, `--all` or `--glob=*.pdf`.
