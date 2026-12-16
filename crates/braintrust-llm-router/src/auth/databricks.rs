use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use base64::Engine as _;
use dashmap::DashMap;
use reqwest::{Client, Url};
use serde::Deserialize;
use sha2::{Digest, Sha256};
#[cfg(feature = "tracing")]
use tracing::Instrument;

const TOKEN_BUFFER: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Deserialize)]
pub struct DatabricksCredentials {
    pub client_id: String,
    pub client_secret: String,
}

impl DatabricksCredentials {
    pub fn from_json(payload: &str) -> Result<Self> {
        serde_json::from_str(payload).context("failed to parse Databricks OAuth credentials JSON")
    }

    fn cache_key(&self, api_base: &str) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(self.client_id.as_bytes());
        hasher.update(b"|");
        hasher.update(self.client_secret.as_bytes());
        hasher.update(b"|");
        hasher.update(api_base.as_bytes());
        hasher.finalize().into()
    }
}

#[derive(Debug)]
struct CachedToken {
    value: String,
    expires_at: Instant,
    token_type: String,
}

#[derive(Debug, Default)]
pub struct DatabricksTokenManager {
    cache: DashMap<[u8; 32], CachedToken>,
}

impl DatabricksTokenManager {
    pub fn new() -> Self {
        Self {
            cache: DashMap::new(),
        }
    }

    pub async fn get_token(
        &self,
        client: &Client,
        credentials: &DatabricksCredentials,
        api_base: &str,
    ) -> Result<(String, String)> {
        let token_url = format!("{}/oidc/v1/token", api_base.trim_end_matches('/'));
        let token_host = token_host(&token_url);
        let token_future = async {
            let key = credentials.cache_key(api_base);
            if let Some(entry) = self.cache.get(&key)
                && entry.expires_at > Instant::now() + TOKEN_BUFFER
            {
                #[cfg(feature = "tracing")]
                tracing::Span::current().record("cache.hit", true);
                return Ok((entry.value.clone(), entry.token_type.clone()));
            }

            #[cfg(feature = "tracing")]
            tracing::Span::current().record("cache.hit", false);
            let token = request_token(client, credentials, &token_url, token_host.clone()).await?;
            self.cache.insert(
                key,
                CachedToken {
                    value: token.value.clone(),
                    expires_at: token.expires_at,
                    token_type: token.token_type.clone(),
                },
            );

            Ok((token.value, token.token_type))
        };
        #[cfg(feature = "tracing")]
        {
            return token_future
                .instrument(tracing::info_span!(
                    "bt.router.auth.token",
                    provider = "databricks",
                    auth.host = token_host.as_deref().unwrap_or(""),
                    cache.hit = tracing::field::Empty,
                ))
                .await;
        }
        #[cfg(not(feature = "tracing"))]
        {
            token_future.await
        }
    }
}

struct TokenResponse {
    value: String,
    token_type: String,
    expires_at: Instant,
}

#[derive(Debug, Deserialize)]
struct DatabricksTokenResponse {
    access_token: Option<String>,
    token_type: Option<String>,
    expires_in: Option<u64>,
    error: Option<String>,
}

async fn request_token(
    client: &Client,
    credentials: &DatabricksCredentials,
    token_url: &str,
    _token_host: Option<String>,
) -> Result<TokenResponse> {
    let auth_header = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!(
            "{}:{}",
            credentials.client_id, credentials.client_secret
        ))
    );

    #[cfg(feature = "tracing")]
    let response = async {
        client
            .post(token_url)
            .header("Authorization", auth_header.clone())
            .form(&[("grant_type", "client_credentials"), ("scope", "all-apis")])
            .send()
            .await
    }
    .instrument(tracing::info_span!(
        "bt.router.auth.token.request",
        provider = "databricks",
        auth.host = _token_host.as_deref().unwrap_or(""),
    ))
    .await
    .map_err(reqwest::Error::without_url)
    .context("failed to send Databricks OAuth token request")?;
    #[cfg(not(feature = "tracing"))]
    let response = client
        .post(token_url)
        .header("Authorization", auth_header)
        .form(&[("grant_type", "client_credentials"), ("scope", "all-apis")])
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .context("failed to send Databricks OAuth token request")?;

    let status = response.status();
    let body = response
        .json::<DatabricksTokenResponse>()
        .await
        .map_err(|_| {
            anyhow::anyhow!("failed to parse Databricks OAuth token response ({status})")
        })?;

    if let (Some(token), Some(token_type), Some(expires_in)) =
        (body.access_token, body.token_type, body.expires_in)
    {
        let expires_at = Instant::now() + Duration::from_secs(expires_in);
        Ok(TokenResponse {
            value: token,
            token_type,
            expires_at,
        })
    } else {
        Err(super::token_error(
            "Databricks OAuth",
            status,
            body.error.as_deref(),
        ))
    }
}

