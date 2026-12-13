mod codec;
mod driver;

use super::{
    types::nonempty, Alignment, LegacyTtsOptions, LegacyTtsRequest, ResponseMetadata, SpeechError,
    Tts3Options, Tts3Request, TtsClient, TtsModel, TtsRequest,
};
use bytes::Bytes;
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

/// WebSocket configuration has no text field: text is supplied incrementally.
#[derive(Clone, Debug)]
pub enum WsRequest {
    Tts1 {
        voice: String,
        options: LegacyTtsOptions,
    },
    Tts2 {
        voice: String,
        options: LegacyTtsOptions,
    },
    Icl2 {
        voice: String,
        options: LegacyTtsOptions,
    },
    Tts3 {
        voice: String,
        options: Tts3Options,
    },
}

impl WsRequest {
    pub fn new(model: TtsModel, voice: impl Into<String>) -> Self {
        let voice = voice.into();
        match model {
            TtsModel::Tts1 => Self::Tts1 {
                voice,
                options: Default::default(),
            },
            TtsModel::Tts2 => Self::Tts2 {
                voice,
                options: Default::default(),
            },
            TtsModel::Icl2 => Self::Icl2 {
                voice,
                options: Default::default(),
            },
            TtsModel::Tts3 => Self::Tts3 {
                voice,
                options: Default::default(),
            },
        }
    }
    pub fn model(&self) -> TtsModel {
        match self {
            Self::Tts1 { .. } => TtsModel::Tts1,
            Self::Tts2 { .. } => TtsModel::Tts2,
            Self::Icl2 { .. } => TtsModel::Icl2,
            Self::Tts3 { .. } => TtsModel::Tts3,
        }
    }
    pub fn output_format(&self) -> super::OutputFormat {
        self.template().output_format()
    }
    pub fn validate(&self) -> Result<(), SpeechError> {
        self.body().map(|_| ())
    }
    fn template(&self) -> TtsRequest {
        match self {
            Self::Tts1 { voice, options }
            | Self::Tts2 { voice, options }
            | Self::Icl2 { voice, options } => {
                let request = LegacyTtsRequest {
                    speaker: voice.clone(),
                    input: super::TtsInput::Text("validation".into()),
                    options: options.clone(),
                };
                match self {
                    Self::Tts1 { .. } => TtsRequest::Tts1(request),
                    Self::Tts2 { .. } => TtsRequest::Tts2(request),
                    _ => TtsRequest::Icl2(request),
                }
            }
            Self::Tts3 { voice, options } => TtsRequest::Tts3(Tts3Request {
                voice_id: voice.clone(),
                input: super::TtsInput::Text("validation".into()),
                options: options.clone(),
            }),
        }
    }
    fn body(&self) -> Result<Value, SpeechError> {
        let mut body = self.template().wire_body()?;
        if matches!(self, Self::Tts3 { .. }) {
            body.as_object_mut().unwrap().remove("text");
            body["event"] = Value::from("init");
            // HTTP-only configuration is not silently sent to WebSocket.
            if let Self::Tts3 { options, .. } = self {
                if options.silence_duration.is_some()
                    || options
                        .voice_settings
                        .as_ref()
                        .is_some_and(|settings| settings.fidelity_boost.is_some())
                {
                    return Err(SpeechError::InvalidRequest("WebSocket does not document silence_duration/fidelity_boost; omit these HTTP-only options".into()));
                }
            }
        } else {
            body["req_params"].as_object_mut().unwrap().remove("text");
            body["namespace"] = Value::from("BidirectionalTTS");
            body["event"] = Value::from(codec::START_SESSION);
        }
        Ok(body)
    }
}

/// Each batch has its own audio file/container. Alignment can arrive after BatchFinished.
#[derive(Clone, Debug)]
pub enum WsEvent {
    Ready {
        session_id: String,
        batch: u32,
    },
    Audio {
        data: Bytes,
        batch: u32,
    },
    Alignment {
        alignment: Alignment,
        /// 3.0 may deliver alignment after a batch final without a batch identifier.
        /// None means attribution is unknown; do not guess based on receive order.
        batch: Option<u32>,
    },
    Usage {
        usage: Value,
        batch: u32,
    },
    BatchFinished {
        batch: u32,
    },
    Interrupted {
        batch: u32,
    },
    Finished,
    Unknown {
        event: Value,
        batch: u32,
    },
}

