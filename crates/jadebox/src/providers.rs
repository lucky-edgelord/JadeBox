//! Built-in implementations of web tools ("providers").
//!
//! The request/response logic is target-independent: native builds perform
//! the HTTP call themselves (feature `wikipedia`), while the browser package
//! asks for the request with [`provider_request`], performs it with `fetch`,
//! and hands the body back to [`provider_response`]. Either way the same
//! code builds URLs and parses results.

use crate::config::{Config, Provider};
use crate::tools::{ToolError, ToolResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const DEFAULT_USER_AGENT: &str = concat!("JadeBox/", env!("CARGO_PKG_VERSION"), " (https://github.com/lucky-edgelord/JadeBox)");

/// An HTTP GET the host must perform for a provider.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderRequest {
    pub url: String,
    /// Send as `User-Agent` (or `Api-User-Agent` from browsers).
    pub user_agent: String,
}

/// The provider configured for a tool, if any.
pub fn provider_for<'a>(cfg: &'a Config, tool: &str) -> Option<&'a Provider> {
    match tool {
        "web_search" => cfg.tools.web_search.provider.as_ref(),
        "web_fetch" => cfg.tools.web_fetch.provider.as_ref(),
        _ => None,
    }
}

/// Build the request for a (policy-checked, normalized) tool input.
pub fn provider_request(p: &Provider, tool: &str, input: &Value) -> ToolResult<ProviderRequest> {
    match p {
        Provider::Wikipedia { language, user_agent } => {
            let ua = user_agent.clone().unwrap_or_else(|| DEFAULT_USER_AGENT.to_string());
            let url = match tool {
                "web_search" => wikipedia::search_url(language, input)?,
                "web_fetch" => wikipedia::fetch_url(input)?,
                _ => return Err(ToolError::new("invalid_input", format!("the wikipedia provider does not implement `{}`", tool))),
            };
            Ok(ProviderRequest { url, user_agent: ua })
        }
    }
}

/// Turn the HTTP response into the tool's output.
pub fn provider_response(p: &Provider, tool: &str, input: &Value, status: u16, body: &str) -> ToolResult<Value> {
    match p {
        Provider::Wikipedia { language, .. } => {
            if status == 429 {
                return Err(ToolError::new("rate_limited", "Wikipedia is rate-limiting these requests; slow down, or set a user_agent with contact details in the provider config"));
            }
            if status == 403 {
                return Err(ToolError::new("upstream_error", format!("Wikipedia refused the request (HTTP 403): {}", first_line(body))));
            }
            if !(200..300).contains(&status) {
                return Err(ToolError::new("upstream_error", format!("Wikipedia returned HTTP {}: {}", status, first_line(body))));
            }
            match tool {
                "web_search" => wikipedia::parse_search(language, body),
                _ => wikipedia::parse_fetch(input, body),
            }
        }
    }
}

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").chars().take(200).collect()
}

/// Wikipedia (MediaWiki Action API) request building and parsing.
pub mod wikipedia {
    use super::*;

    fn valid_lang(l: &str) -> bool {
        (2..=20).contains(&l.len()) && l.chars().all(|c| c.is_ascii_lowercase() || c == '-')
    }

    fn api(lang: &str) -> ToolResult<String> {
        if !valid_lang(lang) {
            return Err(ToolError::new("invalid_input", format!("invalid Wikipedia language `{}`", lang)));
        }
        Ok(format!("https://{}.wikipedia.org/w/api.php", lang))
    }

