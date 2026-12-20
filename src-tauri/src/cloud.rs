//! Cloud mode, with the user's own API key: Claude through Anthropic's Messages API, or any provider that speaks the
//! OpenAI-compatible chat-completions format (OpenAI, Gemini, Azure OpenAI, Mistral, OpenRouter, vLLM, NVIDIA NIM,
//! Ollama). Raw HTTP + SSE. Images DO leave the device here, so the core requires the organisation's approval for
//! the chosen provider and refuses burned-in-PHI images. The history is kept in Anthropic's format and converted
//! per request, so switching providers can't corrupt it.

use crate::ai::ChatEvent;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const MODEL: &str = "claude-opus-5-5";
const KEYRING_SERVICE: &str = "io.github.aymansulaiman.aidicomviewer";

/// Providers the Settings list offers: (id, display name). The UI has the same list with default addresses.
pub const PROVIDERS: [(&str, &str); 7] = [
    ("anthropic", "Anthropic (Claude)"),
    ("openai", "OpenAI"),
    ("gemini", "Google Gemini"),
    ("azure", "Azure OpenAI"),
    ("mistral", "Mistral"),
    ("openrouter", "OpenRouter"),
    ("own", "your own server"),
];

pub fn provider_id(p: &viewer_shared::CloudProvider) -> &str {
    if p.id.is_empty() { "anthropic" } else { &p.id }
}

pub fn label(id: &str) -> &'static str {
    PROVIDERS.iter().find(|p| p.0 == id).map_or("the cloud provider", |p| p.1)
}

/// One keychain entry per provider. Anthropic keeps its original entry name so existing keys still work.
fn keyring_user(provider: &str) -> Option<String> {
    PROVIDERS.iter().any(|p| p.0 == provider).then(|| format!("{provider}-api-key"))
}

/// Key lives in the OS keychain (macOS Keychain / Windows Credential Manager / Secret Service), never in the webview.
pub fn store_key(provider: &str, key: &str) -> Result<(), String> {
    let user = keyring_user(provider).ok_or("Unknown provider")?;
    let entry = keyring::Entry::new(KEYRING_SERVICE, &user).map_err(|e| e.to_string())?;
    if key.is_empty() { entry.delete_credential().or_else(|e| matches!(e, keyring::Error::NoEntry).then_some(()).ok_or(e)) } else { entry.set_password(key) }
        .map_err(|e| e.to_string())
}

/// Keychain first; `ANTHROPIC_API_KEY` (Anthropic only) for development and for managed deployments that set it in the environment.
pub fn api_key(provider: &str) -> Option<String> {
    keyring_user(provider)
        .and_then(|u| keyring::Entry::new(KEYRING_SERVICE, &u).ok())
        .and_then(|e| e.get_password().ok())
        .or_else(|| (provider == "anthropic").then(|| std::env::var("ANTHROPIC_API_KEY").ok()).flatten())
        .filter(|k| !k.trim().is_empty())
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    Anthropic,
    OpenAi,
}

/// Where a cloud request goes and how it's signed.
#[derive(Clone, Debug)]
pub struct Route {
    pub format: Format,
    pub base_url: String,
    pub model: String,
    pub key: String,
    pub label: &'static str,
    /// Azure OpenAI wants the key in an `api-key` header
    pub azure: bool,
}

/// Images must never cross a network unencrypted: https, or http only to this machine.
pub fn check_url(url: &str) -> Result<(), String> {
    let u = reqwest::Url::parse(url).map_err(|_| format!("\"{url}\" isn't a web address. Check it in ⚙ Settings."))?;
    let local = matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]" | "::1"));
    match u.scheme() {
        "https" => Ok(()),
        "http" if local => Ok(()),
        _ => Err("Use an https:// address: images can't be sent unencrypted (http:// is allowed only for a server on this Mac).".into()),
    }
}

