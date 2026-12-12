#![no_main]

use ftui_text::markup::{MarkupParser, parse_markup};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };
    if input.len() > 4096 {
        return;
    }

    let _ = parse_markup(input);

    let mut parser = MarkupParser::new();
    let _ = parser.parse(input);
});
