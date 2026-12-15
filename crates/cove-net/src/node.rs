//! The program's own Tailscale node (tailscale-rs), with its keys in the state directory.
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use tailscale::{Config, Device, NodeInfo};

use crate::NetError;

pub enum AuthState {
    Authorized,
    /// Open this URL in a browser to sign the node in.
    NeedsLogin(url::Url),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub hostname: String,
    pub tailnet: Option<String>,
    pub ipv4: Ipv4Addr,
}

impl From<NodeInfo> for Peer {
    fn from(n: NodeInfo) -> Self {
        Peer {
            hostname: n.hostname,
            tailnet: n.tailnet,
            ipv4: n.tailnet_address.ipv4.addr(),
        }
    }
}

pub struct Node {
    device: Device,
    hostname: String,
}

impl Node {
    /// Key file of the node stored under `state_dir`.
    #[must_use]
    pub fn key_file(state_dir: &Path) -> PathBuf {
        state_dir.join("tailscale").join("keys.json")
    }

    /// Starts the node. Keys persist in `<state_dir>/tailscale/keys.json` (0600); `auth_key` signs a new
    /// node in without a browser.
    pub async fn start(
        state_dir: &Path,
        hostname: &str,
        auth_key: Option<String>,
    ) -> Result<Node, NetError> {
        let key_file = Self::key_file(state_dir);
        if let Some(dir) = key_file.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let mut config = Config::default_with_key_file(&key_file).await?;
        config.requested_hostname = Some(hostname.to_owned());
        config.client_name = Some("cove".to_owned());
        let device = new_device(config, auth_key).await?;
        Ok(Node {
            device,
            hostname: hostname.to_owned(),
        })
    }

    /// Waits until the control server answers, then reports whether the node is signed in.
    pub async fn auth_state(&self) -> Result<AuthState, NetError> {
        Ok(match self.device.is_authorized().await? {
            tailscale::AuthState::Authorized => AuthState::Authorized,
            tailscale::AuthState::NotAuthorized(url) => AuthState::NeedsLogin(url),
        })
    }

    /// Polls until the node is signed in.
    pub async fn wait_authorized(&self, poll: Duration) -> Result<(), NetError> {
        loop {
            if let AuthState::Authorized = self.auth_state().await? {
                return Ok(());
            }
            tokio::time::sleep(poll).await;
        }
    }

    pub async fn ipv4(&self) -> Result<Ipv4Addr, NetError> {
        Ok(self.device.ipv4_addr().await?)
    }

    /// Name of the tailnet this node belongs to, once signed in.
    pub async fn tailnet(&self) -> Result<Option<String>, NetError> {
        Ok(self.device.self_node().await?.tailnet)
    }

    /// Every peer of the tailnet, once control has sent the first peer list.
    pub async fn peers(&self) -> Result<Vec<Peer>, NetError> {
        Ok(self
            .device
            .peers()
            .await?
            .into_iter()
            .map(Peer::from)
            .collect())
    }

    /// The name control assigned to this node: the requested name, or a de-duplicated one
    /// (`cove-host-mac-1`). Peers see this name as the caller's hostname.
    pub async fn assigned_name(&self) -> Result<String, NetError> {
        Ok(self.device.self_node().await?.hostname)
    }

    pub async fn peer_by_name(&self, name: &str) -> Result<Option<Peer>, NetError> {
        Ok(self.device.peer_by_name(name).await?.map(Peer::from))
    }

    pub async fn peer_by_ip(&self, ip: IpAddr) -> Result<Option<Peer>, NetError> {
        Ok(self.device.peer_by_tailnet_ip(ip).await?.map(Peer::from))
    }

    #[must_use]
    pub fn device(&self) -> &Device {
        &self.device
    }

    #[must_use]
    pub fn hostname(&self) -> &str {
        &self.hostname
    }

    /// Stops the node's runtime.
    pub async fn shutdown(self) {
        let _ = self.device.shutdown(Some(Duration::from_secs(5))).await;
    }
}

/// `Device::new` behind a plain function returning a boxed future, so its body (the whole tailscale-rs
/// runtime) is compiled once, here. An upstream `async fn` awaited directly is compiled in the crate that
/// polls it, which put tailscale-rs into every rebuild of the app crate.
fn new_device(
    config: Config,
    auth_key: Option<String>,
) -> Pin<Box<dyn Future<Output = Result<Device, tailscale::Error>> + Send>> {
    Box::pin(async move { Device::new(&config, auth_key).await })
}