pub fn route(p: &viewer_shared::CloudProvider, key: Option<String>) -> Result<Route, String> {
    let id = provider_id(p);
    let name = label(id);
    if keyring_user(id).is_none() {
        return Err("Choose a cloud provider in ⚙ Settings.".into());
    }
    let model = p.model.trim().to_string();
    if id == "anthropic" {
        let key = key.ok_or("Add your Anthropic API key in ⚙ Settings.")?;
        return Ok(Route { format: Format::Anthropic, base_url: "https://api.anthropic.com/v1".into(),
            model: if model.is_empty() { MODEL.into() } else { model }, key, label: name, azure: false });
    }
    let base = p.base_url.trim().trim_end_matches('/').to_string();
    check_url(&base)?;
    if model.is_empty() {
        return Err(format!("Enter the {name} model name in ⚙ Settings."));
    }
    // a self-hosted server may not need a key; hosted providers will reject the request and say so
    Ok(Route { format: Format::OpenAi, base_url: base, model, key: key.unwrap_or_default(), label: name, azure: id == "azure" })
}

pub fn user_message(text: &str, pngs: &[Vec<u8>]) -> Value {
    use base64::Engine;
    // Images before the question: what Claude's vision docs recommend.
    let mut content: Vec<Value> = pngs
        .iter()
        .map(|p| json!({"type": "image", "source": {"type": "base64", "media_type": "image/png",
            "data": base64::engine::general_purpose::STANDARD.encode(p)}}))
        .collect();
    content.push(json!({"type": "text", "text": text}));
    json!({"role": "user", "content": content})
}

/// What to keep from an assistant turn for the next request: everything unchanged, except that after a
/// mid-output fallback the model-internal blocks before the last `fallback` boundary are omitted (API rule).
pub fn echo_blocks(blocks: Vec<Value>) -> Vec<Value> {
    let Some(last_fb) = blocks.iter().rposition(|b| b["type"] == "fallback") else { return blocks };
    blocks
        .into_iter()
        .enumerate()
        .filter(|(i, b)| *i >= last_fb || matches!(b["type"].as_str(), Some("text") | Some("fallback")))
        .map(|(_, b)| b)
        .collect()
}

/// Stream one turn. Returns the assistant content blocks (to append to the history) or a user-facing error.
pub async fn stream(route: &Route, history: &[Value], cancel: &AtomicBool, on: impl Fn(ChatEvent)) -> Result<Vec<Value>, String> {
    match route.format {
        Format::Anthropic => stream_anthropic(route, history, cancel, on).await,
        Format::OpenAi => stream_openai(route, history, cancel, on).await,
    }
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).build().map_err(|e| e.to_string())
}

/// Send, and turn a failure into a message the user can act on.
async fn send(route: &Route, req: reqwest::RequestBuilder) -> Result<reqwest::Response, String> {
    let resp = req.send().await.map_err(|e| {
        if e.is_connect() { format!("Can't reach {} at {}. Check the network and the address, or use On-device mode.", route.label, route.base_url) } else { e.to_string() }
    })?;
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status().as_u16();
    let v = resp.json::<Value>().await.unwrap_or_default();
    let msg = v["error"]["message"].as_str().or(v["message"].as_str()).or(v[0]["error"]["message"].as_str()).unwrap_or_default().to_string();
    Err(match status {
        401 | 403 => format!("{} rejected the API key. Update it in ⚙ Settings. {msg}", route.label),
        404 => format!("{} couldn't find that model or address. Check both in ⚙ Settings. {msg}", route.label),
        429 => format!("Rate limited by {}, try again shortly. {msg}", route.label),
        529 | 503 => format!("{} is overloaded right now. Try again or use On-device mode.", route.label),
        _ => format!("{} error {status}: {msg}", route.label),
    })
}

