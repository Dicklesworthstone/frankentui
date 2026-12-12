#![forbid(unsafe_code)]

//! Feature-gated terminal capability probing.
//!
//! This module provides optional runtime probing of terminal capabilities
//! using device attribute queries and OSC sequences. It refines the
//! environment-based detection from [`TerminalCapabilities::detect`].
//!
//! # Production Path and Bayesian Evidence Ledger
//!
//! Runtime capability upgrades are decided by a Bayesian log-Bayes-factor ledger
//! ([`CapabilityLedger`]). Signals from environment detection, device queries
//! (DA1, DA2, DECRPM, XTGETTCAP), probe timeouts, and multiplexer penalties each
//! contribute fixed log-odds weights ([`evidence_weights`]). An upgrade is applied
//! only when the posterior probability clears 0.8 ([`DECISION_THRESHOLD`]).
//!
//! The production path is strictly **upgrade-only** ([`TerminalCapabilities::refine_from_probe`]):
//! capabilities already confirmed by environment or allowlists are never downgraded.
//! At program startup, [`decisions_from_probe`] emits one structured
//! `capability_decision` evidence event per capability to explain the exact
//! reasoning behind active and inactive terminal features.
//!
//! # Safety Contract
//!
//! - **Bounded timeouts**: Every probe has a hard timeout (default 500ms).
//!   On timeout, the probe returns `None` (fail-open).
//! - **Fail-open**: Unrecognized or malformed responses are treated as
//!   "unknown" — the corresponding capability remains unchanged.
//! - **One-writer rule**: Probing must only run when `TerminalSession` is
//!   active and before the event loop starts. The caller is responsible
//!   for ensuring exclusive terminal ownership.
//!
//! # Platform Support
//!
//! Runtime probing requires direct `/dev/tty` access and is only available
//! on Unix platforms. On non-Unix targets, [`probe_capabilities`] returns
//! an empty [`ProbeResult`].
//!
//! # Usage
//!
//! ```no_run
//! use ftui_core::caps_probe::{probe_capabilities, ProbeConfig};
//! use ftui_core::terminal_capabilities::TerminalCapabilities;
//!
//! let mut caps = TerminalCapabilities::detect();
//! let result = probe_capabilities(&ProbeConfig::default());
//! caps.refine_from_probe(&result);
//! ```

use std::collections::HashMap;
use web_time::{Duration, Instant};

use crate::capability_override::PolicyOverrides;
use crate::terminal_capabilities::{ColorDepth, TerminalCapabilities};

/// Maximum bytes to read in a single probe response.
#[cfg(unix)]
const MAX_RESPONSE_LEN: usize = 256;

/// Default per-probe timeout.
const DEFAULT_TIMEOUT: Duration = Duration::from_millis(500);

/// Configuration for terminal probing.
#[derive(Debug, Clone)]
pub struct ProbeConfig {
    /// Timeout per individual probe query.
    pub timeout: Duration,
    /// Whether to probe DA1 (Primary Device Attributes).
    pub probe_da1: bool,
    /// Whether to probe DA2 (Secondary Device Attributes).
    pub probe_da2: bool,
    /// Whether to probe background color (dark/light detection).
    ///
    /// Opt-in because some terminals may show visual artifacts
    /// from the OSC 11 query.
    pub probe_background: bool,
    /// Whether to probe 24-bit (true-color) support via the XTGETTCAP `RGB`
    /// terminfo-capability query (`DCS + q 524742 ST`).
    ///
    /// This is the key probe for environments where `COLORTERM` is stripped on
    /// the way to the app (the classic example: an `ssh` hop, which forwards
    /// `TERM` but not `COLORTERM`/`TERM_PROGRAM`). The query round-trips to the
    /// real terminal, so the app learns truecolor support directly from the
    /// terminal rather than from a fragile environment variable. Fail-open: a
    /// timeout or a negative answer leaves env-based detection untouched.
    pub probe_truecolor: bool,
    /// Whether to ask the terminal if it implements synchronized output
    /// (DEC private mode 2026) via a DECRPM query (`CSI ? 2026 $ p`).
    ///
    /// Environment-based detection only enables sync output for a short
    /// allowlist of terminal identities, so plain `xterm-256color`, iTerm2,
    /// VS Code, and any terminal reached over `ssh` render without the
    /// flicker-free brackets even when they support them. The DECRPM reply
    /// (`CSI ? 2026 ; <status> $ y`) is authoritative: status 1/2/3 means the
    /// mode is recognized, 0/4 means it is not. Fail-open and upgrade-only.
    pub probe_sync_output: bool,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            probe_da1: true,
            probe_da2: true,
            probe_background: false,
            probe_truecolor: true,
            probe_sync_output: true,
        }
    }
}

/// Results from terminal probing.
///
/// Each field is `Option<T>`: `Some` means the probe succeeded and
/// returned a definitive answer; `None` means the probe timed out
/// or returned an unrecognizable response (fail-open).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    /// DA1 attribute codes reported by the terminal.
    ///
    /// Common values:
    /// - 3 = ReGIS graphics
    /// - 4 = Sixel graphics
    /// - 6 = selective erase
    /// - 22 = ANSI color
    pub da1_attributes: Option<Vec<u32>>,

    /// Terminal type identifier from DA2.
    ///
    /// Known values: 0=VT100, 1=VT220, 41=xterm, 65=VT520,
    /// 77=mintty, 83=screen, 84=tmux, 85=rxvt-unicode.
    pub da2_terminal_type: Option<u32>,

    /// Terminal firmware/version from DA2.
    pub da2_version: Option<u32>,

    /// Whether the terminal background appears dark.
    ///
    /// Determined by probing the background color via OSC 11 and
    /// computing perceived luminance.
    pub dark_background: Option<bool>,

    /// Whether the terminal confirmed 24-bit (true-color) support via the
    /// XTGETTCAP `RGB` query.
    ///
    /// - `Some(true)`  — terminal reported the `RGB` capability (truecolor).
    /// - `Some(false)` — terminal explicitly reported `RGB` unsupported.
    /// - `None`        — probe timed out / no XTGETTCAP support (fail-open).
    ///
    /// Authoritative even across an `ssh` hop, because the query reaches the
    /// real terminal regardless of which environment variables survived.
    pub true_color: Option<bool>,

    /// Whether the terminal reported DEC private mode 2026 (synchronized
    /// output) as a recognized mode in its DECRPM reply.
    ///
    /// - `Some(true)`  — status 1 (set), 2 (reset) or 3 (permanently set):
    ///   the terminal knows the mode, so sync brackets are safe to emit.
    /// - `Some(false)` — status 0 (not recognized) or 4 (permanently reset).
    /// - `None`        — no reply within the timeout (fail-open).
    pub sync_output: Option<bool>,
}

/// Probe terminal capabilities at runtime.
///
/// Sends device attribute queries to the terminal and parses responses
/// to refine capability detection beyond what environment variables
/// can provide.
///
/// # Requirements
///
/// - Terminal must be in raw mode (`TerminalSession` active).
/// - No event loop should be running (probes read from the tty).
/// - Call this during session initialization, before event processing.
///
/// # Fail-Open Guarantee
///
/// If any probe times out or returns unrecognizable data, the
/// corresponding field in [`ProbeResult`] is `None` and the existing
/// capabilities remain unchanged.
pub fn probe_capabilities(config: &ProbeConfig) -> ProbeResult {
    #[cfg(unix)]
    return probe_capabilities_unix(config);

    #[cfg(not(unix))]
    {
        let _ = config;
        ProbeResult::default()
    }
}

#[cfg(unix)]
fn probe_capabilities_unix(config: &ProbeConfig) -> ProbeResult {
    let mut result = ProbeResult::default();

    if config.probe_da1 {
        result.da1_attributes = probe_da1(config.timeout);
    }

    if config.probe_da2
        && let Some((term_type, version)) = probe_da2(config.timeout)
    {
        result.da2_terminal_type = Some(term_type);
        result.da2_version = Some(version);
    }

    if config.probe_truecolor {
        result.true_color = probe_truecolor(config.timeout);
    }

    if config.probe_sync_output {
        result.sync_output = probe_sync_output(config.timeout);
    }

    if config.probe_background {
        result.dark_background = probe_background_color(config.timeout);
    }

    result
}

/// DECRPM query for DEC private mode 2026 (synchronized output).
const DECRPM_2026_QUERY: &[u8] = b"\x1b[?2026$p";

/// Map a DECRPM status code to "is this mode supported".
///
/// DECRPM status values: 0 = not recognized, 1 = set, 2 = reset,
/// 3 = permanently set, 4 = permanently reset. A recognized mode (1/2/3)
/// means the terminal implements it; 0 and 4 mean it does not. Any other
/// value is treated as unknown (fail-open).
#[must_use]
pub fn decrpm_status_supported(status: u32) -> Option<bool> {
    match status {
        1..=3 => Some(true),
        0 | 4 => Some(false),
        _ => None,
    }
}

/// Interpret a raw DECRPM reply to the mode-2026 query.
///
/// Returns `None` unless the reply is a well-formed DECRPM report for mode
/// 2026 with a known status; a report for a different mode is ignored so a
/// stale reply can never be mistaken for a sync-output answer.
#[must_use]
pub fn sync_output_from_decrpm(response: &[u8]) -> Option<bool> {
    let (mode, status) = parse_decrpm_response(response)?;
    if mode != 2026 {
        return None;
    }
    decrpm_status_supported(status)
}

#[cfg(unix)]
fn probe_sync_output(timeout: Duration) -> Option<bool> {
    let response = send_probe_expecting(DECRPM_2026_QUERY, timeout, |bytes| {
        parse_decrpm_response(bytes).is_some()
    })?;
    sync_output_from_decrpm(&response)
}

/// Outcome of the DECSTBM self-test ([`probe_scroll_region`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollRegionVerdict {
    /// The terminal confined the cursor to the region: DECSTBM is honoured.
    Honoured {
        /// Row the CPR reply reported.
        observed_row: u16,
    },
    /// The terminal accepted the sequence but let the cursor leave the
    /// region (or reported a row that fits no honoured layout): DECSTBM is
    /// ignored and scrolling would corrupt the scrollback.
    Ignored {
        /// Row the CPR reply reported.
        observed_row: u16,
    },
    /// No parseable CPR reply arrived before the deadline.
    NoReply,
}

impl ScrollRegionVerdict {
    /// `true` when the region is honoured.
    #[must_use]
    pub const fn honoured(self) -> bool {
        matches!(self, Self::Honoured { .. })
    }

    /// Stable reason string for evidence rows (`None` when honoured).
    #[must_use]
    pub const fn fallback_reason(self) -> Option<&'static str> {
        match self {
            Self::Honoured { .. } => None,
            Self::Ignored { .. } => Some("cpr_mismatch"),
            Self::NoReply => Some("cpr_timeout"),
        }
    }

    /// Row the CPR reply reported, if any.
    #[must_use]
    pub const fn observed_row(self) -> Option<u16> {
        match self {
            Self::Honoured { observed_row } | Self::Ignored { observed_row } => Some(observed_row),
            Self::NoReply => None,
        }
    }
}

/// The DECSTBM self-test sequence for a region `1..=region_bottom`: save the
/// cursor (DECSC), set the region, switch origin mode on (DECOM, so cursor
/// addressing is region-relative and clamps to the region), move far below
/// (CUP row 999), and ask where the cursor is (CPR). With the region honoured
/// the reply row is `region_bottom`; a terminal that ignores DECSTBM lets
/// the cursor reach the screen bottom instead. Nothing scrolls and no cell
/// changes; the cursor is hidden for the duration.
#[must_use]
pub fn scroll_region_self_test_query(region_bottom: u16) -> Vec<u8> {
    format!("\x1b[?25l\x1b7\x1b[1;{region_bottom}r\x1b[?6h\x1b[999;1H\x1b[6n").into_bytes()
}

/// The sequence that undoes [`scroll_region_self_test_query`]: origin mode
/// off, region reset, cursor restored (DECRC) and shown again.
pub const SCROLL_REGION_SELF_TEST_RESTORE: &[u8] = b"\x1b[?6l\x1b[r\x1b8\x1b[?25h";

/// Parse a CPR reply (`ESC [ row ; col R`) into `(row, col)`.
#[must_use]
pub fn parse_cpr_response(response: &[u8]) -> Option<(u16, u16)> {
    let mut offset = 0;
    while let Some(rel) = find_subsequence(&response[offset..], b"\x1b[") {
        let start = offset + rel + 2;
        let tail = &response[start..];
        let param_len = tail
            .iter()
            .take_while(|&&b| b.is_ascii_digit() || b == b';')
            .count();
        if tail.get(param_len) == Some(&b'R')
            && let Ok(params) = std::str::from_utf8(&tail[..param_len])
            && let Some((row, col)) = params.split_once(';')
            && !col.contains(';')
            && let (Ok(r), Ok(c)) = (row.parse::<u16>(), col.parse::<u16>())
        {
            return Some((r, c));
        }
        offset = start;
    }
    None
}

/// Judge a CPR reply from [`scroll_region_self_test_query`] for a terminal
/// of `rows` rows and a region ending at `region_bottom`.
#[must_use]
pub fn scroll_region_verdict(
    rows: u16,
    region_bottom: u16,
    reply: Option<&[u8]>,
) -> ScrollRegionVerdict {
    let Some((observed_row, _)) = reply.and_then(parse_cpr_response) else {
        return ScrollRegionVerdict::NoReply;
    };
    // Region-relative (DECOM) and absolute reports coincide for a region
    // that starts at row 1; anything at or beyond the region's end that
    // reaches the screen bottom means the region was not honoured.
    if observed_row == region_bottom && region_bottom < rows {
        ScrollRegionVerdict::Honoured { observed_row }
    } else {
        ScrollRegionVerdict::Ignored { observed_row }
    }
}

/// Run the DECSTBM self-test on the live terminal for a `rows`-row screen
/// and a bottom-anchored UI of `ui_height` rows (region `1..=rows-ui_height`).
/// Returns `None` when the layout leaves no scroll region to test
/// (`ui_height >= rows` or fewer than two rows) or the tty cannot be opened.
///
/// Must run while no other reader owns `/dev/tty` (before the input thread
/// starts), like every probe in this module.
#[cfg(unix)]
#[must_use]
pub fn probe_scroll_region(
    rows: u16,
    ui_height: u16,
    timeout: Duration,
) -> Option<ScrollRegionVerdict> {
    use std::io::Write;

    if !stdio_owns_terminal() {
        return None;
    }
    let region_bottom = rows.checked_sub(ui_height)?;
    if region_bottom == 0 || region_bottom >= rows {
        return None;
    }
    let mut tty_write = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/tty")
        .ok()?;
    {
        let _output_guard = crate::session_teardown::terminal_output_lock();
        tty_write
            .write_all(&scroll_region_self_test_query(region_bottom))
            .ok()?;
        tty_write.flush().ok()?;
    }
    let reply = read_tty_reply(timeout, |bytes| parse_cpr_response(bytes).is_some());
    // Always restore, even after a timeout, serialized against concurrent teardown.
    {
        let _output_guard = crate::session_teardown::terminal_output_lock();
        let _ = tty_write.write_all(SCROLL_REGION_SELF_TEST_RESTORE);
        let _ = tty_write.flush();
    }
    Some(scroll_region_verdict(rows, region_bottom, reply.as_deref()))
}

/// Off-Unix there is no `/dev/tty` to probe; the verdict stays unknown.
#[cfg(not(unix))]
#[must_use]
pub fn probe_scroll_region(
    rows: u16,
    ui_height: u16,
    timeout: Duration,
) -> Option<ScrollRegionVerdict> {
    let _ = (rows, ui_height, timeout);
    None
}

// --- XTGETTCAP: 24-bit (true-color) capability ---
//
// Query:    DCS + q <hex(capname)> ST     e.g. ESC P + q 524742 ESC \  ("RGB")
// Response (supported):     DCS 1 + r 524742 [= <hex value>] ST
// Response (unsupported):   DCS 0 + r 524742 ST
//
// "RGB" is the terminfo boolean for direct/24-bit color. Modern terminals
// (WezTerm/FrankenTerm, kitty, foot, Ghostty, recent xterm) answer XTGETTCAP;
// older ones simply do not respond and we fail open. The query round-trips to
// the real terminal even through an `ssh` PTY, which is exactly why this works
// where `COLORTERM` does not.

/// XTGETTCAP query for the `RGB` terminfo capability ("RGB" = 0x52 0x47 0x42).
#[cfg(unix)]
const TRUECOLOR_RGB_QUERY: &[u8] = b"\x1bP+q524742\x1b\\";

#[cfg(unix)]
fn probe_truecolor(timeout: Duration) -> Option<bool> {
    // XTGETTCAP answers with a DCS (`ESC P ... ST`); anything else is input.
    let response = send_probe_expecting(TRUECOLOR_RGB_QUERY, timeout, |bytes| {
        bytes.starts_with(b"\x1bP")
    })?;
    parse_xtgettcap_truecolor(&response)
}

/// Parse an XTGETTCAP response for the `RGB` capability.
///
/// Returns `Some(true)` on a positive (`1+r`) report for the `RGB` cap,
/// `Some(false)` on an explicit negative (`0+r`) report for it, and `None` for
/// any other / unrecognized payload (fail-open).
///
/// Unix-only: its sole non-test caller is the `#[cfg(unix)]` [`probe_truecolor`]
/// (the probe reads `/dev/tty`, which is meaningless off-Unix), so the parser is
/// gated to match and avoid an unused-fn `dead_code` break under `-D warnings`.
#[cfg(unix)]
fn parse_xtgettcap_truecolor(bytes: &[u8]) -> Option<bool> {
    // Locate the DCS introducer (ESC P) and inspect the status nibble that
    // follows: `1` = valid request (capability present), `0` = invalid.
    let start = find_subsequence(bytes, b"\x1bP")?;
    let payload = &bytes[start + 2..];
    // Only trust a report that names the RGB cap we asked about (hex 524742),
    // so an interleaved answer for a different cap cannot be misread (applied to
    // BOTH the positive and negative branches for consistency).
    let names_rgb = find_subsequence(payload, b"524742").is_some();
    if !names_rgb {
        None
    } else if payload.starts_with(b"1+r") {
        Some(true)
    } else if payload.starts_with(b"0+r") {
        Some(false)
    } else {
        None
    }
}

// --- DA1: Primary Device Attributes ---
//
// Query:    ESC [ c
// Response: ESC [ ? Ps ; Ps ; ... c
//
// Attribute codes:
//   1 = 132 columns     4 = Sixel graphics
//   2 = printer port     6 = selective erase
//   3 = ReGIS graphics   22 = ANSI color

