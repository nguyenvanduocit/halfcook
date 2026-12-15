//! The other cove hosts this host can reach, and one kept-alive control connection to each.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cove_net::{Control, Dialer, Node, Resilient};

use crate::agents::AgentError;

/// Every tailnet node whose name starts with this is a cove host.
pub const HOST_PREFIX: &str = "cove-host-";

/// How long a peer may take to answer before it counts as unreachable.
pub const REACH_TIMEOUT: Duration = Duration::from_secs(10);

/// Where the other hosts come from.
pub enum Discovery {
    /// The tailnet's peers named `cove-host-…`, reached through this host's own node.
    Tailnet,
    /// A fixed list (tests, or a host without a node).
    Fixed(Vec<(String, Dialer)>),
}

pub struct Peers {
    discovery: Discovery,
    conns: Mutex<HashMap<String, Resilient>>,
}

impl Peers {
    #[must_use]
    pub fn new(discovery: Discovery) -> Peers {
        Peers {
            discovery,
            conns: Mutex::new(HashMap::new()),
        }
    }

    /// Names of the other cove hosts, sorted; empty when the node is down.
    pub async fn hosts(&self, node: Option<&Node>, self_name: &str) -> Vec<String> {
        let mut names: Vec<String> = match &self.discovery {
            Discovery::Fixed(list) => list.iter().map(|(n, _)| n.clone()).collect(),
            Discovery::Tailnet => match node {
                Some(node) => match node.peers().await {
                    Ok(peers) => peers
                        .into_iter()
                        .map(|p| p.hostname)
                        .filter(|n| n.starts_with(HOST_PREFIX) && n.len() > HOST_PREFIX.len())
                        .collect(),
                    Err(e) => {
                        tracing::warn!(error = %e, "cannot list tailnet peers");
                        vec![]
                    }
                },
                None => vec![],
            },
        };
        names.retain(|n| n != self_name);
        names.sort();
        names.dedup();
        names
    }

    /// The kept-alive connection to `host`, opened on first use.
    pub fn connection(&self, node: Option<Arc<Node>>, host: &str) -> Result<Resilient, AgentError> {
        let mut conns = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(r) = conns.get(host) {
            return Ok(r.clone());
        }
        let dialer = match &self.discovery {
            Discovery::Fixed(list) => list
                .iter()
                .find(|(n, _)| n == host)
                .map(|(_, d)| d.clone())
                .ok_or_else(|| AgentError::Unreachable(host.to_owned()))?,
            Discovery::Tailnet => {
                let node = node.ok_or_else(|| AgentError::Unreachable(host.to_owned()))?;
                Dialer::Tailnet(node, host.to_owned())
            }
        };
        let r = Resilient::start(dialer);
        conns.insert(host.to_owned(), r.clone());
        Ok(r)
    }

    /// The current control connection to `host`, or `Unreachable` after `REACH_TIMEOUT`.
    pub async fn control(
        &self,
        node: Option<Arc<Node>>,
        host: &str,
    ) -> Result<Arc<Control>, AgentError> {
        let r = self.connection(node, host)?;
        match tokio::time::timeout(REACH_TIMEOUT, r.control()).await {
            Ok(Ok(c)) => Ok(c),
            _ => Err(AgentError::Unreachable(host.to_owned())),
        }
    }
}
