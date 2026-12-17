//! The runner with fake `claude` and `codex` scripts standing in for the CLIs.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use hydrai::runner::{router, RunnerConfig};
use serde_json::{json, Value};

const TOKEN: &str = "runner-token-for-tests-0123456789";

fn script(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

async fn start() -> (String, PathBuf) {
    let dir = std::env::temp_dir().join(format!("hydrai-runner-test-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    // Fake Claude Code: reads the prompt, prints stream-json like `claude -p --output-format stream-json`.
    let claude = script(
        &dir,
        "claude",
        r#"if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  echo "Opening browser to sign in..."
  printf 'If the browser did not open, visit:\n\033]8;;https://claude.ai/oauth/authorize?state=t1\033\\https://claude.ai/oauth/authorize?state=t1\033]8;;\033\\\n'
  printf 'Paste code here if prompted > '
  read -r code
  code=$(printf '%s' "$code" | tr -d '\r')
  if [ "$code" = "good-code" ]; then echo "Login successful."; exit 0; fi
  echo "Invalid code"; exit 1
fi
prompt=$(cat)
if [ "$prompt" = "fail" ]; then echo '{"type":"result","is_error":true,"result":"usage limit reached"}'; exit 1; fi
echo '{"type":"system","subtype":"init"}'
echo '{"type":"stream_event","event":{"type":"message_start","message":{"id":"m1","usage":{"input_tokens":7,"output_tokens":0}}}}'
echo '{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"echo: "}}}'
printf '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"%s"}}}\n' "$prompt"
echo '{"type":"stream_event","event":{"type":"content_block_stop","index":0}}'
echo '{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}}'
echo '{"type":"stream_event","event":{"type":"message_stop"}}'
printf '{"type":"result","is_error":false,"result":"echo: %s","usage":{"input_tokens":7,"output_tokens":3}}\n' "$prompt""#,
    );
    // Fake Codex: writes its answer to the -o file.
    let codex = script(
        &dir,
        "codex",
        r##"out=""; while [ $# -gt 0 ]; do if [ "$1" = "-o" ]; then out="$2"; shift; fi; shift; done
prompt=$(cat)
case "$prompt" in
  *"Tool result (get_weather)"*) printf 'It is 20 degrees in Baku.' > "$out" ;;
  *"Available tools:"*) printf '{"tool_calls": [{"name": "get_weather", "arguments": {"city": "Baku"}}]}' > "$out" ;;
  *) printf 'codex says %s' "$prompt" > "$out" ;;
esac"##,
    );
    let cfg = RunnerConfig {
        token: TOKEN.into(),
        bind: "127.0.0.1".into(),
        port: 0,
        max_parallel: 2,
        timeout: Duration::from_secs(20),
        claude: claude.display().to_string(),
        codex: codex.display().to_string(),
        gemini: dir.join("missing-gemini").display().to_string(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router(cfg)).await.unwrap() });
    (format!("http://{addr}"), dir)
}