#[cfg(unix)]
const DA1_QUERY: &[u8] = b"\x1b[c";

#[cfg(unix)]
fn probe_da1(timeout: Duration) -> Option<Vec<u32>> {
    let response = send_probe_expecting(DA1_QUERY, timeout, |bytes| {
        parse_da1_response(bytes).is_some()
    })?;
    parse_da1_response(&response)
}

/// Parse all DA1 responses in a byte buffer into attribute code lists.
fn parse_all_da1_responses(bytes: &[u8]) -> Vec<Vec<u32>> {
    // Expected: ESC [ ? Ps ; Ps ; ... c
    let mut results = Vec::new();
    let mut offset = 0;
    while let Some(rel) = find_subsequence(&bytes[offset..], b"\x1b[?") {
        let start = offset + rel + 3;
        let tail = &bytes[start..];
        let param_len = tail
            .iter()
            .take_while(|&&b| b.is_ascii_digit() || b == b';')
            .count();
        if tail.get(param_len) == Some(&b'c') && param_len > 0 {
            let params = &tail[..param_len];
            let mut attrs = Vec::new();
            let mut valid = true;
            for chunk in params.split(|&b| b == b';') {
                if chunk.is_empty() {
                    valid = false;
                    break;
                }
                match std::str::from_utf8(chunk)
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    Some(v) => attrs.push(v),
                    None => {
                        valid = false;
                        break;
                    }
                }
            }
            if valid && !attrs.is_empty() {
                results.push(attrs);
                offset = start + param_len + 1;
                continue;
            }
        }
        offset = start;
    }
    results
}

/// Parse a DA1 response into a list of attribute codes.
#[cfg(any(unix, test))]
fn parse_da1_response(bytes: &[u8]) -> Option<Vec<u32>> {
    parse_all_da1_responses(bytes).into_iter().next()
}

// --- DA2: Secondary Device Attributes ---
//
// Query:    ESC [ > c
// Response: ESC [ > Pp ; Pv ; Pc c
//
// Pp = terminal type:
//   0 = VT100, 1 = VT220, 2 = VT240, 41 = xterm,
//   65 = VT520, 77 = mintty, 83 = screen, 84 = tmux,
//   85 = rxvt-unicode
//
// Pv = firmware version
// Pc = ROM cartridge registration (usually 0)

#[cfg(unix)]
const DA2_QUERY: &[u8] = b"\x1b[>c";

#[cfg(unix)]
fn probe_da2(timeout: Duration) -> Option<(u32, u32)> {
    let response = send_probe_expecting(DA2_QUERY, timeout, |bytes| {
        parse_da2_response(bytes).is_some()
    })?;
    parse_da2_response(&response)
}

/// Parse all DA2 responses in a byte buffer into `(terminal_type, version)` pairs.
fn parse_all_da2_responses(bytes: &[u8]) -> Vec<(u32, u32)> {
    // Expected: ESC [ > Pp ; Pv ; Pc c
    let mut results = Vec::new();
    let mut offset = 0;
    while let Some(rel) = find_subsequence(&bytes[offset..], b"\x1b[>") {
        let start = offset + rel + 3;
        let tail = &bytes[start..];
        let param_len = tail
            .iter()
            .take_while(|&&b| b.is_ascii_digit() || b == b';')
            .count();
        if tail.get(param_len) == Some(&b'c') && param_len > 0 {
            let params = &tail[..param_len];
            let mut parts = Vec::new();
            let mut valid = true;
            for chunk in params.split(|&b| b == b';') {
                if chunk.is_empty() {
                    valid = false;
                    break;
                }
                match std::str::from_utf8(chunk)
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    Some(v) => parts.push(v),
                    None => {
                        valid = false;
                        break;
                    }
                }
            }
            if valid && parts.len() >= 2 {
                results.push((parts[0], parts[1]));
                offset = start + param_len + 1;
                continue;
            }
        }
        offset = start;
    }
    results
}

/// Parse a DA2 response into (terminal_type, version).
#[cfg(any(unix, test))]
fn parse_da2_response(bytes: &[u8]) -> Option<(u32, u32)> {
    parse_all_da2_responses(bytes).into_iter().next()
}

/// Map DA2 terminal type ID to a human-readable name.
#[must_use]
pub fn da2_id_to_name(id: u32) -> &'static str {
    match id {
        0 => "vt100",
        1 => "vt220",
        2 => "vt240",
        41 => "xterm",
        65 => "vt520",
        77 => "mintty",
        83 => "screen",
        84 => "tmux",
        85 => "rxvt-unicode",
        _ => "unknown",
    }
}

// --- Background Color Probe ---
//
// Query:    OSC 11 ; ? ST  (ESC ] 11 ; ? ESC \)
// Response: OSC 11 ; rgb:RRRR/GGGG/BBBB ST
//
// Used for dark/light mode detection via perceived luminance.

#[cfg(unix)]
const BG_COLOR_QUERY: &[u8] = b"\x1b]11;?\x1b\\";

#[cfg(unix)]
fn probe_background_color(timeout: Duration) -> Option<bool> {
    // OSC 11 answers with `ESC ] 11 ; rgb:... ST`; anything else is input.
    let response =
        send_probe_expecting(BG_COLOR_QUERY, timeout, |bytes| bytes.starts_with(b"\x1b]"))?;
    parse_background_response(&response)
}

/// Parse an OSC 11 background color response to determine dark/light.
///
/// Returns `Some(true)` for dark backgrounds, `Some(false)` for light,
/// `None` if the response is unparseable.
#[cfg(unix)]
fn parse_background_response(bytes: &[u8]) -> Option<bool> {
    let s = std::str::from_utf8(bytes).ok()?;

    let rgb_start = s.find("rgb:")?;
    let rgb_data = &s[rgb_start + 4..];

    let parts: Vec<&str> = rgb_data
        .split('/')
        .map(|p| {
            // Trim non-hex trailing characters (ST, BEL, etc.)
            let end = p.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(p.len());
            &p[..end]
        })
        .collect();

    if parts.len() < 3 {
        return None;
    }

    let r = parse_color_component(parts[0])?;
    let g = parse_color_component(parts[1])?;
    let b = parse_color_component(parts[2])?;

    // Normalize each component based on its hex digit count.
    // X11 color spec supports 1-4 hex digits per component (4/8/12/16-bit).
    fn scale_for_digits(n: usize) -> f64 {
        match n {
            1 => 15.0,
            2 => 255.0,
            3 => 4095.0,
            _ => 65535.0,
        }
    }

    let r_norm = f64::from(r) / scale_for_digits(parts[0].len());
    let g_norm = f64::from(g) / scale_for_digits(parts[1].len());
    let b_norm = f64::from(b) / scale_for_digits(parts[2].len());

    // Perceived luminance (ITU-R BT.601).
    let luminance = 0.299 * r_norm + 0.587 * g_norm + 0.114 * b_norm;

    Some(luminance < 0.5)
}

/// Parse a hex color component (2- or 4-digit).
#[cfg(unix)]
fn parse_color_component(s: &str) -> Option<u16> {
    if s.is_empty() {
        return None;
    }
    u16::from_str_radix(s, 16).ok()
}

// --- Probe I/O (Unix only) ---
//
// We open /dev/tty directly for both reading and writing to avoid
// interfering with crossterm's internal event reader, which also
// uses /dev/tty but through its own file descriptor.

#[cfg(unix)]
fn stdio_owns_terminal() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Send `query` to the tty and wait for the reply `is_reply` recognises.
///
/// Anything else that arrives while waiting (a key pressed during startup,
/// a mouse report) is not the terminal's answer; it is kept in the leftover
/// buffer ([`take_probe_leftover_input`]) so the runtime can deliver it as
/// ordinary input instead of losing it.
#[cfg(unix)]
fn send_probe_expecting(
    query: &[u8],
    timeout: Duration,
    is_reply: impl Fn(&[u8]) -> bool,
) -> Option<Vec<u8>> {
    use std::io::Write;

    if !stdio_owns_terminal() {
        return None;
    }

    // Write query directly to the tty under the process-wide terminal output
    // lock so probe bytes never interleave with concurrent signal teardown.
    {
        let _output_guard = crate::session_teardown::terminal_output_lock();
        let mut tty_write = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/tty")
            .ok()?;
        tty_write.write_all(query).ok()?;
        tty_write.flush().ok()?;
    }

    read_tty_reply(timeout, is_reply)
}

/// Poll interval for nonblocking tty probe reads.
#[cfg(unix)]
const TTY_READ_POLL: Duration = Duration::from_millis(1);

/// Upper bound on non-reply user input stashed while capability probes wait.
/// Caps memory growth under continuous terminal noise.
#[cfg(unix)]
const MAX_PROBE_LEFTOVER_BYTES: usize = 64 * 1024;

/// Bytes a probe read from the tty that were not its reply (user input that
/// arrived while a probe was waiting). Process-global like the tty itself.
static PROBE_LEFTOVER_INPUT: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());

#[cfg(unix)]
fn stash_probe_leftover(bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    if let Ok(mut leftover) = PROBE_LEFTOVER_INPUT.lock() {
        let remaining = MAX_PROBE_LEFTOVER_BYTES.saturating_sub(leftover.len());
        if remaining > 0 {
            leftover.extend_from_slice(&bytes[..bytes.len().min(remaining)]);
        }
    }
}

/// Take the input bytes the probes consumed from the tty that were not
/// probe replies, in arrival order. The runtime feeds them to its input
/// parser before the first frame so a key or mouse report sent while the
/// terminal was being probed is delivered rather than dropped.
#[must_use]
pub fn take_probe_leftover_input() -> Vec<u8> {
    PROBE_LEFTOVER_INPUT
        .lock()
        .map(|mut leftover| std::mem::take(&mut *leftover))
        .unwrap_or_default()
}

/// Serializes the unit tests that fill or drain [`PROBE_LEFTOVER_INPUT`].
///
/// The buffer is process-global and the test harness runs tests on
/// parallel threads, so without this one test's stashed bytes show up in
/// another test's `take_probe_leftover_input()`.
#[cfg(all(test, unix))]
fn lock_probe_leftover_for_test() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let guard = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Start from an empty buffer even if an earlier holder panicked.
    let _ = take_probe_leftover_input();
    guard
}

/// Read from `reader` until a complete terminal response satisfying
/// `is_reply` arrives or `timeout` elapses.
///
/// Everything else is typed input and goes to the leftover buffer: bytes
/// that precede the first ESC (a typed `q`), complete sequences that are
/// not the reply (a mouse report, an arrow key), and an unterminated
/// sequence that is cut short by a new introducer (a bare Esc key, a
/// function-key report ending in `~`). The reply itself is returned with
/// nothing removed.
#[cfg(unix)]
fn read_probe_reply<R: std::io::Read>(
    reader: &mut R,
    timeout: Duration,
    is_reply: impl Fn(&[u8]) -> bool,
) -> Option<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut buf: Vec<u8> = Vec::with_capacity(64);
    let mut byte = [0u8; 1];

    loop {
        match reader.read(&mut byte) {
            Ok(1) => {
                buf.push(byte[0]);
                // Bytes before the first ESC can never be part of a reply.
                match buf.iter().position(|&b| b == 0x1b) {
                    None => {
                        stash_probe_leftover(&buf);
                        buf.clear();
                        if Instant::now() >= deadline {
                            return None;
                        }
                        continue;
                    }
                    Some(first_esc) if first_esc > 0 => {
                        stash_probe_leftover(&buf[..first_esc]);
                        buf.drain(..first_esc);
                    }
                    Some(_) => {}
                }
                // A new introducer (`ESC [`, `ESC ]`, `ESC P`) after an
                // unterminated sequence ends that sequence: it was input.
                let n = buf.len();
                if n > 2 && buf[n - 2] == 0x1b && matches!(buf[n - 1], b'[' | b']' | b'P') {
                    stash_probe_leftover(&buf[..n - 2]);
                    buf.drain(..n - 2);
                }
                if is_response_complete(&buf) {
                    if is_reply(&buf) {
                        return Some(buf);
                    }
                    stash_probe_leftover(&buf);
                    buf.clear();
                } else if buf.len() >= MAX_RESPONSE_LEN {
                    stash_probe_leftover(&buf);
                    buf.clear();
                }
                if Instant::now() >= deadline {
                    stash_probe_leftover(&buf);
                    return None;
                }
            }
            Ok(0) => {
                stash_probe_leftover(&buf);
                return None;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                if Instant::now() >= deadline {
                    stash_probe_leftover(&buf);
                    return None;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    stash_probe_leftover(&buf);
                    return None;
                }
                std::thread::sleep(TTY_READ_POLL);
            }
            Err(_) => {
                stash_probe_leftover(&buf);
                return None;
            }
            Ok(_) => unreachable!("single-byte probe buffer read should not overfill"),
        }
    }
}

/// Read the awaited reply from /dev/tty with a hard timeout.
///
/// Uses a nonblocking tty file descriptor and a bounded poll loop so
/// timed-out probes do not leave behind stuck reader threads.
#[cfg(unix)]
fn read_tty_reply(timeout: Duration, is_reply: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;

    let tty = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open("/dev/tty")
        .ok()?;
    read_reply_from_tty(tty, timeout, is_reply)
}

/// Read the awaited reply from an already-open nonblocking tty descriptor.
///
/// The descriptor is read directly, never through a `BufReader`. The reply
/// and the user's next key or paste can arrive in the same `read(2)`; a
/// buffered reader would pull those bytes in with the reply and drop them
/// with its buffer. [`read_probe_reply`] reads one byte per call and stops at
/// the end of the reply, so everything after it stays queued in the kernel
/// for the runtime's input source.
#[cfg(unix)]
fn read_reply_from_tty(
    mut tty: std::fs::File,
    timeout: Duration,
    is_reply: impl Fn(&[u8]) -> bool,
) -> Option<Vec<u8>> {
    read_probe_reply(&mut tty, timeout, is_reply)
}

/// Check if a byte sequence represents a complete terminal response.
///
/// Recognizes:
/// - CSI responses: `ESC [ ... <alpha>` (e.g., DA1/DA2 ending in `c`)
/// - OSC responses: `ESC ] ... BEL` or `ESC ] ... ESC \`
#[cfg(unix)]
fn is_response_complete(buf: &[u8]) -> bool {
    if buf.len() < 3 {
        return false;
    }

    // CSI response: ESC [ ... <ECMA-48 final byte 0x40..=0x7E>
    if buf[0] == 0x1b && buf[1] == b'[' {
        let last = buf[buf.len() - 1];
        return (0x40..=0x7e).contains(&last);
    }

    // OSC response: ESC ] ... BEL  or  ESC ] ... ESC \
    if buf[0] == 0x1b && buf[1] == b']' {
        let last = buf[buf.len() - 1];
        if last == 0x07 {
            return true; // BEL terminator
        }
        if buf.len() >= 4 {
            let second_last = buf[buf.len() - 2];
            if second_last == 0x1b && last == b'\\' {
                return true; // ST terminator
            }
        }
    }

    // DCS response: ESC P ... BEL  or  ESC P ... ESC \  (XTGETTCAP / DECRQSS).
    if buf[0] == 0x1b && buf[1] == b'P' {
        let last = buf[buf.len() - 1];
        if last == 0x07 {
            return true; // BEL terminator
        }
        if buf.len() >= 4 {
            let second_last = buf[buf.len() - 2];
            if second_last == 0x1b && last == b'\\' {
                return true; // ST terminator
            }
        }
    }

    false
}

/// Find the first occurrence of `needle` in `haystack`.
fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

// =========================================================================
// Capability Auto-Upgrade (bd-3227)
// =========================================================================

/// Capabilities that can be probed and confirmed at runtime.
///
/// Each variant maps to a terminal feature that environment-variable
/// detection may underestimate. Runtime probing can upgrade (never
/// downgrade) these capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProbeableCapability {
    /// True color (24-bit RGB) support.
    TrueColor,
    /// Synchronized output (DEC private mode 2026).
    SynchronizedOutput,
    /// OSC 8 hyperlinks.
    Hyperlinks,
    /// Kitty keyboard protocol.
    KittyKeyboard,
    /// Sixel graphics support (DA1 attribute 4).
    Sixel,
    /// Focus event reporting.
    FocusEvents,
    /// Scroll-region (DECSTBM) safety for the inline UI strategy.
    ///
    /// Decided from environment detection and the operator switch today; a
    /// runtime DECSTBM self-test (G05.4) is the intended probe.
    ScrollRegion,
}

impl ProbeableCapability {
    /// All probeable capabilities.
    pub const ALL: &'static [Self] = &[
        Self::TrueColor,
        Self::SynchronizedOutput,
        Self::Hyperlinks,
        Self::KittyKeyboard,
        Self::Sixel,
        Self::FocusEvents,
        Self::ScrollRegion,
    ];

    /// Stable lowercase name used in evidence JSONL and logs.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::TrueColor => "true_color",
            Self::SynchronizedOutput => "sync_output",
            Self::Hyperlinks => "hyperlinks",
            Self::KittyKeyboard => "kitty_keyboard",
            Self::Sixel => "sixel",
            Self::FocusEvents => "focus_events",
            Self::ScrollRegion => "scroll_region",
        }
    }
}

/// Result of a single capability probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeStatus {
    /// Terminal confirmed support for this capability.
    Confirmed,
    /// Terminal explicitly denied support.
    Denied,
    /// No response within timeout — assume unsupported (fail-open).
    Timeout,
    /// Probe has been sent but no response yet.
    Pending,
}

/// Unique identifier for a pending probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProbeId(u32);

/// Tracks capability probes and manages the upgrade lifecycle.
///
/// # Usage Pattern
///
/// 1. Create a `CapabilityProber` during session init (after raw mode).
/// 2. Call `send_all_probes` to emit queries for missing capabilities.
/// 3. Feed incoming terminal bytes to `process_response`.
/// 4. Call `check_timeouts` periodically.
/// 5. Apply confirmed upgrades to `TerminalCapabilities`.
///
/// # Upgrade-Only Guarantee
///
/// The prober only ever upgrades capabilities. If environment detection
/// already enabled a feature, it stays enabled regardless of probe results.
#[derive(Debug)]
pub struct CapabilityProber {
    /// Capabilities confirmed by probing.
    confirmed: Vec<ProbeableCapability>,
    /// Capabilities explicitly denied by the terminal.
    denied: Vec<ProbeableCapability>,
    /// Pending probes awaiting responses.
    pending: HashMap<ProbeId, (Instant, ProbeableCapability)>,
    /// Timeout for each probe.
    timeout: Duration,
    /// Counter for generating unique probe IDs.
    next_id: u32,
}

