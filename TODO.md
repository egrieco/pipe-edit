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

## Suggested: minimal completeness (Unix CLI standard)

Prioritized suggestions to bring the app up to a standard Unix CLI baseline.
Mark items `[x]` as they are implemented.

### A. Unix-plumbing correctness (highest priority)

- [x] **Broken-pipe handling** — `pipe-edit | head` should not panic when stdout
      closes early; catch `io::ErrorKind::BrokenPipe` and exit quietly.
- [x] **Graceful errors instead of panics** — `get_clipboard_content()` currently
      `.unwrap()`s (see TODO note in `src/main.rs`); report a friendly message to
      *stderr* and exit non-zero when no clipboard/compositor is available.
- [x] **Proper exit-code plumbing** — replace `std::process::exit(1)` mid-`main`
      with returning `std::process::ExitCode`; document exit codes in `--help`
      (`0` success, `1` abort/failure, `2` usage).
- [x] **Terminal restore on external signals** — restore raw mode + alternate
      screen when `SIGINT`/`SIGTERM` arrive from outside (not via `Ctrl+C`);
      wrap terminal setup in an RAII guard or use `signal-hook`/`ctrlc`.

### B. Editor functionality (high value, moderate effort)

- [ ] **Replace (single + all)** — largest functional gap; pairs with existing search.
  - [ ] Add a replacements field below the search field when replacement mode is active.
  - [ ] Preview the replacements when focus is on the replacements field.
- [ ] **Case-insensitive search toggle** — e.g. `Alt+C` in search mode.
- [ ] **Mouse support** — click to place cursor / select; also the natural path
      to arbitrary cursors (see backlog). Does `Alt` or `Ctrl` combined with click make more sense for enabling multiple selections. The other should enable rectangular selection (though maybe this should only happen if `Shift` is held as well.).
- [ ] **Line numbers toggle**: need to decide on a keybinding.

### C. CLI completeness

- [ ] **`doctor` subcommand** — verify clipboard backend prerequisites
      (`wl-clipboard`, `xclip`, …), report actionable install steps, exit
      non-zero when missing.
- [ ] **Shell completions** — `pipe-edit completions zsh|bash|fish|nushell`
      via `clap_complete`.
- [ ] **`--output <file>`** — write the result to a file in addition to
      stdout/clipboard.
- [ ] **Preserve input newline semantics** — offer `--no-newline` or detect the
      input's original ending instead of always appending `\n`.
