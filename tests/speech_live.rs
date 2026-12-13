//! Opt-in, billable smoke tests. Never run as part of the default test suite.

use volcengine_rs::services::speech::{LegacyTtsRequest, Tts3Request, TtsClient, TtsRequest};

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
