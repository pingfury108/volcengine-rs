use super::{
    streaming::SynthesisResult, types::TtsRequest, ResponseMetadata, SpeechError, TtsEvent,
    TtsStream, VoiceCloneClient,
};
use bytes::Bytes;
use reqwest::{header::HeaderValue, Client, Url};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct SpeechConfig {
    /// An origin URL. HTTP is allowed only for loopback testing.
    pub legacy_endpoint: String,
    pub tts3_endpoint: String,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub max_event_bytes: usize,
    pub max_audio_bytes: usize,
}

impl Default for SpeechConfig {
    fn default() -> Self {
        Self {
            legacy_endpoint: "https://openspeech.bytedance.com".into(),
            tts3_endpoint: "https://voice.cn-beijing.volces.com".into(),
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(120),
            max_event_bytes: 4 * 1024 * 1024,
            max_audio_bytes: 128 * 1024 * 1024,
        }
    }
}

#[derive(Clone)]
pub struct TtsClient {
    pub(crate) transport: Arc<SpeechTransport>,
}

impl TtsClient {
    pub fn new(api_key: impl AsRef<str>) -> Result<Self, SpeechError> {
        Self::with_config(api_key, SpeechConfig::default())
    }

    pub fn with_config(
        api_key: impl AsRef<str>,
        config: SpeechConfig,
    ) -> Result<Self, SpeechError> {
        Ok(Self {
            transport: Arc::new(SpeechTransport::new(api_key.as_ref(), config)?),
        })
    }

    /// Shares the HTTP connection pool and configuration with voice cloning.
    pub fn voice_clone_client(&self) -> VoiceCloneClient {
        VoiceCloneClient {
            transport: self.transport.clone(),
        }
    }

    /// No automatic retries: repeating synthesis can duplicate audio and billing.
    pub async fn stream(&self, request: TtsRequest) -> Result<TtsStream, SpeechError> {
        let body = request.wire_body()?;
        let (url, request_header, usage) = match &request {
            TtsRequest::Tts3(req) => (
                self.transport.synthesis_url(&req.voice_id)?,
                "X-Request-Id",
                false,
            ),
            TtsRequest::Tts1(req) | TtsRequest::Tts2(req) | TtsRequest::Icl2(req) => (
                self.transport
                    .legacy_base
                    .join("/api/v3/tts/unidirectional")
                    .map_err(|e| SpeechError::InvalidRequest(e.to_string()))?,
                "X-Api-Request-Id",
                req.options.return_usage,
            ),
        };
        let (response, metadata) = self
            .transport
            .post(url, request_header, request.resource_id(), &body, usage)
            .await?;
        Ok(TtsStream::new(
            response,
            request.model(),
            metadata,
            self.transport.config.max_event_bytes,
            self.transport.config.max_audio_bytes,
        ))
    }

    pub async fn synthesize(&self, request: TtsRequest) -> Result<SynthesisResult, SpeechError> {
        let output_format = request.output_format();
        let mut stream = self.stream(request).await?;
        let mut result = SynthesisResult {
            audio: Bytes::new(),
            output_format,
            alignments: Vec::new(),
            usage: None,
            session_id: None,
            metadata: stream.metadata().clone(),
        };
        let mut audio = Vec::new();
        while let Some(event) = stream.next_event().await {
            match event? {
                TtsEvent::Audio(bytes) => audio.extend_from_slice(&bytes),
                TtsEvent::Ready { session_id } => result.session_id = Some(session_id),
                TtsEvent::Alignment(alignment) => result.alignments.push(alignment),
                TtsEvent::Usage(usage) => result.usage = Some(usage),
                TtsEvent::Finished { .. } | TtsEvent::Unknown(_) => {}
            }
        }
        if audio.is_empty() {
            return Err(SpeechError::protocol(
                "synthesis completed without audio",
                &result.metadata,
            ));
        }
        result.audio = Bytes::from(audio);
        Ok(result)
    }
}

pub(crate) struct SpeechTransport {
    http: Client,
    pub(crate) api_key: HeaderValue,
    pub(crate) config: SpeechConfig,
    pub(crate) legacy_base: Url,
    pub(crate) seed3_base: Url,
}

