//! Network policy for the host-implemented web tools. JadeBox validates every
//! request before the host handler sees it.

use crate::config::Tools;
use crate::tools::{ToolError, ToolResult};
use serde_json::Value;

/// Extract the lower-cased host from an http(s) URL.
pub fn url_host(url: &str) -> Result<String, String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| format!("`{}`: only http:// and https:// URLs are allowed", url))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(h) = hostport.strip_prefix('[') {
        h.split(']').next().unwrap_or("").to_string()
    } else {
        hostport.split(':').next().unwrap_or("").to_string()
    };
    if host.is_empty() {
        return Err(format!("`{}`: missing host", url));
    }
    Ok(host.trim_end_matches('.').to_lowercase())
}

fn domain_match(host: &str, domain: &str) -> bool {
    let d = domain.trim_start_matches("*.").trim_end_matches('.').to_lowercase();
    host == d || host.ends_with(&format!(".{}", d))
}

fn check_url(url: &str, allowed: &[String], blocked: &[String]) -> ToolResult<()> {
    let host = url_host(url).map_err(|m| ToolError::new("invalid_input", m))?;
    if blocked.iter().any(|d| domain_match(&host, d)) {
        return Err(ToolError::new("policy_denied", format!("{} is blocked by this sandbox's policy", host)));
    }
    if !allowed.is_empty() && !allowed.iter().any(|d| domain_match(&host, d)) {
        return Err(ToolError::new("policy_denied", format!("{} is not in this sandbox's allowed domains", host)));
    }
    Ok(())
}

/// Validate a web tool request against the config.
pub fn check_policy(tools: &Tools, tool: &str, input: &Value) -> ToolResult<()> {
    let url = || input.get("url").and_then(|v| v.as_str()).unwrap_or("");
    match tool {
        "web_fetch" => {
            if let Some(p @ crate::config::Provider::Wikipedia { .. }) = &tools.web_fetch.provider {
                let host = url_host(url()).map_err(|m| ToolError::new("invalid_input", m))?;
                if !domain_match(&host, "wikipedia.org") {
                    return Err(ToolError::new("policy_denied", format!("web_fetch in this sandbox uses the {} provider and only fetches wikipedia.org pages", p.name())));
                }
            }
            check_url(url(), &tools.web_fetch.allowed_domains, &tools.web_fetch.blocked_domains)
        }
        "http_request" => {
            let p = &tools.http_request;
            let method = input.get("method").and_then(|v| v.as_str()).unwrap_or("GET").to_uppercase();
            if !p.allowed_methods.iter().any(|m| m.eq_ignore_ascii_case(&method)) {
                return Err(ToolError::new("policy_denied", format!("HTTP method {} is not allowed", method)));
            }
            check_url(url(), &p.allowed_domains, &p.blocked_domains)
        }
        "web_search" => {
            let q = input.get("query").and_then(|v| v.as_str()).unwrap_or("");
            if q.trim().is_empty() {
                return Err(ToolError::new("invalid_input", "query is empty"));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Truncate a string to at most `max` bytes on a character boundary.
pub fn truncate_utf8(s: &str, max: usize) -> String {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hosts_and_domains() {
        assert_eq!(url_host("https://User@Api.Example.com:8080/x?y").unwrap(), "api.example.com");
        assert!(url_host("ftp://x").is_err());
        assert!(domain_match("api.example.com", "example.com"));
        assert!(!domain_match("badexample.com", "example.com"));
        assert_eq!(truncate_utf8("héllo", 2), "h");
    }
}
