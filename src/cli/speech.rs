use clap::{Args, Subcommand};
use serde::de::DeserializeOwned;
use std::{
    env,
    error::Error,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::NamedTempFile;
use volcengine_rs::services::speech::{
    AudioFormat, CloneAudio, CloneExtraParams, CloneVersion, LegacyTtsOptions, LegacyTtsRequest,
    SpeakerId, SpeechConfig, Tts3Options, Tts3Request, TtsClient, TtsEvent, TtsInput, TtsModel,
    TtsRequest, VoiceCloneClient, VoiceCloneRequest, VoiceStatus,
};

mod websocket;

type CliResult<T> = Result<T, Box<dyn Error>>;
const MAX_TEXT_BYTES: usize = 1024 * 1024;

#[derive(Args, Debug)]
pub struct SpeechCommand {
    /// HTTP total request timeout / WebSocket idle and control timeout, in seconds
    #[arg(long, global = true, default_value_t = 120)]
    timeout_secs: u64,
    #[command(subcommand)]
    subcommand: SpeechSubcommand,
}

#[derive(Subcommand, Debug)]
enum SpeechSubcommand {
    /// Synthesize with tts-1.0, tts-2.0, icl-2.0 or tts-3.0 (HTTP streaming)
    Tts(Box<TtsArgs>),
    /// Bidirectional WebSocket synthesis with incremental stdin/file input
    Stream(Box<websocket::StreamArgs>),
    /// Register/query clone voices, or migrate a legacy V1 registration
    Clone(CloneCommand),
}

#[derive(Args, Debug)]
#[group(id = "text_input", required = true, multiple = false)]
struct TextInputArgs {
    #[arg(long)]
    text: Option<String>,
    #[arg(long)]
    text_file: Option<PathBuf>,
    /// Read complete text from stdin (not incremental WebSocket input)
    #[arg(long)]
    stdin: bool,
    #[arg(long)]
    ssml_file: Option<PathBuf>,
}

#[derive(Args, Debug)]
struct TtsArgs {
    #[command(flatten)]
    parameters: TtsParameters,
    #[command(flatten)]
    input: TextInputArgs,
    /// Audio file path, or '-' for binary stdout
    #[arg(long)]
    output: PathBuf,
}

impl std::ops::Deref for TtsArgs {
    type Target = TtsParameters;
    fn deref(&self) -> &Self::Target {
        &self.parameters
    }
}
impl std::ops::DerefMut for TtsArgs {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.parameters
    }
}

#[derive(Args, Debug)]
struct TtsParameters {
    #[arg(long)]
    model: TtsModel,
    #[arg(long)]
    voice: String,
    #[arg(long)]
    format: Option<AudioFormat>,
    #[arg(long)]
    sample_rate: Option<u32>,
    #[arg(long)]
    bit_rate: Option<u32>,
    /// Native 1.0/2.0 rate (-50 to 100); not a multiplier
    #[arg(long, allow_hyphen_values = true)]
    speech_rate: Option<i32>,
    #[arg(long, allow_hyphen_values = true)]
    loudness_rate: Option<i32>,
    /// TTS 3.0 speed multiplier (0.5 to 2.0)
    #[arg(long)]
    speed: Option<f64>,
    /// TTS 3.0 volume multiplier (0.5 to 2.0)
    #[arg(long)]
    volume: Option<f64>,
    /// TTS 3.0 pitch (-12 to 12)
    #[arg(long, allow_hyphen_values = true)]
    pitch: Option<i32>,
    /// JSON options matching LegacyTtsOptions or Tts3Options
    #[arg(long)]
    options_file: Option<PathBuf>,
    /// Save lossless alignment JSON; subtitle support depends on voice/language
    #[arg(long)]
    subtitle_output: Option<PathBuf>,
    /// Request billed character usage (1.0/2.0 only)
    #[arg(long)]
    return_usage: bool,
    /// Atomically replace existing output files
    #[arg(long)]
    force: bool,
}

