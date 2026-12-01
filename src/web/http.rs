//! Pure HTTP request/response value types, `WebError`, and security header
//! enforcement with zero dependency on any HTTP server crate.

use std::fmt;

/// Maximum request body size (64 KiB) accepted by the Web server.
pub const MAX_BODY_BYTES: usize = 64 * 1024;

/// Strict offline Content-Security-Policy attached to all responses.
pub const CSP_HEADER_VALUE: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'";

/// HTTP method normalized from the transport adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Post,
    Other(String),
}

impl Method {
    /// Parse an HTTP method token into [`Method`].
    pub fn parse(method: &str) -> Self {
        match method {
            "GET" => Self::Get,
            "HEAD" => Self::Head,
            "POST" => Self::Post,
            other => Self::Other(other.to_string()),
        }
    }

    /// Whether the method is a safe, side-effect-free read (`GET` or `HEAD`).
    pub fn is_safe_read(&self) -> bool {
        matches!(self, Self::Get | Self::Head)
    }
}

/// Transport-independent incoming HTTP request passed to the Web router.
#[derive(Debug, Clone)]
pub struct RawRequest<'a> {
    pub method: Method,
    pub path: &'a str,
    pub query: &'a str,
    pub host: Option<&'a str>,
    pub origin: Option<&'a str>,
    pub token: Option<&'a str>,
    pub body: &'a [u8],
    pub body_too_large: bool,
}

/// Transport-independent outgoing HTTP response returned by the Web router.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    pub extra_headers: Vec<(&'static str, String)>,
}

impl RawResponse {
    /// Construct a plain response with the given status, content type, and body.
    pub fn new(status: u16, content_type: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            content_type,
            body: body.into(),
            extra_headers: Vec::new(),
        }
    }

    /// Serialize a value as `application/json` with HTTP 200 OK.
    pub fn json<T: serde::Serialize>(value: &T) -> Result<Self, WebError> {
        let body = serde_json::to_vec(value)
            .map_err(|err| WebError::Internal(anyhow::anyhow!("serialize JSON response: {err}")))?;
        Ok(Self::new(200, "application/json", body))
    }
}

/// Typed error enum for the Web layer; maps cleanly to HTTP status codes and
/// guarantees `Internal` errors never leak sensitive details to clients.
#[derive(Debug)]
pub enum WebError {
    BadRequest {
        code: &'static str,
        message: String,
    },
    Unauthorized,
    Forbidden(&'static str),
    NotFound,
    ResourceNotFound {
        code: &'static str,
        message: String,
    },
    RequestTimeout {
        code: &'static str,
        message: String,
    },
    Conflict {
        code: &'static str,
        message: String,
    },
    /// `409 already_running`, naming the job that holds the harness guard
    /// (`None` when it finished between the refusal and the lookup).
    JobRunning {
        message: String,
        running: Option<crate::web::jobs::RunningJob>,
    },
    TooManyRequests {
        code: &'static str,
        message: String,
    },
    PayloadTooLarge,
    MethodNotAllowed,
    Internal(anyhow::Error),
}

impl WebError {
    /// HTTP status code corresponding to this error variant.
    pub fn status_code(&self) -> u16 {
        match self {
            Self::BadRequest { .. } => 400,
            Self::Unauthorized => 401,
            Self::Forbidden(_) => 403,
            Self::NotFound | Self::ResourceNotFound { .. } => 404,
            Self::MethodNotAllowed => 405,
            Self::RequestTimeout { .. } => 408,
            Self::Conflict { .. } | Self::JobRunning { .. } => 409,
            Self::TooManyRequests { .. } => 429,
            Self::PayloadTooLarge => 413,
            Self::Internal(_) => 500,
        }
    }

