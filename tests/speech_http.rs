mod common;

use common::{MockResponse, MockServer};
use futures_util::StreamExt;
use std::time::Duration;
use volcengine_rs::services::speech::{
    ApiCode, CloneAudio, CloneVersion, LegacyTtsRequest, SpeakerId, SpeechConfig, SpeechError,
    Tts3Request, TtsClient, TtsEvent, TtsRequest, VoiceCloneClient, VoiceCloneRequest,
};

const LEGACY: &str = "{\"code\":0,\"data\":\"YWJj\"}\n{\"code\":20000000,\"data\":null,\"usage\":{\"text_words\":2}}";
const SEED3: &str = "{\"event\":\"ready\",\"session_id\":\"session\"}\n{\"event\":\"audio\",\"audio\":\"YWJj\"}\n{\"event\":\"alignment\",\"text\":\"你好\",\"words\":[{\"word\":\"你\",\"startTime\":0.1}]}\n{\"event\":\"final\",\"is_final\":true,\"reason\":\"TTS_STREAM_FINAL_REASON_CLOSED\"}\n";
const VOICE: &str = "{\"speaker_id\":\"S_1\",\"status\":2,\"available_training_times\":15,\"speaker_status\":[{\"model_type\":5,\"demo_audio\":\"https://example.com/demo\"}]}";

fn config(server: &MockServer) -> SpeechConfig {
    SpeechConfig {
        legacy_endpoint: server.url.clone(),
        tts3_endpoint: server.url.clone(),
        ..Default::default()
    }
}

#[tokio::test]
async fn all_models_use_correct_wire_protocol_and_authentication() {
    for model in 0..4 {
        let server = MockServer::start(vec![MockResponse::ok(if model == 3 {
            SEED3
        } else {
            LEGACY
        })])
        .await;
        let client = TtsClient::with_config("test-key", config(&server)).unwrap();
        let legacy = LegacyTtsRequest::new("voice", "你好");
        let request = match model {
            0 => TtsRequest::Tts1(legacy),
            1 => TtsRequest::Tts2(legacy),
            2 => TtsRequest::Icl2(legacy),
            _ => TtsRequest::Tts3(Tts3Request::new("voice", "你好")),
        };
        let result = client.synthesize(request).await.unwrap();
        assert_eq!(result.audio.as_ref(), b"abc");
        assert_eq!(result.metadata.log_id.as_deref(), Some("local-log-id"));
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.headers["x-api-key"], "test-key");
        assert_eq!(request.headers["content-type"], "application/json");
        assert!(!request.headers.contains_key("authorization"));
        assert!(!request.headers.contains_key("x-api-app-id"));
        if model == 3 {
            assert_eq!(request.path, "/api/v3/text-to-speech/voice/streaming");
            assert_eq!(request.body["text"], "你好");
            assert_eq!(request.body["output_format"]["sample_rate"], 24000);
            assert_eq!(request.body["output_format"]["bit_rate"], 64000);
            assert!(request.body.get("req_params").is_none());
            assert!(!request.headers.contains_key("x-api-resource-id"));
            assert!(!request.headers.contains_key("x-api-request-id"));
            assert!(uuid::Uuid::parse_str(&request.headers["x-request-id"]).is_ok());
            assert_eq!(result.session_id.as_deref(), Some("session"));
            assert_eq!(result.alignments[0].words[0]["startTime"], 0.1);
        } else {
            assert_eq!(request.path, "/api/v3/tts/unidirectional");
            assert_eq!(request.body["req_params"]["text"], "你好");
            assert_eq!(
                request.body["req_params"]["audio_params"]["sample_rate"],
                24000
            );
            assert_eq!(
                request.body["req_params"]["audio_params"]["bit_rate"],
                64000
            );
            assert_eq!(
                request.headers["x-api-resource-id"],
                ["seed-tts-1.0", "seed-tts-2.0", "seed-icl-2.0"][model]
            );
            assert!(uuid::Uuid::parse_str(&request.headers["x-api-request-id"]).is_ok());
            assert_eq!(result.usage.unwrap()["text_words"], 2);
        }
        server.finish().await;
    }
}

