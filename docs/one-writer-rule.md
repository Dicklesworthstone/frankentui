# One-Writer Rule: Guidance and Routing Patterns

This guide explains FrankenTUI's **one-writer rule** and shows you how to safely output content while maintaining terminal state integrity.

> **TL;DR**: When FrankenTUI is active, all terminal output must flow through FrankenTUI's APIs (`Cmd::log*`, `TerminalWriter`/`LogSink`, `ProcessSubscription`, or opt-in `ftui_println!`). Direct `println!()` or raw stdout writes bypass FrankenTUI and will corrupt your terminal display.

## What is the One-Writer Rule?

The one-writer rule states that **only one entity may write to the terminal at a time**. In FrankenTUI, this is the `TerminalWriter` owned by your `Program` (coordinated with `TerminalSession` / `TtyBackend` via `terminal_output_lock()`).

### Why It Matters

Terminals are shared mutable state. Concurrent or interleaved writes cause:

- **Cursor drift**: The cursor ends up in unexpected positions
- **Partial sequences**: Half-written escape codes produce garbage
- **Interleaved output**: UI and logs mix unpredictably
- **State corruption**: Mode changes (raw mode, alt screen) can be lost

FrankenTUI's inline mode is especially sensitive because it overlays UI on your scrollback.

### What Counts as Terminal Output?

Any bytes written to stdout or stderr that reach the terminal:

| Type | Examples | Handling |
|------|----------|----------|
| **Must route through FrankenTUI** | Application logs, tool output, progress updates | Use `Cmd::log*`, `LogSink`, `ProcessSubscription`, or `ftui_println!` |
| **Automatically handled** | FrankenTUI UI rendering, frame presentation | Owned by `Program` + `TerminalWriter` |
| **Undefined behavior** | `println!()`, `eprintln!()`, raw `std::io::stdout().write()` | Bypasses one-writer serialization and corrupts display |

## Supported Routing Patterns

FrankenTUI provides three patterns for safely routing output. Choose based on your use case. Every Rust snippet below is compiled and verified verbatim by `crates/ftui/tests/readme_snippets.rs`.

### Pattern A: `Cmd::log*` and `LogSink` (In-Process Logs)

Inside a `Model::update`, return `Cmd::log` (sanitized by default), `Cmd::log_sgr_only` (bounded SGR colors only), or `Cmd::log_raw` (trusted bytes only). The runtime routes them through its `TerminalWriter` above the inline UI:

```rust
use ftui::Cmd;

fn route_model_logs(count: usize) -> Cmd<()> {
    Cmd::batch(vec![
        // Safe by default: strips escape sequences and control characters
        Cmd::log(format!("Loaded {count} items")),
        // Semi-trusted: keeps bounded SGR colors, strips cursor/OSC escapes
        Cmd::log_sgr_only("\x1b[32mOK\x1b[0m build succeeded"),
    ])
}
```

When holding a `TerminalWriter` directly (for example in a custom loop or harness), wrap it with `ftui::runtime::LogSink`, which implements `std::io::Write`, buffers lines, and sanitizes by default:

```rust
use std::io::Write;

use ftui::runtime::LogSink;
use ftui::{ScreenMode, TerminalCapabilities, TerminalWriter, UiAnchor};

fn write_via_log_sink(count: usize) -> std::io::Result<Vec<u8>> {
    let mut writer = TerminalWriter::new(
        Vec::new(),
        ScreenMode::Inline { ui_height: 4 },
        UiAnchor::Bottom,
        TerminalCapabilities::basic(),
    );
    {
        let mut log = LogSink::new(&mut writer);
        writeln!(log, "Starting process...")?;
        writeln!(log, "Loaded {count} items")?;
        log.flush()?;
    }
    writer
        .into_inner()
        .ok_or_else(|| std::io::Error::other("writer already taken"))
}
```

**Key points:**
- `Cmd::log` / `Cmd::log_sgr_only` / `Cmd::log_raw` integrate directly with `Program` and inline scrollback
- `LogSink` implements `std::io::Write` over `&mut TerminalWriter<W>` with automatic line buffering
- All default paths sanitize untrusted escape sequences (see [ADR-006](adr/ADR-006-untrusted-output-policy.md))

### Pattern B: `ProcessSubscription` with PTY Capture (Subprocess Output)

