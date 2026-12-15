use dashmap::DashMap;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Hardcoded seed values for the per-instance default token costs. These are
/// only used by the startup seeding step in `main.rs` to populate fresh
/// `instance_settings` rows; at runtime the values are read from the DB into
/// `RateLimitDefaults`.
pub const SEED_DEFAULT_QUERY_COST: u32 = 1;
pub const SEED_DEFAULT_PROCEDURE_COST: u32 = 1;
pub const SEED_DEFAULT_PROXY_COST: u32 = 1;

/// `instance_settings` keys for the seeded defaults.
pub const SETTING_DEFAULT_QUERY_COST: &str = "rate_limit.default_query_cost";
pub const SETTING_DEFAULT_PROCEDURE_COST: &str = "rate_limit.default_procedure_cost";
pub const SETTING_DEFAULT_PROXY_COST: &str = "rate_limit.default_proxy_cost";

/// Default token costs per XRPC request type, loaded from `instance_settings`
/// at startup. Owned by the `RateLimiter`.
#[derive(Clone, Copy)]
pub struct RateLimitDefaults {
    pub query_cost: u32,
    pub procedure_cost: u32,
    pub proxy_cost: u32,
}

/// Who an API client's rate budget is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BudgetScope {
    /// One budget for every call made through the client.
    #[default]
    Client,
    /// A budget of the client's size for each signed-in user calling through
    /// it. Calls with no user spend the client's.
    User,
}

impl BudgetScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::User => "user",
        }
    }

    /// The scope stored in `rate_limit_scope`.
    pub fn from_column(value: &str) -> Self {
        match value {
            "user" => Self::User,
            _ => Self::Client,
        }
    }
}

/// What an XRPC call made with no proved API client and no service auth
/// spends: the `xrpc_caller_budgets` setting (`XRPC_CALLER_BUDGETS`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CallerBudgets {
    /// A budget of the instance default for each caller: a signed-in user's
    /// own, and anyone else's address's.
    PerCaller,
    /// One `anonymous` budget for all of them, limited only when one is
    /// registered.
    #[default]
    Shared,
}

pub const CALLER_BUDGETS_KEY: &str = "xrpc_caller_budgets";

/// The kind of budget a refused call spent, as a 429 names it. Never the
/// caller's address, DID or client key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateBudget {
    /// A signed-in user's own budget.
    User,
    /// The budget of the address the call came from.
    Address,
    /// An API client's budget.
    Client,
    /// A calling service's budget.
    Service,
    /// The one budget calls with no API client share.
    Shared,
}

impl RateBudget {
    /// The kind of budget a rate-limit key names.
    pub fn of_key(key: &str) -> Self {
        if key == "anonymous" {
            Self::Shared
        } else if key.starts_with("service:") {
            Self::Service
        } else if key.starts_with("user:") {
            Self::User
        } else if key.starts_with("ip:") || key.starts_with("ip6:") {
            Self::Address
        } else {
            Self::Client
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Address => "address",
            Self::Client => "client",
            Self::Service => "service",
            Self::Shared => "shared",
        }
    }

    /// What a refused caller is told: which budget ran out, when to try
    /// again, and how to get a budget of its own where there is one.
    pub fn message(self, retry_after: u64) -> String {
        let wait = match retry_after {
            1 => "1 second".to_string(),
            n => format!("{n} seconds"),
        };
        match self {
            Self::User => format!(
                "This account has used its request budget on this server. Try again in {wait}. \
                 An app that needs more can register an API client with this server and send \
                 its key."
            ),
            Self::Address => format!(
                "Requests from your network address have used their budget on this server. \
                 Try again in {wait}. Signing in gives you a budget of your own, and an app can \
                 register an API client with this server and send its key for one."
            ),
            Self::Client => format!(
                "This app's API client has reached its rate limit on this server. Try again in \
                 {wait}. The server's operator can raise the client's limit."
            ),
            Self::Service => format!(
                "This service has used its request budget on this server. Try again in {wait}."
            ),
            Self::Shared => format!(
                "Requests without an API client share one budget on this server, and it's used \
                 up. Try again in {wait}. An app can register an API client with this server \
                 and send its key for a budget of its own."
            ),
        }
    }
}

impl CallerBudgets {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "per_caller" => Some(Self::PerCaller),
            "shared" => Some(Self::Shared),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PerCaller => "per_caller",
            Self::Shared => "shared",
        }
    }
}

/// The rule a stored `xrpc_caller_budgets` must satisfy. Any other key
/// passes.
pub fn validate_caller_budgets(key: &str, value: &str) -> Result<(), String> {
    if key == CALLER_BUDGETS_KEY && CallerBudgets::parse(value).is_none() {
        return Err(format!(
            "{CALLER_BUDGETS_KEY} must be \"per_caller\" or \"shared\""
        ));
    }
    Ok(())
}

