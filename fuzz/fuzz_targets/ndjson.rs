#![no_main]

use libfuzzer_sys::fuzz_target;
use ollama_router::NdjsonParser;

// The first byte picks the chunk size, so line breaks fall across `push` calls.
fuzz_target!(|data: &[u8]| {
    let Some((&first, rest)) = data.split_first() else {
        return;
    };
    let mut parser = NdjsonParser::with_max_line(4096);
    for chunk in rest.chunks(usize::from(first) + 1) {
        if parser.push(chunk).is_err() {
            return;
        }
    }
    let _ = parser.finish();
});
