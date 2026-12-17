//! Claude accounts that sessions are spread over.
//!
//! `accounts.json` in the state directory (mode 0600) lists each account's id, name and OAuth token
//! (from `claude setup-token`). It is the source of truth and is read again on every `claude`
//! start, so `cove-host account add|remove` takes effect without a restart. `accounts-removed.json` beside it
//! records when each id was removed, so the pool's token sync spreads a removal instead of bringing the account
//! back from another host. The accounts file also keeps each
//! account's health on this host (token rejected, rate limited until), so a daemon restart does not hand
//! sessions to an account it already found dead; health is never shared with other hosts. Load lives
//! only in the daemon's memory. With no accounts, `claude` uses the host's own login.
use std::collections::BTreeMap;
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use claude_code_agent::multi_account::{AccountConfig, AccountManager};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// How long an account rests after a rate limit that names no reset time.
pub const DEFAULT_COOLDOWN: Duration = Duration::from_secs(60);

/// The env variable the CLI reads its OAuth token from.
const TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// Login variables that would compete with the chosen account's token.
const AUTH_ENV: [&str; 4] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    TOKEN_ENV,
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
];

#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    #[error("account id must be 1-64 characters of a-z, 0-9, '-' or '_'")]
    InvalidId,
    #[error("the token is empty or contains whitespace")]
    InvalidToken,
    #[error("could not register the local accounts with the Claude SDK")]
    Registration,
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: {source}", path.display())]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
}

/// One configured account. Has no `Debug`, so the token cannot end up in a log line.
#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub name: String,
    token: String,
    /// Unix seconds of the last `account add`; between two working tokens of an id, the newer wins.
    #[serde(default)]
    updated_at: u64,
    /// The CLI rejected this token on this host. A new token replaces the whole record, clearing it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    rejected: bool,
    /// Unix seconds this account rests until after a rate limit on this host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rate_limited_until: Option<u64>,
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

impl Account {
    pub fn new(id: &str, name: &str, token: &str) -> Result<Account, AccountError> {
        if !valid_id(id) {
            return Err(AccountError::InvalidId);
        }
        if token.is_empty() || token.chars().any(char::is_whitespace) {
            return Err(AccountError::InvalidToken);
        }
        Ok(Account {
            id: id.to_owned(),
            name: if name.is_empty() { id } else { name }.to_owned(),
            token: token.to_owned(),
            updated_at: unix_secs(SystemTime::now()),
            rejected: false,
            rate_limited_until: None,
        })
    }

    fn shared(&self, valid: bool) -> cove_proto::SharedAccount {
        cove_proto::SharedAccount {
            id: self.id.clone(),
            name: self.name.clone(),
            token: self.token.clone(),
            updated_at: self.updated_at,
            valid,
            removed: false,
        }
    }

    fn from_shared(shared: &cove_proto::SharedAccount) -> Result<Account, AccountError> {
        let mut account = Account::new(&shared.id, &shared.name, &shared.token)?;
        account.updated_at = shared.updated_at;
        Ok(account)
    }

    fn fingerprint(&self) -> [u8; 32] {
        Sha256::digest(self.token.as_bytes()).into()
    }
}

