use std::collections::HashMap;
use std::error::Error as StdError;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use dashmap::mapref::entry::Entry;
use http::Extensions;
use once_cell::sync::Lazy;
use parking_lot::RwLock;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Certificate, Client, ClientBuilder, Request, Response, redirect::Policy};
use reqwest_middleware::{ClientWithMiddleware, Middleware, Next};
use reqwest_retry::{
    RetryTransientMiddleware, Retryable, RetryableStrategy, default_on_request_failure,
    policies::ExponentialBackoff,
};

use crate::error::{Error, Result};

// The default number of retries for transient transport failures.
const DEFAULT_MAX_RETRIES: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DnsOverride {
    pub domain: String,
    pub addrs: Vec<SocketAddr>,
}

// Shared reqwest clients are cached by these settings. Keep this key
// low-cardinality and effectively process-wide; request-scoped values do not
// belong here because they fragment client reuse and connection pooling.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClientSettings {
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub pool_idle_timeout: Duration,
    pub pool_max_idle_per_host: usize,
    // Force HTTP/1.1 for providers whose high-concurrency path performs better without HTTP/2 multiplexing.
    pub http1_only: bool,
    pub user_agent: String,
    pub dns_overrides: Vec<DnsOverride>,
    pub follow_redirects: bool,
    pub additional_ca_bundle: Option<String>,
}

impl Default for ClientSettings {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(600),
            pool_idle_timeout: Duration::from_secs(90),
            pool_max_idle_per_host: 16,
            http1_only: false,
            user_agent: format!("braintrust-llm-router/{}", env!("CARGO_PKG_VERSION")),
            dns_overrides: Vec::new(),
            follow_redirects: true,
            additional_ca_bundle: None,
        }
    }
}

/// Starts a reqwest builder pinned to rustls.
pub fn rustls_client_builder() -> ClientBuilder {
    ClientBuilder::new().use_rustls_tls()
}

/// Everything in `settings` except DNS overrides, which [`build_client`] applies
/// through a [`PinnedResolver`].
fn client_builder(settings: &ClientSettings) -> Result<ClientBuilder> {
    let mut builder = rustls_client_builder()
        .connect_timeout(settings.connect_timeout)
        .timeout(settings.request_timeout)
        .pool_idle_timeout(settings.pool_idle_timeout)
        .pool_max_idle_per_host(settings.pool_max_idle_per_host)
        .user_agent(&settings.user_agent);

    #[cfg(target_os = "macos")]
    {
        // Hickory snapshots the DNS configuration and can become stale after a network change.
        builder = builder.no_hickory_dns();
    }

    if settings.http1_only {
        builder = builder.http1_only();
    }

    if !settings.follow_redirects {
        builder = builder.redirect(Policy::none());
    }

    add_additional_ca_bundle(builder, settings.additional_ca_bundle.as_deref())
}

pub fn add_additional_ca_bundle(
    mut builder: ClientBuilder,
    additional_ca_bundle: Option<&str>,
) -> Result<ClientBuilder> {
    let Some(additional_ca_bundle) = additional_ca_bundle else {
        return Ok(builder);
    };

    let certificates = Certificate::from_pem_bundle(additional_ca_bundle.as_bytes())?;
    if certificates.is_empty() {
        return Err(Error::InvalidRequest(
            "additional CA bundle contains no certificates".to_string(),
        ));
    }

    for certificate in certificates {
        builder = builder.add_root_certificate(certificate);
    }
    Ok(builder)
}

pub fn build_middleware_client(settings: &ClientSettings) -> Result<ClientWithMiddleware> {
    if let Some(existing) = OVERRIDE_CLIENT.read().clone() {
        return Ok(existing);
    }

    #[cfg(feature = "tracing")]
    let client_span = tracing::info_span!(
        "bt.router.http_client",
        cache.hit = tracing::field::Empty,
        client.request_timeout_ms = settings.request_timeout.as_millis() as u64,
        client.connect_timeout_ms = settings.connect_timeout.as_millis() as u64,
        client.pool_idle_timeout_ms = settings.pool_idle_timeout.as_millis() as u64,
        client.pool_max_idle_per_host = settings.pool_max_idle_per_host as u64,
        client.http1_only = settings.http1_only,
    );

    #[cfg(feature = "tracing")]
    return client_span.in_scope(|| build_middleware_client_inner(settings));

    #[cfg(not(feature = "tracing"))]
    {
        build_middleware_client_inner(settings)
    }
}

