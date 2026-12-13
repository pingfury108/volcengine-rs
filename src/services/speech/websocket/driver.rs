use super::super::{Alignment, ResponseMetadata, SpeechError, TtsClient, TtsModel};
use super::{codec::*, Command, WsCommand, WsEvent, WsEvents, WsRequest, WsSender, WsSession};
use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{collections::HashMap, time::Duration};
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot},
    time::{timeout, Instant},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{client::IntoClientRequest, protocol::WebSocketConfig, Message},
    MaybeTlsStream, WebSocketStream,
};
use uuid::Uuid;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const QUEUE: usize = 32;
const CLOSED: &str = "TTS_STREAM_FINAL_REASON_CLOSED";
const FLUSHED: &str = "TTS_STREAM_FINAL_REASON_FLUSHED";

fn ws_error(
    source: tokio_tungstenite::tungstenite::Error,
    metadata: &ResponseMetadata,
) -> SpeechError {
    if let tokio_tungstenite::tungstenite::Error::Http(response) = &source {
        let mut metadata = metadata.clone();
        metadata.log_id = response
            .headers()
            .get("X-Tt-Logid")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let value = response
            .body()
            .as_ref()
            .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
            .unwrap_or_else(|| json!({"message":"non-JSON WebSocket handshake error"}));
        return SpeechError::api(response.status().as_u16(), &value, &metadata);
    }
    SpeechError::WebSocket {
        source: Box::new(source),
        metadata: metadata.clone(),
    }
}

pub(super) async fn open(client: &TtsClient, request: WsRequest) -> Result<WsSession, SpeechError> {
    let body = request.body()?;
    let legacy = request.model() != TtsModel::Tts3;
    let transport = &client.transport;
    if body.to_string().len() > transport.config.max_event_bytes {
        return Err(SpeechError::InvalidRequest(
            "WebSocket initialization exceeds max_event_bytes".into(),
        ));
    }
    let mut url = if let WsRequest::Tts3 { voice, .. } = &request {
        let mut url = transport.synthesis_url(voice)?;
        url.path_segments_mut()
            .unwrap()
            .pop()
            .push("streaming-input");
        url
    } else {
        transport
            .legacy_base
            .join("/api/v3/tts/bidirection")
            .map_err(|e| SpeechError::InvalidRequest(e.to_string()))?
    };
    url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
        .map_err(|_| SpeechError::InvalidRequest("invalid WebSocket URL".into()))?;
    let mut metadata = ResponseMetadata {
        request_id: Uuid::new_v4().to_string(),
        log_id: None,
    };
    let mut handshake = url
        .as_str()
        .into_client_request()
        .map_err(|e| ws_error(e, &metadata))?;
    handshake
        .headers_mut()
        .insert("X-Api-Key", transport.api_key.clone());
    let id_header = if legacy {
        "X-Api-Connect-Id"
    } else {
        "X-Request-Id"
    };
    handshake
        .headers_mut()
        .insert(id_header, metadata.request_id.parse().unwrap());
    if let Some(resource) = request.template().resource_id() {
        handshake
            .headers_mut()
            .insert("X-Api-Resource-Id", resource.parse().unwrap());
    }
    if request.template().resource_id().is_some() {
        let usage = match &request {
            WsRequest::Tts1 { options, .. }
            | WsRequest::Tts2 { options, .. }
            | WsRequest::Icl2 { options, .. } => options.return_usage,
            _ => false,
        };
        if usage {
            handshake.headers_mut().insert(
                "X-Control-Require-Usage-Tokens-Return",
                "*".parse().unwrap(),
            );
        }
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(transport.config.max_event_bytes.saturating_add(4096)))
        .max_frame_size(Some(transport.config.max_event_bytes.saturating_add(4096)));
    let (socket, response) = timeout(
        transport.config.connect_timeout,
        connect_async_with_config(handshake, Some(config), false),
    )
    .await
    .map_err(|_| SpeechError::protocol("WebSocket connection timed out", &metadata))?
    .map_err(|e| ws_error(e, &metadata))?;
    metadata.log_id = response
        .headers()
        .get("X-Tt-Logid")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut driver = Driver {
        socket,
        legacy,
        body,
        metadata: metadata.clone(),
        timeout: transport.config.request_timeout,
        limit: transport.config.max_event_bytes,
        max_audio: transport.config.max_audio_bytes,
        audio_bytes: 0,
        session_id: Uuid::new_v4().to_string(),
        batch: 0,
        batches: HashMap::new(),
        pending: None,
        finishing: false,
        closing: false,
        has_text: false,
    };
    let session_id = timeout(driver.timeout, driver.initialize())
        .await
        .map_err(|_| SpeechError::protocol("WebSocket initialization timed out", &metadata))??;
    let (commands_tx, commands_rx) = mpsc::channel(QUEUE);
    let (events_tx, events_rx) = mpsc::channel(QUEUE);
    events_tx
        .send(Ok(WsEvent::Ready {
            session_id,
            batch: 0,
        }))
        .await
        .unwrap();
    let task_metadata = metadata.clone();
    let duration = driver.timeout;
    let task = tokio::spawn(async move {
        if let Err(error) = driver.run(commands_rx, &events_tx).await {
            let _ = timeout(duration, events_tx.send(Err(error))).await;
        }
    });
    Ok(WsSession {
        sender: WsSender {
            commands: commands_tx,
            metadata: task_metadata,
            timeout: duration,
            max_text_bytes: transport.config.max_event_bytes.saturating_sub(4096),
        },
        events: WsEvents {
            receiver: events_rx,
            task,
            metadata,
        },
    })
}

