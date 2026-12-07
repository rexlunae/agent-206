//! The web client's requests to its bridge and the browser session that
//! authorizes them.
use crate::sign_in;
use a206_core::{ErrorKind, ErrorReport, Ignore};
use uuid::Uuid;
pub(crate) fn unavailable(message: impl Into<String>) -> ErrorReport {
    ErrorReport::new(ErrorKind::Unavailable, message)
}
pub(crate) fn captured(
    kind: ErrorKind,
) -> impl Fn(&(dyn std::error::Error + 'static)) -> ErrorReport {
    move |error| ErrorReport::capture(error, |_| Some(kind))
}
pub(crate) async fn web_request<T: serde::Serialize, R: serde::de::DeserializeOwned>(
    path: &str,
    body: T,
) -> Result<R, ErrorReport> {
    let bearer =
        web_session().map_err(|message| ErrorReport::new(ErrorKind::PermissionDenied, message))?;
    web_post(path, body, Some(bearer)).await
}
/// Post one MessagePack request to the bridge, with this browser's bearer
/// when it has one (sign-in needs none).
pub(crate) async fn web_post<T: serde::Serialize, R: serde::de::DeserializeOwned>(
    path: &str,
    body: T,
    bearer: Option<String>,
) -> Result<R, ErrorReport> {
    let request = a206_protocol::Request {
        id: Uuid::new_v4(),
        body,
    };
    let origin = web_sys::window()
        .ok_or_else(|| unavailable("browser window unavailable"))?
        .location()
        .origin()
        .map_err(|_| unavailable("browser origin unavailable"))?;
    let mut post = reqwest::Client::new()
        .post(format!("{origin}{path}"))
        .header("Content-Type", "application/msgpack");
    if let Some(bearer) = &bearer {
        post = post.bearer_auth(bearer);
    }
    let response = post
        .body(a206_protocol::encode(&request).map_err(|e| captured(ErrorKind::Protocol)(&e))?)
        .send()
        .await
        .map_err(|e| captured(ErrorKind::Unavailable)(&e))?;
    // A failed gateway control carries its structured report as the body.
    if response.status().as_u16() == 409 {
        return Err(decode_response::<ErrorReport>(&request.id, response).await?);
    }
    if !response.status().is_success() {
        if matches!(response.status().as_u16(), 404 | 405) {
            return Err(ErrorReport::new(
                ErrorKind::Protocol,
                "This web server does not provide the current app controls. Restart the Agent 206 web server from the current build, then open its authorization URL.",
            ));
        }
        if matches!(response.status().as_u16(), 401 | 403) {
            // A restarted bridge issues a new bearer and sessions expire; drop
            // the stale one so the next authorization or sign-in replaces it.
            if let Some(bearer) = &bearer {
                forget_web_session(bearer);
            }
            return Err(ErrorReport::new(
                ErrorKind::PermissionDenied,
                if sign_in::network() {
                    "Your sign-in has ended. Sign in again with a code from your authenticator app."
                } else {
                    "This browser is not authorized for the running web bridge. Open the authorization URL printed by `agent206 web`; restart it for a new link if that one was already used."
                },
            ));
        }
        return Err(unavailable(format!(
            "web gateway returned {}",
            response.status()
        )));
    }
    decode_response(&request.id, response).await
}
pub(crate) async fn decode_response<R: serde::de::DeserializeOwned>(
    id: &Uuid,
    response: reqwest::Response,
) -> Result<R, ErrorReport> {
    let bytes = response
        .bytes()
        .await
        .map_err(|e| captured(ErrorKind::Unavailable)(&e))?;
    let mut decoder = a206_protocol::Decoder::default();
    let mut replies = decoder
        .feed::<a206_protocol::Response<R>>(&bytes)
        .map_err(|e| captured(ErrorKind::Protocol)(&e))?;
    decoder
        .finish()
        .map_err(|e| captured(ErrorKind::Protocol)(&e))?;
    if replies.len() != 1 {
        return Err(ErrorReport::new(
            ErrorKind::Protocol,
            "invalid gateway response",
        ));
    }
    let response = replies.remove(0);
    if response.id != *id {
        return Err(ErrorReport::new(
            ErrorKind::Protocol,
            "gateway response id mismatch",
        ));
    }
    Ok(response.body)
}
/// The bridge bearer is shared by every tab of this exact origin (scheme, host and
/// port) and dies with the bridge process, so it lives in origin-scoped local
/// storage: per-tab session storage stranded new tabs because the bootstrap link
/// is one-use.
pub(crate) fn web_storage() -> Result<web_sys::Storage, String> {
    web_sys::window()
        .ok_or("browser unavailable")?
        .local_storage()
        .map_err(|_| "browser storage unavailable")?
        .ok_or_else(|| "browser storage unavailable".into())
}
/// Forget a rejected bearer, unless another tab has already stored a newer one.
pub(crate) fn forget_web_session(rejected: &str) {
    if let Ok(storage) = web_storage()
        && storage.get_item("a206.session").ok().flatten().as_deref() == Some(rejected)
    {
        // If storage refuses, the stale bearer is rejected again and replaced
        // by the next authorization link; nothing more can be done here.
        storage.remove_item("a206.session").ignore();
    }
}
pub(crate) fn web_session() -> Result<String, String> {
    let window = web_sys::window().ok_or("browser unavailable")?;
    let storage = web_storage()?;
    let fragment = window
        .location()
        .hash()
        .map_err(|_| "session URL unavailable")?;
    if let Some(token) = fragment.strip_prefix("#a206=") {
        store_web_session(token)?;
        let history = window
            .history()
            .map_err(|_| "browser history unavailable")?;
        let route = format!(
            "{}{}",
            window
                .location()
                .pathname()
                .map_err(|_| "session path unavailable")?,
            window
                .location()
                .search()
                .map_err(|_| "session query unavailable")?,
        );
        history
            .replace_state_with_url(
                &history.state().map_err(|_| "browser history unavailable")?,
                "",
                Some(&route),
            )
            .map_err(|_| "could not clear session URL")?;
    }
    storage
        .get_item("a206.session")
        .map_err(|_| "browser storage unavailable")?
        .ok_or_else(|| {
            if sign_in::network() {
                "Sign in with a code from your authenticator app.".into()
            } else {
                "Open the authorization URL printed by `agent206 web` to connect this browser."
                    .into()
            }
        })
}
/// Keep a bearer from the authorization link or a sign-in.
pub(crate) fn store_web_session(token: &str) -> Result<(), String> {
    if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid browser session".into());
    }
    web_storage()?
        .set_item("a206.session", token)
        .map_err(|_| "browser storage unavailable".into())
}
