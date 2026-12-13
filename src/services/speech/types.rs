use super::SpeechError;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{fmt, str::FromStr};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum TtsModel {
    #[serde(rename = "tts-1.0")]
    Tts1,
    #[serde(rename = "tts-2.0")]
    Tts2,
    #[serde(rename = "icl-2.0")]
    Icl2,
    #[serde(rename = "tts-3.0")]
    Tts3,
}

impl fmt::Display for TtsModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Tts1 => "tts-1.0",
            Self::Tts2 => "tts-2.0",
            Self::Icl2 => "icl-2.0",
            Self::Tts3 => "tts-3.0",
        })
    }
}

impl FromStr for TtsModel {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "tts-1.0" => Ok(Self::Tts1),
            "tts-2.0" => Ok(Self::Tts2),
            "icl-2.0" => Ok(Self::Icl2),
            "tts-3.0" => Ok(Self::Tts3),
            _ => Err("expected tts-1.0, tts-2.0, icl-2.0 or tts-3.0".into()),
        }
    }
}

/// Text and SSML cannot be supplied simultaneously.
#[derive(Clone, Debug)]
pub enum TtsInput {
    Text(String),
    Ssml(String),
}

impl TtsInput {
    pub fn content(&self) -> &str {
        match self {
            Self::Text(text) | Self::Ssml(text) => text,
        }
    }
}

/// WAV is deliberately excluded: legacy streaming may repeat WAV headers.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AudioFormat {
    #[default]
    Mp3,
    Pcm,
    OggOpus,
}

impl FromStr for AudioFormat {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "mp3" => Ok(Self::Mp3),
            "pcm" => Ok(Self::Pcm),
            "ogg_opus" => Ok(Self::OggOpus),
            _ => Err("expected mp3, pcm or ogg_opus (streaming WAV is not supported)".into()),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OutputFormat {
    #[serde(default)]
    pub format: AudioFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_rate: Option<u32>,
}

impl OutputFormat {
    pub fn effective_sample_rate(&self) -> u32 {
        self.sample_rate
            .unwrap_or(if self.format == AudioFormat::OggOpus {
                48000
            } else {
                24000
            })
    }

    pub fn effective_bit_rate(&self) -> Option<u32> {
        (self.format != AudioFormat::Pcm).then(|| self.bit_rate.unwrap_or(64000))
    }

    fn apply_wire_defaults(&self, output: &mut Value) {
        output["sample_rate"] = Value::from(self.effective_sample_rate());
        if let Some(bit_rate) = self.effective_bit_rate() {
            output["bit_rate"] = Value::from(bit_rate);
        }
    }