fn unix_secs(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Inserts `account`, replacing the one with the same id (how a token is rotated).
#[must_use]
pub fn upsert(mut accounts: Vec<Account>, account: Account) -> Vec<Account> {
    match accounts.iter_mut().find(|a| a.id == account.id) {
        Some(slot) => *slot = account,
        None => accounts.push(account),
    }
    accounts
}

/// Unix seconds each id was removed at. An account stays only while its `updated_at` is later than its
/// removal, so adding an id again, on any host, brings it back.
pub type Removals = BTreeMap<String, u64>;

fn outlives(removals: &Removals, id: &str, updated_at: u64) -> bool {
    removals.get(id).is_none_or(|&at| updated_at > at)
}

/// Drops `id` and records its removal at `now`.
#[must_use]
pub fn remove(
    accounts: Vec<Account>,
    mut removals: Removals,
    id: &str,
    now: SystemTime,
) -> (Vec<Account>, Removals) {
    removals.insert(id.to_owned(), unix_secs(now));
    let accounts = accounts.into_iter().filter(|a| a.id != id).collect();
    (accounts, removals)
}

/// The accounts and removals after a merge; `changed` says whether either differs from the local files.
pub struct Merged {
    pub accounts: Vec<Account>,
    pub removals: Removals,
    pub changed: bool,
}

/// Applies the other hosts' removals, then takes each incoming token that beats the local one. A removal
/// drops every account added before it, here and on later syncs. A token the sender saw rejected never
/// wins; a working token beats a rejected local one; between two working tokens the newer `updated_at`
/// wins, with the token's fingerprint breaking ties so every host settles on the same token.
#[must_use]
pub fn merge(
    mut local: Vec<Account>,
    mut removals: Removals,
    incoming: &[cove_proto::SharedAccount],
    rejected: impl Fn(&Account) -> bool,
) -> Merged {
    let mut changed = false;
    for shared in incoming.iter().filter(|s| s.removed && valid_id(&s.id)) {
        if removals
            .get(&shared.id)
            .is_none_or(|&at| shared.updated_at > at)
        {
            removals.insert(shared.id.clone(), shared.updated_at);
            changed = true;
        }
    }
    let before = local.len();
    local.retain(|a| outlives(&removals, &a.id, a.updated_at));
    changed |= local.len() != before;
    for shared in incoming.iter().filter(|s| s.valid && !s.removed) {
        let Ok(candidate) = Account::from_shared(shared) else {
            continue;
        };
        if !outlives(&removals, &candidate.id, candidate.updated_at) {
            continue;
        }
        let wins = match local.iter().find(|a| a.id == candidate.id) {
            None => true,
            Some(current) if current.token == candidate.token => false,
            Some(current) if rejected(current) => true,
            Some(current) => {
                (candidate.updated_at, candidate.fingerprint())
                    > (current.updated_at, current.fingerprint())
            }
        };
        if wins {
            local = upsert(local, candidate);
            changed = true;
        }
    }
    Merged {
        accounts: local,
        removals,
        changed,
    }
}

/// An account as `choose` sees it: load from memory, health from the file and the SDK.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// `claude` processes running on it now.
    pub in_use: usize,
    /// Rate limited until then.
    pub cooldown_until: Option<SystemTime>,
    /// The token the CLI rejected; a different token for the same id is usable again.
    pub rejected: Option<[u8; 32]>,
}

/// The outcome of choosing an account for a new `claude` process.
#[derive(Debug, PartialEq, Eq)]
pub enum Choice<'a> {
    /// No accounts configured: use the host's own login.
    HostLogin,
    /// The least loaded usable account (file order breaks ties).
    Use(&'a str),
    /// Every account is rate limited or rejected. `retry_at` is the earliest cooldown end, if any.
    Exhausted { retry_at: Option<SystemTime> },
}

/// Picks `prefer` when it is usable, else the usable account with the fewest running processes.
#[must_use]
pub fn choose<'a>(
    accounts: &'a [Account],
    usage: &BTreeMap<String, Usage>,
    now: SystemTime,
    prefer: Option<&str>,
) -> Choice<'a> {
    if accounts.is_empty() {
        return Choice::HostLogin;
    }
    let unused = Usage::default();
    let of = |a: &Account| usage.get(&a.id).unwrap_or(&unused);
    let rejected = |a: &Account| of(a).rejected == Some(a.fingerprint());
    let cooling = |a: &Account| of(a).cooldown_until.is_some_and(|t| t > now);
    accounts
        .iter()
        .filter(|a| !rejected(a) && !cooling(a))
        .min_by_key(|a| (prefer != Some(a.id.as_str()), of(a).in_use))
        .map_or_else(
            || Choice::Exhausted {
                retry_at: accounts
                    .iter()
                    .filter(|a| !rejected(a))
                    .filter_map(|a| of(a).cooldown_until)
                    .min(),
            },
            |a| Choice::Use(&a.id),
        )
}

/// The environment `claude` runs with on `token`: `base` without competing login variables.
#[must_use]
pub fn env_with_token(base: &[(String, String)], token: &str) -> Vec<(String, String)> {
    let mut env: Vec<_> = base
        .iter()
        .filter(|(k, _)| !AUTH_ENV.contains(&k.to_ascii_uppercase().as_str()))
        .cloned()
        .collect();
    env.push((TOKEN_ENV.to_owned(), token.to_owned()));
    env
}

