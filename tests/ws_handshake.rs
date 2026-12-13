use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use volcengine_rs::services::speech::{
    ApiCode, SpeechConfig, SpeechError, TtsClient, TtsModel, WsRequest,
};

#[tokio::test]
async fn handshake_failures_keep_http_error_details_and_never_redirect() {
    for status in [401, 302] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut headers = Vec::new();
            while !headers.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                let mut bytes = [0; 4096];
                let len = stream.read(&mut bytes).await.unwrap();
                assert!(len > 0);
                headers.extend_from_slice(&bytes[..len]);
            }
            let body = r#"{"event":"error","error":{"code":"invalid_api_key","message":"bad key","request_id":"server-request"}}"#;
            let response = format!("HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\nContent-Type: application/json\r\nX-Tt-Logid: handshake-log\r\nLocation: https://example.com/forbidden-redirect\r\nConnection: close\r\n\r\n{body}", body.len());
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        let client = TtsClient::with_config(
            "sensitive-test-key",
            SpeechConfig {
                tts3_endpoint: url,
                ..Default::default()
            },
        )
        .unwrap();
        let error = match client
            .open_session(WsRequest::new(TtsModel::Tts3, "voice"))
            .await
        {
            Ok(_) => panic!("handshake should fail"),
            Err(error) => error,
        };
        assert!(!error.to_string().contains("sensitive-test-key"));
        match error {
            SpeechError::Api(error) => {
                assert_eq!(error.http_status, status);
                assert_eq!(error.code, Some(ApiCode::Name("invalid_api_key".into())));
                assert_eq!(error.metadata.request_id, "server-request");
                assert_eq!(error.metadata.log_id.as_deref(), Some("handshake-log"));
            }
            error => panic!("unexpected error: {error}"),
        }
        server.await.unwrap();
    }
}
