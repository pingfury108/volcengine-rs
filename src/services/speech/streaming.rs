use super::{Alignment, OutputFormat, ResponseMetadata, SpeechError, TtsEvent, TtsModel};
use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::Bytes;
use futures_util::{stream, Stream, StreamExt};
use serde_json::Value;
use std::{
    collections::VecDeque,
    pin::Pin,
    task::{Context, Poll},
};

const CLOSED: &str = "TTS_STREAM_FINAL_REASON_CLOSED";

pub struct TtsStream {
    inner: Pin<Box<dyn Stream<Item = Result<TtsEvent, SpeechError>> + Send>>,
    metadata: ResponseMetadata,
}

impl TtsStream {
    pub fn metadata(&self) -> &ResponseMetadata {
        &self.metadata
    }

    pub async fn next_event(&mut self) -> Option<Result<TtsEvent, SpeechError>> {
        self.next().await
    }

    pub(crate) fn new(
        response: reqwest::Response,
        model: TtsModel,
        metadata: ResponseMetadata,
        max_event_bytes: usize,
        max_audio_bytes: usize,
    ) -> Self {
        let state = StreamState {
            response,
            model,
            metadata: metadata.clone(),
            decoder: JsonDecoder::new(max_event_bytes),
            pending: VecDeque::new(),
            eof: false,
            finished: false,
            audio_bytes: 0,
            max_audio_bytes,
        };
        let inner = stream::try_unfold(state, |mut state| async move {
            loop {
                if let Some(event) = state.pending.pop_front() {
                    return Ok(Some((event, state)));
                }
                if state.finished {
                    return Ok(None);
                }
                if let Some(value) = state.decoder.next_value(state.eof, &state.metadata)? {
                    let events = decode_events(state.model, value, &state.metadata)?;
                    for event in events {
                        if let TtsEvent::Audio(bytes) = &event {
                            state.audio_bytes =
                                state.audio_bytes.checked_add(bytes.len()).ok_or_else(|| {
                                    SpeechError::protocol("audio size overflow", &state.metadata)
                                })?;
                            if state.audio_bytes > state.max_audio_bytes {
                                return Err(SpeechError::protocol(
                                    "audio exceeds configured max_audio_bytes",
                                    &state.metadata,
                                ));
                            }
                        }
                        if matches!(event, TtsEvent::Finished { .. }) {
                            state.finished = true;
                        }
                        state.pending.push_back(event);
                    }
                    continue;
                }
                if state.eof {
                    return Err(SpeechError::protocol(
                        "stream ended before the synthesis completion marker",
                        &state.metadata,
                    ));
                }
                match state
                    .response
                    .chunk()
                    .await
                    .map_err(|e| SpeechError::transport(e, &state.metadata))?
                {
                    Some(chunk) => state.decoder.push(&chunk),
                    None => state.eof = true,
                }
            }
        });
        Self {
            inner: Box::pin(inner.fuse()),
            metadata,
        }
    }
}

