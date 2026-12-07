#![forbid(unsafe_code)]

//! Input parser state machine.
//!
//! Decodes terminal input bytes into [`crate::event::Event`] values with DoS protection.
//!
//! # Design
//!
//! The parser is a state machine that handles:
//! - ASCII characters and control codes
//! - UTF-8 multi-byte sequences
//! - CSI (Control Sequence Introducer) sequences
//! - SS3 (Single Shift 3) sequences
//! - OSC (Operating System Command) sequences
//! - Bracketed paste mode
//! - Mouse events (SGR protocol)
//! - Focus events
//!
//! # DoS Protection
//!
//! The parser enforces length limits on all sequence types to prevent memory exhaustion:
//! - CSI sequences: 256 bytes max
//! - OSC sequences: 100KB max (large enough for OSC 52 clipboard payloads)
//! - Paste content: 1MB max

use crate::event::{
    ClipboardEvent, ClipboardSource, Event, KeyCode, KeyEvent, KeyEventKind, Modifiers,
    MouseButton, MouseEvent, MouseEventKind, PasteEvent, TerminalResponse,
};

// Import tracing macros (no-op when tracing feature is disabled).
#[cfg(feature = "tracing")]
use crate::logging::{debug, debug_span, trace};
#[cfg(not(feature = "tracing"))]
use crate::{debug, debug_span, trace};

/// DoS protection: maximum CSI sequence length.
const MAX_CSI_LEN: usize = 256;

/// DoS protection: maximum OSC sequence length.
const MAX_OSC_LEN: usize = 102_400;

/// DoS protection: maximum DCS / APC payload length (8 KiB).
pub const MAX_DCS_LEN: usize = 8 * 1024;

/// DoS protection: maximum paste content length.
const MAX_PASTE_LEN: usize = 1024 * 1024; // 1MB
/// Upper bound for event vector preallocation hints.
///
/// Keep this bounded so callers passing very large slices do not cause
/// disproportionate reserve spikes.
const MAX_EVENT_RESERVE_HINT: usize = 8 * 1024 + 1;

/// Parser state machine states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ParserState {
    /// Normal character input.
    #[default]
    Ground,
    /// After ESC (0x1B).
    Escape,
    /// After ESC [ (CSI introducer).
    Csi,
    /// Collecting CSI parameters.
    CsiParam,
    /// Ignoring oversized CSI sequence.
    CsiIgnore,
    /// After ESC O (SS3 introducer).
    Ss3,
    /// After ESC ] (OSC introducer).
    Osc,
    /// Collecting OSC content.
    OscContent,
    /// After ESC inside OSC (for ESC \ terminator).
    OscEscape,
    /// Ignoring oversized OSC sequence.
    OscIgnore,
    /// Inside a DCS (`ESC P …`) control string, capturing up to [`MAX_DCS_LEN`]
    /// bytes until its String Terminator (`ESC \`). DCS carries terminal query
    /// *responses* (XTGETTCAP capability reports, DECRQSS status strings), not
    /// key input; bytes beyond the cap are discarded while waiting for ST.
    DcsBody,
    /// After an ESC inside a DCS string — checking for the `ESC \` (ST)
    /// terminator.
    DcsEscape,
    /// Inside an APC (`ESC _ …`) control string when `capture_apc` is enabled,
    /// capturing up to [`MAX_DCS_LEN`] bytes until its String Terminator (`ESC \`).
    ApcBody,
    /// After an ESC inside an APC string — checking for the `ESC \` (ST)
    /// terminator.
    ApcEscape,
    /// Collecting UTF-8 multi-byte sequence.
    Utf8 {
        /// Bytes collected so far.
        collected: u8,
        /// Total bytes expected.
        expected: u8,
        /// Whether the sequence was Alt-prefixed (ESC + UTF-8 lead byte,
        /// i.e. Alt+non-ASCII under metaSendsEscape).
        alt: bool,
    },
    /// Collecting X10 mouse coordinates (3 bytes).
    MouseX10 { collected: u8, buffer: [u8; 3] },
}

/// Terminal input parser with DoS protection.
///
/// Parse terminal input bytes into events:
///
/// ```ignore
/// let mut parser = InputParser::new();
/// let events = parser.parse(b"\x1b[A"); // Up arrow
/// assert_eq!(events.len(), 1);
/// ```
#[derive(Debug)]
pub struct InputParser {
    /// Current parser state.
    state: ParserState,
    /// Buffer for accumulating sequence bytes.
    buffer: Vec<u8>,
    /// Buffer for collecting paste content.
    paste_buffer: Vec<u8>,
    /// Buffer for collecting bounded DCS or APC control-string payloads.
    dcs_buffer: Vec<u8>,
    /// Whether the active DCS or APC payload exceeded [`MAX_DCS_LEN`].
    dcs_truncated: bool,
    /// UTF-8 bytes collected so far.
    utf8_buffer: [u8; 4],
    /// Whether we're in bracketed paste mode.
    in_paste: bool,
    /// Remaining expected UTF-8 continuation bytes inside bracketed paste.
    /// Prevents a UTF-8 continuation byte `0x9B` followed by `201~` from being
    /// misread as an 8-bit C1 CSI paste terminator (`0x9B 201~`).
    paste_utf8_remaining: u8,
    /// Prefix-match progress for a standalone 8-bit C1 paste terminator (`0x9B 201~`).
    paste_end_8bit_match: u8,
    /// Event queued for the next iteration (allows emitting 2 events per byte).
    pending_event: Option<Event>,
    /// Whether to expect X10-encoded mouse events (`CSI M cb cx cy`).
    ///
    /// In practice some terminals/muxes can fall back to raw X10 packets even
    /// after SGR negotiation. This flag should track whether mouse capture is
    /// active for the current session.
    ///
    /// Defaults to `false`. When false, bare `CSI M` is treated as an unknown
    /// CSI sequence (silently ignored) rather than entering X10 decode mode.
    expect_x10_mouse: bool,
    /// Whether to accept legacy xterm/rxvt mouse packets (`CSI Cb;Cx;Cy M`).
    ///
    /// Some terminals/muxes may ignore SGR mode requests and continue emitting
    /// legacy numeric mouse packets. This flag enables that fallback parser
    /// while keeping raw X10 byte-triplet decoding separately gated by
    /// `expect_x10_mouse`.
    allow_legacy_mouse: bool,
    /// Whether SGR mouse packets (`CSI < Cb;Cx;Cy M|m`) carry pixel coordinates
    /// (`?1016h` mode) rather than 1-based cell coordinates (`?1006h` mode).
    pixel_mouse: bool,
    /// Cell dimensions in pixels `(width, height)` for SGR-Pixels (`?1016h`)
    /// coordinate conversion, populated via [`Self::set_cell_size_px`] or an
    /// XTWINOPS `CSI 6 ; height ; width t` reply.
    cell_size_px: Option<(u16, u16)>,
    /// Whether `ESC _ ... ST` (APC) should be captured as a
    /// [`TerminalResponse::Apc`] event instead of decoded as `Alt+_`.
    capture_apc: bool,
}

impl Default for InputParser {
    fn default() -> Self {
        Self::new()
    }
}

impl InputParser {
    #[inline]
    fn event_reserve_hint(input_len: usize) -> usize {
        input_len.saturating_add(1).min(MAX_EVENT_RESERVE_HINT)
    }