    /// Stable machine-readable error code emitted in JSON error responses.
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::BadRequest { code, .. }
            | Self::ResourceNotFound { code, .. }
            | Self::RequestTimeout { code, .. }
            | Self::TooManyRequests { code, .. }
            | Self::Conflict { code, .. } => code,
            Self::JobRunning { .. } => "already_running",
            Self::Unauthorized => "unauthorized",
            Self::Forbidden(_) => "forbidden",
            Self::NotFound => "not_found",
            Self::MethodNotAllowed => "method_not_allowed",
            Self::PayloadTooLarge => "payload_too_large",
            Self::Internal(_) => "internal_error",
        }
    }

    /// Render the error into a safe JSON response. `Internal` logs the full
    /// chain to stderr and gives the page only a generic message plus the
    /// classified failure, so internal paths and SQLite errors never leak.
    pub fn into_response(self) -> RawResponse {
        #[derive(serde::Serialize)]
        struct ErrorEnvelope<'a> {
            error: ErrorBody<'a>,
        }
        #[derive(serde::Serialize)]
        struct ErrorBody<'a> {
            code: &'a str,
            message: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            failure: Option<crate::web::failure::Failure>,
            #[serde(skip_serializing_if = "Option::is_none")]
            job_id: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            job_kind: Option<crate::web::jobs::JobKind>,
            #[serde(skip_serializing_if = "Option::is_none")]
            job_started_at_ms: Option<u64>,
        }

        let status = self.status_code();
        let code = self.error_code();
        let failure = match &self {
            // Only the typed category crosses: a request handler's chain can
            // carry SQLite internals the response contract keeps off the wire.
            Self::Internal(err) => Some(crate::web::failure::Failure::new(
                crate::web::failure::classify_error(err),
                "internal server error",
                None,
                None,
            )),
            _ => None,
        };
        let message: String = match &self {
            Self::BadRequest { message, .. }
            | Self::ResourceNotFound { message, .. }
            | Self::RequestTimeout { message, .. }
            | Self::TooManyRequests { message, .. }
            | Self::Conflict { message, .. }
            | Self::JobRunning { message, .. } => message.clone(),
            Self::Unauthorized => "unauthorized".to_string(),
            Self::Forbidden(reason) => (*reason).to_string(),
            Self::NotFound => "not found".to_string(),
            Self::MethodNotAllowed => "method not allowed".to_string(),
            Self::PayloadTooLarge => format!("request body exceeds {MAX_BODY_BYTES} bytes"),
            Self::Internal(err) => {
                eprintln!("saniwalens web: internal error: {err:#}");
                "internal server error".to_string()
            }
        };

        let running = match &self {
            Self::JobRunning { running, .. } => running.as_ref(),
            _ => None,
        };
        let body = serde_json::to_vec(&ErrorEnvelope {
            error: ErrorBody {
                code,
                message: &message,
                failure,
                job_id: running.map(|job| job.job_id.as_str()),
                job_kind: running.map(|job| job.kind),
                job_started_at_ms: running.map(|job| job.started_at_ms),
            },
        })
        .unwrap_or_else(|_| {
            br#"{"error":{"code":"internal_error","message":"internal server error"}}"#.to_vec()
        });

        RawResponse::new(status, "application/json", body)
    }
}

impl fmt::Display for WebError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRequest { code, message }
            | Self::ResourceNotFound { code, message }
            | Self::RequestTimeout { code, message }
            | Self::TooManyRequests { code, message }
            | Self::Conflict { code, message } => {
                write!(f, "{code}: {message}")
            }
            Self::JobRunning { message, .. } => write!(f, "already_running: {message}"),
            Self::Unauthorized => f.write_str("unauthorized"),
            Self::Forbidden(reason) => write!(f, "forbidden: {reason}"),
            Self::NotFound => f.write_str("not found"),
            Self::MethodNotAllowed => f.write_str("method not allowed"),
            Self::PayloadTooLarge => f.write_str("payload too large"),
            Self::Internal(err) => write!(f, "internal error: {err:#}"),
        }
    }
}

impl std::error::Error for WebError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Internal(err) => Some(err.as_ref()),
            _ => None,
        }
    }
}

impl From<anyhow::Error> for WebError {
    fn from(err: anyhow::Error) -> Self {
        Self::Internal(err)
    }
}