fn build_middleware_client_inner(settings: &ClientSettings) -> Result<ClientWithMiddleware> {
    let key = shared_client_key(settings);
    let cached = SHARED_CLIENTS
        .get(&key)
        .map(|shared| shared.checkout(&settings.dns_overrides));

    #[cfg(feature = "tracing")]
    tracing::Span::current().record("cache.hit", cached.is_some());

    if let Some(existing) = cached {
        return Ok(existing);
    }

    let pins = (!settings.dns_overrides.is_empty()).then(|| {
        let pins = Arc::new(PinnedAddrs::default());
        pins.update(&settings.dns_overrides);
        pins
    });

    #[cfg(feature = "tracing")]
    let client = tracing::info_span!(
        "bt.router.http_client.build",
        client.request_timeout_ms = settings.request_timeout.as_millis() as u64,
        client.connect_timeout_ms = settings.connect_timeout.as_millis() as u64,
        client.pool_idle_timeout_ms = settings.pool_idle_timeout.as_millis() as u64,
        client.pool_max_idle_per_host = settings.pool_max_idle_per_host as u64,
        client.http1_only = settings.http1_only,
    )
    .in_scope(|| {
        let client = build_client(settings, pins.clone())?;
        Ok::<ClientWithMiddleware, Error>(build_retrying_middleware_client(client))
    })?;

    #[cfg(not(feature = "tracing"))]
    let client = {
        let client = build_client(settings, pins.clone())?;
        build_retrying_middleware_client(client)
    };

    let client = match SHARED_CLIENTS.entry(key) {
        // Another caller cached this client first; use theirs with our addresses.
        Entry::Occupied(entry) => return Ok(entry.get().checkout(&settings.dns_overrides)),
        Entry::Vacant(entry) => entry.insert(SharedClient::new(client, pins)).client.clone(),
    };
    evict_shared_clients(
        &SHARED_CLIENTS,
        now_millis(),
        SHARED_CLIENT_IDLE_TTL,
        MAX_SHARED_CLIENTS,
    );
    Ok(client)
}

fn build_client(settings: &ClientSettings, pins: Option<Arc<PinnedAddrs>>) -> Result<Client> {
    let mut builder = client_builder(settings)?;
    if let Some(pins) = pins {
        builder = builder.dns_resolver(PinnedResolver(pins));
    }
    builder.build().map_err(Error::from)
}

/// Shared clients are keyed by the domains and ports they pin, not by the IP
/// addresses those domains resolved to. Callers re-resolve and re-validate hosts
/// on their own schedule; keying by IP would build and retain a new client every
/// time a provider's DNS answer changes (CDN rotation, record order).
///
/// Ports stay in the key because they choose the destination: a URL without an
/// explicit port connects to the pinned address's port. Clients for the same
/// domain on different ports must not share, and overwrite, each other's pins.
fn shared_client_key(settings: &ClientSettings) -> ClientSettings {
    let mut key = settings.clone();
    for override_entry in &mut key.dns_overrides {
        override_entry.domain.make_ascii_lowercase();
        let mut ports = override_entry
            .addrs
            .iter()
            .map(|addr| SocketAddr::from((Ipv4Addr::UNSPECIFIED, addr.port())))
            .collect::<Vec<_>>();
        ports.sort_unstable();
        ports.dedup();
        override_entry.addrs = ports;
    }
    key
}

/// The most recently supplied addresses for each domain a shared client pins.
#[derive(Debug, Default)]
struct PinnedAddrs(RwLock<HashMap<String, Arc<Vec<SocketAddr>>>>);

impl PinnedAddrs {
    fn update(&self, overrides: &[DnsOverride]) {
        let current = |pins: &HashMap<String, Arc<Vec<SocketAddr>>>, entry: &DnsOverride| {
            pins.get(&entry.domain.to_ascii_lowercase())
                .is_some_and(|addrs| addrs[..] == entry.addrs[..])
        };
        // Most checkouts repeat the cached answer; only take the write lock to change it.
        if overrides.iter().all(|entry| current(&self.0.read(), entry)) {
            return;
        }
        let mut pins = self.0.write();
        for entry in overrides {
            if !current(&pins, entry) {
                pins.insert(
                    entry.domain.to_ascii_lowercase(),
                    Arc::new(entry.addrs.clone()),
                );
            }
        }
    }

    fn get(&self, domain: &str) -> Option<Arc<Vec<SocketAddr>>> {
        self.0.read().get(domain).cloned()
    }
}