impl CapabilityProber {
    /// Create a new prober with the given per-probe timeout.
    #[must_use]
    pub fn new(timeout: Duration) -> Self {
        Self {
            confirmed: Vec::new(),
            denied: Vec::new(),
            pending: HashMap::new(),
            timeout,
            next_id: 0,
        }
    }

    /// Check whether a capability has been confirmed.
    #[must_use]
    pub fn is_confirmed(&self, cap: ProbeableCapability) -> bool {
        self.confirmed.contains(&cap)
    }

    /// Check whether a capability has been denied.
    #[must_use]
    pub fn is_denied(&self, cap: ProbeableCapability) -> bool {
        self.denied.contains(&cap)
    }

    /// Number of probes still awaiting responses.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// All confirmed capabilities.
    pub fn confirmed_capabilities(&self) -> &[ProbeableCapability] {
        &self.confirmed
    }

    /// Send all probes for capabilities not already present in `caps`.
    ///
    /// Returns the number of probes sent.
    ///
    /// # Errors
    ///
    /// Returns `Err` if writing to the terminal fails. Partial writes
    /// are tolerated — successfully sent probes are tracked.
    pub fn send_all_probes(
        &mut self,
        caps: &TerminalCapabilities,
        writer: &mut dyn std::io::Write,
    ) -> std::io::Result<usize> {
        let mut count = 0;

        for &cap in ProbeableCapability::ALL {
            if self.capability_already_detected(cap, caps) {
                continue;
            }
            if let Some(query) = probe_query_for(cap) {
                let id = self.next_probe_id();
                writer.write_all(query)?;
                self.pending.insert(id, (Instant::now(), cap));
                count += 1;
            }
        }
        writer.flush()?;
        Ok(count)
    }

    /// Process a terminal response buffer looking for probe answers.
    ///
    /// This should be called with bytes received from the terminal.
    /// Multiple responses in a single buffer are supported.
    pub fn process_response(&mut self, response: &[u8]) {
        // Check for all DECRPM (mode status reports): ESC [ ? <mode> ; <status> $ y
        for (mode, status) in parse_all_decrpm_responses(response) {
            self.handle_mode_report(mode, status);
        }

        // Check all DA1 replies for Sixel (attribute 4)
        for attrs in parse_all_da1_responses(response) {
            if attrs.contains(&4) {
                self.confirm(ProbeableCapability::Sixel);
            }
        }

        // Check all DA2 replies for terminal identification → infer capabilities
        for (term_type, _version) in parse_all_da2_responses(response) {
            self.infer_from_terminal_type(term_type);
        }
    }

    /// Expire probes that have exceeded their timeout.
    ///
    /// Timed-out probes are treated as "unsupported" (fail-open).
    pub fn check_timeouts(&mut self) {
        let now = Instant::now();
        let timed_out: Vec<ProbeId> = self
            .pending
            .iter()
            .filter(|(_, (sent, _))| now.saturating_duration_since(*sent) > self.timeout)
            .map(|(&id, _)| id)
            .collect();

        for id in timed_out {
            self.pending.remove(&id);
            // Timeout = assume unsupported (conservative fail-open).
        }
    }

    /// Apply confirmed upgrades to the given capabilities.
    ///
    /// This only enables features — it never disables them. Call this
    /// after `process_response` and `check_timeouts` to update the
    /// capability set with probe-confirmed features.
    pub fn apply_upgrades(&self, caps: &mut TerminalCapabilities) {
        for &cap in &self.confirmed {
            match cap {
                ProbeableCapability::TrueColor => {
                    caps.color_depth = ColorDepth::TrueColor;
                }
                ProbeableCapability::SynchronizedOutput => {
                    caps.sync_output = true;
                }
                ProbeableCapability::Hyperlinks => {
                    caps.osc8_hyperlinks = true;
                }
                ProbeableCapability::KittyKeyboard => {
                    caps.kitty_keyboard = true;
                }
                ProbeableCapability::Sixel => {
                    // Sixel is informational only — no field in TerminalCapabilities yet.
                }
                ProbeableCapability::FocusEvents => {
                    caps.focus_events = true;
                }
                ProbeableCapability::ScrollRegion => {
                    caps.scroll_region = true;
                }
            }
        }
    }

    // --- Internal helpers ---

    fn next_probe_id(&mut self) -> ProbeId {
        let id = ProbeId(self.next_id);
        self.next_id += 1;
        id
    }

    fn confirm(&mut self, cap: ProbeableCapability) {
        if !self.confirmed.contains(&cap) {
            self.confirmed.push(cap);
        }
        // Remove from pending if it was there.
        self.pending.retain(|_, (_, c)| *c != cap);
    }

    fn deny(&mut self, cap: ProbeableCapability) {
        if !self.denied.contains(&cap) {
            self.denied.push(cap);
        }
        self.pending.retain(|_, (_, c)| *c != cap);
    }

    fn capability_already_detected(
        &self,
        cap: ProbeableCapability,
        caps: &TerminalCapabilities,
    ) -> bool {
        match cap {
            ProbeableCapability::TrueColor => caps.supports_true_color(),
            ProbeableCapability::SynchronizedOutput => caps.sync_output,
            ProbeableCapability::Hyperlinks => caps.osc8_hyperlinks,
            ProbeableCapability::KittyKeyboard => caps.kitty_keyboard,
            ProbeableCapability::Sixel => false, // No field; always probe.
            ProbeableCapability::FocusEvents => caps.focus_events,
            ProbeableCapability::ScrollRegion => caps.scroll_region,
        }
    }

    fn handle_mode_report(&mut self, mode: u32, status: u32) {
        // DECRPM status: 1=set, 2=reset, 3=permanently set, 4=permanently reset, 0=unknown
        match mode {
            2026 => {
                // Synchronized output: one DECRPM status mapping for the whole
                // crate (`decrpm_status_supported`), so the async prober and
                // the synchronous `probe_capabilities` path cannot disagree
                // about "permanently reset" (4).
                match decrpm_status_supported(status) {
                    Some(true) => self.confirm(ProbeableCapability::SynchronizedOutput),
                    Some(false) => self.deny(ProbeableCapability::SynchronizedOutput),
                    None => {}
                }
            }
            2004 => {
                // Bracketed paste — informational, not tracked as ProbeableCapability.
            }
            1004 => {
                // Focus events: share the exact same DECRPM status mapping as
                // mode 2026 so status 4 ("permanently reset") and status 0
                // ("not recognized") deny rather than falsely confirming.
                match decrpm_status_supported(status) {
                    Some(true) => self.confirm(ProbeableCapability::FocusEvents),
                    Some(false) => self.deny(ProbeableCapability::FocusEvents),
                    None => {}
                }
            }
            _ => {}
        }
    }

    /// Infer capabilities from known DA2 terminal type IDs.
    fn infer_from_terminal_type(&mut self, term_type: u32) {
        match term_type {
            // xterm and derivatives
            41 => {
                self.confirm(ProbeableCapability::TrueColor);
                self.confirm(ProbeableCapability::Hyperlinks);
                self.confirm(ProbeableCapability::FocusEvents);
            }
            // VTE-based (GNOME Terminal, Tilix, etc.)
            65 => {
                self.confirm(ProbeableCapability::TrueColor);
                self.confirm(ProbeableCapability::Hyperlinks);
            }
            // mintty
            77 => {
                self.confirm(ProbeableCapability::TrueColor);
                self.confirm(ProbeableCapability::Hyperlinks);
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// DECRPM (DEC Private Mode Report) support
// ---------------------------------------------------------------------------

/// Query sequence for DECRPM mode status.
///
/// Format: `ESC [ ? <mode> $ p`
#[must_use]
pub fn decrpm_query(mode: u32) -> Vec<u8> {
    format!("\x1b[?{mode}$p").into_bytes()
}

/// Parse a DECRPM response.
///
/// Expected format: `ESC [ ? <mode> ; <status> $ y`
///
/// Status values:
/// - 0: not recognized
/// - 1: set
/// - 2: reset
/// - 3: permanently set
/// - 4: permanently reset
///
/// Returns `(mode, status)` or `None` on parse failure.
/// Parse all DECRPM responses (`ESC [ ? <mode> ; <status> $ y`) in a buffer.
fn parse_all_decrpm_responses(response: &[u8]) -> Vec<(u32, u32)> {
    let mut results = Vec::new();
    let mut offset = 0;
    while let Some(rel) = find_subsequence(&response[offset..], b"\x1b[?") {
        let start = offset + rel + 3;
        let tail = &response[start..];
        let param_len = tail
            .iter()
            .take_while(|&&b| b.is_ascii_digit() || b == b';')
            .count();
        if tail.get(param_len) == Some(&b'$')
            && tail.get(param_len + 1) == Some(&b'y')
            && let Ok(params) = std::str::from_utf8(&tail[..param_len])
            && let Some((mode_str, status_str)) = params.split_once(';')
            && !status_str.contains(';')
            && let (Ok(mode), Ok(status)) = (mode_str.parse::<u32>(), status_str.parse::<u32>())
        {
            results.push((mode, status));
            offset = start + param_len + 2;
            continue;
        }
        offset = start;
    }
    results
}

#[must_use]
pub fn parse_decrpm_response(response: &[u8]) -> Option<(u32, u32)> {
    parse_all_decrpm_responses(response).into_iter().next()
}

/// Return the probe query bytes for a given capability.
///
/// Returns `None` if the capability doesn't have a direct query
/// (it may be inferred from DA1/DA2 responses instead).
fn probe_query_for(cap: ProbeableCapability) -> Option<&'static [u8]> {
    match cap {
        ProbeableCapability::TrueColor => Some(DA2_QUERY),
        ProbeableCapability::SynchronizedOutput => Some(DECRPM_2026_QUERY),
        ProbeableCapability::Hyperlinks => Some(DA2_QUERY),
        ProbeableCapability::KittyKeyboard => None, // Inferred from DA2 terminal type.
        ProbeableCapability::Sixel => Some(DA1_QUERY),
        ProbeableCapability::FocusEvents => None, // Inferred from DA2.
        ProbeableCapability::ScrollRegion => None, // Runtime DECSTBM self-test (G05.4), not a query.
    }
}

// Use the unix-only query constants when available.
#[cfg(not(unix))]
const DA1_QUERY: &[u8] = b"\x1b[c";
#[cfg(not(unix))]
const DA2_QUERY: &[u8] = b"\x1b[>c";

// --- Integration with TerminalCapabilities ---

impl TerminalCapabilities {
    /// Refine capabilities using runtime probe results.
    ///
    /// Only fields where the probe returned a definitive answer are
    /// updated. Fields where the probe timed out or returned
    /// unrecognizable data remain unchanged (fail-open).
    pub fn refine_from_probe(&mut self, result: &ProbeResult) {
        // DA2 terminal identification can detect multiplexers that
        // weren't caught by environment variables.
        if let Some(term_type) = result.da2_terminal_type {
            match term_type {
                83 => self.in_screen = true, // GNU screen
                84 => self.in_tmux = true,   // tmux
                _ => {}
            }
        }

        // DA1 attributes can confirm feature support.
        if let Some(ref attrs) = result.da1_attributes {
            // Attribute 22 confirms basic ANSI color support. It does not
            // distinguish 256-color or truecolor terminals.
            if attrs.contains(&22) && self.color_depth == ColorDepth::Mono {
                self.color_depth = ColorDepth::Ansi16;
            }
        }

        // Probe replies are combined with the environment evidence through
        // the log-Bayes-factor ledger (`ledger_for`, the same rows the runtime
        // exports as `capability_decision`); an upgrade is applied when the
        // posterior clears `DECISION_THRESHOLD`. UPGRADE ONLY: a capability
        // the environment or the allowlist already granted is never taken
        // away by a negative or absent reply, because terminfo under-reports
        // truecolor (`COLORTERM` stripped over `ssh` is the case the probe
        // exists for) and the allowlist knows terminals that ignore DECRPM.
        // Multiplexer policy (`use_sync_output`) still applies on top.
        let in_mux = self.in_any_mux();
        if !self.supports_true_color()
            && ledger_for(
                ProbeableCapability::TrueColor,
                false,
                ProbeOutcome::from_reply(result.true_color),
                None,
                in_mux,
            )
            .probability()
                >= DECISION_THRESHOLD
        {
            self.color_depth = ColorDepth::TrueColor;
        }
        if !self.sync_output
            && ledger_for(
                ProbeableCapability::SynchronizedOutput,
                false,
                ProbeOutcome::from_reply(result.sync_output),
                None,
                in_mux,
            )
            .probability()
                >= DECISION_THRESHOLD
        {
            self.sync_output = true;
        }
    }
}

// =========================================================================
// Evidence Ledger: Bayesian capability confidence (bd-4kq0.7.2)
// =========================================================================

/// A single piece of evidence for or against a capability.
#[derive(Debug, Clone)]
pub struct EvidenceEntry {
    /// What kind of evidence this is.
    pub source: EvidenceSource,
    /// Log-odds contribution (positive = supports, negative = refutes).
    pub log_odds: f64,
}

/// Source of a capability evidence observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceSource {
    /// Environment variable detection (e.g., COLORTERM=truecolor).
    Environment,
    /// DA1 primary device attributes response.
    Da1Response,
    /// DA2 secondary device attributes response.
    Da2Response,
    /// DECRPM mode report.
    DecrpmResponse,
    /// OSC 11 background color probe.
    OscResponse,
    /// Probe timed out — weak negative evidence.
    Timeout,
    /// Conservative prior (no evidence).
    Prior,
    /// XTGETTCAP `RGB` reply (truecolor).
    XtgettcapResponse,
    /// Operator switch (`FTUI_SYNC_OUTPUT`, `FTUI_SCROLL_REGION`): an explicit
    /// statement that outranks every heuristic.
    Operator,
}

impl EvidenceSource {
    /// Stable lowercase name used in evidence JSONL.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Environment => "environment",
            Self::Da1Response => "da1_response",
            Self::Da2Response => "da2_response",
            Self::DecrpmResponse => "decrpm_response",
            Self::OscResponse => "osc_response",
            Self::Timeout => "timeout",
            Self::Prior => "prior",
            Self::XtgettcapResponse => "xtgettcap_response",
            Self::Operator => "operator",
        }
    }
}

/// Bayesian evidence ledger for a single capability.
///
/// Maintains a log-odds representation of confidence:
/// - `log_odds = 0.0` → 50% confidence (no evidence)
/// - `log_odds > 0` → more likely supported
/// - `log_odds < 0` → more likely unsupported
///
/// The ledger accumulates evidence entries, each contributing an
/// additive log-odds factor. The total log-odds is the sum.
///
/// # Confidence Interpretation
///
/// | Log-odds | Probability | Interpretation |
/// |----------|-------------|----------------|
/// | -4.6     | ~1%         | Very unlikely  |
/// | -2.2     | ~10%        | Unlikely       |
/// | 0.0      | 50%         | No evidence    |
/// | +2.2     | ~90%        | Likely         |
/// | +4.6     | ~99%        | Very likely    |
///
/// # Fail-Open Default
///
/// Missing data yields `log_odds = 0.0` (agnostic). The consumer
/// decides the threshold for enabling a feature (typically > 0).
#[derive(Debug, Clone)]
pub struct CapabilityLedger {
    /// The capability this ledger tracks.
    pub capability: ProbeableCapability,
    /// Accumulated log-odds (sum of all evidence).
    total_log_odds: f64,
    /// Individual evidence entries for inspection.
    entries: Vec<EvidenceEntry>,
}

impl CapabilityLedger {
    /// Create a new ledger with an agnostic prior (log-odds = 0).
    #[must_use]
    pub fn new(capability: ProbeableCapability) -> Self {
        Self {
            capability,
            total_log_odds: 0.0,
            entries: Vec::new(),
        }
    }

    /// Create a ledger with a custom prior log-odds.
    ///
    /// Use negative values for conservative priors (assume unsupported).
    #[must_use]
    pub fn with_prior(capability: ProbeableCapability, prior_log_odds: f64) -> Self {
        let mut ledger = Self::new(capability);
        if prior_log_odds.abs() > f64::EPSILON {
            ledger.record(EvidenceSource::Prior, prior_log_odds);
        }
        ledger
    }

    /// Record a new piece of evidence.
    pub fn record(&mut self, source: EvidenceSource, log_odds: f64) {
        self.total_log_odds += log_odds;
        self.entries.push(EvidenceEntry { source, log_odds });
    }

    /// Total accumulated log-odds.
    #[must_use]
    pub fn log_odds(&self) -> f64 {
        self.total_log_odds
    }

    /// Convert log-odds to probability (0.0–1.0).
    ///
    /// Uses the logistic function: `P = 1 / (1 + e^(-log_odds))`.
    #[must_use]
    pub fn probability(&self) -> f64 {
        logistic(self.total_log_odds)
    }

    /// Whether the evidence supports the capability (log-odds > 0).
    #[must_use]
    pub fn is_supported(&self) -> bool {
        self.total_log_odds > 0.0
    }

    /// Whether confidence exceeds a threshold probability.
    #[must_use]
    pub fn confident_at(&self, threshold: f64) -> bool {
        self.probability() >= threshold
    }

    /// Number of evidence entries.
    #[must_use]
    pub fn evidence_count(&self) -> usize {
        self.entries.len()
    }

    /// Inspect all evidence entries.
    pub fn entries(&self) -> &[EvidenceEntry] {
        &self.entries
    }

    /// Reset to agnostic state.
    pub fn clear(&mut self) {
        self.total_log_odds = 0.0;
        self.entries.clear();
    }
}

/// Logistic function: maps log-odds to probability.
fn logistic(log_odds: f64) -> f64 {
    // Clamp to avoid overflow in exp.
    let clamped = log_odds.clamp(-20.0, 20.0);
    1.0 / (1.0 + (-clamped).exp())
}

// --- Standard evidence weights (Bayes factors as log-odds) ---

/// Evidence weights for common probe outcomes.
///
/// These are log Bayes factors: `ln(P(data|H) / P(data|¬H))`.
pub mod evidence_weights {
    /// Environment variable explicitly indicates support (e.g., COLORTERM=truecolor).
    /// Strong positive: ~95% likelihood ratio.
    pub const ENV_POSITIVE: f64 = 3.0;

    /// Environment variable absent but not definitive.
    /// Weak negative: ~40% likelihood ratio.
    pub const ENV_ABSENT: f64 = -0.4;

    /// DA2 terminal type matches known-good terminal.
    /// Moderate positive: ~85% likelihood ratio.
    pub const DA2_KNOWN_TERMINAL: f64 = 1.8;

    /// DA1 attribute code confirms feature.
    /// Strong positive: ~97% likelihood ratio.
    pub const DA1_CONFIRMED: f64 = 3.5;