For running external tools and streaming their output into your UI or inline scrollback without touching stdout directly, spawn them through `ProcessSubscription` with `.pty(true)` on Unix (or piped capture across platforms):

```rust
use ftui::runtime::process_subscription::{ProcessEvent, ProcessSubscription};
use ftui::{Cmd, Subscription};

#[derive(Debug)]
enum BuildMsg {
    Process(ProcessEvent),
}

fn build_subscriptions() -> Vec<Box<dyn Subscription<BuildMsg>>> {
    vec![Box::new(
        ProcessSubscription::new("cargo", BuildMsg::Process)
            .args(["build", "--color=always"])
            .pty(true),
    )]
}

fn handle_build_event(event: ProcessEvent) -> Cmd<BuildMsg> {
    match event {
        // Preserve SGR colors from a trusted build tool while stripping cursor/OSC escapes
        ProcessEvent::Stdout(line) | ProcessEvent::Stderr(line) => Cmd::log_sgr_only(line),
        ProcessEvent::Exited(code) => Cmd::log(format!("cargo exited with {code}")),
        _ => Cmd::none(),
    }
}
```

**Key points:**
- Subprocess runs in a pseudo-terminal when `.pty(true)` is enabled (preserving interactive color output and `\r` progress updates)
- Output arrives as typed `ProcessEvent` messages on the Elm update loop
- Use `Cmd::log` for untrusted tools or `Cmd::log_sgr_only` for trusted tools whose SGR colors you want to preserve

### Pattern C: `StdioCapture` + `ftui_println!` (Opt-In Channel Capture)

For application code that wants a `println!`-like macro routed through a bounded global channel (drained automatically by `Program` when the `stdio-capture` feature is enabled, or manually via `StdioCapture::drain`), enable `features = ["stdio-capture"]` and use `ftui_println!` / `ftui_eprintln!` / `CapturedWriter`:

```rust
use ftui::runtime::stdio_capture::StdioCapture;

fn capture_with_macro() -> std::io::Result<String> {
    let capture = StdioCapture::install().map_err(std::io::Error::other)?;

    // Routed through the bounded global capture channel instead of raw stdout
    ftui::runtime::ftui_println!("status: ready");
    ftui::runtime::ftui_eprintln!("warning: low disk");

    let mut sink = Vec::new();
    capture.drain(&mut sink)?;
    Ok(String::from_utf8_lossy(&sink).into_owned())
}
```

**Important caveats:**
- Feature-gated behind `features = ["stdio-capture"]` (wired into `Program` when enabled via `ProgramConfig::with_stdio_capture(true)`).
- Uses a bounded mutex-backed `mpsc::sync_channel` with **no file-descriptor redirection**: it **only** captures explicit `ftui_println!`, `ftui_eprintln!`, and `CapturedWriter` writes.
- Standard `println!()`, `eprintln!()`, `std::io::stdout().write_all(...)`, C/FFI output, and third-party crates writing directly to fd 1/2 are **not** captured and will still corrupt the terminal UI.
- Under backpressure (full channel), captured writes are dropped and counted via `dropped_messages()` / `dropped_bytes()` rather than falling back to raw stdout over an active UI.
- Use `Cmd::log*` / `LogSink` as the primary logging path, and `ProcessSubscription` for subprocesses.

## Safety Notes

### Sanitize by Default

FrankenTUI sanitizes untrusted output by default (see [ADR-006](adr/ADR-006-untrusted-output-policy.md)) and provides three explicit log routing modes on `TerminalWriter`, `LogSink`, and `Cmd`:

- **Strip (default)**: `writer.write_log(line)` / `LogSink::new(&mut writer)` / `Cmd::log(line)` strips all escape sequences (CSI, OSC, DCS, APC, PM, SOS) and C0/C1 controls except TAB, LF, and CR.
- **SGR-only (semi-trusted)**: `writer.write_log_sgr_only(line)` / `LogSink::sgr_only(&mut writer)` / `Cmd::log_sgr_only(line)` retains bounded SGR styling (`CSI [0-9;:]* m`, up to 64 bytes), strips all other escapes (including OSC 8), and appends `\x1b[0m` per line.
- **Raw (explicit opt-in)**: `writer.write_log_raw(line)` / `LogSink::raw(&mut writer)` / `Cmd::log_raw(line)` passes bytes through unchanged and emits a `ftui.sanitize` debug trace.

