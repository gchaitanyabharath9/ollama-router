#![no_main]

use libfuzzer_sys::fuzz_target;
use ollama_router::RouterConfig;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = RouterConfig::from_json(s);
        if let Ok((config, options)) = RouterConfig::from_json_with_options(s) {
            let decision = config.route("classify", s);
            let _ = options.for_decision(&decision);
            let _ = decision.without_cloud_models();
        }
    }
});