fn token_host(token_url: &str) -> Option<String> {
    Url::parse(token_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use serde_json::json;
    use tokio::sync::Barrier;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn fetches_and_caches_token() {
        let server = MockServer::start().await;
        let expected_auth = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("client:secret")
        );
        Mock::given(method("POST"))
            .and(path("/oidc/v1/token"))
            .and(header("Authorization", expected_auth.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "db-token",
                "token_type": "Bearer",
                "expires_in": 3600,
            })))
            .expect(1)
            .mount(&server)
            .await;

        let credentials = DatabricksCredentials {
            client_id: "client".into(),
            client_secret: "secret".into(),
        };

        let manager = DatabricksTokenManager::new();
        let client = Client::builder().build().unwrap();
        let api_base = server.uri();

        let (token, token_type) = manager
            .get_token(&client, &credentials, &api_base)
            .await
            .expect("token fetched");
        assert_eq!(token, "db-token");
        assert_eq!(token_type, "Bearer");

        let (cached_token, cached_type) = manager
            .get_token(&client, &credentials, &api_base)
            .await
            .expect("token cached");
        assert_eq!(cached_token, "db-token");
        assert_eq!(cached_type, "Bearer");

        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn refreshes_stale_token() {
        let server = MockServer::start().await;
        let expected_auth = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("client:secret")
        );
        Mock::given(method("POST"))
            .and(path("/oidc/v1/token"))
            .and(header("Authorization", expected_auth.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "stale-token",
                "token_type": "Bearer",
                "expires_in": 1,
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/oidc/v1/token"))
            .and(header("Authorization", expected_auth.as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "fresh-token",
                "token_type": "Bearer",
                "expires_in": 3600,
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;

        let credentials = DatabricksCredentials {
            client_id: "client".into(),
            client_secret: "secret".into(),
        };

        let manager = DatabricksTokenManager::new();
        let client = Client::builder().build().unwrap();
        let api_base = server.uri();

        let (first_token, first_type) = manager
            .get_token(&client, &credentials, &api_base)
            .await
            .expect("stale token fetched");
        assert_eq!(first_token, "stale-token");
        assert_eq!(first_type, "Bearer");

        let (second_token, second_type) = manager
            .get_token(&client, &credentials, &api_base)
            .await
            .expect("fresh token fetched");
        assert_eq!(second_token, "fresh-token");
        assert_eq!(second_type, "Bearer");

        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn concurrent_token_fetches_for_same_credentials_are_not_coalesced() {
        let server = MockServer::start().await;
        let expected_auth = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("client:secret")
        );
        Mock::given(method("POST"))
            .and(path("/oidc/v1/token"))
            .and(header("Authorization", expected_auth.as_str()))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(50))
                    .set_body_json(json!({
                        "access_token": "db-token",
                        "token_type": "Bearer",
                        "expires_in": 3600,
                    })),
            )
            .mount(&server)
            .await;

        let credentials = Arc::new(DatabricksCredentials {
            client_id: "client".into(),
            client_secret: "secret".into(),
        });
        let manager = Arc::new(DatabricksTokenManager::new());
        let client = Arc::new(Client::builder().build().unwrap());
        let api_base = Arc::new(server.uri());
        let barrier = Arc::new(Barrier::new(9));

        let mut tasks = Vec::new();
        for _ in 0..8 {
            let barrier = barrier.clone();
            let manager = manager.clone();
            let client = client.clone();
            let credentials = credentials.clone();
            let api_base = api_base.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                manager.get_token(&client, &credentials, &api_base).await
            }));
        }

        barrier.wait().await;

        for task in tasks {
            let (token, token_type) = task.await.expect("task join").expect("token fetched");
            assert_eq!(token, "db-token");
            assert_eq!(token_type, "Bearer");
        }

        assert!(server.received_requests().await.unwrap().len() > 1);
    }

    #[tokio::test]
    async fn different_client_secret_does_not_reuse_cached_token() {
        // Guards against cross-org reuse: credentials that differ only in client_secret must not share a cached token.
        let server = MockServer::start().await;
        for (secret, token) in [("secret-a", "token-a"), ("secret-b", "token-b")] {
            let expected_auth = format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("client:{secret}"))
            );
            Mock::given(method("POST"))
                .and(path("/oidc/v1/token"))
                .and(header("Authorization", expected_auth.as_str()))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "access_token": token,
                    "token_type": "Bearer",
                    "expires_in": 3600,
                })))
                .expect(1)
                .mount(&server)
                .await;
        }

        let credentials = |secret: &str| DatabricksCredentials {
            client_id: "client".into(),
            client_secret: secret.into(),
        };

        let manager = DatabricksTokenManager::new();
        let client = Client::builder().build().unwrap();
        let api_base = server.uri();

        let (first, _) = manager
            .get_token(&client, &credentials("secret-a"), &api_base)
            .await
            .expect("first token fetched");
        assert_eq!(first, "token-a");

        let (second, _) = manager
            .get_token(&client, &credentials("secret-b"), &api_base)
            .await
            .expect("second token fetched");
        assert_eq!(second, "token-b");
    }
}
