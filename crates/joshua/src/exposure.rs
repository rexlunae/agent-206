//! Serving an embedded instance's API to outside tools (INT-113).
//!
//! The exposed router is Joshua's own, built from the running server's state
//! with only the chosen route families mounted, behind a key check. The
//! caller's key (`Authorization: Bearer` or `x-api-key`) is handed to a
//! [`KeyCheck`], which in the gateway asks the vault broker: the key's value
//! is compared there and never held here. The key headers are taken off the
//! request before Joshua sees it, so they never reach its logs.

use a206_core::JoshuaApi;
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use joshua::server::ApiFamily;
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};
use zeroize::Zeroizing;

/// What checking a caller's key found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyVerdict {
    /// The key is the configured credential's value.
    Accepted,
    /// It is not.
    Refused,
    /// It could not be checked (the vault is locked or its broker is
    /// unreachable), so the request is turned away for now.
    Unavailable,
}

/// Checks a key an outside caller presented.
pub trait KeyCheck: Send + Sync + 'static {
    fn check(
        &self,
        presented: Zeroizing<String>,
    ) -> Pin<Box<dyn Future<Output = KeyVerdict> + Send + 'static>>;
}

/// Joshua's route family for one of ours.
pub fn family(api: JoshuaApi) -> ApiFamily {
    match api {
        JoshuaApi::OpenAi => ApiFamily::OpenAi,
        JoshuaApi::Anthropic => ApiFamily::Anthropic,
        JoshuaApi::Ollama => ApiFamily::Ollama,
        JoshuaApi::LlamaCpp => ApiFamily::LlamaCpp,
        JoshuaApi::Rerank => ApiFamily::Rerank,
        JoshuaApi::Audio => ApiFamily::Audio,
        JoshuaApi::Ops => ApiFamily::Ops,
        JoshuaApi::Management => ApiFamily::Management,
        JoshuaApi::Lora => ApiFamily::Lora,
    }
}

/// A pause after a refused key, so guesses cost the guesser time.
const REFUSAL_DELAY: Duration = Duration::from_millis(250);

/// Headers that carry a caller's key, or that only the gateway may set.
const STRIPPED: [&str; 3] = ["authorization", "x-api-key", "x-joshua-cache-scope"];

/// Joshua's router for `state` with `apis` mounted, every route (and the
/// not-found fallback) behind `check`.
pub(crate) fn router(
    state: joshua::server::AppState,
    apis: &[JoshuaApi],
    check: Arc<dyn KeyCheck>,
) -> Router {
    let families: Vec<ApiFamily> = apis.iter().copied().map(family).collect();
    joshua::server::create_router_with(state, &families)
        .layer(middleware::from_fn_with_state(check, require_key))
}

/// The key a request presents: `Authorization: Bearer <key>` (the scheme in
/// any case) or Anthropic's `x-api-key: <key>`.
fn presented_key(headers: &HeaderMap) -> Option<Zeroizing<String>> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let (scheme, key) = v.split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then_some(key.trim())
        });
    bearer
        .or_else(|| headers.get("x-api-key").and_then(|v| v.to_str().ok()))
        .filter(|key| !key.is_empty())
        .map(|key| Zeroizing::new(key.to_owned()))
}

async fn require_key(
    State(check): State<Arc<dyn KeyCheck>>,
    mut request: Request,
    next: Next,
) -> Response {
    let presented = presented_key(request.headers());
    for name in STRIPPED {
        request.headers_mut().remove(name);
    }
    let verdict = match presented {
        Some(key) => check.check(key).await,
        None => KeyVerdict::Refused,
    };
    match verdict {
        KeyVerdict::Accepted => next.run(request).await,
        KeyVerdict::Refused => {
            tokio::time::sleep(REFUSAL_DELAY).await;
            refusal(
                StatusCode::UNAUTHORIZED,
                "invalid or missing API key: pass it as 'Authorization: Bearer <key>' or 'x-api-key: <key>'",
                "invalid_request_error",
            )
        }
        KeyVerdict::Unavailable => refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "the server cannot check API keys right now; try again once its vault is unlocked",
            "server_error",
        ),
    }
}

/// An OpenAI-shaped error body, which every client of these APIs reads.
fn refusal(status: StatusCode, message: &str, kind: &str) -> Response {
    let body = serde_json::json!({ "error": { "message": message, "type": kind } });
    let mut response = (status, Json(body)).into_response();
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_comes_from_a_bearer_header_or_x_api_key() {
        let key = |pairs: &[(&str, &str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                headers.insert(
                    header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    value.parse().unwrap(),
                );
            }
            presented_key(&headers).map(|k| k.to_string())
        };
        assert_eq!(
            key(&[("authorization", "Bearer abc")]).as_deref(),
            Some("abc")
        );
        assert_eq!(
            key(&[("authorization", "bearer  abc ")]).as_deref(),
            Some("abc")
        );
        assert_eq!(key(&[("x-api-key", "xyz")]).as_deref(), Some("xyz"));
        assert_eq!(key(&[("authorization", "Basic abc")]), None);
        assert_eq!(key(&[("authorization", "Bearer ")]), None);
        assert_eq!(key(&[]), None);
    }

    #[test]
    fn every_api_maps_to_its_own_family() {
        let families: Vec<ApiFamily> = JoshuaApi::ALL.into_iter().map(family).collect();
        assert_eq!(families, ApiFamily::ALL);
    }
}