#[derive(Args, Debug)]
pub struct CloneCommand {
    #[command(subcommand)]
    subcommand: CloneSubcommand,
}

#[derive(Subcommand, Debug)]
enum CloneSubcommand {
    Register(CloneRegisterArgs),
    Status(CloneTargetArgs),
    /// Migrate a V1 registration to the V3 registration system, NOT to TTS 3.0
    Upgrade(CloneTargetArgs),
}

#[derive(Args, Debug)]
#[group(id = "speaker_input", required = true, multiple = false)]
struct SpeakerArgs {
    #[arg(long)]
    speaker_id: Option<String>,
    /// Postpaid custom name; first synthesis may incur a slot fee
    #[arg(long)]
    custom_speaker_id: Option<String>,
}

impl SpeakerArgs {
    fn into_speaker(self) -> SpeakerId {
        match self.speaker_id {
            Some(id) => SpeakerId::Existing(id),
            None => SpeakerId::Custom(self.custom_speaker_id.expect("clap requires a speaker")),
        }
    }
}

#[derive(Args, Debug)]
struct CloneTargetArgs {
    #[arg(long)]
    version: CloneVersion,
    #[command(flatten)]
    speaker: SpeakerArgs,
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
struct CloneRegisterArgs {
    #[arg(long)]
    version: CloneVersion,
    #[command(flatten)]
    speaker: SpeakerArgs,
    #[arg(long)]
    audio_file: PathBuf,
    /// Defaults to the file extension; PCM must be 24 kHz mono
    #[arg(long)]
    audio_format: Option<String>,
    /// Integer recording-language code from the selected version's documentation
    #[arg(long)]
    language: Option<u32>,
    /// Recording transcription (maps to text in 2.0, prompt_text in 3.0)
    #[arg(long)]
    reference_text: Option<String>,
    #[arg(long)]
    demo_text: Option<String>,
    /// JSON CloneExtraParams
    #[arg(long)]
    options_file: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

pub async fn handle(command: SpeechCommand, api_key: &str) -> CliResult<()> {
    if command.timeout_secs == 0 {
        return Err("--timeout-secs must be positive".into());
    }
    let config = SpeechConfig {
        request_timeout: Duration::from_secs(command.timeout_secs),
        ..Default::default()
    };
    match command.subcommand {
        SpeechSubcommand::Tts(args) => {
            synthesize(*args, TtsClient::with_config(api_key, config)?).await
        }
        SpeechSubcommand::Stream(args) => {
            websocket::run(*args, TtsClient::with_config(api_key, config)?).await
        }
        SpeechSubcommand::Clone(command) => {
            handle_clone(command, VoiceCloneClient::with_config(api_key, config)?).await
        }
    }
}

fn read_limited(mut reader: impl Read, limit: usize) -> CliResult<Vec<u8>> {
    let mut bytes = Vec::new();
    (&mut reader)
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(format!("input exceeds {limit} bytes").into());
    }
    Ok(bytes)
}

fn read_file(path: &Path, limit: usize) -> CliResult<Vec<u8>> {
    read_limited(File::open(path)?, limit)
}

fn read_options<T: DeserializeOwned + Default>(path: Option<&Path>) -> CliResult<T> {
    match path {
        Some(path) => Ok(serde_json::from_slice(&read_file(path, MAX_TEXT_BYTES)?)?),
        None => Ok(T::default()),
    }
}

fn load_input(args: &TextInputArgs) -> CliResult<TtsInput> {
    if let Some(text) = &args.text {
        return Ok(TtsInput::Text(text.clone()));
    }
    let (bytes, ssml) = if let Some(path) = &args.text_file {
        (read_file(path, MAX_TEXT_BYTES)?, false)
    } else if let Some(path) = &args.ssml_file {
        (read_file(path, MAX_TEXT_BYTES)?, true)
    } else if args.stdin {
        (read_limited(io::stdin().lock(), MAX_TEXT_BYTES)?, false)
    } else {
        return Err("a text input is required".into());
    };
    let text = String::from_utf8(bytes)?;
    Ok(if ssml {
        TtsInput::Ssml(text)
    } else {
        TtsInput::Text(text)
    })
}

fn build_request(args: &TtsArgs) -> CliResult<TtsRequest> {
    build_request_with_input(&args.parameters, load_input(&args.input)?)
}

fn build_request_with_input(args: &TtsParameters, input: TtsInput) -> CliResult<TtsRequest> {
    let request = if args.model == TtsModel::Tts3 {
        if args.speech_rate.is_some() || args.loudness_rate.is_some() || args.return_usage {
            return Err("TTS 3.0 does not accept --speech-rate, --loudness-rate or --return-usage; use --speed/--volume".into());
        }
        let mut options: Tts3Options = read_options(args.options_file.as_deref())?;
        if let Some(value) = args.format {
            options.output_format.format = value;
        }
        if let Some(value) = args.sample_rate {
            options.output_format.sample_rate = Some(value);
        }
        if let Some(value) = args.bit_rate {
            options.output_format.bit_rate = Some(value);
        }
        if args.speed.is_some() || args.volume.is_some() || args.pitch.is_some() {
            let settings = options.voice_settings.get_or_insert_with(Default::default);
            if let Some(value) = args.speed {
                settings.speed = Some(value);
            }
            if let Some(value) = args.volume {
                settings.volume = Some(value);
            }
            if let Some(value) = args.pitch {
                settings.pitch = Some(value);
            }
        }
        if args.subtitle_output.is_some() {
            options.enable_subtitle = Some(true);
        }
        TtsRequest::Tts3(Tts3Request {
            voice_id: args.voice.clone(),
            input,
            options,
        })
    } else {
        if args.speed.is_some() || args.volume.is_some() || args.pitch.is_some() {
            return Err("--speed, --volume and --pitch require TTS 3.0; legacy rates use --speech-rate/--loudness-rate".into());
        }
        let mut options: LegacyTtsOptions = read_options(args.options_file.as_deref())?;
        if let Some(value) = args.format {
            options.audio_params.format = value;
        }
        if let Some(value) = args.sample_rate {
            options.audio_params.sample_rate = Some(value);
        }
        if let Some(value) = args.bit_rate {
            options.audio_params.bit_rate = Some(value);
        }
        if let Some(value) = args.speech_rate {
            options.audio_params.speech_rate = Some(value);
        }
        if let Some(value) = args.loudness_rate {
            options.audio_params.loudness_rate = Some(value);
        }
        if args.return_usage {
            options.return_usage = true;
        }
        if args.subtitle_output.is_some() {
            if args.model == TtsModel::Tts1 {
                options.audio_params.enable_timestamp = Some(true);
            } else {
                options.audio_params.enable_subtitle = Some(true);
            }
        }
        let req = LegacyTtsRequest {
            speaker: args.voice.clone(),
            input,
            options,
        };
        match args.model {
            TtsModel::Tts1 => TtsRequest::Tts1(req),
            TtsModel::Tts2 => TtsRequest::Tts2(req),
            TtsModel::Icl2 => TtsRequest::Icl2(req),
            TtsModel::Tts3 => unreachable!(),
        }
    };
    request.validate()?;
    Ok(request)
}

async fn synthesize(args: TtsArgs, client: TtsClient) -> CliResult<()> {
    let request = build_request(&args)?;
    let mut output = AudioOutput::new(&args.output, args.force)?;
    let mut subtitle = args
        .subtitle_output
        .as_deref()
        .map(|path| AtomicOutput::new(path, args.force))
        .transpose()?;
    if let (AudioOutput::File(audio), Some(subtitle)) = (&output, &subtitle) {
        if audio.path == subtitle.path {
            return Err("audio and subtitle output paths must be different".into());
        }
    }
    let mut stream = client.stream(request).await?;
    let metadata = stream.metadata().clone();
    let mut audio_bytes = 0usize;
    let mut alignments = Vec::new();
    while let Some(event) = stream.next_event().await {
        match event? {
            TtsEvent::Audio(bytes) => {
                output.write_all(&bytes)?;
                audio_bytes += bytes.len();
            }
            TtsEvent::Alignment(alignment) if subtitle.is_some() => alignments.push(alignment),
            TtsEvent::Usage(usage) => eprintln!("Usage: {usage}"),
            _ => {}
        }
    }
    if audio_bytes == 0 {
        return Err("synthesis completed without audio".into());
    }
    if let Some(mut subtitle) = subtitle.take() {
        serde_json::to_writer_pretty(
            subtitle.file.as_file_mut(),
            &serde_json::json!({"metadata": metadata, "alignments": alignments}),
        )?;
        subtitle.commit()?;
    }
    output.commit()?;
    eprintln!("Synthesized {audio_bytes} bytes ({metadata})");
    Ok(())
}

struct AtomicOutput {
    file: NamedTempFile,
    path: PathBuf,
    force: bool,
}

impl AtomicOutput {
    fn new(path: &Path, force: bool) -> CliResult<Self> {
        if path == Path::new("-") {
            return Err("subtitle output must be a file, not stdout".into());
        }
        let name = path.file_name().ok_or("output requires a file name")?;
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent = parent.canonicalize()?;
        let path = parent.join(name);
        if !force && path.symlink_metadata().is_ok() {
            return Err(format!(
                "{} already exists; use --force to replace it",
                path.display()
            )
            .into());
        }
        Ok(Self {
            file: NamedTempFile::new_in(parent)?,
            path,
            force,
        })
    }