fn upsert_header(headers: &mut Vec<(&'static str, String)>, name: &'static str, value: String) {
    if let Some((_, existing)) = headers
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
    {
        *existing = value;
    } else {
        headers.push((name, value));
    }
}

/// Attach mandatory security headers (`Content-Security-Policy`,
/// `X-Content-Type-Options`, and `Cache-Control: no-store` on `/api/*`).
pub fn apply_security_headers(resp: &mut RawResponse, is_api: bool) {
    upsert_header(
        &mut resp.extra_headers,
        "Content-Security-Policy",
        CSP_HEADER_VALUE.to_string(),
    );
    upsert_header(
        &mut resp.extra_headers,
        "X-Content-Type-Options",
        "nosniff".to_string(),
    );
    if is_api {
        upsert_header(
            &mut resp.extra_headers,
            "Cache-Control",
            "no-store".to_string(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header_value<'a>(resp: &'a RawResponse, name: &str) -> Option<&'a str> {
        resp.extra_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn web_error_maps_status_and_error_codes() {
        let cases = [
            (
                WebError::BadRequest {
                    code: "bad_param",
                    message: "bad".to_string(),
                },
                400,
                "bad_param",
            ),
            (WebError::Unauthorized, 401, "unauthorized"),
            (WebError::Forbidden("bad host"), 403, "forbidden"),
            (WebError::NotFound, 404, "not_found"),
            (WebError::MethodNotAllowed, 405, "method_not_allowed"),
            (
                WebError::Conflict {
                    code: "harness_locked",
                    message: "locked".to_string(),
                },
                409,
                "harness_locked",
            ),
            (
                WebError::ResourceNotFound {
                    code: "store_not_found",
                    message: "missing".to_string(),
                },
                404,
                "store_not_found",
            ),
            (
                WebError::RequestTimeout {
                    code: "query_timeout",
                    message: "timed out".to_string(),
                },
                408,
                "query_timeout",
            ),
            (WebError::PayloadTooLarge, 413, "payload_too_large"),
            (
                WebError::from(anyhow::anyhow!("/Users/secret/db SQLITE_CORRUPT")),
                500,
                "internal_error",
            ),
        ];
        for (err, expected_status, expected_code) in cases {
            assert_eq!(err.status_code(), expected_status);
            assert_eq!(err.error_code(), expected_code);
            let display = err.to_string();
            assert!(!display.is_empty());
        }
    }

    #[test]
    fn internal_error_response_redacts_internal_details() {
        let err = WebError::from(anyhow::anyhow!(
            "failed to open /Users/alice/.local/state/saniwalens.db: SQLITE_CANTOPEN"
        ));
        let resp = err.into_response();
        assert_eq!(resp.status, 500);
        assert_eq!(resp.content_type, "application/json");
        let text = String::from_utf8(resp.body).unwrap();
        assert!(!text.contains("/Users/alice"), "{text}");
        assert!(!text.contains("SQLITE_CANTOPEN"), "{text}");
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["error"]["code"], "internal_error");
        assert_eq!(parsed["error"]["message"], "internal server error");
    }

    #[test]
    fn security_headers_are_attached_including_api_no_store() {
        let mut api_resp = RawResponse::new(200, "application/json", b"{}".to_vec());
        apply_security_headers(&mut api_resp, true);
        assert_eq!(
            header_value(&api_resp, "Content-Security-Policy"),
            Some(CSP_HEADER_VALUE)
        );
        assert_eq!(
            header_value(&api_resp, "X-Content-Type-Options"),
            Some("nosniff")
        );
        assert_eq!(header_value(&api_resp, "Cache-Control"), Some("no-store"));

        let mut static_resp = RawResponse::new(200, "text/html", b"<html/>".to_vec());
        apply_security_headers(&mut static_resp, false);
        assert_eq!(
            header_value(&static_resp, "Content-Security-Policy"),
            Some(CSP_HEADER_VALUE)
        );
        assert_eq!(
            header_value(&static_resp, "X-Content-Type-Options"),
            Some("nosniff")
        );
        assert_eq!(header_value(&static_resp, "Cache-Control"), None);
    }
}