/// The `xrpc_caller_budgets` setting as the XRPC routes read it: database
/// value, then environment variable, then `shared`.
#[derive(Default)]
pub struct CallerBudgetsSetting {
    per_caller: std::sync::atomic::AtomicBool,
    /// The unacceptable value last reported, so a refresh reports it once.
    rejected: std::sync::Mutex<Option<String>>,
}

impl CallerBudgetsSetting {
    pub async fn load(pool: &sqlx::AnyPool, backend: crate::db::DatabaseBackend) -> Self {
        let setting = Self::default();
        setting.refresh(pool, backend).await;
        setting
    }

    /// What the operator chose. Per caller takes effect only with
    /// `TRUSTED_PROXIES` set; see [`CallerBudgetsSetting::effective`].
    pub fn chosen(&self) -> CallerBudgets {
        if self.per_caller.load(std::sync::atomic::Ordering::Relaxed) {
            CallerBudgets::PerCaller
        } else {
            CallerBudgets::Shared
        }
    }

    /// What the XRPC routes do. Without a trusted proxy, an instance behind
    /// one would see every caller at the proxy's address, so per caller
    /// stays shared.
    pub fn effective(&self, proxies_known: bool) -> CallerBudgets {
        match self.chosen() {
            CallerBudgets::PerCaller if proxies_known => CallerBudgets::PerCaller,
            _ => CallerBudgets::Shared,
        }
    }

    pub fn set(&self, budgets: CallerBudgets) {
        self.per_caller.store(
            budgets == CallerBudgets::PerCaller,
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// Record the unacceptable value this refresh read, if any, and answer it
    /// when it differs from the one last reported.
    fn newly_rejected(&self, rejected: Option<String>) -> Option<String> {
        let mut last = self.rejected.lock().unwrap_or_else(|e| e.into_inner());
        if *last == rejected {
            return None;
        }
        last.clone_from(&rejected);
        rejected
    }

    /// Re-read the setting. An unacceptable value can only come from the
    /// environment or a hand-edited row; it is reported and budgets stay
    /// shared. A database that cannot be read leaves the setting as it is.
    pub async fn refresh(&self, pool: &sqlx::AnyPool, backend: crate::db::DatabaseBackend) {
        match crate::admin::settings::try_get_setting(pool, CALLER_BUDGETS_KEY, backend).await {
            Ok(raw) => {
                let budgets = raw.as_deref().and_then(CallerBudgets::parse);
                let rejected = raw.filter(|_| budgets.is_none());
                if let Some(value) = self.newly_rejected(rejected) {
                    tracing::error!(
                        key = CALLER_BUDGETS_KEY,
                        value = %value,
                        "not \"per_caller\" or \"shared\"; using \"shared\""
                    );
                }
                self.set(budgets.unwrap_or_default());
            }
            Err(e) => tracing::warn!(
                error = %e,
                "could not read {CALLER_BUDGETS_KEY}; keeping the current value"
            ),
        }
    }
}

/// Log once when per-caller budgets are chosen but can't take effect.
pub fn note_caller_budgets(setting: &CallerBudgetsSetting, proxies_known: bool) {
    if setting.chosen() == CallerBudgets::PerCaller && !proxies_known {
        tracing::warn!(
            "{CALLER_BUDGETS_KEY} is per_caller, but TRUSTED_PROXIES names no proxy, so XRPC \
             callers without an API client share one budget. Set TRUSTED_PROXIES to the \
             reverse proxies in front of HappyView."
        );
    }
}

/// Keep `setting` converged with the database for the life of the process.
pub async fn run_caller_budgets_refresh_loop(
    setting: Arc<CallerBudgetsSetting>,
    pool: sqlx::AnyPool,
    backend: crate::db::DatabaseBackend,
    proxies_known: bool,
) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        let before = setting.chosen();
        setting.refresh(&pool, backend).await;
        if setting.chosen() != before {
            note_caller_budgets(&setting, proxies_known);
        }
    }
}

pub struct RateLimitConfig {
    pub capacity: u32,
    pub refill_rate: f64,
    pub scope: BudgetScope,
    pub default_query_cost: u32,
    pub default_procedure_cost: u32,
    pub default_proxy_cost: u32,
}

pub enum CheckResult {
    Allowed {
        remaining: u32,
        limit: u32,
        reset: u64,
    },
    Limited {
        retry_after: u64,
        limit: u32,
        reset: u64,
    },
    Disabled,
}

struct TokenBucket {
    tokens: f64,
    capacity: u32,
    refill_rate: f64,
    last_refill: Instant,
    last_access: Instant,
}

/// One of a client's live secrets, by its SHA-256.
#[derive(Debug, Clone)]
pub struct SecretHash {
    pub id: String,
    pub hash: String,
}