    pub(crate) fn validate(&self, allow_low_bit_rate: bool) -> Result<(), SpeechError> {
        let rate = self.effective_sample_rate();
        require(
            [8000, 16000, 22050, 24000, 32000, 44100, 48000].contains(&rate),
            "unsupported sample_rate",
        )?;
        require(
            self.format != AudioFormat::OggOpus || rate == 48000,
            "ogg_opus requires 48000 Hz",
        )?;
        if let Some(bit_rate) = self.bit_rate {
            require(
                self.format != AudioFormat::Pcm,
                "pcm does not accept bit_rate",
            )?;
            require(
                [64000, 160000].contains(&bit_rate)
                    || (allow_low_bit_rate
                        && self.format == AudioFormat::Mp3
                        && [16000, 32000].contains(&bit_rate)),
                "unsupported bit_rate",
            )?;
            require(
                self.format != AudioFormat::Mp3 || rate != 8000 || bit_rate == 64000,
                "mp3 at 8000 Hz requires bit_rate=64000",
            )?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Tts1Billing {
    #[default]
    Characters,
    Concurrency,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum Icl2Variant {
    #[serde(rename = "seed-tts-2.0-standard")]
    Standard,
    #[serde(rename = "seed-tts-2.0-expressive")]
    Expressive,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyAudioParams {
    #[serde(default)]
    pub format: AudioFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_rate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speech_rate: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness_rate: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emotion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emotion_scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_timestamp: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_subtitle: Option<bool>,
}

impl LegacyAudioParams {
    pub fn output_format(&self) -> OutputFormat {
        OutputFormat {
            format: self.format,
            sample_rate: self.sample_rate,
            bit_rate: self.bit_rate,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyTtsOptions {
    #[serde(default)]
    pub audio_params: LegacyAudioParams,
    /// A structured object; the SDK serializes this as a JSON string on the wire.
    #[serde(default)]
    pub additions: Map<String, Value>,
    #[serde(default)]
    pub model: Option<Icl2Variant>,
    #[serde(default)]
    pub billing: Tts1Billing,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub return_usage: bool,
}

#[derive(Clone, Debug)]
pub struct LegacyTtsRequest {
    pub speaker: String,
    pub input: TtsInput,
    pub options: LegacyTtsOptions,
}

impl LegacyTtsRequest {
    pub fn new(speaker: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            speaker: speaker.into(),
            input: TtsInput::Text(text.into()),
            options: LegacyTtsOptions::default(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pitch: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similarity_boost: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fidelity_boost: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialect_boost: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PronunciationDictionary {
    #[serde(default)]
    pub tone: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tts3Options {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_code: Option<String>,
    #[serde(default)]
    pub output_format: OutputFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_settings: Option<VoiceSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_subtitle: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pronunciation_dictionary: Option<PronunciationDictionary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watermark: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_normalization: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_markdown_filter: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_inline_tag: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silence_duration: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct Tts3Request {
    pub voice_id: String,
    pub input: TtsInput,
    pub options: Tts3Options,
}

impl Tts3Request {
    pub fn new(voice_id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            voice_id: voice_id.into(),
            input: TtsInput::Text(text.into()),
            options: Tts3Options::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum TtsRequest {
    Tts1(LegacyTtsRequest),
    Tts2(LegacyTtsRequest),
    Icl2(LegacyTtsRequest),
    Tts3(Tts3Request),
}

impl TtsRequest {
    pub fn model(&self) -> TtsModel {
        match self {
            Self::Tts1(_) => TtsModel::Tts1,
            Self::Tts2(_) => TtsModel::Tts2,
            Self::Icl2(_) => TtsModel::Icl2,
            Self::Tts3(_) => TtsModel::Tts3,
        }
    }

    pub fn output_format(&self) -> OutputFormat {
        match self {
            Self::Tts1(req) | Self::Tts2(req) | Self::Icl2(req) => {
                req.options.audio_params.output_format()
            }
            Self::Tts3(req) => req.options.output_format.clone(),
        }
    }

    pub fn validate(&self) -> Result<(), SpeechError> {
        match self {
            Self::Tts1(req) | Self::Tts2(req) | Self::Icl2(req) => {
                nonempty(&req.speaker, "speaker")?;
                nonempty(req.input.content(), "text/ssml")?;
                let options = &req.options;
                let audio = &options.audio_params;
                audio.output_format().validate(
                    options.additions.get("disable_default_bit_rate") == Some(&Value::Bool(true)),
                )?;
                for (name, value) in [
                    ("speech_rate", audio.speech_rate),
                    ("loudness_rate", audio.loudness_rate),
                ] {
                    if let Some(value) = value {
                        require(
                            (-50..=100).contains(&value),
                            format!("{name} must be between -50 and 100"),
                        )?;
                    }
                }
                if let Some(value) = audio.emotion_scale {
                    require(
                        value.is_finite() && (1.0..=5.0).contains(&value),
                        "emotion_scale must be between 1 and 5",
                    )?;
                }
                require(
                    self.model() == TtsModel::Tts1 || options.billing == Tts1Billing::Characters,
                    "concurrency billing is only supported for TTS 1.0",
                )?;
                require(
                    self.model() == TtsModel::Icl2 || options.model.is_none(),
                    "the standard/expressive model variant is only supported for ICL 2.0",
                )?;
                require(
                    self.model() == TtsModel::Tts1 || audio.enable_timestamp.is_none(),
                    "enable_timestamp is only supported for TTS 1.0; use enable_subtitle for 2.0",
                )?;
                require(
                    self.model() != TtsModel::Tts1 || audio.enable_subtitle.is_none(),
                    "TTS 1.0 uses enable_timestamp instead of enable_subtitle",
                )?;
                if matches!(req.input, TtsInput::Ssml(_)) {
                    require(
                        self.model() != TtsModel::Icl2,
                        "ICL 2.0 SSML support is not confirmed",
                    )?;
                    require(
                        self.model() == TtsModel::Tts1
                            || options.additions.get("disable_markdown_filter")
                                != Some(&Value::Bool(true)),
                        "TTS 2.0 SSML requires disable_markdown_filter=false",
                    )?;
                }
                Ok(())
            }
            Self::Tts3(req) => {
                nonempty(&req.voice_id, "voice_id")?;
                require(
                    ![".", ".."].contains(&req.voice_id.as_str()),
                    "voice_id cannot be a dot path segment",
                )?;
                nonempty(req.input.content(), "text/ssml")?;
                if matches!(req.input, TtsInput::Text(_)) {
                    require(
                        req.input.content().chars().count() <= 10000,
                        "TTS 3.0 text exceeds 10000 characters",
                    )?;
                }
                let options = &req.options;
                options.output_format.validate(false)?;
                if let Some(model) = &options.model_id {
                    require(
                        model == "doubao-seed-tts-3.0",
                        "TTS 3.0 requires model_id=doubao-seed-tts-3.0",
                    )?;
                }
                if let Some(settings) = &options.voice_settings {
                    for (name, value) in [("speed", settings.speed), ("volume", settings.volume)] {
                        if let Some(value) = value {
                            require(
                                value.is_finite() && (0.5..=2.0).contains(&value),
                                format!("{name} must be between 0.5 and 2.0"),
                            )?;
                        }
                    }
                    if let Some(pitch) = settings.pitch {
                        require(
                            (-12..=12).contains(&pitch),
                            "pitch must be between -12 and 12",
                        )?;
                    }
                }
                if let Some(duration) = options.silence_duration {
                    require(
                        duration.is_finite() && (0.0..=30000.0).contains(&duration),
                        "silence_duration must be between 0 and 30000 ms",
                    )?;
                }
                Ok(())
            }
        }
    }

    pub(crate) fn resource_id(&self) -> Option<&'static str> {
        match self {
            Self::Tts1(req) => Some(if req.options.billing == Tts1Billing::Concurrency {
                "seed-tts-1.0-concurr"
            } else {
                "seed-tts-1.0"
            }),
            Self::Tts2(_) => Some("seed-tts-2.0"),
            Self::Icl2(_) => Some("seed-icl-2.0"),
            Self::Tts3(_) => None,
        }
    }

    pub(crate) fn wire_body(&self) -> Result<Value, SpeechError> {
        self.validate()?;
        let serialize = |value| {
            serde_json::to_value(value).map_err(|e| SpeechError::InvalidRequest(e.to_string()))
        };
        match self {
            Self::Tts1(req) | Self::Tts2(req) | Self::Icl2(req) => {
                let mut params = Map::new();
                params.insert("speaker".into(), Value::String(req.speaker.clone()));
                match &req.input {
                    TtsInput::Text(text) => {
                        params.insert("text".into(), Value::String(text.clone()));
                    }
                    TtsInput::Ssml(ssml) => {
                        params.insert("ssml".into(), Value::String(ssml.clone()));
                        if self.model() == TtsModel::Tts2 {
                            params.insert("text".into(), Value::String(ssml.clone()));
                        }
                    }
                }
                let mut audio_params = serialize(&req.options.audio_params)?;
                req.options
                    .audio_params
                    .output_format()
                    .apply_wire_defaults(&mut audio_params);
                params.insert("audio_params".into(), audio_params);
                if !req.options.additions.is_empty() {
                    params.insert(
                        "additions".into(),
                        Value::String(
                            serde_json::to_string(&req.options.additions)
                                .map_err(|e| SpeechError::InvalidRequest(e.to_string()))?,
                        ),
                    );
                }
                if let Some(model) = req.options.model {
                    params.insert(
                        "model".into(),
                        serde_json::to_value(model)
                            .map_err(|e| SpeechError::InvalidRequest(e.to_string()))?,
                    );
                }
                let mut body = serde_json::json!({"req_params": params});
                if let Some(uid) = &req.options.user_id {
                    body["user"] = serde_json::json!({"uid": uid});
                }
                Ok(body)
            }
            Self::Tts3(req) => {
                let mut body = serde_json::to_value(&req.options)
                    .map_err(|e| SpeechError::InvalidRequest(e.to_string()))?;
                let key = if matches!(req.input, TtsInput::Text(_)) {
                    "text"
                } else {
                    "ssml"
                };
                body[key] = Value::String(req.input.content().to_owned());
                req.options
                    .output_format
                    .apply_wire_defaults(&mut body["output_format"]);
                Ok(body)
            }
        }
    }
}

/// Word/phoneme fields remain lossless because their schemas vary by version.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Alignment {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub words: Vec<Value>,
    #[serde(default)]
    pub phonemes: Vec<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug)]
pub enum TtsEvent {
    Ready { session_id: String },
    Audio(Bytes),
    Alignment(Alignment),
    Usage(Value),
    Finished { reason: String },
    Unknown(Value),
}

pub(crate) fn require(condition: bool, message: impl Into<String>) -> Result<(), SpeechError> {
    if condition {
        Ok(())
    } else {
        Err(SpeechError::InvalidRequest(message.into()))
    }
}

pub(crate) fn nonempty(value: &str, name: &str) -> Result<(), SpeechError> {
    require(
        !value.trim().is_empty(),
        format!("{name} must not be empty"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_resource_and_billing_are_explicit() {
        let mut req = LegacyTtsRequest::new("voice", "你好");
        req.options.billing = Tts1Billing::Concurrency;
        assert_eq!(
            TtsRequest::Tts1(req.clone()).resource_id(),
            Some("seed-tts-1.0-concurr")
        );
        assert!(TtsRequest::Tts2(req).validate().is_err());
        assert_eq!(
            TtsRequest::Icl2(LegacyTtsRequest::new("S_1", "hi")).resource_id(),
            Some("seed-icl-2.0")
        );
    }

    #[test]
    fn additions_are_structured_locally_and_string_encoded_on_wire() {
        let mut req = LegacyTtsRequest::new("voice", "你好");
        req.options
            .additions
            .insert("context_texts".into(), serde_json::json!(["温柔一些"]));
        let body = TtsRequest::Tts2(req).wire_body().unwrap();
        let additions: Value =
            serde_json::from_str(body["req_params"]["additions"].as_str().unwrap()).unwrap();
        assert_eq!(additions["context_texts"][0], "温柔一些");
        assert!(body.get("billing").is_none());
    }

    #[test]
    fn seed3_has_flat_body_and_mutually_exclusive_input() {
        let mut req = Tts3Request::new("voice", "你好");
        req.input = TtsInput::Ssml("<speak>你好</speak>".into());
        let body = TtsRequest::Tts3(req).wire_body().unwrap();
        assert!(body.get("text").is_none());
        assert!(body.get("req_params").is_none());
        assert!(body.get("voice_id").is_none());
        assert_eq!(body["ssml"], "<speak>你好</speak>");
    }

    #[test]
    fn rejects_invalid_audio_and_incompatible_options() {
        let mut req = Tts3Request::new("voice", "hello");
        req.options.output_format.format = AudioFormat::OggOpus;
        req.options.output_format.sample_rate = Some(24000);
        assert!(TtsRequest::Tts3(req.clone()).validate().is_err());
        req.options.output_format.sample_rate = None;
        assert!(TtsRequest::Tts3(req).validate().is_ok());
        let mut req = LegacyTtsRequest::new("voice", "hello");
        req.options.audio_params.enable_timestamp = Some(true);
        assert!(TtsRequest::Tts2(req).validate().is_err());
        assert!(serde_json::from_str::<Tts3Options>(r#"{"speech_rate":5}"#).is_err());
    }

    #[test]
    fn wire_audio_defaults_are_explicit_and_format_specific() {
        for (format, rate, bit_rate) in [
            (AudioFormat::Mp3, 24000, Some(64000)),
            (AudioFormat::Pcm, 24000, None),
            (AudioFormat::OggOpus, 48000, Some(64000)),
        ] {
            let mut seed3 = Tts3Request::new("voice", "hello");
            seed3.options.output_format.format = format;
            let body = TtsRequest::Tts3(seed3).wire_body().unwrap();
            let output = &body["output_format"];
            assert_eq!(output["sample_rate"], rate);
            assert_eq!(output.get("bit_rate").and_then(Value::as_u64), bit_rate);
            let mut legacy = LegacyTtsRequest::new("voice", "hello");
            legacy.options.audio_params.format = format;
            let body = TtsRequest::Tts2(legacy).wire_body().unwrap();
            let output = &body["req_params"]["audio_params"];
            assert_eq!(output["sample_rate"], rate);
            assert_eq!(output.get("bit_rate").and_then(Value::as_u64), bit_rate);
        }
        let mut req = Tts3Request::new("voice", "hello");
        req.options.output_format.sample_rate = Some(16000);
        req.options.output_format.bit_rate = Some(160000);
        let body = TtsRequest::Tts3(req).wire_body().unwrap();
        assert_eq!(body["output_format"]["sample_rate"], 16000);
        assert_eq!(body["output_format"]["bit_rate"], 160000);
    }

    #[test]
    fn checks_unicode_length_and_finite_settings() {
        assert!(
            TtsRequest::Tts3(Tts3Request::new("voice", "你".repeat(10000)))
                .validate()
                .is_ok()
        );
        assert!(
            TtsRequest::Tts3(Tts3Request::new("voice", "你".repeat(10001)))
                .validate()
                .is_err()
        );
        let mut req = Tts3Request::new("voice", "hello");
        req.options.voice_settings = Some(VoiceSettings {
            speed: Some(f64::NAN),
            ..Default::default()
        });
        assert!(TtsRequest::Tts3(req).validate().is_err());
    }
}