```rust
use ftui::{ScreenMode, TerminalCapabilities, TerminalWriter, UiAnchor};

fn write_log_modes(
    untrusted_llm_output: &str,
    colored_tool_output: &str,
    trusted_ansi_stream: &str,
) -> std::io::Result<()> {
    let mut writer = TerminalWriter::new(
        Vec::new(),
        ScreenMode::Inline { ui_height: 4 },
        UiAnchor::Bottom,
        TerminalCapabilities::basic(),
    );

    // Safe by default: strips all escape sequences
    writer.write_log(untrusted_llm_output)?;

    // Semi-trusted: keeps SGR colors, strips cursor/title/OSC escapes, resets each line
    writer.write_log_sgr_only(colored_tool_output)?;

    // Trusted only: explicit raw passthrough
    writer.write_log_raw(trusted_ansi_stream)?;
    Ok(())
}
```

### When Raw Passthrough is Appropriate

Use raw passthrough **only** for:

- Output from tools you control and trust
- Test harnesses where you need exact ANSI byte control
- Development/debugging with known-safe content

**Never** use raw passthrough for:

- User-provided content
- LLM-generated text
- Network-sourced data
- Untrusted subprocess output

### The Pre-Writer Probe Exception

`ftui_core::caps_probe` talks to `/dev/tty` directly (DECRPM 2026, XTGETTCAP
truecolor, and the DECSTBM self-test `probe_scroll_region`). It runs once, in
the `Program` constructors, after raw mode is on and **before** the
`TerminalWriter` exists and before any input reader thread starts, so it
neither competes with the writer for output nor races the event loop for
replies. Its only visible side effect is cursor movement while the cursor is
hidden; every sequence it sends is undone before it returns. Nothing else may
read `/dev/tty` outside the backend, and the probe never runs once the reader
is live (which is why the scroll-region verdict is taken at construction and
not repeated on resize).

### Terminal Multiplexer Notes

When running under tmux, screen, or zellij:

1. **Passthrough mode** may be needed for some features
2. **Clipboard (OSC 52)** requires `set-clipboard on` in tmux
3. **Bracketed paste** works with modern mux versions
4. FrankenTUI auto-detects mux environment and adjusts

Example tmux configuration:
```
set -g set-clipboard on
set -g allow-passthrough on
```

## Undefined Behavior

The following actions are **undefined behavior** when FrankenTUI is active:

| Action | What Happens |
|--------|--------------|
| `println!()` | Output interleaves with UI, cursor corruption (not intercepted by `StdioCapture`) |
| `eprintln!()` | Same as above |
| Raw `stdout.write()` | Terminal state becomes unpredictable |
| `std::process::Command` without redirected stdio / PTY | Child output bypasses FrankenTUI |
| Third-party logging to stdout | Corrupts display unless routed to a `tracing` / `log` sink |

### Debugging Output Issues

If you see corrupted output:

1. **Check for `println!` / `eprintln!`**: Search your code and dependencies — `StdioCapture` cannot catch them
2. **Check subprocess spawning**: Use `ProcessSubscription` (with `.pty(true)` if colors/progress are needed), not uncaptured `std::process::Command`
3. **Check `tracing`/`log` crates**: Route subscribers to a file, ring buffer, or `Cmd::log`, never raw stdout
4. **Use `ftui_println!` (`stdio-capture`)**: When migrating quick diagnostic prints in your own crate

## Quick Reference

| Goal | Do | Don't |
|------|----|-------|
| Log from `Model::update` | `Cmd::log(...)` / `Cmd::log_sgr_only(...)` | `println!(...)` / `eprintln!(...)` |
| Write via `std::io::Write` | `LogSink::new(&mut writer)` | `std::io::stdout().write_all(...)` |
| Stream subprocess output | `ProcessSubscription::new(...).pty(true)` | Uncaptured `Command::new(...).spawn()` |
| Macro-style app prints | `ftui_println!(...)` with `stdio-capture` | Assuming `StdioCapture` intercepts `println!()` |

## Related Documentation

- [ADR-005: One-Writer Rule Enforcement](adr/ADR-005-one-writer-rule.md) - Architectural decision
- [ADR-006: Untrusted Output Policy](adr/ADR-006-untrusted-output-policy.md) - Sanitization details
- [ADR-001: Inline Mode Architecture](adr/ADR-001-inline-mode.md) - How inline mode works