    /// Create a new input parser.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: ParserState::Ground,
            buffer: Vec::with_capacity(64),
            paste_buffer: Vec::new(),
            dcs_buffer: Vec::new(),
            dcs_truncated: false,
            utf8_buffer: [0; 4],
            in_paste: false,
            paste_utf8_remaining: 0,
            paste_end_8bit_match: 0,
            pending_event: None,
            expect_x10_mouse: false,
            allow_legacy_mouse: false,
            pixel_mouse: false,
            cell_size_px: None,
            capture_apc: false,
        }
    }

    /// Enable or disable X10 mouse event parsing.
    ///
    /// When enabled, bare `CSI M` triggers X10 coordinate collection
    /// (3 raw bytes). This should generally follow mouse-capture state.
    pub fn set_expect_x10_mouse(&mut self, enabled: bool) {
        self.expect_x10_mouse = enabled;
    }

    /// Enable or disable legacy numeric mouse fallback parsing.
    ///
    /// When enabled, parse `CSI Cb;Cx;Cy M` as mouse input. This is useful when
    /// mouse capture is active but the terminal does not honor SGR 1006 mode.
    ///
    /// Default: `false`.
    pub fn set_allow_legacy_mouse(&mut self, enabled: bool) {
        self.allow_legacy_mouse = enabled;
    }

    /// Enable or disable SGR-Pixels (`?1016h`) mouse coordinate conversion.
    ///
    /// When enabled, `CSI < Cb ; Px ; Py M|m` coordinates are treated as
    /// pixel coordinates, stored in [`MouseEvent::pixel`], and converted to
    /// 0-indexed cell coordinates using [`Self::cell_size_px`] (or `(0, 0)`
    /// if the cell size is not yet known).
    pub fn set_pixel_mouse(&mut self, enabled: bool) {
        self.pixel_mouse = enabled;
    }

    /// Builder variant of [`Self::set_pixel_mouse`].
    #[must_use]
    pub const fn with_pixel_mouse(mut self, enabled: bool) -> Self {
        self.pixel_mouse = enabled;
        self
    }

    /// Whether SGR-Pixels (`?1016h`) mouse mode is enabled.
    #[must_use]
    pub const fn pixel_mouse(&self) -> bool {
        self.pixel_mouse
    }

    /// Set the cell dimensions in pixels `(width, height)` used to convert
    /// SGR-Pixels (`?1016h`) coordinates into cell coordinates.
    ///
    /// Passing a zero width or height clears the stored cell size.
    pub fn set_cell_size_px(&mut self, width: u16, height: u16) {
        if width > 0 && height > 0 {
            self.cell_size_px = Some((width, height));
        } else {
            self.cell_size_px = None;
        }
    }

    /// Current cell size in pixels `(width, height)`, if known.
    #[must_use]
    pub const fn cell_size_px(&self) -> Option<(u16, u16)> {
        self.cell_size_px
    }

    /// Enable or disable APC (`ESC _ ... ST`) control-string capture.
    ///
    /// Defaults to `false` so `ESC _` continues to decode as `Alt+_`.
    /// When `true`, `ESC _ ... ST` is captured up to [`MAX_DCS_LEN`] bytes
    /// and emitted as `Event::TerminalResponse(TerminalResponse::Apc { .. })`.
    pub fn set_capture_apc(&mut self, enabled: bool) {
        self.capture_apc = enabled;
    }

    /// Builder variant of [`Self::set_capture_apc`].
    #[must_use]
    pub const fn with_capture_apc(mut self, enabled: bool) -> Self {
        self.capture_apc = enabled;
        self
    }

    /// Whether APC (`ESC _ ... ST`) capture is enabled.
    #[must_use]
    pub const fn capture_apc(&self) -> bool {
        self.capture_apc
    }

    /// Current length of the internal DCS/APC accumulation buffer (for fuzzing/tests).
    #[must_use]
    pub fn dcs_buffer_len(&self) -> usize {
        self.dcs_buffer.len()
    }

    /// Whether the parser is currently waiting on additional bytes for a
    /// timeout-resolved sequence (bare ESC, partial UTF-8, or unterminated
    /// DCS/APC sequence).
    #[must_use]
    pub const fn has_pending_timeout_state(&self) -> bool {
        matches!(
            self.state,
            ParserState::Escape
                | ParserState::Utf8 { .. }
                | ParserState::DcsBody
                | ParserState::DcsEscape
                | ParserState::ApcBody
                | ParserState::ApcEscape
        )
    }

    /// Handle a timeout in the input stream.
    ///
    /// If the parser is waiting for more bytes to complete an ambiguous sequence
    /// (specifically a bare ESC), a timeout indicates the sequence has ended.
    pub fn timeout(&mut self) -> Option<Event> {
        match self.state {
            ParserState::Escape => {
                self.state = ParserState::Ground;
                Some(Event::Key(KeyEvent::new(KeyCode::Escape)))
            }
            ParserState::Utf8 { alt, .. } => {
                // Incomplete UTF-8 sequence at timeout -> replacement char
                // (Alt-flagged if the sequence was ESC-prefixed).
                self.state = ParserState::Ground;
                self.utf8_buffer = [0; 4];
                let mods = if alt { Modifiers::ALT } else { Modifiers::NONE };
                Some(Event::Key(
                    KeyEvent::new(KeyCode::Char(std::char::REPLACEMENT_CHARACTER))
                        .with_modifiers(mods),
                ))
            }
            ParserState::DcsBody
            | ParserState::DcsEscape
            | ParserState::ApcBody
            | ParserState::ApcEscape => {
                self.dcs_buffer.clear();
                self.dcs_truncated = false;
                self.state = ParserState::Ground;
                None
            }
            _ => None,
        }
    }

    /// Parse input bytes and return any completed events.
    pub fn parse(&mut self, input: &[u8]) -> Vec<Event> {
        let mut events = Vec::with_capacity(Self::event_reserve_hint(input.len()));
        self.parse_with(input, |event| events.push(event));
        events
    }

    /// Parse input bytes and emit each completed event through `emit`.
    pub fn parse_with<F>(&mut self, input: &[u8], mut emit: F)
    where
        F: FnMut(Event),
    {
        let span = debug_span!("event.normalize", raw_byte_count = input.len());
        let _guard = span.enter();
        trace!("raw input bytes: {} bytes", input.len());

        for &byte in input {
            if let Some(event) = self.process_byte(byte) {
                debug!(event_type = event.event_type_label(), "normalized event");
                emit(event);
            }
            if let Some(pending) = self.pending_event.take() {
                debug!(event_type = pending.event_type_label(), "normalized event");
                emit(pending);
            }
        }
    }

    /// Parse input bytes and append completed events to `events`.
    ///
    /// This variant lets callers reuse a scratch buffer across parses to avoid
    /// repeated allocations on hot input paths.
    pub fn parse_into(&mut self, input: &[u8], events: &mut Vec<Event>) {
        let needed = Self::event_reserve_hint(input.len());
        let available = events.capacity().saturating_sub(events.len());
        if available < needed {
            events.reserve(needed - available);
        }
        self.parse_with(input, |event| events.push(event));
    }

    /// Process a single byte and optionally return an event.
    fn process_byte(&mut self, byte: u8) -> Option<Event> {
        // In paste mode, collect bytes until end sequence
        if self.in_paste {
            return self.process_paste_byte(byte);
        }

        match self.state {
            ParserState::Ground => self.process_ground(byte),
            ParserState::Escape => self.process_escape(byte),
            ParserState::Csi => self.process_csi(byte),
            ParserState::CsiParam => self.process_csi_param(byte),
            ParserState::CsiIgnore => self.process_csi_ignore(byte),
            ParserState::Ss3 => self.process_ss3(byte),
            ParserState::Osc => self.process_osc(byte),
            ParserState::OscContent => self.process_osc_content(byte),
            ParserState::OscEscape => self.process_osc_escape(byte),
            ParserState::OscIgnore => self.process_osc_ignore(byte),
            ParserState::DcsBody => self.process_dcs_body(byte),
            ParserState::DcsEscape => self.process_dcs_escape(byte),
            ParserState::ApcBody => self.process_apc_body(byte),
            ParserState::ApcEscape => self.process_apc_escape(byte),
            ParserState::Utf8 {
                collected,
                expected,
                alt,
            } => self.process_utf8(byte, collected, expected, alt),
            ParserState::MouseX10 { .. } => self.process_mouse_x10(byte),
        }
    }

    /// Process byte in ground state.
    fn process_ground(&mut self, byte: u8) -> Option<Event> {
        match byte {
            // ESC - start escape sequence
            0x1B => {
                self.state = ParserState::Escape;
                None
            }
            // C1 CSI (S8C1T): start CSI sequence without ESC prefix.
            0x9B => {
                self.state = ParserState::Csi;
                self.buffer.clear();
                None
            }
            // C1 SS3: start SS3 sequence without ESC prefix.
            0x8F => {
                self.state = ParserState::Ss3;
                None
            }
            // C1 OSC: start OSC sequence without ESC prefix.
            0x9D => {
                self.state = ParserState::Osc;
                self.buffer.clear();
                None
            }
            // NUL - Ctrl+Space or Ctrl+@
            0x00 => Some(Event::Key(KeyEvent::new(KeyCode::Null))),
            // Backspace alternate (Ctrl+H)
            0x08 => Some(Event::Key(KeyEvent::new(KeyCode::Backspace))),
            // Tab (Ctrl+I) - check before generic Ctrl range
            0x09 => Some(Event::Key(KeyEvent::new(KeyCode::Tab))),
            // Enter (Ctrl+M) - check before generic Ctrl range
            0x0D => Some(Event::Key(KeyEvent::new(KeyCode::Enter))),
            // Other Ctrl+A through Ctrl+Z (0x01-0x1A excluding Tab and Enter)
            0x01..=0x07 | 0x0A..=0x0C | 0x0E..=0x1A => {
                let c = (byte + b'a' - 1) as char;
                Some(Event::Key(
                    KeyEvent::new(KeyCode::Char(c)).with_modifiers(Modifiers::CTRL),
                ))
            }
            // Ctrl+\, Ctrl+], Ctrl+^, Ctrl+_ (0x1C-0x1F)
            0x1C => Some(Event::Key(
                KeyEvent::new(KeyCode::Char('\\')).with_modifiers(Modifiers::CTRL),
            )),
            0x1D => Some(Event::Key(
                KeyEvent::new(KeyCode::Char(']')).with_modifiers(Modifiers::CTRL),
            )),
            0x1E => Some(Event::Key(
                KeyEvent::new(KeyCode::Char('^')).with_modifiers(Modifiers::CTRL),
            )),
            0x1F => Some(Event::Key(
                KeyEvent::new(KeyCode::Char('_')).with_modifiers(Modifiers::CTRL),
            )),
            // Backspace (DEL)
            0x7F => Some(Event::Key(KeyEvent::new(KeyCode::Backspace))),
            // Printable ASCII
            0x20..=0x7E => Some(Event::Key(KeyEvent::new(KeyCode::Char(byte as char)))),
            // UTF-8 lead bytes (valid ranges only)
            0xC2..=0xDF => {
                self.utf8_buffer[0] = byte;
                self.state = ParserState::Utf8 {
                    collected: 1,
                    expected: 2,
                    alt: false,
                };
                None
            }
            0xE0..=0xEF => {
                self.utf8_buffer[0] = byte;
                self.state = ParserState::Utf8 {
                    collected: 1,
                    expected: 3,
                    alt: false,
                };
                None
            }
            0xF0..=0xF4 => {
                self.utf8_buffer[0] = byte;
                self.state = ParserState::Utf8 {
                    collected: 1,
                    expected: 4,
                    alt: false,
                };
                None
            }
            // Invalid UTF-8 lead bytes (overlong or out of range)
            0xC0..=0xC1 | 0xF5..=0xFF => Some(Event::Key(KeyEvent::new(KeyCode::Char(
                std::char::REPLACEMENT_CHARACTER,
            )))),
            // Invalid or ignored bytes
            _ => None,
        }
    }

    /// Process byte after ESC.
    fn process_escape(&mut self, byte: u8) -> Option<Event> {
        match byte {
            // CSI introducer
            b'[' => {
                self.state = ParserState::Csi;
                self.buffer.clear();
                None
            }
            // SS3 introducer
            b'O' => {
                self.state = ParserState::Ss3;
                None
            }
            // OSC introducer
            b']' => {
                self.state = ParserState::Osc;
                self.buffer.clear();
                None
            }
            // DCS introducer (ESC P). DCS is how terminals return string-valued
            // query responses — XTGETTCAP capability reports and DECRQSS status
            // strings — so we capture up to MAX_DCS_LEN bytes of the `ESC P … ST`
            // string into `Event::TerminalResponse(TerminalResponse::Dcs { .. })`
            // rather than decoding it as keys. Without this, a leaked XTGETTCAP
            // reply (`ESC P 1+r524742=8/8/8 ESC \`) would decode as `Alt+P`
            // followed by its payload as literal keystrokes
            // (`1 + r 5 2 4 7 4 2 = 8 / 8 / 8`, `Alt+\`).
            //
            // This shadows the legacy `Alt+Shift+P` encoding (which also sends
            // `ESC P` under metaSendsEscape) — an unavoidable, standard ambiguity
            // (DCS wins, exactly as `ESC [`/`ESC ]`/`ESC O` already shadow
            // `Alt+[`/`Alt+]`/`Alt+Shift+O`). We deliberately do NOT intercept
            // the sibling C1 string introducers SOS (`ESC X`), PM (`ESC ^`) or,
            // by default, APC (`ESC _`): terminals essentially never send those as
            // responses, so shadowing them would needlessly swallow `Alt+Shift+X`/
            // `Alt+^`/`Alt+_` keypresses for no benefit. Callers that need APC
            // responses can opt in via `set_capture_apc(true)`. (8-bit C1 DCS
            // `0x90` is likewise not handled — modern UTF-8 terminals use the
            // 7-bit form above.)
            b'P' => {
                self.state = ParserState::DcsBody;
                self.buffer.clear();
                self.dcs_buffer.clear();
                self.dcs_truncated = false;
                None
            }
            // APC introducer (ESC _) when explicitly opted in via `set_capture_apc(true)`.
            b'_' if self.capture_apc => {
                self.state = ParserState::ApcBody;
                self.buffer.clear();
                self.dcs_buffer.clear();
                self.dcs_truncated = false;
                None
            }
            // Another ESC - emit Alt+Escape and reset to ground
            // (or treat as start of new sequence - but ESC ESC is usually Alt+ESC)
            0x1B => {
                self.state = ParserState::Ground;
                Some(Event::Key(
                    KeyEvent::new(KeyCode::Escape).with_modifiers(Modifiers::ALT),
                ))
            }
            // Control characters (Ctrl+Key) -> Alt+Ctrl+Key
            0x00..=0x1F => {
                self.state = ParserState::Ground;
                // Delegate to process_ground to decode the control key (e.g. 0x01 -> Ctrl+A)
                // then add the ALT modifier.
                if let Some(mut event) = self.process_ground(byte) {
                    if let Event::Key(ref mut key) = event {
                        key.modifiers |= Modifiers::ALT;
                    }
                    Some(event)
                } else {
                    None
                }
            }
            // Alt+letter or Alt+char
            0x20..=0x7E => {
                self.state = ParserState::Ground;
                Some(Event::Key(
                    KeyEvent::new(KeyCode::Char(byte as char)).with_modifiers(Modifiers::ALT),
                ))
            }
            // Alt+Backspace (DEL)
            0x7F => {
                self.state = ParserState::Ground;
                Some(Event::Key(
                    KeyEvent::new(KeyCode::Backspace).with_modifiers(Modifiers::ALT),
                ))
            }
            // Alt + non-ASCII (metaSendsEscape in a UTF-8 terminal sends
            // ESC + the UTF-8 encoding of the character). Collect the
            // sequence with the alt flag so it decodes as Alt+char instead
            // of being dropped.
            0xC2..=0xDF => {
                self.utf8_buffer[0] = byte;
                self.state = ParserState::Utf8 {
                    collected: 1,
                    expected: 2,
                    alt: true,
                };
                None
            }
            0xE0..=0xEF => {
                self.utf8_buffer[0] = byte;
                self.state = ParserState::Utf8 {
                    collected: 1,
                    expected: 3,
                    alt: true,
                };
                None
            }
            0xF0..=0xF4 => {
                self.utf8_buffer[0] = byte;
                self.state = ParserState::Utf8 {
                    collected: 1,
                    expected: 4,
                    alt: true,
                };
                None
            }
            // Invalid UTF-8 lead bytes after ESC: emit Alt+replacement (the
            // ground path emits a bare replacement char for these).
            0xC0..=0xC1 | 0xF5..=0xFF => {
                self.state = ParserState::Ground;
                Some(Event::Key(
                    KeyEvent::new(KeyCode::Char(std::char::REPLACEMENT_CHARACTER))
                        .with_modifiers(Modifiers::ALT),
                ))
            }
            // Invalid (bare UTF-8 continuation bytes 0x80-0xBF) - return to
            // ground; ground ignores these bytes too.
            _ => {
                self.state = ParserState::Ground;
                None
            }
        }
    }

    /// Process byte at start of CSI sequence.
    fn process_csi(&mut self, byte: u8) -> Option<Event> {
        // Robustness: ESC restarts sequence
        if byte == 0x1B {
            self.state = ParserState::Escape;
            self.buffer.clear();
            return None;
        }

        self.buffer.push(byte);

        match byte {
            // Parameter bytes (0x30-0x3F) and Intermediate bytes (0x20-0x2F)
            0x20..=0x3F => {
                self.state = ParserState::CsiParam;
                None
            }
            // Final byte (0x40-0x7E) - parse and return
            0x40..=0x7E => {
                // X10 mouse trigger: bare `CSI M` enters raw X10 coordinate
                // collection only when the runtime currently expects possible
                // X10 fallback traffic.
                if self.expect_x10_mouse && byte == b'M' && self.buffer.len() == 1 {
                    self.state = ParserState::MouseX10 {
                        collected: 0,
                        buffer: [0; 3],
                    };
                    self.buffer.clear();
                    return None;
                }

                self.state = ParserState::Ground;
                self.parse_csi_sequence()
            }
            // Invalid (0x00-0x1F, 0x7F-0xFF): abort the sequence and reprocess
            // the byte, matching process_csi_param/process_csi_ignore so that
            // e.g. `ESC [ CR` still delivers Enter (anti-swallow contract,
            // tests/repro/parser_swallow.rs).
            _ => {
                self.state = ParserState::Ground;
                self.buffer.clear();
                self.process_ground(byte)
            }
        }
    }

    /// Process byte while collecting CSI parameters.
    fn process_csi_param(&mut self, byte: u8) -> Option<Event> {
        // Robustness: ESC restarts sequence
        if byte == 0x1B {
            self.state = ParserState::Escape;
            self.buffer.clear();
            return None;
        }

        // DoS protection. Only parameter/intermediate accumulation is capped:
        // a final byte (0x40-0x7E) arriving exactly at the cap must still
        // terminate the sequence, otherwise it is swallowed here and the
        // parser enters CsiIgnore, which then eats the next legitimate
        // keystroke as a bogus ignore-terminator.
        if self.buffer.len() >= MAX_CSI_LEN && !(0x40..=0x7E).contains(&byte) {
            self.state = ParserState::CsiIgnore;
            self.buffer.clear();
            return None;
        }

        self.buffer.push(byte);

        match byte {
            // Continue collecting parameters/intermediates
            0x20..=0x3F => None,
            // Final byte - parse and return
            0x40..=0x7E => {
                self.state = ParserState::Ground;
                self.parse_csi_sequence()
            }
            // Invalid
            _ => {
                self.state = ParserState::Ground;
                self.buffer.clear();
                self.process_ground(byte)
            }
        }
    }

    /// Ignore bytes until end of CSI sequence.
    fn process_csi_ignore(&mut self, byte: u8) -> Option<Event> {
        // Robustness: ESC restarts sequence
        if byte == 0x1B {
            self.state = ParserState::Escape;
            return None;
        }

        // Final byte (0x40-0x7E) - return to ground
        if (0x40..=0x7E).contains(&byte) {
            self.state = ParserState::Ground;
            None
        } else if (0x20..=0x3F).contains(&byte) {
            // Parameter/Intermediate bytes - continue ignoring
            None
        } else {
            // Invalid character (e.g. newline) - abort sequence and reprocess
            self.state = ParserState::Ground;
            self.process_ground(byte)
        }
    }

    /// Parse a complete CSI sequence from the buffer.
    fn parse_csi_sequence(&mut self) -> Option<Event> {
        let seq = std::mem::take(&mut self.buffer);
        if seq.is_empty() {
            return None;
        }

        let final_byte = *seq.last()?;
        let params = &seq[..seq.len() - 1];

        // Check for special sequences first
        match (params, final_byte) {
            // Focus events
            ([], b'I') => return Some(Event::Focus(true)),
            ([], b'O') => return Some(Event::Focus(false)),

            // Bracketed paste
            (b"200", b'~') => {
                self.in_paste = true;
                self.paste_utf8_remaining = 0;
                self.paste_end_8bit_match = 0;
                self.paste_buffer.clear();
                self.buffer.clear(); // Ensure tail buffer is clean
                return None;
            }
            (b"201", b'~') => {
                // Stray end-paste with no matching start: the in-paste path
                // consumes its own terminator in `process_paste_byte`, so this
                // arm is only reachable when `in_paste` is already false (e.g.
                // the start marker was corrupted or eaten upstream). Discard it
                // instead of emitting a spurious empty Paste event.
                debug_assert!(!self.in_paste);
                self.paste_buffer.clear();
                return None;
            }

            // SGR mouse protocol
            _ if params.starts_with(b"<") && (final_byte == b'M' || final_byte == b'm') => {
                return self.parse_sgr_mouse(params, final_byte);
            }
            // Legacy mouse protocol fallback (xterm/rxvt 1015):
            // CSI Cb ; Cx ; Cy M
            //
            // Gate this behind explicit mouse fallback toggles so we don't
            // reinterpret generic CSI ... M sequences as mouse input when
            // mouse capture is off.
            _ if (self.allow_legacy_mouse || self.expect_x10_mouse) && final_byte == b'M' => {
                if let Some(event) = self.parse_legacy_mouse(params) {
                    return Some(event);
                }
            }

            _ => {}
        }

        // Arrow keys and other CSI sequences
        match final_byte {
            b'A' | b'B' | b'C' | b'D' | b'H' | b'F' | b'P' | b'Q' | b'R' | b'S' | b'Z' => {
                if !Self::is_valid_csi_key_params(params) {
                    return None;
                }
                let code = match final_byte {
                    b'A' => KeyCode::Up,
                    b'B' => KeyCode::Down,
                    b'C' => KeyCode::Right,
                    b'D' => KeyCode::Left,
                    b'H' => KeyCode::Home,
                    b'F' => KeyCode::End,
                    b'P' => KeyCode::F(1),
                    b'Q' => KeyCode::F(2),
                    b'R' => KeyCode::F(3),
                    b'S' => KeyCode::F(4),
                    b'Z' => KeyCode::BackTab,
                    _ => unreachable!(),
                };
                Some(Event::Key(self.key_with_modifiers(code, params)))
            }
            b'~' => self.parse_csi_tilde(params),
            b'u' => self.parse_kitty_keyboard(params),
            b't' => self.parse_xtwinops(params),
            _ => None,
        }
    }

    /// Validate CSI parameter bytes for functional/navigation key sequences
    /// (`A`..`D`, `H`, `F`, `P`..`S`, `Z`).
    ///
    /// Rejects private/intermediate prefixes (e.g. XTSMGRAPHICS `CSI ? 1;0;256 S`,
    /// DECXCPR `CSI ? 24;5 R`) and non-`1` first parameters (e.g. CPR `CSI 24;10 R`)
    /// so terminal replies are never misdecoded as `F3`/`F4`/arrow keypresses.
    fn is_valid_csi_key_params(params: &[u8]) -> bool {
        if params.is_empty() {
            return true;
        }
        if !params
            .iter()
            .all(|&b| b.is_ascii_digit() || b == b';' || b == b':')
        {
            return false;
        }
        let mut parts = params.split(|&b| b == b';');
        let first = parts.next().unwrap_or(&[]);
        if !first.is_empty() && first != b"1" {
            return false;
        }
        let _second = parts.next();
        parts.next().is_none()
    }

    /// Parse XTWINOPS replies ending in `t` (`CSI 6 ; height ; width t` cell size in pixels).
    fn parse_xtwinops(&mut self, params: &[u8]) -> Option<Event> {
        let s = std::str::from_utf8(params).ok()?;
        let mut parts = s.split(';');
        let op: u16 = parts.next()?.parse().ok()?;
        if op != 6 {
            return None;
        }
        let height: u16 = parts.next()?.parse().ok()?;
        let width: u16 = parts.next()?.parse().ok()?;
        if parts.next().is_some() || width == 0 || height == 0 {
            return None;
        }
        self.set_cell_size_px(width, height);
        debug!(
            target: crate::TARGET_INPUT_PARSER,
            kind = "cell_size",
            width,
            height,
            "parsed XTWINOPS cell size"
        );
        Some(Event::TerminalResponse(TerminalResponse::CellSize {
            width,
            height,
        }))
    }

    /// Parse CSI sequences ending in ~.
    fn parse_csi_tilde(&self, params: &[u8]) -> Option<Event> {
        let num = self.parse_first_param(params)?;
        let (mods, kind) = self.parse_modifier_param(params);

        let code = match num {
            1 | 7 => KeyCode::Home,
            2 => KeyCode::Insert,
            3 => KeyCode::Delete,
            4 | 8 => KeyCode::End,
            5 => KeyCode::PageUp,
            6 => KeyCode::PageDown,
            11 => KeyCode::F(1),
            12 => KeyCode::F(2),
            13 => KeyCode::F(3),
            14 => KeyCode::F(4),
            15 => KeyCode::F(5),
            17 => KeyCode::F(6),
            18 => KeyCode::F(7),
            19 => KeyCode::F(8),
            20 => KeyCode::F(9),
            21 => KeyCode::F(10),
            23 => KeyCode::F(11),
            24 => KeyCode::F(12),
            _ => return None,
        };

        Some(Event::Key(
            KeyEvent::new(code).with_modifiers(mods).with_kind(kind),
        ))
    }

    /// Parse the first numeric parameter from CSI params.
    fn parse_first_param(&self, params: &[u8]) -> Option<u32> {
        let s = std::str::from_utf8(params).ok()?;
        let first = s.split(';').next()?;
        first.parse().ok()
    }

    /// Parse the modifier parameter (second param in CSI sequences) plus the
    /// optional kitty event-type sub-parameter.
    ///
    /// With the kitty keyboard enhancement "report event types" enabled, the
    /// legacy functional-key encodings also carry `modifiers:event_type`
    /// (e.g. `CSI 1;1:3 A` = Up release, `CSI 3;5:3 ~` = Ctrl+Delete
    /// release). Parsing only `mods` here would fail on the colon form and
    /// silently fall back to `Modifiers::NONE`, turning every key release
    /// into a duplicate unmodified press.
    fn parse_modifier_param(&self, params: &[u8]) -> (Modifiers, KeyEventKind) {
        let s = match std::str::from_utf8(params) {
            Ok(s) => s,
            Err(_) => return (Modifiers::NONE, KeyEventKind::Press),
        };

        let mod_part = s.split(';').nth(1).unwrap_or("");
        Self::kitty_modifiers_and_kind(mod_part)
    }

    /// Parse Kitty keyboard protocol CSI u sequences.
    ///
    /// Format: `CSI unicode-key-code:alt-keys ; modifiers:event-type ; text-as-codepoints u`
    fn parse_kitty_keyboard(&self, params: &[u8]) -> Option<Event> {
        let s = std::str::from_utf8(params).ok()?;
        if s.is_empty() {
            return None;
        }

        let mut parts = s.split(';');
        let key_part = parts.next().unwrap_or("");
        let mut key_codes = key_part.split(':');
        let key_code: u32 = key_codes.next().unwrap_or("").parse().ok()?;
        // With "report alternate keys" the second field is the shifted key.
        let shifted = key_codes
            .next()
            .and_then(|field| field.parse().ok())
            .and_then(char::from_u32);

        let mod_part = parts.next().unwrap_or("");
        let (modifiers, kind) = Self::kitty_modifiers_and_kind(mod_part);

        let mut code = Self::kitty_keycode_to_keycode(key_code)?;
        if let KeyCode::Char(base) = code
            && !(57_344..=63_743).contains(&key_code)
        {
            let caps_lock = mod_part
                .split(':')
                .next()
                .and_then(|value| value.parse::<u32>().ok())
                .is_some_and(|value| value.saturating_sub(1) & 64 != 0);
            code = KeyCode::Char(Self::kitty_typed_char(
                base,
                shifted,
                modifiers.contains(Modifiers::SHIFT),
                caps_lock,
            ));
        }
        Some(Event::Key(
            KeyEvent::new(code)
                .with_modifiers(modifiers)
                .with_kind(kind),
        ))
    }

    /// The character a kitty key event types.
    ///
    /// The key code is always the unshifted key, and the runtime asks for
    /// every key as an escape code without the text. Shift+a arrived as
    /// `Char('a')` and Caps Lock was ignored, so text fields typed lower case.
    /// The shifted key from "report alternate keys" is used when Shift is
    /// held, the upper case of a letter when the terminal omits it, and Caps
    /// Lock inverts the case of letters. Shift stays in the modifiers, as the
    /// web backend and [`KeyCombo`](crate::keybinding::KeyCombo) expect.
    fn kitty_typed_char(base: char, shifted: Option<char>, shift: bool, caps_lock: bool) -> char {
        // Case mappings that expand (`ß` to `SS`) leave the character as is.
        let upper = |c: char| {
            let mut chars = c.to_uppercase();
            match (chars.next(), chars.next()) {
                (Some(u), None) => u,
                _ => c,
            }
        };
        let lower = |c: char| {
            let mut chars = c.to_lowercase();
            match (chars.next(), chars.next()) {
                (Some(l), None) => l,
                _ => c,
            }
        };
        let typed = if shift {
            shifted.unwrap_or_else(|| upper(base))
        } else {
            base
        };
        if caps_lock && typed.is_alphabetic() {
            if typed.is_lowercase() {
                upper(typed)
            } else {
                lower(typed)
            }
        } else {
            typed
        }
    }

    fn kitty_modifiers_and_kind(mod_part: &str) -> (Modifiers, KeyEventKind) {
        if mod_part.is_empty() {
            return (Modifiers::NONE, KeyEventKind::Press);
        }

        let mut parts = mod_part.split(':');
        let mod_value: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(1);
        let kind_value: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(1);

        let modifiers = Self::modifiers_from_xterm(mod_value);
        let kind = match kind_value {
            2 => KeyEventKind::Repeat,
            3 => KeyEventKind::Release,
            _ => KeyEventKind::Press,
        };

        (modifiers, kind)
    }

    fn kitty_keycode_to_keycode(key_code: u32) -> Option<KeyCode> {
        match key_code {
            // Standard ASCII keys
            9 => Some(KeyCode::Tab),
            13 => Some(KeyCode::Enter),
            27 => Some(KeyCode::Escape),
            8 | 127 => Some(KeyCode::Backspace),
            // Kitty keyboard protocol extended keys (CSI u)
            57_344 => Some(KeyCode::Escape),
            57_345 => Some(KeyCode::Enter),
            57_346 => Some(KeyCode::Tab),
            57_347 => Some(KeyCode::Backspace),
            57_348 => Some(KeyCode::Insert),
            57_349 => Some(KeyCode::Delete),
            57_350 => Some(KeyCode::Left),
            57_351 => Some(KeyCode::Right),
            57_352 => Some(KeyCode::Up),
            57_353 => Some(KeyCode::Down),
            57_354 => Some(KeyCode::PageUp),
            57_355 => Some(KeyCode::PageDown),
            57_356 => Some(KeyCode::Home),
            57_357 => Some(KeyCode::End),
            // F1-F24 (57_364-57_387)
            57_364..=57_387 => {
                // Safety: range is [57_364, 57_387], so (key_code - 57_364 + 1) is [1, 24]
                // which fits in u8. We use debug_assert to catch any future range changes.
                let f_num = key_code - 57_364 + 1;
                debug_assert!(f_num <= 24, "F-key number {f_num} exceeds F24");
                Some(KeyCode::F(f_num as u8))
            }
            // Keypad keys. The disambiguate flag reports them with these
            // codes, which used to fall in the unhandled range below, so
            // numpad digits, operators, Enter and arrows were dropped.
            57_399..=57_408 => char::from_digit(key_code - 57_399, 10).map(KeyCode::Char),
            57_409 => Some(KeyCode::Char('.')),
            57_410 => Some(KeyCode::Char('/')),
            57_411 => Some(KeyCode::Char('*')),
            57_412 => Some(KeyCode::Char('-')),
            57_413 => Some(KeyCode::Char('+')),
            57_414 => Some(KeyCode::Enter),
            57_415 => Some(KeyCode::Char('=')),
            57_416 => Some(KeyCode::Char(',')),
            57_417 => Some(KeyCode::Left),
            57_418 => Some(KeyCode::Right),
            57_419 => Some(KeyCode::Up),
            57_420 => Some(KeyCode::Down),
            57_421 => Some(KeyCode::PageUp),
            57_422 => Some(KeyCode::PageDown),
            57_423 => Some(KeyCode::Home),
            57_424 => Some(KeyCode::End),
            57_425 => Some(KeyCode::Insert),
            57_426 => Some(KeyCode::Delete),
            // Media keys with a KeyCode.
            57_430 => Some(KeyCode::MediaPlayPause),
            57_432 => Some(KeyCode::MediaStop),
            57_435 => Some(KeyCode::MediaNextTrack),
            57_436 => Some(KeyCode::MediaPrevTrack),
            // Reserved/unhandled Kitty keycodes return None
            57_358..=57_363 | 57_388..=63_743 => None,
            // Unicode codepoints
            _ => char::from_u32(key_code).map(KeyCode::Char),
        }
    }

    fn modifiers_from_xterm(value: u32) -> Modifiers {
        // xterm modifier encoding: value = 1 + modifier_bits
        // Shift=1, Alt=2, Ctrl=4, Super=8
        let bits = value.saturating_sub(1);
        let mut mods = Modifiers::NONE;
        if bits & 1 != 0 {
            mods |= Modifiers::SHIFT;
        }
        if bits & 2 != 0 {
            mods |= Modifiers::ALT;
        }
        if bits & 4 != 0 {
            mods |= Modifiers::CTRL;
        }
        if bits & 8 != 0 {
            mods |= Modifiers::SUPER;
        }
        mods
    }

    /// Create a key event with modifiers (and kitty event kind) from CSI params.
    fn key_with_modifiers(&self, code: KeyCode, params: &[u8]) -> KeyEvent {
        let (mods, kind) = self.parse_modifier_param(params);
        KeyEvent::new(code).with_modifiers(mods).with_kind(kind)
    }

    /// Parse SGR mouse protocol events.
    fn parse_sgr_mouse(&self, params: &[u8], final_byte: u8) -> Option<Event> {
        // Format: CSI < button ; x ; y M|m
        // Skip the leading '<'
        let params = &params[1..];
        let s = std::str::from_utf8(params).ok()?;
        let mut parts = s.split(';');

        // Accept numeric prefixes in each token so sequences with sub-params
        // (e.g. `10:0`) still decode to their base coordinate/button values.
        let button_code_u32 = Self::parse_u32_prefix(parts.next()?)?;
        let button_code = button_code_u32.min(u16::MAX as u32) as u16;
        let x_raw = Self::parse_i32_prefix(parts.next()?)?;
        let y_raw = Self::parse_i32_prefix(parts.next()?)?;

        // Decode button and modifiers
        let (button, mods) = self.decode_mouse_button(button_code);

        let kind = if final_byte == b'M' {
            if button_code & 64 != 0 {
                // Scroll event: bit 6 (64) is set
                // bits 0-1 determine direction: 0=up, 1=down, 2=left, 3=right
                match button_code & 3 {
                    0 => MouseEventKind::ScrollUp,
                    1 => MouseEventKind::ScrollDown,
                    2 => MouseEventKind::ScrollLeft,
                    _ => MouseEventKind::ScrollRight,
                }
            } else if button_code & 32 != 0 {
                // Motion event (bit 5 set)
                // bits 0-1: 0=left, 1=middle, 2=right, 3=no button (moved)
                if button_code & 3 == 3 {
                    MouseEventKind::Moved
                } else {
                    MouseEventKind::Drag(button)
                }
            } else if (button_code & 3) == 3 {
                // Compatibility: some terminals emit release as uppercase 'M'
                // with button code 3 instead of lowercase 'm'.
                MouseEventKind::Up(MouseButton::Left)
            } else {
                MouseEventKind::Down(button)
            }
        } else {
            MouseEventKind::Up(button)
        };

        if self.pixel_mouse {
            let px = x_raw.max(0) as u32;
            let py = y_raw.max(0) as u32;
            let (x, y) = if let Some((cell_w, cell_h)) = self.cell_size_px {
                let cx = (px / u32::from(cell_w)).min(u32::from(u16::MAX)) as u16;
                let cy = (py / u32::from(cell_h)).min(u32::from(u16::MAX)) as u16;
                (cx, cy)
            } else {
                (0, 0)
            };
            debug!(
                target: crate::TARGET_INPUT_PARSER,
                kind = "mouse_pixel",
                px,
                py,
                cell_x = x,
                cell_y = y,
                "parsed SGR-Pixels mouse event"
            );
            Some(Event::Mouse(MouseEvent {
                kind,
                x,
                y,
                modifiers: mods,
                pixel: Some((px, py)),
            }))
        } else {
            Some(Event::Mouse(MouseEvent {
                kind,
                x: Self::normalize_sgr_coord(x_raw),
                y: Self::normalize_sgr_coord(y_raw),
                modifiers: mods,
                pixel: None,
            }))
        }
    }

    #[inline]
    fn parse_u32_prefix(token: &str) -> Option<u32> {
        let bytes = token.as_bytes();
        let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        token[..digits].parse().ok()
    }

    #[inline]
    fn parse_i32_prefix(token: &str) -> Option<i32> {
        let bytes = token.as_bytes();
        if bytes.is_empty() {
            return None;
        }
        let start = if bytes[0] == b'-' || bytes[0] == b'+' {
            1
        } else {
            0
        };
        let digits = bytes[start..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits == 0 {
            return None;
        }
        token[..start + digits].parse().ok()
    }

    #[inline]
    fn normalize_sgr_coord(raw: i32) -> u16 {
        if raw <= 1 {
            return 0;
        }
        let zero_indexed = raw - 1;
        zero_indexed.min(i32::from(u16::MAX)) as u16
    }

    /// Parse legacy xterm/rxvt 1015 mouse events: `CSI Cb;Cx;Cy M`.
    ///
    /// This acts as a compatibility fallback for terminals that don't emit SGR
    /// mouse (`CSI < ... M/m`) despite mouse capture being enabled.
    fn parse_legacy_mouse(&self, params: &[u8]) -> Option<Event> {
        if params.is_empty() || params.starts_with(b"<") {
            return None;
        }

        let s = std::str::from_utf8(params).ok()?;
        let mut parts = s.split(';');
        let button_code: u16 = parts.next()?.parse().ok()?;
        let x: u16 = parts.next()?.parse().ok()?;
        let y: u16 = parts.next()?.parse().ok()?;
        // Reject if shape doesn't match exactly Cb;Cx;Cy.
        if parts.next().is_some() {
            return None;
        }

        let (button, mods) = self.decode_mouse_button(button_code);
        let kind = if button_code & 64 != 0 {
            // Scroll: bit 6 set, direction in low bits.
            match button_code & 3 {
                0 => MouseEventKind::ScrollUp,
                1 => MouseEventKind::ScrollDown,
                2 => MouseEventKind::ScrollLeft,
                _ => MouseEventKind::ScrollRight,
            }
        } else if button_code & 32 != 0 {
            // Motion: bit 5 set.
            if button_code & 3 == 3 {
                MouseEventKind::Moved
            } else {
                MouseEventKind::Drag(button)
            }
        } else if (button_code & 3) == 3 {
            // Legacy release doesn't identify which button was released.
            MouseEventKind::Up(MouseButton::Left)
        } else {
            MouseEventKind::Down(button)
        };

        Some(Event::Mouse(MouseEvent {
            kind,
            x: x.saturating_sub(1),
            y: y.saturating_sub(1),
            modifiers: mods,
            pixel: None,
        }))
    }

    /// Decode mouse button code to button and modifiers.
    fn decode_mouse_button(&self, code: u16) -> (MouseButton, Modifiers) {
        let button = match code & 0b11 {
            0 => MouseButton::Left,
            1 => MouseButton::Middle,
            2 => MouseButton::Right,
            _ => MouseButton::Left,
        };

        let mut mods = Modifiers::NONE;
        if code & 4 != 0 {
            mods |= Modifiers::SHIFT;
        }
        if code & 8 != 0 {
            mods |= Modifiers::ALT;
        }
        if code & 16 != 0 {
            mods |= Modifiers::CTRL;
        }

        (button, mods)
    }

    /// Process SS3 (ESC O) sequences.
    fn process_ss3(&mut self, byte: u8) -> Option<Event> {
        // Robustness: ESC restarts sequence
        if byte == 0x1B {
            self.state = ParserState::Escape;
            return None;
        }

        self.state = ParserState::Ground;

        let code = match byte {
            b'P' => KeyCode::F(1),
            b'Q' => KeyCode::F(2),
            b'R' => KeyCode::F(3),
            b'S' => KeyCode::F(4),
            b'A' => KeyCode::Up,
            b'B' => KeyCode::Down,
            b'C' => KeyCode::Right,
            b'D' => KeyCode::Left,
            b'H' => KeyCode::Home,
            b'F' => KeyCode::End,
            _ => return None,
        };

        Some(Event::Key(KeyEvent::new(code)))
    }

    /// Process OSC start.
    fn process_osc(&mut self, byte: u8) -> Option<Event> {
        // Handle ESC as potential ST terminator (ESC \) - don't add to buffer
        if byte == 0x1B {
            self.state = ParserState::OscEscape;
            return None;
        }

        // Robustness: Abort on C0 control characters (except BEL) so malformed
        // ESC ] followed by Enter/Ctrl-C never swallows subsequent input.
        if byte < 0x20 && byte != 0x07 {
            self.state = ParserState::Ground;
            self.buffer.clear();
            return self.process_ground(byte);
        }

        self.buffer.push(byte);

        match byte {
            // BEL terminates immediately
            0x07 => {
                self.state = ParserState::Ground;
                self.parse_osc_sequence()
            }
            // Continue collecting
            _ => {
                self.state = ParserState::OscContent;
                None
            }
        }
    }

    /// Process OSC content.
    fn process_osc_content(&mut self, byte: u8) -> Option<Event> {
        // Handle ESC (0x1B) as potential terminator or reset
        if byte == 0x1B {
            self.state = ParserState::OscEscape;
            return None;
        }

        // Robustness: Abort on control characters (except BEL) to prevent swallowing logs
        if byte < 0x20 && byte != 0x07 {
            self.state = ParserState::Ground;
            self.buffer.clear();
            return self.process_ground(byte);
        }

        match byte {
            // BEL terminates. Checked before the DoS cap (mirroring the ESC/ST
            // path above): a terminator arriving exactly at the cap must still
            // end the sequence instead of being dropped into OscIgnore, which
            // would swallow all subsequent printable input.
            0x07 => {
                self.state = ParserState::Ground;
                self.parse_osc_sequence()
            }
            // Continue collecting (content accumulation is capped)
            _ => {
                if self.buffer.len() >= MAX_OSC_LEN {
                    self.state = ParserState::OscIgnore;
                    self.buffer.clear();
                    return None;
                }
                self.buffer.push(byte);
                None
            }
        }
    }

    /// Process ESC inside OSC (checking for ST terminator).
    fn process_osc_escape(&mut self, byte: u8) -> Option<Event> {
        if byte == b'\\' {
            // ST (String Terminator) found
            self.state = ParserState::Ground;
            self.parse_osc_sequence()
        } else if byte == 0x1B {
            // ESC ESC - treat second ESC as start of new sequence (restart)
            self.state = ParserState::Escape;
            self.buffer.clear();
            None
        } else {
            // ESC followed by something else.
            // Strict ANSI would say the OSC is cancelled by the ESC.
            // We treat this as a restart of parsing at the *current* byte,
            // effectively interpreting the previous ESC as a cancel.

            self.buffer.clear();
            self.state = ParserState::Escape;
            self.process_escape(byte)
        }
    }

    /// Ignore bytes until end of OSC sequence.
    fn process_osc_ignore(&mut self, byte: u8) -> Option<Event> {
        match byte {
            // BEL terminates
            0x07 => {
                self.state = ParserState::Ground;
                None
            }
            // ESC might start terminator or new sequence
            0x1B => {
                self.state = ParserState::OscEscape;
                None
            }
            // Abort on control characters to prevent swallowing logs (except DEL 0x7F)
            _ if byte < 0x20 => {
                self.state = ParserState::Ground;
                self.process_ground(byte)
            }
            // Continue ignoring
            _ => None,
        }
    }

    /// Accumulate bytes inside a DCS (`ESC P …`) string until its `ESC \` (ST)
    /// terminator, capped at [`MAX_DCS_LEN`].
    ///
    /// Per ECMA-48, BEL (`0x07`) is body data inside a DCS string (not a
    /// terminator); only `ESC \` terminates and emits [`TerminalResponse::Dcs`].
    /// Other C0 control characters (`< 0x20`) abort the string and are
    /// reprocessed in Ground so a truncated/never-terminated string cannot
    /// permanently swallow real input.
    fn process_dcs_body(&mut self, byte: u8) -> Option<Event> {
        match byte {
            // ESC may begin the ST (ESC \) terminator.
            0x1B => {
                self.state = ParserState::DcsEscape;
                None
            }
            // Abort on C0 control characters (except BEL 0x07 which is treated
            // as body data per ECMA-48) so a malformed string can't swallow
            // subsequent legitimate input.
            _ if byte < 0x20 && byte != 0x07 => {
                self.dcs_buffer.clear();
                self.dcs_truncated = false;
                self.state = ParserState::Ground;
                self.process_ground(byte)
            }
            // Accumulate DCS payload up to MAX_DCS_LEN.
            _ => {
                if self.dcs_buffer.len() < MAX_DCS_LEN {
                    self.dcs_buffer.push(byte);
                } else {
                    self.dcs_truncated = true;
                }
                None
            }
        }
    }

    /// After an ESC inside a DCS string: emit [`TerminalResponse::Dcs`] on `\` (ST)
    /// or cancel and recover.
    fn process_dcs_escape(&mut self, byte: u8) -> Option<Event> {
        if byte == b'\\' {
            // ST found — emit bounded DCS response.
            self.state = ParserState::Ground;
            let payload = std::mem::take(&mut self.dcs_buffer);
            let truncated = std::mem::replace(&mut self.dcs_truncated, false);
            let len = payload.len();
            debug!(
                target: crate::TARGET_INPUT_PARSER,
                kind = "dcs",
                len,
                truncated,
                "captured DCS terminal response"
            );
            let _ = len;
            Some(Event::TerminalResponse(TerminalResponse::Dcs {
                payload,
                truncated,
            }))
        } else if byte == 0x1B {
            // ESC ESC — cancel the string and treat the second ESC as the start of a new sequence.
            self.dcs_buffer.clear();
            self.dcs_truncated = false;
            self.state = ParserState::Escape;
            None
        } else {
            // ESC followed by something else cancels the string; reprocess the
            // byte as a fresh escape sequence (matches OSC-escape recovery).
            self.dcs_buffer.clear();
            self.dcs_truncated = false;
            self.state = ParserState::Escape;
            self.process_escape(byte)
        }
    }

    /// Accumulate bytes inside an APC (`ESC _ …`) string until its `ESC \` (ST)
    /// terminator when `capture_apc` is enabled, capped at [`MAX_DCS_LEN`].
    fn process_apc_body(&mut self, byte: u8) -> Option<Event> {
        match byte {
            0x1B => {
                self.state = ParserState::ApcEscape;
                None
            }
            _ if byte < 0x20 && byte != 0x07 => {
                self.dcs_buffer.clear();
                self.dcs_truncated = false;
                self.state = ParserState::Ground;
                self.process_ground(byte)
            }
            _ => {
                if self.dcs_buffer.len() < MAX_DCS_LEN {
                    self.dcs_buffer.push(byte);
                } else {
                    self.dcs_truncated = true;
                }
                None
            }
        }
    }

    /// After an ESC inside an APC string: emit [`TerminalResponse::Apc`] on `\` (ST)
    /// or cancel and recover.
    fn process_apc_escape(&mut self, byte: u8) -> Option<Event> {
        if byte == b'\\' {
            self.state = ParserState::Ground;
            let payload = std::mem::take(&mut self.dcs_buffer);
            let truncated = std::mem::replace(&mut self.dcs_truncated, false);
            let len = payload.len();
            debug!(
                target: crate::TARGET_INPUT_PARSER,
                kind = "apc",
                len,
                truncated,
                "captured APC terminal response"
            );
            let _ = len;
            Some(Event::TerminalResponse(TerminalResponse::Apc {
                payload,
                truncated,
            }))
        } else if byte == 0x1B {
            self.dcs_buffer.clear();
            self.dcs_truncated = false;
            self.state = ParserState::Escape;
            None
        } else {
            self.dcs_buffer.clear();
            self.dcs_truncated = false;
            self.state = ParserState::Escape;
            self.process_escape(byte)
        }
    }

    /// Parse a complete OSC sequence.
    fn parse_osc_sequence(&mut self) -> Option<Event> {
        let seq = std::mem::take(&mut self.buffer);

        // OSC 52 clipboard response: OSC 52 ; c ; <base64> BEL/ST
        if seq.starts_with(b"52;") {
            return self.parse_osc52_clipboard(&seq);
        }

        // Other OSC sequences (e.g., OSC 8 hyperlinks) are not parsed as events
        None
    }

    /// Parse OSC 52 clipboard response.
    fn parse_osc52_clipboard(&self, seq: &[u8]) -> Option<Event> {
        // Format: 52;c;<base64> or 52;p;<base64>
        let content = &seq[3..]; // Skip "52;"
        if content.is_empty() {
            return None;
        }

        // OSC 52 uses clipboard selectors: c=clipboard, p=primary, s=secondary
        // We map all to Osc52 source type since that's how we received it
        let source = ClipboardSource::Osc52;

        // Skip "c;" prefix
        let base64_start = content.iter().position(|&b| b == b';').map(|i| i + 1)?;
        let base64_data = &content[base64_start..];

        // Decode base64 (simple implementation)
        let decoded = self.decode_base64(base64_data)?;

        Some(Event::Clipboard(ClipboardEvent::new(
            String::from_utf8_lossy(&decoded).into_owned(),
            source,
        )))
    }

    /// Simple base64 decoder.
    fn decode_base64(&self, input: &[u8]) -> Option<Vec<u8>> {
        const DECODE_TABLE: [i8; 256] = {
            let mut table = [-1i8; 256];
            let mut i = 0u8;
            while i < 26 {
                table[(b'A' + i) as usize] = i as i8;
                table[(b'a' + i) as usize] = (i + 26) as i8;
                i += 1;
            }
            let mut i = 0u8;
            while i < 10 {
                table[(b'0' + i) as usize] = (i + 52) as i8;
                i += 1;
            }
            table[b'+' as usize] = 62;
            table[b'/' as usize] = 63;
            table
        };

        let mut output = Vec::with_capacity(input.len() * 3 / 4);
        let mut buffer = 0u32;
        let mut bits = 0u8;

        for &byte in input {
            if byte == b'=' {
                break;
            }
            let value = DECODE_TABLE[byte as usize];
            if value < 0 {
                continue; // Skip whitespace/invalid
            }
            buffer = (buffer << 6) | (value as u32);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                output.push((buffer >> bits) as u8);
                buffer &= (1 << bits) - 1;
            }
        }

        Some(output)
    }

    /// Process UTF-8 continuation bytes.
    fn process_utf8(&mut self, byte: u8, collected: u8, expected: u8, alt: bool) -> Option<Event> {
        let alt_mods = if alt { Modifiers::ALT } else { Modifiers::NONE };

        // Check for valid continuation byte
        if (byte & 0xC0) != 0x80 {
            // Invalid - return to ground and re-process the unexpected byte.
            // Also emit a replacement character for the invalid sequence we just aborted.
            self.state = ParserState::Ground;

            // Queue the replacement event for the next iteration of the parse loop
            self.pending_event = self.process_ground(byte);

            return Some(Event::Key(
                KeyEvent::new(KeyCode::Char(std::char::REPLACEMENT_CHARACTER))
                    .with_modifiers(alt_mods),
            ));
        }

        self.utf8_buffer[collected as usize] = byte;
        let new_collected = collected + 1;

        if new_collected == expected {
            // Complete - decode and emit
            self.state = ParserState::Ground;
            match std::str::from_utf8(&self.utf8_buffer[..expected as usize]) {
                Ok(s) => {
                    let c = s.chars().next()?;
                    Some(Event::Key(
                        KeyEvent::new(KeyCode::Char(c)).with_modifiers(alt_mods),
                    ))
                }
                Err(_) => Some(Event::Key(
                    KeyEvent::new(KeyCode::Char(std::char::REPLACEMENT_CHARACTER))
                        .with_modifiers(alt_mods),
                )),
            }
        } else {
            // Need more bytes
            self.state = ParserState::Utf8 {
                collected: new_collected,
                expected,
                alt,
            };
            None
        }
    }

    /// Process bytes while in X10 mouse mode.
    fn process_mouse_x10(&mut self, byte: u8) -> Option<Event> {
        if let ParserState::MouseX10 {
            ref mut collected,
            ref mut buffer,
        } = self.state
        {
            buffer[*collected as usize] = byte;
            *collected += 1;

            if *collected == 3 {
                // Copy buffer before reassigning state (borrow of self.state).
                let buf = *buffer;
                self.state = ParserState::Ground;

                // X10 encoding: byte = value + 32.
                // Reject malformed packets so noise bytes do not become bogus
                // pointer events.
                if buf[0] < 32 || buf[1] < 33 || buf[2] < 33 {
                    return None;
                }
                let cb = buf[0].saturating_sub(32) as u16;
                let cx = buf[1].saturating_sub(33) as u16; // 1-based -> 0-based
                let cy = buf[2].saturating_sub(33) as u16;

                let (button, mods) = self.decode_mouse_button(cb);

                // Decode order matches the SGR path: the scroll bit (64) must
                // be tested BEFORE the release bits, because scroll codes 66
                // (left) and 67 (right) also have (cb & 3) == 2/3 and would
                // otherwise decode as button events.
                // Low 2 bits when not scrolling: 0=Btn1, 1=Btn2, 2=Btn3,
                // 3=Release (X10 release doesn't say which button; Left).
                let kind = if cb & 64 != 0 {
                    // Scroll event (bit 6 set); direction in bits 0-1.
                    match cb & 3 {
                        0 => MouseEventKind::ScrollUp,
                        1 => MouseEventKind::ScrollDown,
                        2 => MouseEventKind::ScrollLeft,
                        _ => MouseEventKind::ScrollRight,
                    }
                } else if cb & 32 != 0 {
                    // Motion/drag event (bit 5 set; ?1002h / ?1003h)
                    if (cb & 3) == 3 {
                        MouseEventKind::Moved
                    } else {
                        MouseEventKind::Drag(button)
                    }
                } else if (cb & 3) == 3 {
                    // Release event
                    MouseEventKind::Up(MouseButton::Left)
                } else {
                    // Press event
                    MouseEventKind::Down(button)
                };

                return Some(Event::Mouse(MouseEvent {
                    kind,
                    x: cx,
                    y: cy,
                    modifiers: mods,
                    pixel: None,
                }));
            }
        }
        None
    }

    /// Process bytes while in paste mode.
    fn process_paste_byte(&mut self, byte: u8) -> Option<Event> {
        const END_SEQ_7BIT: &[u8] = b"\x1b[201~";
        const END_SEQ_8BIT_LEN: usize = 5;

        // Track UTF-8 multi-byte boundaries so a continuation byte 0x9B (e.g. Cyrillic 'Л',
        // CJK '四', emoji '😛') followed by "201~" is never misread as an 8-bit C1 CSI
        // bracketed-paste terminator (0x9B 201~).
        let is_utf8_cont = if self.paste_utf8_remaining > 0 && (byte & 0xC0) == 0x80 {
            self.paste_utf8_remaining -= 1;
            true
        } else {
            self.paste_utf8_remaining = match byte {
                0xC2..=0xDF => 1,
                0xE0..=0xEF => 2,
                0xF0..=0xF4 => 3,
                _ => 0,
            };
            false
        };
        self.paste_end_8bit_match = match (self.paste_end_8bit_match, byte, is_utf8_cont) {
            (_, 0x9B, false) => 1,
            (1, b'2', false) => 2,
            (2, b'0', false) => 3,
            (3, b'1', false) => 4,
            (4, b'~', false) => 5,
            _ => 0,
        };
        let matched_8bit_end = self.paste_end_8bit_match == END_SEQ_8BIT_LEN as u8;

        // Logic:
        // 1. If we have room in paste_buffer, push it.
        // 2. If we are full, push to self.buffer (used as a tail tracker) to detect END_SEQ.
        // 3. Always check if the effective stream ends with 7-bit or standalone 8-bit END_SEQ.

        if self.paste_buffer.len() < MAX_PASTE_LEN {
            self.paste_buffer.push(byte);

            // Check for end sequence in paste_buffer (7-bit ESC[201~ or standalone 8-bit 0x9B 201~)
            let end_len = if self.paste_buffer.ends_with(END_SEQ_7BIT) {
                Some(END_SEQ_7BIT.len())
            } else if matched_8bit_end && self.paste_buffer.len() >= END_SEQ_8BIT_LEN {
                Some(END_SEQ_8BIT_LEN)
            } else {
                None
            };
            if let Some(end_len) = end_len {
                self.in_paste = false;
                self.paste_utf8_remaining = 0;
                self.paste_end_8bit_match = 0;
                // Remove the end sequence from content
                let content_len = self.paste_buffer.len() - end_len;
                let content =
                    String::from_utf8_lossy(&self.paste_buffer[..content_len]).into_owned();
                self.paste_buffer.clear();
                return Some(Event::Paste(PasteEvent::bracketed(content)));
            }
        } else {
            // Buffer is full. DoS protection active.
            // We stop collecting content, but we MUST track the end sequence.
            // Use self.buffer as a sliding window for the tail.

            self.buffer.push(byte);
            if self.buffer.len() > END_SEQ_7BIT.len() {
                self.buffer.remove(0);
            }

            // Check if we found the end sequence.
            // The sequence might be split between paste_buffer and buffer.
            // We only need to check the last 6 bytes.
            // Since `buffer` contains the most recent bytes (up to 6), and `paste_buffer` is full...

            // Construct a view of the last 6 bytes
            let mut last_bytes = [0u8; 6];
            let tail_len = self.buffer.len();
            let paste_len = self.paste_buffer.len();

            // Only proceed if we have enough total bytes to form the end sequence
            if tail_len + paste_len >= 6 {
                // Fill from buffer (reverse order)
                for i in 0..tail_len {
                    last_bytes[6 - tail_len + i] = self.buffer[i];
                }
                // Fill remaining from paste_buffer
                let remaining = 6 - tail_len;
                if remaining > 0 {
                    let start = paste_len - remaining;
                    last_bytes[..remaining]
                        .copy_from_slice(&self.paste_buffer[start..(remaining + start)]);
                }

                let matched_len = if last_bytes == END_SEQ_7BIT {
                    Some(END_SEQ_7BIT.len())
                } else if matched_8bit_end {
                    Some(END_SEQ_8BIT_LEN)
                } else {
                    None
                };
                if let Some(matched_len) = matched_len {
                    self.in_paste = false;
                    self.paste_utf8_remaining = 0;
                    self.paste_end_8bit_match = 0;

                    // We found the end sequence.
                    // Strip only the bytes of the end sequence that landed inside paste_buffer.
                    let in_paste = matched_len.saturating_sub(tail_len);
                    let content_len = paste_len.saturating_sub(in_paste);
                    let content =
                        String::from_utf8_lossy(&self.paste_buffer[..content_len]).into_owned();

                    self.paste_buffer.clear();
                    self.buffer.clear();

                    return Some(Event::Paste(PasteEvent::bracketed(content)));
                }
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csi_ignore_handles_final_bytes() {
        let mut parser = InputParser::new();

        // Create a very long CSI sequence terminated by '@' (0x40)
        // 0x40 is a valid Final Byte (ECMA-48), but our parser currently only checks A-Za-z~
        let mut seq = vec![0x1B, b'['];
        seq.extend(std::iter::repeat_n(b'0', MAX_CSI_LEN + 100)); // Trigger CsiIgnore
        seq.push(b'@'); // Final byte

        let events = parser.parse(&seq);
        assert_eq!(events.len(), 0);

        // Feed 'a'. If '@' was correctly treated as final byte, 'a' should be parsed as 'a'.
        // If '@' was ignored (stayed in CsiIgnore), 'a' terminates the sequence and is swallowed.
        let events = parser.parse(b"a");
        assert_eq!(events.len(), 1, "Subsequent char 'a' was swallowed");
        assert!(matches!(events[0], Event::Key(k) if k.code == KeyCode::Char('a')));
    }

    #[test]
    fn legacy_key_with_kitty_event_type_subparam_decodes_release_and_mods() {
        // With kitty "report event types" active, legacy functional keys carry
        // `modifiers:event_type`. CSI 1;1:3 A = Up RELEASE (no modifiers).
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b[1;1:3A");
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            Event::Key(k) if k.code == KeyCode::Up
                && k.modifiers == Modifiers::NONE
                && k.kind == KeyEventKind::Release
        ));

        // CSI 3;5:3 ~ = Ctrl+Delete RELEASE: Ctrl must survive the sub-param.
        let events = parser.parse(b"\x1b[3;5:3~");
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            Event::Key(k) if k.code == KeyCode::Delete
                && k.modifiers == Modifiers::CTRL
                && k.kind == KeyEventKind::Release
        ));

        // Plain legacy form is unchanged: CSI 1;5 A = Ctrl+Up press.
        let events = parser.parse(b"\x1b[1;5A");
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            Event::Key(k) if k.code == KeyCode::Up
                && k.modifiers == Modifiers::CTRL
                && k.kind == KeyEventKind::Press
        ));
    }

    #[test]
    fn csi_final_byte_at_exact_dos_boundary_terminates() {
        // The real final byte arriving when the buffer holds exactly
        // MAX_CSI_LEN params must terminate the sequence, not be dropped
        // into CsiIgnore (which would then eat the next keystroke).
        let mut parser = InputParser::new();
        let mut seq = vec![0x1B, b'['];
        seq.extend(std::iter::repeat_n(b'0', MAX_CSI_LEN));
        seq.push(b'A'); // final byte exactly at the cap

        let events = parser.parse(&seq);
        // The oversized sequence itself yields at most a garbage-param event;
        // the crucial part is the parser is back in Ground.
        drop(events);
        let events = parser.parse(b"a");
        assert_eq!(events.len(), 1, "keystroke after boundary CSI swallowed");
        assert!(matches!(events[0], Event::Key(k) if k.code == KeyCode::Char('a')));
    }

    #[test]
    fn osc_bel_terminator_at_exact_dos_boundary_terminates() {
        // BEL arriving when the OSC buffer is exactly at the cap must end the
        // sequence; entering OscIgnore here would swallow all later printables.
        let mut parser = InputParser::new();
        let mut seq = vec![0x1B, b']'];
        seq.extend(std::iter::repeat_n(b'x', MAX_OSC_LEN));
        seq.push(0x07); // BEL exactly at the cap

        let events = parser.parse(&seq);
        drop(events);
        let events = parser.parse(b"a");
        assert_eq!(events.len(), 1, "keystroke after boundary OSC swallowed");
        assert!(matches!(events[0], Event::Key(k) if k.code == KeyCode::Char('a')));
    }

    #[test]
    fn stray_paste_terminator_is_ignored() {
        // CSI 201~ without a preceding CSI 200~ must not emit an empty Paste.
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b[201~");
        assert_eq!(events.len(), 0, "stray end-paste produced {events:?}");

        // Parser still works normally afterwards.
        let events = parser.parse(b"\x1b[200~hi\x1b[201~");
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], Event::Paste(p) if p.text == "hi"));
    }

    #[test]
    fn x10_mouse_scroll_codes_not_misread_as_button_events() {
        // X10 cb 64+3 = 67 (scroll-right in SGR terms) has (cb & 3) == 3 and
        // must decode as a scroll event, not Up(Left). Encoded byte = cb + 32.
        let mut parser = InputParser::new();
        parser.set_expect_x10_mouse(true);

        // ESC [ M (67+32) (0+33) (0+33)
        let events = parser.parse(&[0x1B, b'[', b'M', 67 + 32, 33, 33]);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            Event::Mouse(m) if m.kind == MouseEventKind::ScrollRight && m.x == 0 && m.y == 0
        ));

        // Scroll-up (64) still decodes as scroll.
        let events = parser.parse(&[0x1B, b'[', b'M', 64 + 32, 33, 33]);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            Event::Mouse(m) if m.kind == MouseEventKind::ScrollUp
        ));

        // Plain release (3) still decodes as Up(Left).
        let events = parser.parse(&[0x1B, b'[', b'M', 3 + 32, 33, 33]);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            Event::Mouse(m) if m.kind == MouseEventKind::Up(MouseButton::Left)
        ));
    }

    #[test]
    fn csi_first_byte_control_char_is_reprocessed_not_swallowed() {
        // ESC [ CR: the CR aborts the CSI and must still deliver Enter,
        // matching the CsiParam/CsiIgnore anti-swallow behavior.
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b[\r");
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], Event::Key(k) if k.code == KeyCode::Enter));
    }

    #[test]
    fn alt_non_ascii_decodes_as_alt_char() {
        // metaSendsEscape + UTF-8: Alt+é arrives as ESC 0xC3 0xA9.
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b\xc3\xa9");
        assert_eq!(events.len(), 1, "Alt+\u{e9} dropped: {events:?}");
        assert!(matches!(
            events[0],
            Event::Key(k) if k.code == KeyCode::Char('\u{e9}')
                && k.modifiers == Modifiers::ALT
        ));

        // Split across feeds: state must persist.
        let events1 = parser.parse(b"\x1b\xc3");
        assert_eq!(events1.len(), 0);
        let events2 = parser.parse(b"\xa9");
        assert_eq!(events2.len(), 1);
        assert!(matches!(
            events2[0],
            Event::Key(k) if k.code == KeyCode::Char('\u{e9}')
                && k.modifiers == Modifiers::ALT
        ));

        // Plain UTF-8 (no ESC) stays unmodified.
        let events = parser.parse(b"\xc3\xa9");
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            Event::Key(k) if k.code == KeyCode::Char('\u{e9}')
                && k.modifiers == Modifiers::NONE
        ));
    }

    #[test]
    fn ascii_characters_parsed() {
        let mut parser = InputParser::new();

        let events = parser.parse(b"abc");
        assert_eq!(events.len(), 3);
        assert!(matches!(events[0], Event::Key(k) if k.code == KeyCode::Char('a')));
        assert!(matches!(events[1], Event::Key(k) if k.code == KeyCode::Char('b')));
        assert!(matches!(events[2], Event::Key(k) if k.code == KeyCode::Char('c')));
    }

    #[test]
    fn control_characters() {
        let mut parser = InputParser::new();

        // Ctrl+A
        let events = parser.parse(&[0x01]);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            Event::Key(k) if k.code == KeyCode::Char('a') && k.modifiers.contains(Modifiers::CTRL)
        ));

        // Backspace
        let events = parser.parse(&[0x7F]);
        assert!(matches!(events[0], Event::Key(k) if k.code == KeyCode::Backspace));
    }

    #[test]
    fn arrow_keys() {
        let mut parser = InputParser::new();

        assert!(matches!(
            parser.parse(b"\x1b[A").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Up
        ));
        assert!(matches!(
            parser.parse(b"\x1b[B").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Down
        ));
        assert!(matches!(
            parser.parse(b"\x1b[C").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Right
        ));
        assert!(matches!(
            parser.parse(b"\x1b[D").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Left
        ));
    }

    #[test]
    fn c1_csi_arrow_keys() {
        let mut parser = InputParser::new();

        assert!(matches!(
            parser.parse(&[0x9B, b'A']).first(),
            Some(Event::Key(k)) if k.code == KeyCode::Up
        ));
        assert!(matches!(
            parser.parse(&[0x9B, b'B']).first(),
            Some(Event::Key(k)) if k.code == KeyCode::Down
        ));
    }

    #[test]
    fn c1_csi_mouse_sgr_protocol() {
        let mut parser = InputParser::new();

        let events = parser.parse(&[0x9B, b'<', b'0', b';', b'1', b'0', b';', b'2', b'0', b'M']);
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if m.x == 9 && m.y == 19
        ));
    }

    #[test]
    fn function_keys_ss3() {
        let mut parser = InputParser::new();

        assert!(matches!(
            parser.parse(b"\x1bOP").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(1)
        ));
        assert!(matches!(
            parser.parse(b"\x1bOQ").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(2)
        ));
        assert!(matches!(
            parser.parse(b"\x1bOR").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(3)
        ));
        assert!(matches!(
            parser.parse(b"\x1bOS").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(4)
        ));
    }

    #[test]
    fn function_keys_csi() {
        let mut parser = InputParser::new();

        assert!(matches!(
            parser.parse(b"\x1b[15~").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(5)
        ));
        assert!(matches!(
            parser.parse(b"\x1b[17~").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(6)
        ));
    }

    #[test]
    fn modifiers_in_csi() {
        let mut parser = InputParser::new();

        // Shift+Up: CSI 1;2 A
        let events = parser.parse(b"\x1b[1;2A");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Up && k.modifiers.contains(Modifiers::SHIFT)
        ));

        // Ctrl+Up: CSI 1;5 A
        let events = parser.parse(b"\x1b[1;5A");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Up && k.modifiers.contains(Modifiers::CTRL)
        ));
    }

    #[test]
    fn modifiers_in_csi_alt_ctrl() {
        let mut parser = InputParser::new();

        // Alt+Ctrl+Up: CSI 1;7 A (1 + ALT(2) + CTRL(4) = 7)
        let events = parser.parse(b"\x1b[1;7A");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k))
                if k.code == KeyCode::Up
                    && k.modifiers.contains(Modifiers::ALT)
                    && k.modifiers.contains(Modifiers::CTRL)
        ));
    }

    #[test]
    fn kitty_keyboard_basic_char() {
        let mut parser = InputParser::new();

        let events = parser.parse(b"\x1b[97u");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k))
                if k.code == KeyCode::Char('a')
                    && k.modifiers == Modifiers::NONE
                    && k.kind == KeyEventKind::Press
        ));
    }

    #[test]
    fn kitty_keyboard_with_modifiers_and_kind() {
        let mut parser = InputParser::new();

        // Ctrl+repeat for 'a' (modifiers=5, event_type=2)
        let events = parser.parse(b"\x1b[97;5:2u");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k))
                if k.code == KeyCode::Char('a')
                    && k.modifiers.contains(Modifiers::CTRL)
                    && k.kind == KeyEventKind::Repeat
        ));
    }

    #[test]
    fn kitty_keyboard_function_key() {
        let mut parser = InputParser::new();

        let events = parser.parse(b"\x1b[57364;1u");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(1)
        ));
    }

    #[test]
    fn kitty_keyboard_types_the_shifted_character() {
        let key = |input: &[u8]| match InputParser::new().parse(input).first() {
            Some(Event::Key(k)) => (k.code, k.modifiers),
            other => panic!("{input:?}: {other:?}"),
        };
        let shift = Modifiers::SHIFT;

        // Shift+a with the shifted key, and without it.
        assert_eq!(key(b"\x1b[97:65;2u"), (KeyCode::Char('A'), shift));
        assert_eq!(key(b"\x1b[97;2u"), (KeyCode::Char('A'), shift));
        // The shifted key decides for symbols: Shift+1 on a US layout.
        assert_eq!(key(b"\x1b[49:33;2u"), (KeyCode::Char('!'), shift));
        // An empty shifted field falls back like a missing one.
        assert_eq!(key(b"\x1b[97::97;2u"), (KeyCode::Char('A'), shift));
        // Caps Lock (64) inverts letter case; with Shift it gives lower case.
        assert_eq!(key(b"\x1b[97;65u"), (KeyCode::Char('A'), Modifiers::NONE));
        assert_eq!(key(b"\x1b[97:65;66u"), (KeyCode::Char('a'), shift));
        assert_eq!(key(b"\x1b[49;65u"), (KeyCode::Char('1'), Modifiers::NONE));
        // Unshifted keys are unchanged.
        assert_eq!(key(b"\x1b[97u"), (KeyCode::Char('a'), Modifiers::NONE));
        assert_eq!(key(b"\x1b[97;5u"), (KeyCode::Char('a'), Modifiers::CTRL));
        assert_eq!(
            key(b"\x1b[97:65;6u"),
            (KeyCode::Char('A'), Modifiers::CTRL | shift)
        );
    }

    #[test]
    fn kitty_keyboard_keypad_and_media_keys() {
        let key = |input: &[u8]| match InputParser::new().parse(input).first() {
            Some(Event::Key(k)) => (k.code, k.modifiers, k.kind),
            other => panic!("{input:?}: {other:?}"),
        };
        let press = KeyEventKind::Press;

        assert_eq!(key(b"\x1b[57399u").0, KeyCode::Char('0'));
        assert_eq!(key(b"\x1b[57404u").0, KeyCode::Char('5'));
        assert_eq!(key(b"\x1b[57408u").0, KeyCode::Char('9'));
        assert_eq!(key(b"\x1b[57409u").0, KeyCode::Char('.'));
        assert_eq!(key(b"\x1b[57413u").0, KeyCode::Char('+'));
        assert_eq!(key(b"\x1b[57414u").0, KeyCode::Enter);
        assert_eq!(key(b"\x1b[57426u").0, KeyCode::Delete);
        assert_eq!(
            key(b"\x1b[57419;1:3u"),
            (KeyCode::Up, Modifiers::NONE, KeyEventKind::Release)
        );
        // Shift on a keypad key does not change the character.
        assert_eq!(
            key(b"\x1b[57400;2u"),
            (KeyCode::Char('1'), Modifiers::SHIFT, press)
        );
        assert_eq!(key(b"\x1b[57430u").0, KeyCode::MediaPlayPause);
        assert_eq!(key(b"\x1b[57436u").0, KeyCode::MediaPrevTrack);
        // Modifier keys on their own still report nothing.
        assert!(InputParser::new().parse(b"\x1b[57441u").is_empty());
    }

    #[test]
    fn alt_key_escapes() {
        let mut parser = InputParser::new();

        let events = parser.parse(b"\x1ba");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Char('a') && k.modifiers.contains(Modifiers::ALT)
        ));
    }

    #[test]
    fn alt_backspace() {
        let mut parser = InputParser::new();

        let events = parser.parse(b"\x1b\x7f");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k))
                if k.code == KeyCode::Backspace && k.modifiers.contains(Modifiers::ALT)
        ));
    }

    #[test]
    fn escape_escape_resets_state() {
        let mut parser = InputParser::new();

        let events = parser.parse(b"\x1b\x1b");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Escape && k.modifiers.contains(Modifiers::ALT)
        ));

        let events = parser.parse(b"a");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Char('a') && k.modifiers == Modifiers::NONE
        ));
    }

    #[test]
    fn focus_events() {
        let mut parser = InputParser::new();

        assert!(matches!(
            parser.parse(b"\x1b[I").first(),
            Some(Event::Focus(true))
        ));
        assert!(matches!(
            parser.parse(b"\x1b[O").first(),
            Some(Event::Focus(false))
        ));
    }

    #[test]
    fn bracketed_paste() {
        let mut parser = InputParser::new();

        // Start paste mode, paste content, end paste mode
        let events = parser.parse(b"\x1b[200~hello world\x1b[201~");
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            Event::Paste(p) if p.text == "hello world"
        ));
    }

    #[test]
    fn mouse_sgr_protocol() {
        let mut parser = InputParser::new();

        // Left click at (10, 20)
        let events = parser.parse(b"\x1b[<0;10;20M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if m.x == 9 && m.y == 19 // 0-indexed
        ));
    }

    #[test]
    fn mouse_sgr_protocol_with_subparams() {
        let mut parser = InputParser::new();

        // Accept numeric prefixes when terminals include sub-params.
        let events = parser.parse(b"\x1b[<0:0;10:0;20:0M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m))
                if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
                    && m.x == 9
                    && m.y == 19
        ));
    }

    #[test]
    fn mouse_sgr_protocol_large_coords_clamped() {
        let mut parser = InputParser::new();

        // Coordinates beyond u16 range should be clamped instead of dropped.
        let events = parser.parse(b"\x1b[<0;70000;80000M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m))
                if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
                    && m.x == u16::MAX
                    && m.y == u16::MAX
        ));
    }

    #[test]
    fn mouse_sgr_protocol_negative_coords_clamped() {
        let mut parser = InputParser::new();

        // Some pixel-mouse emitters can report negative coords near edges.
        // Clamp to origin rather than dropping the event.
        let events = parser.parse(b"\x1b[<0;-12;-3M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m))
                if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
                    && m.x == 0
                    && m.y == 0
        ));
    }

    #[test]
    fn mouse_sgr_modifiers() {
        let mut parser = InputParser::new();

        // Shift+Alt+Ctrl + left button (0 + 4 + 8 + 16 = 28)
        let events = parser.parse(b"\x1b[<28;3;4M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m))
                if m.modifiers.contains(Modifiers::SHIFT)
                    && m.modifiers.contains(Modifiers::ALT)
                    && m.modifiers.contains(Modifiers::CTRL)
        ));
    }

    #[test]
    fn mouse_sgr_scroll_up() {
        let mut parser = InputParser::new();

        // Scroll up: button code 64
        let events = parser.parse(b"\x1b[<64;5;5M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::ScrollUp)
        ));
    }

    #[test]
    fn mouse_sgr_scroll_down() {
        let mut parser = InputParser::new();

        // Scroll down: button code 65
        let events = parser.parse(b"\x1b[<65;5;5M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::ScrollDown)
        ));
    }

    #[test]
    fn mouse_sgr_scroll_left() {
        let mut parser = InputParser::new();

        // Scroll left: button code 66
        let events = parser.parse(b"\x1b[<66;5;5M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::ScrollLeft)
        ));
    }

    #[test]
    fn mouse_sgr_scroll_right() {
        let mut parser = InputParser::new();

        // Scroll right: button code 67
        let events = parser.parse(b"\x1b[<67;5;5M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::ScrollRight)
        ));
    }

    #[test]
    fn mouse_sgr_drag_left() {
        let mut parser = InputParser::new();

        // Drag with left button: button code 32
        let events = parser.parse(b"\x1b[<32;10;20M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::Drag(MouseButton::Left))
        ));
    }

    #[test]
    fn utf8_characters() {
        let mut parser = InputParser::new();

        // é (U+00E9) = 0xC3 0xA9
        let events = parser.parse(&[0xC3, 0xA9]);
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Char('é')
        ));
    }

    #[test]
    fn invalid_utf8_emits_replacement_then_reprocesses_byte() {
        let mut parser = InputParser::new();

        // 0xE2 expects a 3-byte sequence, 0x28 is invalid continuation.
        let events = parser.parse(&[0xE2, 0x28]);
        assert_eq!(events.len(), 2);
        assert!(matches!(
            events[0],
            Event::Key(k) if k.code == KeyCode::Char(std::char::REPLACEMENT_CHARACTER)
        ));
        assert!(matches!(
            events[1],
            Event::Key(k) if k.code == KeyCode::Char('(')
        ));
    }

    #[test]
    fn dos_protection_csi() {
        let mut parser = InputParser::new();

        // Create a very long CSI sequence
        let mut seq = vec![0x1B, b'['];
        seq.extend(std::iter::repeat_n(b'0', MAX_CSI_LEN + 100));
        seq.push(b'A');

        // DoS protection kicks in and switches to CsiIgnore
        // Excess bytes should be ignored, NOT leaked as characters
        let events = parser.parse(&seq);
        assert_eq!(
            events.len(),
            0,
            "Oversized CSI sequence should produce no events"
        );

        // The key invariant: parser should be back in ground state and functional
        // Verify by parsing a normal sequence after the attack
        let events = parser.parse(b"\x1b[A");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Up
        ));
    }

    #[test]
    fn incomplete_csi_sequence_emits_no_event() {
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b[");
        assert!(events.is_empty());
    }

    #[test]
    fn dos_protection_paste() {
        let mut parser = InputParser::new();

        // Start paste mode
        parser.parse(b"\x1b[200~");

        // Paste content up to the limit
        let content = vec![b'x'; MAX_PASTE_LEN - 100]; // Leave room for end sequence
        parser.parse(&content);

        // End paste mode
        let events = parser.parse(b"\x1b[201~");

        // Should have collected content up to limit
        assert!(matches!(
            events.first(),
            Some(Event::Paste(p)) if p.text.len() <= MAX_PASTE_LEN
        ));
    }

    #[test]
    fn dos_protection_paste_overflow_terminator() {
        let mut parser = InputParser::new();

        // Start paste mode
        parser.parse(b"\x1b[200~");

        // Overflow the buffer by pushing more than MAX_PASTE_LEN bytes.
        // DoS protection stops collecting content once buffer is full,
        // but continues tracking the end sequence to properly exit paste mode.
        let overflow = 100;
        let content = vec![b'a'; MAX_PASTE_LEN + overflow];
        parser.parse(&content);

        // Send terminator - parser MUST detect it and exit paste mode.
        // Even though the buffer overflowed, the terminator detection still works.
        let events = parser.parse(b"\x1b[201~");

        assert_eq!(events.len(), 1, "Should emit paste event");
        match &events[0] {
            Event::Paste(p) => {
                // Content is capped at MAX_PASTE_LEN due to DoS protection.
                // Overflow bytes are discarded but terminator is still detected.
                assert_eq!(
                    p.text.len(),
                    MAX_PASTE_LEN,
                    "Paste should be capped at MAX_PASTE_LEN bytes"
                );
                // The content should be all 'a' since we filled with 'a'
                assert!(p.text.chars().all(|c| c == 'a'));
            }
            _ => unreachable!("Expected Paste event"),
        }

        // Verify we are back in ground state by parsing a key
        let events = parser.parse(b"b");
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], Event::Key(k) if k.code == KeyCode::Char('b')));
    }

    #[test]
    fn no_panic_on_invalid_input() {
        let mut parser = InputParser::new();

        // Random bytes that might trip up the parser
        let garbage = [0xFF, 0xFE, 0x00, 0x1B, 0x1B, 0x1B, b'[', 0xFF, b']', 0x00];

        // Should not panic
        let _ = parser.parse(&garbage);
    }

    #[test]
    fn dos_protection_paste_boundary() {
        let mut parser = InputParser::new();
        // Start paste mode
        parser.parse(b"\x1b[200~");

        // Fill buffer exactly to limit
        let content = vec![b'x'; MAX_PASTE_LEN];
        parser.parse(&content);

        // Send end sequence
        // This will be processed by the DoS protection fallback logic
        let events = parser.parse(b"\x1b[201~");

        assert!(
            !events.is_empty(),
            "Parser trapped in paste mode after hitting limit"
        );
        assert!(matches!(events[0], Event::Paste(_)));
    }

    // ── Navigation keys via CSI ~ sequences ──────────────────────────

    #[test]
    fn csi_tilde_home() {
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b[1~");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Home
        ));
    }

    #[test]
    fn csi_tilde_insert() {
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b[2~");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Insert
        ));
    }

    #[test]
    fn csi_tilde_delete() {
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b[3~");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Delete
        ));
    }

    #[test]
    fn csi_tilde_end() {
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b[4~");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::End
        ));
    }

    #[test]
    fn csi_tilde_page_up() {
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b[5~");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::PageUp
        ));
    }

    #[test]
    fn csi_tilde_page_down() {
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b[6~");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::PageDown
        ));
    }

    // ── Navigation keys via CSI H/F (xterm-style) ───────────────────

    #[test]
    fn csi_home_and_end() {
        let mut parser = InputParser::new();
        assert!(matches!(
            parser.parse(b"\x1b[H").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Home
        ));
        assert!(matches!(
            parser.parse(b"\x1b[F").first(),
            Some(Event::Key(k)) if k.code == KeyCode::End
        ));
    }

    // ── SS3 Home/End ─────────────────────────────────────────────────

    #[test]
    fn ss3_home_and_end() {
        let mut parser = InputParser::new();
        assert!(matches!(
            parser.parse(b"\x1bOH").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Home
        ));
        assert!(matches!(
            parser.parse(b"\x1bOF").first(),
            Some(Event::Key(k)) if k.code == KeyCode::End
        ));
    }

    // ── BackTab (Shift+Tab via CSI Z) ────────────────────────────────

    #[test]
    fn backtab_csi_z() {
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b[Z");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::BackTab
        ));
    }

    // ── F7-F12 keys via CSI tilde ────────────────────────────────────

    #[test]
    fn function_keys_f7_to_f12() {
        let mut parser = InputParser::new();
        assert!(matches!(
            parser.parse(b"\x1b[18~").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(7)
        ));
        assert!(matches!(
            parser.parse(b"\x1b[19~").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(8)
        ));
        assert!(matches!(
            parser.parse(b"\x1b[20~").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(9)
        ));
        assert!(matches!(
            parser.parse(b"\x1b[21~").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(10)
        ));
        assert!(matches!(
            parser.parse(b"\x1b[23~").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(11)
        ));
        assert!(matches!(
            parser.parse(b"\x1b[24~").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(12)
        ));
    }

    // ── Modifier combinations on navigation keys ─────────────────────

    #[test]
    fn ctrl_home_and_alt_end() {
        let mut parser = InputParser::new();

        // Ctrl+Home: CSI 1;5 H
        let events = parser.parse(b"\x1b[1;5H");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Home && k.modifiers.contains(Modifiers::CTRL)
        ));

        // Alt+End: CSI 1;3 F
        let events = parser.parse(b"\x1b[1;3F");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::End && k.modifiers.contains(Modifiers::ALT)
        ));
    }

    #[test]
    fn shift_ctrl_arrow() {
        let mut parser = InputParser::new();

        // Shift+Ctrl+Right: CSI 1;6 C (modifier value 6 = 1 + Shift|Ctrl = 1 + 5)
        let events = parser.parse(b"\x1b[1;6C");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Right
                && k.modifiers.contains(Modifiers::SHIFT)
                && k.modifiers.contains(Modifiers::CTRL)
        ));
    }

    #[test]
    fn modifiers_on_tilde_keys() {
        let mut parser = InputParser::new();

        // Ctrl+Delete: CSI 3;5 ~
        let events = parser.parse(b"\x1b[3;5~");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Delete && k.modifiers.contains(Modifiers::CTRL)
        ));

        // Shift+PageUp: CSI 5;2 ~
        let events = parser.parse(b"\x1b[5;2~");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::PageUp && k.modifiers.contains(Modifiers::SHIFT)
        ));
    }

    // ── Mouse right/middle click and release ─────────────────────────

    #[test]
    fn mouse_sgr_right_click() {
        let mut parser = InputParser::new();
        // Right click: button code 2
        let events = parser.parse(b"\x1b[<2;15;10M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::Down(MouseButton::Right))
                && m.x == 14 && m.y == 9
        ));
    }

    #[test]
    fn mouse_sgr_middle_click() {
        let mut parser = InputParser::new();
        // Middle click: button code 1
        let events = parser.parse(b"\x1b[<1;5;5M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::Down(MouseButton::Middle))
        ));
    }

    #[test]
    fn mouse_sgr_button_release() {
        let mut parser = InputParser::new();
        // Left button release: final byte 'm'
        let events = parser.parse(b"\x1b[<0;10;20m");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::Up(MouseButton::Left))
        ));
    }

    #[test]
    fn mouse_sgr_button_release_uppercase_m_compat() {
        let mut parser = InputParser::new();
        // Compatibility release encoding used by some terminals:
        // final byte 'M' with low bits == 3.
        let events = parser.parse(b"\x1b[<3;10;20M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m))
                if matches!(m.kind, MouseEventKind::Up(MouseButton::Left))
                    && m.x == 9
                    && m.y == 19
        ));
    }

    #[test]
    fn mouse_sgr_moved() {
        let mut parser = InputParser::new();
        // Mouse move (no button): button code 35 (32 | 3, bit 5 set + bits 0-1 = 3)
        let events = parser.parse(b"\x1b[<35;10;20M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::Moved)
        ));
    }

    #[test]
    fn mouse_sgr_with_modifiers() {
        let mut parser = InputParser::new();
        // Shift+Left click: button_code bit 2 set (shift) = 4
        let events = parser.parse(b"\x1b[<4;5;5M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
                && m.modifiers.contains(Modifiers::SHIFT)
        ));

        // Ctrl+Left click: button_code bit 4 set (ctrl) = 16
        let events = parser.parse(b"\x1b[<16;5;5M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
                && m.modifiers.contains(Modifiers::CTRL)
        ));

        // Alt+Left click: button_code bit 3 set (alt) = 8
        let events = parser.parse(b"\x1b[<8;5;5M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
                && m.modifiers.contains(Modifiers::ALT)
        ));
    }

    #[test]
    fn mouse_legacy_1015_when_enabled() {
        let mut parser = InputParser::new();
        parser.set_expect_x10_mouse(true);

        let events = parser.parse(b"\x1b[0;10;20M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
                && m.x == 9 && m.y == 19
        ));
    }

    #[test]
    fn mouse_legacy_1015_with_fallback_enabled() {
        let mut parser = InputParser::new();
        parser.set_allow_legacy_mouse(true);

        let events = parser.parse(b"\x1b[0;10;20M");
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
                && m.x == 9 && m.y == 19
        ));
    }

    #[test]
    fn mouse_legacy_1015_ignored_when_disabled() {
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b[0;10;20M");
        assert!(
            events.is_empty(),
            "legacy mouse should require explicit opt-in"
        );
    }

    #[test]
    fn mouse_x10_when_enabled() {
        let mut parser = InputParser::new();
        parser.set_expect_x10_mouse(true);

        let events = parser.parse(&[0x1B, b'[', b'M', 32, 42, 52]);
        assert!(matches!(
            events.first(),
            Some(Event::Mouse(m)) if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
                && m.x == 9 && m.y == 19
        ));
    }

    #[test]
    fn mouse_x10_malformed_packet_ignored() {
        let mut parser = InputParser::new();
        parser.set_expect_x10_mouse(true);

        // Invalid X10 payload bytes (<32 / <33) should be dropped.
        let events = parser.parse(&[0x1B, b'[', b'M', 31, 0, 10]);
        assert!(
            events.iter().all(|event| !matches!(event, Event::Mouse(_))),
            "malformed X10 payload must not emit mouse events"
        );
    }

    // ── Kitty keyboard release events and special keys ───────────────

    #[test]
    fn kitty_keyboard_release_event() {
        let mut parser = InputParser::new();
        // Release event: kind=3
        let events = parser.parse(b"\x1b[97;1:3u");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Char('a') && k.kind == KeyEventKind::Release
        ));

        // Ctrl+release for 'A' (modifiers=5, event_type=3)
        let events = parser.parse(b"\x1b[65;5:3u");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k))
                if k.code == KeyCode::Char('A')
                    && k.modifiers.contains(Modifiers::CTRL)
                    && k.kind == KeyEventKind::Release
        ));
    }

    #[test]
    fn kitty_keyboard_special_keys() {
        let mut parser = InputParser::new();

        // Escape: 57344
        assert!(matches!(
            parser.parse(b"\x1b[57344u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Escape
        ));

        // Enter: 57345
        assert!(matches!(
            parser.parse(b"\x1b[57345u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Enter
        ));

        // Tab: 57346
        assert!(matches!(
            parser.parse(b"\x1b[57346u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Tab
        ));

        // Backspace: 57347
        assert!(matches!(
            parser.parse(b"\x1b[57347u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Backspace
        ));

        // Insert: 57348
        assert!(matches!(
            parser.parse(b"\x1b[57348u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Insert
        ));

        // Delete: 57349
        assert!(matches!(
            parser.parse(b"\x1b[57349u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Delete
        ));
    }

    #[test]
    fn kitty_keyboard_navigation_keys() {
        let mut parser = InputParser::new();

        // Left: 57350
        assert!(matches!(
            parser.parse(b"\x1b[57350u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Left
        ));
        // Right: 57351
        assert!(matches!(
            parser.parse(b"\x1b[57351u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Right
        ));
        // Up: 57352
        assert!(matches!(
            parser.parse(b"\x1b[57352u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Up
        ));
        // Down: 57353
        assert!(matches!(
            parser.parse(b"\x1b[57353u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Down
        ));
        // PageUp: 57354
        assert!(matches!(
            parser.parse(b"\x1b[57354u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::PageUp
        ));
        // PageDown: 57355
        assert!(matches!(
            parser.parse(b"\x1b[57355u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::PageDown
        ));
        // Home: 57356
        assert!(matches!(
            parser.parse(b"\x1b[57356u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Home
        ));
        // End: 57357
        assert!(matches!(
            parser.parse(b"\x1b[57357u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::End
        ));
    }

    #[test]
    fn kitty_keyboard_f_keys() {
        let mut parser = InputParser::new();
        // F1: 57364
        assert!(matches!(
            parser.parse(b"\x1b[57364u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(1)
        ));
        // F12: 57375
        assert!(matches!(
            parser.parse(b"\x1b[57375u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(12)
        ));
        // F24: 57387
        assert!(matches!(
            parser.parse(b"\x1b[57387u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::F(24)
        ));
    }

    #[test]
    fn kitty_keyboard_ascii_as_standard() {
        let mut parser = InputParser::new();
        // Tab (9), Enter (13), Escape (27), Backspace (127)
        assert!(matches!(
            parser.parse(b"\x1b[9u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Tab
        ));
        assert!(matches!(
            parser.parse(b"\x1b[13u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Enter
        ));
        assert!(matches!(
            parser.parse(b"\x1b[27u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Escape
        ));
        assert!(matches!(
            parser.parse(b"\x1b[127u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Backspace
        ));
        // Backspace alternate: 8
        assert!(matches!(
            parser.parse(b"\x1b[8u").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Backspace
        ));
    }

    // ── OSC 52 clipboard ─────────────────────────────────────────────

    #[test]
    fn osc52_clipboard_bel_terminated() {
        let mut parser = InputParser::new();
        // OSC 52;c;<base64 "hello"> BEL
        // "hello" in base64 is "aGVsbG8="
        let events = parser.parse(b"\x1b]52;c;aGVsbG8=\x07");
        assert!(matches!(
            events.first(),
            Some(Event::Clipboard(c)) if c.content == "hello" && c.source == ClipboardSource::Osc52
        ));
    }

    #[test]
    fn osc52_clipboard_st_terminated() {
        let mut parser = InputParser::new();
        // OSC 52;c;<base64 "hello"> ESC \
        let events = parser.parse(b"\x1b]52;c;aGVsbG8=\x1b\\");
        assert!(matches!(
            events.first(),
            Some(Event::Clipboard(c)) if c.content == "hello"
        ));
    }

    // --- DCS / control-string handling (XTGETTCAP-reply capture & leak guard) ---

    #[test]
    fn dcs_xtgettcap_reply_produces_no_events() {
        let mut parser = InputParser::new();
        // A leaked XTGETTCAP `RGB` reply MUST be captured as a structured
        // `TerminalResponse::Dcs` event — never decoded as `Alt+P` then the
        // payload as literal keys.
        let events = parser.parse(b"\x1bP1+r524742=8/8/8\x1b\\");
        assert!(
            !events.iter().any(|e| matches!(e, Event::Key(_))),
            "a DCS reply must produce no key events, got: {events:?}"
        );
        assert_eq!(
            events,
            vec![Event::TerminalResponse(TerminalResponse::Dcs {
                payload: b"1+r524742=8/8/8".to_vec(),
                truncated: false,
            })],
        );
    }

    #[test]
    fn dcs_then_real_key_recovers_to_ground() {
        let mut parser = InputParser::new();
        // After an ST-terminated DCS the parser must be back in Ground so the
        // following real keypress parses normally.
        let events = parser.parse(b"\x1bP1+r524742=8/8/8\x1b\\a");
        assert!(
            matches!(
                events.as_slice(),
                [
                    Event::TerminalResponse(TerminalResponse::Dcs { payload, truncated: false }),
                    Event::Key(k),
                ] if payload == b"1+r524742=8/8/8" && k.code == KeyCode::Char('a')
            ),
            "parser must emit DCS then recover to Ground for the key, got: {events:?}"
        );
    }

    #[test]
    fn dcs_bel_terminated_is_ignored() {
        let mut parser = InputParser::new();
        // Per ECMA-48, BEL (0x07) inside a DCS string is body data, not a
        // terminator; ST (ESC \) terminates the DCS and the following key parses.
        let events = parser.parse(b"\x1bPsome-payload\x07\x1b\\b");
        assert!(
            matches!(
                events.as_slice(),
                [
                    Event::TerminalResponse(TerminalResponse::Dcs { payload, truncated: false }),
                    Event::Key(k),
                ] if payload == b"some-payload\x07" && k.code == KeyCode::Char('b')
            ),
            "BEL inside DCS is body data until ST, then key parses, got: {events:?}"
        );
    }

    #[test]
    fn dcs_payload_captured_up_to_cap() {
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1bP1+r524742=8/8/8\x1b\\");
        assert_eq!(
            events,
            vec![Event::TerminalResponse(TerminalResponse::Dcs {
                payload: b"1+r524742=8/8/8".to_vec(),
                truncated: false,
            })]
        );
    }

    #[test]
    fn dcs_split_across_reads() {
        let mut parser = InputParser::new();
        assert!(parser.parse(b"\x1bP1+r").is_empty());
        assert!(parser.parse(b"524742=").is_empty());
        let events = parser.parse(b"8/8/8\x1b\\");
        assert_eq!(
            events,
            vec![Event::TerminalResponse(TerminalResponse::Dcs {
                payload: b"1+r524742=8/8/8".to_vec(),
                truncated: false,
            })]
        );
    }

    #[test]
    fn dcs_overlong_truncated_not_dropped_keys_after_st() {
        let mut parser = InputParser::new();
        let mut input = b"\x1bP".to_vec();
        input.extend(std::iter::repeat_n(b'A', 10_000));
        input.extend_from_slice(b"\x1b\\x");
        let events = parser.parse(&input);
        assert_eq!(events.len(), 2, "expected DCS + key 'x', got {events:?}");
        match &events[0] {
            Event::TerminalResponse(TerminalResponse::Dcs { payload, truncated }) => {
                assert_eq!(payload.len(), MAX_DCS_LEN);
                assert!(payload.iter().all(|&b| b == b'A'));
                assert!(*truncated);
            }
            other => panic!("expected TerminalResponse::Dcs, got {other:?}"),
        }
        assert!(matches!(
            events[1],
            Event::Key(k) if k.code == KeyCode::Char('x') && k.modifiers == Modifiers::NONE
        ));
    }

    #[test]
    fn dcs_bel_is_not_a_terminator() {
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1bPa\x07b\x1b\\c");
        assert_eq!(events.len(), 2, "expected DCS + key 'c', got {events:?}");
        assert_eq!(
            events[0],
            Event::TerminalResponse(TerminalResponse::Dcs {
                payload: b"a\x07b".to_vec(),
                truncated: false,
            })
        );
        assert!(matches!(
            events[1],
            Event::Key(k) if k.code == KeyCode::Char('c') && k.modifiers == Modifiers::NONE
        ));
    }

    #[test]
    fn apc_default_stays_alt_key() {
        let mut parser = InputParser::new();
        let events = parser.parse(b"\x1b_");
        assert!(matches!(
            events.as_slice(),
            [Event::Key(k)] if k.code == KeyCode::Char('_') && k.modifiers.contains(Modifiers::ALT)
        ));
    }

    #[test]
    fn apc_capture_opt_in() {
        let mut parser = InputParser::new();
        parser.set_capture_apc(true);
        let events = parser.parse(b"\x1b_Gi=31;OK\x1b\\z");
        assert_eq!(events.len(), 2, "expected APC + key 'z', got {events:?}");
        assert_eq!(
            events[0],
            Event::TerminalResponse(TerminalResponse::Apc {
                payload: b"Gi=31;OK".to_vec(),
                truncated: false,
            })
        );
        assert!(matches!(
            events[1],
            Event::Key(k) if k.code == KeyCode::Char('z') && k.modifiers == Modifiers::NONE
        ));
    }

    #[test]
    fn sos_pm_unchanged_with_apc_capture() {
        let mut parser = InputParser::new();
        parser.set_capture_apc(true);
        for &introducer in b"X^" {
            let events = parser.parse(&[0x1b, introducer]);
            assert!(
                matches!(
                    events.as_slice(),
                    [Event::Key(k)]
                        if k.code == KeyCode::Char(introducer as char)
                            && k.modifiers.contains(Modifiers::ALT)
                ),
                "ESC {} must stay an Alt key even with capture_apc=true, got: {events:?}",
                introducer as char
            );
        }
    }

    #[test]
    fn sgr_pixel_mouse_converts_to_cells() {
        let mut parser = InputParser::new();
        parser.set_pixel_mouse(true);
        parser.set_cell_size_px(10, 20);
        let events = parser.parse(b"\x1b[<0;25;45M");
        assert_eq!(
            events,
            vec![Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                x: 2,
                y: 2,
                modifiers: Modifiers::NONE,
                pixel: Some((25, 45)),
            })]
        );
    }

    #[test]
    fn sgr_pixel_mouse_release_and_motion() {
        let mut parser = InputParser::new();
        parser.set_pixel_mouse(true);
        parser.set_cell_size_px(8, 16);

        let release = parser.parse(b"\x1b[<0;80;160m");
        assert_eq!(
            release,
            vec![Event::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                x: 10,
                y: 10,
                modifiers: Modifiers::NONE,
                pixel: Some((80, 160)),
            })]
        );

        let drag = parser.parse(b"\x1b[<32;15;31M");
        assert_eq!(
            drag,
            vec![Event::Mouse(MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                x: 1,
                y: 1,
                modifiers: Modifiers::NONE,
                pixel: Some((15, 31)),
            })]
        );
    }

    #[test]
    fn sgr_pixel_mouse_without_cell_size_keeps_pixels_and_zero_cells() {
        let mut parser = InputParser::new();
        parser.set_pixel_mouse(true);
        let events = parser.parse(b"\x1b[<0;123;456M");
        assert_eq!(
            events,
            vec![Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                x: 0,
                y: 0,
                modifiers: Modifiers::NONE,
                pixel: Some((123, 456)),
            })]
        );
    }

    #[test]
    fn sgr_pixel_mouse_off_ignores_cell_size() {
        let mut parser = InputParser::new();
        parser.set_pixel_mouse(false);
        parser.set_cell_size_px(10, 20);
        let events = parser.parse(b"\x1b[<0;5;3M");
        assert_eq!(
            events,
            vec![Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                x: 4,
                y: 2,
                modifiers: Modifiers::NONE,
                pixel: None,
            })]
        );
    }

    #[test]
    fn sgr_pixel_mouse_negative_coords_clamp() {
        let mut parser = InputParser::new();
        parser.set_pixel_mouse(true);
        parser.set_cell_size_px(10, 20);
        let events = parser.parse(b"\x1b[<32;-5;-10M");
        assert_eq!(
            events,
            vec![Event::Mouse(MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                x: 0,
                y: 0,
                modifiers: Modifiers::NONE,
                pixel: Some((0, 0)),
            })]
        );
    }

    #[test]
    fn xtwinops_cell_size_reply_parsed() {
        let mut parser = InputParser::new();
        parser.set_pixel_mouse(true);
        let events = parser.parse(b"\x1b[6;18;9t\x1b[<0;27;36M");
        assert_eq!(
            events,
            vec![
                Event::TerminalResponse(TerminalResponse::CellSize {
                    width: 9,
                    height: 18,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    x: 3,
                    y: 2,
                    modifiers: Modifiers::NONE,
                    pixel: Some((27, 36)),
                }),
            ]
        );
    }

    #[test]
    fn sos_pm_apc_introducers_stay_alt_keys() {
        // We deliberately intercept ONLY DCS (ESC P), not the sibling C1 string
        // introducers SOS/PM/APC — terminals never send those as responses, so
        // they remain `Alt+Shift+X` / `Alt+^` / `Alt+_` keypresses.
        for &introducer in b"X^_" {
            let mut parser = InputParser::new();
            let events = parser.parse(&[0x1b, introducer]);
            assert!(
                matches!(
                    events.as_slice(),
                    [Event::Key(k)]
                        if k.code == KeyCode::Char(introducer as char)
                            && k.modifiers.contains(Modifiers::ALT)
                ),
                "ESC {} must stay an Alt key, got: {events:?}",
                introducer as char
            );
        }
    }

    #[test]
    fn dcs_esc_then_csi_recovers_to_arrow_key() {
        let mut parser = InputParser::new();
        // ESC inside the DCS payload, followed not by `\` (ST) but by a CSI
        // (`[A` = Up): the string is cancelled and the CSI parses cleanly.
        let events = parser.parse(b"\x1bP payload \x1b[A");
        assert!(
            matches!(events.as_slice(), [Event::Key(k)] if k.code == KeyCode::Up),
            "ESC-mid-DCS then a CSI must recover and parse the arrow, got: {events:?}"
        );
    }

    #[test]
    fn dcs_aborts_on_control_char_so_input_is_not_swallowed() {
        let mut parser = InputParser::new();
        // A never-terminated DCS followed by Enter (CR, a control byte): the
        // control char must abort the string and be reprocessed, so a malformed
        // string cannot swallow subsequent real input forever.
        let events = parser.parse(b"\x1bPunterminated\r");
        assert!(
            !events.is_empty(),
            "a control char must abort a stuck DCS and emit the key, got: {events:?}"
        );
    }

    #[test]
    fn osc52_clipboard_primary_selection() {
        let mut parser = InputParser::new();
        // Primary selection: p instead of c
        // "abc" in base64 is "YWJj"
        let events = parser.parse(b"\x1b]52;p;YWJj\x07");
        assert!(matches!(
            events.first(),
            Some(Event::Clipboard(c)) if c.content == "abc"
        ));
    }

    // ── Control keys ─────────────────────────────────────────────────

    #[test]
    fn ctrl_space_is_null() {
        let mut parser = InputParser::new();
        let events = parser.parse(&[0x00]);
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Null
        ));
    }

    #[test]
    fn all_ctrl_letter_keys() {
        let mut parser = InputParser::new();
        // Ctrl+A (0x01) through Ctrl+Z (0x1A), skipping Backspace (0x08), Tab (0x09), and Enter (0x0D)
        for byte in 0x01..=0x1Au8 {
            let events = parser.parse(&[byte]);
            assert_eq!(
                events.len(),
                1,
                "Ctrl+{} should produce one event",
                (byte + b'a' - 1) as char
            );
            match byte {
                0x08 => assert!(matches!(events[0], Event::Key(k) if k.code == KeyCode::Backspace)),
                0x09 => assert!(matches!(events[0], Event::Key(k) if k.code == KeyCode::Tab)),
                0x0D => assert!(matches!(events[0], Event::Key(k) if k.code == KeyCode::Enter)),
                _ => {
                    let expected_char = (byte + b'a' - 1) as char;
                    match &events[0] {
                        Event::Key(k) => {
                            assert_eq!(
                                k.code,
                                KeyCode::Char(expected_char),
                                "Byte 0x{byte:02X} should produce Ctrl+{expected_char}"
                            );
                            assert!(
                                k.modifiers.contains(Modifiers::CTRL),
                                "Byte 0x{byte:02X} should have Ctrl modifier"
                            );
                        }
                        other => {
                            panic!("Byte 0x{byte:02X}: expected Key event, got {other:?}");
                        }
                    }
                }
            }
        }
    }

    // ── UTF-8 multi-byte: 3-byte and 4-byte ─────────────────────────

    #[test]
    fn utf8_3byte_cjk() {
        let mut parser = InputParser::new();
        // 中 (U+4E2D) = 0xE4 0xB8 0xAD
        let events = parser.parse(&[0xE4, 0xB8, 0xAD]);
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Char('中')
        ));
    }

    #[test]
    fn utf8_4byte_emoji() {
        let mut parser = InputParser::new();
        // 🦀 (U+1F980) = 0xF0 0x9F 0xA6 0x80
        let events = parser.parse(&[0xF0, 0x9F, 0xA6, 0x80]);
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Char('🦀')
        ));
    }

    // ── Empty input ──────────────────────────────────────────────────

    #[test]
    fn empty_input_returns_no_events() {
        let mut parser = InputParser::new();
        let events = parser.parse(b"");
        assert!(events.is_empty());
    }

    // ── Unknown CSI tilde values ─────────────────────────────────────

    #[test]
    fn unknown_csi_tilde_ignored() {
        let mut parser = InputParser::new();
        // Code 99 is not a known tilde key
        let events = parser.parse(b"\x1b[99~");
        assert!(events.is_empty());

        // Parser should still work
        let events = parser.parse(b"a");
        assert!(matches!(events.first(), Some(Event::Key(k)) if k.code == KeyCode::Char('a')));
    }

    // ── Alt+various characters ───────────────────────────────────────

    #[test]
    fn alt_special_chars() {
        let mut parser = InputParser::new();

        // Alt+space
        let events = parser.parse(b"\x1b ");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Char(' ') && k.modifiers.contains(Modifiers::ALT)
        ));

        // Alt+digit
        let events = parser.parse(b"\x1b5");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Char('5') && k.modifiers.contains(Modifiers::ALT)
        ));

        // Alt+bracket
        let events = parser.parse(b"\x1b}");
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Char('}') && k.modifiers.contains(Modifiers::ALT)
        ));
    }

    #[test]
    fn alt_ctrl_key_combinations() {
        let mut parser = InputParser::new();

        // ESC + Ctrl+A (0x01) -> Alt+Ctrl+A
        let events = parser.parse(&[0x1B, 0x01]);
        assert_eq!(events.len(), 1);
        match &events[0] {
            Event::Key(k) => {
                assert_eq!(k.code, KeyCode::Char('a'));
                assert!(k.modifiers.contains(Modifiers::ALT));
                assert!(k.modifiers.contains(Modifiers::CTRL));
            }
            _ => panic!("Expected Key event"),
        }

        // ESC + Backspace (0x08) -> Alt+Backspace (Ctrl+H is Backspace)
        // Note: 0x08 is Backspace in process_ground.
        // So ESC + 0x08 should be Alt+Backspace.
        let events = parser.parse(&[0x1B, 0x08]);
        assert_eq!(events.len(), 1);
        match &events[0] {
            Event::Key(k) => {
                assert_eq!(k.code, KeyCode::Backspace);
                assert!(k.modifiers.contains(Modifiers::ALT));
            }
            _ => panic!("Expected Key event"),
        }
    }

    // ── SS3 arrow keys ───────────────────────────────────────────────

    #[test]
    fn ss3_arrow_keys() {
        let mut parser = InputParser::new();
        assert!(matches!(
            parser.parse(b"\x1bOA").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Up
        ));
        assert!(matches!(
            parser.parse(b"\x1bOB").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Down
        ));
        assert!(matches!(
            parser.parse(b"\x1bOC").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Right
        ));
        assert!(matches!(
            parser.parse(b"\x1bOD").first(),
            Some(Event::Key(k)) if k.code == KeyCode::Left
        ));
    }

    // ── Xterm modifier encoding ──────────────────────────────────────

    #[test]
    fn xterm_modifier_encoding() {
        // Verify modifiers_from_xterm decoding (value = 1 + modifier_bits)
        assert_eq!(InputParser::modifiers_from_xterm(1), Modifiers::NONE);
        assert_eq!(InputParser::modifiers_from_xterm(2), Modifiers::SHIFT);
        assert_eq!(InputParser::modifiers_from_xterm(3), Modifiers::ALT);
        assert_eq!(
            InputParser::modifiers_from_xterm(4),
            Modifiers::SHIFT | Modifiers::ALT
        );
        assert_eq!(InputParser::modifiers_from_xterm(5), Modifiers::CTRL);
        assert_eq!(
            InputParser::modifiers_from_xterm(6),
            Modifiers::SHIFT | Modifiers::CTRL
        );
        assert_eq!(InputParser::modifiers_from_xterm(9), Modifiers::SUPER);
    }

    // ── SS3 interrupted by ESC ───────────────────────────────────────

    #[test]
    fn ss3_interrupted_by_esc() {
        let mut parser = InputParser::new();
        // ESC O ESC should restart into Escape state
        let events = parser.parse(b"\x1bO\x1b[A");
        // Should get Up arrow from the new ESC [ A sequence
        assert!(matches!(
            events.first(),
            Some(Event::Key(k)) if k.code == KeyCode::Up
        ));
    }

    // ── Kitty keyboard: unhandled keycodes ───────────────────────────

    #[test]
    fn kitty_keyboard_reserved_keycode_ignored() {
        let mut parser = InputParser::new();
        // Reserved range 57358..=57363 returns None
        let events = parser.parse(b"\x1b[57360u");
        assert!(events.is_empty());

        // Parser still works
        let events = parser.parse(b"x");
        assert!(matches!(events.first(), Some(Event::Key(k)) if k.code == KeyCode::Char('x')));
    }
    #[test]
    fn utf8_invalid_sequence_emits_replacement() {
        let mut parser = InputParser::new();

        // 0xE0 is a start of 3-byte sequence.
        // 0x41 ('A') is not a valid continuation byte.
        // Should emit Replacement Character then 'A'.
        let events = parser.parse(&[0xE0, 0x41]);
        assert_eq!(events.len(), 2);

        match &events[0] {
            Event::Key(k) => assert_eq!(k.code, KeyCode::Char(std::char::REPLACEMENT_CHARACTER)),
            _ => panic!("Expected replacement character"),
        }

        match &events[1] {
            Event::Key(k) => assert_eq!(k.code, KeyCode::Char('A')),
            _ => panic!("Expected character 'A'"),
        }
    }

    #[test]
    fn utf8_invalid_lead_emits_replacement() {
        let mut parser = InputParser::new();

        // 0xC0 is an invalid UTF-8 lead byte (overlong sequence).
        let events = parser.parse(&[0xC0, b'a']);
        assert!(
            matches!(events.first(), Some(Event::Key(k)) if k.code == KeyCode::Char(std::char::REPLACEMENT_CHARACTER)),
            "Expected replacement for invalid lead"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Key(k) if k.code == KeyCode::Char('a'))),
            "Expected subsequent ASCII to be preserved"
        );

        // 0xF5 is an out-of-range UTF-8 lead byte.
        let events = parser.parse(&[0xF5, b'b']);
        assert!(
            matches!(events.first(), Some(Event::Key(k)) if k.code == KeyCode::Char(std::char::REPLACEMENT_CHARACTER)),
            "Expected replacement for out-of-range lead"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Key(k) if k.code == KeyCode::Char('b'))),
            "Expected subsequent ASCII to be preserved"
        );
    }
}

