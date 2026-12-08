# Shiori (`kura`)

Fast, local-first visual file finder & retrieval engine for Linux (built for [`kuwai`](https://github.com/KitsuneKode/kuwai) as **Files (Shiori)** and compatible with Omarchy or any Wayland desktop). Ships both the `kura` / `shiori` CLI engine and the standalone GPUI `kura-ui` / `shiori-ui` panel.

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

`kura-ui` is the visual finder, drawn with [GPUI](https://gpui.rs) (`gpui 0.2.2`, Wayland only, no GTK) over `kura serve --stdio`. It lives in its own crate (`crates/kura-ui`), so the `kura` binary never links a toolkit. Its accent follows kuwai (`~/.local/state/kuwai/look/current/palette.json`), then Omarchy (`~/.config/omarchy/current/theme/colors.toml`), then `#ef7d4a`.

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
| `+ Type` `+ Source` `+ When` | Add a filter chip; `×` on a chip removes it |
| `Esc` | Close Quick Look → clear the search → close |

GPUI 0.2.2 has no layer-shell surface, so `kura-ui` is an `xdg_toplevel` with app id `kura`, a transparent background and its own 16 px corners, and it closes when it loses focus. Give it a Hyprland window rule for class `kura`: float, center, size 880×560, no border, no rounding, no shadow, and optionally `stayfocused` and blur.

A trashed file leaves the index at once (`{"op":"trash","path":…}` on `kura serve`, honoured only when the file is gone from disk).

`vendor/xattr` is `xattr 0.2.3` (pulled in by GPUI's HTTP client) with `ENOATTR` mapped to `ENODATA`, which current `libc` no longer exports for Linux.

With `~/.config/kuwai/providers/kura.json`, type `f pdfs from whatsapp` directly in `kuwai` (`Super+A`).