/// Read server-sent events until the stream ends, `f` returns false, or the user stops it.
async fn each_event(resp: reqwest::Response, cancel: &AtomicBool, mut f: impl FnMut(&str) -> Result<bool, String>) -> Result<(), String> {
    let mut buf = String::new();
    let mut s = resp.bytes_stream();
    loop {
        let next = match tokio::time::timeout(Duration::from_millis(100), s.next()).await {
            Ok(n) => n,
            Err(_) if cancel.load(Ordering::Relaxed) => return Err("Stopped.".into()),
            Err(_) => continue,
        };
        let Some(chunk) = next else { return Ok(()) };
        if cancel.load(Ordering::Relaxed) {
            return Err("Stopped.".into());
        }
        buf.push_str(&String::from_utf8_lossy(&chunk.map_err(|e| e.to_string())?));
        while let Some(nl) = buf.find('\n') {
            let line: String = buf.drain(..=nl).collect();
            let Some(data) = line.trim().strip_prefix("data:") else { continue };
            if !f(data.trim())? {
                return Ok(());
            }
        }
    }
}

/// The stored (Anthropic-format) history as OpenAI chat messages: images become data URLs, the model's own
/// thinking is dropped, and the system prompt goes first.
pub fn openai_messages(history: &[Value]) -> Vec<Value> {
    let mut out = vec![json!({"role": "system", "content": crate::ai::SYSTEM_PROMPT})];
    for m in history {
        let blocks = m["content"].as_array().cloned().unwrap_or_default();
        if m["role"] == "assistant" {
            let text: String = blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
            out.push(json!({"role": "assistant", "content": text}));
            continue;
        }
        let parts: Vec<Value> = blocks.iter().filter_map(|b| match b["type"].as_str()? {
            "text" => Some(json!({"type": "text", "text": b["text"]})),
            "image" => Some(json!({"type": "image_url", "image_url": {"url": format!("data:{};base64,{}",
                b["source"]["media_type"].as_str()?, b["source"]["data"].as_str()?)}})),
            _ => None,
        }).collect();
        out.push(json!({"role": "user", "content": parts}));
    }
    out
}

async fn stream_openai(route: &Route, history: &[Value], cancel: &AtomicBool, on: impl Fn(ChatEvent)) -> Result<Vec<Value>, String> {
    // no max_tokens: OpenAI's reasoning models reject it and every server has a sane default
    let body = json!({"model": route.model, "messages": openai_messages(history), "stream": true});
    let mut req = client()?.post(format!("{}/chat/completions", route.base_url)).json(&body);
    if !route.key.is_empty() {
        req = if route.azure { req.header("api-key", &route.key) } else { req.bearer_auth(&route.key) };
    }
    let resp = send(route, req).await?;
    let mut text = String::new();
    let mut refused = false;
    each_event(resp, cancel, |data| {
        if data == "[DONE]" {
            return Ok(false);
        }
        let Ok(ev) = serde_json::from_str::<Value>(data) else { return Ok(true) };
        if let Some(m) = ev["error"]["message"].as_str() {
            return Err(format!("{}: {m}", route.label));
        }
        let c = &ev["choices"][0];
        let d = &c["delta"];
        // reasoning servers (vLLM, OpenRouter, DeepSeek-style) stream their thinking separately
        if let Some(t) = d["reasoning_content"].as_str().or(d["reasoning"].as_str()).filter(|t| !t.is_empty()) {
            on(ChatEvent::Thinking { text: t.into() });
        }
        if let Some(t) = d["content"].as_str().filter(|t| !t.is_empty()) {
            text.push_str(t);
            on(ChatEvent::Delta { text: t.into() });
        }
        refused |= c["finish_reason"] == "content_filter";
        Ok(true)
    })
    .await?;
    if refused {
        return Err(format!("{} declined this request. Rephrase the question or use On-device mode.", route.label));
    }
    Ok(vec![json!({"type": "text", "text": text})])
}