impl SpeechTransport {
    fn new(api_key: &str, config: SpeechConfig) -> Result<Self, SpeechError> {
        super::types::nonempty(api_key, "API key")?;
        let mut api_key = HeaderValue::from_str(api_key).map_err(|_| {
            SpeechError::InvalidRequest("API key is not a valid header value".into())
        })?;
        api_key.set_sensitive(true);
        let legacy_base = parse_origin(&config.legacy_endpoint)?;
        let seed3_base = parse_origin(&config.tts3_endpoint)?;
        super::types::require(
            !config.connect_timeout.is_zero() && !config.request_timeout.is_zero(),
            "timeouts must be positive",
        )?;
        super::types::require(
            config.max_event_bytes > 0 && config.max_audio_bytes > 0,
            "stream limits must be positive",
        )?;
        let http = Client::builder()
            .connect_timeout(config.connect_timeout)
            .timeout(config.request_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| {
                SpeechError::InvalidRequest(format!("cannot initialize HTTP client: {e}"))
            })?;
        Ok(Self {
            http,
            api_key,
            config,
            legacy_base,
            seed3_base,
        })
    }

    pub(crate) fn synthesis_url(&self, voice_id: &str) -> Result<Url, SpeechError> {
        let mut url = self.seed3_base.clone();
        url.path_segments_mut()
            .map_err(|_| SpeechError::InvalidRequest("invalid TTS 3.0 endpoint".into()))?
            .clear()
            .push("api")
            .push("v3")
            .push("text-to-speech")
            .push(voice_id)
            .push("streaming");
        Ok(url)
    }

    pub(crate) async fn post(
        &self,
        url: Url,
        request_header: &'static str,
        resource_id: Option<&str>,
        body: &Value,
        return_usage: bool,
    ) -> Result<(reqwest::Response, ResponseMetadata), SpeechError> {
        let mut metadata = ResponseMetadata {
            request_id: Uuid::new_v4().to_string(),
            log_id: None,
        };
        let mut request = self
            .http
            .post(url)
            .header("X-Api-Key", self.api_key.clone())
            .header(request_header, &metadata.request_id)
            .json(body);
        if let Some(resource_id) = resource_id {
            request = request.header("X-Api-Resource-Id", resource_id);
        }
        if return_usage {
            request = request.header("X-Control-Require-Usage-Tokens-Return", "*");
        }
        let response = request
            .send()
            .await
            .map_err(|e| SpeechError::transport(e, &metadata))?;
        metadata.log_id = response
            .headers()
            .get("X-Tt-Logid")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = read_body(response, &metadata, 1024 * 1024).await?;
            let value = serde_json::from_slice(&body)
                .unwrap_or_else(|_| serde_json::json!({"message": "non-JSON HTTP error response"}));
            return Err(SpeechError::api(status, &value, &metadata));
        }
        Ok((response, metadata))
    }
}

fn parse_origin(endpoint: &str) -> Result<Url, SpeechError> {
    let url = Url::parse(endpoint)
        .map_err(|e| SpeechError::InvalidRequest(format!("invalid endpoint: {e}")))?;
    let loopback = match url.host_str() {
        Some("localhost" | "[::1]" | "::1") => true,
        Some(host) => host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    };
    super::types::require(
        url.scheme() == "https" || (url.scheme() == "http" && loopback),
        "endpoints require HTTPS (HTTP is only allowed on loopback)",
    )?;
    super::types::require(
        url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "endpoint must be an origin without credentials, path, query or fragment",
    )?;
    Ok(url)
}

pub(crate) async fn read_body(
    mut response: reqwest::Response,
    metadata: &ResponseMetadata,
    limit: usize,
) -> Result<Vec<u8>, SpeechError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| SpeechError::transport(e, metadata))?
    {
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Err(SpeechError::protocol(
                "HTTP response body exceeds size limit",
                metadata,
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_voice_as_one_path_segment() {
        let client = TtsClient::new("test-key").unwrap();
        let url = client.transport.synthesis_url("声音/a?b#c%").unwrap();
        assert_eq!(
            url.path(),
            "/api/v3/text-to-speech/%E5%A3%B0%E9%9F%B3%2Fa%3Fb%23c%25/streaming"
        );
        assert!(url.query().is_none());
        assert!(url.fragment().is_none());
    }

    #[test]
    fn validates_credentials_and_endpoint_security() {
        assert!(TtsClient::new(" ").is_err());
        assert!(TtsClient::new("key\nsecret").is_err());
        assert!(parse_origin("http://example.com").is_err());
        assert!(parse_origin("https://user:password@example.com").is_err());
        assert!(parse_origin("https://example.com/api").is_err());
        assert!(parse_origin("http://127.0.0.1:12345").is_ok());
        let client = TtsClient::new("test-secret").unwrap();
        assert!(client.transport.api_key.is_sensitive());
        assert!(!format!("{:?}", client.transport.api_key).contains("test-secret"));
    }
}