impl Stream for TtsStream {
    type Item = Result<TtsEvent, SpeechError>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

struct StreamState {
    response: reqwest::Response,
    model: TtsModel,
    metadata: ResponseMetadata,
    decoder: JsonDecoder,
    pending: VecDeque<TtsEvent>,
    eof: bool,
    finished: bool,
    audio_bytes: usize,
    max_audio_bytes: usize,
}

/// Accepts JSONL and legacy concatenated JSON, independently of HTTP chunk boundaries.
struct JsonDecoder {
    buffer: Vec<u8>,
    offset: usize,
    max_event_bytes: usize,
}

impl JsonDecoder {
    fn new(max_event_bytes: usize) -> Self {
        Self {
            buffer: Vec::new(),
            offset: 0,
            max_event_bytes,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        if self.offset > 0 {
            self.buffer.drain(..self.offset);
            self.offset = 0;
        }
        self.buffer.extend_from_slice(bytes);
    }

    fn next_value(
        &mut self,
        eof: bool,
        metadata: &ResponseMetadata,
    ) -> Result<Option<Value>, SpeechError> {
        while self.offset < self.buffer.len() && self.buffer[self.offset].is_ascii_whitespace() {
            self.offset += 1;
        }
        if self.offset == self.buffer.len() {
            return Ok(None);
        }
        let remaining = &self.buffer[self.offset..];
        let prefix = &remaining[..remaining.len().min(self.max_event_bytes.saturating_add(1))];
        let mut deserializer = serde_json::Deserializer::from_slice(prefix).into_iter::<Value>();
        match deserializer.next() {
            Some(Ok(value)) => {
                let consumed = deserializer.byte_offset();
                if consumed > self.max_event_bytes {
                    return Err(SpeechError::protocol(
                        "JSON event exceeds configured max_event_bytes",
                        metadata,
                    ));
                }
                self.offset += consumed;
                Ok(Some(value))
            }
            Some(Err(error)) if error.is_eof() && !eof => {
                if remaining.len() > self.max_event_bytes {
                    return Err(SpeechError::protocol(
                        "JSON event exceeds configured max_event_bytes",
                        metadata,
                    ));
                }
                Ok(None)
            }
            Some(Err(error)) => Err(SpeechError::protocol(
                format!("invalid or truncated JSON event: {error}"),
                metadata,
            )),
            None => Ok(None),
        }
    }
}

fn decode_events(
    model: TtsModel,
    value: Value,
    metadata: &ResponseMetadata,
) -> Result<Vec<TtsEvent>, SpeechError> {
    if !value.is_object() {
        return Err(SpeechError::protocol(
            "expected a JSON event object",
            metadata,
        ));
    }
    if model == TtsModel::Tts3 {
        return decode_seed3(value, metadata);
    }
    let code = value
        .get("code")
        .and_then(Value::as_i64)
        .ok_or_else(|| SpeechError::protocol("legacy event is missing a numeric code", metadata))?;
    if code != 0 && code != 20000000 {
        return Err(SpeechError::api(200, &value, metadata));
    }
    let mut events = Vec::new();
    if let Some(data) = value.get("data").filter(|v| !v.is_null()) {
        events.push(audio_event(data, metadata)?);
    }
    if let Some(sentence) = value.get("sentence").filter(|v| !v.is_null()) {
        events.push(TtsEvent::Alignment(
            serde_json::from_value(sentence.clone())
                .map_err(|e| SpeechError::protocol(format!("invalid alignment: {e}"), metadata))?,
        ));
    }
    if let Some(usage) = value.get("usage").filter(|v| !v.is_null()) {
        events.push(TtsEvent::Usage(usage.clone()));
    }
    if code == 20000000 {
        events.push(TtsEvent::Finished {
            reason: "20000000".into(),
        });
    }
    if events.is_empty() {
        events.push(TtsEvent::Unknown(value));
    }
    Ok(events)
}

fn decode_seed3(value: Value, metadata: &ResponseMetadata) -> Result<Vec<TtsEvent>, SpeechError> {
    let event = value
        .get("event")
        .and_then(Value::as_str)
        .ok_or_else(|| SpeechError::protocol("TTS 3.0 event is missing event type", metadata))?;
    let decoded =
        match event {
            "ready" => TtsEvent::Ready {
                session_id: value
                    .get("session_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        SpeechError::protocol("ready event is missing session_id", metadata)
                    })?
                    .into(),
            },
            "audio" => audio_event(
                value.get("audio").ok_or_else(|| {
                    SpeechError::protocol("audio event is missing audio", metadata)
                })?,
                metadata,
            )?,
            "alignment" => {
                let mut fields = value.clone();
                fields.as_object_mut().unwrap().remove("event");
                TtsEvent::Alignment(serde_json::from_value(fields).map_err(|e| {
                    SpeechError::protocol(format!("invalid alignment: {e}"), metadata)
                })?)
            }
            "final" => {
                let reason = value.get("reason").and_then(Value::as_str);
                if reason != Some(CLOSED)
                    || value.get("is_final").and_then(Value::as_bool) != Some(true)
                {
                    return Err(SpeechError::protocol(
                        "unexpected HTTP final event; expected a closed final",
                        metadata,
                    ));
                }
                TtsEvent::Finished {
                    reason: CLOSED.into(),
                }
            }
            "error" => return Err(SpeechError::api(200, &value, metadata)),
            _ => TtsEvent::Unknown(value),
        };
    Ok(vec![decoded])
}

fn audio_event(value: &Value, metadata: &ResponseMetadata) -> Result<TtsEvent, SpeechError> {
    let encoded = value
        .as_str()
        .ok_or_else(|| SpeechError::protocol("audio must be a base64 string", metadata))?;
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|e| SpeechError::protocol(format!("invalid base64 audio: {e}"), metadata))?;
    Ok(TtsEvent::Audio(Bytes::from(bytes)))
}

