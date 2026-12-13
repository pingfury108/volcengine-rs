mod ws_support;
use std::time::Duration;
use volcengine_rs::services::speech::{
    ApiCode, SpeechConfig, SpeechError, TtsClient, TtsModel, WsEvent, WsRequest,
};
use ws_support::{Mode, Server};

fn client(server: &Server) -> TtsClient {
    TtsClient::with_config(
        "ws-test-key",
        SpeechConfig {
            legacy_endpoint: server.url.clone(),
            tts3_endpoint: server.url.clone(),
            ..Default::default()
        },
    )
    .unwrap()
}

#[tokio::test]
async fn all_versions_support_incremental_text_batches_and_completion() {
    for model in [
        TtsModel::Tts1,
        TtsModel::Tts2,
        TtsModel::Icl2,
        TtsModel::Tts3,
    ] {
        let legacy = model != TtsModel::Tts3;
        let server = Server::start(legacy, Mode::Normal).await;
        let request = WsRequest::new(model, "voice/a");
        let (sender, mut events) = client(&server).open_session(request).await.unwrap().split();
        let send = async {
            sender.send_text("你好。").await.unwrap();
            sender.flush().await.unwrap();
            sender.send_text("第二句。").await.unwrap();
            sender.finish_input().await.unwrap();
        };
        let receive = async {
            let mut audio = Vec::new();
            let mut batches = Vec::new();
            let mut finished = false;
            let mut alignments = 0;
            while let Some(event) = events.next_event().await {
                match event.unwrap() {
                    WsEvent::Audio { data, batch } => {
                        assert_eq!(data.as_ref(), b"abc");
                        audio.push(batch);
                    }
                    WsEvent::Alignment { batch, .. } => {
                        alignments += 1;
                        assert_eq!(batch.is_some(), legacy);
                    }
                    WsEvent::BatchFinished { batch } => batches.push(batch),
                    WsEvent::Finished => finished = true,
                    _ => {}
                }
            }
            assert_eq!(audio, [0, 1]);
            assert_eq!(batches, [0, 1]);
            assert!(finished);
            assert!(alignments > 0);
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(send, receive);
        })
        .await
        .unwrap();
        let record = server.record();
        assert_eq!(record.headers["x-api-key"], "ws-test-key");
        if legacy {
            assert_eq!(record.path, "/api/v3/tts/bidirection");
            assert!(record.headers.contains_key("x-api-connect-id"));
            assert_eq!(
                record.headers["x-api-resource-id"],
                match model {
                    TtsModel::Tts1 => "seed-tts-1.0",
                    TtsModel::Tts2 => "seed-tts-2.0",
                    _ => "seed-icl-2.0",
                }
            );
            let starts: Vec<_> = record
                .messages
                .iter()
                .filter(|message| message["event"] == 100)
                .collect();
            assert_eq!(starts.len(), 2);
            assert_ne!(starts[0]["session"], starts[1]["session"]);
            assert_eq!(
                starts[0]["payload"]["req_params"]["audio_params"]["sample_rate"],
                24000
            );
            assert!(starts[0]["payload"]["req_params"].get("text").is_none());
        } else {
            assert_eq!(
                record.path,
                "/api/v3/text-to-speech/voice%2Fa/streaming-input"
            );
            assert!(record.headers.contains_key("x-request-id"));
            assert!(!record.headers.contains_key("x-api-resource-id"));
            assert_eq!(record.messages[0]["event"], "init");
            assert_eq!(record.messages[0]["output_format"]["sample_rate"], 24000);
            assert!(record.messages[0].get("text").is_none());
        }
        server.finish().await;
    }
}