struct Pending {
    kind: WsCommand,
    ack: oneshot::Sender<Result<(), SpeechError>>,
    restarting: bool,
}
struct Driver {
    socket: Socket,
    legacy: bool,
    body: Value,
    metadata: ResponseMetadata,
    timeout: Duration,
    limit: usize,
    max_audio: usize,
    audio_bytes: usize,
    session_id: String,
    batch: u32,
    batches: HashMap<String, u32>,
    pending: Option<Pending>,
    finishing: bool,
    closing: bool,
    has_text: bool,
}
impl Driver {
    async fn write(&mut self, message: Message) -> Result<(), SpeechError> {
        timeout(self.timeout, self.socket.send(message))
            .await
            .map_err(|_| SpeechError::protocol("WebSocket write timed out", &self.metadata))?
            .map_err(|e| ws_error(e, &self.metadata))
    }
    async fn send_legacy(&mut self, event: i32, body: Value) -> Result<(), SpeechError> {
        let session = if event >= 100 {
            Some(self.session_id.as_str())
        } else {
            None
        };
        self.write(Message::Binary(encode(event, session, &body).into()))
            .await
    }
    async fn start_legacy_session(&mut self) -> Result<(), SpeechError> {
        if self.batches.len() >= 1024 {
            return Err(SpeechError::protocol(
                "WebSocket exceeds 1024 batches; open a new connection",
                &self.metadata,
            ));
        }
        self.batches.insert(self.session_id.clone(), self.batch);
        let mut body = self.body.clone();
        body["event"] = json!(START_SESSION);
        self.send_legacy(START_SESSION, body).await
    }
    async fn read_message(&mut self) -> Result<Message, SpeechError> {
        loop {
            let message = self
                .socket
                .next()
                .await
                .ok_or_else(|| {
                    SpeechError::protocol("WebSocket ended before completion", &self.metadata)
                })?
                .map_err(|e| ws_error(e, &self.metadata))?;
            match message {
                Message::Ping(data) => self.write(Message::Pong(data)).await?,
                Message::Pong(_) => {}
                Message::Close(_) => {
                    return Err(SpeechError::protocol(
                        "WebSocket closed before completion",
                        &self.metadata,
                    ))
                }
                message => return Ok(message),
            }
        }
    }
    fn binary(&self, message: Message) -> Result<Frame, SpeechError> {
        match message {
            Message::Binary(bytes) => {
                let frame = decode(&bytes, self.limit, &self.metadata)?;
                if let Some(code) = frame.error_code {
                    let mut value = if frame.serialization == 1 {
                        frame.json(&self.metadata)?
                    } else {
                        json!({"message":String::from_utf8_lossy(&frame.payload)})
                    };
                    if !value.is_object() {
                        value = json!({"message": value.as_str().unwrap_or("invalid binary error payload")});
                    }
                    value["code"] = json!(code);
                    return Err(SpeechError::api(200, &value, &self.metadata));
                }
                Ok(frame)
            }
            Message::Text(text) => {
                let value = self.json(&text)?;
                Err(SpeechError::api(200, &value, &self.metadata))
            }
            _ => Err(SpeechError::protocol(
                "expected binary speech response",
                &self.metadata,
            )),
        }
    }
    fn json(&self, text: &str) -> Result<Value, SpeechError> {
        if text.len() > self.limit {
            return Err(SpeechError::protocol(
                "WebSocket JSON event exceeds limit",
                &self.metadata,
            ));
        }
        serde_json::from_str(text).map_err(|e| {
            SpeechError::protocol(format!("invalid WebSocket JSON: {e}"), &self.metadata)
        })
    }
    async fn initialize(&mut self) -> Result<String, SpeechError> {
        if self.legacy {
            self.send_legacy(START_CONNECTION, json!({})).await?;
            let message = self.read_message().await?;
            let frame = self.binary(message)?;
            if frame.event != Some(CONNECTION_STARTED) {
                return self.frame_failure(&frame, "expected ConnectionStarted");
            }
            self.start_legacy_session().await?;
            let message = self.read_message().await?;
            let frame = self.binary(message)?;
            if frame.event != Some(SESSION_STARTED) || frame.id.as_deref() != Some(&self.session_id)
            {
                return self.frame_failure(&frame, "expected matching SessionStarted");
            }
            Ok(self.session_id.clone())
        } else {
            self.write(Message::Text(self.body.to_string().into()))
                .await?;
            let message = self.read_message().await?;
            let Message::Text(text) = message else {
                return Err(SpeechError::protocol(
                    "expected TTS 3.0 ready JSON",
                    &self.metadata,
                ));
            };
            let value = self.json(&text)?;
            if value["event"] == "error" {
                return Err(SpeechError::api(200, &value, &self.metadata));
            }
            if value["event"] != "ready" {
                return Err(SpeechError::protocol(
                    "expected TTS 3.0 ready",
                    &self.metadata,
                ));
            }
            let id = value["session_id"]
                .as_str()
                .ok_or_else(|| {
                    SpeechError::protocol("ready is missing session_id", &self.metadata)
                })?
                .to_owned();
            self.session_id = id.clone();
            Ok(id)
        }
    }
    fn frame_failure<T>(&self, frame: &Frame, message: &str) -> Result<T, SpeechError> {
        if [Some(CONNECTION_FAILED), Some(SESSION_FAILED)].contains(&frame.event) {
            let mut value = frame.json(&self.metadata)?;
            if let Some(code) = value.get("status_code").cloned() {
                value["code"] = code;
            }
            Err(SpeechError::api(200, &value, &self.metadata))
        } else {
            Err(SpeechError::protocol(message, &self.metadata))
        }
    }
    async fn emit(
        &self,
        events: &mpsc::Sender<Result<WsEvent, SpeechError>>,
        event: WsEvent,
    ) -> Result<(), SpeechError> {
        timeout(self.timeout, events.send(Ok(event)))
            .await
            .map_err(|_| SpeechError::protocol("WebSocket event consumer stalled", &self.metadata))?
            .map_err(|_| SpeechError::protocol("WebSocket event consumer dropped", &self.metadata))
    }
    async fn run(
        &mut self,
        mut commands: mpsc::Receiver<Command>,
        events: &mpsc::Sender<Result<WsEvent, SpeechError>>,
    ) -> Result<(), SpeechError> {
        let mut deadline = Instant::now() + self.timeout;
        loop {
            tokio::select! {
                _=tokio::time::sleep_until(deadline)=>return Err(SpeechError::protocol("WebSocket idle/control timeout",&self.metadata)),
                command=commands.recv(), if !self.finishing && self.pending.is_none()=>{
                    let Some(command)=command else {return Ok(());};
                    let terminal=self.command(command,events).await?;
                    deadline=Instant::now()+self.timeout;
                    if terminal {return Ok(());}
                }
                message=self.socket.next()=>{
                    let message=message.ok_or_else(||SpeechError::protocol("WebSocket ended before completion",&self.metadata))?.map_err(|e|ws_error(e,&self.metadata))?;
                    match message {
                        Message::Ping(data)=>{self.write(Message::Pong(data)).await?;continue;}
                        Message::Pong(_)=>continue,
                        Message::Close(_)=>return Err(SpeechError::protocol("WebSocket closed before completion",&self.metadata)),
                        _=>{},
                    }
                    let done=if self.legacy {self.legacy_event(message,events).await?} else {self.seed3_event(message,events).await?};
                    if done {let _=self.socket.close(None).await;return Ok(());}
                    if self.pending.is_none() {deadline=Instant::now()+self.timeout;}
                }
            }
        }
    }
    async fn command(
        &mut self,
        command: Command,
        events: &mpsc::Sender<Result<WsEvent, SpeechError>>,
    ) -> Result<bool, SpeechError> {
        let Command { kind, ack } = command;
        if matches!(kind, WsCommand::Flush) && !self.has_text {
            let _ = ack.send(Err(SpeechError::InvalidRequest(
                "cannot flush an empty batch".into(),
            )));
            return Ok(false);
        }
        match &kind {
            WsCommand::Text { content } => {
                if self.legacy {
                    let mut body = self.body.clone();
                    body["event"] = json!(TASK_REQUEST);
                    body["req_params"]["text"] = json!(content);
                    self.send_legacy(TASK_REQUEST, body).await?;
                } else {
                    self.write(Message::Text(
                        json!({"event":"text","content":content}).to_string().into(),
                    ))
                    .await?;
                }
                self.has_text = true;
                let _ = ack.send(Ok(()));
            }
            WsCommand::Flush => {
                if self.legacy {
                    self.send_legacy(FINISH_SESSION, json!({})).await?;
                } else {
                    self.write(Message::Text(json!({"event":"flush"}).to_string().into()))
                        .await?;
                }
                self.pending = Some(Pending {
                    kind,
                    ack,
                    restarting: false,
                });
            }
            WsCommand::Close => {
                self.finishing = true;
                if self.legacy {
                    if self.has_text {
                        self.send_legacy(FINISH_SESSION, json!({})).await?;
                    } else {
                        self.closing = true;
                        self.send_legacy(FINISH_CONNECTION, json!({})).await?;
                    }
                } else {
                    self.write(Message::Text(json!({"event":"close"}).to_string().into()))
                        .await?;
                }
                let _ = ack.send(Ok(()));
            }
            WsCommand::Interrupt => {
                if self.legacy {
                    self.send_legacy(CANCEL_SESSION, json!({})).await?;
                    self.pending = Some(Pending {
                        kind,
                        ack,
                        restarting: false,
                    });
                } else {
                    self.write(Message::Text(
                        json!({"event":"interrupt"}).to_string().into(),
                    ))
                    .await?;
                    self.emit(events, WsEvent::Interrupted { batch: self.batch })
                        .await?;
                    // The official 3.0 docs do not define post-interrupt recovery.
                    let _ = timeout(self.timeout, self.socket.close(None)).await;
                    self.emit(events, WsEvent::Finished).await?;
                    let _ = ack.send(Ok(()));
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    async fn audio(
        &mut self,
        data: Bytes,
        batch: u32,
        events: &mpsc::Sender<Result<WsEvent, SpeechError>>,
    ) -> Result<(), SpeechError> {
        self.audio_bytes = self
            .audio_bytes
            .checked_add(data.len())
            .filter(|size| *size <= self.max_audio)
            .ok_or_else(|| {
                SpeechError::protocol(
                    "WebSocket audio exceeds configured max_audio_bytes",
                    &self.metadata,
                )
            })?;
        self.emit(events, WsEvent::Audio { data, batch }).await
    }
    async fn legacy_event(
        &mut self,
        message: Message,
        events: &mpsc::Sender<Result<WsEvent, SpeechError>>,
    ) -> Result<bool, SpeechError> {
        let frame = self.binary(message)?;
        if [Some(CONNECTION_FAILED), Some(SESSION_FAILED)].contains(&frame.event) {
            return self.frame_failure(&frame, "session failed");
        }
        if frame.event == Some(CONNECTION_FINISHED) {
            if !self.closing {
                return Err(SpeechError::protocol(
                    "unexpected ConnectionFinished",
                    &self.metadata,
                ));
            }
            self.emit(events, WsEvent::Finished).await?;
            return Ok(true);
        }
        let batch = frame
            .id
            .as_ref()
            .and_then(|id| self.batches.get(id))
            .copied()
            .ok_or_else(|| {
                SpeechError::protocol("response has an unknown session ID", &self.metadata)
            })?;
        match frame.event {
            Some(AUDIO) if frame.message_type == 11 => {
                self.audio(Bytes::from(frame.payload), batch, events)
                    .await?
            }
            Some(SESSION_STARTED) => {
                if batch != self.batch || !self.pending.as_ref().is_some_and(|p| p.restarting) {
                    return Err(SpeechError::protocol(
                        "unexpected SessionStarted",
                        &self.metadata,
                    ));
                }
                self.emit(
                    events,
                    WsEvent::Ready {
                        session_id: self.session_id.clone(),
                        batch,
                    },
                )
                .await?;
                if let Some(pending) = self.pending.take() {
                    let _ = pending.ack.send(Ok(()));
                }
            }
            Some(SESSION_FINISHED) | Some(SESSION_CANCELED) => {
                if batch != self.batch {
                    return Err(SpeechError::protocol(
                        "duplicate session completion",
                        &self.metadata,
                    ));
                }
                let value = frame.json(&self.metadata)?;
                if let Some(code) = value.get("status_code").and_then(Value::as_i64) {
                    if ![0, 20000000].contains(&code) {
                        let mut value = value;
                        value["code"] = json!(code);
                        return Err(SpeechError::api(200, &value, &self.metadata));
                    }
                }
                if let Some(usage) = value.get("usage") {
                    self.emit(
                        events,
                        WsEvent::Usage {
                            usage: usage.clone(),
                            batch,
                        },
                    )
                    .await?;
                }
                let canceled = frame.event == Some(SESSION_CANCELED);
                if self.finishing {
                    if canceled {
                        return Err(SpeechError::protocol(
                            "unexpected cancellation while finishing",
                            &self.metadata,
                        ));
                    }
                    self.emit(events, WsEvent::BatchFinished { batch }).await?;
                    self.closing = true;
                    self.send_legacy(FINISH_CONNECTION, json!({})).await?;
                } else {
                    let pending = self.pending.as_ref().ok_or_else(|| {
                        SpeechError::protocol("unsolicited session completion", &self.metadata)
                    })?;
                    if pending.restarting
                        || canceled != matches!(pending.kind, WsCommand::Interrupt)
                    {
                        return Err(SpeechError::protocol(
                            "unexpected session control acknowledgement",
                            &self.metadata,
                        ));
                    }
                    self.emit(
                        events,
                        if canceled {
                            WsEvent::Interrupted { batch }
                        } else {
                            WsEvent::BatchFinished { batch }
                        },
                    )
                    .await?;
                    self.batch += 1;
                    self.has_text = false;
                    self.session_id = Uuid::new_v4().to_string();
                    self.pending.as_mut().unwrap().restarting = true;
                    self.start_legacy_session().await?;
                }
            }
            _ => {
                let value = frame.json(&self.metadata)?;
                let sentence = value
                    .get("sentence")
                    .or_else(|| value.get("res_params"))
                    .unwrap_or(&value);
                if sentence.get("words").is_some() || sentence.get("phonemes").is_some() {
                    let alignment: Alignment =
                        serde_json::from_value(sentence.clone()).map_err(|e| {
                            SpeechError::protocol(
                                format!("invalid WebSocket alignment: {e}"),
                                &self.metadata,
                            )
                        })?;
                    self.emit(
                        events,
                        WsEvent::Alignment {
                            alignment,
                            batch: Some(batch),
                        },
                    )
                    .await?;
                } else {
                    self.emit(
                        events,
                        WsEvent::Unknown {
                            event: json!({"event":frame.event,"payload":value}),
                            batch,
                        },
                    )
                    .await?;
                }
            }
        }
        Ok(false)
    }
    async fn seed3_event(
        &mut self,
        message: Message,
        events: &mpsc::Sender<Result<WsEvent, SpeechError>>,
    ) -> Result<bool, SpeechError> {
        let Message::Text(text) = message else {
            return Err(SpeechError::protocol(
                "expected TTS 3.0 JSON text message",
                &self.metadata,
            ));
        };
        let value = self.json(&text)?;
        let batch = self.batch;
        match value.get("event").and_then(Value::as_str) {
            Some("audio") => {
                let audio = value["audio"]
                    .as_str()
                    .ok_or_else(|| SpeechError::protocol("missing base64 audio", &self.metadata))?;
                let audio = STANDARD.decode(audio).map_err(|e| {
                    SpeechError::protocol(format!("invalid base64 audio: {e}"), &self.metadata)
                })?;
                self.audio(Bytes::from(audio), batch, events).await?;
            }
            Some("alignment") => {
                let mut value = value;
                value.as_object_mut().unwrap().remove("event");
                let alignment = serde_json::from_value(value).map_err(|e| {
                    SpeechError::protocol(format!("invalid alignment: {e}"), &self.metadata)
                })?;
                self.emit(
                    events,
                    WsEvent::Alignment {
                        alignment,
                        batch: None,
                    },
                )
                .await?;
            }
            Some("error") => return Err(SpeechError::api(200, &value, &self.metadata)),
            Some("final") => {
                if value["is_final"] != true {
                    return Err(SpeechError::protocol(
                        "final event must have is_final=true",
                        &self.metadata,
                    ));
                }
                match value["reason"].as_str() {
                    Some(FLUSHED) => {
                        if self.finishing
                            || !self
                                .pending
                                .as_ref()
                                .is_some_and(|p| matches!(p.kind, WsCommand::Flush))
                        {
                            return Err(SpeechError::protocol(
                                "unexpected flushed final",
                                &self.metadata,
                            ));
                        }
                        self.emit(events, WsEvent::BatchFinished { batch }).await?;
                        self.batch += 1;
                        self.has_text = false;
                        if let Some(pending) = self.pending.take() {
                            let _ = pending.ack.send(Ok(()));
                        }
                    }
                    Some(CLOSED) => {
                        if !self.finishing {
                            return Err(SpeechError::protocol(
                                "unexpected closed final before finish_input",
                                &self.metadata,
                            ));
                        }
                        if self.has_text {
                            self.emit(events, WsEvent::BatchFinished { batch }).await?;
                        }
                        self.emit(events, WsEvent::Finished).await?;
                        return Ok(true);
                    }
                    _ => {
                        return Err(SpeechError::protocol(
                            "unknown final reason",
                            &self.metadata,
                        ))
                    }
                }
            }
            Some(_) => {
                self.emit(
                    events,
                    WsEvent::Unknown {
                        event: value,
                        batch,
                    },
                )
                .await?
            }
            None => {
                return Err(SpeechError::protocol(
                    "JSON event is missing type",
                    &self.metadata,
                ))
            }
        }
        Ok(false)
    }
}
