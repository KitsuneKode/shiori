# Shiori (`kura`)

Fast, local-first visual file finder & retrieval engine for Linux (built for [`kuwai`](https://github.com/KitsuneKode/kuwai) as **Files (Shiori)** and compatible with Omarchy or any Wayland desktop). Ships both the `kura` / `shiori` CLI engine and the standalone GPUI `kura-ui` / `shiori-ui` panel.

## Architecture
- **Engine**: Single Rust binary + SQLite FTS5 + trigram fallback + open-frecency ranking (`~/.local/share/kura/index.db`). Zero resident daemon at idle.
- **Natural-language → filter chips**: Deterministic parser (`pdf`, `screenshot`, `from gmail`, `last week`, `in downloads`, `>5mb`, `hidden`).
- **Linux download origins**: Reads `user.xdg.origin.url` xattrs, Zen/Firefox `places.sqlite` (`moz_annos` read-only/immutable), and folder hints (`~/Downloads/Whatsapp`).
- **Lazy AC-only extraction**: `pdftotext` for PDFs and `nice -n 19 tesseract` for images/screenshots on AC power.
- **Duplicates**: `kura index` stores a BLAKE3 hash of each file's first 64 KB (the whole file when smaller), so `kura dups` groups by size and stored hash, then confirms with a full BLAKE3 hash.
- **Privacy**: `~/.local/share/kura` is `0700` and `index.db` (with its `-wal`/`-shm`) `0600`, enforced every time the index opens. API keys (`sk-…`, `ghp_…`, `github_pat_…`, `AKIA…`, `xox…-`, `AIza…`), JWTs, bearer tokens, `password=`/`api_key:` values and PEM private-key blocks are replaced with `[redacted]` before extracted or OCR'd text is stored.
- **Schema**: versioned with `PRAGMA user_version`. Opening an index from an older build adds the missing `path_tokens` column, redacts stored text, and rebuilds both FTS tables once. Triggers keep `files_fts` and `files_tri` in step with `files`.

## Usage
```sh
kura index              # index curated folders (Downloads, Documents, Pictures, Desktop, Notes)
kura index --ocr        # also OCR images/screenshots on AC power
kura search "pdfs from whatsapp last week"
kura search invoice cursor  # every word must match (name, path, source or text); ranked by BM25 + opens + recency
kura dups               # exact duplicates >= 64 KB
```

## kura-ui

`kura-ui` is the visual finder, drawn with [GPUI](https://gpui.rs) (`gpui 0.2.2`, Wayland only, no GTK) over `kura serve --stdio`. It lives in its own crate (`crates/kura-ui`), so the `kura` binary never links a toolkit. Its whole palette (light or dark mode, background, surface, text, dimmed text, border, selection, accent and an error colour) follows kuwai (`~/.local/state/kuwai/look/current/palette.json`), then Omarchy (`~/.config/omarchy/current/theme/colors.toml`), then a built-in dark palette with a `#ef7d4a` accent. Roles a palette leaves out are mixed from its background and text.

Type uses four sizes: 11 (captions, metadata, counts in Geist Mono's tabular figures), 13 (body), 15 (headings) and 18 (the search field). While `kura serve` starts, the panel shows a still skeleton of the list and preview. A failed query, a missing or broken index, or a dead backend shows an inline banner that stays until a later query succeeds or you dismiss it. A long query scrolls with the caret instead of clipping.

```sh
cargo build --release --workspace   # target/release/kura and target/release/kura-ui
kura-ui                             # open; run again (or `kura-ui toggle`) to close
```

One instance per session (`$XDG_RUNTIME_DIR/kura-ui.sock`); `kura serve` runs only while the panel is open, under `setpriv --pdeathsig TERM`.

| Key | Action |
| --- | --- |
| `↑` `↓` `PgUp` `PgDn` | Move the selection (`←` `→` too in the grid) |
| `↵` / `⇧↵` | Open / show in folder |
| `Space` | Quick Look (when the search is empty or after moving the selection); in the grid, the strip under the tiles shows the selection's name, type, size, age and folder |
| `Tab` | List ⇄ grid (the grid turns on by itself for images and screenshots) |
| `⌃C` / `⌃⇧C` | Copy the file / its path |
| `⌃D` | Find duplicates of the selection |
| `⌃⌫` | Move to Trash (only after moving the selection; otherwise it deletes a word) |
| `⌫` at the start | Turn the last filter chip back into text |
| `+ Type` `+ Source` `+ When` | Add a filter chip; `×` on a chip removes it |
| `⌥T` `⌥S` `⌥W` | Open the Type / Source / When menu (the underlined letter); `↑` `↓` choose, `↵` or `Space` adds, `←` `→` or `Tab` switch menus, `Esc` closes |
| `Esc` | Close Quick Look → clear the search → close |

GPUI 0.2.2 has no layer-shell surface, so `kura-ui` is an `xdg_toplevel` with app id `kura`, a transparent background and its own 16 px corners, and it closes when it loses focus. Give it a Hyprland window rule for class `kura`: float, center, size 880×560, no border, no rounding, no shadow, and optionally `stayfocused` and blur.

A trashed file leaves the index at once (`{"op":"trash","path":…}` on `kura serve`, honoured only when the file is gone from disk).

`vendor/xattr` is `xattr 0.2.3` (pulled in by GPUI's HTTP client) with `ENOATTR` mapped to `ENODATA`, which current `libc` no longer exports for Linux.

With `~/.config/kuwai/providers/kura.json`, type `f pdfs from whatsapp` directly in `kuwai` (`Super+A`).
