# TODO

Legend: `[x]` done · `[~]` in progress / partial · `[ ]` backlog

## Status

- [x] **Exit non-zero to break pipelines if the user aborts the operation**
      - Aborting via `Ctrl+C` / `Ctrl+Q` / `Ctrl+W` or the dialog's *Abort*
        exits with status `1` (after restoring the terminal).
- [x] **PageUp / PageDown / Home / End navigation**
      - Covered by the `tui-textarea` defaults: `PageUp`/`PageDown` scroll by
        page; `Home`/`End` move to the start/end of the current line.
      - If document-level navigation is wanted, add `Ctrl+Home`/`Ctrl+End`.
- [~] **Multiple cursors**
      - Basic column-aligned (rectangular-ish) multi-cursor is implemented via
        `Alt+Shift+Up/Down`; edits apply to all cursors.
      - Remaining: truly *arbitrary* placement (independent columns per cursor,
        e.g. mouse click to add a cursor).
- [~] **Clipboard output (`--clipboard`)**
      - The flag and an `arboard` backend exist, but the selection is not
        persisted on Linux once the process exits; requires spawning a
        background process (e.g. `wl-clipboard`'s `wl-copy`) to hold the
        clipboard. See README caveats.

## Backlog

- [ ] Search within the document or confined to the selection if there is one
- [ ] Replace functionality, both one at a time and for all matches
- [ ] Add the ability to expand one match at a time (into cursors)
- [ ] Add the ability to expand the search selection to all matches
- [ ] Keyboard navigation via `Ctrl+Up` and `Ctrl+Down` to jump to blank lines between sections
- [ ] User customizable keybindings
- [ ] A GUI mode
- [ ] Filter lines, confine to selection if there is one, otherwise the whole document
- [ ] Sort lines, confine to selection if there is one, otherwise the whole document
- [ ] Deduplicate lines, confine to selection if there is one, otherwise the whole document
