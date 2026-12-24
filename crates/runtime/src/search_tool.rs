//! Web search through the user's search services (Brave Search or Exa), as
//! RustyClaw's `web_search` tool does. The bundled `agent206.web` extension
//! offers the `web_search` tool and asks the gateway through its
//! `web_search` host call (D-24); this module checks the call against the
//! chosen service and sends it.
//!
//! The service's key stays in the vault: the broker attaches it for the
//! exact origin the user bound it to, and the gateway only sees the results.
//! A service is chosen by the name the user gave it; with none named, the
//! first configured service answers. Results are pages from the web, so the
//! run engine treats them like any other tool result: credential-shaped text
//! is removed and text addressing the model is flagged before the model
//! reads it.
use crate::gateway::Searcher;
use a206_core::{
    ErrorKind,
    web_search::{SearchApi, SearchConfig},
};
use a206_extensions::abi::{WebResult, WebResults, WebSearchRequest};
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// The tool's name in `agent206.web`, and the name the native tool it
/// replaced had.
pub const SEARCH: &str = "web_search";
/// Results a call returns when it does not say.
const DEFAULT_COUNT: u64 = 5;
/// Most results one call may ask for.
pub const MAX_COUNT: u64 = 10;
/// Longest query, in characters.
pub const MAX_QUERY: usize = 400;
/// Characters kept of a result's title and of its snippet.
const MAX_TITLE: usize = 300;
const MAX_SNIPPET: usize = 1_000;
/// Characters of page text asked of Exa for each result, and kept.
pub const MAX_PAGE_TEXT: usize = 4_000;
/// Brave's `freshness` values: the past day, week, month or year.
const FRESHNESS: [&str; 4] = ["pd", "pw", "pm", "py"];
/// Exa's search modes and categories, from its published API client.
const EXA_TYPES: [&str; 6] = ["auto", "neural", "keyword", "hybrid", "fast", "instant"];
const EXA_CATEGORIES: [&str; 6] = [
    "company",
    "publication",
    "news",
    "personal site",
    "financial report",
    "people",
];

/// Why a `web_search` call failed.
#[derive(Debug, thiserror::Error)]
pub enum SearchToolError {
    #[error("`{0}` is required")]
    Missing(&'static str),
    #[error("`{0}` has the wrong type")]
    Type(&'static str),
    #[error("unknown argument `{0}`")]
    Unknown(String),
    #[error("the query must be 1 to {MAX_QUERY} characters")]
    Query,
    #[error("`count` must be from 1 to {MAX_COUNT}")]
    Count,
    #[error("`{name}` must be one of: {allowed}")]
    Value { name: &'static str, allowed: String },
    #[error("`country` must be a two-letter country code")]
    Country,
    #[error("no search service is named `{name}`; the search services are {known}")]
    UnknownService { name: String, known: String },
    #[error(
        "no search service is configured; the user can add Brave Search, Exa, or SearXNG on the Connections page"
    )]
    NoServices,
    #[error("`{option}` is not supported by {api}; it works with {supported}")]
    NotSupported {
        option: &'static str,
        api: &'static str,
        supported: &'static str,
    },
    #[error("the search service `{service}` has an endpoint the gateway refuses to call")]
    Endpoint {
        service: String,
        #[source]
        source: a206_core::providers::EndpointError,
    },
    #[error("the gateway's settings could not be read")]
    Gateway(#[source] Box<crate::gateway::GatewayError>),
    #[error("searching needs the vault broker, which this platform does not run")]
    NoBroker,
    #[error("the vault broker is not reachable")]
    VaultUnavailable(#[source] a206_broker::ClientError),
    #[error("the vault broker is too old to send {0} keys; restart it with `agent206 vault stop`")]
    BrokerTooOld(&'static str),
    #[error(
        "the gateway is not paired with the vault broker; unlock the vault on a trusted client"
    )]
    NotPaired,
    #[error("the vault broker refused the search")]
    Broker(#[source] a206_broker::ClientError),
    #[error("the vault broker answered with an unexpected reply")]
    UnexpectedReply,
    #[error("the gateway could not make an HTTP client")]
    Client(#[source] crate::provider::ProviderError),
    #[error("{service} could not be reached")]
    Unreachable {
        service: String,
        #[source]
        source: reqwest::Error,
    },
    #[error(
        "{service} refused JSON results (HTTP 403); add json to search.formats in the instance's settings.yml"
    )]
    JsonDisabled { service: String },
    #[error(
        "{service} refused the key (HTTP {status}); check the vault credential and its binding"
    )]
    Rejected { service: String, status: u16 },
    #[error("{service} is limiting requests or the account's quota is used up (HTTP 429)")]
    RateLimited { service: String },
    #[error("{service} answered HTTP {status}")]
    Status { service: String, status: u16 },
    #[error("{service} sent a response that is not the search result it documents")]
    Malformed {
        service: String,
        #[source]
        source: serde_json::Error,
    },
}
impl crate::error::Classified for SearchToolError {
    fn kind(&self) -> Option<ErrorKind> {
        Some(match self {
            Self::Missing(_)
            | Self::Type(_)
            | Self::Unknown(_)
            | Self::Query
            | Self::Count
            | Self::Value { .. }
            | Self::Country
            | Self::NotSupported { .. }
            | Self::Endpoint { .. } => ErrorKind::InvalidRequest,
            Self::UnknownService { .. } | Self::NoServices => ErrorKind::NotFound,
            Self::Gateway(error) => return crate::error::classify(error.as_ref()),
            Self::NoBroker
            | Self::VaultUnavailable(_)
            | Self::BrokerTooOld(_)
            | Self::NotPaired => ErrorKind::Unavailable,
            Self::Broker(error) => return crate::error::classify(error),
            Self::UnexpectedReply | Self::Malformed { .. } => ErrorKind::Protocol,
            Self::Rejected { .. } => ErrorKind::PermissionDenied,
            Self::JsonDisabled { .. } => ErrorKind::Provider,
            Self::Client(error) => return crate::error::classify(error),
            Self::Unreachable { .. } => ErrorKind::Unavailable,
            Self::RateLimited { .. } | Self::Status { .. } => ErrorKind::Provider,
        })
    }
}
pub(crate) type Result<T, E = SearchToolError> = std::result::Result<T, E>;