/// The accounts file of a state directory.
#[must_use]
pub fn file_path(state_dir: &Path) -> PathBuf {
    state_dir.join("accounts.json")
}

/// Reads the accounts file; a missing file is no accounts.
pub fn load(path: &Path) -> Result<Vec<Account>, AccountError> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|source| AccountError::Json {
            path: path.to_owned(),
            source,
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(source) => Err(AccountError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

/// Writes the accounts file whole, readable only by its owner (temp file, then rename).
pub fn save(path: &Path, accounts: &[Account]) -> Result<(), AccountError> {
    write_private(path, accounts)
}

/// The removals file beside the accounts file `accounts`.
#[must_use]
pub fn removals_path(accounts: &Path) -> PathBuf {
    accounts.with_file_name("accounts-removed.json")
}

/// Reads the removals file; a missing file is no removals.
pub fn load_removals(path: &Path) -> Result<Removals, AccountError> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|source| AccountError::Json {
            path: path.to_owned(),
            source,
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Removals::new()),
        Err(source) => Err(AccountError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

pub fn save_removals(path: &Path, removals: &Removals) -> Result<(), AccountError> {
    write_private(path, removals)
}

fn write_private(path: &Path, value: &(impl Serialize + ?Sized)) -> Result<(), AccountError> {
    let io = |source| AccountError::Io {
        path: path.to_owned(),
        source,
    };
    let bytes = serde_json::to_vec_pretty(value).map_err(|source| AccountError::Json {
        path: path.to_owned(),
        source,
    })?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    // On Windows the file inherits the ACL of the state directory in the user's profile, which only
    // the user (and SYSTEM/administrators) can read; there is no mode bit to set.
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&tmp).map_err(io)?;
    file.write_all(&bytes).map_err(io)?;
    file.sync_all().map_err(io)?;
    std::fs::rename(&tmp, path).map_err(io)
}

/// The SDK owns admission state. The CLI sessions still stream through Agent::watch.
/// Registered from the file: an account is disabled while the file marks its token rejected.
struct Registry {
    manager: AccountManager,
    /// Each registered account's token fingerprint and whether it was registered as rejected.
    versions: BTreeMap<String, ([u8; 32], bool)>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            manager: AccountManager::new(Default::default()),
            versions: BTreeMap::new(),
        }
    }
}

impl Registry {
    fn reconcile(&mut self, accounts: &[Account]) -> Result<(), AccountError> {
        let versions: BTreeMap<_, _> = accounts
            .iter()
            .map(|a| (a.id.clone(), (a.fingerprint(), a.rejected)))
            .collect();
        if versions.len() != accounts.len() {
            return Err(AccountError::Registration);
        }
        if self.versions == versions {
            return Ok(());
        }
        let manager = AccountManager::new(Default::default());
        for a in accounts {
            let mut config = AccountConfig::new(&a.id, &a.name, &a.token);
            config.enabled = !a.rejected;
            manager
                .add(config)
                .map_err(|_| AccountError::Registration)?;
        }
        self.manager = manager;
        self.versions = versions;
        Ok(())
    }

    /// Load from memory, health from the SDK's admission state and the file.
    fn snapshot(
        &self,
        accounts: &[Account],
        usage: &BTreeMap<String, Usage>,
    ) -> BTreeMap<String, Usage> {
        let mut copy = usage.clone();
        for status in self.manager.list() {
            if !status.enabled {
                copy.entry(status.id.clone()).or_default().rejected =
                    self.versions.get(&status.id).map(|v| v.0);
            }
        }
        for a in accounts {
            copy.entry(a.id.clone()).or_default().cooldown_until = a
                .rate_limited_until
                .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
        }
        copy
    }
}

/// The daemon's view of the accounts: the file (tokens and health) plus load.
#[derive(Clone)]
pub struct AccountPool {
    path: PathBuf,
    peers: Arc<Mutex<Option<PeerLoad>>>,
    usage: Arc<Mutex<BTreeMap<String, Usage>>>,
    registry: Arc<Mutex<Registry>>,
}