async fn stream_anthropic(route: &Route, history: &[Value], cancel: &AtomicBool, on: impl Fn(ChatEvent)) -> Result<Vec<Value>, String> {
    let body = json!({
        "model": route.model,
        "max_tokens": 32000,
        "system": crate::ai::SYSTEM_PROMPT,
        "messages": history,
        "thinking": {"type": "adaptive", "display": "summarized"}, // show reasoning instead of a long silent pause
        "output_config": {"effort": "high"},                       // image interpretation is intelligence-sensitive
        "cache_control": {"type": "ephemeral"},                    // follow-up questions reuse the cached images
        "fallbacks": "default",                                    // on a policy decline, re-run on a fallback model
        "stream": true,
    });
    let req = client()?
        .post(format!("{}/messages", route.base_url))
        .header("x-api-key", &route.key)
        .header("anthropic-version", "2026-10-21")
        .header("anthropic-beta", "server-side-fallback-2026-07-01")
        .json(&body);
    let resp = send(route, req).await?;

    let mut blocks: Vec<Value> = Vec::new();
    let mut stop_reason = String::new();
    each_event(resp, cancel, |data| {
            let Ok(ev) = serde_json::from_str::<Value>(data) else { return Ok(true) };
            match ev["type"].as_str().unwrap_or("") {
                "content_block_start" => blocks.push(ev["content_block"].clone()),
                "content_block_delta" => {
                    let (d, Some(b)) = (&ev["delta"], blocks.last_mut()) else { return Ok(true) };
                    match d["type"].as_str().unwrap_or("") {
                        "text_delta" => {
                            let t = d["text"].as_str().unwrap_or("");
                            b["text"] = json!(format!("{}{t}", b["text"].as_str().unwrap_or("")));
                            on(ChatEvent::Delta { text: t.into() });
                        }
                        "thinking_delta" => {
                            let t = d["thinking"].as_str().unwrap_or("");
                            b["thinking"] = json!(format!("{}{t}", b["thinking"].as_str().unwrap_or("")));
                            on(ChatEvent::Thinking { text: t.into() });
                        }
                        "signature_delta" => b["signature"] = d["signature"].clone(),
                        _ => {}
                    }
                }
                "message_delta" => {
                    if let Some(r) = ev["delta"]["stop_reason"].as_str() {
                        stop_reason = r.into();
                    }
                }
                "error" => return Err(ev["error"]["message"].as_str().unwrap_or("cloud stream error").into()),
                _ => {}
            }
            Ok(true)
    })
    .await?;
    if stop_reason == "refusal" {
        return Err("The cloud model declined this request (even after fallback). Rephrase the question or use On-device mode.".into());
    }
    Ok(echo_blocks(blocks))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mid_output_fallback_drops_only_internal_blocks_before_boundary() {
        let blocks = vec![
            json!({"type": "thinking", "thinking": "a", "signature": "s1"}),
            json!({"type": "text", "text": "partial"}),
            json!({"type": "fallback", "from": {"model": "x"}, "to": {"model": "y"}}),
            json!({"type": "thinking", "thinking": "b", "signature": "s2"}),
            json!({"type": "text", "text": "rest"}),
        ];
        let kept: Vec<String> = echo_blocks(blocks).iter().map(|b| b["type"].as_str().unwrap().to_string()).collect();
        assert_eq!(kept, ["text", "fallback", "thinking", "text"]);
        // No fallback: unchanged.
        assert_eq!(echo_blocks(vec![json!({"type": "thinking"}), json!({"type": "text"})]).len(), 2);
    }

    #[test]
    fn only_encrypted_or_local_addresses() {
        assert!(check_url("https://api.openai.com/v1").is_ok());
        assert!(check_url("http://localhost:11434/v1").is_ok());
        assert!(check_url("http://127.0.0.1:8000/v1").is_ok());
        assert!(check_url("http://10.1.2.3:8000/v1").is_err(), "plain http across a network");
        assert!(check_url("ftp://x/v1").is_err());
        assert!(check_url("not a url").is_err());
    }

    #[test]
    fn routes_need_a_model_and_a_safe_address() {
        let p = |id: &str, url: &str, model: &str| viewer_shared::CloudProvider { id: id.into(), base_url: url.into(), model: model.into() };
        let a = route(&p("", "", ""), Some("k".into())).unwrap();
        assert_eq!((a.format, a.model.as_str()), (Format::Anthropic, MODEL));
        assert!(route(&p("anthropic", "", ""), None).is_err(), "Anthropic needs a key");
        let o = route(&p("own", "http://localhost:8000/v1/", "medgemma"), None).unwrap();
        assert_eq!((o.format, o.base_url.as_str(), o.key.as_str()), (Format::OpenAi, "http://localhost:8000/v1", ""));
        assert!(route(&p("openai", "https://api.openai.com/v1", ""), Some("k".into())).is_err(), "model required");
        assert!(route(&p("own", "http://192.168.1.5/v1", "m"), None).is_err());
        assert!(route(&p("nope", "https://x", "m"), None).is_err());
        assert!(route(&p("azure", "https://r.openai.azure.com/openai/v1", "d"), Some("k".into())).unwrap().azure);
    }

    #[test]
    fn history_converts_to_openai_messages() {
        let h = vec![
            user_message("what is this?", &[vec![1, 2, 3]]),
            json!({"role": "assistant", "content": [{"type": "thinking", "thinking": "hmm"}, {"type": "text", "text": "A nodule."}]}),
            user_message("size?", &[]),
        ];
        let m = openai_messages(&h);
        assert_eq!(m[0]["role"], "system");
        assert_eq!(m[1]["content"][0]["image_url"]["url"], "data:image/png;base64,AQID");
        assert_eq!(m[1]["content"][1], json!({"type": "text", "text": "what is this?"}));
        assert_eq!(m[2], json!({"role": "assistant", "content": "A nodule."}));
        assert_eq!(m[3]["content"], json!([{"type": "text", "text": "size?"}]));
    }

    /// A one-shot HTTP server on 127.0.0.1 that records the request and answers with `body` as an event stream.
    fn mock_server(body: &'static str) -> (String, std::sync::mpsc::Receiver<String>) {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/v1", l.local_addr().unwrap().port());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut req = Vec::new();
            let mut b = [0u8; 65536];
            // read headers, then the body by Content-Length
            loop {
                let n = c.read(&mut b).unwrap();
                req.extend_from_slice(&b[..n]);
                let s = String::from_utf8_lossy(&req).to_string();
                if let Some(h) = s.find("\r\n\r\n") {
                    let len = s.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap())).unwrap_or(0);
                    if req.len() >= h + 4 + len { break; }
                }
            }
            tx.send(String::from_utf8_lossy(&req).to_string()).unwrap();
            write!(c, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        (url, rx)
    }

    #[tokio::test]
    async fn streams_from_an_openai_compatible_server() {
        let (url, rx) = mock_server(concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"looking\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"A 2 cm \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"nodule.\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"));
        let r = Route { format: Format::OpenAi, base_url: url, model: "m".into(), key: "k".into(), label: "test", azure: false };
        let events = std::sync::Mutex::new(vec![]);
        let blocks = stream(&r, &[user_message("q", &[vec![9]])], &AtomicBool::new(false), |e| events.lock().unwrap().push(format!("{e:?}"))).await.unwrap();
        assert_eq!(blocks, vec![json!({"type": "text", "text": "A 2 cm nodule."})]);
        let ev = events.into_inner().unwrap().join(" ");
        assert!(ev.contains("Thinking") && ev.contains("looking"), "{ev}");
        let req = rx.recv().unwrap();
        assert!(req.starts_with("POST /v1/chat/completions"), "{req}");
        assert!(req.to_ascii_lowercase().contains("authorization: bearer k"));
        assert!(req.contains("data:image/png;base64,CQ=="));
    }

    #[tokio::test]
    async fn streams_from_anthropic_format() {
        let (url, rx) = mock_server(concat!(
            "data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Clear.\"}}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n"));
        let r = Route { format: Format::Anthropic, base_url: url, model: MODEL.into(), key: "k".into(), label: "test", azure: false };
        let blocks = stream(&r, &[user_message("q", &[])], &AtomicBool::new(false), |_| {}).await.unwrap();
        assert_eq!(blocks[0]["text"], "Clear.");
        let req = rx.recv().unwrap();
        assert!(req.starts_with("POST /v1/messages") && req.to_ascii_lowercase().contains("x-api-key: k"));
    }

    #[test]
    fn images_precede_text() {
        let m = user_message("q", &[vec![1, 2]]);
        assert_eq!(m["content"][0]["type"], "image");
        assert_eq!(m["content"][1], json!({"type": "text", "text": "q"}));
    }
}