/// One search the model asked for, checked against the chosen service.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub text: String,
    pub count: u64,
    pub freshness: Option<String>,
    pub country: Option<String>,
    pub category: Option<String>,
    pub mode: Option<String>,
}

/// One result, as the model reads it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Found {
    pub title: Option<String>,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

/// Names the configured services in a `web_search` schema's `service`
/// parameter, so the model can pick one without guessing.
pub fn describe_services(schema: &mut serde_json::Value, services: &[SearchConfig]) {
    let Some(service) = schema
        .get_mut("properties")
        .and_then(|properties| properties.get_mut("service"))
    else {
        return;
    };
    let Some(first) = services.first() else {
        service["description"] = serde_json::Value::from(
            "No search service is configured yet: the user adds one on the Connections page.",
        );
        return;
    };
    let names: Vec<&str> = services.iter().map(|s| s.label.as_str()).collect();
    let listed: Vec<String> = services
        .iter()
        .map(|s| format!("`{}` ({})", s.label, s.api.label()))
        .collect();
    service["description"] = serde_json::Value::from(format!(
        "The search service to use: {}. Without it, `{}` is used.",
        listed.join(", "),
        first.label
    ));
    service["enum"] = serde_json::json!(names);
}

/// Answers the `web_search` host call of the bundled web extension.
pub trait WebSearcher: Send + Sync {
    /// Search on behalf of `on_behalf`'s agent, or of the user when `None`.
    fn search(
        &self,
        request: WebSearchRequest,
        on_behalf: Option<a206_broker::UseFor>,
    ) -> BoxFuture<'_, Result<WebResults>>;
    /// The configured services, in the user's order, so the tool's schema
    /// can name them. Empty when none are configured or they can't be read.
    fn services(&self) -> Vec<SearchConfig>;
}
impl WebSearcher for Searcher {
    fn services(&self) -> Vec<SearchConfig> {
        Searcher::services(self).unwrap_or_else(|error| {
            tracing::warn!(error = %error, "the search services could not be read");
            Vec::new()
        })
    }
    fn search(
        &self,
        request: WebSearchRequest,
        on_behalf: Option<a206_broker::UseFor>,
    ) -> BoxFuture<'_, Result<WebResults>> {
        Box::pin(async move {
            let services = self
                .services()
                .map_err(|e| SearchToolError::Gateway(Box::new(e)))?;
            let (service, query) = parse(&arguments(&request), &services)?;
            let (root, pairing) = self
                .broker()
                .map_err(|e| SearchToolError::Gateway(Box::new(e)))?;
            let found = search(&root, pairing.as_ref(), service, &query, on_behalf).await?;
            Ok(WebResults {
                service: service.label.clone(),
                results: found.into_iter().map(Into::into).collect(),
            })
        })
    }
}
impl From<Found> for WebResult {
    fn from(found: Found) -> Self {
        Self {
            title: found.title,
            url: found.url,
            snippet: found.snippet,
            text: found.text,
            published: found.published,
            author: found.author,
        }
    }
}
/// The host call's fields as the arguments [`parse`] checks.
fn arguments(request: &WebSearchRequest) -> Map<String, Value> {
    let mut args = Map::new();
    args.insert("query".into(), json!(request.query));
    for (name, value) in [
        ("service", &request.service),
        ("freshness", &request.freshness),
        ("country", &request.country),
        ("type", &request.mode),
        ("category", &request.category),
    ] {
        if let Some(value) = value {
            args.insert(name.into(), json!(value));
        }
    }
    if let Some(count) = request.count {
        args.insert("count".into(), json!(count));
    }
    args
}

