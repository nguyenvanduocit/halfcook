//! A direct route to a host: its `ws://` or `wss://` address and a token, written as one connect link
//! (`cove://connect?url=…&token=…`) that `cove-host token add` prints and the app takes.
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, LazyLock};

use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore, pki_types::ServerName};
use url::Url;

use crate::NetError;
use crate::client::Io;

const LINK_PREFIX: &str = "cove://connect";

/// Where a host's direct listener is reached, and the token it admits this client with.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DirectRoute {
    url: Url,
    token: String,
}

impl fmt::Debug for DirectRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectRoute")
            .field("url", &self.url.as_str())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("a connect link starts with {LINK_PREFIX}?")]
    NotALink,
    #[error("the link has no {0}")]
    Missing(&'static str),
    #[error("the address is not a URL: {0}")]
    BadUrl(String),
    #[error("the address must start with ws:// or wss://")]
    BadScheme,
}

impl DirectRoute {
    /// A route to `url` (`ws://` or `wss://` with a host) admitted by `token`.
    pub fn new(url: &str, token: &str) -> Result<DirectRoute, LinkError> {
        let url = Url::parse(url).map_err(|e| LinkError::BadUrl(e.to_string()))?;
        if !matches!(url.scheme(), "ws" | "wss") || url.host_str().is_none() {
            return Err(LinkError::BadScheme);
        }
        if token.is_empty() {
            return Err(LinkError::Missing("token"));
        }
        Ok(DirectRoute {
            url,
            token: token.to_owned(),
        })
    }

    /// The address without the token: how the route is named and shown.
    #[must_use]
    pub fn address(&self) -> &str {
        self.url.as_str()
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    /// The WebSocket URL of `path` (`/api/control`, `/api/data?…`) under this route's address.
    pub(crate) fn endpoint(&self, path: &str) -> String {
        let base = self.url.as_str().trim_end_matches('/');
        format!("{base}{path}")
    }

    /// Opens the TCP connection, with TLS for `wss://` (checked against the public web roots).
    pub(crate) async fn connect(&self) -> Result<Box<dyn Io>, NetError> {
        let host = self.url.host_str().unwrap_or_default().to_owned();
        let port = self.url.port_or_known_default().unwrap_or(443);
        let tcp = tokio::net::TcpStream::connect((host.as_str(), port)).await?;
        tcp.set_nodelay(true)?;
        if self.url.scheme() == "ws" {
            return Ok(Box::new(tcp));
        }
        let name = ServerName::try_from(host.clone())
            .map_err(|e| NetError::Protocol(format!("{host}: {e}")))?;
        let tls = TlsConnector::from(tls_config()?).connect(name, tcp).await?;
        Ok(Box::new(tls))
    }
}

impl fmt::Display for DirectRoute {
    /// The connect link. It carries the token: treat it like a password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut link = Url::parse(LINK_PREFIX).map_err(|_| fmt::Error)?;
        link.query_pairs_mut()
            .append_pair("url", self.url.as_str())
            .append_pair("token", &self.token);
        f.write_str(link.as_str())
    }
}

impl FromStr for DirectRoute {
    type Err = LinkError;

    fn from_str(s: &str) -> Result<DirectRoute, LinkError> {
        let s = s.trim();
        if !s.starts_with(&format!("{LINK_PREFIX}?")) {
            return Err(LinkError::NotALink);
        }
        let link = Url::parse(s).map_err(|e| LinkError::BadUrl(e.to_string()))?;
        let find = |key: &'static str| {
            link.query_pairs()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.into_owned())
                .ok_or(LinkError::Missing(key))
        };
        DirectRoute::new(&find("url")?, &find("token")?)
    }
}

/// One TLS client configuration for every `wss://` route: the public web roots, no client certificate.
fn tls_config() -> Result<Arc<ClientConfig>, NetError> {
    static CONFIG: LazyLock<Result<Arc<ClientConfig>, String>> = LazyLock::new(|| {
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .map(|b| Arc::new(b.with_root_certificates(roots).with_no_client_auth()))
            .map_err(|e| e.to_string())
    });
    CONFIG.clone().map_err(NetError::Protocol)
}