/// Resolves pinned domains to their latest supplied addresses, so new connections
/// from a long-lived shared client follow each caller's validated DNS answer.
/// Other names use the system resolver, as reqwest's default resolver does.
struct PinnedResolver(Arc<PinnedAddrs>);

impl Resolve for PinnedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        if let Some(addrs) = self.0.get(name.as_str()) {
            let addrs: Addrs = Box::new(Vec::clone(&addrs).into_iter());
            return Box::pin(std::future::ready(Ok(addrs)));
        }
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs = tokio::task::spawn_blocking(move || (host.as_str(), 0).to_socket_addrs())
                .await
                .map_err(|error| Box::new(error) as Box<dyn StdError + Send + Sync>)??
                .collect::<Vec<_>>();
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// Shared clients idle this long are dropped from the cache once it reaches
/// [`MAX_SHARED_CLIENTS`]. Requests already holding a client are unaffected.
const SHARED_CLIENT_IDLE_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_SHARED_CLIENTS: usize = 512;

static CACHE_EPOCH: Lazy<Instant> = Lazy::new(Instant::now);

fn now_millis() -> u64 {
    CACHE_EPOCH.elapsed().as_millis() as u64
}

struct SharedClient {
    client: ClientWithMiddleware,
    pins: Option<Arc<PinnedAddrs>>,
    last_used_ms: AtomicU64,
}

impl SharedClient {
    fn new(client: ClientWithMiddleware, pins: Option<Arc<PinnedAddrs>>) -> Self {
        Self {
            client,
            pins,
            last_used_ms: AtomicU64::new(now_millis()),
        }
    }

    fn checkout(&self, overrides: &[DnsOverride]) -> ClientWithMiddleware {
        if let Some(pins) = &self.pins {
            pins.update(overrides);
        }
        self.last_used_ms.store(now_millis(), Ordering::Relaxed);
        self.client.clone()
    }
}

/// Keeps the cache bounded: once it exceeds `capacity`, drop entries idle longer
/// than `idle_ttl`, then the least recently used until it fits.
fn evict_shared_clients(
    clients: &DashMap<ClientSettings, SharedClient>,
    now_ms: u64,
    idle_ttl: Duration,
    capacity: usize,
) {
    if clients.len() <= capacity {
        return;
    }
    let idle_ms = idle_ttl.as_millis() as u64;
    clients.retain(|_, shared| {
        now_ms.saturating_sub(shared.last_used_ms.load(Ordering::Relaxed)) < idle_ms
    });
    let excess = clients.len().saturating_sub(capacity);
    if excess == 0 {
        return;
    }
    let mut by_age = clients
        .iter()
        .map(|entry| {
            (
                entry.last_used_ms.load(Ordering::Relaxed),
                entry.key().clone(),
            )
        })
        .collect::<Vec<_>>();
    by_age.sort_unstable_by_key(|(last_used_ms, _)| *last_used_ms);
    for (_, key) in by_age.into_iter().take(excess) {
        clients.remove(&key);
    }
}

fn build_retrying_middleware_client(client: Client) -> ClientWithMiddleware {
    let retry_policy = ExponentialBackoff::builder().build_with_max_retries(DEFAULT_MAX_RETRIES);
    let retry_middleware = RetryTransientMiddleware::new_with_policy_and_strategy(
        retry_policy,
        ConnectionRetryStrategy,
    );

    reqwest_middleware::ClientBuilder::new(client)
        .with(retry_middleware)
        // Time each retry attempt through response headers, including connection acquisition,
        // setup, upload, and upstream processing; exclude retry backoff and response body reads.
        .with(ResponseMetadataMiddleware)
        .build()
}

#[derive(Clone, Default)]
pub struct HttpRequestStats(Arc<parking_lot::Mutex<HttpRequestMeasurements>>);

#[derive(Default)]
struct HttpRequestMeasurements {
    elapsed: Duration,
    attempts: u32,
    last_response_peer_address: Option<SocketAddr>,
}

tokio::task_local! {
    static HTTP_REQUEST_STATS: HttpRequestStats;
}

impl HttpRequestStats {
    pub async fn scope<F: std::future::Future>(&self, future: F) -> F::Output {
        HTTP_REQUEST_STATS.scope(self.clone(), future).await
    }

    pub fn snapshot(&self) -> Option<(f64, u32)> {
        let stats = self.0.lock();
        (stats.attempts > 0).then_some((stats.elapsed.as_secs_f64() * 1000.0, stats.attempts))
    }

