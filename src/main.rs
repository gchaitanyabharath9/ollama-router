#![forbid(unsafe_code)]

use ollama_router::{Client, Error, Message, RetryPolicy, RouterConfig, DEFAULT_BASE_URL};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str = "\
usage:
  ollama-router route <task> <prompt> [--config FILE] [--local-only]
  ollama-router run   <task> <prompt> [--config FILE] [--base-url URL]
                                           [--connect-timeout-secs N] [--timeout-secs N]
                                           [--chat] [--system TEXT] [--stream]
                                           [--retries N] [--no-model-check] [--local-only]

route  prints the routing decision as JSON (no network).
run    routes, checks {base-url}/api/tags and keeps the first installed model of
       the rule's chain, then calls /api/generate (or /api/chat with --chat)
       and prints the response.

--config FILE        JSON rules file (default: built-in rules)
--base-url URL       plain http:// URL of the Ollama server (default: http://127.0.0.1:11434)
--chat               use /api/chat with the prompt as a user message
--system TEXT        add a system message (implies --chat)
--stream             stream the answer (NDJSON) and print it as it arrives
--retries N          retries on connection refused, 0-10 (default 2; backoff 250 ms doubling)
--no-model-check     skip /api/tags and call the primary model directly
--local-only         leave remote :cloud models out of the chain

exit status: 0 ok, 1 runtime error, 2 usage or config error";

struct Args {
    command: String,
    task: String,
    prompt: String,
    config: Option<PathBuf>,
    base_url: String,
    connect_timeout: Duration,
    read_timeout: Duration,
    chat: bool,
    system: Option<String>,
    stream: bool,
    retries: u32,
    model_check: bool,
    local_only: bool,
}

fn parse_secs(flag: &str, v: &str) -> Result<Duration, String> {
    match v.parse::<u64>() {
        Ok(n) if n > 0 => Ok(Duration::from_secs(n)),
        _ => Err(format!("{flag} needs a positive whole number of seconds")),
    }
}

fn parse_args(raw: Vec<String>) -> Result<Args, String> {
    let mut positional = Vec::new();
    let mut config = None;
    let mut base_url = DEFAULT_BASE_URL.to_string();
    let mut connect_timeout = ollama_router::client::DEFAULT_CONNECT_TIMEOUT;
    let mut read_timeout = ollama_router::client::DEFAULT_READ_TIMEOUT;
    let mut chat = false;
    let mut system = None;
    let mut stream = false;
    let mut retries = 2;
    let mut model_check = true;
    let mut local_only = false;
    let mut it = raw.into_iter();
    while let Some(a) = it.next() {
        let mut value = |flag: &str| it.next().ok_or_else(|| format!("{flag} needs a value"));
        match a.as_str() {
            "--config" => config = Some(PathBuf::from(value("--config")?)),
            "--base-url" => base_url = value("--base-url")?,
            "--connect-timeout-secs" => {
                connect_timeout = parse_secs(&a, &value(&a)?)?;
            }
            "--timeout-secs" => read_timeout = parse_secs(&a, &value(&a)?)?,
            "--chat" => chat = true,
            "--system" => {
                system = Some(value("--system")?);
                chat = true;
            }
            "--stream" => stream = true,
            "--no-model-check" => model_check = false,
            "--local-only" => local_only = true,
            "--retries" => {
                retries = match value("--retries")?.parse::<u32>() {
                    Ok(n) if n <= ollama_router::client::MAX_RETRIES => n,
                    _ => return Err("--retries needs a whole number from 0 to 10".to_string()),
                }
            }
            "--" => positional.extend(it.by_ref()),
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            _ => positional.push(a),
        }
    }
    let [command, task, prompt]: [String; 3] = positional
        .try_into()
        .map_err(|_| "expected: <route|run> <task> <prompt>".to_string())?;
    if command != "route" && command != "run" {
        return Err(format!("unknown command {command:?}"));
    }
    Ok(Args {
        command,
        task,
        prompt,
        config,
        base_url,
        connect_timeout,
        read_timeout,
        chat,
        system,
        stream,
        retries,
        model_check,
        local_only,
    })
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.is_empty() || raw.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return if raw.is_empty() {
            ExitCode::from(2)
        } else {
            ExitCode::SUCCESS
        };
    }
    let args = match parse_args(raw) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let (config, options) = match &args.config {
        Some(p) => match RouterConfig::load_with_options(p) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("error: {}: {e}", p.display());
                return ExitCode::from(2);
            }
        },
        None => (RouterConfig::default(), Default::default()),
    };
    let mut decision = config.route(&args.task, &args.prompt);
    if args.local_only {
        let local = decision.without_cloud_models();
        for m in &decision.candidates {
            if !local.as_ref().is_some_and(|d| d.candidates.contains(m)) {
                eprintln!("local-only: leaving out remote model {m}");
            }
        }
        decision = match local {
            Some(d) => d,
            None => {
                eprintln!("error: local-only: no local model in the chain");
                return ExitCode::FAILURE;
            }
        };
    }
    if args.command == "route" {
        match serde_json::to_string_pretty(&decision) {
            Ok(json) => println!("{json}"),
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        }
        return ExitCode::SUCCESS;
    }
    let client = match Client::new(&args.base_url) {
        Ok(c) => c
            .with_options(options.for_decision(&decision))
            .with_timeouts(args.connect_timeout, args.read_timeout)
            .with_retry(RetryPolicy::new(
                args.retries,
                Duration::from_millis(250),
                Duration::from_secs(2),
            )),
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    match run(&client, &args, decision) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(client: &Client, args: &Args, decision: ollama_router::Decision) -> Result<(), Error> {
    let decision = if args.model_check {
        let picked = client.select_installed(&decision)?;
        if picked.model != decision.model {
            eprintln!(
                "model {} is not installed; falling back to {}",
                decision.model, picked.model
            );
        }
        picked
    } else {
        decision
    };
    eprintln!(
        "routing task {:?} ({} bytes) to {} (max_tokens {})",
        decision.task, decision.prompt_bytes, decision.model, decision.max_tokens
    );
    let print_token = |t: &str| {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(t.as_bytes());
        let _ = out.flush();
    };
    if args.chat {
        let mut messages = Vec::new();
        if let Some(sys) = &args.system {
            messages.push(Message::system(sys));
        }
        messages.push(Message::user(&args.prompt));
        if args.stream {
            client.chat_stream(&decision, &messages, print_token)?;
            println!();
        } else {
            println!("{}", client.chat(&decision, &messages)?.content);
        }
    } else if args.stream {
        client.generate_stream(&decision, &args.prompt, print_token)?;
        println!();
    } else {
        println!("{}", client.generate(&decision, &args.prompt)?);
    }
    Ok(())
}
