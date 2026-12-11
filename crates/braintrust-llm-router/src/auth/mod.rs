use std::collections::HashMap;

use aws_credential_types::provider::SharedCredentialsProvider;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

pub mod aws;
pub mod azure;
pub mod databricks;
pub mod google;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthType {
    ApiKey,
    OAuth,
    AwsSignatureV4,
    AzureEntra,
    Custom,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuthConfig {
    ApiKey {
        key: String,
        #[serde(default)]
        header: Option<String>,
        #[serde(default)]
        prefix: Option<String>,
    },
    OAuth {
        access_token: String,
        #[serde(default)]
        token_type: Option<String>,
    },
    AwsSignatureV4 {
        access_key: String,
        secret_key: String,
        #[serde(default)]
        session_token: Option<String>,
        region: String,
        service: String,
    },
    /// SigV4 auth that loads credentials from `credentials_provider` each time a request is
    /// signed. Wrap SDK providers in [`aws::CachedCredentialsProvider`] so that credentials are
    /// reused until they near expiry. This variant holds a live provider, so it cannot be
    /// serialized or deserialized.
    #[serde(skip)]
    AwsSignatureV4Provider {
        credentials_provider: SharedCredentialsProvider,
        region: String,
        service: String,
    },
    AzureEntra {
        bearer_token: String,
    },
    Custom {
        headers: HashMap<String, String>,
    },
}

/// Convenience function to create an API key authentication configuration.
pub fn api_key_auth(api_key: &str) -> AuthConfig {
    AuthConfig::ApiKey {
        key: api_key.to_string(),
        header: Some("authorization".into()),
        prefix: Some("Bearer".into()),
    }
}

impl AuthConfig {
    pub fn auth_type(&self) -> AuthType {
        match self {
            AuthConfig::ApiKey { .. } => AuthType::ApiKey,
            AuthConfig::OAuth { .. } => AuthType::OAuth,
            AuthConfig::AwsSignatureV4 { .. } => AuthType::AwsSignatureV4,
            AuthConfig::AwsSignatureV4Provider { .. } => AuthType::AwsSignatureV4,
            AuthConfig::AzureEntra { .. } => AuthType::AzureEntra,
            AuthConfig::Custom { .. } => AuthType::Custom,
        }
    }

    pub fn apply_headers(&self, headers: &mut HeaderMap) -> Result<()> {
        match self {
            AuthConfig::ApiKey {
                key,
                header,
                prefix,
            } => {
                let header_name = header.as_deref().unwrap_or("authorization");
                let mut value = String::new();
                if let Some(prefix) = prefix {
                    value.push_str(prefix);
                    if !prefix.ends_with(' ') {
                        value.push(' ');
                    }
                }
                value.push_str(key);
                headers.insert(
                    header_name.parse::<HeaderName>().map_err(|e| {
                        Error::Auth(format!("invalid header name '{header_name}': {e}"))
                    })?,
                    HeaderValue::from_str(&value)
                        .map_err(|e| Error::Auth(format!("invalid header value: {e}")))?,
                );
                Ok(())
            }
            AuthConfig::OAuth {
                access_token,
                token_type,
            } => {
                let prefix = token_type.as_deref().unwrap_or("Bearer");
                let value = format!("{prefix} {access_token}");
                headers.insert(
                    AUTHORIZATION,
                    HeaderValue::from_str(&value)
                        .map_err(|e| Error::Auth(format!("invalid auth header: {e}")))?,
                );
                Ok(())
            }
            AuthConfig::AzureEntra { bearer_token } => {
                let value = format!("Bearer {bearer_token}");
                headers.insert(
                    AUTHORIZATION,
                    HeaderValue::from_str(&value)
                        .map_err(|e| Error::Auth(format!("invalid auth header: {e}")))?,
                );
                Ok(())
            }
            AuthConfig::Custom { headers: custom } => {
                for (key, value) in custom {
                    let name = key
                        .parse::<HeaderName>()
                        .map_err(|e| Error::Auth(format!("invalid header name '{key}' : {e}")))?;
                    headers.insert(
                        name,
                        HeaderValue::from_str(value)
                            .map_err(|e| Error::Auth(format!("invalid header value: {e}")))?,
                    );
                }
                Ok(())
            }
            AuthConfig::AwsSignatureV4 { .. } | AuthConfig::AwsSignatureV4Provider { .. } => {
                // Handled directly by the AWS provider
                Ok(())
            }
        }
    }

    pub fn api_key(&self) -> Option<&str> {
        match self {
            AuthConfig::ApiKey { key, .. } => Some(key.as_str()),
            _ => None,
        }
    }

    pub fn oauth_token(&self) -> Option<&str> {
        match self {
            AuthConfig::OAuth { access_token, .. } => Some(access_token.as_str()),
            _ => None,
        }
    }

    pub fn azure_token(&self) -> Option<&str> {
        match self {
            AuthConfig::AzureEntra { bearer_token } => Some(bearer_token.as_str()),
            _ => None,
        }
    }

    pub fn aws_credentials(&self) -> Option<(&str, &str, Option<&str>, &str, &str)> {
        match self {
            AuthConfig::AwsSignatureV4 {
                access_key,
                secret_key,
                session_token,
                region,
                service,
            } => Some((
                access_key,
                secret_key,
                session_token.as_deref(),
                region,
                service,
            )),
            AuthConfig::AwsSignatureV4Provider { .. }
            | AuthConfig::ApiKey { .. }
            | AuthConfig::OAuth { .. }
            | AuthConfig::AzureEntra { .. }
            | AuthConfig::Custom { .. } => None,
        }
    }
}
