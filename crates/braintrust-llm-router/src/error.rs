use std::time::Duration;

use bytes::Bytes;
use http::HeaderMap;
use thiserror::Error;

use lingua::ProviderFormat;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone)]
pub struct UpstreamHttpError {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl UpstreamHttpError {
    pub fn new(status: u16, headers: HeaderMap, body: String) -> Self {
        let headers = headers
            .iter()
            .filter_map(|(name, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|v| (name.as_str().to_string(), v.to_string()))
            })
            .collect();
        Self {
            status,
            headers,
            body,
        }
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn status_code(&self) -> Option<http::StatusCode> {
        http::StatusCode::from_u16(self.status).ok()
    }

    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    pub fn into_parts(self) -> (u16, Vec<(String, String)>, String) {
        (self.status, self.headers, self.body)
    }
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("unknown model '{0}'")]
    UnknownModel(String),

    #[error("no provider registered for format '{0:?}'")]
    NoProvider(ProviderFormat),

    #[error("no authentication configured for provider '{0}'")]
    NoAuth(String),

    #[error("provider '{provider}' unavailable")]
    UpstreamUnavailable {
        provider: String,
        #[source]
        source: anyhow::Error,
    },

    #[error("provider '{provider}' error: {source}")]
    Provider {
        provider: String,
        #[source]
        source: anyhow::Error,
        retry_after: Option<Duration>,
        http: Option<UpstreamHttpError>,
    },

