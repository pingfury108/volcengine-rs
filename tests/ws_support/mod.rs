use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        handshake::server::{Request, Response},
        Message,
    },
};

#[derive(Clone, Copy)]
pub enum Mode {
    Normal,
    CloseEarly,
    Error,
    Malformed,
    WrongSession,
    Stalled,
    LargeAudio,
}

#[derive(Default, Clone, Debug)]
pub struct Record {
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub messages: Vec<Value>,
}

pub struct Server {
    pub url: String,
    record: Arc<Mutex<Record>>,
    task: Option<JoinHandle<()>>,
}
impl Server {
    #[allow(clippy::result_large_err)] // The handshake callback's error type is defined by tungstenite.
    pub async fn start(legacy: bool, mode: Mode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let record = Arc::new(Mutex::new(Record::default()));
        let capture = record.clone();
        let task = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let capture_headers = capture.clone();
            let mut ws =
                accept_hdr_async(socket, move |request: &Request, mut response: Response| {
                    let mut record = capture_headers.lock().unwrap();
                    record.path = request.uri().path().into();
                    for (name, value) in request.headers() {
                        record
                            .headers
                            .insert(name.to_string(), value.to_str().unwrap_or("").into());
                    }
                    response
                        .headers_mut()
                        .insert("X-Tt-Logid", "ws-local-log".parse().unwrap());
                    Ok(response)
                })
                .await
                .unwrap();
            let mut session = String::new();
            while let Some(Ok(message)) = ws.next().await {
                if matches!(message, Message::Close(_)) {
                    break;
                }
                if matches!(message, Message::Pong(_)) {
                    continue;
                }
                let (event, value) = if legacy {
                    let Message::Binary(bytes) = message else {
                        continue;
                    };
                    let (event, id, value) = parse_client(&bytes);
                    if let Some(id) = id {
                        session = id;
                    }
                    (
                        event.to_string(),
                        json!({"event":event,"session":session,"payload":value}),
                    )
                } else {
                    let Message::Text(text) = message else {
                        continue;
                    };
                    let value: Value = serde_json::from_str(&text).unwrap();
                    (value["event"].as_str().unwrap().into(), value)
                };
                capture.lock().unwrap().messages.push(value);
                let response = if legacy {
                    match event.as_str() {
                        "1" => Some(frame(50, "connection", &json!({}), false)),
                        "100" => Some(frame(150, &session, &json!({}), false)),
                        "200" => match mode {
                            Mode::CloseEarly => {
                                let _ = ws.close(None).await;
                                break;
                            }
                            Mode::Error => Some(error_frame()),
                            Mode::Malformed => Some(Message::Binary(vec![0x11, 0x94].into())),
                            Mode::WrongSession => Some(audio_frame("wrong-session", b"abc")),
                            Mode::Stalled => {
                                tokio::time::sleep(Duration::from_secs(2)).await;
                                None
                            }
                            Mode::LargeAudio => Some(audio_frame(&session, &vec![0; 8192])),
                            Mode::Normal => Some(audio_frame(&session, b"abc")),
                        },
                        "102" => {
                            let _=ws.send(frame(351,&session,&json!({"text":"你好","words":[{"word":"你","startTime":0.1,"endTime":0.2}]}),true)).await;
                            Some(frame(
                                152,
                                &session,
                                &json!({"status_code":20000000,"usage":{"text_words":2}}),
                                false,
                            ))
                        }
                        "101" => Some(frame(
                            151,
                            &session,
                            &json!({"status_code":20000000}),
                            false,
                        )),
                        "2" => Some(frame(52, "connection", &json!({}), false)),
                        _ => None,
                    }
                } else {
                    match event.as_str() {
                        "init" => Some(text(json!({"event":"ready","session_id":"seed-session"}))),
                        "text" => match mode {
                            Mode::CloseEarly => {
                                let _ = ws.close(None).await;
                                break;
                            }
                            Mode::Error => Some(text(
                                json!({"event":"error","error":{"code":"bad_text","message":"failed"}}),
                            )),
                            Mode::Malformed => Some(Message::Text("{invalid".into())),
                            Mode::Stalled => {
                                tokio::time::sleep(Duration::from_secs(2)).await;
                                None
                            }
                            Mode::LargeAudio => Some(text(
                                json!({"event":"audio","audio":base64::Engine::encode(&base64::engine::general_purpose::STANDARD,vec![0;8192])}),
                            )),
                            _ => Some(text(json!({"event":"audio","audio":"YWJj"}))),
                        },
                        "flush" => {
                            if ws.send(text(json!({"event":"final","is_final":true,"reason":"TTS_STREAM_FINAL_REASON_FLUSHED"}))).await.is_err(){break;}
                            // This alignment intentionally arrives after the batch completion.
                            Some(text(
                                json!({"event":"alignment","text":"你好","words":[{"word":"你","startTime":0.1,"endTime":0.2}]}),
                            ))
                        }
                        "close" => Some(text(
                            json!({"event":"final","is_final":true,"reason":"TTS_STREAM_FINAL_REASON_CLOSED"}),
                        )),
                        "interrupt" => None,
                        _ => None,
                    }
                };
                if let Some(response) = response {
                    if ws.send(response).await.is_err() {
                        break;
                    }
                }
                if event == "1" || event == "init" {
                    let _ = ws.send(Message::Ping(vec![1, 2].into())).await;
                }
            }
        });
        Self {
            url,
            record,
            task: Some(task),
        }
    }
    pub fn record(&self) -> Record {
        self.record.lock().unwrap().clone()
    }
    pub async fn finish(mut self) {
        tokio::time::timeout(Duration::from_secs(3), self.task.take().unwrap())
            .await
            .unwrap()
            .unwrap();
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

fn text(value: Value) -> Message {
    Message::Text(value.to_string().into())
}
fn frame(event: i32, id: &str, value: &Value, gzip: bool) -> Message {
    use std::io::Write;
    let mut payload = value.to_string().into_bytes();
    if gzip {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&payload).unwrap();
        payload = encoder.finish().unwrap();
    }
    let mut bytes = vec![0x11, 0x94, if gzip { 0x11 } else { 0x10 }, 0];
    bytes.extend(event.to_be_bytes());
    bytes.extend((id.len() as u32).to_be_bytes());
    bytes.extend(id.as_bytes());
    bytes.extend((payload.len() as u32).to_be_bytes());
    bytes.extend(payload);
    Message::Binary(bytes.into())
}
fn audio_frame(id: &str, payload: &[u8]) -> Message {
    let mut bytes = vec![0x11, 0xb4, 0, 0];
    bytes.extend(352i32.to_be_bytes());
    bytes.extend((id.len() as u32).to_be_bytes());
    bytes.extend(id.as_bytes());
    bytes.extend((payload.len() as u32).to_be_bytes());
    bytes.extend(payload);
    Message::Binary(bytes.into())
}
fn error_frame() -> Message {
    let payload = br#"{"message":"permission denied"}"#;
    let mut bytes = vec![0x11, 0xf0, 0x10, 0];
    bytes.extend(45000030u32.to_be_bytes());
    bytes.extend((payload.len() as u32).to_be_bytes());
    bytes.extend(payload);
    Message::Binary(bytes.into())
}
fn parse_client(bytes: &[u8]) -> (i32, Option<String>, Value) {
    let event = i32::from_be_bytes(bytes[4..8].try_into().unwrap());
    let mut offset = 8;
    let mut field = || {
        let length = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        offset += 4;
        let data = &bytes[offset..offset + length];
        offset += length;
        data
    };
    let id = if event >= 100 {
        Some(String::from_utf8(field().to_vec()).unwrap())
    } else {
        None
    };
    let value = serde_json::from_slice(field()).unwrap();
    (event, id, value)
}
