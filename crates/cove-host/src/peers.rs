//! The other cove hosts this host can reach, and one kept-alive control connection to each.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use cove_net::{Control, Dialer, Node, Resilient};

use crate::agents::AgentError;

/// Every tailnet node whose name starts with this is a cove host.
pub const HOST_PREFIX: &str = "cove-host-";

/// The reach timeout a real host runs with (see `Peers::reach_timeout`).
pub const REACH_TIMEOUT: Duration = Duration::from_secs(10);

/// How long to wait on this host's own node (peer list, assigned name). It answers only once control
/// has sent a netmap, which never comes while the node is not signed in.
pub const NODE_TIMEOUT: Duration = Duration::from_secs(2);

/// Where the other hosts come from.
pub enum Discovery {
    /// The tailnet's peers named `cove-host-…`, reached through this host's own node.
    Tailnet,
    /// A fixed list (tests, or a host without a node).
    Fixed(Vec<(String, Dialer)>),
}

pub struct Peers {
    discovery: Discovery,
    reach_timeout: Duration,
    conns: Mutex<HashMap<String, Resilient>>,
}

impl Peers {
    #[must_use]
    pub fn new(discovery: Discovery, reach_timeout: Duration) -> Peers {
        Peers {
            discovery,
            reach_timeout,
            conns: Mutex::new(HashMap::new()),
        }
    }

    /// How long a peer may take to answer before it counts as unreachable.
    #[must_use]
    pub fn reach_timeout(&self) -> Duration {
        self.reach_timeout
    }

    fn conns(&self) -> std::sync::MutexGuard<'_, HashMap<String, Resilient>> {
        self.conns.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Names of the other cove hosts, sorted; empty when the node is down or not signed in.
    pub async fn hosts(&self, node: Option<&Node>, self_name: &str) -> Vec<String> {
        let mut names: Vec<String> = match (&self.discovery, node) {
            (Discovery::Fixed(list), _) => list.iter().map(|(n, _)| n.clone()).collect(),
            (Discovery::Tailnet, None) => vec![],
            (Discovery::Tailnet, Some(node)) => {
                match tokio::time::timeout(NODE_TIMEOUT, node.peers()).await {
                    Ok(Ok(peers)) => peers
                        .into_iter()
                        .map(|p| p.hostname)
                        .filter(|n| n.starts_with(HOST_PREFIX) && n.len() > HOST_PREFIX.len())
                        .collect(),
                    Ok(Err(e)) => {
                        tracing::warn!(error = %e, "cannot list tailnet peers");
                        vec![]
                    }
                    Err(_) => vec![],
                }
            }
        };
        names.retain(|n| n != self_name);
        names.sort();
        names.dedup();
        names
    }

    /// Drops every connection (each ends with its last handle), e.g. before the node goes away.
    pub fn clear(&self) {
        self.conns().clear();
    }

    /// The kept-alive connection to `host`, opened on first use. Only cove hosts of the tailnet (or
    /// of the fixed list) get one, so a mistyped name never starts a connection.
    pub async fn connection(
        &self,
        node: Option<Arc<Node>>,
        host: &str,
    ) -> Result<Resilient, AgentError> {
        if let Some(r) = self.conns().get(host) {
            return Ok(r.clone());
        }
        let unreachable = || AgentError::Unreachable(host.to_owned());
        let dialer = match &self.discovery {
            Discovery::Fixed(list) => list
                .iter()
                .find(|(n, _)| n == host)
                .map(|(_, d)| d.clone())
                .ok_or_else(unreachable)?,
            Discovery::Tailnet => {
                let node = node.ok_or_else(unreachable)?;
                let known = host.starts_with(HOST_PREFIX)
                    && matches!(
                        tokio::time::timeout(NODE_TIMEOUT, node.peer_by_name(host)).await,
                        Ok(Ok(Some(_)))
                    );
                if !known {
                    return Err(unreachable());
                }
                Dialer::Tailnet(node, host.to_owned())
            }
        };
        Ok(self
            .conns()
            .entry(host.to_owned())
            .or_insert_with(|| Resilient::start(dialer))
            .clone())
    }

    /// The current control connection to `host`, or `Unreachable` after the reach timeout.
    pub async fn control(
        &self,
        node: Option<Arc<Node>>,
        host: &str,
    ) -> Result<Arc<Control>, AgentError> {
        let r = self.connection(node, host).await?;
        match tokio::time::timeout(self.reach_timeout, r.control()).await {
            Ok(Ok(c)) => Ok(c),
            _ => Err(AgentError::Unreachable(host.to_owned())),
        }
    }
}