async fn post(base: &str, token: &str, body: Value) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn needs_the_runner_token() {
    let (base, _) = start().await;
    let r = post(
        &base,
        "wrong",
        json!({"model": "claude", "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn lists_only_installed_clis() {
    let (base, _) = start().await;
    let v: Value = reqwest::Client::new()
        .get(format!("{base}/v1/models"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = v["data"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"claude") && ids.contains(&"codex"));
    assert!(!ids.iter().any(|i| i.starts_with("gemini")));
}

#[tokio::test]
async fn claude_answers_in_openai_format() {
    let (base, _) = start().await;
    let r = post(
        &base,
        TOKEN,
        json!({"model": "claude", "messages": [{"role": "user", "content": "hello"}]}),
    )
    .await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], "echo: hello");
    assert_eq!(v["usage"]["prompt_tokens"], 7);
    assert_eq!(v["usage"]["completion_tokens"], 3);
}

#[tokio::test]
async fn claude_streams_live_chunks_with_usage() {
    let (base, _) = start().await;
    let r = post(
        &base,
        TOKEN,
        json!({"model": "claude:haiku", "stream": true, "stream_options": {"include_usage": true}, "messages": [{"role": "user", "content": "hey"}]}),
    )
    .await;
    assert_eq!(r.status(), 200);
    let text = r.text().await.unwrap();
    let mut out = String::new();
    let mut usage = Value::Null;
    for line in text.lines().filter_map(|l| l.strip_prefix("data: ")) {
        if line == "[DONE]" {
            continue;
        }
        let v: Value = serde_json::from_str(line).unwrap();
        if let Some(t) = v["choices"][0]["delta"]["content"].as_str() {
            out.push_str(t);
        }
        if !v["usage"].is_null() {
            usage = v["usage"].clone();
        }
    }
    assert_eq!(out, "echo: hey");
    assert_eq!(usage["completion_tokens"], 3);
    assert!(text.trim_end().ends_with("data: [DONE]"));
}

#[tokio::test]
async fn a_claude_error_becomes_a_502() {
    let (base, _) = start().await;
    let r = post(
        &base,
        TOKEN,
        json!({"model": "claude", "messages": [{"role": "user", "content": "fail"}]}),
    )
    .await;
    assert_eq!(r.status(), 502);
    let v: Value = r.json().await.unwrap();
    assert!(v["error"]["message"].as_str().unwrap().contains("usage limit"));
}

#[tokio::test]
async fn codex_answers_and_can_stream() {
    let (base, _) = start().await;
    let v: Value = post(
        &base,
        TOKEN,
        json!({"model": "codex", "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], "codex says hi");
    let text = post(
        &base,
        TOKEN,
        json!({"model": "codex", "stream": true, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await
    .text()
    .await
    .unwrap();
    assert!(text.contains("codex says") && text.contains("[DONE]"));
}

#[tokio::test]
async fn unknown_or_missing_cli_is_refused() {
    let (base, _) = start().await;
    assert_eq!(
        post(
            &base,
            TOKEN,
            json!({"model": "gpt-4", "messages": [{"role": "user", "content": "x"}]})
        )
        .await
        .status(),
        404
    );
    assert_eq!(
        post(
            &base,
            TOKEN,
            json!({"model": "gemini", "messages": [{"role": "user", "content": "x"}]})
        )
        .await
        .status(),
        502
    );
}

#[tokio::test]
async fn a_stream_that_fails_at_once_is_a_502_so_hydrai_can_fall_back() {
    let (base, _) = start().await;
    let r = post(
        &base,
        TOKEN,
        json!({"model": "claude", "stream": true, "messages": [{"role": "user", "content": "fail"}]}),
    )
    .await;
    assert_eq!(r.status(), 502);
}

#[tokio::test]
async fn app_tools_work_through_the_runner() {
    let (base, _) = start().await;
    let tools = json!([{"type": "function", "function": {"name": "get_weather", "description": "Weather for a city",
        "parameters": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}}]);
    // Step 1: the model asks for the tool.
    let r = post(
        &base,
        TOKEN,
        json!({"model": "codex", "tools": tools,
        "messages": [{"role": "user", "content": "Weather in Baku?"}]}),
    )
    .await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    let call = &v["choices"][0]["message"]["tool_calls"][0];
    assert_eq!(v["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(call["function"]["name"], "get_weather");
    assert_eq!(call["function"]["arguments"], r#"{"city":"Baku"}"#);
    // Step 2: the app sends the result back; the model answers in text.
    let id = call["id"].as_str().unwrap();
    let r = post(
        &base,
        TOKEN,
        json!({"model": "codex", "tools": tools, "messages": [
        {"role": "user", "content": "Weather in Baku?"},
        {"role": "assistant", "content": null, "tool_calls": [call]},
        {"role": "tool", "tool_call_id": id, "content": "20C, sunny"}]}),
    )
    .await;
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], "It is 20 degrees in Baku.");
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
    // Streaming callers get the tool call as chunks.
    let t = post(
        &base,
        TOKEN,
        json!({"model": "codex", "tools": tools, "stream": true,
        "messages": [{"role": "user", "content": "Weather in Baku?"}]}),
    )
    .await
    .text()
    .await
    .unwrap();
    assert!(
        t.contains("get_weather") && t.contains("tool_calls") && t.trim_end().ends_with("[DONE]"),
        "{t}"
    );
}

#[tokio::test]
async fn status_says_which_clis_are_installed_without_the_token_it_says_nothing() {
    let (base, _dir) = start().await;
    let c = reqwest::Client::new();
    assert_eq!(c.get(format!("{base}/status")).send().await.unwrap().status(), 401);
    let v: Value = c
        .get(format!("{base}/status"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let clis = v["clis"].as_array().unwrap();
    let names: Vec<(&str, bool)> = clis
        .iter()
        .map(|c| (c["name"].as_str().unwrap(), c["installed"].as_bool().unwrap()))
        .collect();
    assert_eq!(names, vec![("claude", true), ("codex", true), ("gemini", false)]);
    assert!(clis.iter().all(|c| c["signed_in"].is_boolean()));
}

#[tokio::test]
async fn claude_signs_in_from_the_dashboard() {
    let (base, _dir) = start().await;
    let c = reqwest::Client::new();
    assert_eq!(c.post(format!("{base}/login/claude")).send().await.unwrap().status(), 401);
    let v: Value = c
        .post(format!("{base}/login/claude"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["url"], "https://claude.ai/oauth/authorize?state=t1", "{v}");
    assert_eq!(v["paste_code"], true);
    // A wrong code fails clearly; the sign-in has to start again after that.
    let v: Value = c
        .post(format!("{base}/login/claude/code"))
        .bearer_auth(TOKEN)
        .json(&json!({"code": "nope"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v["error"]["message"].as_str().unwrap().contains("Invalid code"), "{v}");
    c.post(format!("{base}/login/claude")).bearer_auth(TOKEN).send().await.unwrap();
    let v: Value = c
        .post(format!("{base}/login/claude/code"))
        .bearer_auth(TOKEN)
        .json(&json!({"code": "good-code"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["done"], true, "{v}");
    // Only the three known CLIs sign in.
    assert_eq!(
        c.post(format!("{base}/login/opencode"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
}