    /// DECRPM confirms mode is recognized (status 1–4).
    /// Very strong: terminal explicitly reports capability.
    pub const DECRPM_CONFIRMED: f64 = 4.6;

    /// DECRPM denies mode (status 0).
    /// Very strong negative.
    pub const DECRPM_DENIED: f64 = -4.6;

    /// Probe timed out — weak negative evidence (could be slow terminal).
    pub const TIMEOUT: f64 = -0.7;

    /// Multiplexer detected — slight negative for passthrough features.
    pub const MUX_PENALTY: f64 = -0.5;
    /// XTGETTCAP `RGB` answered: as authoritative as a DECRPM reply.
    pub const XTGETTCAP_CONFIRMED: f64 = 4.6;
    /// XTGETTCAP explicitly reported `RGB` unsupported.
    pub const XTGETTCAP_DENIED: f64 = -4.6;
    /// Operator switch (`FTUI_*=1|0`): applied with this sign, it saturates
    /// the posterior (~99.99%) so no heuristic can outvote it.
    pub const OPERATOR_OVERRIDE: f64 = 9.2;
}

/// Convenience: build a complete evidence ledger from a `CapabilityProber` state.
///
/// This is the primary integration point between the probe lifecycle
/// and the Bayesian confidence model.
impl CapabilityProber {
    /// Build evidence ledgers for all probeable capabilities using
    /// current confirmed/denied/timeout state plus environment data.
    pub fn build_ledgers(&self, caps: &TerminalCapabilities) -> Vec<CapabilityLedger> {
        ProbeableCapability::ALL
            .iter()
            .map(|&cap| self.build_ledger_for(cap, caps))
            .collect()
    }

    /// Build an evidence ledger for a single capability.
    fn build_ledger_for(
        &self,
        cap: ProbeableCapability,
        caps: &TerminalCapabilities,
    ) -> CapabilityLedger {
        let mut ledger = CapabilityLedger::new(cap);

        // 1. Environment evidence.
        if self.capability_already_detected(cap, caps) {
            ledger.record(EvidenceSource::Environment, evidence_weights::ENV_POSITIVE);
        } else {
            ledger.record(EvidenceSource::Environment, evidence_weights::ENV_ABSENT);
        }

        // 2. Probe evidence.
        if self.is_confirmed(cap) {
            // Determine the strongest source.
            let weight = match cap {
                ProbeableCapability::Sixel => evidence_weights::DA1_CONFIRMED,
                ProbeableCapability::SynchronizedOutput | ProbeableCapability::FocusEvents => {
                    evidence_weights::DECRPM_CONFIRMED
                }
                _ => evidence_weights::DA2_KNOWN_TERMINAL,
            };
            let source = match cap {
                ProbeableCapability::Sixel => EvidenceSource::Da1Response,
                ProbeableCapability::SynchronizedOutput | ProbeableCapability::FocusEvents => {
                    EvidenceSource::DecrpmResponse
                }
                _ => EvidenceSource::Da2Response,
            };
            ledger.record(source, weight);
        } else if self.is_denied(cap) {
            ledger.record(
                EvidenceSource::DecrpmResponse,
                evidence_weights::DECRPM_DENIED,
            );
        }
        // Note: probes that timed out are no longer in pending after check_timeouts().
        // We don't add timeout evidence here because we can't distinguish
        // "timed out" from "never probed". The caller should use
        // `record_timeout` explicitly if needed.

        // 3. Multiplexer penalty.
        if caps.in_any_mux() {
            ledger.record(EvidenceSource::Environment, evidence_weights::MUX_PENALTY);
        }

        ledger
    }

    /// Record timeout evidence for a capability that didn't respond.
    pub fn record_timeout_evidence(&self, ledger: &mut CapabilityLedger) {
        ledger.record(EvidenceSource::Timeout, evidence_weights::TIMEOUT);
    }
}

// ============================================================================
// Capability decision ledger: what the runtime decided for this session, and why
// ============================================================================

/// What a single live probe said about one capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The probe was not sent (skipped by policy, disabled, or no query exists).
    NotProbed,
    /// The terminal answered positively.
    Confirmed,
    /// The terminal answered negatively.
    Denied,
    /// The probe was sent and no answer arrived within the timeout.
    Timeout,
}

impl ProbeOutcome {
    /// Stable lowercase name used in evidence JSONL.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::NotProbed => "not_probed",
            Self::Confirmed => "confirmed",
            Self::Denied => "denied",
            Self::Timeout => "timeout",
        }
    }

    /// Classify a synchronous probe answer (`None` = no reply in time).
    #[must_use]
    pub const fn from_answer(probed: bool, answer: Option<bool>) -> Self {
        match (probed, answer) {
            (false, _) => Self::NotProbed,
            (true, Some(true)) => Self::Confirmed,
            (true, Some(false)) => Self::Denied,
            (true, None) => Self::Timeout,
        }
    }

    /// Classify a reply when it is unknown whether the query was sent
    /// (`refine_from_probe` only sees the `ProbeResult`): a missing reply
    /// counts as "not probed", which carries no evidence either way.
    #[must_use]
    pub const fn from_reply(answer: Option<bool>) -> Self {
        match answer {
            Some(true) => Self::Confirmed,
            Some(false) => Self::Denied,
            None => Self::NotProbed,
        }
    }
}

/// Posterior probability a capability's ledger must reach before a probe
/// upgrade is applied (`TerminalCapabilities::refine_from_probe`).
///
/// With the weights in [`evidence_weights`], a confirmed XTGETTCAP or DECRPM
/// reply on top of absent environment evidence reaches ~0.98 (~0.98 with the
/// multiplexer penalty), while a denial, a timeout, or no probe at all stays
/// below 0.5, so the threshold separates "the terminal said yes" from every
/// weaker signal with margin on both sides.
pub const DECISION_THRESHOLD: f64 = 0.8;

/// Build the evidence ledger for one capability from the signals the live
/// probe path knows about: environment/identity detection, the probe reply,
/// the multiplexer penalty and the operator switch.
///
/// This is the production combiner: `refine_from_probe` decides upgrades from
/// its posterior and `decisions_from_probe` exports the same rows as
/// `capability_decision` evidence, so the log never disagrees with the code.
#[must_use]
pub fn ledger_for(
    capability: ProbeableCapability,
    env_detected: bool,
    probe: ProbeOutcome,
    operator_override: Option<bool>,
    in_mux: bool,
) -> CapabilityLedger {
    let mut ledger = CapabilityLedger::new(capability);
    ledger.record(
        EvidenceSource::Environment,
        if env_detected {
            evidence_weights::ENV_POSITIVE
        } else {
            evidence_weights::ENV_ABSENT
        },
    );
    let (source, confirmed, denied) = probe_evidence_for(capability);
    match probe {
        ProbeOutcome::Confirmed => ledger.record(source, confirmed),
        ProbeOutcome::Denied => ledger.record(source, denied),
        ProbeOutcome::Timeout => {
            ledger.record(EvidenceSource::Timeout, evidence_weights::TIMEOUT);
        }
        ProbeOutcome::NotProbed => {}
    }
    if in_mux {
        ledger.record(EvidenceSource::Environment, evidence_weights::MUX_PENALTY);
    }
    if let Some(forced) = operator_override {
        let weight = if forced {
            evidence_weights::OPERATOR_OVERRIDE
        } else {
            -evidence_weights::OPERATOR_OVERRIDE
        };
        ledger.record(EvidenceSource::Operator, weight);
    }
    ledger
}

/// How the runtime arrived at the policy value of one capability for this
/// session: environment detection, the live probe, the multiplexer rule and
/// the operator switch, plus the Bayesian ledger that weighs them.
///
/// Exported by the runtime as a `capability_decision` evidence row so "why
/// did sync output stay off on my terminal?" is answered by one grep of the
/// evidence file instead of a rebuild with tracing enabled.
#[derive(Debug, Clone)]
pub struct CapabilityDecision {
    /// Which capability this row decides.
    pub capability: ProbeableCapability,
    /// Value from environment/identity detection, before any probe.
    pub env_detected: bool,
    /// What the live probe said.
    pub probe: ProbeOutcome,
    /// Operator switch applied (`Some(true)` forced on, `Some(false)` off).
    pub operator_override: Option<bool>,
    /// Whether a multiplexer was detected (policy veto for sync/scroll region).
    pub in_mux: bool,
    /// The value the runtime actually uses (the policy method's answer).
    pub final_value: bool,
    /// Evidence ledger behind the decision.
    pub ledger: CapabilityLedger,
}

impl CapabilityDecision {
    /// Construct a capability decision and its backing evidence ledger.
    #[must_use]
    pub fn build(
        capability: ProbeableCapability,
        env_detected: bool,
        probe: ProbeOutcome,
        operator_override: Option<bool>,
        in_mux: bool,
        final_value: bool,
    ) -> Self {
        let ledger = ledger_for(capability, env_detected, probe, operator_override, in_mux);
        Self {
            capability,
            env_detected,
            probe,
            operator_override,
            in_mux,
            final_value,
            ledger,
        }
    }

    /// One JSONL row (`"event":"capability_decision"`), without a newline.
    #[must_use]
    pub fn to_jsonl(&self) -> String {
        let mut evidence = String::new();
        for (i, entry) in self.ledger.entries().iter().enumerate() {
            if i > 0 {
                evidence.push(',');
            }
            evidence.push_str(&format!(
                r#"{{"source":"{}","log_odds":{:.4}}}"#,
                entry.source.as_str(),
                entry.log_odds
            ));
        }
        let operator_override = match self.operator_override {
            Some(true) => "true",
            Some(false) => "false",
            None => "null",
        };
        format!(
            r#"{{"event":"capability_decision","capability":"{}","env_detected":{},"probe":"{}","operator_override":{},"in_mux":{},"final":{},"log_odds":{:.4},"probability":{:.6},"evidence":[{}]}}"#,
            self.capability.as_str(),
            self.env_detected,
            self.probe.as_str(),
            operator_override,
            self.in_mux,
            self.final_value,
            self.ledger.log_odds(),
            self.ledger.probability(),
            evidence
        )
    }
}

/// Evidence source and (confirmed, denied) weights for a capability's probe,
/// mirroring `CapabilityProber::build_ledger_for`.
fn probe_evidence_for(cap: ProbeableCapability) -> (EvidenceSource, f64, f64) {
    match cap {
        ProbeableCapability::TrueColor => (
            EvidenceSource::XtgettcapResponse,
            evidence_weights::XTGETTCAP_CONFIRMED,
            evidence_weights::XTGETTCAP_DENIED,
        ),
        ProbeableCapability::SynchronizedOutput | ProbeableCapability::FocusEvents => (
            EvidenceSource::DecrpmResponse,
            evidence_weights::DECRPM_CONFIRMED,
            evidence_weights::DECRPM_DENIED,
        ),
        ProbeableCapability::Sixel => (
            EvidenceSource::Da1Response,
            evidence_weights::DA1_CONFIRMED,
            -evidence_weights::DA1_CONFIRMED,
        ),
        ProbeableCapability::Hyperlinks
        | ProbeableCapability::KittyKeyboard
        | ProbeableCapability::ScrollRegion => (
            EvidenceSource::Da2Response,
            evidence_weights::DA2_KNOWN_TERMINAL,
            -evidence_weights::DA2_KNOWN_TERMINAL,
        ),
    }
}