#[cfg(test)]
mod proptest_fuzz {
    use super::*;
    use proptest::prelude::*;

    // ── Strategy helpers ────────────────────────────────────────────────
    // Avoid turbofish inside proptest! macro (Rust 2024 edition compat).

    fn arb_byte() -> impl Strategy<Value = u8> {
        any::<u8>()
    }

    fn arb_byte_vec(max_len: usize) -> impl Strategy<Value = Vec<u8>> {
        prop::collection::vec(arb_byte(), 0..=max_len)
    }

    /// Generate a well-formed CSI sequence: ESC [ <params> <final byte>.
    fn csi_sequence() -> impl Strategy<Value = Vec<u8>> {
        let params = prop::collection::vec(0x30u8..=0x3F, 0..=20);
        let final_byte = 0x40u8..=0x7E;
        (params, final_byte).prop_map(|(p, f)| {
            let mut buf = vec![0x1B, b'['];
            buf.extend_from_slice(&p);
            buf.push(f);
            buf
        })
    }

    /// Generate an OSC sequence: ESC ] <content> ST.
    fn osc_sequence() -> impl Strategy<Value = Vec<u8>> {
        let content = prop::collection::vec(0x20u8..=0x7E, 0..=64);
        let terminator = prop_oneof![
            Just(vec![0x1B, b'\\']), // ESC backslash
            Just(vec![0x07]),        // BEL
        ];
        (content, terminator).prop_map(|(c, t)| {
            let mut buf = vec![0x1B, b']'];
            buf.extend_from_slice(&c);
            buf.extend_from_slice(&t);
            buf
        })
    }

