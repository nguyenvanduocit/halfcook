//! Finding cove hosts on the tailnet: the system Tailscale's peer list (`tailscale status --json`), whose
//! peers named `cove-host-…` are cove hosts. tailscale-rs has no peer list, so this reads the CLI's.
use std::process::Command;

use serde_json::Value;

/// The name every cove host's Tailscale node starts with.
pub const PREFIX: &str = "cove-host-";

/// Where the Tailscale CLI may be: on `PATH`, Homebrew's, then the one inside Tailscale.app.
const CLIS: [&str; 4] = [
    "tailscale",
    "/opt/homebrew/bin/tailscale",
    "/usr/local/bin/tailscale",
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
];

/// The cove hosts among the peers of a `tailscale status --json` output, online or not, sorted, each once.
pub fn cove_hosts(status: &str) -> Result<Vec<String>, String> {
    let v: Value = serde_json::from_str(status).map_err(|e| format!("tailscale status: {e}"))?;
    let mut names: Vec<String> = v
        .get("Peer")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|peers| peers.values())
        .filter_map(|p| p.get("HostName").and_then(Value::as_str))
        .filter(|n| n.starts_with(PREFIX) && n.len() > PREFIX.len())
        .map(str::to_owned)
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// Runs `tailscale status --json` with the first CLI that answers; why none did otherwise. Blocks.
pub fn status_json() -> Result<String, String> {
    let mut why = Vec::new();
    for cli in CLIS {
        match Command::new(cli).args(["status", "--json"]).output() {
            Ok(out) if out.status.success() => {
                return String::from_utf8(out.stdout).map_err(|e| e.to_string());
            }
            Ok(out) => why.push(format!(
                "{cli}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )),
            Err(e) => why.push(format!("{cli}: {e}")),
        }
    }
    Err(why.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_cove_hosts_among_peers() {
        let status = r#"{
            "Self": {"HostName": "cove-host-this-mac"},
            "Peer": {
                "nodekey:a": {"HostName": "cove-host-mac-mini", "Online": true},
                "nodekey:b": {"HostName": "iphone", "Online": true},
                "nodekey:c": {"HostName": "cove-host-old-laptop", "Online": false},
                "nodekey:d": {"HostName": "cove-host-"},
                "nodekey:e": {"Online": true}
            }
        }"#;
        assert_eq!(
            cove_hosts(status).unwrap(),
            ["cove-host-mac-mini", "cove-host-old-laptop"]
        );
        assert_eq!(
            cove_hosts(r#"{"Peer": null}"#).unwrap(),
            Vec::<String>::new()
        );
        assert!(cove_hosts("not json").is_err());
    }
}
