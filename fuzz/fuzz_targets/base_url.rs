#![no_main]

use libfuzzer_sys::fuzz_target;
use ollama_router::BaseUrl;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = BaseUrl::parse(s);
    }
});