/// The service and query a call names, refused before anything is sent if
/// an argument is unknown, out of range or not one the service supports.
pub fn parse<'a>(
    args: &Map<String, Value>,
    services: &'a [SearchConfig],
) -> Result<(&'a SearchConfig, Query)> {
    if let Some(key) = args.keys().find(|key| {
        !matches!(
            key.as_str(),
            "query" | "count" | "service" | "freshness" | "country" | "type" | "category"
        )
    }) {
        return Err(SearchToolError::Unknown(key.clone()));
    }
    let words = text(args, "query")?
        .ok_or(SearchToolError::Missing("query"))?
        .trim();
    if words.is_empty() || words.chars().count() > MAX_QUERY {
        return Err(SearchToolError::Query);
    }
    let count = match args.get("count").filter(|v| !v.is_null()) {
        None => DEFAULT_COUNT,
        Some(value) => value.as_u64().ok_or(SearchToolError::Type("count"))?,
    };
    if !(1..=MAX_COUNT).contains(&count) {
        return Err(SearchToolError::Count);
    }
    let service = match text(args, "service")? {
        Some(name) => services.iter().find(|s| s.label == name).ok_or_else(|| {
            SearchToolError::UnknownService {
                name: name.to_owned(),
                known: if services.is_empty() {
                    "none".to_owned()
                } else {
                    services
                        .iter()
                        .map(|s| format!("`{}` ({})", s.label, s.api.label()))
                        .collect::<Vec<_>>()
                        .join(", ")
                },
            }
        })?,
        None => services.first().ok_or(SearchToolError::NoServices)?,
    };
    let only = |option: &'static str, api: SearchApi| -> Result<()> {
        if service.api == api || args.get(option).is_none_or(Value::is_null) {
            return Ok(());
        }
        Err(SearchToolError::NotSupported {
            option,
            api: service.api.label(),
            supported: api.label(),
        })
    };
    only("freshness", SearchApi::Brave)?;
    only("country", SearchApi::Brave)?;
    only("type", SearchApi::Exa)?;
    only("category", SearchApi::Exa)?;
    let freshness = normalize_freshness(text(args, "freshness")?)?;
    let mode = one_of(args, "type", &EXA_TYPES)?;
    let category = one_of(args, "category", &EXA_CATEGORIES)?;
    let country = text(args, "country")?
        .map(|code| {
            if code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic()) {
                Ok(code.to_ascii_uppercase())
            } else {
                Err(SearchToolError::Country)
            }
        })
        .transpose()?;
    Ok((
        service,
        Query {
            text: words.to_owned(),
            count,
            freshness,
            country,
            category,
            mode,
        },
    ))
}

fn text<'a>(args: &'a Map<String, Value>, name: &'static str) -> Result<Option<&'a str>> {
    match args.get(name).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(value) => value.as_str().map(Some).ok_or(SearchToolError::Type(name)),
    }
}

