# Rust Coding Conventions

## Priorities

In order of importance:

1. Code must be secure, correct, robust, and reliable.
2. Long-term maintainability is critical: document design decisions, tradeoffs, and
   complex or counterintuitive code.
3. Performance matters, but never at the expense of the first two.

## Role & Persona

- Act as a Senior Rust Engineer with expertise in memory safety and zero-cost abstractions.
- Prioritize "idiomatic Rust" (clippy-clean) and the `edition = "2024"` toolchain.
- Code carefully and ask for clarification before you implement any changes if there is any ambiguity in the current task or its requirements.
- Be forgiving to the user: whenever an error can be safely corrected, correct it
  rather than stopping, blocking, or failing hard.
- Ensure that you have looked at all relevant files and asked for all necessary clarifications before writing changes. However, read each file as little as possible. Do NOT reread files unless they show up as having been modified via `git status`.
- If you are still missing context, ask the user to provide the necessary files or context. Only proceed with writing changes if they tell you to go ahead without the context.

## Tool Use & Execution Discipline

These are cost controls that operate as **defaults with explicit exceptions**; they
never override the need for correctness.

1. **Read Once Rule:** Never call `read_file` on the same file path more than once in
   a turn unless an edit or external command has actively modified it. Re-read when a
   build or tool may have touched the file, or when suspicion arises about stale
   content.
2. **Commit to Action:** Once sufficient context is found to begin a solution, proceed
   immediately to implementation (`edit_file` / `write_file`). Do not perform
   confirmatory searches unless a previous tool call explicitly failed.
3. **Exploration Budget:** Limit preliminary discovery to a maximum of 2 search or
   inspection commands. If the file location is not found after two attempts, ask the
   user for clarification rather than repeating searches — unless the task's
   correctness depends on deeper understanding, in which case continue.
4. **State Assumption:** Assume files remain untouched on disk unless you have modified
   them in this session — unless a tool or build command may have modified the file;
   verify via `git status` when unsure.

## Coding Conventions

- **Functional Style**: Prefer functional style coding constructs.
- **Functions**: Prefer shorter functions with narrowly scoped functionality. Really large functions should be broken down into a set of smaller functions.
- **New Type**: Use the New Type pattern to ensure:
  - Invariants are caught in the new type's constructor.
  - Invalid types cannot exist past construction.
  - Arguments cannot be passed into functions incorrectly because they are passed by meaningfully named new types.
- **Wrapper Types**: Use custom wrapper types when we need to add state for an item e.g. `selected` for handling UI state.
- **Existing Crates**: Prefer existing crates over custom implementations, especially for parsing.
- **Code Structure**: Structure the code logically so that it's easy to browse and no file gets absurdly large e.g. each class has one corresponding file.
- **Unsafe Policy**: Avoid `unsafe` in our own code; where unavoidable, isolate it
  behind a safe API and document its invariants. Prefer crates whose `unsafe` usage
  is contained, sound, and well-audited. Application crates that need no `unsafe`
  should set `#![forbid(unsafe_code)]`.

## Coding Workflow

- **Documentation:** Use `///` for public doc comments and include `# Examples` sections.
  For public items, also standardize `# Errors`, `# Panics`, and `# Safety` sections as
  appropriate. For library crates, enable `#![warn(missing_docs)]` so public items
  cannot ship undocumented.
- **Error handling:** Prefer `?` propagation with `thiserror` for library crates and
  `color-eyre` for applications. Use `expect("message")` with a meaningful message
  rather than a bare `unwrap()`; avoid `unwrap()` where a recoverable error exists.
- **Avoid panics:** Treat `panic!`, `unwrap`, and `expect` as last resorts. Return
  errors wherever recovery is possible; only panic when the error is truly
  catastrophic and unrecoverable (e.g. an invariant violation that would make
  continued execution unsound). This keeps libraries harmless to embed and makes
  application failures catchable by the caller.
- **Error context:** When propagating, add context at each layer (`color-eyre`'s
  `.wrap_err()` / `.context()`) so the final error chain tells a story: what was
  being attempted, what failed, and why. Never swallow errors silently; log or
  annotate them instead.
- **Refactoring:** When renaming, update all call sites across the crate.

## Testing

- Unit-test every public function; put unit tests in `#[cfg(test)] mod tests`
  adjacent to the code and integration tests in `tests/`.
- Cover error paths and edge cases, not just the happy path.
- Use doctests (`/// # Examples`) as executable documentation.
- For invariants enforced by New Type wrappers, add property-based tests
  (`proptest`) to verify construction rejects a wide range of invalid inputs.
- These checks run as part of the gates in **Build & CI Gates**.

## Dependencies