    fn commit(self) -> CliResult<()> {
        self.file.as_file().sync_all()?;
        if self.force {
            self.file.persist(&self.path)?;
        } else {
            self.file.persist_noclobber(&self.path)?;
        }
        Ok(())
    }
}

enum AudioOutput {
    File(AtomicOutput),
    Stdout(io::Stdout),
}

impl AudioOutput {
    fn new(path: &Path, force: bool) -> CliResult<Self> {
        if path == Path::new("-") {
            Ok(Self::Stdout(io::stdout()))
        } else {
            Ok(Self::File(AtomicOutput::new(path, force)?))
        }
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::File(output) => output.file.write_all(bytes),
            Self::Stdout(output) => {
                output.write_all(bytes)?;
                output.flush()
            }
        }
    }

    fn commit(self) -> CliResult<()> {
        match self {
            Self::File(output) => output.commit(),
            Self::Stdout(mut output) => Ok(output.flush()?),
        }
    }
}

async fn handle_clone(command: CloneCommand, client: VoiceCloneClient) -> CliResult<()> {
    let (result, json) = match command.subcommand {
        CloneSubcommand::Register(args) => {
            let format = args
                .audio_format
                .or_else(|| {
                    args.audio_file
                        .extension()
                        .and_then(|value| value.to_str())
                        .map(|value| value.to_ascii_lowercase())
                })
                .ok_or("cannot infer audio format; provide --audio-format")?;
            let audio = CloneAudio::new(read_file(&args.audio_file, 10 * 1024 * 1024)?, format);
            let mut extra_params: CloneExtraParams = read_options(args.options_file.as_deref())?;
            if let Some(text) = args.demo_text {
                extra_params.demo_text = Some(text);
            }
            let mut request = VoiceCloneRequest::new(args.speaker.into_speaker(), audio);
            request.language = args.language;
            if args.version == CloneVersion::V3 {
                if let Some(text) = args.reference_text {
                    extra_params.prompt_text = Some(text);
                }
            } else {
                request.reference_text = args.reference_text;
            }
            request.extra_params = extra_params;
            if matches!(request.speaker, SpeakerId::Custom(_)) {
                eprintln!("Custom voice: review its demo before synthesis; first synthesis may incur a slot fee.");
            }
            (client.register(args.version, request).await?, args.json)
        }
        CloneSubcommand::Status(args) => (
            client
                .status(args.version, args.speaker.into_speaker())
                .await?,
            args.json,
        ),
        CloneSubcommand::Upgrade(args) => {
            if args.version != CloneVersion::V2 {
                return Err("upgrade only migrates legacy V1 registrations through the 2.0 endpoint; it does not upgrade to TTS 3.0".into());
            }
            (
                client.upgrade(args.speaker.into_speaker()).await?,
                args.json,
            )
        }
    };
    print_status(&result, json)
}