fn normalize_freshness(value: Option<&str>) -> Result<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let lower = value.trim().to_ascii_lowercase();
    let canonical = match lower.as_str() {
        "pd" | "day" | "past_day" => "pd",
        "pw" | "week" | "past_week" => "pw",
        "pm" | "month" | "past_month" => "pm",
        "py" | "year" | "past_year" => "py",
        _ => {
            return Err(SearchToolError::Value {
                name: "freshness",
                allowed: FRESHNESS.join(", "),
            });
        }
    };
    Ok(Some(canonical.to_owned()))
}

fn one_of(
    args: &Map<String, Value>,
    name: &'static str,
    allowed: &[&str],
) -> Result<Option<String>> {
    let Some(value) = text(args, name)? else {
        return Ok(None);
    };
    if allowed.contains(&value) {
        Ok(Some(value.to_owned()))
    } else {
        Err(SearchToolError::Value {
            name,
            allowed: allowed.join(", "),
        })
    }
}

/// The request for `query`: the method, URL and JSON body.
pub fn request(
    service: &SearchConfig,
    query: &Query,
) -> Result<(a206_broker::HttpMethod, url::Url, Option<Value>)> {
    let endpoint = |path: &str| {
        let invalid = |source| SearchToolError::Endpoint {
            service: service.label.clone(),
            source,
        };
        // Settings refuse dot segments; this also covers a hand-edited file.
        if a206_core::web_search::has_dot_segment(&service.base_url) {
            return Err(invalid(a206_core::providers::EndpointError::Escaped));
        }
        let base = a206_core::providers::base_url(&service.base_url).map_err(invalid)?;
        base.join(path)
            .map_err(|e| invalid(a206_core::providers::EndpointError::Url(e)))
    };
    Ok(match service.api {
        SearchApi::Brave => {
            let mut url = endpoint("web/search")?;
            {
                let mut pairs = url.query_pairs_mut();
                pairs.append_pair("q", &query.text);
                pairs.append_pair("count", &query.count.to_string());
                if let Some(country) = &query.country {
                    pairs.append_pair("country", country);
                }
                if let Some(freshness) = &query.freshness {
                    pairs.append_pair("freshness", freshness);
                }
            }
            (a206_broker::HttpMethod::Get, url, None)
        }
        SearchApi::Exa => {
            let mut body = json!({
                "query": query.text,
                "numResults": query.count,
                // Page text is what Exa adds over a keyword search.
                "contents": {"text": {"maxCharacters": MAX_PAGE_TEXT}},
            });
            if let Some(mode) = &query.mode {
                body["type"] = json!(mode);
            }
            if let Some(category) = &query.category {
                body["category"] = json!(category);
            }
            (
                a206_broker::HttpMethod::Post,
                endpoint("search")?,
                Some(body),
            )
        }
        SearchApi::SearXng => {
            let mut url = endpoint("search")?;
            url.query_pairs_mut()
                .append_pair("q", &query.text)
                .append_pair("format", "json");
            (a206_broker::HttpMethod::Get, url, None)
        }
    })
}

#[derive(Deserialize)]
struct BraveResponse {
    #[serde(default)]
    web: Option<BraveWeb>,
}
#[derive(Deserialize)]
struct BraveWeb {
    results: Vec<BraveResult>,
}
#[derive(Deserialize)]
struct BraveResult {
    #[serde(default)]
    title: Option<String>,
    url: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    page_age: Option<String>,
}
#[derive(Deserialize)]
struct ExaResponse {
    results: Vec<ExaResult>,
}
#[derive(Deserialize)]
struct ExaResult {
    #[serde(default)]
    title: Option<String>,
    url: String,
    #[serde(rename = "publishedDate", default)]
    published_date: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Deserialize)]
struct SearXngResponse {
    results: Vec<SearXngResult>,
}
#[derive(Deserialize)]
struct SearXngResult {
    #[serde(default)]
    title: Option<String>,
    url: String,
    #[serde(default)]
    content: Option<String>,
    #[serde(rename = "publishedDate", default)]
    published_date: Option<String>,
}