    /// Percent-encode a query component.
    pub fn encode(s: &str) -> String {
        let mut out = String::new();
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
                _ => out.push_str(&format!("%{:02X}", b)),
            }
        }
        out
    }

    /// Percent-decode (invalid sequences are kept as-is).
    pub fn decode(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                let hex = |c: u8| (c as char).to_digit(16);
                if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
            }
            out.push(b[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Canonical article URL for a title.
    pub fn article_url(lang: &str, title: &str) -> String {
        let t = title.replace(' ', "_");
        let mut enc = String::new();
        for ch in t.chars() {
            if ch.is_ascii_alphanumeric() || "_-.~()!*',:;@$/".contains(ch) {
                enc.push(ch);
            } else {
                let mut buf = [0u8; 4];
                for b in ch.encode_utf8(&mut buf).bytes() {
                    enc.push_str(&format!("%{:02X}", b));
                }
            }
        }
        format!("https://{}.wikipedia.org/wiki/{}", lang, enc)
    }

    pub fn search_url(lang: &str, input: &Value) -> ToolResult<String> {
        let q = input.get("query").and_then(|v| v.as_str()).unwrap_or("").trim();
        if q.is_empty() {
            return Err(ToolError::new("invalid_input", "query is empty"));
        }
        let n = input.get("max_results").and_then(|v| v.as_u64()).unwrap_or(10).clamp(1, 50);
        Ok(format!(
            "{}?action=query&list=search&srsearch={}&srlimit={}&srprop=snippet&format=json&formatversion=2&utf8=1&origin=*",
            api(lang)?,
            encode(q),
            n
        ))
    }

    /// Language and title (or page id) of a Wikipedia article URL.
    pub fn parse_article_url(url: &str) -> ToolResult<(String, Result<String, u64>)> {
        let host = crate::web::url_host(url).map_err(|m| ToolError::new("invalid_input", m))?;
        let lang = host
            .strip_suffix(".wikipedia.org")
            .map(|h| h.trim_end_matches(".m").to_string())
            .filter(|l| valid_lang(l))
            .ok_or_else(|| ToolError::new("invalid_input", format!("{} is not a Wikipedia language site (expected e.g. en.wikipedia.org)", host)))?;
        let after_host = url.splitn(4, '/').nth(3).unwrap_or("");
        let (path, query) = match after_host.split_once('?') {
            Some((p, q)) => (p, q.split('#').next().unwrap_or("")),
            None => (after_host.split('#').next().unwrap_or(""), ""),
        };
        if let Some(t) = path.strip_prefix("wiki/") {
            let title = decode(t).replace('_', " ");
            if !title.trim().is_empty() {
                return Ok((lang, Ok(title)));
            }
        }
        for kv in query.split('&') {
            if let Some(t) = kv.strip_prefix("title=") {
                return Ok((lang, Ok(decode(&t.replace('+', " ")).replace('_', " "))));
            }
            if let Some(id) = kv.strip_prefix("curid=").and_then(|v| v.parse().ok()) {
                return Ok((lang, Err(id)));
            }
        }
        Err(ToolError::new("invalid_input", format!("cannot find an article title in {}", url)))
    }

    pub fn fetch_url(input: &Value) -> ToolResult<String> {
        let url = input.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let (lang, page) = parse_article_url(url)?;
        let which = match page {
            Ok(title) => format!("titles={}", encode(&title)),
            Err(id) => format!("pageids={}", id),
        };
        Ok(format!(
            "{}?action=query&prop=extracts%7Cinfo&explaintext=1&exsectionformat=wiki&inprop=url&redirects=1&{}&format=json&formatversion=2&origin=*",
            api(&lang)?,
            which
        ))
    }

    /// Strip search-highlight HTML and decode entities.
    pub fn clean_snippet(s: &str) -> String {
        let mut out = String::new();
        let mut in_tag = false;
        for ch in s.chars() {
            match ch {
                '<' => in_tag = true,
                '>' if in_tag => in_tag = false,
                c if !in_tag => out.push(c),
                _ => {}
            }
        }
        out.replace("&quot;", "\"").replace("&#039;", "'").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&nbsp;", " ").replace("&amp;", "&")
    }

    fn api_error(v: &Value) -> Option<ToolError> {
        v.get("error").map(|e| {
            let code = e.get("code").and_then(|c| c.as_str()).unwrap_or("error");
            let info = e.get("info").and_then(|c| c.as_str()).unwrap_or("");
            ToolError::new("upstream_error", format!("Wikipedia API error {}: {}", code, info))
        })
    }

    pub fn parse_search(lang: &str, body: &str) -> ToolResult<Value> {
        let v: Value = serde_json::from_str(body).map_err(|e| ToolError::new("upstream_error", format!("invalid Wikipedia response: {}", e)))?;
        if let Some(e) = api_error(&v) {
            return Err(e);
        }
        let hits = v.pointer("/query/search").and_then(|s| s.as_array()).cloned().unwrap_or_default();
        let results: Vec<Value> = hits
            .iter()
            .filter_map(|h| {
                let title = h.get("title")?.as_str()?;
                Some(json!({
                    "title": title,
                    "url": article_url(lang, title),
                    "snippet": clean_snippet(h.get("snippet").and_then(|s| s.as_str()).unwrap_or("")),
                }))
            })
            .collect();
        Ok(json!({ "results": results }))
    }

    pub fn parse_fetch(input: &Value, body: &str) -> ToolResult<Value> {
        let url = input.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let v: Value = serde_json::from_str(body).map_err(|e| ToolError::new("upstream_error", format!("invalid Wikipedia response: {}", e)))?;
        if let Some(e) = api_error(&v) {
            return Err(e);
        }
        let page = v.pointer("/query/pages/0").cloned().unwrap_or(Value::Null);
        let missing = page.is_null() || page.get("missing").and_then(|m| m.as_bool()).unwrap_or(false) || page.get("invalid").is_some();
        if missing {
            return Ok(json!({ "url": url, "status": 404, "content_type": "text/plain; charset=utf-8", "content": "" }));
        }
        let title = page.get("title").and_then(|t| t.as_str()).unwrap_or("");
        let extract = page.get("extract").and_then(|t| t.as_str()).unwrap_or("");
        let canonical = page.get("fullurl").and_then(|t| t.as_str()).unwrap_or(url);
        Ok(json!({
            "url": canonical,
            "status": 200,
            "content_type": "text/plain; charset=utf-8",
            "content": format!("{}\n\n{}", title, extract.trim_end()),
        }))
    }
}

/// Register native handlers for configured providers that the host did not implement itself.
#[allow(unused_variables)]
pub(crate) fn install(cfg: &Config, bindings: &mut crate::Bindings) {
    #[cfg(all(feature = "wikipedia", not(target_family = "wasm")))]
    for tool in ["web_search", "web_fetch"] {
        if bindings.handlers.contains_key(tool) {
            continue;
        }
        if let Some(p) = provider_for(cfg, tool) {
            bindings.handlers.insert(tool.into(), std::sync::Arc::new(native::NativeProvider::new(p.clone(), tool)));
        }
    }
}

#[cfg(all(feature = "wikipedia", not(target_family = "wasm")))]
mod native {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    /// Responses are cached process-wide (many rollouts read the same articles).
    static CACHE: OnceLock<Mutex<HashMap<String, (u16, String)>>> = OnceLock::new();
    const CACHE_ENTRIES: usize = 512;

    pub struct NativeProvider {
        provider: Provider,
        tool: &'static str,
    }

    impl NativeProvider {
        pub fn new(provider: Provider, tool: &str) -> Self {
            NativeProvider { provider, tool: if tool == "web_search" { "web_search" } else { "web_fetch" } }
        }
    }

    fn get(req: &ProviderRequest) -> Result<(u16, String), String> {
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(hit) = cache.lock().unwrap().get(&req.url) {
            return Ok(hit.clone());
        }
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).http_status_as_error(false).build().into();
        let mut resp = agent.get(&req.url).header("User-Agent", &req.user_agent).header("Accept", "application/json").call().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let body = resp.body_mut().with_config().limit(32 * 1024 * 1024).read_to_string().map_err(|e| e.to_string())?;
        if status == 200 {
            let mut c = cache.lock().unwrap();
            if c.len() >= CACHE_ENTRIES {
                c.clear();
            }
            c.insert(req.url.clone(), (status, body.clone()));
        }
        Ok((status, body))
    }

    impl crate::ToolHandler for NativeProvider {
        fn call(&self, input: Value) -> Result<Value, String> {
            self.call_tool(input).map_err(|e| format!("{}: {}", e.code, e.message))
        }
        fn call_tool(&self, input: Value) -> ToolResult<Value> {
            let req = provider_request(&self.provider, self.tool, &input)?;
            let (status, body) = get(&req).map_err(|e| ToolError::new("upstream_error", format!("request to Wikipedia failed: {}", e)))?;
            provider_response(&self.provider, self.tool, &input, status, &body)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::wikipedia::*;
    use super::*;

    fn wiki() -> Provider {
        Provider::Wikipedia { language: "en".into(), user_agent: Some("Test/1.0 (test@example.com)".into()) }
    }

    #[test]
    fn builds_requests() {
        let r = provider_request(&wiki(), "web_search", &json!({"query": "rust & wasm", "max_results": 3})).unwrap();
        assert!(r.url.starts_with("https://en.wikipedia.org/w/api.php?action=query&list=search&srsearch=rust%20%26%20wasm&srlimit=3"));
        assert_eq!(r.user_agent, "Test/1.0 (test@example.com)");
        let r = provider_request(&wiki(), "web_fetch", &json!({"url": "https://de.m.wikipedia.org/wiki/Rust_(Programmiersprache)#Geschichte"})).unwrap();
        assert!(r.url.starts_with("https://de.wikipedia.org/w/api.php?"), "{}", r.url);
        assert!(r.url.contains("titles=Rust%20%28Programmiersprache%29"), "{}", r.url);
        let r = provider_request(&wiki(), "web_fetch", &json!({"url": "https://en.wikipedia.org/w/index.php?curid=29414838"})).unwrap();
        assert!(r.url.contains("pageids=29414838"));
        assert!(provider_request(&wiki(), "web_fetch", &json!({"url": "https://example.com/wiki/X"})).is_err());
        assert!(provider_request(&wiki(), "web_search", &json!({"query": " "})).is_err());
        assert_eq!(decode("Caf%C3%A9_au_lait"), "Café_au_lait");
        assert_eq!(article_url("en", "Café au lait (drink)"), "https://en.wikipedia.org/wiki/Caf%C3%A9_au_lait_(drink)");
    }

    #[test]
    fn parses_responses() {
        let body = r#"{"batchcomplete":true,"continue":{"sroffset":2,"continue":"-||"},"query":{"searchinfo":{"totalhits":5094},"search":[
            {"ns":0,"title":"Rust (programming language)","pageid":29414838,"snippet":"<span class=\"searchmatch\">Rust</span> is a general-purpose &quot;systems&quot; language"},
            {"ns":0,"title":"Rust","pageid":26010,"snippet":"iron oxide &amp; water"}]}}"#;
        let out = provider_response(&wiki(), "web_search", &json!({"query": "rust"}), 200, body).unwrap();
        assert_eq!(out["results"][0]["title"], "Rust (programming language)");
        assert_eq!(out["results"][0]["url"], "https://en.wikipedia.org/wiki/Rust_(programming_language)");
        assert_eq!(out["results"][0]["snippet"], "Rust is a general-purpose \"systems\" language");
        assert_eq!(out["results"][1]["snippet"], "iron oxide & water");

        let page = r#"{"batchcomplete":true,"query":{"pages":[{"pageid":29414838,"ns":0,"title":"Rust (programming language)",
            "extract":"Rust is a general-purpose programming language.\n\n== History ==\nStarted in 2006.\n","fullurl":"https://en.wikipedia.org/wiki/Rust_(programming_language)"}]}}"#;
        let input = json!({"url": "https://en.wikipedia.org/wiki/Rust_(programming_language)"});
        let out = provider_response(&wiki(), "web_fetch", &input, 200, page).unwrap();
        assert_eq!(out["status"], 200);
        assert!(out["content"].as_str().unwrap().starts_with("Rust (programming language)\n\nRust is a general-purpose"));
        assert!(out["content"].as_str().unwrap().contains("== History =="));

        let missing = r#"{"batchcomplete":true,"query":{"pages":[{"ns":0,"title":"Nope nope","missing":true}]}}"#;
        assert_eq!(provider_response(&wiki(), "web_fetch", &input, 200, missing).unwrap()["status"], 404);
        let err = r#"{"error":{"code":"badvalue","info":"Unrecognized value"}}"#;
        assert_eq!(provider_response(&wiki(), "web_search", &json!({}), 200, err).unwrap_err().code, "upstream_error");
        assert_eq!(provider_response(&wiki(), "web_search", &json!({}), 429, "slow down").unwrap_err().code, "rate_limited");
    }
}