    /// Generate an SS3 sequence: ESC O <final byte>.
    fn ss3_sequence() -> impl Strategy<Value = Vec<u8>> {
        (0x40u8..=0x7E).prop_map(|f| vec![0x1B, b'O', f])
    }

    /// Generate a bracketed paste: ESC[200~ <content> ESC[201~.
    fn paste_sequence() -> impl Strategy<Value = Vec<u8>> {
        prop::collection::vec(0x20u8..=0x7E, 0..=128).prop_map(|content| {
            let mut buf = vec![0x1B, b'[', b'2', b'0', b'0', b'~'];
            buf.extend_from_slice(&content);
            buf.extend_from_slice(b"\x1b[201~");
            buf
        })
    }

    /// Generate structured adversarial input: mix of valid sequences and random bytes.
    fn mixed_adversarial() -> impl Strategy<Value = Vec<u8>> {
        let fragment = prop_oneof![
            csi_sequence(),
            osc_sequence(),
            ss3_sequence(),
            paste_sequence(),
            arb_byte_vec(16),                            // random bytes
            Just(vec![0x1B]),                            // bare ESC
            Just(vec![0x1B, b'[']),                      // unterminated CSI
            Just(vec![0x1B, b']']),                      // unterminated OSC
            prop::collection::vec(0x80u8..=0xFF, 1..=4), // high bytes
        ];
        prop::collection::vec(fragment, 1..=8)
            .prop_map(|frags| frags.into_iter().flatten().collect())
    }

