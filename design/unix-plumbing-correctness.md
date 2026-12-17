# Unix-plumbing correctness

Design notes for TODO.md section A (Unix-plumbing correctness). Implements the
standard Unix CLI baseline for `pipe-edit`.

## Broken-pipe handling

- `write_stdout` writes the final content (plus a trailing `\n` unless in
  single-line mode) and then flushes, so that a downstream reader closing the
  pipe (e.g. `pipe-edit | head`) surfaces as `io::ErrorKind::BrokenPipe` at a
  known point.
- `run()` maps `BrokenPipe` to exit code `0` (quiet success). This matches the
  convention of filter tools, where the consumer ending the pipe is not an
  error. `SIGPIPE` itself is ignored by Rust by default, so the error is
  delivered as an `Err` rather than killing the process.

## Exit codes

Documented in `--help` (clap `after_help`) and the README:

| Code | Meaning |
|------|---------|
| 0 | Success; output written to stdout/clipboard (also quiet broken-pipe exit) |
| 1 | Abort (Ctrl+C/Ctrl+Q/Ctrl+W, dialog Abort) or runtime failure |
| 2 | Usage error (invalid CLI arguments, clap's default) |

`main` returns `std::process::ExitCode`; the old `std::process::exit(1)`
mid-`main` is gone. Errors are reported to `stderr` (`error: …`), keeping
`stdout` reserved for data.

## Graceful clipboard errors

`get_clipboard_content` returns `Result<String, io::Error>` instead of
`.unwrap()`ing. On failure (e.g. no compositor), the user gets a friendly
message on `stderr` with actionable next steps (pipe input instead; install
`wl-clipboard` on Wayland or `xclip`/`xsel` on X11), and the process exits `1`.

## External signals (SIGINT/SIGTERM)

- Keyboard `Ctrl+C` is unaffected: crossterm raw mode disables `ISIG`, so it
  arrives as a key event and is handled by the editor as an abort (exit `1`).
- External signals are handled with `signal-hook`, registering flag-only
  handlers (async-signal-safe) before raw mode is enabled. The main loop polls
  `event::poll` with a short (50 ms) timeout and checks the flags, since
  crossterm reads from a background thread and a blocking `event::read()` would
  not be interrupted by our handler.
- On an external signal the loop breaks, the terminal is restored, and the
  signal is re-raised via `signal_hook::low_level::raise`, so the shell observes
  the conventional status (`128 + signal`, e.g. 143 for SIGTERM).
- Terminal restoration (raw mode + alternate screen) is owned by a
  `TerminalGuard` RAII type, so every exit path — normal completion, an error,
  or a signal — restores the terminal exactly once (restore is idempotent).
