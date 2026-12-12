//! Remote MCP servers: every exchange goes through the vault broker, which
//! attaches the server's credential for its exact origin (INT-031).
use super::super::Paired;
use crate::provider::ProviderError;
use a206_mcp::http::{Answer, Carrier, Exchange};
use futures_util::future::BoxFuture;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// Sends a remote server's exchanges through the broker, each on its own
/// paired connection, under the gateway's pairing at the time it is sent.
pub(super) struct BrokerCarrier {
    pub(super) root: PathBuf,
    pub(super) pairing: Arc<Mutex<Option<Paired>>>,
    pub(super) credential: Option<String>,
}

impl BrokerCarrier {
    #[cfg(unix)]
    fn pairing(&self) -> Option<a206_core::BrokerPairing> {
        match self.pairing.lock() {
            Ok(paired) => paired.as_ref().map(|paired| paired.pairing.clone()),
            // A poisoned pairing is no pairing: the exchange is refused as
            // unpaired rather than sent under a pairing that may be stale.
            Err(_) => None,
        }
    }
}

impl Carrier for BrokerCarrier {
    type Error = ProviderError;
    #[cfg(unix)]
    fn send(
        &self,
        exchange: Exchange,
    ) -> BoxFuture<'static, Result<Answer<ProviderError>, ProviderError>> {
        use a206_mcp::http::{Bytes, Method};
        use futures_util::StreamExt;
        let call = a206_broker::McpCall {
            credential: self.credential.clone(),
            method: match exchange.method {
                Method::Post => a206_broker::McpMethod::Post,
                Method::Get => a206_broker::McpMethod::Get,
                Method::Delete => a206_broker::McpMethod::Delete,
            },
            url: exchange.url,
            session: exchange.session,
            headers: exchange.headers,
            body: exchange.body,
        };
        let (root, pairing) = (self.root.clone(), self.pairing());
        Box::pin(async move {
            let exchange = crate::provider::mcp_exchange(&root, pairing.as_ref(), call).await?;
            let (status, content_type, session) = (
                exchange.status(),
                exchange.content_type().map(str::to_owned),
                exchange.session().map(str::to_owned),
            );
            // Dropping the stream drops the broker connection, which
            // abandons the upstream request.
            let body = futures_util::stream::try_unfold(exchange, |mut exchange| async move {
                Ok(exchange
                    .next()
                    .await
                    .map_err(ProviderError::Broker)?
                    .map(|bytes| (Bytes::from(bytes), exchange)))
            })
            .boxed();
            Ok(Answer {
                status,
                content_type,
                session,
                body,
            })
        })
    }
    #[cfg(not(unix))]
    fn send(
        &self,
        _: Exchange,
    ) -> BoxFuture<'static, Result<Answer<ProviderError>, ProviderError>> {
        Box::pin(async { Err(ProviderError::NoBroker) })
    }
}

/// See `McpClient::agent_may_spend`.
#[cfg(unix)]
pub(super) async fn agent_use(
    root: &std::path::Path,
    pairing: Option<a206_core::BrokerPairing>,
    credential: String,
    destination: String,
    on_behalf: a206_broker::UseFor,
) -> crate::gateway::Result<()> {
    Ok(
        crate::provider::agent_use(root, pairing.as_ref(), credential, destination, on_behalf)
            .await?,
    )
}
#[cfg(not(unix))]
pub(super) async fn agent_use(
    _: &std::path::Path,
    _: Option<a206_core::BrokerPairing>,
    _: String,
    _: String,
    _: a206_broker::UseFor,
) -> crate::gateway::Result<()> {
    Err(ProviderError::NoBroker.into())
}
