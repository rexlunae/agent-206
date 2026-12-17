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

/// Keys checked at once, across every caller. A refused key keeps its
/// place through [`REFUSAL_DELAY`], so however many connections a guesser
/// opens, it gets at most this many guesses per delay, and the vault
/// broker answers at most this many checks at a time.
const CONCURRENT_CHECKS: usize = 4;

/// The key check and the places it shares among callers.
#[derive(Clone)]
struct Gate {
    check: Arc<dyn KeyCheck>,
    places: Arc<tokio::sync::Semaphore>,
}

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
    let gate = Gate {
        check,
        places: Arc::new(tokio::sync::Semaphore::new(CONCURRENT_CHECKS)),
    };
    joshua::server::create_router_with(state, &families)
        .layer(middleware::from_fn_with_state(gate, require_key))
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

async fn require_key(State(gate): State<Gate>, mut request: Request, next: Next) -> Response {
    let presented = presented_key(request.headers());
    for name in STRIPPED {
        request.headers_mut().remove(name);
    }
    let verdict = match presented {
        Some(key) => {
            // The semaphore is never closed, so a place always comes.
            let Ok(place) = gate.places.acquire().await else {
                return refusal(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "the server is shutting down",
                    "server_error",
                );
            };
            let verdict = gate.check.check(key).await;
            if verdict == KeyVerdict::Refused {
                tokio::time::sleep(REFUSAL_DELAY).await;
            }
            drop(place);
            verdict
        }
        None => {
            tokio::time::sleep(REFUSAL_DELAY).await;
            KeyVerdict::Refused
        }
    };
    match verdict {
        KeyVerdict::Accepted => next.run(request).await,
        KeyVerdict::Refused => refusal(
            StatusCode::UNAUTHORIZED,
            "invalid or missing API key: pass it as 'Authorization: Bearer <key>' or 'x-api-key: <key>'",
            "invalid_request_error",
        ),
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

    /// Refuses every key, counting the checks in progress at once.
    #[derive(Default)]
    struct Counting {
        now: std::sync::atomic::AtomicUsize,
        most: std::sync::atomic::AtomicUsize,
    }

    struct Refuse(Arc<Counting>);

    impl KeyCheck for Refuse {
        fn check(
            &self,
            _presented: Zeroizing<String>,
        ) -> Pin<Box<dyn Future<Output = KeyVerdict> + Send + 'static>> {
            use std::sync::atomic::Ordering::SeqCst;
            let counting = self.0.clone();
            Box::pin(async move {
                let now = counting.now.fetch_add(1, SeqCst) + 1;
                counting.most.fetch_max(now, SeqCst);
                tokio::time::sleep(Duration::from_millis(10)).await;
                counting.now.fetch_sub(1, SeqCst);
                KeyVerdict::Refused
            })
        }
    }

    #[tokio::test]
    async fn guesses_from_many_connections_share_a_few_places() {
        let counting = Arc::new(Counting::default());
        let gate = Gate {
            check: Arc::new(Refuse(counting.clone())),
            places: Arc::new(tokio::sync::Semaphore::new(CONCURRENT_CHECKS)),
        };
        let app = Router::new()
            .route("/", axum::routing::get(|| async { "served" }))
            .layer(middleware::from_fn_with_state(gate, require_key));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let http = reqwest::Client::new();
        let guesses = CONCURRENT_CHECKS * 3;
        let started = std::time::Instant::now();
        let statuses = futures_join(
            (0..guesses)
                .map(|n| {
                    let request = http
                        .get(format!("http://{addr}/"))
                        .bearer_auth(format!("guess-{n}"));
                    async move { request.send().await.unwrap().status().as_u16() }
                })
                .collect(),
        )
        .await;
        assert!(statuses.iter().all(|status| *status == 401), "{statuses:?}");
        assert!(
            counting.most.load(std::sync::atomic::Ordering::SeqCst) <= CONCURRENT_CHECKS,
            "too many checks at once"
        );
        // Each place is held through the delay: three rounds of guesses.
        assert!(
            started.elapsed() >= REFUSAL_DELAY * 3,
            "{:?}",
            started.elapsed()
        );
    }

    async fn futures_join(requests: Vec<impl Future<Output = u16> + Send + 'static>) -> Vec<u16> {
        let tasks: Vec<_> = requests.into_iter().map(tokio::spawn).collect();
        let mut statuses = Vec::new();
        for task in tasks {
            statuses.push(task.await.unwrap());
        }
        statuses
    }

    #[test]
    fn every_api_maps_to_its_own_family() {
        let families: Vec<ApiFamily> = JoshuaApi::ALL.into_iter().map(family).collect();
        assert_eq!(families, ApiFamily::ALL);
    }
}
