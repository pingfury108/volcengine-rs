use super::{
    client::{read_body, SpeechTransport},
    types::{nonempty, require},
    ResponseMetadata, SpeechConfig, SpeechError,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{fmt, str::FromStr, sync::Arc};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum CloneVersion {
    #[serde(rename = "2.0")]
    V2,
    #[serde(rename = "3.0")]
    V3,
}

impl fmt::Display for CloneVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::V2 => "2.0",
            Self::V3 => "3.0",
        })
    }
}

impl FromStr for CloneVersion {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "2.0" => Ok(Self::V2),
            "3.0" => Ok(Self::V3),
            _ => Err("expected 2.0 or 3.0".into()),
        }
    }
}

#[derive(Clone, Debug)]
pub enum SpeakerId {
    Existing(String),
    /// Postpaid custom voices may incur a slot fee on their first synthesis.
    Custom(String),
}

impl SpeakerId {
    pub(crate) fn wire_body(&self) -> Result<Value, SpeechError> {
        match self {
            Self::Existing(id) => {
                nonempty(id, "speaker_id")?;
                require(
                    id != "custom_speaker_id",
                    "use SpeakerId::Custom for a custom speaker",
                )?;
                Ok(serde_json::json!({"speaker_id": id}))
            }
            Self::Custom(id) => {
                validate_custom_id(id)?;
                Ok(serde_json::json!({"speaker_id":"custom_speaker_id", "custom_speaker_id":id}))
            }
        }
    }
}

fn validate_custom_id(id: &str) -> Result<(), SpeechError> {
    let bytes = id.as_bytes();
    require(
        (8..=256).contains(&bytes.len()),
        "custom_speaker_id must contain 8–256 ASCII characters",
    )?;
    require(
        bytes.first().is_some_and(u8::is_ascii_alphabetic)
            && bytes.last().is_some_and(u8::is_ascii_alphanumeric),
        "custom_speaker_id must start with a letter and end with a letter or digit",
    )?;
    require(
        bytes
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_'),
        "custom_speaker_id only accepts ASCII letters, digits, '-' and '_'",
    )?;
    let lower = id.to_ascii_lowercase();
    let reserved_prefixes = [
        "s_", "icl_", "mix_", "dit_", "bv", "wvae_", "moon_", "mercury_", "venus_", "earth_",
        "mars_", "jupiter_", "saturn_", "uranus_", "neptune_", "pluto_", "umm_",
    ];
    let language_prefix = bytes.len() >= 3
        && bytes[0].is_ascii_lowercase()
        && bytes[1].is_ascii_lowercase()
        && bytes[2] == b'_';
    require(
        !language_prefix
            && !reserved_prefixes
                .iter()
                .any(|prefix| lower.starts_with(prefix)),
        "custom_speaker_id uses a reserved official prefix",
    )?;
    require(
        !["_bigtts", "_bigtts_cc", "_tob", "_cs_tob", "_streaming"]
            .iter()
            .any(|suffix| lower.ends_with(suffix)),
        "custom_speaker_id uses a reserved official suffix",
    )
}

#[derive(Clone, Debug)]
pub struct CloneAudio {
    pub data: Vec<u8>,
    pub format: String,
}

impl CloneAudio {
    pub fn new(data: impl Into<Vec<u8>>, format: impl Into<String>) -> Self {
        Self {
            data: data.into(),
            format: format.into(),
        }
    }