/// Metadata about a registered API client, used for request validation.
pub struct ClientIdentity {
    /// The client's secrets that have not been revoked. Revoking one removes
    /// it here at once (`revoke_client_secret`), so this copy never accepts a
    /// secret the database no longer does.
    pub secrets: Vec<SecretHash>,
    /// The client's registered URI (for Origin header validation)
    pub client_uri: String,
}

pub struct RateLimiter {
    defaults: RateLimitDefaults,
    buckets: DashMap<String, TokenBucket>,
    /// Per-client config, keyed by client_key (e.g. "hvc_..."). Presence in
    /// this map is the *only* thing that enables rate limiting for a key —
    /// unregistered keys are always allowed.
    client_configs: DashMap<String, RateLimitConfig>,
    /// Registered client identities, keyed by client_key
    client_identities: DashMap<String, ClientIdentity>,
    /// When each secret's use was last handed to the database, so a client
    /// sending its secret on every request costs one write a minute.
    secret_uses: DashMap<String, Instant>,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl RateLimiter {
    pub fn new(defaults: RateLimitDefaults) -> Arc<Self> {
        Arc::new(Self {
            defaults,
            buckets: DashMap::new(),
            client_configs: DashMap::new(),
            client_identities: DashMap::new(),
            secret_uses: DashMap::new(),
        })
    }

    pub fn defaults(&self) -> RateLimitDefaults {
        self.defaults
    }

    pub fn check(&self, key: &str, cost: u32) -> CheckResult {
        let (capacity, refill_rate) = match self.client_configs.get(key) {
            Some(cfg) => (cfg.capacity, cfg.refill_rate),
            None => return CheckResult::Disabled,
        };
        self.spend(key, cost, capacity, refill_rate)
    }

    /// [`check`](Self::check), for a call `user` makes through `key`: from
    /// the user's own budget when the client's scope is
    /// [`BudgetScope::User`], and the client's otherwise.
    pub fn check_as(&self, key: &str, user: Option<&str>, cost: u32) -> CheckResult {
        let (capacity, refill_rate, scope) = match self.client_configs.get(key) {
            Some(cfg) => (cfg.capacity, cfg.refill_rate, cfg.scope),
            None => return CheckResult::Disabled,
        };
        self.spend(&bucket_key(key, scope, user), cost, capacity, refill_rate)
    }

    /// [`check_as`](Self::check_as), for a key that has no registered limit
    /// of its own taking `capacity` and `refill_rate`: a budget created on
    /// first use, per caller, rather than none.
    pub fn check_or_default(
        &self,
        key: &str,
        user: Option<&str>,
        cost: u32,
        capacity: u32,
        refill_rate: f64,
    ) -> CheckResult {
        match self.client_configs.get(key) {
            Some(cfg) => {
                let (capacity, refill_rate, scope) = (cfg.capacity, cfg.refill_rate, cfg.scope);
                drop(cfg);
                self.spend(&bucket_key(key, scope, user), cost, capacity, refill_rate)
            }
            None => self.spend(key, cost, capacity, refill_rate),
        }
    }

    /// Whether `key` has spent from its budget recently enough that its
    /// bucket hasn't been swept as idle.
    pub fn has_bucket(&self, key: &str) -> bool {
        self.buckets.contains_key(key)
    }

    fn spend(&self, key: &str, cost: u32, capacity: u32, refill_rate: f64) -> CheckResult {
        let cost_f64 = cost as f64;

        let now = Instant::now();

        let mut bucket = self
            .buckets
            .entry(key.to_string())
            .or_insert_with(|| TokenBucket {
                tokens: capacity as f64,
                capacity,
                refill_rate,
                last_refill: now,
                last_access: now,
            });

        bucket.capacity = capacity;
        bucket.refill_rate = refill_rate;

        let elapsed = now.duration_since(bucket.last_refill).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * refill_rate).min(capacity as f64);
        bucket.last_refill = now;
        bucket.last_access = now;

        let reset_secs = if bucket.tokens < capacity as f64 {
            ((capacity as f64 - bucket.tokens) / refill_rate).ceil() as u64
        } else {
            0
        };
        let reset = now_unix() + reset_secs;

        if bucket.tokens >= cost_f64 {
            bucket.tokens -= cost_f64;
            CheckResult::Allowed {
                remaining: bucket.tokens.floor() as u32,
                limit: capacity,
                reset,
            }
        } else {
            let retry_after = ((cost_f64 - bucket.tokens) / refill_rate).ceil() as u64;
            CheckResult::Limited {
                retry_after,
                limit: capacity,
                reset: now_unix() + ((capacity as f64) / refill_rate).ceil() as u64,
            }
        }
    }