    pub fn last_response_peer_address(&self) -> Option<SocketAddr> {
        self.0.lock().last_response_peer_address
    }
}

struct HttpAttemptTimer {
    stats: HttpRequestStats,
    started: tokio::time::Instant,
}

impl HttpAttemptTimer {
    fn start(extensions: &mut Extensions) -> Option<Arc<Self>> {
        if extensions
            .get::<Weak<Self>>()
            .and_then(Weak::upgrade)
            .is_some()
        {
            return None;
        }
        let stats = HTTP_REQUEST_STATS.try_with(Clone::clone).ok()?;
        stats.0.lock().attempts += 1;
        let timer = Arc::new(Self {
            stats,
            started: tokio::time::Instant::now(),
        });
        extensions.insert(Arc::downgrade(&timer));
        Some(timer)
    }
}

impl Drop for HttpAttemptTimer {
    fn drop(&mut self) {
        self.stats.0.lock().elapsed += self.started.elapsed();
    }
}

struct ResponseMetadataMiddleware;

#[async_trait::async_trait]
impl Middleware for ResponseMetadataMiddleware {
    async fn handle(
        &self,
        req: Request,
        extensions: &mut Extensions,
        next: Next<'_>,
    ) -> reqwest_middleware::Result<Response> {
        let timer = HttpAttemptTimer::start(extensions);
        let response = next.run(req, extensions).await?;
        if let Some(timer) = &timer {
            timer.stats.0.lock().last_response_peer_address = response.remote_addr();
        }

        #[cfg(feature = "tracing")]
        tracing::Span::current().record(
            "http.response.version",
            http_version_label(response.version()),
        );

        Ok(response)
    }
}

#[cfg(feature = "tracing")]
fn http_version_label(version: reqwest::Version) -> &'static str {
    match version {
        reqwest::Version::HTTP_09 => "HTTP/0.9",
        reqwest::Version::HTTP_10 => "HTTP/1.0",
        reqwest::Version::HTTP_11 => "HTTP/1.1",
        reqwest::Version::HTTP_2 => "HTTP/2",
        reqwest::Version::HTTP_3 => "HTTP/3",
        _ => "unknown",
    }
}

fn retryable_transport_failure(err: &reqwest_middleware::Error) -> Option<Retryable> {
    if is_request_timeout(err) {
        return None;
    }

    let retryable = match default_on_request_failure(err) {
        Some(Retryable::Transient) => Some(Retryable::Transient),
        default_retryability => match err {
            reqwest_middleware::Error::Reqwest(err) if chain_has_connection_io_error(err) => {
                Some(Retryable::Transient)
            }
            reqwest_middleware::Error::Middleware(err)
                if chain_has_connection_io_error(err.as_ref()) =>
            {
                Some(Retryable::Transient)
            }
            _ => default_retryability,
        },
    };

    #[cfg(feature = "tracing")]
    if matches!(retryable, Some(Retryable::Transient)) {
        tracing::warn!(
            error = %err,
            error_debug = ?err,
            "retrying middleware request after transient error"
        );
    }

    retryable
}

fn is_request_timeout(err: &reqwest_middleware::Error) -> bool {
    match err {
        reqwest_middleware::Error::Reqwest(err) => err.is_timeout() && !err.is_connect(),
        reqwest_middleware::Error::Middleware(err) => err.chain().any(|source| {
            source
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|err| err.is_timeout() && !err.is_connect())
        }),
    }
}