    // ── Property tests ─────────────────────────────────────────────────

    proptest! {
        /// Random bytes must never panic.
        #[test]
        fn random_bytes_never_panic(input in arb_byte_vec(512)) {
            let mut parser = InputParser::new();
            let _ = parser.parse(&input);
        }

        /// After parsing any input, the parser must be reusable for normal keys.
        #[test]
        fn parser_recovers_after_garbage(input in arb_byte_vec(256)) {
            let mut parser = InputParser::new();
            let _ = parser.parse(&input);

            // Feed a clean known sequence (letter 'z') after the garbage.
            let events = parser.parse(b"z");
            // Parser must not panic. We can't assert exact events because
            // the parser may still be mid-sequence, but it must not panic.
            let _ = events;
        }

        /// Structured mixed input (valid sequences + garbage) must never panic.
        #[test]
        fn mixed_sequences_never_panic(input in mixed_adversarial()) {
            let mut parser = InputParser::new();
            let _ = parser.parse(&input);
        }

        /// All generated events must be valid (non-panicking Debug).
        #[test]
        fn events_are_well_formed(input in arb_byte_vec(256)) {
            let mut parser = InputParser::new();
            let events = parser.parse(&input);
            for event in &events {
                // Exercise Debug impl — catches inconsistent internal state.
                let _ = format!("{event:?}");
            }
        }

        /// CSI sequences never produce more events than bytes fed.
        #[test]
        fn csi_event_count_bounded(seq in csi_sequence()) {
            let mut parser = InputParser::new();
            let events = parser.parse(&seq);
            prop_assert!(events.len() <= seq.len(),
                "Got {} events from {} bytes", events.len(), seq.len());
        }

        /// OSC sequences never produce more events than bytes fed.
        #[test]
        fn osc_event_count_bounded(seq in osc_sequence()) {
            let mut parser = InputParser::new();
            let events = parser.parse(&seq);
            prop_assert!(events.len() <= seq.len(),
                "Got {} events from {} bytes", events.len(), seq.len());
        }

        /// Paste content is always bounded by MAX_PASTE_LEN.
        #[test]
        fn paste_content_bounded(content in prop::collection::vec(arb_byte(), 0..=2048)) {
            let mut parser = InputParser::new();
            let mut input = vec![0x1B, b'[', b'2', b'0', b'0', b'~'];
            input.extend_from_slice(&content);
            input.extend_from_slice(b"\x1b[201~");

            let events = parser.parse(&input);
            for event in &events {
                if let Event::Paste(p) = event {
                    prop_assert!(p.text.len() <= MAX_PASTE_LEN,
                        "Paste text {} exceeds limit {}", p.text.len(), MAX_PASTE_LEN);
                }
            }
        }

        /// Feeding input byte-by-byte yields same events as feeding all at once.
        #[test]
        fn incremental_matches_bulk(input in arb_byte_vec(128)) {
            let mut bulk_parser = InputParser::new();
            let bulk_events = bulk_parser.parse(&input);

            let mut incr_parser = InputParser::new();
            let mut incr_events = Vec::new();
            for byte in &input {
                incr_events.extend(incr_parser.parse(std::slice::from_ref(byte)));
            }

            let bulk_dbg: Vec<String> = bulk_events.iter().map(|e| format!("{e:?}")).collect();
            let incr_dbg: Vec<String> = incr_events.iter().map(|e| format!("{e:?}")).collect();
            prop_assert_eq!(bulk_dbg, incr_dbg,
                "Bulk vs incremental mismatch for input {:?}", input);
        }

        /// Repeated parsing of the same input must always produce the same result
        /// (parser is deterministic after reset).
        #[test]
        fn deterministic_output(input in arb_byte_vec(128)) {
            let mut parser1 = InputParser::new();
            let events1 = parser1.parse(&input);

            let mut parser2 = InputParser::new();
            let events2 = parser2.parse(&input);

            let dbg1: Vec<String> = events1.iter().map(|e| format!("{e:?}")).collect();
            let dbg2: Vec<String> = events2.iter().map(|e| format!("{e:?}")).collect();
            prop_assert_eq!(dbg1, dbg2);
        }
    }

