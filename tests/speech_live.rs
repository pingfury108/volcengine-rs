//! Opt-in, billable smoke tests. Never run as part of the default test suite.

use volcengine_rs::services::speech::{
    LegacyTtsRequest, SpeechError, Tts3Request, TtsClient, TtsModel, TtsRequest, WsEvent, WsRequest,
};

#[tokio::test]
#[ignore = "Requires an authorized API key and incurs small WebSocket synthesis charges"]
async fn sdk_websocket_models_and_batches() {
    let mut cases = vec![
        (TtsModel::Tts2, "zh_female_vv_uranus_bigtts".to_owned()),
        (
            TtsModel::Tts3,
            "multi_female_tuanzi_v3_uranus_bigtts".to_owned(),
        ),
    ];
    if let Ok(voice) = std::env::var("VOLC_SPEAKER_ID") {
        cases.push((TtsModel::Icl2, voice));
    }
    for (model, voice) in cases {
        let (sender, mut events) = client()
            .open_session(WsRequest::new(model, voice))
            .await
            .unwrap()
            .split();
        let send = async move {
            sender.send_text("你好。").await?;
            sender.flush().await?;
            sender.send_text("欢迎。").await?;
            sender.finish_input().await?;
            Ok::<(), SpeechError>(())
        };
        let receive = async move {
            let mut audio = std::collections::BTreeMap::<u32, Vec<u8>>::new();
            let mut finished = false;
            while let Some(event) = events.next_event().await {
                match event? {
                    WsEvent::Audio { data, batch } => {
                        audio.entry(batch).or_default().extend_from_slice(&data)
                    }
                    WsEvent::Finished => finished = true,
                    _ => {}
                }
            }
            assert!(finished);
            Ok::<_, SpeechError>(audio)
        };
        let (_, audio) = tokio::try_join!(send, receive).unwrap();
        assert_eq!(audio.len(), 2);
        std::fs::create_dir_all("target/live-smoke").unwrap();
        for (batch, bytes) in audio {
            assert!(!bytes.is_empty());
            std::fs::write(
                format!("target/live-smoke/sdk-ws-{model}-{batch}.mp3"),
                bytes,
            )
            .unwrap();
        }
    }
}

fn client() -> TtsClient {
    let key = std::env::var("VOLC_SPEECH_API_KEY")
        .expect("set VOLC_SPEECH_API_KEY to an authorized Speech API key");
    TtsClient::new(key).unwrap()
}

#[tokio::test]
#[ignore = "Requires an authorized API key and incurs a small synthesis charge"]
async fn sdk_tts3_audio_and_alignment() {
    let mut request = Tts3Request::new("multi_female_tuanzi_v3_uranus_bigtts", "你好。");
    request.options.enable_subtitle = Some(true);
    let result = client()
        .synthesize(TtsRequest::Tts3(request))
        .await
        .unwrap();
    assert!(!result.audio.is_empty());
    assert!(!result.alignments.is_empty());
    assert!(result.session_id.is_some());
    assert!(result.metadata.log_id.is_some());
    std::fs::create_dir_all("target/live-smoke").unwrap();
    std::fs::write("target/live-smoke/sdk-tts-3.0.mp3", &result.audio).unwrap();
    eprintln!(
        "SDK TTS 3.0: {} bytes ({})",
        result.audio.len(),
        result.metadata
    );
}

#[tokio::test]
#[ignore = "Requires an authorized API key and incurs a small synthesis charge"]
async fn sdk_tts2_audio_and_usage() {
    let mut request = LegacyTtsRequest::new("zh_female_vv_uranus_bigtts", "你好。");
    request.options.return_usage = true;
    let result = client()
        .synthesize(TtsRequest::Tts2(request))
        .await
        .unwrap();
    assert!(!result.audio.is_empty());
    assert!(result
        .usage
        .as_ref()
        .and_then(|usage| usage["text_words"].as_u64())
        .is_some_and(|words| words > 0));
    assert!(result.metadata.log_id.is_some());
    std::fs::create_dir_all("target/live-smoke").unwrap();
    std::fs::write("target/live-smoke/sdk-tts-2.0.mp3", &result.audio).unwrap();
    eprintln!(
        "SDK TTS 2.0: {} bytes ({})",
        result.audio.len(),
        result.metadata
    );
}