/// An account a `claude` process runs on. Dropping it frees the account's slot.
pub struct Lease {
    pub id: String,
    pub name: String,
    token: String,
    fingerprint: [u8; 32],
    /// The accounts file, where this account's health is kept.
    path: PathBuf,
    usage: Arc<Mutex<BTreeMap<String, Usage>>>,
    registry: Arc<Mutex<Registry>>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(u) = lock(&self.usage).get_mut(&self.id) {
            u.in_use = u.in_use.saturating_sub(1);
        }
    }
}

impl Lease {
    #[must_use]
    pub fn env(&self, base: &[(String, String)]) -> Vec<(String, String)> {
        env_with_token(base, &self.token)
    }

    /// Moves a running `claude` to this account's token in place; returns once the CLI acknowledges it.
    pub async fn switch(
        &self,
        claude: &claude_code_agent::Session,
    ) -> Result<(), claude_code_agent::SessionError> {
        claude.switch_account(&self.token).await
    }

    /// Rests the account until `until` (or [`DEFAULT_COOLDOWN`] from now), in the file.
    pub fn rate_limited(&self, until: Option<SystemTime>) {
        let until = until.unwrap_or_else(|| SystemTime::now() + DEFAULT_COOLDOWN);
        tracing::info!(account = %self.id, "account rate limited");
        let _registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        self.record(|a| a.rate_limited_until = Some(unix_secs(until)));
    }

    /// Stops using this token until the account is added again; the file keeps it rejected.
    pub fn rejected(&self) {
        tracing::warn!(account = %self.id, "account token rejected");
        let registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        if registry
            .versions
            .get(&self.id)
            .is_some_and(|v| v.0 == self.fingerprint)
            && registry.manager.disable(&self.id).is_err()
        {
            tracing::warn!("SDK could not disable the rejected account");
        }
        self.record(|a| a.rejected = true);
    }

    /// Changes this token's record in the file; a rotated token's record is left alone. The caller
    /// holds the registry lock, which serializes the daemon's writes to the file.
    fn record(&self, change: impl FnOnce(&mut Account)) {
        let saved = load(&self.path).and_then(|mut accounts| {
            match accounts
                .iter_mut()
                .find(|a| a.id == self.id && a.fingerprint() == self.fingerprint)
            {
                Some(account) => {
                    change(account);
                    save(&self.path, &accounts)
                }
                None => Ok(()),
            }
        });
        if let Err(e) = saved {
            tracing::warn!(account = %self.id, error = %e, "cannot save the account's health");
        }
    }

    /// Whether new work should go elsewhere: the account is cooling down, its token was rejected or
    /// replaced, or the file cannot be read.
    #[must_use]
    pub fn unusable(&self) -> bool {
        let registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        let now = unix_secs(SystemTime::now());
        let current = load(&self.path).ok().and_then(|accounts| {
            accounts
                .into_iter()
                .find(|a| a.id == self.id && a.fingerprint() == self.fingerprint)
        });
        current.is_none_or(|a| a.rejected || a.rate_limited_until.is_some_and(|t| t > now))
            || !registry
                .manager
                .list()
                .iter()
                .any(|s| s.id == self.id && s.enabled)
    }
}

/// The result of [`AccountPool::checkout`].
pub enum Checkout {
    HostLogin,
    Account(Lease),
    Exhausted { retry_at: Option<SystemTime> },
}

struct PeerLoad {
    updated: std::time::Instant,
    counts: BTreeMap<String, usize>,
}