#[tokio::test]
async fn legacy_interrupt_reopens_but_seed3_interrupt_terminates() {
    for legacy in [true, false] {
        let server = Server::start(legacy, Mode::Normal).await;
        let model = if legacy {
            TtsModel::Icl2
        } else {
            TtsModel::Tts3
        };
        let (sender, mut events) = client(&server)
            .open_session(WsRequest::new(model, "voice"))
            .await
            .unwrap()
            .split();
        let send = async {
            sender.send_text("第一句").await.unwrap();
            sender.interrupt().await.unwrap();
            if legacy {
                sender.send_text("第二句").await.unwrap();
                sender.finish_input().await.unwrap();
            } else {
                assert!(sender.send_text("不允许继续").await.is_err());
            }
        };
        let receive = async {
            let mut interrupted = false;
            let mut finished = false;
            while let Some(event) = events.next_event().await {
                match event.unwrap() {
                    WsEvent::Interrupted { batch } => {
                        assert_eq!(batch, 0);
                        interrupted = true;
                    }
                    WsEvent::Finished => finished = true,
                    _ => {}
                }
            }
            assert!(interrupted && finished);
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(send, receive);
        })
        .await
        .unwrap();
        server.finish().await;
    }
}

#[tokio::test]
async fn protocol_transport_and_business_errors_are_not_success() {
    for legacy in [true, false] {
        for mode in [Mode::CloseEarly, Mode::Error, Mode::Malformed] {
            let server = Server::start(legacy, mode).await;
            let model = if legacy {
                TtsModel::Tts2
            } else {
                TtsModel::Tts3
            };
            let (sender, mut events) = client(&server)
                .open_session(WsRequest::new(model, "voice"))
                .await
                .unwrap()
                .split();
            sender.send_text("hi").await.unwrap();
            let mut failed = false;
            while let Some(event) = events.next_event().await {
                if let Err(error) = event {
                    assert_eq!(
                        error.metadata().unwrap().log_id.as_deref(),
                        Some("ws-local-log")
                    );
                    if matches!(mode, Mode::Error) {
                        match error {
                            SpeechError::Api(error) => assert_eq!(
                                error.code,
                                Some(if legacy {
                                    ApiCode::Number(45000030)
                                } else {
                                    ApiCode::Name("bad_text".into())
                                })
                            ),
                            other => panic!("{other}"),
                        }
                    }
                    failed = true;
                }
            }
            assert!(failed);
            drop(events);
            drop(sender);
            server.finish().await;
        }
    }
}

#[tokio::test]
async fn wrong_session_and_audio_limit_are_rejected() {
    for (legacy, mode) in [
        (true, Mode::WrongSession),
        (true, Mode::LargeAudio),
        (false, Mode::LargeAudio),
    ] {
        let server = Server::start(legacy, mode).await;
        let config = SpeechConfig {
            legacy_endpoint: server.url.clone(),
            tts3_endpoint: server.url.clone(),
            max_audio_bytes: 1024,
            ..Default::default()
        };
        let client = TtsClient::with_config("ws-test-key", config).unwrap();
        let (sender, mut events) = client
            .open_session(WsRequest::new(
                if legacy {
                    TtsModel::Tts2
                } else {
                    TtsModel::Tts3
                },
                "voice",
            ))
            .await
            .unwrap()
            .split();
        sender.send_text("hi").await.unwrap();
        let mut failed = false;
        while let Some(event) = events.next_event().await {
            failed |= event.is_err();
        }
        assert!(failed);
        drop(events);
        server.finish().await;
    }
}

#[tokio::test]
async fn empty_flush_and_closed_sender_are_explicit_errors() {
    let server = Server::start(false, Mode::Normal).await;
    let (sender, events) = client(&server)
        .open_session(WsRequest::new(TtsModel::Tts3, "voice"))
        .await
        .unwrap()
        .split();
    assert!(matches!(
        sender.flush().await.unwrap_err(),
        SpeechError::InvalidRequest(_)
    ));
    assert!(sender.send_text("").await.is_err());
    drop(events);
    assert!(sender.send_text("hi").await.is_err());
    server.finish().await;
}

#[tokio::test]
async fn stalled_session_times_out_without_reconnect() {
    let server = Server::start(false, Mode::Stalled).await;
    let config = SpeechConfig {
        tts3_endpoint: server.url.clone(),
        request_timeout: Duration::from_millis(100),
        ..Default::default()
    };
    let client = TtsClient::with_config("ws-test-key", config).unwrap();
    let (sender, mut events) = client
        .open_session(WsRequest::new(TtsModel::Tts3, "voice"))
        .await
        .unwrap()
        .split();
    sender.send_text("hi").await.unwrap();
    let mut failed = false;
    while let Some(event) = events.next_event().await {
        failed |= event.is_err();
    }
    assert!(failed);
}