fn chain_has_connection_io_error(err: &(dyn StdError + 'static)) -> bool {
    // Reqwest does not always classify mid-flight resets as `is_connect()`, so
    // inspect the source chain for concrete socket teardown errors as well.
    let mut current: Option<&(dyn StdError + 'static)> = Some(err);
    while let Some(source) = current {
        if let Some(io_err) = source.downcast_ref::<std::io::Error>()
            && matches!(
                io_err.kind(),
                ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::NotConnected
            )
        {
            return true;
        }
        current = source.source();
    }
    false
}

#[derive(Clone, Copy, Debug)]
struct ConnectionRetryStrategy;

impl RetryableStrategy for ConnectionRetryStrategy {
    fn handle(
        &self,
        result: &std::result::Result<reqwest::Response, reqwest_middleware::Error>,
    ) -> Option<Retryable> {
        match result {
            Ok(_) => None,
            Err(err) => retryable_transport_failure(err).or(Some(Retryable::Fatal)),
        }
    }
}

static OVERRIDE_CLIENT: Lazy<RwLock<Option<ClientWithMiddleware>>> =
    Lazy::new(|| RwLock::new(None));
static SHARED_CLIENTS: Lazy<DashMap<ClientSettings, SharedClient>> = Lazy::new(DashMap::new);

pub fn set_override_client(client: ClientWithMiddleware) {
    *OVERRIDE_CLIENT.write() = Some(
        reqwest_middleware::ClientBuilder::from_client(client)
            .with(ResponseMetadataMiddleware)
            .build(),
    );
}

pub fn clear_override_client() {
    *OVERRIDE_CLIENT.write() = None;
}

#[cfg(test)]
fn clear_cached_clients() {
    SHARED_CLIENTS.clear();
}

#[cfg(test)]
fn has_cached_client(settings: &ClientSettings) -> bool {
    SHARED_CLIENTS.contains_key(&shared_client_key(settings))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::thread;

    use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
    use rustls::{ServerConfig, ServerConnection, StreamOwned};

    use super::*;
    use serial_test::serial;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };

    struct DelayedTransport {
        fail_next: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl Middleware for DelayedTransport {
        async fn handle(
            &self,
            req: Request,
            _: &mut Extensions,
            _: Next<'_>,
        ) -> reqwest_middleware::Result<Response> {
            let delay = if req.url().path() == "/slow" { 100 } else { 10 };
            tokio::time::sleep(Duration::from_millis(delay)).await;
            if self
                .fail_next
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(reqwest_middleware::Error::Middleware(
                    std::io::Error::from(ErrorKind::ConnectionReset).into(),
                ));
            }
            Ok(http::Response::new("ok").into())
        }
    }

    fn timed_test_client(fail_first: bool) -> ClientWithMiddleware {
        reqwest_middleware::ClientBuilder::from_client(build_retrying_middleware_client(
            Client::new(),
        ))
        .with(DelayedTransport {
            fail_next: std::sync::atomic::AtomicBool::new(fail_first),
        })
        .build()
    }

    #[tokio::test(start_paused = true)]
    async fn http_stats_isolate_concurrent_requests_on_a_shared_client() {
        let client = timed_test_client(false);
        let fast = HttpRequestStats::default();
        let slow = HttpRequestStats::default();
        let (fast_response, slow_response) = tokio::join!(
            fast.scope(client.get("http://localhost/fast").send()),
            slow.scope(client.get("http://localhost/slow").send()),
        );
        assert_eq!(fast_response.unwrap().text().await.unwrap(), "ok");
        assert_eq!(slow_response.unwrap().text().await.unwrap(), "ok");
        assert_eq!(fast.snapshot(), Some((10.0, 1)));
        assert_eq!(slow.snapshot(), Some((100.0, 1)));
        assert!(HttpAttemptTimer::start(&mut Extensions::new()).is_none());
        assert!(HttpRequestStats::default().snapshot().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn http_stats_include_cancelled_attempts_and_exclude_time_between_attempts() {
        let client = timed_test_client(false);
        let stats = HttpRequestStats::default();
        stats
            .scope(async {
                let result = tokio::time::timeout(
                    Duration::from_millis(20),
                    client.get("http://localhost/slow").send(),
                )
                .await;
                assert!(result.is_err());
                tokio::time::sleep(Duration::from_secs(1)).await;
                client.get("http://localhost/fast").send().await.unwrap();
            })
            .await;
        assert_eq!(stats.snapshot(), Some((30.0, 2)));
    }

    #[tokio::test(start_paused = true)]
    async fn http_stats_count_each_middleware_retry() {
        let client = timed_test_client(true);
        let stats = HttpRequestStats::default();
        let response = stats
            .scope(client.get("http://localhost/fast").send())
            .await
            .unwrap();
        assert_eq!(response.text().await.unwrap(), "ok");
        assert_eq!(stats.snapshot(), Some((20.0, 2)));
    }

    #[tokio::test]
    #[serial]
    async fn http_stats_cover_default_and_override_clients_without_duplicate_attempts() {
        struct ClearOverride;
        impl Drop for ClearOverride {
            fn drop(&mut self) {
                clear_override_client();
            }
        }
        let _cleanup = ClearOverride;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(10)))
            .mount(&server)
            .await;
        for override_client in [
            None,
            Some(ClientWithMiddleware::from(Client::new())),
            Some(build_retrying_middleware_client(Client::new())),
        ] {
            match override_client {
                Some(client) => set_override_client(client),
                None => clear_override_client(),
            }
            for _ in 0..2 {
                let client = build_middleware_client(&ClientSettings::default()).unwrap();
                let stats = HttpRequestStats::default();
                assert_eq!(stats.last_response_peer_address(), None);
                stats.scope(client.get(server.uri()).send()).await.unwrap();
                let (elapsed_ms, attempts) = stats.snapshot().unwrap();
                assert!(elapsed_ms >= 10.0);
                assert_eq!(attempts, 1);
                assert_eq!(stats.last_response_peer_address(), Some(*server.address()));
            }
        }
    }

    // Fixed localhost-only TLS material for these tests. The private key does not authenticate to
    // any external service and has no value outside the synthetic test certificate chain.
    const TEST_CA_CERT: &str = include_str!("../testdata/custom-ca/ca-cert.pem");
    const UNRELATED_CA_CERT: &str = include_str!("../testdata/custom-ca/unrelated-ca-cert.pem");
    const TEST_SERVER_CERT: &str = include_str!("../testdata/custom-ca/server-cert.pem");
    const TEST_SERVER_KEY: &str = include_str!("../testdata/custom-ca/server-key.pem");

    fn spawn_https_server() -> (String, thread::JoinHandle<std::io::Result<()>>) {
        let certificates = CertificateDer::pem_slice_iter(TEST_SERVER_CERT.as_bytes())
            .collect::<std::result::Result<Vec<_>, _>>()
            .expect("server certificate");
        let private_key =
            PrivateKeyDer::from_pem_slice(TEST_SERVER_KEY.as_bytes()).expect("server private key");
        let config =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("TLS protocol versions")
                .with_no_client_auth()
                .with_single_cert(certificates, private_key)
                .expect("TLS server config");
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind TLS server");
        let address = listener.local_addr().expect("TLS server address");

        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept()?;
            let connection =
                ServerConnection::new(Arc::new(config)).map_err(std::io::Error::other)?;
            let mut stream = StreamOwned::new(connection, stream);
            let mut request = [0; 1024];
            let bytes_read = stream.read(&mut request)?;
            if bytes_read == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
            }
            stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
            )?;
            stream.flush()
        });

        (format!("https://localhost:{}/", address.port()), handle)
    }

    #[test]
    #[serial]
    fn build_middleware_client_with_no_override() {
        clear_override_client();
        clear_cached_clients();
        let client = build_middleware_client(&ClientSettings::default());
        assert!(client.is_ok());
    }

    #[test]
    #[serial]
    fn build_middleware_client_reuses_cached_client_for_same_settings() {
        clear_override_client();
        clear_cached_clients();

        let settings = ClientSettings::default();
        let first = build_middleware_client(&settings).expect("first client");
        let second = build_middleware_client(&settings).expect("second client");

        assert!(has_cached_client(&settings));
        assert_eq!(format!("{first:?}"), format!("{second:?}"));
    }

    #[test]
    #[serial]
    fn build_middleware_client_creates_distinct_cached_clients_for_distinct_settings() {
        clear_override_client();
        clear_cached_clients();

        let first_settings = ClientSettings::default();
        let second_settings = ClientSettings {
            request_timeout: Duration::from_secs(30),
            ..ClientSettings::default()
        };

        build_middleware_client(&first_settings).expect("first client");
        build_middleware_client(&second_settings).expect("second client");

        assert!(has_cached_client(&first_settings));
        assert!(has_cached_client(&second_settings));
    }

    #[test]
    #[serial]
    fn build_middleware_client_reuses_cached_client_for_same_dns_overrides() {
        clear_override_client();
        clear_cached_clients();

        let settings = ClientSettings {
            dns_overrides: vec![DnsOverride {
                domain: "example.com".to_string(),
                addrs: vec!["127.0.0.1:443".parse().expect("socket addr")],
            }],
            ..ClientSettings::default()
        };

        let first = build_middleware_client(&settings).expect("first client");
        let second = build_middleware_client(&settings).expect("second client");

        assert!(has_cached_client(&settings));
        assert_eq!(format!("{first:?}"), format!("{second:?}"));
    }

    fn pinned_settings(domain: &str, addrs: &[&str]) -> ClientSettings {
        ClientSettings {
            connect_timeout: Duration::from_millis(300),
            follow_redirects: false,
            dns_overrides: vec![DnsOverride {
                domain: domain.to_string(),
                addrs: addrs
                    .iter()
                    .map(|addr| addr.parse().expect("socket addr"))
                    .collect(),
            }],
            ..ClientSettings::default()
        }
    }

    /// Other tests share the process-wide cache, so count only this domain's clients.
    fn cached_clients_pinning(domain: &str) -> usize {
        SHARED_CLIENTS
            .iter()
            .filter(|entry| {
                entry
                    .key()
                    .dns_overrides
                    .iter()
                    .any(|entry| entry.domain == domain)
            })
            .count()
    }

    #[test]
    #[serial]
    fn build_middleware_client_keeps_one_cached_client_as_pinned_addresses_change() {
        clear_override_client();
        clear_cached_clients();

        for last_octet in 1..=50 {
            let addrs = [
                "127.0.0.1:443".to_string(),
                format!("127.0.0.{last_octet}:443"),
            ];
            let addrs = addrs.iter().map(String::as_str).collect::<Vec<_>>();
            build_middleware_client(&pinned_settings("Rotating.Example.com", &addrs))
                .expect("pinned client");
        }

        assert_eq!(cached_clients_pinning("rotating.example.com"), 1);
        assert!(has_cached_client(&pinned_settings(
            "rotating.example.com",
            &["127.0.0.1:443"]
        )));
    }

    /// Whether a request failed to connect, rather than failing name resolution or
    /// reaching a server. Hosts without IPv6 loopback report `AddrNotAvailable`.
    fn is_connection_failure(error: &reqwest_middleware::Error) -> bool {
        fn failed(source: &(dyn StdError + 'static)) -> bool {
            source
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| {
                    matches!(
                        error.kind(),
                        ErrorKind::ConnectionRefused | ErrorKind::AddrNotAvailable
                    )
                })
        }
        match error {
            reqwest_middleware::Error::Reqwest(error) => {
                let mut source: Option<&(dyn StdError + 'static)> = Some(error);
                while let Some(current) = source {
                    if failed(current) {
                        return true;
                    }
                    source = current.source();
                }
                false
            }
            reqwest_middleware::Error::Middleware(error) => error.chain().any(failed),
        }
    }

    async fn mock_server_answering(status: u16) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/pinned"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    #[serial]
    async fn pinned_clients_connect_to_the_latest_supplied_addresses() {
        clear_override_client();
        clear_cached_clients();
        let server = mock_server_answering(200).await;
        // Without a port in the URL, connections use the pinned address's port.
        let url = "http://pinned.test/pinned";
        let port = server.address().port();
        // The mock server listens on IPv4 loopback only, so IPv6 loopback on the same
        // port does not reach it.
        let unreachable = format!("[::1]:{port}");
        let first = build_middleware_client(&pinned_settings("pinned.test", &[&unreachable]))
            .expect("first client");
        let error = first
            .get(url)
            .send()
            .await
            .expect_err("pinned to an address nothing listens on");
        assert!(is_connection_failure(&error), "unexpected error: {error:?}");

        let reachable = format!("127.0.0.1:{port}");
        let second = build_middleware_client(&pinned_settings("pinned.test", &[&reachable]))
            .expect("second client");
        assert_eq!(cached_clients_pinning("pinned.test"), 1);
        for client in [&second, &first] {
            let response = client
                .get(url)
                .send()
                .await
                .expect("pinned to the mock server");
            assert_eq!(response.status(), 200);
        }
    }

    #[tokio::test]
    #[serial]
    async fn pinned_clients_for_one_domain_on_different_ports_keep_their_own_pins() {
        clear_override_client();
        clear_cached_clients();
        let first_server = mock_server_answering(200).await;
        let second_server = mock_server_answering(202).await;
        let url = "http://pinned.test/pinned";
        // Build both clients before either sends, so a shared client would already
        // hold the second server's pin when the first request resolves.
        let first = build_middleware_client(&pinned_settings(
            "pinned.test",
            &[&first_server.address().to_string()],
        ))
        .expect("first client");
        let second = build_middleware_client(&pinned_settings(
            "pinned.test",
            &[&second_server.address().to_string()],
        ))
        .expect("second client");

        assert_eq!(cached_clients_pinning("pinned.test"), 2);
        for (client, status) in [(&first, 200), (&second, 202), (&first, 200)] {
            let response = client
                .get(url)
                .send()
                .await
                .expect("pinned to a mock server");
            assert_eq!(response.status(), status);
        }
    }

    #[test]
    fn shared_client_cache_drops_idle_then_least_recently_used_entries() {
        let clients = DashMap::new();
        let used_at = |minutes: u64| {
            let key = shared_client_key(&pinned_settings(
                &format!("host{minutes}.example.com"),
                &["127.0.0.1:443"],
            ));
            let shared = SharedClient::new(build_retrying_middleware_client(Client::new()), None);
            shared
                .last_used_ms
                .store(minutes * 60_000, Ordering::Relaxed);
            clients.insert(key.clone(), shared);
            key
        };
        let idle = used_at(0);
        let oldest_active = used_at(25);
        let recent = used_at(28);
        let newest = used_at(29);

        evict_shared_clients(&clients, 30 * 60_000, Duration::from_secs(10 * 60), 2);

        assert!(!clients.contains_key(&idle));
        assert!(!clients.contains_key(&oldest_active));
        assert!(clients.contains_key(&recent));
        assert!(clients.contains_key(&newest));

        let third = used_at(30);
        clients.remove(&third);
        evict_shared_clients(&clients, 50 * 60_000, Duration::from_secs(10 * 60), 2);
        assert_eq!(clients.len(), 2, "eviction only runs over capacity");
    }

    #[test]
    fn default_request_timeout_is_600_seconds() {
        assert_eq!(
            ClientSettings::default().request_timeout,
            Duration::from_secs(600)
        );
    }

    #[test]
    fn build_client_rejects_a_bundle_without_certificates() {
        let settings = ClientSettings {
            additional_ca_bundle: Some("not a certificate".to_string()),
            ..ClientSettings::default()
        };

        let error = build_client(&settings, None).expect_err("certificate-free bundle should fail");
        assert_eq!(
            error.to_string(),
            "invalid request: additional CA bundle contains no certificates"
        );
    }

    #[test]
    fn build_client_rejects_malformed_certificate_pem() {
        let settings = ClientSettings {
            additional_ca_bundle: Some(
                "-----BEGIN CERTIFICATE-----\nnot-base64\n-----END CERTIFICATE-----".to_string(),
            ),
            ..ClientSettings::default()
        };

        let error = build_client(&settings, None).expect_err("malformed certificate should fail");
        assert!(matches!(error, Error::Http(_)));
    }

    #[test]
    fn build_client_accepts_a_multi_certificate_bundle() {
        let settings = ClientSettings {
            additional_ca_bundle: Some(format!("{UNRELATED_CA_CERT}\n{TEST_CA_CERT}")),
            ..ClientSettings::default()
        };

        build_client(&settings, None).expect("multi-certificate CA bundle");
    }

    #[tokio::test]
    async fn additional_ca_bundle_enables_a_private_tls_connection() {
        let (url, server) = spawn_https_server();
        let default_client =
            build_client(&ClientSettings::default(), None).expect("default client");

        let client_error = default_client
            .get(&url)
            .send()
            .await
            .expect_err("private CA should not be trusted by default");
        assert!(
            client_error.is_connect(),
            "expected TLS connection failure, got: {client_error:?}"
        );

        let server_error = server
            .join()
            .expect("TLS server thread")
            .expect_err("TLS handshake should fail");
        assert!(
            matches!(
                server_error
                    .get_ref()
                    .and_then(|error| error.downcast_ref::<rustls::Error>()),
                Some(rustls::Error::AlertReceived(
                    rustls::AlertDescription::UnknownCA
                ))
            ),
            "expected UnknownCA TLS alert, got: {server_error:?}"
        );

        let (url, server) = spawn_https_server();
        let settings = ClientSettings {
            additional_ca_bundle: Some(format!("{UNRELATED_CA_CERT}\n{TEST_CA_CERT}")),
            ..ClientSettings::default()
        };
        let client = build_client(&settings, None).expect("client with additional CA");
        let response = client.get(url).send().await.expect("private TLS request");

        assert_eq!(response.text().await.expect("response body"), "ok");
        server
            .join()
            .expect("TLS server thread")
            .expect("TLS server request");
    }

    #[tokio::test]
    async fn request_timeout_is_not_retryable_transport_failure() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/slow"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(100)))
            .mount(&server)
            .await;

        let client = ClientBuilder::new()
            .timeout(Duration::from_millis(10))
            .build()
            .expect("client");
        let err = client
            .get(format!("{}/slow", server.uri()))
            .send()
            .await
            .expect_err("request should time out");

        assert!(err.is_timeout());
        assert!(retryable_transport_failure(&reqwest_middleware::Error::Reqwest(err)).is_none());
    }
}