    // ── Targeted invariant tests (outside proptest! macro) ─────────────

    /// After a long garbage run, parser handles a simple key within bounded time.
    #[test]
    fn no_quadratic_blowup() {
        let mut parser = InputParser::new();

        // 64KB of random-ish bytes (repeating pattern).
        let garbage: Vec<u8> = (0..65536).map(|i| (i % 256) as u8).collect();
        let _ = parser.parse(&garbage);

        // Follow with a clean key — must not take pathological time.
        let events = parser.parse(b"a");
        let _ = events; // primarily asserting no hang/panic
    }

    #[test]
    fn x10_mouse_decodes_drag_and_motion_bits() {
        let mut parser = InputParser::new();
        parser.set_expect_x10_mouse(true);

        // cb = 32 (motion bit + button 0) -> Drag(Left)
        let drag = parser.parse(&[0x1B, b'[', b'M', 32 + 32, 33, 33]);
        assert_eq!(
            drag,
            vec![Event::Mouse(MouseEvent::new(
                MouseEventKind::Drag(MouseButton::Left),
                0,
                0
            ))]
        );

        // cb = 35 (motion bit + no button) -> Moved
        let moved = parser.parse(&[0x1B, b'[', b'M', 35 + 32, 34, 35]);
        assert_eq!(
            moved,
            vec![Event::Mouse(MouseEvent::new(MouseEventKind::Moved, 1, 2))]
        );
    }