#[tokio::test]
async fn streaming_trait_exposes_audio_and_unknown_events() {
    let body = SEED3.replace(
        "{\"event\":\"audio\"",
        "{\"event\":\"future\",\"value\":1}\n{\"event\":\"audio\"",
    );
    let server = MockServer::start(vec![MockResponse::ok(&body)]).await;
    let client = TtsClient::with_config("test-key", config(&server)).unwrap();
    let mut stream = client
        .stream(TtsRequest::Tts3(Tts3Request::new("voice", "hi")))
        .await
        .unwrap();
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        TtsEvent::Ready { .. }
    ));
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        TtsEvent::Unknown(_)
    ));
    assert!(
        matches!(stream.next().await.unwrap().unwrap(), TtsEvent::Audio(bytes) if bytes.as_ref() == b"abc")
    );
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        TtsEvent::Alignment(_)
    ));
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        TtsEvent::Finished { .. }
    ));
    assert!(stream.next().await.is_none());
    assert!(stream.next().await.is_none());
    server.finish().await;
}

#[tokio::test]
async fn premature_eof_is_an_error_with_context_and_no_retry() {
    for (body, request) in [
        (
            "{\"code\":0,\"data\":\"YWJj\"}",
            TtsRequest::Tts2(LegacyTtsRequest::new("voice", "hi")),
        ),
        (
            "{\"event\":\"audio\",\"audio\":\"YWJj\"}",
            TtsRequest::Tts3(Tts3Request::new("voice", "hi")),
        ),
    ] {
        let server = MockServer::start(vec![MockResponse::ok(body)]).await;
        let client = TtsClient::with_config("test-key", config(&server)).unwrap();
        let error = client.synthesize(request).await.unwrap_err();
        assert!(matches!(error, SpeechError::Protocol { .. }));
        assert_eq!(
            error.metadata().unwrap().log_id.as_deref(),
            Some("local-log-id")
        );
        assert_eq!(server.requests().len(), 1);
        server.finish().await;
    }
}

#[tokio::test]
async fn http_and_stream_business_errors_preserve_codes() {
    let cases = [
        (401, "{\"event\":\"error\",\"error\":{\"code\":\"invalid_api_key\",\"message\":\"bad key\",\"request_id\":\"remote-id\"}}", true, ApiCode::Name("invalid_api_key".into())),
        (200, "{\"event\":\"audio\",\"audio\":\"YQ==\"}\n{\"event\":\"error\",\"error\":{\"code\":\"internal_error\",\"message\":\"failed\"}}", true, ApiCode::Name("internal_error".into())),
        (200, "{\"code\":45000000,\"message\":\"permission denied\"}", false, ApiCode::Number(45000000)),
        (403, "{\"header\":{\"code\":45000030,\"message\":\"requested resource not granted\",\"reqid\":\"legacy-request\"}}", false, ApiCode::Number(45000030)),
    ];
    for (status, body, seed3, code) in cases {
        let server = MockServer::start(vec![MockResponse::status(status, body)]).await;
        let client = TtsClient::with_config("test-key", config(&server)).unwrap();
        let request = if seed3 {
            TtsRequest::Tts3(Tts3Request::new("voice", "hi"))
        } else {
            TtsRequest::Tts1(LegacyTtsRequest::new("voice", "hi"))
        };
        match client.synthesize(request).await.unwrap_err() {
            SpeechError::Api(error) => {
                assert_eq!(error.code, Some(code));
                assert_eq!(error.http_status, status);
                assert_eq!(error.metadata.log_id.as_deref(), Some("local-log-id"));
                if status == 401 {
                    assert_eq!(error.metadata.request_id, "remote-id");
                }
            }
            other => panic!("unexpected error: {other}"),
        }
        assert_eq!(server.requests().len(), 1);
        server.finish().await;
    }
}

#[tokio::test]
async fn redirects_are_not_followed_and_non_json_errors_are_safe() {
    let mut response = MockResponse::status(302, "<html>redirect</html>");
    response
        .headers
        .push(("Location".into(), "https://example.com/steal-key".into()));
    let server = MockServer::start(vec![response]).await;
    let client = TtsClient::with_config("test-key", config(&server)).unwrap();
    let error = client
        .synthesize(TtsRequest::Tts3(Tts3Request::new("voice", "hi")))
        .await
        .unwrap_err();
    assert!(!error.to_string().contains("test-key"));
    match error {
        SpeechError::Api(error) => assert_eq!(error.http_status, 302),
        other => panic!("unexpected error: {other}"),
    }
    assert_eq!(server.requests().len(), 1);
    server.finish().await;
}