    /// Get the default cost for a request type. Looks up the per-client
    /// override if one is registered, otherwise falls back to the seeded
    /// instance defaults.
    pub fn default_cost_for_type(&self, client_key: &str, request_type: &str) -> u32 {
        if let Some(cfg) = self.client_configs.get(client_key) {
            return match request_type {
                "query" => cfg.default_query_cost,
                "procedure" => cfg.default_procedure_cost,
                "proxy" => cfg.default_proxy_cost,
                _ => 1,
            };
        }
        match request_type {
            "query" => self.defaults.query_cost,
            "procedure" => self.defaults.procedure_cost,
            "proxy" => self.defaults.proxy_cost,
            _ => 1,
        }
    }

    pub fn register_client_config(&self, client_key: String, config: RateLimitConfig) {
        self.client_configs.insert(client_key, config);
    }

    /// Apply an API client's stored rate limit: no bucket at all when its
    /// limit is turned off (`enabled` false), so nothing limits it, and
    /// otherwise the bucket [`Self::register_client_limit`] gives it.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_client_limit(
        &self,
        client_key: String,
        enabled: bool,
        capacity: Option<i32>,
        refill_rate: Option<f64>,
        scope: BudgetScope,
        instance_capacity: u32,
        instance_refill_rate: f64,
    ) {
        if !enabled || scope == BudgetScope::Client {
            self.remove_user_buckets(&client_key);
        }
        if enabled {
            self.register_client_limit(
                client_key,
                capacity,
                refill_rate,
                scope,
                instance_capacity,
                instance_refill_rate,
            );
        } else {
            self.remove_client_config(&client_key);
            self.buckets.remove(&client_key);
        }
    }

    fn remove_user_buckets(&self, client_key: &str) {
        let prefix = format!("{client_key}{USER_BUCKET_SEPARATOR}");
        self.buckets.retain(|key, _| !key.starts_with(&prefix));
    }

    /// Give `client_key` its bucket: the client's own capacity and refill rate
    /// when it sets both, and the instance's (`instance_capacity`,
    /// `instance_refill_rate`) otherwise.
    pub fn register_client_limit(
        &self,
        client_key: String,
        capacity: Option<i32>,
        refill_rate: Option<f64>,
        scope: BudgetScope,
        instance_capacity: u32,
        instance_refill_rate: f64,
    ) {
        let (capacity, refill_rate) = match (capacity, refill_rate) {
            (Some(capacity), Some(refill_rate)) => (capacity as u32, refill_rate),
            _ => (instance_capacity, instance_refill_rate),
        };
        self.register_client_config(
            client_key,
            RateLimitConfig {
                capacity,
                refill_rate,
                scope,
                default_query_cost: self.defaults.query_cost,
                default_procedure_cost: self.defaults.procedure_cost,
                default_proxy_cost: self.defaults.proxy_cost,
            },
        );
    }

    pub fn get_client_config(&self, client_key: &str) -> Option<RateLimitConfig> {
        self.client_configs
            .get(client_key)
            .map(|cfg| RateLimitConfig {
                capacity: cfg.capacity,
                refill_rate: cfg.refill_rate,
                scope: cfg.scope,
                default_query_cost: cfg.default_query_cost,
                default_procedure_cost: cfg.default_procedure_cost,
                default_proxy_cost: cfg.default_proxy_cost,
            })
    }

    pub fn remove_client_config(&self, client_key: &str) {
        self.client_configs.remove(client_key);
    }

    pub fn register_client_identity(&self, client_key: String, identity: ClientIdentity) {
        self.client_identities.insert(client_key, identity);
    }

    pub fn remove_client_identity(&self, client_key: &str) {
        self.client_identities.remove(client_key);
    }

    /// The id of the client's live secret that `secret` is, if it is one.
    pub fn match_client_secret(&self, client_key: &str, secret: &str) -> Option<String> {
        let identity = self.client_identities.get(client_key)?;
        crate::oauth::client_secrets::matching(&identity.secrets, secret)
    }

    /// Stop accepting secret `secret_id` for `client_key` from now on.
    pub fn revoke_client_secret(&self, client_key: &str, secret_id: &str) {
        if let Some(mut identity) = self.client_identities.get_mut(client_key) {
            identity.secrets.retain(|s| s.id != secret_id);
        }
    }

    /// Whether a use of `secret_id` now is worth recording: true at most once
    /// per [`USE_RECORD_INTERVAL`](crate::oauth::client_secrets::USE_RECORD_INTERVAL).
    pub fn note_secret_use(&self, secret_id: &str) -> bool {
        let now = Instant::now();
        let mut due = false;
        self.secret_uses
            .entry(secret_id.to_string())
            .and_modify(|last| {
                if now.duration_since(*last) >= crate::oauth::client_secrets::USE_RECORD_INTERVAL {
                    *last = now;
                    due = true;
                }
            })
            .or_insert_with(|| {
                due = true;
                now
            });
        due
    }

    /// Start accepting `secret` for `client_key`.
    pub fn add_client_secret(&self, client_key: &str, secret: SecretHash) {
        if let Some(mut identity) = self.client_identities.get_mut(client_key) {
            identity.secrets.push(secret);
        }
    }

    pub fn validate_client_origin(&self, client_key: &str, origin: &str) -> bool {
        if let Some(identity) = self.client_identities.get(client_key) {
            let registered = identity.client_uri.trim_end_matches('/');
            let provided = origin.trim_end_matches('/');
            registered == provided
        } else {
            false
        }
    }

    pub fn is_valid_client_key(&self, client_key: &str) -> bool {
        self.client_identities.contains_key(client_key)
    }

    pub async fn spawn_cleanup(self: Arc<Self>) {
        let interval = tokio::time::Duration::from_secs(60);
        let stale_threshold = std::time::Duration::from_secs(300);
        loop {
            tokio::time::sleep(interval).await;
            let now = Instant::now();
            self.buckets
                .retain(|_, bucket| now.duration_since(bucket.last_access) < stale_threshold);
        }
    }
}

