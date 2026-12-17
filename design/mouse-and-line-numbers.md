# Mouse support and line-number toggle

Design notes for TODO section B (editor functionality): **mouse support** and
the **line numbers toggle**.

## Line numbers toggle

`tui-textarea` (0.7) renders line numbers natively when a line-number style is
set:

- `textarea.set_line_number_style(style)` enables the gutter;
- `textarea.remove_line_number()` disables it.

State: a single `show_line_numbers: bool` on `App`, mirrored onto the textarea
on toggle. The gutter width (needed for mouse coordinate mapping) is
`num_digits(total_lines) + 2` — digits plus the two-cell margin the widget adds
(verified against `scroll.rs`, `widget.rs` and `highlight.rs` in tui-textarea
0.7.0).

**Keybinding: `Alt+N`** (editor and multi-cursor modes).

Rationale: `Alt`-prefixed chords already exist (`Alt+U` undo, `Alt+Up/Down`
move line), `Alt` is a reliable modifier across terminals, and `N` is mnemonic
for “numbers”. Note this shadows tui-textarea's default `Alt+N` = paragraph
forward, which the app never exposed in its help; acceptable trade-off.

## Mouse support

`tui-textarea` only consumes wheel events; click/drag must be implemented in the
app on top of crossterm's `Event::Mouse`.

Gestures (only in the editor / multi-cursor modes; ignored while the dialog,
help, or search overlay is open):

| Gesture | Action |
|---------|--------|
| Left click | Move primary cursor to the clicked position (exits multi-cursor mode) |
| Drag with left button | Select text between the press point and the current pointer |
| `Alt` + left click | Add an arbitrary cursor at the clicked position (multi-cursor mode) |
| `Alt` + drag | Add a **noncontiguous selection** from the click point to the release point; typing/deleting affects every selection |

`Alt+Click` is the “mouse click to add a cursor” path from TODO's multi-cursor
note, giving truly arbitrary (independent-column) cursor placement.

### `Alt` + drag selection

`Alt+Click` and `Alt+drag` share one press: the press anchors a selection at the
click point (primary cursor moved there, selection started) without committing
anything. State is held in an `AltDrag { anchor, original_primary, moved }`.

- If the pointer moves before release (`moved == true`), drag events extend the
  live selection; release **adds it as a new noncontiguous selection** in
  multi-cursor mode and restores the primary cursor to `original_primary` (the
  selection itself is kept).
- If the pointer never moves, release is a plain `Alt+Click`: the primary cursor
  is restored to `original_primary` and an arbitrary cursor is added at the
  anchor (the original single-click behavior).

This keeps one gesture family (`Alt` + mouse) doing two useful things — adding
cursors on click, selecting on drag — with the final result captured only on
mouse up as requested.

### Multi-cursor state: selections, not just cursors

To support editing that affects every noncontiguous selection, extra cursors
changed from `Vec<(usize, usize)>` to `Vec<CursorSelection>`, where each entry is

```rust
struct CursorSelection {
    pos: (usize, usize),        // active end of the selection (the cursor)
    start: Option<(usize, usize)>, // anchor; None = plain cursor
}
```

The primary cursor + selection remain in the `TextArea` itself. `Alt+drag`
(previously `Alt+Click`) adds a `CursorSelection::selected(anchor, active)`;
`Alt+Click` and `Alt+Shift+Up/Down` add `CursorSelection::plain(...)`.

### Editing all selections

`multi_cursor_edit(op)` (with `multi_cursor_insert_char`,
`multi_cursor_delete_char`, `multi_cursor_delete_next_char` wrappers — backspace
and forward-delete were previously missing from the multi-cursor key handler)
applies one edit to the primary and every extra cursor/selection:

1. Compute each cursor's edit as flat offsets (`offset_of`/`offset_to_pos`),
   replacing selections by the typed text or deleting them; a plain cursor
   inserts/deletes at its position (backspace deletes backward, forward-delete
   deletes toward the end of the buffer).
2. Apply edits from the bottom of the buffer upward, so already-applied edits
   (which sit below) never shift the coordinates of the ones still to come.
3. Afterward, compute each cursor's final offset from its base + the net delta
   of every edit that lies entirely before it (capped at the buffer length) and
   restore all cursors as plain cursors (selections are consumed by the edit).

Typing into a selection replaces it; backspace/forward-delete on a selection
delete it; on a plain cursor they delete one char as usual.

### Coordinate mapping

Screen → buffer coordinates need the viewport scroll offset, which
`tui-textarea` does **not** expose. We mirror it:

- Track `scroll_top: (u16, u16)` on `App` (initial `(0, 0)`).
- Each frame (end of `ui`), recompute it from the *previous* mirror value, the
  current cursor, and the inner content size using the exact same functions the
  widget's `render` uses (`next_scroll_top` in `widget.rs`, plus the line-number
  cursor adjustment in `scroll_top_col`). Because the widget recomputes its
  viewport from the same inputs on every render, the mirror stays in sync.
- Store the last-rendered inner content rect (`content_rect`) so event handling
  between draws maps against what is actually on screen.

Mapping formula (content rect `(x,y)`, scroll `(top_row, top_col)`, gutter width
`g`):

```
stream_col = screen_col - x + top_col
buffer_col  = max(stream_col - g, 0)
buffer_row  = max(screen_row - y + top_row, 0), clamped to the last line
```

Because the gutter is rendered as a prefix of each text row, subtracting `g`
from the “stream” column yields the correct buffer column even after horizontal
scrolling (the gutter scrolls off with the text).

### Scroll-mirror helpers (pure, unit-tested)

- `next_scroll_top(prev_top, cursor, len)` — copy of the widget's logic.
- `next_scroll_top_col(prev_top, cursor, width)` — copy of `scroll_top_col`,
  including the line-number cursor adjustment.
- `screen_to_buffer(...)` — the formula above, returning `None` for clicks
  outside the content rect.

## Deferred

- **Rectangular selection via mouse** (TODO mentions `Ctrl`/`Shift` + click +
  drag) is left as a follow-up; the gesture space is reserved and documented.
- Wheel scrolling is left to the existing keyboard navigation; tui-textarea's
  `scroll()` is cursor-coupled, so wiring the wheel would move the cursor too.
