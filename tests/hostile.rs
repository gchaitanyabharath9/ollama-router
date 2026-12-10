//! Deterministic pseudo-random hostile inputs (fixed-seed xorshift, no extra
//! crates). Each entry point gets 10,000 random or mutated inputs; the tests
//! assert no panic plus the key invariants. The HTTP response parser has its
//! own 10,000-case test in `src/client.rs`.

use ollama_rust_router::{model_names_match, BaseUrl, NdjsonParser, RouterConfig};

const CASES: usize = 10_000;

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn bytes(&mut self, max: usize) -> Vec<u8> {
        let len = self.below(max + 1);
        (0..len).map(|_| self.next() as u8).collect()
    }
    /// Mutate `seed` with 1-6 byte edits, biased towards `alphabet`.
    fn mutate(&mut self, seed: &[u8], alphabet: &[u8]) -> Vec<u8> {
        let mut v = seed.to_vec();
        for _ in 0..1 + self.below(6) {
            let pos = self.below(v.len() + 1);
            let byte = if self.next() & 1 == 0 {
                alphabet[self.below(alphabet.len())]
            } else {
                self.next() as u8
            };
            match self.below(3) {
                0 if pos < v.len() => v[pos] = byte,
                1 if pos < v.len() => {
                    v.remove(pos);
                }
                _ => v.insert(pos, byte),
            }
        }
        v
    }
}

const CONFIG_SEED: &str = r#"{"rules":[
 {"task":"classify","max_prompt_bytes":20,"model":"a:1b","max_tokens":5},
 {"task":"code","max_prompt_bytes":200,"models":["b:7b","c:1b"],"max_tokens":9}],
 "fallback":{"model":"fb","max_tokens":3}}"#;

#[test]
fn config_parse_and_route_never_panic() {
    let mut rng = XorShift(0x2545_f491_4f6c_dd1d);
    let alphabet = "{}[]:,\"0123456789-modelstaskmax_ é".as_bytes();
    let mut accepted = 0;
    for i in 0..CASES {
        let raw = if i % 5 == 0 {
            rng.bytes(300)
        } else {
            rng.mutate(CONFIG_SEED.as_bytes(), alphabet)
        };
        let text = String::from_utf8_lossy(&raw);
        let Ok(cfg) = RouterConfig::from_json(&text) else {
            continue;
        };
        accepted += 1;
        cfg.validate()
            .expect("from_json returns only valid configs");
        let task = ["classify", "code", "", "x"][rng.below(4)];
        let prompt = String::from_utf8_lossy(&rng.bytes(300)).into_owned();
        let d = cfg.route(task, &prompt);
        assert_eq!(d.prompt_bytes, prompt.len());
        assert!(!d.candidates.is_empty());
        assert_eq!(d.model, d.candidates[0]);
        match d.matched_rule {
            Some(i) => {
                let r = &cfg.rules[i];
                assert_eq!(r.task, task);
                assert!(prompt.len() <= r.max_prompt_bytes);
                assert_eq!(d.candidates, r.models);
                assert_eq!(d.max_tokens, r.max_tokens);
            }
            None => assert_eq!(d.model, cfg.fallback.model),
        }
        // Serialising and loading again gives the same config.
        let again = RouterConfig::from_json(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(again, cfg);
    }
    assert!(accepted > 0, "mutation never produced a valid config");
}

#[test]
fn base_url_parse_never_panics() {
    let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
    let seeds: [&[u8]; 3] = [
        b"http://127.0.0.1:11434",
        b"http://[::1]:8080/",
        b"http://localhost",
    ];
    let alphabet = b":/[]@?#%. 0123456789httpsHTTP";
    for i in 0..CASES {
        let raw = if i % 5 == 0 {
            rng.bytes(40)
        } else {
            rng.mutate(seeds[i % seeds.len()], alphabet)
        };
        let text = String::from_utf8_lossy(&raw);
        if let Ok(u) = BaseUrl::parse(&text) {
            assert!(text.to_ascii_lowercase().starts_with("http://"), "{text:?}");
            assert_ne!(u.port, 0);
            assert!(!u.host.is_empty());
            assert!(!u
                .authority
                .contains(|c: char| c.is_whitespace() || "/?#@".contains(c)));
        }
    }
}

#[test]
fn ndjson_parser_is_split_invariant_and_never_panics() {
    let mut rng = XorShift(0xdead_beef_cafe_f00d);
    let seed = "{\"response\":\"caf\u{e9} \u{6f22}\",\"done\":false}\r\n\n{\"done\":true,\"n\":[1,2.5,null]}\n";
    let alphabet = b"{}[]\":,\n\r tfn0123456789\\";
    for i in 0..CASES {
        let raw = if i % 5 == 0 {
            rng.bytes(120)
        } else if i % 5 == 1 {
            seed.as_bytes().to_vec()
        } else {
            rng.mutate(seed.as_bytes(), alphabet)
        };
        // Whole input at once.
        let mut whole = NdjsonParser::with_max_line(64);
        let whole_result = whole.push(&raw).and_then(|mut v| {
            v.extend(whole.finish()?);
            Ok(v)
        });
        // Same input in random pieces.
        let mut split = NdjsonParser::with_max_line(64);
        let mut got = Vec::new();
        let mut err = None;
        let mut rest = raw.as_slice();
        while !rest.is_empty() {
            let (a, b) = rest.split_at(1 + rng.below(rest.len()));
            match split.push(a) {
                Ok(v) => got.extend(v),
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
            rest = b;
        }
        let split_result = match err {
            Some(e) => Err(e),
            None => split.finish().map(|last| {
                got.extend(last);
                got
            }),
        };
        match (&whole_result, &split_result) {
            (Ok(a), Ok(b)) => assert_eq!(a, b, "input {:?}", String::from_utf8_lossy(&raw)),
            // A too-long tail can be noticed earlier when fed in pieces, so
            // only success/failure must agree.
            (Err(_), Err(_)) => {}
            _ => panic!(
                "whole {whole_result:?} vs split {split_result:?} for {:?}",
                String::from_utf8_lossy(&raw)
            ),
        }
    }
}

#[test]
fn model_name_matching_never_panics_and_is_symmetric() {
    let mut rng = XorShift(0x1234_5678_9abc_def1);
    let alphabet = b":/. abc123latest";
    for _ in 0..CASES {
        let a = String::from_utf8_lossy(&rng.mutate(b"llama3.2:latest", alphabet)).into_owned();
        let b = String::from_utf8_lossy(&rng.mutate(b"llama3.2", alphabet)).into_owned();
        assert!(model_names_match(&a, &a));
        assert_eq!(model_names_match(&a, &b), model_names_match(&b, &a));
    }
}