    fn validate(&self) -> Result<(), SpeechError> {
        require(!self.data.is_empty(), "clone audio must not be empty")?;
        require(
            self.data.len() <= 10 * 1024 * 1024,
            "clone audio exceeds 10 MB",
        )?;
        require(
            ["wav", "mp3", "ogg", "m4a", "aac", "pcm"].contains(&self.format.as_str()),
            "unsupported clone audio format",
        )
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CloneExtraParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub demo_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_audio_denoise: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_volume_normalization: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prosody_boost: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct VoiceCloneRequest {
    pub speaker: SpeakerId,
    pub audio: CloneAudio,
    pub language: Option<u32>,
    /// Reference transcription for 2.0; 3.0 uses extra_params.prompt_text.
    pub reference_text: Option<String>,
    pub extra_params: CloneExtraParams,
}

impl VoiceCloneRequest {
    pub fn new(speaker: SpeakerId, audio: CloneAudio) -> Self {
        Self {
            speaker,
            audio,
            language: None,
            reference_text: None,
            extra_params: CloneExtraParams::default(),
        }
    }

    pub fn validate(&self, version: CloneVersion) -> Result<(), SpeechError> {
        self.speaker.wire_body()?;
        self.audio.validate()?;
        if version == CloneVersion::V2 {
            require(
                self.extra_params.prompt_text.is_none()
                    && self.extra_params.prosody_boost.is_none(),
                "prompt_text/prosody_boost require clone version 3.0",
            )?;
        } else {
            require(
                self.reference_text.is_none(),
                "clone 3.0 uses extra_params.prompt_text instead of reference_text",
            )?;
        }
        if let Some(text) = &self.extra_params.demo_text {
            require(
                (4..=300).contains(&text.chars().count()),
                "demo_text must contain 4–300 characters",
            )?;
        }
        Ok(())
    }

    pub(crate) fn wire_body(&self, version: CloneVersion) -> Result<Value, SpeechError> {
        self.validate(version)?;
        let mut body = self.speaker.wire_body()?;
        body["audio"] = serde_json::json!({"data":STANDARD.encode(&self.audio.data), "format":self.audio.format});
        if let Some(language) = self.language {
            body["language"] = Value::from(language);
        }
        if let Some(text) = &self.reference_text {
            body["text"] = Value::String(text.clone());
        }
        body["extra_params"] = serde_json::to_value(&self.extra_params)
            .map_err(|e| SpeechError::InvalidRequest(e.to_string()))?;
        Ok(body)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SpeakerModelStatus {
    pub model_type: i32,
    #[serde(default)]
    pub demo_audio: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct VoiceStatus {
    pub speaker_id: String,
    /// Raw server value. 2 (Success) and 4 (Active) are synthesis-ready.
    pub status: i32,
    #[serde(default)]
    pub available_training_times: Option<u32>,
    #[serde(default)]
    pub create_time: Option<i64>,
    #[serde(default)]
    pub language: Option<u32>,
    #[serde(default)]
    pub speaker_status: Vec<SpeakerModelStatus>,
    #[serde(default)]
    pub code: Option<i64>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(skip_deserializing, default)]
    pub metadata: ResponseMetadata,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl VoiceStatus {
    pub fn is_ready(&self) -> bool {
        self.status == 2 || self.status == 4
    }
}

#[derive(Clone)]
pub struct VoiceCloneClient {
    pub(crate) transport: Arc<SpeechTransport>,
}

impl VoiceCloneClient {
    pub fn new(api_key: impl AsRef<str>) -> Result<Self, SpeechError> {
        Self::with_config(api_key, SpeechConfig::default())
    }

    pub fn with_config(
        api_key: impl AsRef<str>,
        config: SpeechConfig,
    ) -> Result<Self, SpeechError> {
        Ok(super::TtsClient::with_config(api_key, config)?.voice_clone_client())
    }

    /// Does not automatically retry or synthesize: both may have billing effects.
    pub async fn register(
        &self,
        version: CloneVersion,
        request: VoiceCloneRequest,
    ) -> Result<VoiceStatus, SpeechError> {
        self.call(
            version,
            "/api/v3/tts/voice_clone",
            request.wire_body(version)?,
        )
        .await
    }

    pub async fn status(
        &self,
        version: CloneVersion,
        speaker: SpeakerId,
    ) -> Result<VoiceStatus, SpeechError> {
        self.call(version, "/api/v3/tts/get_voice", speaker.wire_body()?)
            .await
    }

    /// Migrates a legacy V1 registration to the V3 registration system, NOT to TTS 3.0.
    pub async fn upgrade(&self, speaker: SpeakerId) -> Result<VoiceStatus, SpeechError> {
        self.call(
            CloneVersion::V2,
            "/api/v3/tts/upgrade_voice",
            speaker.wire_body()?,
        )
        .await
    }

    async fn call(
        &self,
        version: CloneVersion,
        path: &str,
        body: Value,
    ) -> Result<VoiceStatus, SpeechError> {
        let base = match version {
            CloneVersion::V2 => &self.transport.legacy_base,
            CloneVersion::V3 => &self.transport.seed3_base,
        };
        let url = base
            .join(path)
            .map_err(|e| SpeechError::InvalidRequest(e.to_string()))?;
        let (response, metadata) = self
            .transport
            .post(url, "X-Api-Request-Id", None, &body, false)
            .await?;
        let bytes = read_body(response, &metadata, 1024 * 1024).await?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|e| {
            SpeechError::protocol(format!("invalid voice response: {e}"), &metadata)
        })?;
        if let Some(code) = value.get("code") {
            let code = code.as_i64().ok_or_else(|| {
                SpeechError::protocol("voice response code must be numeric", &metadata)
            })?;
            if code != 0 && code != 20000000 {
                return Err(SpeechError::api(200, &value, &metadata));
            }
        }
        let mut result: VoiceStatus = serde_json::from_value(value).map_err(|e| {
            SpeechError::protocol(format!("invalid voice response: {e}"), &metadata)
        })?;
        result.metadata = metadata;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_speaker_wire_format_and_reserved_names() {
        let body = SpeakerId::Custom("StudioVoice_01".into())
            .wire_body()
            .unwrap();
        assert_eq!(body["speaker_id"], "custom_speaker_id");
        assert_eq!(body["custom_speaker_id"], "StudioVoice_01");
        for id in [
            "short",
            "zh_voice_01",
            "S_voice_01",
            "Voice_bigtts",
            "Voice_01_",
            "1Voice_01",
            "Voice汉字01",
        ] {
            assert!(SpeakerId::Custom(id.into()).wire_body().is_err(), "{id}");
        }
    }

    #[test]
    fn clone_versions_do_not_silently_drop_options() {
        let mut req = VoiceCloneRequest::new(
            SpeakerId::Existing("S_1".into()),
            CloneAudio::new(b"audio".to_vec(), "wav"),
        );
        req.extra_params.prosody_boost = Some(true);
        assert!(req.validate(CloneVersion::V2).is_err());
        let body = req.wire_body(CloneVersion::V3).unwrap();
        assert_eq!(body["audio"]["data"], "YXVkaW8=");
        assert_eq!(body["extra_params"]["prosody_boost"], true);
        req.reference_text = Some("sample".into());
        assert!(req.validate(CloneVersion::V3).is_err());
    }

    #[test]
    fn validates_audio_size_and_format() {
        assert!(CloneAudio::new(Vec::new(), "wav").validate().is_err());
        assert!(CloneAudio::new(vec![0; 10 * 1024 * 1024 + 1], "wav")
            .validate()
            .is_err());
        assert!(CloneAudio::new(vec![0], "flac").validate().is_err());
    }

    #[test]
    fn successful_response_does_not_require_code_or_message() {
        let status: VoiceStatus = serde_json::from_value(serde_json::json!({"speaker_id":"S_1","status":2,"speaker_status":[{"model_type":5,"demo_audio":"https://example.com/demo"}]})).unwrap();
        assert!(status.is_ready());
        assert_eq!(status.code, None);
        assert_eq!(status.speaker_status[0].model_type, 5);
    }
}