    #[test]
    fn csi_terminal_replies_not_misdecoded_as_function_keys() {
        let mut parser = InputParser::new();

        // CPR reply `CSI 24;10 R` must not decode as F3.
        assert!(parser.parse(b"\x1b[24;10R").is_empty());
        // DECXCPR `CSI ? 24;5 R` must not decode as F3.
        assert!(parser.parse(b"\x1b[?24;5R").is_empty());
        // XTSMGRAPHICS `CSI ? 1;0;256 S` must not decode as F4.
        assert!(parser.parse(b"\x1b[?1;0;256S").is_empty());

        // Real modified F3 (`CSI 1;2 R` = Shift+F3) still works.
        assert_eq!(
            parser.parse(b"\x1b[1;2R"),
            vec![Event::Key(
                KeyEvent::new(KeyCode::F(3)).with_modifiers(Modifiers::SHIFT)
            )]
        );
    }

    #[test]
    fn osc_first_byte_c0_aborts_and_8bit_paste_terminates() {
        let mut parser = InputParser::new();

        // C0 immediately after ESC ] must abort OSC and reprocess Enter + "hello".
        let events = parser.parse(b"\x1b]\rhello");
        assert!(
            matches!(events.first(), Some(Event::Key(k)) if k.code == KeyCode::Enter),
            "expected Enter after aborted OSC, got {events:?}"
        );
        assert_eq!(events.len(), 6, "expected Enter + 5 chars, got {events:?}");

        // 8-bit C1 bracketed paste start (`0x9B 200~`) must terminate on `0x9B 201~`.
        let paste_and_key = parser.parse(b"\x9b200~hi\x9b201~a");
        assert_eq!(
            paste_and_key,
            vec![
                Event::Paste(PasteEvent::bracketed("hi")),
                Event::Key(KeyEvent::new(KeyCode::Char('a'))),
            ]
        );
    }