/// The results in a successful response body, at most `count` of them.
pub fn results(service: &SearchConfig, count: u64, body: &[u8]) -> Result<Vec<Found>> {
    let malformed = |source| SearchToolError::Malformed {
        service: service.label.clone(),
        source,
    };
    let limit = usize::try_from(count).unwrap_or(usize::MAX);
    let present = |value: Option<String>, most: usize| {
        value.map(|v| cut(v.trim(), most)).filter(|v| !v.is_empty())
    };
    Ok(match service.api {
        SearchApi::Brave => {
            let response: BraveResponse = serde_json::from_slice(body).map_err(malformed)?;
            response
                .web
                .map(|web| web.results)
                .unwrap_or_default()
                .into_iter()
                .take(limit)
                .map(|r| Found {
                    title: present(r.title.map(|t| plain(&t)), MAX_TITLE),
                    url: r.url,
                    snippet: present(r.description.map(|d| plain(&d)), MAX_SNIPPET),
                    text: None,
                    published: present(r.page_age, MAX_TITLE),
                    author: None,
                })
                .collect()
        }
        SearchApi::Exa => {
            let response: ExaResponse = serde_json::from_slice(body).map_err(malformed)?;
            response
                .results
                .into_iter()
                .take(limit)
                .map(|r| Found {
                    title: present(r.title, MAX_TITLE),
                    url: r.url,
                    snippet: None,
                    text: present(r.text, MAX_PAGE_TEXT),
                    published: present(r.published_date, MAX_TITLE),
                    author: present(r.author, MAX_TITLE),
                })
                .collect()
        }
        SearchApi::SearXng => {
            let response: SearXngResponse = serde_json::from_slice(body).map_err(malformed)?;
            response
                .results
                .into_iter()
                .take(limit)
                .map(|r| Found {
                    title: present(r.title, MAX_TITLE),
                    url: r.url,
                    snippet: present(r.content, MAX_SNIPPET),
                    text: None,
                    published: present(r.published_date, MAX_TITLE),
                    author: None,
                })
                .collect()
        }
    })
}

/// Brave marks matched words with `<strong>` and escapes entities; the
/// model reads the plain text.
fn plain(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => text.push(c),
            _ => {}
        }
    }
    text.replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// Send `query` to `service`: straight to it when it takes no key, else
/// through the broker, which attaches the key.
async fn search(
    root: &std::path::Path,
    pairing: Option<&a206_core::BrokerPairing>,
    service: &SearchConfig,
    query: &Query,
    on_behalf: Option<a206_broker::UseFor>,
) -> Result<Vec<Found>> {
    if service.api.needs_key() || !service.credential.trim().is_empty() {
        return brokered(root, pairing, service, query, on_behalf).await;
    }
    let (_, url, _) = request(service, query)?;
    let client = crate::provider::client().map_err(SearchToolError::Client)?;
    let response = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|source| SearchToolError::Unreachable {
            service: service.label.clone(),
            source,
        })?;
    let status = response.status().as_u16();
    let body = read_bounded(response)
        .await
        .map_err(|source| SearchToolError::Unreachable {
            service: service.label.clone(),
            source,
        })?;
    answered(service, query, status, &body)
}

/// Most bytes of a search response read.
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
/// The response body, cut at [`MAX_RESPONSE`] (a cut body then fails to
/// parse, which reports the service, rather than filling memory).
async fn read_bounded(mut response: reqwest::Response) -> reqwest::Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        let room = MAX_RESPONSE - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if chunk.len() >= room {
            break;
        }
    }
    Ok(body)
}

/// What a service's HTTP answer means.
fn answered(service: &SearchConfig, query: &Query, status: u16, body: &[u8]) -> Result<Vec<Found>> {
    let service_name = || service.label.clone();
    match status {
        200..=299 => results(service, query.count, body),
        // SearXNG answers 403 for a format its settings do not enable.
        403 if service.api == SearchApi::SearXng && service.credential.trim().is_empty() => {
            Err(SearchToolError::JsonDisabled {
                service: service_name(),
            })
        }
        401 | 403 => Err(SearchToolError::Rejected {
            service: service_name(),
            status,
        }),
        429 => Err(SearchToolError::RateLimited {
            service: service_name(),
        }),
        _ => Err(SearchToolError::Status {
            service: service_name(),
            status,
        }),
    }
}