impl AccountPool {
    /// Relay imported seat IDs and local process counts only. Never echo peer contributions.
    pub(crate) fn sync(
        &self,
        peers: BTreeMap<String, u32>,
        peer_group: Option<String>,
        peer_seats: Vec<String>,
    ) -> Result<cove_proto::Response, String> {
        let roster =
            crate::roster::Roster::load(self.path.parent().ok_or("missing pool directory")?)?;
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        let accounts = load(&self.path).map_err(|_| "cannot read accounts")?;
        registry.reconcile(&accounts).map_err(|e| e.to_string())?;
        let group = roster
            .group
            .as_ref()
            .map(|name| format!("{:x}", Sha256::digest(name)));
        let mut membership: std::collections::BTreeSet<_> = roster.seats.keys().collect();
        if group.is_some() && group == peer_group {
            membership.extend(peer_seats.iter().filter(|id| valid_id(id)));
        }
        let pending = membership
            .into_iter()
            .filter(|id| !accounts.iter().any(|a| &a.id == *id))
            .count();
        let mut local = BTreeMap::new();
        let mut unavailable = BTreeMap::new();
        let now = SystemTime::now();
        let mut counts = BTreeMap::new();
        let usage = registry.snapshot(&accounts, &lock(&self.usage));
        if let Some(group) = &roster.group {
            for a in &accounts {
                let key = format!("{:x}", Sha256::digest(format!("{group}\0{}", a.id)));
                if let Some(n) = peers.get(&key) {
                    counts.insert(a.id.clone(), (*n).min(10000) as usize);
                }
                if let Some(u) = usage.get(&a.id) {
                    if u.rejected == Some(a.fingerprint()) {
                        unavailable.insert(key.clone(), cove_proto::ErrorKind::AuthExpired);
                    } else if u.cooldown_until.is_some_and(|until| until > now) {
                        unavailable.insert(key.clone(), cove_proto::ErrorKind::RateLimited);
                    }
                }
                local.insert(key, usage.get(&a.id).map_or(0, |u| u.in_use as u32));
            }
        }
        *self.peers.lock().unwrap_or_else(PoisonError::into_inner) = Some(PeerLoad {
            updated: std::time::Instant::now(),
            counts,
        });
        Ok(cove_proto::Response::Pool {
            platform: std::env::consts::OS.to_owned(),
            unavailable,
            local,
            configured: accounts.len(),
            pending,
            seats: if group.is_some() {
                roster.seats.into_keys().collect()
            } else {
                vec![]
            },
            group,
        })
    }

    /// The pool group's hash; tokens move only between hosts that name the same group.
    fn check_group(&self, group: &str) -> Result<(), String> {
        let roster =
            crate::roster::Roster::load(self.path.parent().ok_or("missing pool directory")?)?;
        match roster.group {
            Some(name) if format!("{:x}", Sha256::digest(&name)) == group => Ok(()),
            _ => Err("this host does not share that pool".into()),
        }
    }

    /// Every local token, each marked with whether the CLI has rejected it here.
    pub(crate) fn export(&self, group: &str) -> Result<cove_proto::Response, String> {
        self.check_group(group)?;
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        let accounts = load(&self.path).map_err(|_| "cannot read accounts")?;
        registry.reconcile(&accounts).map_err(|e| e.to_string())?;
        let usage = registry.snapshot(&accounts, &lock(&self.usage));
        let removals = load_removals(&removals_path(&self.path))
            .map_err(|_| "cannot read account removals")?;
        let accounts = accounts
            .iter()
            .map(|a| {
                let rejected = usage.get(&a.id).and_then(|u| u.rejected) == Some(a.fingerprint());
                a.shared(!rejected)
            })
            .chain(
                removals
                    .into_iter()
                    .map(|(id, at)| cove_proto::SharedAccount {
                        id,
                        name: String::new(),
                        token: String::new(),
                        updated_at: at,
                        valid: false,
                        removed: true,
                    }),
            )
            .collect();
        Ok(cove_proto::Response::Accounts { accounts })
    }

    /// Merges tokens from the other hosts of `group` into the accounts file (see [`merge`]).
    pub(crate) fn import(
        &self,
        group: &str,
        incoming: &[cove_proto::SharedAccount],
    ) -> Result<cove_proto::Response, String> {
        self.check_group(group)?;
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        let accounts = load(&self.path).map_err(|_| "cannot read accounts")?;
        registry.reconcile(&accounts).map_err(|e| e.to_string())?;
        let usage = registry.snapshot(&accounts, &lock(&self.usage));
        let rejected =
            |a: &Account| usage.get(&a.id).and_then(|u| u.rejected) == Some(a.fingerprint());
        let removals_file = removals_path(&self.path);
        let removals = load_removals(&removals_file).map_err(|_| "cannot read account removals")?;
        let merged = merge(accounts, removals, incoming, rejected);
        if merged.changed {
            // Removals first: a crash between the writes leaves a removal that the next sync applies.
            save_removals(&removals_file, &merged.removals)
                .map_err(|_| "cannot write account removals")?;
            save(&self.path, &merged.accounts).map_err(|_| "cannot write accounts")?;
            registry
                .reconcile(&merged.accounts)
                .map_err(|e| e.to_string())?;
            tracing::info!("merged account tokens and removals from the pool");
        }
        Ok(cove_proto::Response::Ok)
    }

