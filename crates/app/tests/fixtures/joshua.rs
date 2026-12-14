//! Standalone Rust digital twin of `joshua`, compiled into the isolated test
//! profile rather than shipped. Mirrors `--version`, legacy `--model`,
//! multi-instance `--model-dir`, `JOSHUA_API_KEY` enforcement, `/status`,
//! `/v1/models`, `/v1/models/load`, `/v1/models/unload`, and
//! `/v1/chat/completions` (streaming SSE and JSON) with zero hardcoded models.
#![forbid(unsafe_code)]
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

fn collect_ggufs(current: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > 2 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_ggufs(&path, depth + 1, out);
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
            && let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned())
        {
            out.push(stem);
        }
    }
}

fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Extract a simple `"key":"value"` JSON string field from a small request body.
fn json_string_field(body: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let start = body.find(&needle)? + needle.len();
    let rest = body[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(escaped) = chars.next() {
                out.push(escaped);
            }
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

/// Extract a simple `"key":123` JSON number field from a small request body.
fn json_u64_field(body: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\"");
    let start = body.find(&needle)? + needle.len();
    let rest = body[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn authorized(headers: &[(String, String)], expected: &str) -> bool {
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("authorization") {
            let trimmed = value.trim();
            if trimmed.len() >= 7
                && trimmed[..7].eq_ignore_ascii_case("bearer ")
                && trimmed[7..].trim() == expected
            {
                return true;
            }
        } else if name.eq_ignore_ascii_case("x-api-key") && value.trim() == expected {
            return true;
        }
    }
    false
}

fn main() -> std::io::Result<()> {
    let args: Vec<_> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--version") {
        println!("joshua 0.1.0-twin");
        return Ok(());
    }
    assert_eq!(args.get(1).map(String::as_str), Some("serve"));
    let option = |flag| {
        args.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str())
    };
    let addr = option("--addr").expect("required Joshua --addr");
    let model_dir = option("--model-dir").map(PathBuf::from);
    let legacy_model = option("--model").map(PathBuf::from);
    if let Some(file) = &legacy_model {
        assert!(file.is_file(), "legacy --model file must exist");
    }
    if let Some(dir) = &model_dir {
        assert!(dir.is_dir(), "--model-dir directory must exist");
    }
    assert!(
        legacy_model.is_some() || model_dir.is_some(),
        "either --model or --model-dir is required"
    );

    // Match real `joshua serve`: clap reads JOSHUA_API_KEY from the process env.
    let required_key = std::env::var("JOSHUA_API_KEY")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());

    let listener = TcpListener::bind(addr)?;
    listener.set_nonblocking(true)?;
    let lifetime = std::env::var_os("A206_SMOKE_LIFETIME").expect("test lifetime marker");
    let reply_text = std::env::var("A206_TWIN_REPLY").ok();

    // Generate all model facts inside the independent API process.
    let seed = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let legacy_id = format!("{}-{seed}", std::process::id());
    let context = option("--n-ctx")
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or_else(|| (seed % 100_000) as u64 + 1024);
    let max_context = context * 4;
    let mut loaded: BTreeMap<String, u64> = BTreeMap::new();
    if legacy_model.is_some() {
        loaded.insert(legacy_id.clone(), context);
    }

    while Path::new(&lifetime).exists() {
        let (mut stream, _) = match listener.accept() {
            Ok(connection) => connection,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            Err(error) => return Err(error),
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;

        let mut reader = BufReader::new(stream.try_clone()?);
        let mut request_line = String::new();
        if (&mut reader).take(8193).read_line(&mut request_line)? == 0 {
            continue;
        }
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let path = parts.next().unwrap_or("");

        let mut headers = Vec::new();
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            let n = (&mut reader).take(8193).read_line(&mut line)?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let k = k.trim().to_owned();
                let v = v.trim().to_owned();
                if k.eq_ignore_ascii_case("content-length") {
                    content_length = v.parse().unwrap_or(0).min(1024 * 1024);
                }
                headers.push((k, v));
            }
        }
        let mut body_bytes = vec![0u8; content_length];
        if content_length > 0 {
            let _read = reader.read_exact(&mut body_bytes);
        }
        let body_text = String::from_utf8_lossy(&body_bytes);

        if path.starts_with("/v1")
            && let Some(expected) = required_key.as_deref()
            && !authorized(&headers, expected)
        {
            let err = "{\"error\":{\"message\":\"unauthorized\"}}";
            let _result = write!(
                stream,
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{err}",
                err.len()
            );
            continue;
        }

        let available = || -> Vec<String> {
            if let Some(dir) = &model_dir {
                let mut found = Vec::new();
                collect_ggufs(dir, 0, &mut found);
                found.sort();
                found.dedup();
                found
            } else {
                vec![legacy_id.clone()]
            }
        };

        if method == "GET" && path == "/v1/models" {
            let items: Vec<String> = available()
                .into_iter()
                .map(|id| {
                    let is_loaded = loaded.contains_key(&id);
                    let active = loaded.get(&id).copied().unwrap_or(context);
                    format!(
                        "{{\"id\":\"{}\",\"object\":\"model\",\"owned_by\":\"joshua\",\"context_length\":{active},\"max_context_length\":{max_context},\"max_output_tokens\":2048,\"joshua\":{{\"loaded\":{is_loaded}}}}}",
                        json_escape(&id)
                    )
                })
                .collect();
            let body = format!("{{\"object\":\"list\",\"data\":[{}]}}", items.join(","));
            let _result = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        } else if method == "GET" && path == "/status" {
            let items: Vec<String> = loaded
                .iter()
                .map(|(id, n_ctx)| {
                    format!(
                        "{{\"id\":\"{}\",\"n_ctx\":{n_ctx},\"backend\":\"cpu\",\"in_flight\":0,\"max_concurrency\":4}}",
                        json_escape(id)
                    )
                })
                .collect();
            let body = format!(
                "{{\"version\":\"0.1.0-twin\",\"models\":[{}]}}",
                items.join(",")
            );
            let _result = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        } else if method == "POST" && path == "/v1/models/load" {
            let requested = json_string_field(&body_text, "model").unwrap_or_default();
            let all = available();
            let matched = all.iter().find(|id| {
                *id == &requested
                    || Path::new(&requested)
                        .file_stem()
                        .is_some_and(|stem| stem.to_string_lossy() == id.as_str())
            });
            let (status, body) = if let Some(id) = matched {
                let requested_ctx = json_u64_field(&body_text, "n_ctx")
                    .filter(|value| *value > 0)
                    .unwrap_or(context);
                loaded.insert(id.clone(), requested_ctx);
                (
                    "200 OK",
                    format!(
                        "{{\"id\":\"{}\",\"loaded\":true,\"context_length\":{requested_ctx}}}",
                        json_escape(id)
                    ),
                )
            } else {
                (
                    "404 Not Found",
                    "{\"error\":{\"message\":\"model not found\"}}".into(),
                )
            };
            let _result = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        } else if method == "POST" && path == "/v1/models/unload" {
            let requested = json_string_field(&body_text, "id").unwrap_or_default();
            loaded.remove(&requested);
            let body = format!(
                "{{\"id\":\"{}\",\"loaded\":false}}",
                json_escape(&requested)
            );
            let _result = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        } else if method == "POST" && path == "/v1/chat/completions" {
            let requested = json_string_field(&body_text, "model").unwrap_or_default();
            let all = available();
            if !all.iter().any(|id| id == &requested) {
                let err = "{\"error\":{\"message\":\"unknown model\"}}";
                let _result = write!(
                    stream,
                    "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{err}",
                    err.len()
                );
                continue;
            }
            loaded.entry(requested.clone()).or_insert(context);
            let content = reply_text
                .clone()
                .unwrap_or_else(|| format!("twin-reply-{seed}"));
            let is_stream =
                body_text.contains("\"stream\":true") || body_text.contains("\"stream\": true");
            if is_stream {
                let chunk = format!(
                    "data: {{\"id\":\"chatcmpl-twin\",\"object\":\"chat.completion.chunk\",\"model\":\"{}\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":\"{}\"}},\"finish_reason\":null}}]}}\n\ndata: {{\"id\":\"chatcmpl-twin\",\"object\":\"chat.completion.chunk\",\"model\":\"{}\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":12,\"completion_tokens\":5,\"total_tokens\":17}}}}\n\ndata: [DONE]\n\n",
                    json_escape(&requested),
                    json_escape(&content),
                    json_escape(&requested),
                );
                let _result = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{chunk}",
                    chunk.len()
                );
            } else {
                let body = format!(
                    "{{\"id\":\"chatcmpl-twin\",\"object\":\"chat.completion\",\"model\":\"{}\",\"choices\":[{{\"index\":0,\"message\":{{\"role\":\"assistant\",\"content\":\"{}\"}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":12,\"completion_tokens\":5,\"total_tokens\":17}}}}",
                    json_escape(&requested),
                    json_escape(&content),
                );
                let _result = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        } else {
            let body = "{}";
            let _result = write!(
                stream,
                "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    }
    Ok(())
}
