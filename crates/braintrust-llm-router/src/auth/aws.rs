use std::time::{Duration, SystemTime};

use aws_credential_types::Credentials;
use aws_credential_types::provider::error::CredentialsError;
use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider, future};
use aws_smithy_runtime::expiring_cache::ExpiringCache;

const DEFAULT_BUFFER_TIME: Duration = Duration::from_secs(10);
const DEFAULT_EXPIRATION: Duration = Duration::from_secs(15 * 60);

/// Caches credentials from an AWS credentials provider until shortly before they expire.
///
/// AWS SDK credentials providers such as the default chain and `AssumeRoleProvider` do not
/// cache on their own; SDK clients cache them in their identity cache. Bedrock signing calls
/// the provider on every request, so wrap the provider in this type and keep the wrapper for
/// as long as the credentials should be reused. Clones share one cache.
///
/// Concurrent callers share a single load. Credentials are reloaded once they are within
/// 10 seconds of their expiry, and credentials without an expiry are reloaded every
/// 15 minutes. Load failures are returned to the caller and are not cached.
#[derive(Debug, Clone)]
pub struct CachedCredentialsProvider {
    inner: SharedCredentialsProvider,
    cache: ExpiringCache<Credentials, CredentialsError>,
}

impl CachedCredentialsProvider {
    pub fn new(inner: impl ProvideCredentials + 'static) -> Self {
        Self {
            inner: SharedCredentialsProvider::new(inner),
            cache: ExpiringCache::new(DEFAULT_BUFFER_TIME),
        }
    }

    async fn credentials(&self) -> Result<Credentials, CredentialsError> {
        let now = SystemTime::now();
        if let Some(credentials) = self.cache.yield_or_clear_if_expired(now).await {
            return Ok(credentials);
        }
        self.cache
            .get_or_load(|| async {
                let credentials = self.inner.provide_credentials().await?;
                let expiry = credentials
                    .expiry()
                    .unwrap_or_else(|| now + DEFAULT_EXPIRATION);
                Ok((credentials, expiry))
            })
            .await
    }
}

impl ProvideCredentials for CachedCredentialsProvider {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        future::ProvideCredentials::new(self.credentials())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug)]
    pub(crate) struct CountingProvider {
        pub(crate) calls: Arc<AtomicUsize>,
        pub(crate) expires_in: Duration,
    }

    impl ProvideCredentials for CountingProvider {
        fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
        where
            Self: 'a,
        {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            future::ProvideCredentials::ready(Ok(Credentials::new(
                format!("AKIDPROVIDER{call}"),
                "provider-secret",
                Some(format!("provider-token-{call}")),
                Some(SystemTime::now() + self.expires_in),
                "test",
            )))
        }
    }

    #[tokio::test]
    async fn reloads_credentials_inside_expiry_buffer() {
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = CachedCredentialsProvider::new(CountingProvider {
            calls: calls.clone(),
            expires_in: DEFAULT_BUFFER_TIME / 2,
        });

        let first = provider.provide_credentials().await.unwrap();
        let second = provider.provide_credentials().await.unwrap();

        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(first.access_key_id(), "AKIDPROVIDER0");
        assert_eq!(second.access_key_id(), "AKIDPROVIDER1");
    }
}
