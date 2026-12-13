use std::process::{Command, Output};

fn run(args: &[&str], speech_key: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_volc"))
        .args(args)
        .env("VOLC_ACCESS_KEY", "")
        .env("VOLC_SECRET_KEY", "")
        .env("VOLC_SPEECH_API_KEY", speech_key)
        .output()
        .unwrap()
}

#[test]
fn help_and_version_do_not_require_any_credentials() {
    for args in [
        vec!["--help"],
        vec!["--version"],
        vec!["speech", "tts", "--help"],
        vec!["speech", "clone", "register", "--help"],
    ] {
        let output = run(&args, "");
        assert!(output.status.success());
        assert!(!output.stdout.is_empty());
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn speech_requires_only_its_own_api_key() {
    let args = [
        "speech",
        "tts",
        "--model",
        "tts-3.0",
        "--voice",
        "voice",
        "--text",
        "hello",
        "--output",
        "-",
        "--speech-rate",
        "5",
    ];
    let missing = run(&args, "");
    assert!(!missing.status.success());
    let error = String::from_utf8(missing.stderr).unwrap();
    assert!(error.contains("VOLC_SPEECH_API_KEY"));
    assert!(!error.contains("VOLC_ACCESS_KEY"));
    let configured = run(&args, "test-key");
    assert!(!configured.status.success());
    assert!(configured.stdout.is_empty());
    let error = String::from_utf8(configured.stderr).unwrap();
    assert!(error.contains("does not accept --speech-rate"));
    assert!(!error.contains("test-key"));
    assert!(!error.contains("VOLC_ACCESS_KEY"));
}

#[test]
fn invalid_parameters_exit_nonzero_without_stdout_or_network() {
    let output = run(
        &[
            "speech", "tts", "--model", "tts-3.0", "--voice", "voice", "--text", "hello",
            "--output", "-", "--speed", "9",
        ],
        "test-key",
    );
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8(output.stderr)
        .unwrap()
        .contains("speed must be between"));
    let output = run(
        &[
            "speech",
            "clone",
            "upgrade",
            "--version",
            "3.0",
            "--speaker-id",
            "S_1",
        ],
        "test-key",
    );
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8(output.stderr)
        .unwrap()
        .contains("does not upgrade to TTS 3.0"));
}

#[test]
fn clap_rejects_ambiguous_text_input() {
    let output = run(
        &[
            "speech", "tts", "--model", "tts-3.0", "--voice", "voice", "--text", "hello",
            "--stdin", "--output", "-",
        ],
        "test-key",
    );
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8(output.stderr)
        .unwrap()
        .contains("cannot be used"));
}