#[tokio::test]
async fn clone_registration_query_and_upgrade_are_version_explicit() {
    let legacy = MockServer::start(vec![
        MockResponse::ok(VOICE),
        MockResponse::ok(VOICE),
        MockResponse::ok(VOICE),
    ])
    .await;
    let seed3 = MockServer::start(vec![MockResponse::ok(VOICE), MockResponse::ok(VOICE)]).await;
    let config = SpeechConfig {
        legacy_endpoint: legacy.url.clone(),
        tts3_endpoint: seed3.url.clone(),
        ..Default::default()
    };
    let client = VoiceCloneClient::with_config("test-key", config).unwrap();
    for version in [CloneVersion::V2, CloneVersion::V3] {
        let mut request = VoiceCloneRequest::new(
            SpeakerId::Existing("S_1".into()),
            CloneAudio::new(b"sample".to_vec(), "wav"),
        );
        if version == CloneVersion::V2 {
            request.reference_text = Some("sample transcription".into());
        } else {
            request.extra_params.prompt_text = Some("sample transcription".into());
        }
        let result = client.register(version, request).await.unwrap();
        assert!(result.is_ready());
        assert_eq!(result.available_training_times, Some(15));
        assert!(result.code.is_none());
        assert_eq!(result.metadata.log_id.as_deref(), Some("local-log-id"));
        client
            .status(version, SpeakerId::Custom("StudioVoice_01".into()))
            .await
            .unwrap();
    }
    client
        .upgrade(SpeakerId::Existing("S_1".into()))
        .await
        .unwrap();
    let old = legacy.requests();
    let new = seed3.requests();
    assert_eq!(old.len(), 3);
    assert_eq!(new.len(), 2);
    assert_eq!(old[0].path, "/api/v3/tts/voice_clone");
    assert_eq!(new[0].path, "/api/v3/tts/voice_clone");
    assert_eq!(old[0].body["text"], "sample transcription");
    assert!(new[0].body.get("text").is_none());
    assert_eq!(
        new[0].body["extra_params"]["prompt_text"],
        "sample transcription"
    );
    assert_eq!(new[0].body["audio"]["data"], "c2FtcGxl");
    assert_eq!(old[1].path, "/api/v3/tts/get_voice");
    assert_eq!(new[1].body["speaker_id"], "custom_speaker_id");
    assert_eq!(new[1].body["custom_speaker_id"], "StudioVoice_01");
    assert_eq!(old[2].path, "/api/v3/tts/upgrade_voice");
    for request in old.iter().chain(&new) {
        assert!(uuid::Uuid::parse_str(&request.headers["x-api-request-id"]).is_ok());
        assert!(!request.headers.contains_key("x-api-resource-id"));
    }
    legacy.finish().await;
    seed3.finish().await;
}

#[tokio::test]
async fn clone_business_errors_are_not_successful_status_results() {
    let server = MockServer::start(vec![MockResponse::ok(
        "{\"code\":45001123,\"message\":\"training limit\"}",
    )])
    .await;
    let client = VoiceCloneClient::with_config("test-key", config(&server)).unwrap();
    match client
        .status(CloneVersion::V2, SpeakerId::Existing("S_1".into()))
        .await
        .unwrap_err()
    {
        SpeechError::Api(error) => assert_eq!(error.code, Some(ApiCode::Number(45001123))),
        other => panic!("unexpected error: {other}"),
    }
    server.finish().await;
}

#[tokio::test]
async fn stream_limits_are_enforced_before_returning_success() {
    for audio_limit in [true, false] {
        let server = MockServer::start(vec![MockResponse::ok(SEED3)]).await;
        let mut config = config(&server);
        if audio_limit {
            config.max_audio_bytes = 2;
        } else {
            config.max_event_bytes = 20;
        }
        let client = TtsClient::with_config("test-key", config).unwrap();
        assert!(matches!(
            client
                .synthesize(TtsRequest::Tts3(Tts3Request::new("voice", "hi")))
                .await
                .unwrap_err(),
            SpeechError::Protocol { .. }
        ));
        server.finish().await;
    }
}

#[tokio::test]
async fn request_timeout_is_applied_without_retries() {
    let mut response = MockResponse::ok(SEED3);
    response.delay = Duration::from_secs(1);
    let server = MockServer::start(vec![response]).await;
    let mut config = config(&server);
    config.request_timeout = Duration::from_millis(100);
    let client = TtsClient::with_config("test-key", config).unwrap();
    let error = client
        .synthesize(TtsRequest::Tts3(Tts3Request::new("voice", "hi")))
        .await
        .unwrap_err();
    assert!(matches!(error, SpeechError::Transport { .. }));
    assert_eq!(server.requests().len(), 1);
}