/// Typed control messages, also used by the CLI's JSONL input.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum WsCommand {
    Text { content: String },
    Flush,
    Interrupt,
    Close,
}

struct Command {
    kind: WsCommand,
    ack: oneshot::Sender<Result<(), SpeechError>>,
}

/// Cloneable ordered sender. Controls await server acknowledgement where applicable.
#[derive(Clone)]
pub struct WsSender {
    commands: mpsc::Sender<Command>,
    metadata: ResponseMetadata,
    timeout: Duration,
    max_text_bytes: usize,
}

impl WsSender {
    pub async fn send_text(&self, text: impl Into<String>) -> Result<(), SpeechError> {
        self.send(WsCommand::Text {
            content: text.into(),
        })
        .await
    }
    /// 3.0: flush the current batch. Legacy: finish session, then open the next on the same connection.
    pub async fn flush(&self) -> Result<(), SpeechError> {
        self.send(WsCommand::Flush).await
    }
    /// Legacy resumes in a new session after cancellation. 3.0 interrupt terminates this session;
    /// continuing on the same 3.0 session is not documented, so open a new one.
    pub async fn interrupt(&self) -> Result<(), SpeechError> {
        self.send(WsCommand::Interrupt).await
    }
    pub async fn finish_input(&self) -> Result<(), SpeechError> {
        self.send(WsCommand::Close).await
    }
    pub fn metadata(&self) -> &ResponseMetadata {
        &self.metadata
    }
    pub async fn send(&self, kind: WsCommand) -> Result<(), SpeechError> {
        if let WsCommand::Text { content } = &kind {
            nonempty(content, "incremental text")?;
            if content.len() > self.max_text_bytes || content.chars().count() > 10000 {
                return Err(SpeechError::InvalidRequest(
                    "incremental text exceeds message limit".into(),
                ));
            }
        }
        let (ack, response) = oneshot::channel();
        tokio::time::timeout(self.timeout, async {
            self.commands
                .send(Command { kind, ack })
                .await
                .map_err(|_| {
                    SpeechError::protocol("WebSocket session is closed", &self.metadata)
                })?;
            response.await.map_err(|_| {
                SpeechError::protocol(
                    "WebSocket session closed before command acknowledgement; inspect event error",
                    &self.metadata,
                )
            })?
        })
        .await
        .map_err(|_| {
            SpeechError::protocol(
                "WebSocket command timed out; drain events concurrently",
                &self.metadata,
            )
        })?
    }
}

pub struct WsEvents {
    receiver: mpsc::Receiver<Result<WsEvent, SpeechError>>,
    task: JoinHandle<()>,
    metadata: ResponseMetadata,
}
impl WsEvents {
    pub fn metadata(&self) -> &ResponseMetadata {
        &self.metadata
    }
    pub async fn next_event(&mut self) -> Option<Result<WsEvent, SpeechError>> {
        self.receiver.recv().await
    }
}
impl Stream for WsEvents {
    type Item = Result<WsEvent, SpeechError>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.receiver.poll_recv(cx)
    }
}
impl Drop for WsEvents {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub struct WsSession {
    sender: WsSender,
    events: WsEvents,
}
impl WsSession {
    pub fn sender(&self) -> WsSender {
        self.sender.clone()
    }
    pub fn metadata(&self) -> &ResponseMetadata {
        self.events.metadata()
    }
    pub async fn next_event(&mut self) -> Option<Result<WsEvent, SpeechError>> {
        self.events.next_event().await
    }
    pub fn split(self) -> (WsSender, WsEvents) {
        (self.sender, self.events)
    }
}

impl TtsClient {
    /// Opens a bidirectional WebSocket and waits for readiness. Drain events concurrently
    /// with sends; bounded channels provide backpressure. Dropping events closes the task.
    pub async fn open_session(&self, request: WsRequest) -> Result<WsSession, SpeechError> {
        driver::open(self, request).await
    }
}
