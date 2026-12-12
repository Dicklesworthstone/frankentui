#![no_main]

use ftui_web::input_parser::parse_encoded_input_to_event;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(json) = std::str::from_utf8(data) else {
        return;
    };
    if json.len() > 4096 {
        return;
    }

    let _ = parse_encoded_input_to_event(json);
});