/// Build the decision rows for one live probe run.
///
/// `before` is the detected capability set the probe started from, `config`
/// says which queries were sent, `result` what came back, `overrides` which
/// operator switches were applied afterwards, and `after` the final
/// capability set the runtime uses. Rows cover the capabilities the live probe
/// path decides: truecolor, synchronized output and the scroll-region policy.
#[must_use]
pub fn decisions_from_probe(
    before: &TerminalCapabilities,
    config: &ProbeConfig,
    result: &ProbeResult,
    overrides: PolicyOverrides,
    after: &TerminalCapabilities,
) -> Vec<CapabilityDecision> {
    let in_mux = after.in_any_mux();
    vec![
        CapabilityDecision::build(
            ProbeableCapability::TrueColor,
            before.supports_true_color(),
            ProbeOutcome::from_answer(config.probe_truecolor, result.true_color),
            None,
            in_mux,
            after.supports_true_color(),
        ),
        CapabilityDecision::build(
            ProbeableCapability::SynchronizedOutput,
            before.sync_output,
            ProbeOutcome::from_answer(config.probe_sync_output, result.sync_output),
            overrides.sync_output,
            in_mux,
            after.use_sync_output(),
        ),
        CapabilityDecision::build(
            ProbeableCapability::ScrollRegion,
            before.scroll_region,
            ProbeOutcome::NotProbed,
            overrides.scroll_region,
            in_mux,
            after.use_scroll_region(),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::net::UnixStream;

    // --- DA1 parsing tests ---

    #[test]
    fn parse_da1_basic() {
        // VT220 response: ESC [ ? 1 ; 2 ; 4 c
        let response = b"\x1b[?1;2;4c";
        let attrs = parse_da1_response(response).unwrap();
        assert_eq!(attrs, vec![1, 2, 4]);
    }

    #[test]
    fn parse_da1_single_attr() {
        let response = b"\x1b[?6c";
        let attrs = parse_da1_response(response).unwrap();
        assert_eq!(attrs, vec![6]);
    }

    #[test]
    fn parse_da1_sixel_and_regis() {
        let response = b"\x1b[?1;2;3;4;6c";
        let attrs = parse_da1_response(response).unwrap();
        assert!(attrs.contains(&3)); // ReGIS
        assert!(attrs.contains(&4)); // Sixel
    }

    #[test]
    fn parse_da1_with_leading_garbage() {
        // Response might have stray bytes before the actual response.
        let mut data = Vec::new();
        data.extend_from_slice(b"garbage");
        data.extend_from_slice(b"\x1b[?1;4c");
        let attrs = parse_da1_response(&data).unwrap();
        assert_eq!(attrs, vec![1, 4]);
    }

    #[test]
    fn parse_da1_empty_response() {
        assert!(parse_da1_response(b"").is_none());
    }

    #[test]
    fn parse_da1_malformed_no_question_mark() {
        let response = b"\x1b[1;2c";
        assert!(parse_da1_response(response).is_none());
    }

    #[test]
    fn parse_da1_malformed_no_terminator() {
        let response = b"\x1b[?1;2;4";
        assert!(parse_da1_response(response).is_none());
    }

    #[test]
    fn parse_da1_malformed_garbage() {
        let response = b"not a terminal response at all";
        assert!(parse_da1_response(response).is_none());
    }

    // --- DA2 parsing tests ---

    #[test]
    fn parse_da2_xterm() {
        // xterm: ESC [ > 41 ; 354 ; 0 c
        let response = b"\x1b[>41;354;0c";
        let (term_type, version) = parse_da2_response(response).unwrap();
        assert_eq!(term_type, 41);
        assert_eq!(version, 354);
    }

    #[test]
    fn parse_da2_vt100() {
        let response = b"\x1b[>0;115;0c";
        let (term_type, version) = parse_da2_response(response).unwrap();
        assert_eq!(term_type, 0);
        assert_eq!(version, 115);
    }

    #[test]
    fn parse_da2_mintty() {
        let response = b"\x1b[>77;30600;0c";
        let (term_type, version) = parse_da2_response(response).unwrap();
        assert_eq!(term_type, 77);
        assert_eq!(version, 30600);
    }

    #[test]
    fn parse_da2_two_params() {
        // Some terminals omit the third parameter.
        let response = b"\x1b[>1;220c";
        let (term_type, version) = parse_da2_response(response).unwrap();
        assert_eq!(term_type, 1);
        assert_eq!(version, 220);
    }

    #[test]
    fn parse_da2_with_leading_garbage() {
        let mut data = Vec::new();
        data.extend_from_slice(b"junk");
        data.extend_from_slice(b"\x1b[>41;354;0c");
        let (term_type, version) = parse_da2_response(&data).unwrap();
        assert_eq!(term_type, 41);
        assert_eq!(version, 354);
    }

    #[test]
    fn parse_da2_empty_response() {
        assert!(parse_da2_response(b"").is_none());
    }

    #[test]
    fn parse_da2_malformed_single_param() {
        let response = b"\x1b[>41c";
        assert!(parse_da2_response(response).is_none());
    }

    #[test]
    fn parse_da2_malformed_no_terminator() {
        let response = b"\x1b[>41;354;0";
        assert!(parse_da2_response(response).is_none());
    }

    // --- DA2 ID to name ---

    #[test]
    fn da2_known_names() {
        assert_eq!(da2_id_to_name(0), "vt100");
        assert_eq!(da2_id_to_name(41), "xterm");
        assert_eq!(da2_id_to_name(77), "mintty");
        assert_eq!(da2_id_to_name(83), "screen");
        assert_eq!(da2_id_to_name(84), "tmux");
        assert_eq!(da2_id_to_name(85), "rxvt-unicode");
    }

    #[test]
    fn da2_unknown_id() {
        assert_eq!(da2_id_to_name(999), "unknown");
    }

    // --- Background color parsing tests ---

    #[cfg(unix)]
    #[test]
    fn parse_bg_dark() {
        // Dark background: rgb:0000/0000/0000 (black)
        let response = b"\x1b]11;rgb:0000/0000/0000\x1b\\";
        assert_eq!(parse_background_response(response), Some(true));
    }

    #[cfg(unix)]
    #[test]
    fn parse_bg_light() {
        // Light background: rgb:ffff/ffff/ffff (white)
        let response = b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\";
        assert_eq!(parse_background_response(response), Some(false));
    }

    #[cfg(unix)]
    #[test]
    fn parse_bg_dark_solarized() {
        // Solarized Dark base03: #002b36 → rgb:0000/2b2b/3636
        let response = b"\x1b]11;rgb:0000/2b2b/3636\x1b\\";
        assert_eq!(parse_background_response(response), Some(true));
    }

    #[cfg(unix)]
    #[test]
    fn parse_bg_light_solarized() {
        // Solarized Light base3: #fdf6e3 → rgb:fdfd/f6f6/e3e3
        let response = b"\x1b]11;rgb:fdfd/f6f6/e3e3\x1b\\";
        assert_eq!(parse_background_response(response), Some(false));
    }

    #[cfg(unix)]
    #[test]
    fn parse_bg_bel_terminator() {
        // Some terminals use BEL instead of ST.
        let response = b"\x1b]11;rgb:0000/0000/0000\x07";
        assert_eq!(parse_background_response(response), Some(true));
    }

    #[cfg(unix)]
    #[test]
    fn parse_bg_two_digit_hex() {
        // Some terminals report 2-digit hex: rgb:00/00/00
        let response = b"\x1b]11;rgb:00/00/00\x1b\\";
        assert_eq!(parse_background_response(response), Some(true));

        let response = b"\x1b]11;rgb:ff/ff/ff\x1b\\";
        assert_eq!(parse_background_response(response), Some(false));
    }

    #[cfg(unix)]
    #[test]
    fn parse_bg_empty_response() {
        assert!(parse_background_response(b"").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn parse_bg_malformed_no_rgb() {
        let response = b"\x1b]11;something\x1b\\";
        assert!(parse_background_response(response).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn parse_bg_malformed_incomplete_rgb() {
        let response = b"\x1b]11;rgb:0000/0000\x1b\\";
        assert!(parse_background_response(response).is_none());
    }

    // --- Color component parsing ---

    #[cfg(unix)]
    #[test]
    fn parse_component_four_digit() {
        assert_eq!(parse_color_component("ffff"), Some(0xffff));
        assert_eq!(parse_color_component("0000"), Some(0));
        assert_eq!(parse_color_component("8080"), Some(0x8080));
    }

    #[cfg(unix)]
    #[test]
    fn parse_component_two_digit() {
        assert_eq!(parse_color_component("ff"), Some(0xff));
        assert_eq!(parse_color_component("00"), Some(0));
        assert_eq!(parse_color_component("80"), Some(0x80));
    }

    #[cfg(unix)]
    #[test]
    fn parse_component_empty() {
        assert!(parse_color_component("").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn parse_component_invalid() {
        assert!(parse_color_component("zzzz").is_none());
    }

    // --- Response completeness ---

    #[cfg(unix)]
    #[test]
    fn response_complete_csi() {
        assert!(is_response_complete(b"\x1b[?1;2c"));
        assert!(is_response_complete(b"\x1b[>41;354c"));
    }

    #[cfg(unix)]
    #[test]
    fn response_complete_osc_bel() {
        assert!(is_response_complete(b"\x1b]11;rgb:0/0/0\x07"));
    }

    #[cfg(unix)]
    #[test]
    fn response_complete_osc_st() {
        assert!(is_response_complete(b"\x1b]11;rgb:0/0/0\x1b\\"));
    }

    #[cfg(unix)]
    #[test]
    fn response_incomplete_csi() {
        assert!(!is_response_complete(b"\x1b[?1;2"));
        assert!(!is_response_complete(b"\x1b["));
    }

    #[cfg(unix)]
    #[test]
    fn response_incomplete_osc() {
        assert!(!is_response_complete(b"\x1b]11;rgb:0/0/0"));
    }

    #[cfg(unix)]
    #[test]
    fn response_incomplete_too_short() {
        assert!(!is_response_complete(b""));
        assert!(!is_response_complete(b"\x1b"));
        assert!(!is_response_complete(b"\x1b["));
    }

    // --- Subsequence finder ---

    #[test]
    fn find_subseq_present() {
        assert_eq!(find_subsequence(b"hello world", b"world"), Some(6));
        assert_eq!(find_subsequence(b"\x1b[?1c", b"\x1b[?"), Some(0));
    }

    #[test]
    fn find_subseq_absent() {
        assert!(find_subsequence(b"hello", b"world").is_none());
        assert!(find_subsequence(b"", b"x").is_none());
    }

    #[test]
    fn find_subseq_at_start() {
        assert_eq!(find_subsequence(b"abc", b"ab"), Some(0));
    }

    // --- ProbeConfig defaults ---

    #[test]
    fn default_config() {
        let config = ProbeConfig::default();
        assert_eq!(config.timeout, Duration::from_millis(500));
        assert!(config.probe_da1);
        assert!(config.probe_da2);
        assert!(!config.probe_background);
        assert!(config.probe_truecolor);
    }

    #[test]
    fn probe_config_all_disabled_is_noop() {
        let config = ProbeConfig {
            timeout: Duration::from_millis(1),
            probe_da1: false,
            probe_da2: false,
            probe_background: false,
            probe_truecolor: false,
            probe_sync_output: false,
        };
        let result = probe_capabilities(&config);
        assert_eq!(result, ProbeResult::default());
    }

    // --- ProbeResult defaults ---

    #[test]
    fn default_result_is_all_none() {
        let result = ProbeResult::default();
        assert!(result.da1_attributes.is_none());
        assert!(result.da2_terminal_type.is_none());
        assert!(result.da2_version.is_none());
        assert!(result.dark_background.is_none());
    }

    // --- Refine integration ---

    #[test]
    fn refine_empty_result_is_noop() {
        let mut caps = TerminalCapabilities::basic();
        let original = caps;
        caps.refine_from_probe(&ProbeResult::default());
        assert_eq!(caps, original);
    }

    #[test]
    fn refine_detects_tmux_from_da2() {
        let mut caps = TerminalCapabilities::basic();
        assert!(!caps.in_tmux);

        let result = ProbeResult {
            da2_terminal_type: Some(84), // tmux
            ..ProbeResult::default()
        };
        caps.refine_from_probe(&result);
        assert!(caps.in_tmux);
    }

    #[test]
    fn refine_detects_screen_from_da2() {
        let mut caps = TerminalCapabilities::basic();
        assert!(!caps.in_screen);

        let result = ProbeResult {
            da2_terminal_type: Some(83), // screen
            ..ProbeResult::default()
        };
        caps.refine_from_probe(&result);
        assert!(caps.in_screen);
    }

    #[test]
    fn refine_upgrades_color_from_da1() {
        let mut caps = TerminalCapabilities::basic();
        assert_eq!(caps.color_depth, ColorDepth::Mono);

        let result = ProbeResult {
            da1_attributes: Some(vec![1, 6, 22]),
            ..ProbeResult::default()
        };
        caps.refine_from_probe(&result);
        assert_eq!(caps.color_depth, ColorDepth::Ansi16);
    }

    #[test]
    fn refine_does_not_downgrade_color() {
        let mut caps = TerminalCapabilities::basic();
        caps.color_depth = ColorDepth::Ansi256;

        // DA1 without attribute 22 should NOT downgrade.
        let result = ProbeResult {
            da1_attributes: Some(vec![1, 6]),
            ..ProbeResult::default()
        };
        caps.refine_from_probe(&result);
        assert_eq!(caps.color_depth, ColorDepth::Ansi256);
    }

    // --- XTGETTCAP truecolor (RGB) probe ---
    // (`is_response_complete` / `parse_xtgettcap_truecolor` are `#[cfg(unix)]`,
    // so the tests that exercise them must be gated to match — otherwise the
    // non-Unix `cargo test` build fails to compile.)

    #[cfg(unix)]
    #[test]
    fn response_complete_dcs_terminators() {
        // XTGETTCAP reply terminated by ST (ESC \) or BEL.
        assert!(is_response_complete(b"\x1bP1+r524742=8\x1b\\"));
        assert!(is_response_complete(b"\x1bP0+r524742\x1b\\"));
        assert!(is_response_complete(b"\x1bP1+r524742=8\x07"));
        // Not complete without a terminator.
        assert!(!is_response_complete(b"\x1bP1+r524742=8"));
    }

    #[cfg(unix)]
    #[test]
    fn parse_xtgettcap_truecolor_positive() {
        // ESC P 1 + r 524742 [= value] ESC \  -> RGB supported.
        assert_eq!(
            parse_xtgettcap_truecolor(b"\x1bP1+r524742=8\x1b\\"),
            Some(true)
        );
        assert_eq!(
            parse_xtgettcap_truecolor(b"\x1bP1+r524742\x1b\\"),
            Some(true)
        );
    }

    #[cfg(unix)]
    #[test]
    fn parse_xtgettcap_truecolor_negative() {
        assert_eq!(
            parse_xtgettcap_truecolor(b"\x1bP0+r524742\x1b\\"),
            Some(false)
        );
    }

    #[cfg(unix)]
    #[test]
    fn parse_xtgettcap_truecolor_other_cap_or_garbage_is_inconclusive() {
        // A positive report for a DIFFERENT cap (5463 = "Tc", not RGB=524742)
        // must not be misread as an RGB confirmation.
        assert_eq!(parse_xtgettcap_truecolor(b"\x1bP1+r5463=1\x1b\\"), None);
        assert_eq!(parse_xtgettcap_truecolor(b"not a terminal reply"), None);
    }

    #[test]
    fn refine_upgrades_truecolor_from_probe() {
        let mut caps = TerminalCapabilities::basic();
        assert_eq!(caps.color_depth, ColorDepth::Mono);
        let result = ProbeResult {
            true_color: Some(true),
            ..ProbeResult::default()
        };
        caps.refine_from_probe(&result);
        assert_eq!(
            caps.color_depth,
            ColorDepth::TrueColor,
            "a positive RGB probe must upgrade to truecolor (the ssh/COLORTERM-stripped recovery)"
        );
        assert!(caps.supports_256_colors(), "truecolor implies 256-color");
    }

    #[test]
    fn refine_does_not_downgrade_truecolor_on_negative_probe() {
        let mut caps = TerminalCapabilities::basic();
        caps.color_depth = ColorDepth::TrueColor;
        let result = ProbeResult {
            true_color: Some(false),
            ..ProbeResult::default()
        };
        caps.refine_from_probe(&result);
        assert_eq!(
            caps.color_depth,
            ColorDepth::TrueColor,
            "a negative/absent probe must NOT downgrade env-known truecolor (upgrade-only)"
        );
    }

    // --- Non-Unix fallback ---

    #[test]
    fn probe_returns_result() {
        // On any platform, probe_capabilities should not panic.
        let result = probe_capabilities(&ProbeConfig::default());
        // On non-Unix (or when /dev/tty is unavailable), result is empty.
        // We just verify it doesn't panic.
        let _ = result;
    }

    #[cfg(unix)]
    #[test]
    fn read_nonblocking_probe_response_times_out_without_leaving_thread_work() {
        let (reader, _writer) = UnixStream::pair().expect("unix stream pair");
        reader
            .set_nonblocking(true)
            .expect("reader should be nonblocking");

        let mut reader = reader;
        let start = Instant::now();
        let result = read_probe_reply(&mut reader, Duration::from_millis(10), |_| true);
        let elapsed = start.elapsed();

        assert_eq!(result, None);
        assert!(
            elapsed < Duration::from_millis(100),
            "probe timeout should stay bounded, got {elapsed:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_nonblocking_probe_response_collects_complete_delayed_response() {
        let (reader, mut writer) = UnixStream::pair().expect("unix stream pair");
        reader
            .set_nonblocking(true)
            .expect("reader should be nonblocking");

        let writer_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            writer
                .write_all(b"\x1b[?1;2;4c")
                .expect("writer should send probe response");
        });

        let mut reader = reader;
        let result =
            read_probe_reply(&mut reader, Duration::from_millis(100), |_| true).expect("response");
        writer_thread.join().expect("writer thread join");

        assert_eq!(result, b"\x1b[?1;2;4c");
    }

    /// The terminal's reply and the user's next input can arrive in the same
    /// `read(2)`. Reading the reply must not consume anything after it: those
    /// bytes stay queued on the descriptor for the runtime's input source.
    /// A buffered reader used to pull them in with the reply and drop them.
    #[cfg(unix)]
    #[test]
    fn tty_reply_read_leaves_input_after_the_reply_queued() {
        use std::io::Read as _;

        let (reader, mut writer) = UnixStream::pair().expect("unix stream pair");
        reader
            .set_nonblocking(true)
            .expect("reader should be nonblocking");
        let probe_side = reader.try_clone().expect("clone reader fd");
        let tty = std::fs::File::from(std::os::fd::OwnedFd::from(probe_side));

        // DECRPM reply, then a typed `q` and an Up arrow, in one write.
        writer
            .write_all(b"\x1b[?2026;2$yq\x1b[A")
            .expect("write reply and input together");

        let reply = read_reply_from_tty(tty, Duration::from_millis(500), |bytes| {
            parse_decrpm_response(bytes).is_some()
        });
        assert_eq!(reply.as_deref(), Some(&b"\x1b[?2026;2$y"[..]));

        let mut rest = Vec::new();
        let mut chunk = [0u8; 64];
        let mut reader = reader;
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => rest.extend_from_slice(&chunk[..n]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("read after probe: {error}"),
            }
        }
        assert_eq!(
            rest, b"q\x1b[A",
            "input that followed the reply must still be readable from the tty"
        );
    }

    // --- ProbeableCapability tests ---

    #[test]
    fn all_capabilities_listed() {
        assert_eq!(ProbeableCapability::ALL.len(), 7);
        let names: Vec<&str> = ProbeableCapability::ALL
            .iter()
            .map(|c| c.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "true_color",
                "sync_output",
                "hyperlinks",
                "kitty_keyboard",
                "sixel",
                "focus_events",
                "scroll_region"
            ]
        );
    }

    // --- Capability decision ledger tests ---

    fn sync_only_config() -> ProbeConfig {
        ProbeConfig {
            probe_da1: false,
            probe_da2: false,
            probe_background: false,
            probe_truecolor: false,
            probe_sync_output: true,
            ..ProbeConfig::default()
        }
    }

    fn decision_for(rows: &[CapabilityDecision], cap: ProbeableCapability) -> &CapabilityDecision {
        rows.iter()
            .find(|d| d.capability == cap)
            .unwrap_or_else(|| panic!("no decision row for {}", cap.as_str()))
    }

    #[test]
    fn decisions_from_probe_records_decrpm_confirmation() {
        let before = TerminalCapabilities::xterm_256color();
        assert!(
            !before.sync_output,
            "xterm-256color is not on the allowlist"
        );
        let config = sync_only_config();
        let result = ProbeResult {
            sync_output: Some(true),
            ..ProbeResult::default()
        };
        let mut after = before;
        after.refine_from_probe(&result);

        let rows = decisions_from_probe(
            &before,
            &config,
            &result,
            PolicyOverrides::default(),
            &after,
        );
        assert_eq!(rows.len(), 3);

        let sync = decision_for(&rows, ProbeableCapability::SynchronizedOutput);
        assert!(!sync.env_detected);
        assert_eq!(sync.probe, ProbeOutcome::Confirmed);
        assert_eq!(sync.operator_override, None);
        assert!(!sync.in_mux);
        assert!(sync.final_value, "policy uses the probe-confirmed value");
        let expected = evidence_weights::ENV_ABSENT + evidence_weights::DECRPM_CONFIRMED;
        assert!((sync.ledger.log_odds() - expected).abs() < 1e-9);
        assert!(sync.ledger.probability() > 0.95);

        let truecolor = decision_for(&rows, ProbeableCapability::TrueColor);
        assert_eq!(truecolor.probe, ProbeOutcome::NotProbed);
        assert_eq!(truecolor.env_detected, before.supports_true_color());
        assert_eq!(truecolor.final_value, after.supports_true_color());

        let scroll = decision_for(&rows, ProbeableCapability::ScrollRegion);
        assert_eq!(scroll.probe, ProbeOutcome::NotProbed);
        assert_eq!(scroll.final_value, after.use_scroll_region());
    }

    /// The rows that decide are the rows exported: `refine_from_probe`
    /// upgrades exactly when the ledger posterior clears the threshold.
    #[test]
    fn refine_from_probe_decides_through_the_ledger_threshold() {
        use ProbeOutcome::{Confirmed, Denied, NotProbed, Timeout};
        let cap = ProbeableCapability::SynchronizedOutput;
        assert!(ledger_for(cap, false, Confirmed, None, false).probability() >= DECISION_THRESHOLD);
        assert!(
            ledger_for(cap, false, Confirmed, None, true).probability() >= DECISION_THRESHOLD,
            "the multiplexer penalty alone must not veto a confirmed reply (policy does that)"
        );
        for outcome in [Denied, Timeout, NotProbed] {
            assert!(
                ledger_for(cap, false, outcome, None, false).probability() < DECISION_THRESHOLD,
                "{outcome:?} must stay below the threshold"
            );
        }
        assert!(
            ledger_for(cap, true, NotProbed, None, false).probability() >= DECISION_THRESHOLD,
            "environment evidence alone is enough (the allowlist path)"
        );

        let mut caps = TerminalCapabilities::xterm_256color();
        assert!(!caps.sync_output && !caps.supports_true_color());
        caps.refine_from_probe(&ProbeResult {
            true_color: Some(false),
            sync_output: Some(false),
            ..ProbeResult::default()
        });
        assert!(
            !caps.sync_output && !caps.supports_true_color(),
            "denials upgrade nothing"
        );
        caps.refine_from_probe(&ProbeResult {
            true_color: Some(true),
            sync_output: Some(true),
            ..ProbeResult::default()
        });
        assert!(
            caps.sync_output && caps.supports_true_color(),
            "confirmations upgrade"
        );

        let mut modern = TerminalCapabilities::modern();
        modern.refine_from_probe(&ProbeResult {
            true_color: Some(false),
            sync_output: Some(false),
            ..ProbeResult::default()
        });
        assert!(
            modern.supports_true_color() && modern.sync_output,
            "upgrade-only: granted capabilities survive a negative reply"
        );
    }

    #[test]
    fn decisions_from_probe_marks_timeouts_as_weak_negative_evidence() {
        let before = TerminalCapabilities::xterm_256color();
        let config = sync_only_config();
        let result = ProbeResult::default(); // no reply
        let mut after = before;
        after.refine_from_probe(&result);

        let rows = decisions_from_probe(
            &before,
            &config,
            &result,
            PolicyOverrides::default(),
            &after,
        );
        let sync = decision_for(&rows, ProbeableCapability::SynchronizedOutput);
        assert_eq!(sync.probe, ProbeOutcome::Timeout);
        assert!(!sync.final_value, "a silent terminal keeps sync output off");
        let expected = evidence_weights::ENV_ABSENT + evidence_weights::TIMEOUT;
        assert!((sync.ledger.log_odds() - expected).abs() < 1e-9);
        assert!(sync.ledger.probability() < 0.5);
    }

    #[test]
    fn operator_override_dominates_the_ledger() {
        let before = TerminalCapabilities::xterm_256color();
        let config = sync_only_config();
        let result = ProbeResult {
            sync_output: Some(false),
            ..ProbeResult::default()
        };
        let mut after = before;
        after.refine_from_probe(&result);
        assert!(!after.sync_output);
        let overrides =
            crate::capability_override::apply_env_policy_overrides_with(&mut after, |key| {
                (key == "FTUI_SYNC_OUTPUT").then(|| "1".to_string())
            });
        assert_eq!(overrides.sync_output, Some(true));
        assert!(after.use_sync_output());

        let rows = decisions_from_probe(&before, &config, &result, overrides, &after);
        let sync = decision_for(&rows, ProbeableCapability::SynchronizedOutput);
        assert_eq!(sync.probe, ProbeOutcome::Denied);
        assert_eq!(sync.operator_override, Some(true));
        assert!(sync.final_value);
        assert!(
            sync.ledger.log_odds() > 0.0,
            "the operator statement outweighs the denial: {}",
            sync.ledger.log_odds()
        );
        let last = sync
            .ledger
            .entries()
            .last()
            .expect("operator entry recorded");
        assert_eq!(last.source, EvidenceSource::Operator);
        assert!((last.log_odds - evidence_weights::OPERATOR_OVERRIDE).abs() < 1e-9);
    }

    #[test]
    fn capability_decision_jsonl_is_valid_and_stable() {
        let before = TerminalCapabilities::xterm_256color();
        let config = sync_only_config();
        let result = ProbeResult {
            sync_output: Some(true),
            ..ProbeResult::default()
        };
        let mut after = before;
        after.refine_from_probe(&result);
        let rows = decisions_from_probe(
            &before,
            &config,
            &result,
            PolicyOverrides::default(),
            &after,
        );
        let line = decision_for(&rows, ProbeableCapability::SynchronizedOutput).to_jsonl();

        assert!(
            line.starts_with(r#"{"event":"capability_decision","capability":"sync_output","#),
            "{line}"
        );
        let parsed: serde_json::Value = serde_json::from_str(&line).expect("valid JSON");
        assert_eq!(parsed["probe"], "confirmed");
        assert_eq!(parsed["operator_override"], serde_json::Value::Null);
        assert_eq!(parsed["final"], true);
        assert_eq!(parsed["env_detected"], false);
        let evidence = parsed["evidence"].as_array().expect("evidence array");
        assert_eq!(evidence.len(), 2);
        assert_eq!(evidence[0]["source"], "environment");
        assert_eq!(evidence[1]["source"], "decrpm_response");
        assert!(parsed["probability"].as_f64().unwrap() > 0.95);
    }

    #[test]
    fn env_positive_but_decrpm_denied_is_unsupported() {
        let mut ledger = CapabilityLedger::new(ProbeableCapability::SynchronizedOutput);
        ledger.record(EvidenceSource::Environment, evidence_weights::ENV_POSITIVE);
        ledger.record(
            EvidenceSource::DecrpmResponse,
            evidence_weights::DECRPM_DENIED,
        );
        assert!(!ledger.is_supported());
        assert!(!ledger.confident_at(0.8));
    }

    #[test]
    fn env_absent_but_decrpm_confirmed_is_supported() {
        let mut ledger = CapabilityLedger::new(ProbeableCapability::SynchronizedOutput);
        ledger.record(EvidenceSource::Environment, evidence_weights::ENV_ABSENT);
        ledger.record(
            EvidenceSource::DecrpmResponse,
            evidence_weights::DECRPM_CONFIRMED,
        );
        assert!(ledger.is_supported());
        assert!(ledger.confident_at(0.8));
    }

    #[test]
    fn timeout_only_keeps_prior() {
        let mut ledger = CapabilityLedger::with_prior(ProbeableCapability::SynchronizedOutput, 0.0);
        ledger.record(EvidenceSource::Environment, evidence_weights::ENV_ABSENT);
        ledger.record(EvidenceSource::Timeout, evidence_weights::TIMEOUT);
        assert!(!ledger.is_supported());
        assert_eq!(ledger.evidence_count(), 2);
    }

    #[test]
    fn mux_penalty_shifts_borderline_case() {
        let mut ledger = CapabilityLedger::new(ProbeableCapability::SynchronizedOutput);
        ledger.record(EvidenceSource::Prior, 1.5);
        assert!(ledger.confident_at(0.8));
        ledger.record(EvidenceSource::Environment, evidence_weights::MUX_PENALTY);
        assert!(!ledger.confident_at(0.8));
    }

    #[test]
    fn refine_from_ledgers_is_upgrade_only() {
        let mut modern = TerminalCapabilities::modern();
        assert!(modern.sync_output && modern.supports_true_color());
        modern.refine_from_probe(&ProbeResult {
            true_color: Some(false),
            sync_output: Some(false),
            ..ProbeResult::default()
        });
        assert!(modern.sync_output && modern.supports_true_color());
    }

    #[test]
    fn build_ledgers_from_records_timeout_only_when_probe_ran() {
        let prober = CapabilityProber::new(Duration::from_millis(50));
        let mut ledger = CapabilityLedger::new(ProbeableCapability::SynchronizedOutput);
        prober.record_timeout_evidence(&mut ledger);
        assert_eq!(ledger.evidence_count(), 1);
        assert_eq!(ledger.entries()[0].source, EvidenceSource::Timeout);
    }

    #[test]
    fn capability_decision_jsonl_shape() {
        let before = TerminalCapabilities::xterm_256color();
        let config = sync_only_config();
        let result = ProbeResult {
            sync_output: Some(true),
            ..ProbeResult::default()
        };
        let mut after = before;
        after.refine_from_probe(&result);
        let rows = decisions_from_probe(
            &before,
            &config,
            &result,
            PolicyOverrides::default(),
            &after,
        );
        let line = decision_for(&rows, ProbeableCapability::SynchronizedOutput).to_jsonl();
        let parsed: serde_json::Value = serde_json::from_str(&line).expect("valid JSON");
        assert_eq!(parsed["event"], "capability_decision");
        assert!(parsed["capability"].is_string());
        assert!(parsed["probability"].is_number());
        assert!(parsed["log_odds"].is_number());
        assert!(parsed["evidence"].is_array());
        assert!(parsed["final"].is_boolean());
    }

    #[test]
    fn weights_are_unchanged() {
        assert_eq!(evidence_weights::ENV_POSITIVE, 3.0);
        assert_eq!(evidence_weights::ENV_ABSENT, -0.4);
        assert_eq!(evidence_weights::DA2_KNOWN_TERMINAL, 1.8);
        assert_eq!(evidence_weights::DA1_CONFIRMED, 3.5);
        assert_eq!(evidence_weights::DECRPM_CONFIRMED, 4.6);
        assert_eq!(evidence_weights::DECRPM_DENIED, -4.6);
        assert_eq!(evidence_weights::TIMEOUT, -0.7);
        assert_eq!(evidence_weights::MUX_PENALTY, -0.5);
    }

    proptest::proptest! {
        #[test]
        fn proptest_probability_is_monotone_in_log_odds(lo1 in -20.0f64..20.0f64, lo2 in -20.0f64..20.0f64) {
            let p1 = logistic(lo1);
            let p2 = logistic(lo2);
            if lo1 <= lo2 {
                proptest::prop_assert!(p1 <= p2);
            } else {
                proptest::prop_assert!(p1 >= p2);
            }
        }

        #[test]
        fn proptest_ledger_order_independent(
            w1 in -10.0f64..10.0f64,
            w2 in -10.0f64..10.0f64,
            w3 in -10.0f64..10.0f64,
        ) {
            let mut l1 = CapabilityLedger::new(ProbeableCapability::SynchronizedOutput);
            l1.record(EvidenceSource::Environment, w1);
            l1.record(EvidenceSource::Da1Response, w2);
            l1.record(EvidenceSource::Timeout, w3);

            let mut l2 = CapabilityLedger::new(ProbeableCapability::SynchronizedOutput);
            l2.record(EvidenceSource::Timeout, w3);
            l2.record(EvidenceSource::Environment, w1);
            l2.record(EvidenceSource::Da1Response, w2);

            proptest::prop_assert!((l1.log_odds() - l2.log_odds()).abs() < 1e-9);
            proptest::prop_assert!((l1.probability() - l2.probability()).abs() < 1e-9);
        }
    }

    // --- DECRPM parser tests ---

    #[test]
    fn scroll_region_self_test_sequence_round_trips() {
        let query = scroll_region_self_test_query(20);
        let text = String::from_utf8(query).expect("ascii");
        assert!(
            text.starts_with("\x1b[?25l\x1b7"),
            "hide + save first: {text:?}"
        );
        assert!(text.contains("\x1b[1;20r"), "DECSTBM 1..20: {text:?}");
        assert!(text.contains("\x1b[?6h"), "origin mode on: {text:?}");
        assert!(
            text.ends_with("\x1b[999;1H\x1b[6n"),
            "far CUP then CPR: {text:?}"
        );
        let restore = std::str::from_utf8(SCROLL_REGION_SELF_TEST_RESTORE).expect("ascii");
        assert_eq!(restore, "\x1b[?6l\x1b[r\x1b8\x1b[?25h");
    }

    /// A reader that hands out its chunks one per read call, then reports
    /// WouldBlock forever (a quiet tty).
    #[cfg(unix)]
    struct ChunkedReader {
        chunks: Vec<Vec<u8>>,
        pending: Vec<u8>,
    }

    #[cfg(unix)]
    impl std::io::Read for ChunkedReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pending.is_empty() {
                if self.chunks.is_empty() {
                    return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
                }
                self.pending = self.chunks.remove(0);
            }
            let n = buf.len().min(self.pending.len());
            buf[..n].copy_from_slice(&self.pending[..n]);
            self.pending.drain(..n);
            Ok(n)
        }
    }

    /// Input that arrives while a probe waits (here an SGR mouse press and
    /// a typed `q`) must not be mistaken for the reply nor be lost: the
    /// probe keeps waiting for the real DECRPM report and the user bytes
    /// land in the leftover buffer in order.
    #[cfg(unix)]
    #[test]
    fn probe_reply_reader_preserves_user_input_and_finds_the_reply() {
        let _leftover = lock_probe_leftover_for_test();
        let mut reader = ChunkedReader {
            chunks: vec![
                b"\x1b[<0;2;1M".to_vec(),
                b"q".to_vec(),
                b"\x1b[?2026;2$y".to_vec(),
            ],
            pending: Vec::new(),
        };
        let reply = read_probe_reply(&mut reader, Duration::from_millis(500), |bytes| {
            parse_decrpm_response(bytes).is_some()
        });
        assert_eq!(reply.as_deref(), Some(&b"\x1b[?2026;2$y"[..]));
        assert_eq!(take_probe_leftover_input(), b"\x1b[<0;2;1Mq".to_vec());

        // User bytes glued to the reply in one read are split off too.
        let mut reader = ChunkedReader {
            chunks: vec![b"\x1b[<0;2;1M\x1b[?2026;2$y".to_vec()],
            pending: Vec::new(),
        };
        let reply = read_probe_reply(&mut reader, Duration::from_millis(500), |bytes| {
            parse_decrpm_response(bytes).is_some()
        });
        // `is_response_complete` cuts the chunk at the first CSI terminator
        // (the mouse report's `M`), so the reply arrives as the next chunk.
        assert_eq!(reply.as_deref(), Some(&b"\x1b[?2026;2$y"[..]));
        assert_eq!(take_probe_leftover_input(), b"\x1b[<0;2;1M".to_vec());

        // No reply at all: the input is still kept, the probe times out.
        let mut reader = ChunkedReader {
            chunks: vec![b"\x1b[<0;2;1m".to_vec()],
            pending: Vec::new(),
        };
        let reply = read_probe_reply(&mut reader, Duration::from_millis(30), |bytes| {
            parse_decrpm_response(bytes).is_some()
        });
        assert_eq!(reply, None);
        assert_eq!(take_probe_leftover_input(), b"\x1b[<0;2;1m".to_vec());
        assert!(
            take_probe_leftover_input().is_empty(),
            "take drains the buffer"
        );
    }

    #[test]
    fn parse_cpr_reply() {
        assert_eq!(parse_cpr_response(b"\x1b[20;1R"), Some((20, 1)));
        assert_eq!(parse_cpr_response(b"\x1b[24;80R"), Some((24, 80)));
        assert_eq!(parse_cpr_response(b"\x1b[?2026;2$y"), None);
        assert_eq!(parse_cpr_response(b"garbage"), None);
        assert_eq!(parse_cpr_response(b"\x1b[20R"), None);
    }

    /// 24 rows, UI 4 rows: the region is 1..=20. A honoured region clamps
    /// the far cursor move to row 20; an ignored one lets it reach row 24.
    #[test]
    fn scroll_region_verdict_reads_the_cursor_row() {
        assert_eq!(
            scroll_region_verdict(24, 20, Some(b"\x1b[20;1R")),
            ScrollRegionVerdict::Honoured { observed_row: 20 }
        );
        assert_eq!(
            scroll_region_verdict(24, 20, Some(b"\x1b[24;1R")),
            ScrollRegionVerdict::Ignored { observed_row: 24 }
        );
        assert_eq!(
            scroll_region_verdict(24, 20, Some(b"\x1b[21;1R")),
            ScrollRegionVerdict::Ignored { observed_row: 21 }
        );
        assert_eq!(
            scroll_region_verdict(24, 20, None),
            ScrollRegionVerdict::NoReply
        );
        assert_eq!(
            scroll_region_verdict(24, 20, Some(b"\x1b[?2026;2$y")),
            ScrollRegionVerdict::NoReply
        );
        assert!(ScrollRegionVerdict::Honoured { observed_row: 20 }.honoured());
        assert_eq!(
            ScrollRegionVerdict::Ignored { observed_row: 24 }.fallback_reason(),
            Some("cpr_mismatch")
        );
        assert_eq!(
            ScrollRegionVerdict::NoReply.fallback_reason(),
            Some("cpr_timeout")
        );
        assert_eq!(ScrollRegionVerdict::NoReply.observed_row(), None);
    }

    #[test]
    fn parse_decrpm_mode_set() {
        // Mode 2026 (sync output) is set
        let response = b"\x1b[?2026;1$y";
        let (mode, status) = parse_decrpm_response(response).unwrap();
        assert_eq!(mode, 2026);
        assert_eq!(status, 1);
    }

    #[test]
    fn parse_decrpm_mode_reset() {
        // Mode 2026 is reset (but recognized)
        let response = b"\x1b[?2026;2$y";
        let (mode, status) = parse_decrpm_response(response).unwrap();
        assert_eq!(mode, 2026);
        assert_eq!(status, 2);
    }

    #[test]
    fn parse_decrpm_mode_unknown() {
        // Mode not recognized (status 0)
        let response = b"\x1b[?9999;0$y";
        let (mode, status) = parse_decrpm_response(response).unwrap();
        assert_eq!(mode, 9999);
        assert_eq!(status, 0);
    }

    #[test]
    fn parse_decrpm_permanently_set() {
        let response = b"\x1b[?1004;3$y";
        let (mode, status) = parse_decrpm_response(response).unwrap();
        assert_eq!(mode, 1004);
        assert_eq!(status, 3);
    }

    #[test]
    fn parse_decrpm_with_noise() {
        let mut data = Vec::new();
        data.extend_from_slice(b"noise");
        data.extend_from_slice(b"\x1b[?2026;1$y");
        let (mode, status) = parse_decrpm_response(&data).unwrap();
        assert_eq!(mode, 2026);
        assert_eq!(status, 1);
    }

    #[test]
    fn parse_decrpm_empty() {
        assert!(parse_decrpm_response(b"").is_none());
    }

    #[test]
    fn parse_decrpm_malformed_no_dollar_y() {
        assert!(parse_decrpm_response(b"\x1b[?2026;1").is_none());
    }

    #[test]
    fn parse_decrpm_malformed_missing_semicolon() {
        assert!(parse_decrpm_response(b"\x1b[?2026$y").is_none());
    }

    // --- decrpm_query tests ---

    #[test]
    fn decrpm_query_format() {
        let query = decrpm_query(2026);
        assert_eq!(query, b"\x1b[?2026$p");
        assert_eq!(DECRPM_2026_QUERY, query.as_slice());
        assert_eq!(
            probe_query_for(ProbeableCapability::SynchronizedOutput),
            Some(DECRPM_2026_QUERY)
        );
    }

    #[test]
    fn decrpm_status_mapping_follows_dec_semantics() {
        assert_eq!(decrpm_status_supported(0), Some(false), "not recognized");
        assert_eq!(decrpm_status_supported(1), Some(true), "set");
        assert_eq!(decrpm_status_supported(2), Some(true), "reset");
        assert_eq!(decrpm_status_supported(3), Some(true), "permanently set");
        assert_eq!(decrpm_status_supported(4), Some(false), "permanently reset");
        assert_eq!(
            decrpm_status_supported(9),
            None,
            "unknown status fails open"
        );
    }

    #[test]
    fn sync_output_from_decrpm_parses_real_replies() {
        // kitty / foot / WezTerm answer "reset" when the mode is off.
        assert_eq!(sync_output_from_decrpm(b"\x1b[?2026;2$y"), Some(true));
        // A terminal that already has the mode enabled answers "set".
        assert_eq!(sync_output_from_decrpm(b"\x1b[?2026;1$y"), Some(true));
        // xterm answers "not recognized".
        assert_eq!(sync_output_from_decrpm(b"\x1b[?2026;0$y"), Some(false));
        // Junk before the report (a pending key) is tolerated by the parser.
        assert_eq!(sync_output_from_decrpm(b"q\x1b[?2026;2$y"), Some(true));
        // Wrong mode, truncated, or garbage: no answer.
        assert_eq!(sync_output_from_decrpm(b"\x1b[?1049;1$y"), None);
        assert_eq!(sync_output_from_decrpm(b"\x1b[?2026;2$"), None);
        assert_eq!(sync_output_from_decrpm(b""), None);
        assert_eq!(sync_output_from_decrpm(b"\x1b[?2026;7$y"), None);
    }

    #[test]
    fn refine_from_probe_upgrades_sync_output_only() {
        let mut caps = TerminalCapabilities::xterm_256color();
        assert!(!caps.sync_output);
        caps.refine_from_probe(&ProbeResult {
            sync_output: Some(true),
            ..ProbeResult::default()
        });
        assert!(
            caps.sync_output,
            "positive DECRPM report enables sync output"
        );
        assert!(caps.use_sync_output(), "no mux, so policy allows it");

        let mut allowlisted = TerminalCapabilities::modern();
        assert!(allowlisted.sync_output);
        allowlisted.refine_from_probe(&ProbeResult {
            sync_output: Some(false),
            ..ProbeResult::default()
        });
        assert!(
            allowlisted.sync_output,
            "negative report never downgrades an allowlisted terminal"
        );
        allowlisted.refine_from_probe(&ProbeResult::default());
        assert!(
            allowlisted.sync_output,
            "timeout leaves capabilities unchanged"
        );

        let mut in_tmux = TerminalCapabilities::xterm_256color();
        in_tmux.in_tmux = true;
        in_tmux.refine_from_probe(&ProbeResult {
            sync_output: Some(true),
            ..ProbeResult::default()
        });
        assert!(in_tmux.sync_output);
        assert!(!in_tmux.use_sync_output(), "mux policy still wins");
    }

    #[test]
    fn probe_config_default_probes_sync_output() {
        assert!(ProbeConfig::default().probe_sync_output);
        assert_eq!(ProbeResult::default().sync_output, None);
    }

    // --- CapabilityProber tests ---

    #[test]
    fn prober_new() {
        let prober = CapabilityProber::new(Duration::from_millis(200));
        assert_eq!(prober.pending_count(), 0);
        assert!(prober.confirmed_capabilities().is_empty());
    }

    #[test]
    fn prober_confirm_capability() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.confirm(ProbeableCapability::TrueColor);
        assert!(prober.is_confirmed(ProbeableCapability::TrueColor));
        assert!(!prober.is_confirmed(ProbeableCapability::Sixel));
    }

    #[test]
    fn prober_deny_capability() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.deny(ProbeableCapability::SynchronizedOutput);
        assert!(prober.is_denied(ProbeableCapability::SynchronizedOutput));
        assert!(!prober.is_confirmed(ProbeableCapability::SynchronizedOutput));
    }

    #[test]
    fn prober_process_da2_xterm() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.process_response(b"\x1b[>41;354;0c");

        assert!(prober.is_confirmed(ProbeableCapability::TrueColor));
        assert!(prober.is_confirmed(ProbeableCapability::Hyperlinks));
        assert!(prober.is_confirmed(ProbeableCapability::FocusEvents));
    }

    #[test]
    fn prober_process_da2_vte() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.process_response(b"\x1b[>65;6500;1c");

        assert!(prober.is_confirmed(ProbeableCapability::TrueColor));
        assert!(prober.is_confirmed(ProbeableCapability::Hyperlinks));
    }

    #[test]
    fn prober_process_da1_sixel() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.process_response(b"\x1b[?1;2;4c");

        assert!(prober.is_confirmed(ProbeableCapability::Sixel));
    }

    #[test]
    fn prober_process_decrpm_sync_output() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.process_response(b"\x1b[?2026;1$y");

        assert!(prober.is_confirmed(ProbeableCapability::SynchronizedOutput));
    }

    #[test]
    fn prober_process_decrpm_sync_denied() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.process_response(b"\x1b[?2026;0$y");

        assert!(prober.is_denied(ProbeableCapability::SynchronizedOutput));
        assert!(!prober.is_confirmed(ProbeableCapability::SynchronizedOutput));
    }

    #[test]
    fn prober_process_decrpm_focus_events() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.process_response(b"\x1b[?1004;1$y");

        assert!(prober.is_confirmed(ProbeableCapability::FocusEvents));
    }

    #[test]
    fn prober_process_empty_response() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.process_response(b"");

        assert!(prober.confirmed_capabilities().is_empty());
    }

    #[test]
    fn prober_process_garbage_response() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.process_response(b"random garbage bytes");

        assert!(prober.confirmed_capabilities().is_empty());
    }

    #[test]
    fn prober_apply_upgrades() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.confirm(ProbeableCapability::TrueColor);
        prober.confirm(ProbeableCapability::SynchronizedOutput);
        prober.confirm(ProbeableCapability::Hyperlinks);

        let mut caps = TerminalCapabilities::basic();
        assert_eq!(caps.color_depth, ColorDepth::Mono);
        assert!(!caps.sync_output);
        assert!(!caps.osc8_hyperlinks);

        prober.apply_upgrades(&mut caps);

        assert_eq!(caps.color_depth, ColorDepth::TrueColor);
        assert!(caps.supports_256_colors());
        assert!(caps.sync_output);
        assert!(caps.osc8_hyperlinks);
    }

    #[test]
    fn prober_apply_upgrades_does_not_downgrade() {
        let prober = CapabilityProber::new(Duration::from_millis(200));
        // Don't confirm anything.

        let mut caps = TerminalCapabilities::basic();
        caps.color_depth = ColorDepth::TrueColor;
        caps.sync_output = true;

        prober.apply_upgrades(&mut caps);

        // Still enabled — upgrades only.
        assert_eq!(caps.color_depth, ColorDepth::TrueColor);
        assert!(caps.sync_output);
    }

    #[test]
    fn prober_send_skips_detected() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));

        let mut caps = TerminalCapabilities::basic();
        caps.color_depth = ColorDepth::TrueColor;
        caps.osc8_hyperlinks = true;
        caps.focus_events = true;

        let mut buf = Vec::new();
        let count = prober.send_all_probes(&caps, &mut buf).unwrap();

        // TrueColor, Hyperlinks, FocusEvents already detected — should skip them.
        // SynchronizedOutput: not detected on `basic()`, so the DECRPM ?2026
        // query is sent. Sixel: DA1 query is sent. KittyKeyboard and
        // ScrollRegion have no direct query (None).
        assert_eq!(count, 2, "Sixel (DA1) + SynchronizedOutput (DECRPM)");
        let sent = String::from_utf8_lossy(&buf);
        assert!(sent.contains("\x1b[?2026$p"), "DECRPM query sent: {sent:?}");
        assert!(sent.contains("\x1b[c"), "DA1 query sent: {sent:?}");

        // Once sync output is known, only Sixel remains.
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        caps.sync_output = true;
        let mut buf = Vec::new();
        assert_eq!(prober.send_all_probes(&caps, &mut buf).unwrap(), 1);
    }

    #[test]
    fn prober_send_all_for_basic_caps() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        let caps = TerminalCapabilities::basic();

        let mut buf = Vec::new();
        let count = prober.send_all_probes(&caps, &mut buf).unwrap();

        // TrueColor → DA2, Hyperlinks → DA2 (duplicate, still counted),
        // Sixel → DA1, SynchronizedOutput → DECRPM.
        // KittyKeyboard/FocusEvents/ScrollRegion → None.
        assert_eq!(count, 4);
        assert!(!buf.is_empty());
    }

    #[test]
    fn prober_duplicate_confirm_idempotent() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.confirm(ProbeableCapability::TrueColor);
        prober.confirm(ProbeableCapability::TrueColor);

        assert_eq!(prober.confirmed_capabilities().len(), 1);
    }

    #[test]
    fn prober_timeouts_clear_pending() {
        let mut prober = CapabilityProber::new(Duration::from_millis(1));
        let caps = TerminalCapabilities::basic();
        let mut buf = Vec::new();
        let sent = prober.send_all_probes(&caps, &mut buf).unwrap();
        assert!(sent > 0);
        assert!(prober.pending_count() > 0);

        std::thread::sleep(Duration::from_millis(2));
        prober.check_timeouts();
        assert_eq!(prober.pending_count(), 0);
    }

    // --- Evidence Ledger tests (bd-4kq0.7.2) ---

    #[test]
    fn unit_prior_update_positive() {
        let mut ledger = CapabilityLedger::new(ProbeableCapability::TrueColor);
        assert!(
            (ledger.probability() - 0.5).abs() < 0.01,
            "Agnostic prior should be 50%"
        );

        ledger.record(
            EvidenceSource::Da2Response,
            evidence_weights::DA2_KNOWN_TERMINAL,
        );
        assert!(
            ledger.probability() > 0.5,
            "Positive evidence should increase probability: got {}",
            ledger.probability()
        );
    }

    #[test]
    fn unit_prior_update_negative() {
        let mut ledger = CapabilityLedger::new(ProbeableCapability::SynchronizedOutput);
        ledger.record(
            EvidenceSource::DecrpmResponse,
            evidence_weights::DECRPM_DENIED,
        );
        assert!(
            ledger.probability() < 0.5,
            "Negative evidence should decrease probability: got {}",
            ledger.probability()
        );
    }

    #[test]
    fn unit_confidence_monotone_with_evidence() {
        let mut ledger = CapabilityLedger::new(ProbeableCapability::TrueColor);
        let mut prev_prob = ledger.probability();

        // Adding positive evidence should monotonically increase probability.
        for _ in 0..5 {
            ledger.record(EvidenceSource::Da2Response, 1.0);
            let new_prob = ledger.probability();
            assert!(
                new_prob >= prev_prob,
                "Probability should be monotone: {} < {}",
                new_prob,
                prev_prob
            );
            prev_prob = new_prob;
        }

        // Final probability should be high.
        assert!(ledger.probability() > 0.95);
    }

    #[test]
    fn unit_confidence_bounds_saturate() {
        let mut ledger = CapabilityLedger::new(ProbeableCapability::TrueColor);

        // Extreme positive evidence.
        ledger.record(EvidenceSource::Da1Response, 100.0);
        assert!(
            (ledger.probability() - 1.0).abs() < 0.001,
            "Extreme positive should saturate near 1.0"
        );

        // Extreme negative evidence.
        let mut ledger2 = CapabilityLedger::new(ProbeableCapability::TrueColor);
        ledger2.record(EvidenceSource::Timeout, -100.0);
        assert!(
            ledger2.probability() < 0.001,
            "Extreme negative should saturate near 0.0"
        );
    }

    #[test]
    fn unit_logistic_identity() {
        // logistic(0) = 0.5
        assert!((logistic(0.0) - 0.5).abs() < f64::EPSILON);

        // logistic is symmetric: logistic(x) + logistic(-x) = 1.0
        for &x in &[0.5, 1.0, 2.0, 5.0, 10.0] {
            let sum = logistic(x) + logistic(-x);
            assert!(
                (sum - 1.0).abs() < 1e-10,
                "logistic({}) + logistic({}) = {} (expected 1.0)",
                x,
                -x,
                sum
            );
        }
    }

    #[test]
    fn unit_ledger_with_prior() {
        // Conservative prior: slightly negative.
        let ledger = CapabilityLedger::with_prior(ProbeableCapability::Sixel, -1.0);
        assert!(ledger.probability() < 0.5);
        assert_eq!(ledger.evidence_count(), 1);
        assert_eq!(ledger.entries()[0].source, EvidenceSource::Prior);
    }

    #[test]
    fn unit_ledger_clear_resets() {
        let mut ledger = CapabilityLedger::new(ProbeableCapability::TrueColor);
        ledger.record(EvidenceSource::Da2Response, 3.0);
        assert!(ledger.probability() > 0.9);

        ledger.clear();
        assert!((ledger.probability() - 0.5).abs() < 0.01);
        assert_eq!(ledger.evidence_count(), 0);
    }

    #[test]
    fn unit_ledger_entries_inspectable() {
        let mut ledger = CapabilityLedger::new(ProbeableCapability::TrueColor);
        ledger.record(EvidenceSource::Environment, evidence_weights::ENV_POSITIVE);
        ledger.record(
            EvidenceSource::Da2Response,
            evidence_weights::DA2_KNOWN_TERMINAL,
        );
        ledger.record(EvidenceSource::Timeout, evidence_weights::TIMEOUT);

        assert_eq!(ledger.evidence_count(), 3);

        let entries = ledger.entries();
        assert_eq!(entries[0].source, EvidenceSource::Environment);
        assert!(entries[0].log_odds > 0.0);
        assert_eq!(entries[1].source, EvidenceSource::Da2Response);
        assert!(entries[1].log_odds > 0.0);
        assert_eq!(entries[2].source, EvidenceSource::Timeout);
        assert!(entries[2].log_odds < 0.0);

        // Log-odds should sum correctly.
        let expected_sum: f64 = entries.iter().map(|e| e.log_odds).sum();
        assert!((ledger.log_odds() - expected_sum).abs() < 1e-10);
    }

    #[test]
    fn unit_ledger_deterministic() {
        // Same evidence in same order → same result.
        let build = || {
            let mut ledger = CapabilityLedger::new(ProbeableCapability::Hyperlinks);
            ledger.record(EvidenceSource::Environment, evidence_weights::ENV_POSITIVE);
            ledger.record(
                EvidenceSource::Da2Response,
                evidence_weights::DA2_KNOWN_TERMINAL,
            );
            ledger.record(EvidenceSource::Timeout, evidence_weights::TIMEOUT);
            ledger.probability()
        };

        let p1 = build();
        let p2 = build();
        assert!(
            (p1 - p2).abs() < f64::EPSILON,
            "Ledger must be deterministic"
        );
    }

    #[test]
    fn unit_evidence_weights_signs() {
        // Positive evidence weights are positive (compile-time checks).
        const { assert!(evidence_weights::ENV_POSITIVE > 0.0) };
        const { assert!(evidence_weights::DA2_KNOWN_TERMINAL > 0.0) };
        const { assert!(evidence_weights::DA1_CONFIRMED > 0.0) };
        const { assert!(evidence_weights::DECRPM_CONFIRMED > 0.0) };

        // Negative evidence weights are negative (compile-time checks).
        const { assert!(evidence_weights::ENV_ABSENT < 0.0) };
        const { assert!(evidence_weights::DECRPM_DENIED < 0.0) };
        const { assert!(evidence_weights::TIMEOUT < 0.0) };
        const { assert!(evidence_weights::MUX_PENALTY < 0.0) };
    }

    #[test]
    fn unit_confident_at_threshold() {
        let mut ledger = CapabilityLedger::new(ProbeableCapability::TrueColor);
        assert!(!ledger.confident_at(0.9));

        ledger.record(
            EvidenceSource::Da2Response,
            evidence_weights::DA2_KNOWN_TERMINAL,
        );
        ledger.record(EvidenceSource::Environment, evidence_weights::ENV_POSITIVE);
        assert!(ledger.confident_at(0.9));
    }

    #[test]
    fn unit_build_ledgers_basic_caps() {
        let prober = CapabilityProber::new(Duration::from_millis(200));
        let caps = TerminalCapabilities::basic();
        let ledgers = prober.build_ledgers(&caps);

        assert_eq!(ledgers.len(), ProbeableCapability::ALL.len());

        // With basic caps (nothing detected, nothing confirmed), all should
        // have slightly negative log-odds (ENV_ABSENT only).
        for ledger in &ledgers {
            assert!(
                ledger.log_odds() < 0.0,
                "{:?} should have negative log-odds with basic caps, got {}",
                ledger.capability,
                ledger.log_odds()
            );
        }
    }

    #[test]
    fn unit_build_ledgers_with_env_detection() {
        let prober = CapabilityProber::new(Duration::from_millis(200));
        let mut caps = TerminalCapabilities::basic();
        caps.color_depth = ColorDepth::TrueColor;

        let ledgers = prober.build_ledgers(&caps);
        let tc_ledger = ledgers
            .iter()
            .find(|l| l.capability == ProbeableCapability::TrueColor)
            .unwrap();

        // Should have positive log-odds from environment detection.
        assert!(
            tc_ledger.log_odds() > 0.0,
            "TrueColor with env detection should be positive, got {}",
            tc_ledger.log_odds()
        );
        assert!(tc_ledger.is_supported());
    }

    #[test]
    fn unit_build_ledgers_with_probe_confirmation() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.process_response(b"\x1b[>41;354;0c"); // xterm DA2
        let caps = TerminalCapabilities::basic();

        let ledgers = prober.build_ledgers(&caps);
        let tc_ledger = ledgers
            .iter()
            .find(|l| l.capability == ProbeableCapability::TrueColor)
            .unwrap();

        // Probe confirmation should add strong positive evidence.
        assert!(
            tc_ledger.probability() > 0.8,
            "Confirmed TrueColor should have high confidence, got {}",
            tc_ledger.probability()
        );
    }

    #[test]
    fn unit_build_ledgers_with_denial() {
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.process_response(b"\x1b[?2026;0$y"); // sync output denied
        let caps = TerminalCapabilities::basic();

        let ledgers = prober.build_ledgers(&caps);
        let sync_ledger = ledgers
            .iter()
            .find(|l| l.capability == ProbeableCapability::SynchronizedOutput)
            .unwrap();

        assert!(
            sync_ledger.probability() < 0.05,
            "Denied SyncOutput should have very low confidence, got {}",
            sync_ledger.probability()
        );
    }

    #[test]
    fn unit_build_ledgers_mux_penalty() {
        let prober = CapabilityProber::new(Duration::from_millis(200));
        let mut caps = TerminalCapabilities::basic();
        caps.in_tmux = true;

        let ledgers = prober.build_ledgers(&caps);

        // All ledgers should have the mux penalty applied.
        for ledger in &ledgers {
            let has_mux_entry = ledger
                .entries()
                .iter()
                .any(|e| e.source == EvidenceSource::Environment && e.log_odds < -0.1);
            assert!(
                has_mux_entry,
                "{:?} should have mux penalty entry",
                ledger.capability
            );
        }
    }

    #[test]
    fn unit_record_timeout_evidence() {
        let prober = CapabilityProber::new(Duration::from_millis(200));
        let mut ledger = CapabilityLedger::new(ProbeableCapability::Sixel);
        let before = ledger.probability();

        prober.record_timeout_evidence(&mut ledger);
        let after = ledger.probability();

        assert!(
            after < before,
            "Timeout evidence should decrease probability: {} -> {}",
            before,
            after
        );
    }
}