    #[error("upstream Responses stream returned an error event")]
    ResponsesStreamError { data: Bytes },

    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),

    #[error(transparent)]
    Middleware(#[from] reqwest_middleware::Error),

    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("lingua serialization error: {0}")]
    LinguaJson(#[from] lingua::serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid request: {0}")]
    InvalidRequest(String),

    #[error("{0}")]
    Lingua(#[from] lingua::TransformError),

    #[error("response transformation failed: {source}")]
    ResponseTransform {
        #[source]
        source: lingua::TransformError,
        raw_response: Bytes,
    },

    #[error("authentication error: {0}")]
    Auth(String),

    #[error("operation timed out")]
    Timeout,
}

impl Error {
    pub fn is_retryable(&self) -> bool {
        // Router-level retries are reserved for errors that originate outside the
        // provider HTTP wrapper's connection-retry path, such as raw reqwest
        // errors, middleware errors, or explicit Retry-After responses.
        matches!(self, Error::Http(err) if is_reqwest_retryable(err))
            || matches!(self, Error::Middleware(err) if is_middleware_retryable(err))
            || matches!(self, Error::Provider { retry_after, .. } if retry_after.is_some())
    }

    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Error::Provider { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    /// Returns true if this is a client-side error (400 Bad Request).
    ///
    /// Client errors indicate problems with the user's request that they
    /// should fix, such as unknown models, unsupported formats, or invalid payloads.
    pub fn is_client_error(&self) -> bool {
        matches!(
            self,
            Error::UnknownModel(_) | Error::NoProvider(_) | Error::InvalidRequest(_)
        ) || matches!(self, Error::Lingua(e) if e.is_client_error())
    }

    /// Returns true if this is an authentication error (401 Unauthorized).
    ///
    /// Auth errors indicate missing or invalid authentication credentials.
    pub fn is_auth_error(&self) -> bool {
        matches!(self, Error::NoAuth(_) | Error::Auth(_))
    }

    /// Returns true if this is an upstream provider error with HTTP details.
    ///
    /// Upstream errors should be passed through to the client with the original
    /// status code, headers, and body from the provider.
    pub fn is_upstream_error(&self) -> bool {
        matches!(self, Error::Provider { http: Some(_), .. })
    }

    pub fn raw_response(&self) -> Option<&Bytes> {
        match self {
            Error::ResponseTransform { raw_response, .. } => Some(raw_response),
            _ => None,
        }
    }
}

fn is_reqwest_retryable(err: &reqwest::Error) -> bool {
    if err.is_timeout() {
        return false;
    }

    err.is_connect()
        || err.is_request()
        || err.status().map(|c| c.is_server_error()).unwrap_or(false)
}

fn is_middleware_retryable(err: &reqwest_middleware::Error) -> bool {
    if err.is_timeout() {
        return false;
    }

    err.is_request()
        || {
            #[cfg(not(target_arch = "wasm32"))]
            {
                err.is_connect()
            }
            #[cfg(target_arch = "wasm32")]
            {
                false
            }
        }
        || err.status().map(|c| c.is_server_error()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_http_error_preserves_parts() {
        let mut headers = HeaderMap::new();
        headers.insert("x-test", "value".parse().unwrap());
        let error = UpstreamHttpError::new(404, headers.clone(), "not found".into());

        assert_eq!(error.status(), 404);
        assert_eq!(error.status_code(), Some(http::StatusCode::NOT_FOUND));
        assert_eq!(error.headers(), &[("x-test".into(), "value".into())]);

        let (status, returned_headers, body) = error.clone().into_parts();
        assert_eq!(status, 404);
        assert_eq!(body, "not found");
        assert_eq!(returned_headers, vec![("x-test".into(), "value".into())]);
    }

    #[test]
    fn transform_error_classification() {
        use lingua::TransformError;

        // Client errors
        assert!(TransformError::UnableToDetectFormat.is_client_error());
        assert!(TransformError::UnableToDetectRequestFormat.is_client_error());
        assert!(TransformError::UnableToDetectResponseFormat.is_client_error());
        assert!(TransformError::UnableToDetectStreamFormat.is_client_error());
        assert!(
            TransformError::ValidationFailed {
                target: ProviderFormat::ChatCompletions,
                reason: "test".into()
            }
            .is_client_error()
        );
        assert!(TransformError::DeserializationFailed("invalid json".into()).is_client_error());
        assert!(
            TransformError::UnsupportedTargetFormat(ProviderFormat::ChatCompletions)
                .is_client_error()
        );
        assert!(
            TransformError::UnsupportedSourceFormat(ProviderFormat::ChatCompletions)
                .is_client_error()
        );

        // Conversion errors are client errors (user sent unsupported content)
        assert!(TransformError::FromUniversalFailed("test".into()).is_client_error());
        assert!(TransformError::ToUniversalFailed("test".into()).is_client_error());

        // Server errors (internal issues)
        assert!(!TransformError::SerializationFailed("test".into()).is_client_error());
        assert!(!TransformError::StreamingNotImplemented("test".into()).is_client_error());
    }

    #[test]
    fn router_error_classification() {
        // Client errors
        assert!(Error::UnknownModel("gpt-5".into()).is_client_error());
        assert!(Error::NoProvider(ProviderFormat::ChatCompletions).is_client_error());
        assert!(Error::InvalidRequest("bad".into()).is_client_error());
        assert!(
            Error::Lingua(lingua::TransformError::UnableToDetectRequestFormat).is_client_error()
        );
        assert!(
            !Error::ResponseTransform {
                source: lingua::TransformError::UnableToDetectResponseFormat,
                raw_response: Bytes::from_static(b"{}"),
            }
            .is_client_error()
        );

        // Auth errors
        assert!(Error::NoAuth("openai".into()).is_auth_error());
        assert!(Error::Auth("invalid".into()).is_auth_error());

        // Not client errors
        assert!(!Error::Timeout.is_client_error());
        assert!(
            !Error::UpstreamUnavailable {
                provider: "openai".into(),
                source: anyhow::anyhow!("connection reset"),
            }
            .is_client_error()
        );
        assert!(
            !Error::Lingua(lingua::TransformError::SerializationFailed("test".into()))
                .is_client_error()
        );

        // Upstream errors
        let upstream_err = Error::Provider {
            provider: "openai".into(),
            source: anyhow::anyhow!("test"),
            retry_after: None,
            http: Some(UpstreamHttpError {
                status: 404,
                headers: vec![],
                body: "not found".into(),
            }),
        };
        assert!(upstream_err.is_upstream_error());

        let non_upstream_err = Error::Provider {
            provider: "openai".into(),
            source: anyhow::anyhow!("test"),
            retry_after: None,
            http: None,
        };
        assert!(!non_upstream_err.is_upstream_error());
    }

    #[test]
    fn timeout_error_is_not_retryable() {
        assert!(!Error::Timeout.is_retryable());
    }
}