    #[must_use]
    pub fn new(state_dir: &Path) -> AccountPool {
        AccountPool {
            path: file_path(state_dir),
            peers: Arc::default(),
            usage: Arc::default(),
            registry: Arc::default(),
        }
    }

    /// Reads the file and takes a slot on `prefer` when it is usable, else on the least loaded usable account.
    pub fn checkout(&self, prefer: Option<&str>) -> Result<Checkout, AccountError> {
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        let accounts = load(&self.path)?;
        registry.reconcile(&accounts)?;
        let mut usage = lock(&self.usage);
        let mut combined = registry.snapshot(&accounts, &usage);
        if let Some(peer) = self
            .peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|p| p.updated.elapsed() < Duration::from_secs(30))
        {
            for (id, n) in &peer.counts {
                combined.entry(id.clone()).or_default().in_use += n;
            }
        }
        let checkout = match choose(&accounts, &combined, SystemTime::now(), prefer) {
            Choice::HostLogin => Checkout::HostLogin,
            Choice::Exhausted { retry_at } => Checkout::Exhausted { retry_at },
            Choice::Use(id) => {
                let Some(a) = accounts.iter().find(|a| a.id == id) else {
                    return Ok(Checkout::Exhausted { retry_at: None });
                };
                usage.entry(a.id.clone()).or_default().in_use += 1;
                Checkout::Account(Lease {
                    id: a.id.clone(),
                    name: a.name.clone(),
                    token: a.token.clone(),
                    fingerprint: a.fingerprint(),
                    usage: Arc::clone(&self.usage),
                    path: self.path.clone(),
                    registry: Arc::clone(&self.registry),
                })
            }
        };
        Ok(checkout)
    }
}