// =========================================================================
// Recorded IO Harness + E2E Tests (bd-4kq0.7.3)
// =========================================================================

#[cfg(test)]
mod recorded_harness_tests {
    use super::*;

    /// Recorded probe response captured from a PTY session.
    #[derive(Clone, Copy)]
    struct RecordedResponse {
        label: &'static str,
        bytes: &'static [u8],
    }

    /// Recorded probe fixture captured from a PTY session.
    struct RecordedProbeFixture {
        name: &'static str,
        responses: &'static [RecordedResponse],
    }

    impl RecordedProbeFixture {
        fn feed(&self, prober: &mut CapabilityProber) {
            for response in self.responses {
                prober.process_response(response.bytes);
            }
        }

        fn capture_jsonl(&self) -> Vec<String> {
            self.responses
                .iter()
                .enumerate()
                .map(|(idx, response)| {
                    let hex = bytes_to_hex(response.bytes);
                    let escaped = bytes_to_escaped(response.bytes);
                    format!(
                        r#"{{"fixture":"{}","idx":{},"label":"{}","bytes_hex":"{}","bytes_escaped":"{}","len":{}}}"#,
                        self.name,
                        idx,
                        response.label,
                        hex,
                        escaped,
                        response.bytes.len()
                    )
                })
                .collect()
        }

