//! HTTP/WebSocket speech synthesis and voice cloning using Speech API keys.
//!
//! Model versions are distinct from the API path version. TTS 1.0, 2.0
//! and ICL 2.0 use the legacy V3 endpoint; TTS 3.0 uses the new endpoint.

#![doc = include_str!("../../../docs/speech.md")]

mod client;
mod clone;
mod error;
mod streaming;
mod types;
mod websocket;

pub use client::{SpeechConfig, TtsClient};
pub use clone::{
    CloneAudio, CloneExtraParams, CloneVersion, SpeakerId, SpeakerModelStatus, VoiceCloneClient,
    VoiceCloneRequest, VoiceStatus,
};
pub use error::{ApiCode, ApiError, ResponseMetadata, SpeechError};
pub use streaming::{SynthesisResult, TtsStream};
pub use types::{
    Alignment, AudioFormat, Icl2Variant, LegacyAudioParams, LegacyTtsOptions, LegacyTtsRequest,
    OutputFormat, PronunciationDictionary, Tts1Billing, Tts3Options, Tts3Request, TtsEvent,
    TtsInput, TtsModel, TtsRequest, VoiceSettings,
};
pub use websocket::{WsCommand, WsEvent, WsEvents, WsRequest, WsSender, WsSession};