/// Send `query` to `service` through the broker, which attaches its key.
#[cfg(unix)]
async fn brokered(
    root: &std::path::Path,
    pairing: Option<&a206_core::BrokerPairing>,
    service: &SearchConfig,
    query: &Query,
    on_behalf: Option<a206_broker::UseFor>,
) -> Result<Vec<Found>> {
    use a206_broker::{AuthScheme, Client, ProviderCall, Reply, Request, Role, WireSecret};
    let (method, url, body) = request(service, query)?;
    let (auth, needed) = match service.api {
        SearchApi::Brave => (AuthScheme::SubscriptionToken, a206_broker::SEARCH_VERSION),
        SearchApi::Exa => (AuthScheme::ApiKeyHeader, a206_broker::MIN_BROKER_VERSION),
        SearchApi::SearXng => (AuthScheme::Bearer, a206_broker::MIN_BROKER_VERSION),
    };
    let pairing = pairing.ok_or(SearchToolError::NotPaired)?;
    let mut client = Client::connect(root, Role::Gateway)
        .await
        .map_err(SearchToolError::VaultUnavailable)?;
    // An older broker would skip an agent's access check (AUTH-081).
    let needed = if on_behalf.is_some() {
        needed.max(a206_broker::AGENT_USE_VERSION)
    } else {
        needed
    };
    if client.version() < needed {
        return Err(SearchToolError::BrokerTooOld(service.api.label()));
    }
    client
        .call(Request::GatewayAuth {
            token: WireSecret::new(pairing.expose().to_owned()),
        })
        .await
        .map_err(SearchToolError::Broker)?;
    let reply = client
        .call(Request::Provider(ProviderCall {
            credential: service.credential.clone(),
            method,
            url: url.to_string(),
            auth,
            anthropic_version: None,
            body: body.map(|b| b.to_string().into_bytes()),
            on_behalf,
            msgpack: a206_broker::MsgPack::Off,
            shared: false,
        }))
        .await
        .map_err(SearchToolError::Broker)?;
    let Reply::Provider { status, body, .. } = reply else {
        return Err(SearchToolError::UnexpectedReply);
    };
    answered(service, query, status, &body)
}
#[cfg(not(unix))]
async fn brokered(
    _: &std::path::Path,
    _: Option<&a206_core::BrokerPairing>,
    _: &SearchConfig,
    _: &Query,
    _: Option<a206_broker::UseFor>,
) -> Result<Vec<Found>> {
    Err(SearchToolError::NoBroker)
}

#[cfg(test)]
mod tests {
    use super::*;
    use a206_core::Id;