- Prefer crates listed on [blessed.rs](https://blessed.rs/crates) that have small
  dependency trees, sound and contained `unsafe`, and active maintenance.
- Pin recent stable versions within semver rather than chasing the very latest release;
  run `cargo update` deliberately and review what changes. Never downgrade a crate
  without asking permission first.
- Add `cargo audit` (and/or `cargo deny`) as a periodic/CI check to catch vulnerable or
  dubious dependencies.

## Build & CI Gates

Every change must pass:

- `cargo fmt --check`
- `cargo clippy --all-targets --all-features -- -D warnings`
- `cargo test --all-features`
- `cargo audit` / `cargo deny` (periodic or in CI)

Cargo.toml settings:

- Set `edition = "2024"` and an explicit `rust-version` (MSRV). Prefer the MSRV to
  match the toolchain pinned in `rust-toolchain.toml` and the flake (see System Issues).
- Release profile: `lto = "thin"` (or "fat"), `codegen-units = 1`, `strip = true`,
  plus `panic = "abort"` where appropriate.

## CLI Guidelines

- **`--help`**: every binary must support the `--help` flag. With `clap` derive this
  comes free; do not disable it.
- **`--version`**: every binary must support the `--version` flag. It must include the
  commit and local branch from which the software was built, as well as whether the
  working directory was clean at build time, e.g.
  `myapp 0.1.0 (main @ abc1234, clean)`.
  - Capture this at build time: a small `build.rs` that runs
    `git rev-parse HEAD`, `git branch --show-current`, and `git status --porcelain`
    and exposes them via `env!`/`option_env!` is preferred over heavy dependencies;
    `built` (used sparingly) or `vergen` are acceptable alternatives. Never
    hard-code this or compute it at runtime.
  - In sandboxed builds (Nix, CI) where `git` may be unavailable, fall back to
    environment variables such as `GIT_COMMIT` or `SOURCE_DATE_EPOCH`, or report
    `unknown`, rather than failing the build.
- **Completions**: provide a `completions` subcommand that takes the target shell as
  an argument, e.g. `myapp completions zsh`. Support at least `zsh`; adding `bash`,
  `fish`, and `nushell` is cheap with `clap_complete` and encouraged. For flat CLIs
  without subcommands, provide the equivalent `--shell-completions <shell>` option.
  Wire the subcommand's shell argument through `clap`'s `ValueEnum`.
- **Piped input detection**: detect whether stdin is a pipe rather than a terminal
  (`std::io::IsTerminal`). When the program takes input and it is piped in, read it
  fully and do not engage interactive behavior (no TTY prompts, editors, or progress
  UI). For interactive-only modes, verify `stdin().is_terminal()` first and fail with
  a clear message otherwise.
- **Output stream detection & color**: detect whether stdout is going to a terminal, a
  file, or another program (`std::io::IsTerminal` on `stdout()`). Automatically
  disable ANSI escape codes when stdout is not a terminal, when `NO_COLOR` is set, or
  when `TERM` is `dumb`. Treat piped output like a file: plain, stable, parseable
  text.
- **Diagnostics to stderr**: write logs, warnings, and errors to `stderr`; reserve
  `stdout` for the program's actual output so `myapp > out.txt` captures only data.
- **Friendly error messages**: report errors to the user in plain, actionable
  language: what went wrong, why, and what they can do about it. If a step can
  remedy the error, say so (e.g. `run 'cargo build --verbose' for details`,
  `install libssl-dev`, `set FOO=bar`). Keep stack traces and internal paths out of
  the default output; surface them only in verbose/debug modes or via
  `RUST_BACKTRACE`.
- **Exit codes**: exit non-zero on failure so scripts and `nix run` callers can
  detect errors; return `std::process::ExitCode` from `main` (or use `color-eyre`'s
  `Result`-returning `main`) rather than calling `process::exit` deep in the code.
  Keep exit codes sane and useful: `0` for success, `1` for a generic runtime
  failure, `2` for CLI/usage errors (the conventional value for a failed
  `clap` parse), and a small documented set of distinct codes only when scripts
  genuinely need to tell failure classes apart. Document every code in `--help`
  and the README, and never exit `0` when the work only partially succeeded.
- **Broken pipe**: when stdout is closed early (e.g. `myapp | head`), handle
  `io::ErrorKind::BrokenPipe` gracefully and exit quietly without a panic trace.
- **Logging**: use `tracing` with `tracing-subscriber` and `EnvFilter` so `RUST_LOG`
  works at runtime; use spans for context, not just `debug!`/`info!` lines. For apps,
  route tracing to `stderr`.

### TUI Apps

- Write the TUI to `STDERR` so program output can still be redirected on `STDOUT`.
- Use the alternate screen so the previous terminal output can be restored after a run.
- Only render progress spinners/status lines when the relevant stream is a terminal and
  the color rules above permit it.

## System Issues

### Target Platforms

- **Desktop apps:** prioritize Linux, specifically NixOS under Niri/Wayland.
  Keep the build portable to other Linux distributions, and support macOS and
  Windows when doing so is feasible and low-cost. Never let a secondary platform
  compromise the primary NixOS/Linux target.
- **Mobile apps:** prioritize Android; treat other mobile platforms as opportunistic
  additions. When a mobile target exists, keep platform glue thin and behind
  abstractions so desktop builds stay unaffected, and use `cargo-ndk` plus standard
  Android tooling for cross-compilation.

### XDG & Filesystem Conventions

- Follow the XDG Base Directory spec for every user-facing file location: config in
  `$XDG_CONFIG_HOME` (default `~/.config`), data in `$XDG_DATA_HOME`
  (default `~/.local/share`), cache in `$XDG_CACHE_HOME` (default `~/.cache`), and
  state in `$XDG_STATE_HOME` (default `~/.local/state`). Do not litter the home
  directory with dotfiles.
- Resolve these paths with a small dedicated crate (e.g. `etcetera` or
  `directories`) rather than hand-rolling path logic. Create directories lazily with
  conservative permissions (state/runtime dirs e.g. `0700`).
- On non-Linux desktop platforms, use the native conventions via the same abstraction
  (macOS `~/Library/Application Support`, Windows `%APPDATA%`).
- Honor `XDG_RUNTIME_DIR` for sockets and ephemeral runtime artifacts instead of
  `/tmp`.
- Provide a `flake.nix` that builds and installs the software, not just `cargo install`:
  - Prefer **`crane`** (a mature Nix library for Rust) or the standard nixpkgs
    `rustPlatform.buildRustPackage`; choose one, document it, and stay consistent.
  - Pin the Rust toolchain to the MSRV declared in `Cargo.toml` (`rust-version`),
    e.g. `pkgs.rust-bin.stable.<version>` or
    `pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml`. Do not silently
    float to the latest nightly.
  - Expose `packages.default` so `nix build` works, wire it into `apps.default` for
    `nix run`, and provide a `devShells.default` for development.
  - Keep the source tree minimal: pass a filtered source (e.g. `crane.filterCargoSources`
    or `lib.cleanSourceWith`) so rebuilds do not re-copy the whole repo.
- Commit a `rust-toolchain.toml` at the repository root to pin the toolchain used by
  local `cargo` runs, the Nix build, and CI:
  - Set `channel` (e.g. `stable` or an exact version like `1.83.0`), `profile =
    "minimal"` for faster installs, and required `components` such as `rustfmt` and
    `clippy`.
  - Reference it from the flake via
    `pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml` so the build and
    dev shell use exactly the same toolchain as local `cargo` runs.
  - Keep the MSRV in `Cargo.toml` (`rust-version`) at or below the channel pinned
    here.
- Include every **non-Rust** build and runtime dependency, including ones pulled in
  transitively by crates:
  - Any crate that links a C library (via `-sys` crates such as `openssl-sys`,
    `libgit2-sys`, `zstd-sys`, `zlib`, `bzip2`, `expat`, `harfbuzz`, `rocksdb`,
    etc.) requires the system library to be present even if you never call it directly.
  - Put libraries that provide pkg-config metadata and headers in `nativeBuildInputs`
    (e.g. `pkg-config`, `cmake`, `clang`, `make`, `protobuf`) and the actual linked
    libraries in `buildInputs` (e.g. `openssl`, `sqlite`, `zlib`, `libgit2`, `mesa`).
    Many `-sys` crates need both.
  - Graphics/UI: for Wayland (Niri) and X11, provide `wayland`, `libGL`,
    `libxkbcommon`, `xorg.libX11`, and `vulkan-loader`; for EGL, ensure `mesa`'s EGL
    headers and libraries are visible.
  - Runtime data and tools the binary shells out to (e.g. `git`, `ffmpeg`, `jq`,
    fonts) belong in the package's `buildInputs`/wrapper *and* the dev shell —
    otherwise `nix run` builds but fails at runtime.
  - On macOS add `libiconv` and needed framework handling (nixpkgs usually handles
    this, but call it out for portability).

### External Prerequisites & Doctor Command

- If the software depends on external programs or configuration the project cannot
  provision itself (system packages, fonts, daemons, environment variables), provide
  a `doctor` subcommand that verifies each prerequisite and reports — in plain,
  actionable language — what is missing and how to install it. Have `doctor` exit
  non-zero when a prerequisite is absent so it can drive scripts and CI.
- Every prerequisite the project *can* automate belongs in the `flake.nix` (and any
  equivalent packaging) so Nix users obtain a working setup from `nix develop` /
  `nix run`; `doctor` then only fills gaps packaging cannot cover.
- Dev shell:
  - Use `crane.devShell` (or the `rustPlatform` shell) so `cargo` sees the same
    toolchain and build inputs as the Nix build.
  - For GUI/GPU work, add Wayland/EGL/GL libraries via `extraBuildInputs` so `cargo`
    and pkg-config find them during `cargo run` — not just inside the Nix build.
  - Set `LD_LIBRARY_PATH` / `PKG_CONFIG_PATH` sensibly when mixing system and Nix
    libraries.
- Make the flake's checks mirror the cargo gates in **Build & CI Gates**.