fn print_status(status: &VoiceStatus, json: bool) -> CliResult<()> {
    if json {
        serde_json::to_writer_pretty(io::stdout().lock(), status)?;
        println!();
    } else {
        println!(
            "Speaker: {}\nStatus: {} (ready={})",
            status.speaker_id,
            status.status,
            status.is_ready()
        );
        if let Some(times) = status.available_training_times {
            println!("Remaining training attempts: {times}");
        }
        for model in &status.speaker_status {
            if let Some(url) = &model.demo_audio {
                println!("Demo (model_type={}): {url}", model.model_type);
            }
        }
    }
    eprintln!("{}", status.metadata);
    Ok(())
}

pub fn api_key() -> CliResult<String> {
    let key = env::var("VOLC_SPEECH_API_KEY")
        .map_err(|_| "set VOLC_SPEECH_API_KEY in the environment or .env")?;
    if key.trim().is_empty() {
        return Err("VOLC_SPEECH_API_KEY must not be empty".into());
    }
    Ok(key)
}

#[cfg(test)]
#[path = "../../tests/common/mod.rs"]
mod http_test_support;

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse_tts(extra: &[&str]) -> TtsArgs {
        let mut args = vec![
            "volc", "speech", "tts", "--model", "tts-3.0", "--voice", "voice", "--text", "hello",
            "--output", "out.mp3",
        ];
        args.extend_from_slice(extra);
        let cli = crate::Cli::try_parse_from(args).unwrap();
        match cli.command {
            crate::Commands::Speech(SpeechCommand {
                subcommand: SpeechSubcommand::Tts(args),
                ..
            }) => *args,
            _ => panic!("not a TTS command"),
        }
    }

    #[test]
    fn requires_exactly_one_input_and_valid_model() {
        assert!(crate::Cli::try_parse_from([
            "volc", "speech", "tts", "--model", "tts-3.0", "--voice", "v", "--output", "out"
        ])
        .is_err());
        assert!(crate::Cli::try_parse_from([
            "volc", "speech", "tts", "--model", "tts-3.0", "--voice", "v", "--output", "out",
            "--text", "hi", "--stdin"
        ])
        .is_err());
        assert!(crate::Cli::try_parse_from([
            "volc", "speech", "tts", "--model", "3", "--voice", "v", "--output", "out", "--text",
            "hi"
        ])
        .is_err());
    }

    #[test]
    fn native_rates_are_version_specific() {
        assert!(build_request(&parse_tts(&["--speech-rate", "-20"])).is_err());
        assert!(build_request(&parse_tts(&["--speed", "1.2"])).is_ok());
        let mut args = parse_tts(&["--speed", "1.2"]);
        args.model = TtsModel::Tts2;
        assert!(build_request(&args).is_err());
    }

    #[test]
    fn reads_versioned_options_and_applies_explicit_overrides() {
        let mut options = NamedTempFile::new_in("target").unwrap();
        options
            .write_all(br#"{"output_format":{"format":"pcm","sample_rate":16000}}"#)
            .unwrap();
        let mut args = parse_tts(&["--format", "mp3"]);
        args.options_file = Some(options.path().to_owned());
        match build_request(&args).unwrap() {
            TtsRequest::Tts3(req) => {
                assert_eq!(req.options.output_format.format, AudioFormat::Mp3);
                assert_eq!(req.options.output_format.sample_rate, Some(16000));
            }
            _ => panic!("wrong model"),
        }
    }

    #[test]
    fn atomic_output_keeps_existing_files_and_cleans_failed_output() {
        let dir = tempfile::tempdir_in("target").unwrap();
        let path = dir.path().join("speech.mp3");
        {
            let mut output = AtomicOutput::new(&path, false).unwrap();
            output.file.write_all(b"partial").unwrap();
        }
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let mut output = AtomicOutput::new(&path, false).unwrap();
        output.file.write_all(b"complete").unwrap();
        output.commit().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"complete");
        assert!(AtomicOutput::new(&path, false).is_err());
        let mut output = AtomicOutput::new(&path, true).unwrap();
        output.file.write_all(b"replacement").unwrap();
        output.commit().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"replacement");
    }

    #[test]
    fn clone_speaker_arguments_are_mutually_exclusive() {
        let base = ["volc", "speech", "clone", "status", "--version", "3.0"];
        assert!(crate::Cli::try_parse_from(base).is_err());
        let mut args = base.to_vec();
        args.extend([
            "--speaker-id",
            "S_1",
            "--custom-speaker-id",
            "StudioVoice_01",
        ]);
        assert!(crate::Cli::try_parse_from(args).is_err());
    }

    #[test]
    fn limits_local_input() {
        assert!(read_limited(&b"12345"[..], 4).is_err());
        assert_eq!(read_limited(&b"1234"[..], 4).unwrap(), b"1234");
    }

    #[tokio::test]
    async fn complete_stream_writes_audio_and_lossless_subtitles() {
        use http_test_support::{MockResponse, MockServer};
        let body = "{\"event\":\"audio\",\"audio\":\"YWJj\"}\n{\"event\":\"alignment\",\"text\":\"hello\",\"words\":[{\"word\":\"hi\",\"startTime\":0.1}]}\n{\"event\":\"final\",\"is_final\":true,\"reason\":\"TTS_STREAM_FINAL_REASON_CLOSED\"}";
        let server = MockServer::start(vec![MockResponse::ok(body)]).await;
        let client = TtsClient::with_config(
            "test-key",
            SpeechConfig {
                tts3_endpoint: server.url.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        let dir = tempfile::tempdir_in("target").unwrap();
        let mut args = parse_tts(&[]);
        args.output = dir.path().join("speech.mp3");
        args.subtitle_output = Some(dir.path().join("speech.json"));
        let path = args.output.clone();
        let subtitle = args.subtitle_output.clone().unwrap();
        synthesize(args, client).await.unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"abc");
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(subtitle).unwrap()).unwrap();
        assert_eq!(value["alignments"][0]["words"][0]["startTime"], 0.1);
        let requests = server.requests();
        assert_eq!(requests[0].path, "/api/v3/text-to-speech/voice/streaming");
        assert_eq!(requests[0].body["enable_subtitle"], true);
        assert_eq!(requests[0].headers["x-api-key"], "test-key");
        server.finish().await;
    }

    #[tokio::test]
    async fn incomplete_stream_never_replaces_existing_output() {
        use http_test_support::{MockResponse, MockServer};
        for existing in [false, true] {
            let server = MockServer::start(vec![MockResponse::ok(
                "{\"event\":\"audio\",\"audio\":\"YWJj\"}",
            )])
            .await;
            let client = TtsClient::with_config(
                "test-key",
                SpeechConfig {
                    tts3_endpoint: server.url.clone(),
                    ..Default::default()
                },
            )
            .unwrap();
            let dir = tempfile::tempdir_in("target").unwrap();
            let path = dir.path().join("speech.mp3");
            if existing {
                std::fs::write(&path, b"original").unwrap();
            }
            let mut args = parse_tts(&[]);
            args.output = path.clone();
            args.force = existing;
            assert!(synthesize(args, client).await.is_err());
            if existing {
                assert_eq!(std::fs::read(path).unwrap(), b"original");
            } else {
                assert!(!path.exists());
            }
            assert_eq!(
                std::fs::read_dir(dir.path()).unwrap().count(),
                usize::from(existing)
            );
            server.finish().await;
        }
    }
}