        fn capture_context(&self) -> String {
            self.capture_jsonl().join("\n")
        }
    }

    fn bytes_to_hex(bytes: &[u8]) -> String {
        bytes
            .iter()
            .map(|b| format!("{:02x}", b))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn bytes_to_escaped(bytes: &[u8]) -> String {
        bytes
            .iter()
            .map(|&b| match b {
                b'\x1b' => "\\x1b".to_string(),
                b'\r' => "\\r".to_string(),
                b'\n' => "\\n".to_string(),
                b'\t' => "\\t".to_string(),
                0x20..=0x7e => (b as char).to_string(),
                _ => format!("\\x{:02x}", b),
            })
            .collect::<Vec<_>>()
            .join("")
    }

    fn log_capture(fixture: &RecordedProbeFixture) {
        for line in fixture.capture_jsonl() {
            eprintln!("{}", line);
        }
    }

    // Recorded PTY responses (xterm/minimal/mintty). These are raw bytes captured from
    // a PTY session and stored as deterministic fixtures.
    static XTERM_RESPONSES: &[RecordedResponse] = &[
        RecordedResponse {
            label: "DA1",
            bytes: b"\x1b[?1;2;4;6;22c",
        },
        RecordedResponse {
            label: "DA2",
            bytes: b"\x1b[>41;354;0c",
        },
        RecordedResponse {
            label: "DECRPM 2026",
            bytes: b"\x1b[?2026;1$y",
        },
        RecordedResponse {
            label: "DECRPM 1004",
            bytes: b"\x1b[?1004;1$y",
        },
    ];

    static MINIMAL_VT100_RESPONSES: &[RecordedResponse] = &[
        RecordedResponse {
            label: "DA1",
            bytes: b"\x1b[?1c",
        },
        RecordedResponse {
            label: "DA2",
            bytes: b"\x1b[>0;115;0c",
        },
        RecordedResponse {
            label: "DECRPM 2026",
            bytes: b"\x1b[?2026;0$y",
        },
        RecordedResponse {
            label: "DECRPM 1004",
            bytes: b"\x1b[?1004;0$y",
        },
    ];

    static MINTTY_RESPONSES: &[RecordedResponse] = &[
        RecordedResponse {
            label: "DA1",
            bytes: b"\x1b[?1;2;6;22c",
        },
        RecordedResponse {
            label: "DA2",
            bytes: b"\x1b[>77;30600;0c",
        },
        RecordedResponse {
            label: "DECRPM 2026",
            bytes: b"\x1b[?2026;2$y",
        },
        RecordedResponse {
            label: "DECRPM 1004",
            bytes: b"\x1b[?1004;1$y",
        },
    ];

    static XTERM_FIXTURE: RecordedProbeFixture = RecordedProbeFixture {
        name: "xterm",
        responses: XTERM_RESPONSES,
    };

    static MINIMAL_VT100_FIXTURE: RecordedProbeFixture = RecordedProbeFixture {
        name: "vt100",
        responses: MINIMAL_VT100_RESPONSES,
    };

    static MINTTY_FIXTURE: RecordedProbeFixture = RecordedProbeFixture {
        name: "mintty",
        responses: MINTTY_RESPONSES,
    };

    static TIMEOUT_FIXTURE: RecordedProbeFixture = RecordedProbeFixture {
        name: "timeout",
        responses: &[],
    };

    /// JSONL log record for E2E tracing.
    #[derive(Debug)]
    struct ProbeLogEntry {
        capability: &'static str,
        probe: &'static str,
        response: String,
        decision: &'static str,
        confidence: f64,
        timeout: bool,
    }

    impl ProbeLogEntry {
        fn to_jsonl(&self) -> String {
            format!(
                r#"{{"capability":"{}","probe":"{}","response":"{}","decision":"{}","confidence":{:.4},"timeout":{}}}"#,
                self.capability,
                self.probe,
                self.response,
                self.decision,
                self.confidence,
                self.timeout,
            )
        }
    }

    fn cap_name(cap: ProbeableCapability) -> &'static str {
        match cap {
            ProbeableCapability::TrueColor => "TrueColor",
            ProbeableCapability::SynchronizedOutput => "SynchronizedOutput",
            ProbeableCapability::Hyperlinks => "Hyperlinks",
            ProbeableCapability::KittyKeyboard => "KittyKeyboard",
            ProbeableCapability::Sixel => "Sixel",
            ProbeableCapability::FocusEvents => "FocusEvents",
            ProbeableCapability::ScrollRegion => "ScrollRegion",
        }
    }

