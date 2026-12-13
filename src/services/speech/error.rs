use serde::{Deserialize, Serialize};
use std::fmt;

/// Request identifiers are preserved even when a stream fails.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ResponseMetadata {
    pub request_id: String,
    pub log_id: Option<String>,
}

impl fmt::Display for ResponseMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "request_id={}", self.request_id)?;
        if let Some(log_id) = &self.log_id {
            write!(f, ", log_id={log_id}")?;
        }
        Ok(())
    }
}

/// Legacy speech and cloning codes are numeric; TTS 3.0 codes are strings.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum ApiCode {
    Number(i64),
    Name(String),
}

impl fmt::Display for ApiCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(code) => code.fmt(f),
            Self::Name(code) => code.fmt(f),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ApiError {
    pub http_status: u16,
    pub code: Option<ApiCode>,
    pub kind: Option<String>,
    pub message: String,
    pub param: Option<String>,
    pub metadata: ResponseMetadata,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "speech API error (HTTP {}", self.http_status)?;
        if let Some(code) = &self.code {
            write!(f, ", code={code}")?;
        }
        write!(f, ", {}): {}", self.metadata, self.message)?;
        if let Some(param) = &self.param {
            write!(f, " [param={param}]")?;
        }
        Ok(())
    }
}

impl std::error::Error for ApiError {}

#[derive(Debug, thiserror::Error)]
pub enum SpeechError {
    #[error("invalid speech request: {0}")]
    InvalidRequest(String),
    #[error("speech transport error ({metadata}): {source}")]
    Transport {
        #[source]
        source: reqwest::Error,
        metadata: ResponseMetadata,
    },
    #[error("speech protocol error ({metadata}): {message}")]
    Protocol {
        message: String,
        metadata: ResponseMetadata,
    },
    #[error("speech WebSocket error ({metadata}): {source}")]
    WebSocket {
        #[source]
        source: Box<tokio_tungstenite::tungstenite::Error>,
        metadata: ResponseMetadata,
    },
    #[error("{0}")]
    Api(Box<ApiError>),
}

impl SpeechError {
    pub(crate) fn protocol(message: impl Into<String>, metadata: &ResponseMetadata) -> Self {
        Self::Protocol {
            message: message.into(),
            metadata: metadata.clone(),
        }
    }

    pub(crate) fn transport(source: reqwest::Error, metadata: &ResponseMetadata) -> Self {
        Self::Transport {
            source,
            metadata: metadata.clone(),
        }
    }

    pub fn metadata(&self) -> Option<&ResponseMetadata> {
        match self {
            Self::InvalidRequest(_) => None,
            Self::Transport { metadata, .. }
            | Self::Protocol { metadata, .. }
            | Self::WebSocket { metadata, .. } => Some(metadata),
            Self::Api(error) => Some(&error.metadata),
        }
    }

    pub(crate) fn api(status: u16, value: &serde_json::Value, metadata: &ResponseMetadata) -> Self {
        let detail = value
            .get("error")
            .filter(|v| v.is_object())
            .or_else(|| value.get("header").filter(|v| v.is_object()))
            .unwrap_or(value);
        let code = detail
            .get("code")
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        let message = detail
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("request failed without a JSON error message")
            .to_owned();
        let mut metadata = metadata.clone();
        if let Some(id) = detail
            .get("request_id")
            .or_else(|| detail.get("reqid"))
            .and_then(|v| v.as_str())
        {
            metadata.request_id = id.to_owned();
        }
        Self::Api(Box::new(ApiError {
            http_status: status,
            code,
            kind: detail
                .get("type")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            message,
            param: detail
                .get("param")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            metadata,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_header_error_preserves_code_message_and_request_id() {
        let value = serde_json::json!({"header": {
            "reqid": "server-request", "code": 45000030,
            "message": "[resource_id=volc.service_type.10029] requested resource not granted"
        }});
        let metadata = ResponseMetadata {
            request_id: "client-request".into(),
            log_id: Some("log".into()),
        };
        match SpeechError::api(403, &value, &metadata) {
            SpeechError::Api(error) => {
                assert_eq!(error.code, Some(ApiCode::Number(45000030)));
                assert!(error.message.contains("requested resource not granted"));
                assert_eq!(error.metadata.request_id, "server-request");
                assert_eq!(error.metadata.log_id.as_deref(), Some("log"));
            }
            other => panic!("unexpected error: {other}"),
        }
    }
}