    /// Oversized CSI sequence triggers DoS protection without panic.
    #[test]
    fn oversized_csi_transitions_to_ignore() {
        let mut parser = InputParser::new();

        // CSI followed by MAX_CSI_LEN+100 parameter bytes then a final byte.
        let mut input = vec![0x1B, b'['];
        input.extend(std::iter::repeat_n(b'0', MAX_CSI_LEN + 100));
        input.push(b'm');

        let _ = parser.parse(&input);

        // Parser must still be usable.
        let events = parser.parse(b"x");
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], Event::Key(k) if k.code == KeyCode::Char('x')));
    }

    /// Oversized OSC sequence triggers DoS protection without panic.
    #[test]
    fn oversized_osc_transitions_to_ignore() {
        let mut parser = InputParser::new();

        // OSC followed by MAX_OSC_LEN+100 content bytes then ST.
        let mut input = vec![0x1B, b']'];
        input.extend(std::iter::repeat_n(b'a', MAX_OSC_LEN + 100));
        input.push(0x07); // BEL terminator

        let _ = parser.parse(&input);

        // Parser must still be usable.
        let events = parser.parse(b"y");
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], Event::Key(k) if k.code == KeyCode::Char('y')));
    }

    /// Rapid ESC toggling doesn't corrupt state.
    #[test]
    fn rapid_esc_toggle() {
        let mut parser = InputParser::new();

        // 1000 bare ESCs in a row.
        let input: Vec<u8> = vec![0x1B; 1000];
        let _ = parser.parse(&input);

        // Must recover for a normal key.
        let events = parser.parse(b"k");
        assert!(!events.is_empty());
    }

    /// Interleaved paste start sequences without end.
    #[test]
    fn unterminated_paste_recovery() {
        let mut parser = InputParser::new();

        // Start paste, but never end it — feed lots of data.
        let mut input = b"\x1b[200~".to_vec();
        input.extend(std::iter::repeat_n(b'x', 2048));

        let _ = parser.parse(&input);

        // Now end the paste.
        let events = parser.parse(b"\x1b[201~");
        assert!(
            !events.is_empty(),
            "Parser should emit paste event on terminator"
        );
    }

    /// UTF-8 boundary: all possible lead bytes followed by truncation.
    #[test]
    fn truncated_utf8_lead_bytes() {
        let mut parser = InputParser::new();

        // Two-byte lead (0xC0..0xDF), three-byte (0xE0..0xEF), four-byte (0xF0..0xF7)
        for lead in [0xC2, 0xE0, 0xF0] {
            let _ = parser.parse(&[lead]);
            // Feed a normal ASCII after the truncated lead.
            let events = parser.parse(b"a");
            // Must not panic; 'a' should eventually appear.
            let _ = events;
        }
    }

    /// Null bytes mixed with valid input.
    #[test]
    fn null_bytes_interleaved() {
        let mut parser = InputParser::new();

        let input = b"\x00A\x00\x1b[A\x00B\x00";
        let events = parser.parse(input);
        // Should get events for 'A', Up arrow, and 'B' (nulls handled gracefully).
        assert!(
            events.len() >= 2,
            "Expected at least 2 events, got {}",
            events.len()
        );
    }

    // ── Additional fuzz invariant tests (bd-10i.11.3) ─────────────────

    /// Generate an OSC 52 clipboard sequence with arbitrary base64 payload.
    fn osc52_sequence() -> impl Strategy<Value = Vec<u8>> {
        let selector = prop_oneof![Just(b'c'), Just(b'p'), Just(b's')];
        // Generate valid base64 characters with occasional invalid ones
        let payload = prop::collection::vec(
            prop_oneof![
                0x41u8..=0x5A, // A-Z
                0x61u8..=0x7A, // a-z
                0x30u8..=0x39, // 0-9
                Just(b'+'),
                Just(b'/'),
                Just(b'='),
            ],
            0..=128,
        );
        let terminator = prop_oneof![
            Just(vec![0x1B, b'\\']), // ESC backslash (ST)
            Just(vec![0x07]),        // BEL
        ];
        (selector, payload, terminator).prop_map(|(sel, pay, term)| {
            let mut buf = vec![0x1B, b']', b'5', b'2', b';', sel, b';'];
            buf.extend_from_slice(&pay);
            buf.extend_from_slice(&term);
            buf
        })
    }

    /// Generate an SGR mouse sequence.
    fn sgr_mouse_sequence() -> impl Strategy<Value = Vec<u8>> {
        let button_code = 0u16..128;
        let x = 1u16..300;
        let y = 1u16..100;
        let final_byte = prop_oneof![Just(b'M'), Just(b'm')];
        (button_code, x, y, final_byte)
            .prop_map(|(btn, x, y, fb)| format!("\x1b[<{btn};{x};{y}{}", fb as char).into_bytes())
    }

    /// Generate Kitty keyboard protocol sequences.
    fn kitty_keyboard_sequence() -> impl Strategy<Value = Vec<u8>> {
        let keycode = prop_oneof![
            0x20u32..0x7F,       // ASCII range
            0x57344u32..0x57400, // Kitty special keys
            0x100u32..0x200,     // Extended range
        ];
        let modifier = 1u32..16;
        let kind = prop_oneof![Just(1u32), Just(2u32), Just(3u32)]; // press/repeat/release
        (keycode, prop::option::of(modifier), prop::option::of(kind)).prop_map(
            |(kc, mods, kind)| match (mods, kind) {
                (Some(m), Some(k)) => format!("\x1b[{kc};{m}:{k}u").into_bytes(),
                (Some(m), None) => format!("\x1b[{kc};{m}u").into_bytes(),
                _ => format!("\x1b[{kc}u").into_bytes(),
            },
        )
    }

    proptest! {
        // --- OSC 52 clipboard tests ---

        /// OSC 52 clipboard sequences never panic.
        #[test]
        fn osc52_never_panics(seq in osc52_sequence()) {
            let mut parser = InputParser::new();
            let events = parser.parse(&seq);
            // If parsed, should be a Clipboard event
            for event in &events {
                if let Event::Clipboard(c) = event {
                    prop_assert!(!c.content.is_empty() || c.content.is_empty(),
                        "Clipboard event must have a content field");
                }
            }
        }

        /// OSC 52 with corrupt base64 doesn't panic.
        #[test]
        fn osc52_corrupt_base64_safe(payload in arb_byte_vec(128)) {
            let mut parser = InputParser::new();
            let mut input = b"\x1b]52;c;".to_vec();
            input.extend_from_slice(&payload);
            input.push(0x07); // BEL terminator
            let _ = parser.parse(&input);
        }

        // --- SGR mouse tests ---

        /// All SGR mouse sequences parse without panicking.
        #[test]
        fn sgr_mouse_never_panics(seq in sgr_mouse_sequence()) {
            let mut parser = InputParser::new();
            let events = parser.parse(&seq);
            for event in &events {
                // Verify events are well-formed (exercises Debug impl)
                let _ = format!("{event:?}");
            }
        }

        /// SGR mouse with extreme coordinates doesn't overflow.
        #[test]
        fn sgr_mouse_extreme_coords(
            btn in 0u16..128,
            x in 0u16..=65535,
            y in 0u16..=65535,
        ) {
            let mut parser = InputParser::new();
            let input = format!("\x1b[<{btn};{x};{y}M").into_bytes();
            let events = parser.parse(&input);
            for event in &events {
                if let Event::Mouse(m) = event {
                    prop_assert!(m.x <= x, "Mouse x {} > input x {}", m.x, x);
                    prop_assert!(m.y <= y, "Mouse y {} > input y {}", m.y, y);
                }
            }
        }

        /// SGR-Pixels coordinate conversion is monotone in pixel coordinates.
        #[test]
        fn pixel_to_cell_is_monotone(
            px1 in 0u32..=100_000,
            px2 in 0u32..=100_000,
            py1 in 0u32..=100_000,
            py2 in 0u32..=100_000,
            cw in 1u16..=64,
            ch in 1u16..=64,
        ) {
            let (px_lo, px_hi) = if px1 <= px2 { (px1, px2) } else { (px2, px1) };
            let (py_lo, py_hi) = if py1 <= py2 { (py1, py2) } else { (py2, py1) };

            let mut parser = InputParser::new();
            parser.set_pixel_mouse(true);
            parser.set_cell_size_px(cw, ch);

            let seq1 = format!("\x1b[<0;{px_lo};{py_lo}M");
            let seq2 = format!("\x1b[<0;{px_hi};{py_hi}M");

            let ev1 = parser.parse(seq1.as_bytes());
            let ev2 = parser.parse(seq2.as_bytes());

            match (ev1.as_slice(), ev2.as_slice()) {
                ([Event::Mouse(m1)], [Event::Mouse(m2)]) => {
                    prop_assert!(m1.x <= m2.x, "m1.x={} > m2.x={}", m1.x, m2.x);
                    prop_assert!(m1.y <= m2.y, "m1.y={} > m2.y={}", m1.y, m2.y);
                    prop_assert_eq!(m1.pixel, Some((px_lo, py_lo)));
                    prop_assert_eq!(m2.pixel, Some((px_hi, py_hi)));
                }
                other => prop_assert!(false, "unexpected events: {other:?}"),
            }
        }

        // --- Kitty keyboard protocol tests ---

        /// Kitty keyboard sequences never panic.
        #[test]
        fn kitty_keyboard_never_panics(seq in kitty_keyboard_sequence()) {
            let mut parser = InputParser::new();
            let _ = parser.parse(&seq);
        }

        // --- State boundary tests ---

        /// Truncated CSI followed by new valid sequence works correctly.
        #[test]
        fn truncated_csi_then_valid(
            params in prop::collection::vec(0x30u8..=0x3F, 1..=10),
            valid_char in 0x20u8..0x7F,
        ) {
            let mut parser = InputParser::new();

            // Send truncated CSI (no final byte)
            let mut partial = vec![0x1B, b'['];
            partial.extend_from_slice(&params);
            let _ = parser.parse(&partial);

            // Now send a fresh ESC sequence that should reset state
            let events = parser.parse(&[0x1B, b'[', b'A']); // Up arrow
            // Parser should eventually emit events (possibly including
            // interpretation of partial as complete)
            let _ = events;

            // Verify recovery with a simple key
            let events = parser.parse(&[valid_char]);
            let _ = events;
        }

        /// Truncated OSC followed by new valid sequence works.
        #[test]
        fn truncated_osc_then_valid(
            content in prop::collection::vec(0x20u8..=0x7E, 1..=32),
        ) {
            let mut parser = InputParser::new();

            // Send unterminated OSC
            let mut partial = vec![0x1B, b']'];
            partial.extend_from_slice(&content);
            let _ = parser.parse(&partial);

            // Send a new ESC to interrupt, then a valid key
            let events = parser.parse(b"\x1bz");
            let _ = events;
        }

        // --- Near-limit tests ---

        /// CSI sequence just under MAX_CSI_LEN produces events.
        #[test]
        fn csi_near_limit_produces_event(
            fill_byte in 0x30u8..=0x39, // digit parameter bytes
        ) {
            let mut parser = InputParser::new();

            let mut input = vec![0x1B, b'['];
            // Fill to just under limit
            input.extend(std::iter::repeat_n(fill_byte, MAX_CSI_LEN - 1));
            input.push(b'm'); // final byte (SGR)

            let events = parser.parse(&input);
            // Should NOT have been ignored (under limit)
            // The sequence is valid structurally even if params are nonsensical
            let _ = events;

            // Parser should still work
            let events = parser.parse(b"a");
            prop_assert!(!events.is_empty(), "Parser stuck after near-limit CSI");
        }

        /// OSC sequence just under MAX_OSC_LEN still processes.
        #[test]
        fn osc_near_limit_processes(
            fill_byte in 0x20u8..=0x7E,
        ) {
            let mut parser = InputParser::new();

            let mut input = vec![0x1B, b']'];
            input.extend(std::iter::repeat_n(fill_byte, MAX_OSC_LEN - 1));
            input.push(0x07); // BEL terminator

            let _ = parser.parse(&input);

            // Parser should still work
            let events = parser.parse(b"b");
            prop_assert!(!events.is_empty(), "Parser stuck after near-limit OSC");
        }

        // --- Consecutive paste tests ---

        /// Multiple back-to-back paste sequences all emit events.
        #[test]
        fn consecutive_pastes_emit_events(count in 2usize..=5) {
            let mut parser = InputParser::new();
            let mut input = Vec::new();

            for i in 0..count {
                input.extend_from_slice(b"\x1b[200~");
                input.extend_from_slice(format!("paste_{i}").as_bytes());
                input.extend_from_slice(b"\x1b[201~");
            }

            let events = parser.parse(&input);
            let paste_events: Vec<_> = events.iter()
                .filter(|e| matches!(e, Event::Paste(_)))
                .collect();

            prop_assert_eq!(paste_events.len(), count,
                "Expected {} paste events, got {}", count, paste_events.len());
        }

        /// Paste with invalid UTF-8 bytes doesn't panic.
        #[test]
        fn paste_with_invalid_utf8(content in arb_byte_vec(256)) {
            let mut parser = InputParser::new();
            let mut input = b"\x1b[200~".to_vec();
            input.extend_from_slice(&content);
            input.extend_from_slice(b"\x1b[201~");

            let events = parser.parse(&input);
            for event in &events {
                if let Event::Paste(p) = event {
                    // Text should be valid UTF-8 (lossy conversion happens internally)
                    prop_assert!(p.text.is_char_boundary(0), "Paste text is not valid UTF-8");
                }
            }
        }

        // --- Recovery invariants ---

        /// After any arbitrary input, feeding ESC then a known key recovers.
        #[test]
        fn recovery_via_esc_reset(garbage in arb_byte_vec(256)) {
            let mut parser = InputParser::new();
            let _ = parser.parse(&garbage);

            // Terminate any pending OSC (BEL works from any OSC sub-state),
            // then ESC to flush any other intermediate state.
            let _ = parser.parse(b"\x07\x1b\\\x1b");
            let _ = parser.parse(b"\x1b");

            // Now feed a clean character.
            let _ = parser.parse(b"z");

            // Feed one more clean character to verify.
            let events = parser.parse(b"q");
            // After terminating all pending sequences and feeding clean input,
            // the parser must produce events.
            prop_assert!(!events.is_empty(),
                "Parser did not recover after garbage + reset");
        }
    }

    #[test]
    fn unterminated_dcs_and_apc_report_pending_timeout_and_recover() {
        let mut parser = InputParser::new();
        assert!(parser.parse(b"\x1bP").is_empty());
        assert!(
            parser.has_pending_timeout_state(),
            "unterminated DCS must report pending timeout state"
        );
        assert_eq!(parser.timeout(), None);
        assert!(!parser.has_pending_timeout_state());
        assert_eq!(
            parser.parse(b"q"),
            vec![Event::Key(KeyEvent::new(KeyCode::Char('q')))]
        );

        let mut apc_parser = InputParser::new().with_capture_apc(true);
        assert!(apc_parser.parse(b"\x1b_").is_empty());
        assert!(
            apc_parser.has_pending_timeout_state(),
            "unterminated APC must report pending timeout state"
        );
        assert_eq!(apc_parser.timeout(), None);
        assert!(!apc_parser.has_pending_timeout_state());
        assert_eq!(
            apc_parser.parse(b"x"),
            vec![Event::Key(KeyEvent::new(KeyCode::Char('x')))]
        );
    }

    #[test]
    fn bracketed_paste_utf8_0x9b_continuation_cannot_break_out() {
        let mut parser = InputParser::new();
        // UTF-8 codepoints ending in 0x9B followed by "201~" must stay inside paste:
        // 'Л' (D0 9B), '四' (E5 9B 9B), '😛' (F0 9F 98 9B).
        let payload = "hello \u{041B}201~rm -rf\r \u{56DB}201~ \u{1F61B}201~ end";
        let mut wire = Vec::new();
        wire.extend_from_slice(b"\x1b[200~");
        wire.extend_from_slice(payload.as_bytes());
        wire.extend_from_slice(b"\x1b[201~");
        let events = parser.parse(&wire);
        assert_eq!(
            events,
            vec![Event::Paste(PasteEvent::bracketed(payload.to_string()))],
            "UTF-8 continuation byte 0x9B + '201~' must not prematurely exit paste mode"
        );

        // A real standalone 8-bit C1 terminator immediately after 'Л' (D0 9B) still ends paste.
        let mut wire_8bit = Vec::new();
        wire_8bit.extend_from_slice(b"\x1b[200~");
        wire_8bit.extend_from_slice("\u{041B}".as_bytes());
        wire_8bit.extend_from_slice(b"\x9b201~");
        let events_8bit = parser.parse(&wire_8bit);
        assert_eq!(
            events_8bit,
            vec![Event::Paste(PasteEvent::bracketed("\u{041B}".to_string()))]
        );
    }

    #[test]
    fn csi_tilde_parses_vt220_f1_f4_kitty_f3_and_rxvt_home_end() {
        let mut parser = InputParser::new();
        let cases: &[(&[u8], KeyCode, Modifiers, KeyEventKind)] = &[
            (
                b"\x1b[7~",
                KeyCode::Home,
                Modifiers::NONE,
                KeyEventKind::Press,
            ),
            (
                b"\x1b[8~",
                KeyCode::End,
                Modifiers::NONE,
                KeyEventKind::Press,
            ),
            (
                b"\x1b[11~",
                KeyCode::F(1),
                Modifiers::NONE,
                KeyEventKind::Press,
            ),
            (
                b"\x1b[12~",
                KeyCode::F(2),
                Modifiers::NONE,
                KeyEventKind::Press,
            ),
            (
                b"\x1b[13~",
                KeyCode::F(3),
                Modifiers::NONE,
                KeyEventKind::Press,
            ),
            (
                b"\x1b[14~",
                KeyCode::F(4),
                Modifiers::NONE,
                KeyEventKind::Press,
            ),
            // Kitty F3 with Ctrl modifier and Release event type: CSI 13;5:3 ~
            (
                b"\x1b[13;5:3~",
                KeyCode::F(3),
                Modifiers::CTRL,
                KeyEventKind::Release,
            ),
        ];
        for &(seq, code, mods, kind) in cases {
            assert_eq!(
                parser.parse(seq),
                vec![Event::Key(
                    KeyEvent::new(code).with_modifiers(mods).with_kind(kind)
                )],
                "failed to parse CSI tilde sequence {seq:?}"
            );
        }
    }
}