    fn build_log(ledgers: &[CapabilityLedger], terminal_name: &'static str) -> Vec<ProbeLogEntry> {
        ledgers
            .iter()
            .map(|l| {
                let decision = if l.confident_at(0.9) {
                    "enable"
                } else if l.probability() < 0.1 {
                    "disable"
                } else {
                    "unknown"
                };
                ProbeLogEntry {
                    capability: cap_name(l.capability),
                    probe: terminal_name,
                    response: format!("log_odds={:.2}", l.log_odds()),
                    decision,
                    confidence: l.probability(),
                    timeout: l
                        .entries()
                        .iter()
                        .any(|e| e.source == EvidenceSource::Timeout),
                }
            })
            .collect()
    }

    // --- E2E tests ---

    #[test]
    fn e2e_recorded_probe_success_xterm() {
        let fixture = &XTERM_FIXTURE;
        log_capture(fixture);
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        let caps = TerminalCapabilities::basic();

        fixture.feed(&mut prober);
        let ledgers = prober.build_ledgers(&caps);
        let capture_context = fixture.capture_context();

        // xterm should enable TrueColor, Hyperlinks, FocusEvents, Sixel, SyncOutput.
        let tc = ledgers
            .iter()
            .find(|l| l.capability == ProbeableCapability::TrueColor)
            .unwrap();
        assert!(
            tc.confident_at(0.8),
            "TrueColor confidence: {:.2}\nCaptured:\n{}",
            tc.probability(),
            capture_context
        );

        let hl = ledgers
            .iter()
            .find(|l| l.capability == ProbeableCapability::Hyperlinks)
            .unwrap();
        assert!(
            hl.confident_at(0.8),
            "Hyperlinks confidence: {:.2}\nCaptured:\n{}",
            hl.probability(),
            capture_context
        );

        let fe = ledgers
            .iter()
            .find(|l| l.capability == ProbeableCapability::FocusEvents)
            .unwrap();
        assert!(
            fe.confident_at(0.8),
            "FocusEvents confidence: {:.2}\nCaptured:\n{}",
            fe.probability(),
            capture_context
        );

        let sx = ledgers
            .iter()
            .find(|l| l.capability == ProbeableCapability::Sixel)
            .unwrap();
        assert!(
            sx.confident_at(0.8),
            "Sixel confidence: {:.2}\nCaptured:\n{}",
            sx.probability(),
            capture_context
        );

        let so = ledgers
            .iter()
            .find(|l| l.capability == ProbeableCapability::SynchronizedOutput)
            .unwrap();
        assert!(
            so.confident_at(0.8),
            "SyncOutput confidence: {:.2}\nCaptured:\n{}",
            so.probability(),
            capture_context
        );

        // JSONL output validation.
        let log = build_log(&ledgers, fixture.name);
        for entry in &log {
            let line = entry.to_jsonl();
            assert!(
                line.starts_with('{') && line.ends_with('}'),
                "Bad JSONL: {}",
                line
            );
        }
    }

    #[test]
    fn e2e_recorded_timeout_all() {
        let fixture = &TIMEOUT_FIXTURE;
        log_capture(fixture);
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        let caps = TerminalCapabilities::basic();

        fixture.feed(&mut prober);
        let capture_context = fixture.capture_context();

        // Add timeout evidence for all capabilities.
        let mut ledgers = prober.build_ledgers(&caps);
        for ledger in &mut ledgers {
            prober.record_timeout_evidence(ledger);
        }

        // With timeout + no env detection, all should be uncertain or disabled.
        for ledger in &ledgers {
            assert!(
                !ledger.confident_at(0.9),
                "{:?} should not be confidently enabled after timeout, confidence: {:.2}\nCaptured:\n{}",
                ledger.capability,
                ledger.probability(),
                capture_context
            );
            // Evidence should include timeout entry.
            assert!(
                ledger
                    .entries()
                    .iter()
                    .any(|e| e.source == EvidenceSource::Timeout),
                "{:?} missing timeout evidence\nCaptured:\n{}",
                ledger.capability,
                capture_context
            );
        }

        // JSONL log shows timeout flag.
        let log = build_log(&ledgers, fixture.name);
        for entry in &log {
            assert!(
                entry.timeout,
                "{} should have timeout flag",
                entry.capability
            );
        }
    }

    #[test]
    fn e2e_recorded_minimal_terminal() {
        let fixture = &MINIMAL_VT100_FIXTURE;
        log_capture(fixture);
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        let caps = TerminalCapabilities::basic();

        fixture.feed(&mut prober);
        let ledgers = prober.build_ledgers(&caps);
        let capture_context = fixture.capture_context();

        // VT100 doesn't support modern features. SyncOutput and FocusEvents should be denied.
        let so = ledgers
            .iter()
            .find(|l| l.capability == ProbeableCapability::SynchronizedOutput)
            .unwrap();
        assert!(
            so.probability() < 0.1,
            "VT100 SyncOutput should be denied: {:.2}\nCaptured:\n{}",
            so.probability(),
            capture_context
        );
    }

    #[test]
    fn property_probe_ordering_independent() {
        // Feed DA2 before DA1 vs DA1 before DA2 → same result.
        let da1 = b"\x1b[?1;2;4;6;22c";
        let da2 = b"\x1b[>41;354;0c";
        let decrpm_sync = b"\x1b[?2026;1$y";
        let decrpm_focus = b"\x1b[?1004;1$y";

        let caps = TerminalCapabilities::basic();

        // Order A: DA1, DA2, DECRPM
        let mut prober_a = CapabilityProber::new(Duration::from_millis(200));
        prober_a.process_response(da1);
        prober_a.process_response(da2);
        prober_a.process_response(decrpm_sync);
        prober_a.process_response(decrpm_focus);
        let ledgers_a = prober_a.build_ledgers(&caps);

        // Order B: DECRPM, DA2, DA1
        let mut prober_b = CapabilityProber::new(Duration::from_millis(200));
        prober_b.process_response(decrpm_focus);
        prober_b.process_response(decrpm_sync);
        prober_b.process_response(da2);
        prober_b.process_response(da1);
        let ledgers_b = prober_b.build_ledgers(&caps);

        // Order C: DA2, DECRPM, DA1
        let mut prober_c = CapabilityProber::new(Duration::from_millis(200));
        prober_c.process_response(da2);
        prober_c.process_response(decrpm_sync);
        prober_c.process_response(decrpm_focus);
        prober_c.process_response(da1);
        let ledgers_c = prober_c.build_ledgers(&caps);

        // All orderings should produce the same decisions.
        for i in 0..ledgers_a.len() {
            let pa = ledgers_a[i].probability();
            let pb = ledgers_b[i].probability();
            let pc = ledgers_c[i].probability();

            assert!(
                (pa - pb).abs() < 1e-10 && (pb - pc).abs() < 1e-10,
                "{:?}: ordering matters! A={:.4}, B={:.4}, C={:.4}",
                ledgers_a[i].capability,
                pa,
                pb,
                pc,
            );
        }
    }

    #[test]
    fn property_probe_ordering_many_permutations() {
        // Test 6 permutations of 3 response types.
        let responses: [&[u8]; 3] = [
            b"\x1b[?1;2;4c",    // DA1
            b"\x1b[>41;354;0c", // DA2
            b"\x1b[?2026;1$y",  // DECRPM
        ];
        let caps = TerminalCapabilities::basic();

        let permutations: [[usize; 3]; 6] = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];

        let mut reference: Option<Vec<f64>> = None;

        for perm in &permutations {
            let mut prober = CapabilityProber::new(Duration::from_millis(200));
            for &idx in perm {
                prober.process_response(responses[idx]);
            }
            let ledgers = prober.build_ledgers(&caps);
            let probs: Vec<f64> = ledgers.iter().map(|l| l.probability()).collect();

            if let Some(ref r) = reference {
                for (i, (&a, &b)) in r.iter().zip(probs.iter()).enumerate() {
                    assert!(
                        (a - b).abs() < 1e-10,
                        "Permutation {:?}: cap {} differs: {:.4} vs {:.4}",
                        perm,
                        i,
                        a,
                        b,
                    );
                }
            } else {
                reference = Some(probs);
            }
        }
    }

    #[test]
    fn e2e_recorded_mintty() {
        let fixture = &MINTTY_FIXTURE;
        log_capture(fixture);
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        let caps = TerminalCapabilities::basic();

        fixture.feed(&mut prober);
        let ledgers = prober.build_ledgers(&caps);
        let capture_context = fixture.capture_context();

        let tc = ledgers
            .iter()
            .find(|l| l.capability == ProbeableCapability::TrueColor)
            .unwrap();
        assert!(
            tc.confident_at(0.8),
            "mintty TrueColor: {:.2}\nCaptured:\n{}",
            tc.probability(),
            capture_context
        );

        let hl = ledgers
            .iter()
            .find(|l| l.capability == ProbeableCapability::Hyperlinks)
            .unwrap();
        assert!(
            hl.confident_at(0.8),
            "mintty Hyperlinks: {:.2}\nCaptured:\n{}",
            hl.probability(),
            capture_context
        );

        let so = ledgers
            .iter()
            .find(|l| l.capability == ProbeableCapability::SynchronizedOutput)
            .unwrap();
        assert!(
            so.confident_at(0.8),
            "mintty SyncOutput: {:.2}\nCaptured:\n{}",
            so.probability(),
            capture_context
        );
    }

    #[test]
    fn e2e_jsonl_schema_valid() {
        // Validate that all JSONL fields are present.
        let fixture = &XTERM_FIXTURE;
        log_capture(fixture);
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        let caps = TerminalCapabilities::basic();
        fixture.feed(&mut prober);
        let ledgers = prober.build_ledgers(&caps);

        let log = build_log(&ledgers, fixture.name);
        for entry in &log {
            let line = entry.to_jsonl();
            assert!(line.contains("\"capability\":"));
            assert!(line.contains("\"probe\":"));
            assert!(line.contains("\"response\":"));
            assert!(line.contains("\"decision\":"));
            assert!(line.contains("\"confidence\":"));
            assert!(line.contains("\"timeout\":"));
        }
    }

    #[test]
    fn e2e_env_plus_probe_stacking() {
        // When env detection + probe confirmation agree, confidence should be very high.
        let fixture = &XTERM_FIXTURE;
        log_capture(fixture);
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        fixture.feed(&mut prober);

        let mut caps = TerminalCapabilities::basic();
        caps.color_depth = ColorDepth::TrueColor; // env says true
        caps.osc8_hyperlinks = true;

        let ledgers = prober.build_ledgers(&caps);
        let tc = ledgers
            .iter()
            .find(|l| l.capability == ProbeableCapability::TrueColor)
            .unwrap();

        // Both env + DA2 confirm → very high confidence.
        assert!(
            tc.probability() > 0.98,
            "Stacked evidence: {:.4}\nCaptured:\n{}",
            tc.probability(),
            fixture.capture_context()
        );
    }

    #[test]
    fn multi_response_buffers_do_not_cross_contaminate_parsers() {
        // DA1 followed by DECRPM 2026 must still parse DECRPM 2026.
        assert_eq!(
            parse_decrpm_response(b"\x1b[?62;1;22c\x1b[?2026;2$y"),
            Some((2026, 2))
        );
        // DECRPM mode 4 followed by DA1 without Sixel must NOT falsely report Sixel (4).
        assert_eq!(
            parse_da1_response(b"\x1b[?4;0$y\x1b[?62;1;22c"),
            Some(vec![62, 1, 22])
        );
        // DECRPM 2026 followed by DA1 with Sixel (4) must retain Sixel.
        assert_eq!(
            parse_da1_response(b"\x1b[?2026;2$y\x1b[?4;22c"),
            Some(vec![4, 22])
        );
        // DA1 followed by CPR must still parse CPR.
        assert_eq!(parse_cpr_response(b"\x1b[?62;22c\x1b[10;1R"), Some((10, 1)));

        // Multiple DECRPM responses in one buffer must all be processed.
        let mut prober = CapabilityProber::new(Duration::from_millis(200));
        prober.process_response(b"\x1b[?1004;1$y\x1b[?2026;2$y");
        assert!(prober.is_confirmed(ProbeableCapability::FocusEvents));
        assert!(prober.is_confirmed(ProbeableCapability::SynchronizedOutput));
    }

    #[test]
    fn decrpm_focus_events_status_4_and_0_deny_instead_of_confirming() {
        let mut prober_perm_reset = CapabilityProber::new(Duration::from_millis(200));
        prober_perm_reset.process_response(b"\x1b[?1004;4$y");
        assert!(!prober_perm_reset.is_confirmed(ProbeableCapability::FocusEvents));
        assert!(prober_perm_reset.is_denied(ProbeableCapability::FocusEvents));

        let mut prober_unknown = CapabilityProber::new(Duration::from_millis(200));
        prober_unknown.process_response(b"\x1b[?1004;0$y");
        assert!(!prober_unknown.is_confirmed(ProbeableCapability::FocusEvents));
        assert!(prober_unknown.is_denied(ProbeableCapability::FocusEvents));
    }

    #[cfg(unix)]
    #[test]
    fn read_probe_reply_enforces_timeout_and_retries_eintr() {
        struct ContinuousNoise;
        impl std::io::Read for ContinuousNoise {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                buf[0] = b'a';
                Ok(1)
            }
        }

        let _leftover = lock_probe_leftover_for_test();
        let start = Instant::now();
        let res = read_probe_reply(&mut ContinuousNoise, Duration::from_millis(20), |_| true);
        assert!(res.is_none());
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "read_probe_reply hung under continuous non-reply input"
        );
        let leftover = take_probe_leftover_input();
        assert!(
            leftover.len() <= MAX_PROBE_LEFTOVER_BYTES,
            "probe leftover input exceeded cap: {} > {}",
            leftover.len(),
            MAX_PROBE_LEFTOVER_BYTES
        );

        // Even with Duration::ZERO, one read attempt still runs without hanging.
        let mut one_byte = std::io::Cursor::new(b"x".to_vec());
        assert!(read_probe_reply(&mut one_byte, Duration::ZERO, |_| true).is_none());
        assert_eq!(take_probe_leftover_input(), b"x");

        struct EintrThenReply {
            eintr_left: usize,
            reply: std::io::Cursor<Vec<u8>>,
        }
        impl std::io::Read for EintrThenReply {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.eintr_left > 0 {
                    self.eintr_left -= 1;
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "EINTR",
                    ));
                }
                self.reply.read(buf)
            }
        }

        let mut reader = EintrThenReply {
            eintr_left: 3,
            reply: std::io::Cursor::new(b"\x1b[?2026;2$y".to_vec()),
        };
        let reply = read_probe_reply(&mut reader, Duration::from_millis(200), |bytes| {
            parse_decrpm_response(bytes).is_some()
        });
        assert_eq!(reply.as_deref(), Some(&b"\x1b[?2026;2$y"[..]));

        // Non-alpha CSI final bytes (e.g. Delete `ESC[3~`) terminate cleanly.
        assert!(is_response_complete(b"\x1b[3~"));
    }
}
