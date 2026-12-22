//! Minimal HTTPS JSON client for the host integrations.
//!
//! - TLS uses the platform stack and trust store (SChannel, Security.framework,
//!   OpenSSL), so corporate root certificates work without extra settings.
//! - Proxies come from `HTTPS_PROXY`/`HTTP_PROXY`/`NO_PROXY`.
//! - A token is only ever sent over HTTPS, and never appears in errors or logs.

use std::time::Duration;

use serde_json::Value;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::Agent;

#[derive(Clone)]
pub enum Auth {
    /// `Authorization: Bearer <token>`.
    Bearer(String),
    /// `Authorization: token <token>` (Gitea, Forgejo).
    Token(String),
    /// `Authorization: Basic base64(user:password)`.
    Basic(String, String),
    /// A query parameter (Gitee's `access_token`).
    Query(&'static str, String),
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Auth(<redacted>)")
    }
}

#[derive(Clone)]
pub struct Http {
    agent: Agent,
}

impl Http {
    pub fn new(timeout: Duration) -> Http {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::NativeTls)
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let agent: Agent = Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .tls_config(tls)
            .user_agent(concat!("lens-lsp/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Http { agent }
    }

    pub fn get(&self, url: &str, auth: Option<&Auth>) -> Result<Value, String> {
        self.call(url, auth, None)
    }

    pub fn post(&self, url: &str, auth: Option<&Auth>, body: &Value) -> Result<Value, String> {
        self.call(url, auth, Some(body))
    }

    fn call(&self, url: &str, auth: Option<&Auth>, body: Option<&Value>) -> Result<Value, String> {
        let host = host_of(url);
        if auth.is_some() && !url.starts_with("https://") {
            return Err(format!("refusing to send a token to {host} over plain HTTP; use an https remote"));
        }
        let mut full = url.to_string();
        if let Some(Auth::Query(name, value)) = auth {
            full.push(if full.contains('?') { '&' } else { '?' });
            full.push_str(&format!("{name}={}", crate::remotes::enc_component(value)));
        }
        let header = match auth {
            Some(Auth::Bearer(t)) => Some(format!("Bearer {t}")),
            Some(Auth::Token(t)) => Some(format!("token {t}")),
            Some(Auth::Basic(u, p)) => Some(format!("Basic {}", base64(format!("{u}:{p}").as_bytes()))),
            _ => None,
        };
        let result = match body {
            Some(b) => {
                let mut req = self.agent.post(&full).header("Accept", "application/json");
                if let Some(h) = &header {
                    req = req.header("Authorization", h);
                }
                req.send_json(b)
            }
            None => {
                let mut req = self.agent.get(&full).header("Accept", "application/json");
                if let Some(h) = &header {
                    req = req.header("Authorization", h);
                }
                req.call()
            }
        };
        // ureq errors can quote the URL, which may carry a query token: report the host only.
        let mut resp = result.map_err(|e| format!("request to {host} failed: {}", redact(&e.to_string(), auth)))?;
        let status = resp.status().as_u16();
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("reading the response from {host} failed: {}", redact(&e.to_string(), auth)))?;
        if !(200..300).contains(&status) {
            let detail = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| {
                    v.get("message")
                        .or_else(|| v.get("error_description"))
                        .or_else(|| v.get("error"))
                        .and_then(|m| m.as_str().map(str::to_string).or_else(|| m.get("message").and_then(Value::as_str).map(str::to_string)))
                })
                .map(|m| format!(": {}", redact(&m, auth).chars().take(200).collect::<String>()))
                .unwrap_or_default();
            return Err(match status {
                401 | 403 => format!("{host} refused the request (HTTP {status}){detail}. Check the token and its scopes"),
                404 => format!("not found on {host} (HTTP 404){detail}"),
                _ => format!("{host} answered HTTP {status}{detail}"),
            });
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|_| format!("{host} sent a response that is not JSON"))
    }
}

fn host_of(url: &str) -> String {
    url.split("://")
        .nth(1)
        .and_then(|rest| rest.split(['/', '?']).next())
        .unwrap_or(url)
        .to_string()
}

fn redact(s: &str, auth: Option<&Auth>) -> String {
    let secret = match auth {
        Some(Auth::Bearer(t) | Auth::Token(t) | Auth::Query(_, t)) => t.as_str(),
        Some(Auth::Basic(_, p)) => p.as_str(),
        None => return s.to_string(),
    };
    if secret.is_empty() {
        s.to_string()
    } else {
        s.replace(secret, "<redacted>")
    }
}

/// Standard base64 with padding.
pub fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_and_redaction() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b":pat123"), "OnBhdDEyMw==");
        let auth = Auth::Query("access_token", "s3cret".into());
        assert_eq!(redact("GET /x?access_token=s3cret failed", Some(&auth)), "GET /x?access_token=<redacted> failed");
        assert_eq!(host_of("https://api.github.com/repos/o/r?x=1"), "api.github.com");
        assert_eq!(format!("{auth:?}"), "Auth(<redacted>)");
    }

    #[test]
    fn refuses_tokens_over_http() {
        let http = Http::new(Duration::from_secs(1));
        let err = http.get("http://git.example.com/api", Some(&Auth::Bearer("t".into()))).unwrap_err();
        assert!(err.contains("plain HTTP"), "{err}");
    }
}
