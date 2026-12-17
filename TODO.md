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
- [x] **Multiple cursors**
      - Column-aligned (rectangular-ish) multi-cursor via `Alt+Shift+Up/Down`;
        edits apply to all cursors.
      - Arbitrary placement (independent columns per cursor) via `Alt+Click`
        (mouse).
      - Noncontiguous selections via `Alt+drag`: typing / backspace / forward
        delete apply to every selection at once.
      - Remaining: rectangular (column-block) selection via keyboard/mouse.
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
- [x] **Mouse support** — click to place cursor / drag to select; `Alt+Click`
      adds an arbitrary cursor; `Alt+drag` adds a noncontiguous selection
      (typing/deleting affects all selections).
      Deferred: rectangular selection via mouse (see design notes).
- [x] **Line numbers toggle** — `Alt+N` toggles the gutter.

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