fn lock(m: &Mutex<BTreeMap<String, Usage>>) -> MutexGuard<'_, BTreeMap<String, Usage>> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The reset time of a `rate_limit_event`'s `rate_limit_info`: unix seconds or RFC 3339.
#[must_use]
pub fn reset_at(info: &serde_json::Value) -> Option<SystemTime> {
    let v = ["resetsAt", "resets_at"]
        .iter()
        .map(|k| &info[*k])
        .find(|v| !v.is_null())?;
    let t = match v.as_str() {
        Some(s) => {
            time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()?
        }
        None => time::OffsetDateTime::from_unix_timestamp(v.as_i64()?).ok()?,
    };
    Some(t.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(id: &str, token: &str) -> Result<Account, AccountError> {
        Account::new(id, "", token)
    }

    #[test]
    fn sdk_disables_a_rejected_registration_until_replaced()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let file = file_path(dir.path());
        let pool = AccountPool::new(dir.path());
        save(&file, &[acct("a", "old")?])?;
        let Checkout::Account(old) = pool.checkout(None)? else {
            return Err("missing seat".into());
        };
        old.rejected();
        assert!(old.unusable());
        assert!(matches!(pool.checkout(None)?, Checkout::Exhausted { .. }));
        // A restarted daemon reads the rejection back from the file.
        assert!(matches!(
            AccountPool::new(dir.path()).checkout(None)?,
            Checkout::Exhausted { .. }
        ));
        save(&file, &[acct("a", "new")?])?;
        let Checkout::Account(new) = pool.checkout(None)? else {
            return Err("replacement disabled".into());
        };
        old.rejected();
        assert!(!new.unusable());
        Ok(())
    }

    #[test]
    fn a_rate_limit_outlives_a_daemon_restart() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        save(
            &file_path(dir.path()),
            &[acct("a", "ta")?, acct("b", "tb")?],
        )?;
        let Checkout::Account(a) = AccountPool::new(dir.path()).checkout(Some("a"))? else {
            return Err("missing seat".into());
        };
        a.rate_limited(Some(SystemTime::now() + Duration::from_secs(3600)));
        drop(a);
        let restarted = AccountPool::new(dir.path());
        assert!(matches!(restarted.checkout(Some("a"))?, Checkout::Account(l) if l.id == "b"));
        let stored = load(&file_path(dir.path()))?;
        assert!(
            stored
                .iter()
                .any(|x| x.id == "a" && x.rate_limited_until.is_some())
        );
        let shared: Vec<_> = stored.iter().map(|x| x.shared(true)).collect();
        let shared = serde_json::to_string(&shared)?;
        assert!(
            !shared.contains("rate_limited"),
            "health stays on this host: {shared}"
        );
        Ok(())
    }

    #[test]
    fn shared_pool_balances_two_hosts_without_echoing_peers()
    -> Result<(), Box<dyn std::error::Error>> {
        let a = tempfile::tempdir()?;
        let b = tempfile::tempdir()?;
        let mut roster = crate::roster::Roster {
            group: Some("team".into()),
            ..Default::default()
        };
        for dir in [a.path(), b.path()] {
            save(
                &file_path(dir),
                &[acct("a", "dummy-a")?, acct("b", "dummy-b")?],
            )?;
            roster.save(dir)?;
        }
        roster
            .seats
            .insert("c".into(), "private@example.org".into());
        roster.save(a.path())?;
        let first = AccountPool::new(a.path());
        let second = AccountPool::new(b.path());
        let _hold = first.checkout(None)?;
        let msg = first.sync(BTreeMap::new(), None, vec![])?;
        let json = serde_json::to_string(&msg)?;
        assert!(!json.contains("dummy") && !json.contains("private"));
        let cove_proto::Response::Pool {
            local,
            group,
            seats,
            ..
        } = msg
        else {
            return Err("pool reply".into());
        };
        let reply = second.sync(local, group, seats)?;
        assert!(
            matches!(reply,cove_proto::Response::Pool{pending:1,local,..} if local.values().all(|n| *n==0))
        );
        assert!(matches!(second.checkout(None)?,Checkout::Account(l) if l.id=="b"));
        roster.group = None;
        roster.save(b.path())?;
        second.sync(BTreeMap::new(), None, vec![])?;
        assert!(matches!(second.checkout(None)?,Checkout::Account(l) if l.id=="a"));
        Ok(())
    }

    #[test]
    fn hosts_converge_on_the_working_then_newest_token() -> Result<(), Box<dyn std::error::Error>> {
        let a = tempfile::tempdir()?;
        let b = tempfile::tempdir()?;
        let roster = crate::roster::Roster {
            group: Some("team".into()),
            ..Default::default()
        };
        let group = format!("{:x}", Sha256::digest("team"));
        let stamp = |id: &str, token: &str, at: u64| -> Result<Account, AccountError> {
            let mut acct = acct(id, token)?;
            acct.updated_at = at;
            Ok(acct)
        };
        roster.save(a.path())?;
        roster.save(b.path())?;
        // a: x is newer on a, y is older on a and rejected there. b: y newer, z only on b.
        save(
            &file_path(a.path()),
            &[stamp("x", "x-new", 20)?, stamp("y", "y-bad", 5)?],
        )?;
        save(
            &file_path(b.path()),
            &[
                stamp("x", "x-old", 10)?,
                stamp("y", "y-ok", 1)?,
                stamp("z", "z", 1)?,
            ],
        )?;
        let (first, second) = (AccountPool::new(a.path()), AccountPool::new(b.path()));
        // The CLI rejected y's token on a: register a's accounts, then disable y as `Lease::rejected` does.
        drop(first.checkout(None)?);
        first
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .manager
            .disable("y")?;
        let relay =
            |from: &AccountPool, to: &AccountPool| -> Result<(), Box<dyn std::error::Error>> {
                let cove_proto::Response::Accounts { accounts } = from.export(&group)? else {
                    return Err("export reply".into());
                };
                to.import(&group, &accounts)?;
                Ok(())
            };
        relay(&first, &second)?;
        relay(&second, &first)?;
        let tokens = |dir: &Path| -> Result<Vec<(String, String)>, AccountError> {
            Ok(load(&file_path(dir))?
                .into_iter()
                .map(|a| (a.id, a.token))
                .collect())
        };
        let want = vec![
            ("x".into(), "x-new".into()),
            ("y".into(), "y-ok".into()),
            ("z".into(), "z".into()),
        ];
        assert_eq!(tokens(a.path())?, want);
        assert_eq!(tokens(b.path())?, want);
        let json = serde_json::to_string(&first.sync(BTreeMap::new(), None, vec![])?)?;
        assert!(!json.contains("x-new"));
        assert!(first.export("other").is_err());
        Ok(())
    }

    #[test]
    fn a_removal_spreads_over_the_pool_until_the_id_is_added_again()
    -> Result<(), Box<dyn std::error::Error>> {
        let a = tempfile::tempdir()?;
        let b = tempfile::tempdir()?;
        let roster = crate::roster::Roster {
            group: Some("team".into()),
            ..Default::default()
        };
        let group = format!("{:x}", Sha256::digest("team"));
        for dir in [a.path(), b.path()] {
            roster.save(dir)?;
            save(&file_path(dir), &[acct("x", "tx")?, acct("y", "ty")?])?;
        }
        let (first, second) = (AccountPool::new(a.path()), AccountPool::new(b.path()));
        let relay =
            |from: &AccountPool, to: &AccountPool| -> Result<(), Box<dyn std::error::Error>> {
                let cove_proto::Response::Accounts { accounts } = from.export(&group)? else {
                    return Err("export reply".into());
                };
                to.import(&group, &accounts)?;
                Ok(())
            };
        let ids = |dir: &Path| -> Result<Vec<String>, AccountError> {
            Ok(load(&file_path(dir))?.into_iter().map(|x| x.id).collect())
        };
        // `account remove x` on a, a second after x was added.
        let file = file_path(a.path());
        let (rest, removals) = remove(
            load(&file)?,
            Removals::new(),
            "x",
            SystemTime::now() + Duration::from_secs(1),
        );
        save_removals(&removals_path(&file), &removals)?;
        save(&file, &rest)?;
        relay(&second, &first)?;
        relay(&first, &second)?;
        relay(&second, &first)?;
        assert_eq!(ids(a.path())?, ["y"]);
        assert_eq!(ids(b.path())?, ["y"]);
        // `account add x` on b, later than the removal.
        let mut again = acct("x", "tx2")?;
        again.updated_at = unix_secs(SystemTime::now()) + 5;
        save(
            &file_path(b.path()),
            &upsert(load(&file_path(b.path()))?, again),
        )?;
        relay(&second, &first)?;
        assert_eq!(ids(a.path())?, ["y", "x"]);
        Ok(())
    }

    #[test]
    fn choose_spreads_load_and_skips_resting_accounts() -> Result<(), AccountError> {
        let now = SystemTime::now();
        let accounts = vec![acct("a", "ta")?, acct("b", "tb")?, acct("c", "tc")?];
        let mut usage = BTreeMap::new();
        assert_eq!(choose(&[], &usage, now, None), Choice::HostLogin);
        assert_eq!(choose(&accounts, &usage, now, None), Choice::Use("a"));
        usage.insert(
            "a".into(),
            Usage {
                in_use: 1,
                ..Usage::default()
            },
        );
        assert_eq!(choose(&accounts, &usage, now, None), Choice::Use("b"));
        // A usable preferred seat wins over load; an unknown one falls back to load.
        assert_eq!(choose(&accounts, &usage, now, Some("a")), Choice::Use("a"));
        assert_eq!(choose(&accounts, &usage, now, Some("zz")), Choice::Use("b"));
        let later = now + Duration::from_secs(30);
        usage.insert(
            "b".into(),
            Usage {
                cooldown_until: Some(later),
                ..Usage::default()
            },
        );
        let rejected = Some(
            accounts
                .get(2)
                .map(Account::fingerprint)
                .unwrap_or_default(),
        );
        usage.insert(
            "c".into(),
            Usage {
                rejected,
                ..Usage::default()
            },
        );
        assert_eq!(choose(&accounts, &usage, now, None), Choice::Use("a"));
        // A rejected preferred seat is skipped.
        assert_eq!(choose(&accounts, &usage, now, Some("c")), Choice::Use("a"));
        usage.insert(
            "a".into(),
            Usage {
                cooldown_until: Some(later + Duration::from_secs(5)),
                ..Usage::default()
            },
        );
        assert_eq!(
            choose(&accounts, &usage, now, None),
            Choice::Exhausted {
                retry_at: Some(later)
            }
        );
        // A new token for a rejected id is usable again.
        let rotated = upsert(accounts, acct("c", "tc2")?);
        assert_eq!(choose(&rotated, &usage, now, None), Choice::Use("c"));
        Ok(())
    }
}