    fn name() -> String {
        Id::new_v4().simple().to_string()
    }
    fn service(api: SearchApi) -> SearchConfig {
        SearchConfig::new(name(), api, name())
    }
    fn args(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn the_schema_names_the_configured_services_or_where_to_add_one() {
        let services = [service(SearchApi::Brave), service(SearchApi::SearXng)];
        let mut schema = json!({"properties": {"service": {"type": "string"}}});
        describe_services(&mut schema, &services);
        let service = &schema["properties"]["service"];
        assert_eq!(
            service["enum"],
            json!([services[0].label, services[1].label])
        );
        let text = service["description"].as_str().unwrap();
        assert!(
            text.contains(&format!("Without it, `{}`", services[0].label)),
            "{text}"
        );
        assert!(text.contains("SearXNG"), "{text}");

        let mut schema = json!({"properties": {"service": {"type": "string"}}});
        describe_services(&mut schema, &[]);
        let service = &schema["properties"]["service"];
        assert!(service.get("enum").is_none());
        assert!(
            service["description"]
                .as_str()
                .unwrap()
                .contains("Connections")
        );
    }

    #[test]
    fn calls_are_checked_against_the_service_they_go_to() {
        let services = [service(SearchApi::Brave), service(SearchApi::Exa)];
        let words = name();
        let (chosen, query) = parse(&args(json!({"query": words})), &services).unwrap();
        assert_eq!(chosen, &services[0]);
        assert_eq!(
            (query.text.as_str(), query.count),
            (words.as_str(), DEFAULT_COUNT)
        );

        let (chosen, query) = parse(
            &args(json!({"query": words, "service": services[1].label, "category": "news", "count": MAX_COUNT})),
            &services,
        )
        .unwrap();
        assert_eq!(chosen, &services[1]);
        assert_eq!(
            (query.category.as_deref(), query.count),
            (Some("news"), MAX_COUNT)
        );

        // Options of the other service are refused, not silently dropped.
        let refused = parse(
            &args(json!({"query": words, "service": services[1].label, "freshness": "pd"})),
            &services,
        );
        assert!(matches!(
            refused,
            Err(SearchToolError::NotSupported {
                option: "freshness",
                ..
            })
        ));
        let refused = parse(&args(json!({"query": words, "type": "neural"})), &services);
        assert!(matches!(
            refused,
            Err(SearchToolError::NotSupported { option: "type", .. })
        ));

        for (call, expected) in [
            (json!({"query": " "}), "query"),
            (json!({"query": "x".repeat(MAX_QUERY + 1)}), "query"),
            (json!({"query": words, "count": 0}), "count"),
            (json!({"query": words, "count": MAX_COUNT + 1}), "count"),
            (json!({"query": words, "count": "3"}), "type"),
            (json!({"query": words, "freshness": "pa"}), "value"),
            (json!({"query": words, "country": "USA"}), "country"),
            (json!({"query": words, "service": name()}), "service"),
            (json!({"query": words, "page": 2}), "unknown"),
            (json!({}), "missing"),
        ] {
            let error = parse(&args(call.clone()), &services).unwrap_err();
            let kind = match error {
                SearchToolError::Query => "query",
                SearchToolError::Count => "count",
                SearchToolError::Type(_) => "type",
                SearchToolError::Value { .. } => "value",
                SearchToolError::Country => "country",
                SearchToolError::UnknownService { .. } => "service",
                SearchToolError::Unknown(_) => "unknown",
                SearchToolError::Missing(_) => "missing",
                other => panic!("{call}: {other}"),
            };
            assert_eq!(kind, expected, "{call}");
        }
        assert!(matches!(
            parse(&args(json!({"query": words})), &[]),
            Err(SearchToolError::NoServices)
        ));
    }

    #[test]
    fn freshness_accepts_natural_period_names_case_insensitively() {
        let services = [service(SearchApi::Brave)];
        let words = name();
        for (input, expected) in [
            ("pd", "pd"),
            ("DAY", "pd"),
            ("past_day", "pd"),
            ("pw", "pw"),
            ("Week", "pw"),
            ("past_week", "pw"),
            ("pm", "pm"),
            ("month", "pm"),
            ("past_month", "pm"),
            ("py", "py"),
            ("YEAR", "py"),
            ("past_year", "py"),
        ] {
            let (_, query) = parse(
                &args(json!({"query": words, "freshness": input})),
                &services,
            )
            .unwrap();
            assert_eq!(query.freshness.as_deref(), Some(expected), "{input}");
        }
        assert!(matches!(
            parse(
                &args(json!({"query": words, "freshness": "decade"})),
                &services
            ),
            Err(SearchToolError::Value {
                name: "freshness",
                ..
            })
        ));
    }

    #[test]
    fn requests_encode_the_query_for_each_api() {
        let words = format!("{} & {}?", name(), name());
        let query = Query {
            text: words.clone(),
            count: 3,
            freshness: Some("pw".into()),
            country: Some("DE".into()),
            category: None,
            mode: None,
        };
        let brave = service(SearchApi::Brave);
        let (method, url, body) = request(&brave, &query).unwrap();
        assert_eq!(method, a206_broker::HttpMethod::Get);
        assert!(body.is_none());
        assert_eq!(
            url.as_str()
                .strip_prefix(SearchApi::Brave.default_base_url())
                .map(|rest| rest.split('?').next().unwrap()),
            Some("/web/search")
        );
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs,
            [
                ("q".into(), words.clone()),
                ("count".into(), "3".into()),
                ("country".into(), "DE".into()),
                ("freshness".into(), "pw".into())
            ]
        );

        let exa = service(SearchApi::Exa);
        let query = Query {
            mode: Some("neural".into()),
            category: Some("people".into()),
            freshness: None,
            country: None,
            ..query
        };
        let (method, url, body) = request(&exa, &query).unwrap();
        assert_eq!(method, a206_broker::HttpMethod::Post);
        assert_eq!(
            url.as_str(),
            format!("{}/search", SearchApi::Exa.default_base_url())
        );
        assert_eq!(
            body,
            Some(json!({
                "query": words,
                "numResults": 3,
                "contents": {"text": {"maxCharacters": MAX_PAGE_TEXT}},
                "type": "neural",
                "category": "people",
            }))
        );

        let searxng = service(SearchApi::SearXng);
        let (method, url, body) = request(&searxng, &query).unwrap();
        assert_eq!((method, body), (a206_broker::HttpMethod::Get, None));
        assert_eq!(
            url.as_str().split('?').next().unwrap(),
            format!("{}/search", SearchApi::SearXng.default_base_url())
        );
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs,
            [("q".into(), words), ("format".into(), "json".into())]
        );
    }

    #[test]
    fn searxng_results_are_bounded_and_its_refusal_of_json_is_explained() {
        let searxng = SearchConfig {
            credential: String::new(),
            ..service(SearchApi::SearXng)
        };
        let (title, snippet) = (name(), "x".repeat(MAX_SNIPPET + 10));
        let body = json!({"results": [
            {"title": title, "url": "https://a.example/", "content": snippet, "publishedDate": "2026-12-01", "engine": "wikipedia"},
            {"url": "https://b.example/"},
            {"url": "https://c.example/"},
        ]});
        let found = results(&searxng, 2, body.to_string().as_bytes()).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].title.as_deref(), Some(title.as_str()));
        assert_eq!(
            found[0].snippet.as_deref().map(|s| s.chars().count()),
            Some(MAX_SNIPPET + 1)
        );
        assert_eq!(found[1].title, None);
        let query = Query {
            text: name(),
            count: 2,
            freshness: None,
            country: None,
            category: None,
            mode: None,
        };
        assert!(matches!(
            answered(&searxng, &query, 403, b""),
            Err(SearchToolError::JsonDisabled { .. })
        ));
        // Behind a token, a 403 is the token's refusal.
        let tokened = service(SearchApi::SearXng);
        assert!(matches!(
            answered(&tokened, &query, 403, b""),
            Err(SearchToolError::Rejected { .. })
        ));
        // Its options are other services': refused, not dropped.
        assert!(matches!(
            parse(
                &args(json!({"query": name(), "freshness": "pd"})),
                std::slice::from_ref(&searxng)
            ),
            Err(SearchToolError::NotSupported { .. })
        ));
    }

    #[test]
    fn results_are_plain_bounded_and_at_most_the_count() {
        let (title, url, more) = (name(), format!("https://{}.example/", name()), name());
        let brave = service(SearchApi::Brave);
        let body = json!({"web": {"results": [
            {"title": format!("<strong>{title}</strong> &amp; co"), "url": url, "description": "d".repeat(MAX_SNIPPET + 5), "page_age": more},
            {"title": null, "url": format!("{url}{more}")},
            {"url": format!("{url}{title}")},
        ]}});
        let found = results(&brave, 2, &serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(
            found[0].title.as_deref(),
            Some(format!("{title} & co").as_str())
        );
        assert_eq!(
            found[0].snippet.as_ref().unwrap().chars().count(),
            MAX_SNIPPET + 1
        );
        assert_eq!(found[0].published.as_deref(), Some(more.as_str()));
        assert_eq!(found[1].title, None);
        // Brave leaves `web` out when nothing matched.
        assert_eq!(results(&brave, 5, b"{}").unwrap(), vec![]);
        assert!(matches!(
            results(&brave, 5, b"\"results\""),
            Err(SearchToolError::Malformed { .. })
        ));
        // A `web` object without its results is not an empty answer.
        assert!(matches!(
            results(&brave, 5, br#"{"web": {}}"#),
            Err(SearchToolError::Malformed { .. })
        ));

        let exa = service(SearchApi::Exa);
        let body = json!({"results": [{"title": title, "url": url, "text": "t".repeat(MAX_PAGE_TEXT * 2), "author": more, "publishedDate": null}]});
        let found = results(&exa, 5, &serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].text.as_ref().unwrap().chars().count(),
            MAX_PAGE_TEXT + 1
        );
        assert_eq!(found[0].author.as_deref(), Some(more.as_str()));
        assert_eq!(found[0].published, None);
        for body in [&b"{}"[..], br#"{"error": "invalid request"}"#] {
            assert!(matches!(
                results(&exa, 5, body),
                Err(SearchToolError::Malformed { .. })
            ));
        }
    }
}
