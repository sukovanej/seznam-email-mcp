//! Static API key auth for the MCP endpoint.
//!
//! The key goes in a request header, never in the URL:
//! - `Authorization: Bearer <key>`: Claude Code (`--header`), `.mcp.json`
//!   `headers`, and Claude custom connectors with an `authorization` header
//! - `X-API-Key: <key>`: clients that send a custom `x-api-key` header
//!
//! A missing or wrong key gets a plain 401 with no OAuth metadata, and the
//! server has no `/.well-known/oauth-*` routes, so clients never start an
//! OAuth flow against it.

use std::fmt::{self, Write as _};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use subtle::ConstantTimeEq;

const HEADER_API_KEY: &str = "x-api-key";

/// Shortest key the server accepts. `gen-key` makes 64 hex characters.
pub const MIN_KEY_LEN: usize = 32;

/// A validated API key. `Debug` never prints it.
#[derive(Clone)]
pub struct ApiKey(Arc<str>);

impl ApiKey {
    pub fn new(raw: &str) -> Result<Self, String> {
        let key = raw.trim();
        if key.len() < MIN_KEY_LEN {
            return Err(format!(
                "API key is shorter than {MIN_KEY_LEN} characters; generate one with `seznam-email-mcp gen-key`"
            ));
        }
        if !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("API key may only contain printable ASCII without spaces".into());
        }
        Ok(Self(key.into()))
    }

    /// Constant-time comparison, so response timing doesn't leak the key.
    fn matches(&self, presented: &str) -> bool {
        let (a, b) = (self.0.as_bytes(), presented.as_bytes());
        a.len() == b.len() && bool::from(a.ct_eq(b))
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(***)")
    }
}

/// 32 random bytes from the OS, hex-encoded.
pub fn generate_key() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("OS random number generator failed");
    bytes.iter().fold(String::with_capacity(64), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    })
}

/// Keys the request presents, from either supported header.
fn presented_keys(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    let authorization = headers
        .get_all(header::AUTHORIZATION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(|v| {
            let v = v.trim();
            // Accept "Bearer <key>" in any case, and a bare key.
            match v.split_once(' ') {
                Some((scheme, rest)) if scheme.eq_ignore_ascii_case("bearer") => rest.trim(),
                _ => v,
            }
        });
    let api_key = headers
        .get_all(HEADER_API_KEY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::trim);
    authorization.chain(api_key)
}

/// Middleware: let the request through only with the right key.
pub async fn require_api_key(State(key): State<ApiKey>, request: Request, next: Next) -> Response {
    if presented_keys(request.headers()).any(|p| key.matches(p)) {
        return next.run(request).await;
    }
    let presented = presented_keys(request.headers()).next().is_some();
    tracing::warn!(
        path = %request.uri().path(),
        presented,
        "rejected request with {} API key",
        if presented { "a wrong" } else { "no" }
    );
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
        Json(serde_json::json!({
            "error": "unauthorized",
            "message": "send the API key as 'Authorization: Bearer <key>' or 'X-API-Key: <key>'",
        })),
    )
        .into_response()
}
