# kura

Fast, local-first visual file finder & retrieval engine for Linux (first-party integration with `kuwai` via `kuwai-ext` and compatible with Omarchy / any Wayland desktop).

## Architecture
- **Engine**: Single Rust binary + SQLite FTS5 + trigram fallback + open-frecency ranking (`~/.local/share/kura/index.db`). Zero resident daemon at idle.
- **Natural-language → filter chips**: Deterministic parser (`pdf`, `screenshot`, `from gmail`, `last week`, `in downloads`, `>5mb`, `hidden`).
- **Linux download origins**: Reads `user.xdg.origin.url` xattrs, Zen/Firefox `places.sqlite` (`moz_annos` read-only/immutable), and folder hints (`~/Downloads/Whatsapp`).
- **Lazy AC-only extraction**: `pdftotext` for PDFs and `nice -n 19 tesseract` for images/screenshots on AC power.
- **Duplicates**: Size grouping → 64 KB BLAKE3 partial hash → full BLAKE3 hash.

## Usage
```sh
kura index              # index curated folders (Downloads, Documents, Pictures, Desktop, Notes)
kura index --ocr        # also OCR images/screenshots on AC power
kura search "pdfs from whatsapp last week"
kura dups               # exact duplicates >= 64 KB
```

## kura-ui

`kura-ui` is the visual finder: a GTK4 layer-shell panel over `kura serve --stdio`. It lives in its own crate (`crates/kura-ui`), so the `kura` binary never links GTK.

```sh
cargo build --release --workspace   # target/release/kura and target/release/kura-ui
kura-ui                             # open; run again (or `kura-ui toggle`) to close
```

One instance per session (`$XDG_RUNTIME_DIR/kura-ui.sock`); `kura serve` runs only while the panel is open, under `setpriv --pdeathsig TERM`.

| Key | Action |
| --- | --- |
| `↑` `↓` `PgUp` `PgDn` | Move the selection (`←` `→` too in the grid) |
| `↵` / `⇧↵` | Open / show in folder |
| `Space` | Quick Look (when the search is empty or after moving the selection) |
| `Tab` | List ⇄ grid (the grid turns on by itself for images and screenshots) |
| `⌃C` / `⌃⇧C` | Copy the file / its path |
| `⌃D` | Find duplicates of the selection |
| `⌃⌫` | Move to Trash (only after moving the selection; otherwise it deletes a word) |
| `⌫` at the start | Turn the last filter chip back into text |
| `Esc` | Close Quick Look → clear the search → close |

Hyprland blurs the panel with a layer rule on the `kura` namespace (`blur` + `ignorealpha`).

With `~/.config/kuwai/providers/kura.json`, type `f pdfs from whatsapp` directly in `kuwai` (`Super+A`).
