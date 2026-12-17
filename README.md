# Shiori

Shiori is a local file and memory finder for Linux. It appears as **Files (Shiori)** in [kuwai](https://github.com/KitsuneKode/kuwai) and also runs on other Wayland desktops.

`kura` is the Rust crate, CLI and index directory name. `shiori` is a CLI alias. Both use the same index at `$XDG_DATA_HOME/kura/index.db` (default `~/.local/share/kura/index.db`). The GPUI panel is `kura-ui`, also called `shiori-ui`.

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
kura index --backfill=8 # instead, attempt at most 8 pending screenshots on AC
kura review             # image paths, coverage, provider and character count, no OCR text
kura exclude ~/Documents/draft.pdf    # remove one file from recall
kura exclude ~/Pictures/Private       # remove a folder and skip its descendants
kura include ~/Pictures/Private       # lift this rule, then run kura index
kura search "pdfs from whatsapp last week"
kura search invoice cursor  # every word must match (name, path, source or text); ranked by BM25 + opens + recency
kura dups               # exact duplicates >= 64 KB
kura search --json meetings budget   # meetings, dictations, notes and screenshots share one index
kura mcp                # read-only MCP memory server over stdio
```

## Exclusions and updates

`kura exclude PATH` immediately removes matching results from the local index and both search tables. Future scans skip the path and everything beneath it, even when you pass an excluded directory explicitly. A rule for `Private` leaves `Private2` alone. The originals stay on disk. Copies and renamed files outside the excluded path are eligible for indexing.

Rules cover regular files, screenshots, Reaper projects and meeting storage folders. Excluding a meeting database or dictation history also removes its virtual results. Excluding an OCR sidecar withholds the image text while keeping the filename searchable. `kura include PATH` removes only that rule. Other rules still apply. Run `kura index` to restore eligible results.

Reindexing refreshes changed content and removes deleted entries within the scanned roots and enabled sources. Run `kura index` once after upgrading to schema v4 to record the locations of external sources. Existing image exclusions carry over.

## Memory sources

A plain `kura index` (no folders given, or with `--sources`) also indexes, incrementally and read-only:

- **Screenshots with OCR**: an image's `<image>.ocr.json` or `<stem>.ocr.json` sidecar (`{text, lang, words: [{text, x, y, w, h}]}` or `{text}`) becomes the image's searchable text. Images under a shot folder are `screenshot`s. Folders: `KURA_SHOTS_DIR` (colon-separated), default `~/Pictures/Screenshots`.
- **Reaper capture notes**: every `notes.jsonl` under `KURA_REAPER_DIR` (default `$XDG_DATA_HOME/reaper/projects`) is one `note`.
- **Meetings**: `meetings/index.db` under `KURA_VOXTYPE_DIR` (default `$XDG_DATA_HOME/voxtype`), opened read-only. Transcript text comes from voxtype's own search table (edits applied, deleted lines gone), falling back to `transcript.json`. Each meeting is one `meeting` (`voxtype-meeting:<id>`).
- **Dictations**: the clean text of `history.jsonl` under `KURA_VOXTYPE_STATE_DIR` (default `$XDG_STATE_HOME/voxtype`). Entries marked `private`, `pp_private`, `sensitive_field`, `sensitive`, `secret`, `incognito` or a private mode are skipped, and so is any entry whose text matches a secret pattern. The raw transcript is never read into the index. Kura scans the full history. A later private, deleted or redacted revision removes the earlier result for that ID. If a line exceeds 8 MiB, Kura withholds all results up to that line because it cannot tell which take the line might revoke. It continues indexing later lines.

All stored text passes through `src/redact.rs`. `--no-sources` skips the kuwai cache, Reaper notes and voxtype. Adjacent OCR sidecars are part of the regular file walk, including for explicit directories.

### Screenshot recall

`kura index` checks existing screenshots, not just new files. It reads `$XDG_CACHE_HOME/kuwai/shots-index.db` (default `~/.cache/kuwai/shots-index.db`) read-only when sources are enabled. Only rows matching the screenshot's path, size and modification time qualify. A matching `has_secret` flag withholds text. Otherwise a Reaper sidecar takes precedence over cached OCR. Private, malformed, oversized, symlinked, mismatched or older sidecars block fallback rather than triggering another recognition attempt. Private Reaper media directories are not added to the walk.

On the next scan of the image, a changed image revision or OCR input replaces the indexed text and completion flag together. A replacement cannot reuse an unchanged sidecar or cache entry from the previous revision. Removing a sidecar clears its text unless another eligible source supplies text. A first scan cannot prove a legacy cache row belongs to an image replaced with identical size and mtime. Old image rows without revision information are refreshed once; local OCR may need another opt-in run.

`kura review` reports `searchable`, `empty`, `pending`, `withheld` or `excluded`. It lists exclusion rules alongside image coverage. Withheld images remain discoverable by filename. `--backfill=N` accepts 1–100 attempts per run; `--ocr` covers all images instead. Both use local `nice`, `timeout` (20 seconds) and Tesseract. Index stats count local `ocr_attempts` and newly `ocr_completed` images across providers.

For image text matches, CLI and stdio search return `match.field: "body"` and `ocr_source` (`sidecar`, `kuwai` or `tesseract`). MCP results expose `match_field` and `ocr_source`; filter-only queries have no matched field.

## MCP

`kura mcp` speaks JSON-RPC 2.0 MCP `2025-11-25` over stdio (`initialize`, `ping`, `tools/list`, `tools/call`, `resources/list`, `resources/templates/list`, `resources/read`). It opens the index read-only, never creates or migrates it, reopens it when `kura index` creates or replaces the file, and logs only to stderr. Every tool declares an `outputSchema` for its `structuredContent`. Tools:

- `kura_search`: `query`, optional `kind` (`all`, `file`, `screenshot`, `meeting`, `dictation`, `note`), `limit` (1–50, default 10), `path_prefix` and `since_days`.
- `kura_recent`: optional `kind` and `limit` (1–50, default 15), ranked by frecency.
- `kura_get_context`: `id` or `path` from a result, and `max_chars` (up to 8192, default 2000). Returns metadata and a redacted excerpt.

Resources (all `application/json`, redacted and bounded like the tools; an unknown uri or missing item is error `-32002`):

- `kura://status`: schema version, item counts by kind, newest item time and database size.
- `kura://recent` and `kura://recent/{kind}`: the 15 most recent items, optionally of one kind.
- `kura://item/{id}`: one item's context, as `kura_get_context` with the default 2000 characters.

```json
{ "mcpServers": { "kura": { "command": "kura", "args": ["mcp"] } } }
```

## kura-ui

`kura-ui` is the visual finder, drawn with [GPUI](https://gpui.rs) (`gpui 0.2.2`, Wayland only, no GTK) over `kura serve --stdio`. It lives in its own crate (`crates/kura-ui`), so the `kura` binary never links a toolkit.

The panel reads kuwai’s `palette.v1` mode and colors from `$XDG_RUNTIME_DIR/kuwai/palette.v1.json` first. It then tries `palette.v1.json` and legacy `palette.json` in `$XDG_STATE_HOME/kuwai/look/current/` (default `~/.local/state/kuwai/look/current/`). Missing or invalid palettes fall through to Omarchy’s `~/.config/omarchy/current/theme/colors.toml`, then the built-in dark theme. The panel prefers the opaque surface and derives dim text, borders and selection from the palette.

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