#[derive(Clone, Debug)]
pub struct SynthesisResult {
    pub audio: Bytes,
    pub output_format: OutputFormat,
    pub alignments: Vec<Alignment>,
    pub usage: Option<Value>,
    pub session_id: Option<String>,
    pub metadata: ResponseMetadata,
}

#[cfg(test)]
mod tests {
    use super::super::ApiCode;
    use super::*;

    #[test]
    fn decodes_all_chunk_boundaries_including_unicode() {
        let input = "{\"event\":\"alignment\",\"text\":\"你好\",\"words\":[]}\n{\"event\":\"audio\",\"audio\":\"YWJj\"}\n".as_bytes();
        for split in 0..=input.len() {
            let mut decoder = JsonDecoder::new(1024);
            let metadata = ResponseMetadata::default();
            let mut values = Vec::new();
            decoder.push(&input[..split]);
            while let Some(value) = decoder.next_value(false, &metadata).unwrap() {
                values.push(value);
            }
            decoder.push(&input[split..]);
            while let Some(value) = decoder.next_value(true, &metadata).unwrap() {
                values.push(value);
            }
            assert_eq!(values.len(), 2, "split={split}");
            assert_eq!(values[0]["text"], "你好");
        }
    }

    #[test]
    fn decodes_concatenated_json_and_unterminated_last_line() {
        let mut decoder = JsonDecoder::new(1024);
        let metadata = ResponseMetadata::default();
        decoder.push(b"\r\n {\"code\":0,\"data\":\"YQ==\"}{\"code\":20000000}");
        assert_eq!(
            decoder.next_value(false, &metadata).unwrap().unwrap()["code"],
            0
        );
        assert_eq!(
            decoder.next_value(true, &metadata).unwrap().unwrap()["code"],
            20000000
        );
        assert!(decoder.next_value(true, &metadata).unwrap().is_none());
    }

    #[test]
    fn rejects_truncation_invalid_json_and_oversized_events() {
        let metadata = ResponseMetadata::default();
        let mut decoder = JsonDecoder::new(8);
        decoder.push(b"{\"event\":");
        assert!(decoder.next_value(false, &metadata).is_err());
        let mut decoder = JsonDecoder::new(1024);
        decoder.push(b"{\"event\":");
        assert!(decoder.next_value(false, &metadata).unwrap().is_none());
        assert!(decoder.next_value(true, &metadata).is_err());
        let mut decoder = JsonDecoder::new(1024);
        decoder.push(b"{invalid}");
        assert!(decoder.next_value(false, &metadata).is_err());
    }

    #[test]
    fn legacy_frame_can_contain_audio_alignment_usage_and_completion() {
        let value = serde_json::json!({"code":20000000,"data":"YQ==","sentence":{"text":"你","words":[]},"usage":{"text_words":1}});
        let events = decode_events(TtsModel::Tts2, value, &ResponseMetadata::default()).unwrap();
        assert_eq!(events.len(), 4);
        assert!(matches!(&events[0], TtsEvent::Audio(bytes) if bytes.as_ref() == b"a"));
        assert!(matches!(&events[3], TtsEvent::Finished { .. }));
    }

    #[test]
    fn seed3_errors_keep_string_code_and_server_request_id() {
        let value = serde_json::json!({"event":"error","error":{"code":"voice_not_found","type":"not_found","message":"missing","request_id":"server-id"}});
        match decode_events(TtsModel::Tts3, value, &ResponseMetadata::default()).unwrap_err() {
            SpeechError::Api(error) => {
                assert_eq!(error.code, Some(ApiCode::Name("voice_not_found".into())));
                assert_eq!(error.metadata.request_id, "server-id");
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn unknown_events_do_not_complete_the_stream() {
        let events = decode_events(
            TtsModel::Tts3,
            serde_json::json!({"event":"future_feature","x":1}),
            &ResponseMetadata::default(),
        )
        .unwrap();
        assert!(matches!(&events[0], TtsEvent::Unknown(_)));
        assert!(decode_events(
            TtsModel::Tts3,
            serde_json::json!({"event":"audio","audio":"?"}),
            &ResponseMetadata::default()
        )
        .is_err());
        assert!(decode_events(TtsModel::Tts3, serde_json::json!({"event":"final","is_final":true,"reason":"TTS_STREAM_FINAL_REASON_FLUSHED"}), &ResponseMetadata::default()).is_err());
    }
}