const USER_BUCKET_SEPARATOR: char = '#';

/// The bucket a call through client `key` spends from: its user's own under a
/// [`BudgetScope::User`] client, and the client's otherwise.
fn bucket_key<'a>(
    key: &'a str,
    scope: BudgetScope,
    user: Option<&str>,
) -> std::borrow::Cow<'a, str> {
    match (scope, user) {
        (BudgetScope::User, Some(did)) => format!("{key}{USER_BUCKET_SEPARATOR}{did}").into(),
        _ => key.into(),
    }
}

/// The budget key for a caller's address. An IPv6 address is keyed on its
/// /64, which one subscriber is usually given whole; an IPv4 address mapped
/// into IPv6 is keyed as IPv4.
pub fn address_key(ip: std::net::IpAddr) -> String {
    match ip.to_canonical() {
        std::net::IpAddr::V4(v4) => format!("ip:{v4}"),
        std::net::IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("ip6:{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
    }
}

/// The address a request came from: the connection's peer, or, when that
/// peer is a trusted proxy, the nearest address in `X-Forwarded-For` that
/// isn't one. `None` when the connection's address isn't known.
pub fn client_ip(
    peer: Option<std::net::IpAddr>,
    forwarded_for: Option<&str>,
    trusted: &[ipnet::IpNet],
) -> Option<std::net::IpAddr> {
    let peer = peer?.to_canonical();
    let is_trusted = |ip: &std::net::IpAddr| trusted.iter().any(|net| net.contains(ip));
    if !is_trusted(&peer) {
        return Some(peer);
    }
    let mut client = peer;
    for hop in forwarded_for.unwrap_or_default().rsplit(',') {
        let hop = hop.trim();
        // An address, or one with a port, as some proxies write it.
        let Some(ip) = hop
            .parse::<std::net::IpAddr>()
            .ok()
            .or_else(|| hop.parse::<std::net::SocketAddr>().ok().map(|a| a.ip()))
        else {
            break;
        };
        let ip = ip.to_canonical();
        client = ip;
        if !is_trusted(&ip) {
            break;
        }
    }
    Some(client)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_client_address_is_the_nearest_untrusted_hop() {
        let trusted: Vec<ipnet::IpNet> = vec!["10.0.0.0/8".parse().unwrap()];
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        assert_eq!(
            super::client_ip(Some(ip("203.0.113.1")), Some("1.2.3.4"), &trusted),
            Some(ip("203.0.113.1"))
        );
        assert_eq!(
            super::client_ip(Some(ip("10.0.0.2")), Some("1.2.3.4, 10.0.0.3"), &trusted),
            Some(ip("1.2.3.4"))
        );
        assert_eq!(
            super::client_ip(Some(ip("10.0.0.2")), None, &trusted),
            Some(ip("10.0.0.2"))
        );
        assert_eq!(super::client_ip(None, Some("1.2.3.4"), &trusted), None);
        // Every hop trusted: the farthest one.
        assert_eq!(
            super::client_ip(Some(ip("10.0.0.2")), Some("10.0.0.9, 10.0.0.3"), &trusted),
            Some(ip("10.0.0.9"))
        );
        // A malformed hop stops the walk at the last trusted one.
        assert_eq!(
            super::client_ip(Some(ip("10.0.0.2")), Some("1.2.3.4, junk"), &trusted),
            Some(ip("10.0.0.2"))
        );
        // IPv6, and IPv4 mapped into IPv6.
        assert_eq!(
            super::client_ip(Some(ip("2001:db8::1")), Some("1.2.3.4"), &trusted),
            Some(ip("2001:db8::1"))
        );
        assert_eq!(
            super::client_ip(Some(ip("::ffff:10.0.0.2")), Some("1.2.3.4"), &trusted),
            Some(ip("1.2.3.4"))
        );
    }

    #[test]
    fn an_ipv6_address_is_keyed_on_its_64() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        assert_eq!(
            super::address_key(ip("2001:db8:1:2:aaaa::1")),
            super::address_key(ip("2001:db8:1:2:bbbb::9"))
        );
        assert_ne!(
            super::address_key(ip("2001:db8:1:2::1")),
            super::address_key(ip("2001:db8:1:3::1"))
        );
        assert_eq!(
            super::address_key(ip("::ffff:203.0.113.1")),
            "ip:203.0.113.1"
        );
    }

    fn defaults() -> RateLimitDefaults {
        RateLimitDefaults {
            query_cost: 1,
            procedure_cost: 1,
            proxy_cost: 1,
        }
    }

    fn cfg(capacity: u32, refill_rate: f64) -> RateLimitConfig {
        RateLimitConfig {
            capacity,
            refill_rate,
            scope: BudgetScope::Client,
            default_query_cost: 1,
            default_procedure_cost: 1,
            default_proxy_cost: 1,
        }
    }

    #[test]
    fn unregistered_key_is_not_rate_limited() {
        let rl = RateLimiter::new(defaults());
        for _ in 0..1000 {
            assert!(matches!(rl.check("anything", 1), CheckResult::Disabled));
        }
    }

    #[test]
    fn registered_client_is_rate_limited() {
        let rl = RateLimiter::new(defaults());
        rl.register_client_config("hvc_a".to_string(), cfg(3, 0.001));

        for _ in 0..3 {
            assert!(matches!(rl.check("hvc_a", 1), CheckResult::Allowed { .. }));
        }
        assert!(matches!(rl.check("hvc_a", 1), CheckResult::Limited { .. }));
    }

    #[test]
    fn cost_deducts_multiple_tokens() {
        let rl = RateLimiter::new(defaults());
        rl.register_client_config("hvc_a".to_string(), cfg(10, 0.001));

        assert!(matches!(
            rl.check("hvc_a", 5),
            CheckResult::Allowed { remaining: 5, .. }
        ));
        assert!(matches!(
            rl.check("hvc_a", 5),
            CheckResult::Allowed { remaining: 0, .. }
        ));
        assert!(matches!(rl.check("hvc_a", 5), CheckResult::Limited { .. }));
    }

    #[test]
    fn different_clients_get_separate_buckets() {
        let rl = RateLimiter::new(defaults());
        rl.register_client_config("hvc_a".to_string(), cfg(2, 0.001));
        rl.register_client_config("hvc_b".to_string(), cfg(2, 0.001));

        assert!(matches!(rl.check("hvc_a", 1), CheckResult::Allowed { .. }));
        assert!(matches!(rl.check("hvc_a", 1), CheckResult::Allowed { .. }));
        assert!(matches!(rl.check("hvc_a", 1), CheckResult::Limited { .. }));

        assert!(matches!(rl.check("hvc_b", 1), CheckResult::Allowed { .. }));
        assert!(matches!(rl.check("hvc_b", 1), CheckResult::Allowed { .. }));
        assert!(matches!(rl.check("hvc_b", 1), CheckResult::Limited { .. }));
    }

    #[test]
    fn a_client_limit_uses_its_overrides_only_when_both_are_set() {
        let rl = RateLimiter::new(defaults());
        for (key, capacity, refill, expected) in [
            ("hvc_both", Some(7), Some(0.5), (7, 0.5)),
            ("hvc_neither", None, None, (100, 2.0)),
            ("hvc_capacity", Some(7), None, (100, 2.0)),
            ("hvc_refill", None, Some(0.5), (100, 2.0)),
        ] {
            rl.register_client_limit(key.into(), capacity, refill, BudgetScope::Client, 100, 2.0);
            let cfg = rl.get_client_config(key).expect(key);
            assert_eq!((cfg.capacity, cfg.refill_rate), expected, "{key}");
        }
    }

    /// A client whose limit is turned off is not held to the instance
    /// default: a burst past the default capacity all goes through, and
    /// turning it off again after it had a bucket drops the bucket.
    #[test]
    fn a_client_with_its_limit_off_is_never_limited() {
        let rl = RateLimiter::new(defaults());
        rl.apply_client_limit(
            "hvc_off".into(),
            false,
            None,
            None,
            BudgetScope::Client,
            100,
            2.0,
        );
        for _ in 0..250 {
            assert!(matches!(rl.check("hvc_off", 1), CheckResult::Disabled));
        }

        rl.apply_client_limit(
            "hvc_was_on".into(),
            true,
            Some(1),
            Some(0.001),
            BudgetScope::Client,
            100,
            2.0,
        );
        assert!(matches!(
            rl.check("hvc_was_on", 1),
            CheckResult::Allowed { .. }
        ));
        assert!(matches!(
            rl.check("hvc_was_on", 1),
            CheckResult::Limited { .. }
        ));
        rl.apply_client_limit(
            "hvc_was_on".into(),
            false,
            Some(1),
            Some(0.001),
            BudgetScope::Client,
            100,
            2.0,
        );
        assert!(matches!(rl.check("hvc_was_on", 1), CheckResult::Disabled));
    }

    #[test]
    fn remove_client_config_disables_limiting() {
        let rl = RateLimiter::new(defaults());
        rl.register_client_config("hvc_temp".to_string(), cfg(1, 0.001));
        assert!(matches!(
            rl.check("hvc_temp", 1),
            CheckResult::Allowed { .. }
        ));
        assert!(matches!(
            rl.check("hvc_temp", 1),
            CheckResult::Limited { .. }
        ));

        rl.remove_client_config("hvc_temp");
        assert!(matches!(rl.check("hvc_temp", 1), CheckResult::Disabled));
    }

    #[test]
    fn default_cost_for_type_uses_seeded_defaults_when_no_client_override() {
        let rl = RateLimiter::new(RateLimitDefaults {
            query_cost: 2,
            procedure_cost: 5,
            proxy_cost: 3,
        });
        assert_eq!(rl.default_cost_for_type("nope", "query"), 2);
        assert_eq!(rl.default_cost_for_type("nope", "procedure"), 5);
        assert_eq!(rl.default_cost_for_type("nope", "proxy"), 3);
    }

    #[test]
    fn default_cost_for_type_uses_per_client_override() {
        let rl = RateLimiter::new(RateLimitDefaults {
            query_cost: 2,
            procedure_cost: 5,
            proxy_cost: 3,
        });
        rl.register_client_config(
            "hvc_a".to_string(),
            RateLimitConfig {
                capacity: 100,
                refill_rate: 1.0,
                scope: BudgetScope::Client,
                default_query_cost: 7,
                default_procedure_cost: 8,
                default_proxy_cost: 9,
            },
        );
        assert_eq!(rl.default_cost_for_type("hvc_a", "query"), 7);
        assert_eq!(rl.default_cost_for_type("hvc_a", "procedure"), 8);
        assert_eq!(rl.default_cost_for_type("hvc_a", "proxy"), 9);
    }

    fn per_user(rl: &RateLimiter, key: &str, capacity: i32) {
        rl.apply_client_limit(
            key.into(),
            true,
            Some(capacity),
            Some(0.001),
            BudgetScope::User,
            100,
            2.0,
        );
    }

    #[test]
    fn a_per_user_client_gives_each_user_a_budget_of_its_own() {
        let rl = RateLimiter::new(defaults());
        per_user(&rl, "hvc_app", 2);

        for _ in 0..2 {
            assert!(matches!(
                rl.check_as("hvc_app", Some("did:plc:alice"), 1),
                CheckResult::Allowed { limit: 2, .. }
            ));
        }
        assert!(matches!(
            rl.check_as("hvc_app", Some("did:plc:alice"), 1),
            CheckResult::Limited { .. }
        ));
        assert!(matches!(
            rl.check_as("hvc_app", Some("did:plc:bob"), 1),
            CheckResult::Allowed { .. }
        ));
        assert!(matches!(
            rl.check_as("hvc_app", None, 1),
            CheckResult::Allowed { .. }
        ));
    }

    #[test]
    fn calls_with_no_user_share_a_per_user_clients_budget() {
        let rl = RateLimiter::new(defaults());
        per_user(&rl, "hvc_app", 1);

        assert!(matches!(
            rl.check_as("hvc_app", None, 1),
            CheckResult::Allowed { .. }
        ));
        assert!(matches!(
            rl.check_as("hvc_app", None, 1),
            CheckResult::Limited { .. }
        ));
    }

    #[test]
    fn a_client_scoped_client_shares_one_budget_between_users() {
        let rl = RateLimiter::new(defaults());
        rl.register_client_config("hvc_app".into(), cfg(1, 0.001));

        assert!(matches!(
            rl.check_as("hvc_app", Some("did:plc:alice"), 1),
            CheckResult::Allowed { .. }
        ));
        assert!(matches!(
            rl.check_as("hvc_app", Some("did:plc:bob"), 1),
            CheckResult::Limited { .. }
        ));
    }

    #[test]
    fn moving_a_client_back_to_one_budget_drops_its_users_budgets() {
        let rl = RateLimiter::new(defaults());
        per_user(&rl, "hvc_app", 1);
        per_user(&rl, "hvc_other", 1);
        rl.check_as("hvc_app", Some("did:plc:alice"), 1);
        rl.check_as("hvc_other", Some("did:plc:alice"), 1);

        rl.apply_client_limit(
            "hvc_app".into(),
            true,
            Some(1),
            Some(0.001),
            BudgetScope::Client,
            100,
            2.0,
        );
        assert!(!rl.has_bucket("hvc_app#did:plc:alice"));
        assert!(rl.has_bucket("hvc_other#did:plc:alice"));
    }

    #[test]
    fn a_per_user_client_on_the_instance_default_gives_each_user_the_default() {
        let rl = RateLimiter::new(defaults());
        rl.apply_client_limit(
            "hvc_app".into(),
            true,
            None,
            None,
            BudgetScope::User,
            1,
            0.001,
        );
        assert!(matches!(
            rl.check_or_default("hvc_app", Some("did:plc:alice"), 1, 50, 1.0),
            CheckResult::Allowed { limit: 1, .. }
        ));
        assert!(matches!(
            rl.check_or_default("hvc_app", Some("did:plc:alice"), 1, 50, 1.0),
            CheckResult::Limited { .. }
        ));
        assert!(matches!(
            rl.check_or_default("hvc_app", Some("did:plc:bob"), 1, 50, 1.0),
            CheckResult::Allowed { limit: 1, .. }
        ));
    }

    #[test]
    fn a_stored_scope_reads_back() {
        for scope in [BudgetScope::Client, BudgetScope::User] {
            assert_eq!(BudgetScope::from_column(scope.as_str()), scope);
        }
        assert_eq!(BudgetScope::from_column("unknown"), BudgetScope::Client);
    }

    #[test]
    fn a_budget_is_named_by_its_kind_alone() {
        assert_eq!(RateBudget::of_key("anonymous"), RateBudget::Shared);
        assert_eq!(RateBudget::of_key("service:did:plc:x"), RateBudget::Service);
        assert_eq!(RateBudget::of_key("user:did:plc:x"), RateBudget::User);
        assert_eq!(RateBudget::of_key("ip:203.0.113.1"), RateBudget::Address);
        assert_eq!(RateBudget::of_key("ip6:2001:db8::/64"), RateBudget::Address);
        assert_eq!(RateBudget::of_key("hvc_0123"), RateBudget::Client);
        for budget in [
            RateBudget::User,
            RateBudget::Address,
            RateBudget::Client,
            RateBudget::Service,
            RateBudget::Shared,
        ] {
            let message = budget.message(3);
            for private in ["did:", "203.0.113", "hvc_"] {
                assert!(!message.contains(private), "{message}");
            }
        }
    }

    #[test]
    fn caller_budgets_are_shared_unless_chosen_with_known_proxies() {
        use CallerBudgets::{PerCaller, Shared};
        assert_eq!(CallerBudgets::parse(" per_caller "), Some(PerCaller));
        assert_eq!(CallerBudgets::parse("shared"), Some(Shared));
        assert_eq!(CallerBudgets::parse("on"), None);
        assert!(validate_caller_budgets(CALLER_BUDGETS_KEY, "on").is_err());
        assert!(validate_caller_budgets("app_name", "on").is_ok());

        let setting = CallerBudgetsSetting::default();
        assert_eq!(setting.chosen(), Shared);
        assert_eq!(setting.effective(true), Shared);
        setting.set(PerCaller);
        assert_eq!(setting.effective(true), PerCaller);
        assert_eq!(setting.effective(false), Shared);
    }

    #[tokio::test]
    async fn the_setting_follows_the_database() {
        let pool = crate::test_support::migrated_memory_pool().await;
        let backend = crate::db::DatabaseBackend::Sqlite;
        let setting = CallerBudgetsSetting::load(&pool, backend).await;
        assert_eq!(setting.chosen(), CallerBudgets::Shared);

        crate::admin::settings::put_setting(&pool, CALLER_BUDGETS_KEY, "per_caller", backend)
            .await
            .unwrap();
        setting.refresh(&pool, backend).await;
        assert_eq!(setting.chosen(), CallerBudgets::PerCaller);

        crate::admin::settings::put_setting(&pool, CALLER_BUDGETS_KEY, "bogus", backend)
            .await
            .unwrap();
        setting.refresh(&pool, backend).await;
        assert_eq!(setting.chosen(), CallerBudgets::Shared);
    }

    #[test]
    fn an_unacceptable_value_is_reported_once_per_change() {
        let setting = CallerBudgetsSetting::default();
        let bogus = || Some("bogus".to_string());
        assert_eq!(setting.newly_rejected(bogus()), bogus());
        assert_eq!(setting.newly_rejected(bogus()), None);
        assert_eq!(
            setting.newly_rejected(Some("other".into())),
            Some("other".into())
        );
        assert_eq!(setting.newly_rejected(None), None);
        assert_eq!(setting.newly_rejected(bogus()), bogus());
    }
}
