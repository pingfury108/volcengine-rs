use super::{
    build_request_with_input, AtomicOutput, AudioOutput, CliResult, TtsParameters, MAX_TEXT_BYTES,
};
use clap::Args;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read},
    path::PathBuf,
};
use tokio::io::{AsyncRead, AsyncReadExt, BufReader};
use volcengine_rs::services::speech::{
    TtsClient, TtsInput, TtsRequest, WsCommand, WsEvent, WsEvents, WsRequest, WsSender,
};

#[derive(Args, Debug)]
#[command(group(clap::ArgGroup::new("stream_input").args(["stdin", "text_file"]).required(true).multiple(false)))]
#[command(group(clap::ArgGroup::new("stream_output").args(["output", "output_dir"]).required(true).multiple(false)))]
pub(super) struct StreamArgs {
    #[command(flatten)]
    parameters: TtsParameters,
    /// Read incremental text from stdin
    #[arg(long)]
    stdin: bool,
    /// Read text incrementally, one line at a time
    #[arg(long)]
    text_file: Option<PathBuf>,
    /// Single-batch audio file or '-' for binary stdout
    #[arg(long)]
    output: Option<PathBuf>,
    /// Existing directory for numbered, independent batch audio files
    #[arg(long)]
    output_dir: Option<PathBuf>,
    /// Input lines are JSON objects: text/content, flush, interrupt, close
    #[arg(long, requires = "output_dir", conflicts_with_all = ["flush_each_line", "output"])]
    jsonl: bool,
    /// Submit each nonempty text line as a separate batch
    #[arg(long, requires = "output_dir", conflicts_with = "output")]
    flush_each_line: bool,
}

pub(super) fn request(parameters: &TtsParameters) -> CliResult<WsRequest> {
    let request = build_request_with_input(parameters, TtsInput::Text("configuration".into()))?;
    Ok(match request {
        TtsRequest::Tts1(req) => WsRequest::Tts1 {
            voice: req.speaker,
            options: req.options,
        },
        TtsRequest::Tts2(req) => WsRequest::Tts2 {
            voice: req.speaker,
            options: req.options,
        },
        TtsRequest::Icl2(req) => WsRequest::Icl2 {
            voice: req.speaker,
            options: req.options,
        },
        TtsRequest::Tts3(req) => WsRequest::Tts3 {
            voice: req.voice_id,
            options: req.options,
        },
    })
}

pub(super) async fn run(args: StreamArgs, client: TtsClient) -> CliResult<()> {
    let request = request(&args.parameters)?;
    request.validate()?;
    let terminate_on_interrupt = request.model() == super::TtsModel::Tts3;
    let mut output = Output::new(&args, request.output_format().format)?;
    let mut stdin_result = None;
    let input: Box<dyn AsyncRead + Unpin + Send> = if let Some(path) = &args.text_file {
        Box::new(tokio::fs::File::open(path).await?)
    } else if args.stdin {
        // Blocking stdin on a dedicated thread avoids an uncancellable tokio stdin read
        // holding the runtime open after a network error.
        let (input, result) = threaded_stdin();
        stdin_result = Some(result);
        Box::new(input)
    } else {
        return Err("stream requires --stdin or --text-file".into());
    };
    let (sender, events) = client.open_session(request).await?.split();
    tokio::try_join!(
        send_input(
            input,
            sender,
            args.jsonl,
            args.flush_each_line,
            terminate_on_interrupt,
            stdin_result
        ),
        receive(events, &mut output)
    )?;
    output.commit()?;
    Ok(())
}

fn threaded_stdin() -> (
    tokio::io::DuplexStream,
    tokio::sync::oneshot::Receiver<io::Result<()>>,
) {
    let (read, mut write) = tokio::io::duplex(16 * 1024);
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    let handle = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        let result = (|| {
            let mut input = io::stdin().lock();
            let mut bytes = [0; 4096];
            loop {
                let len = input.read(&mut bytes)?;
                if len == 0 {
                    return Ok(());
                }
                handle.block_on(tokio::io::AsyncWriteExt::write_all(
                    &mut write,
                    &bytes[..len],
                ))?;
            }
        })();
        let _ = result_tx.send(result);
    });
    (read, result_rx)
}

/// Byte-at-a-time reads use BufReader buffering, so lines cannot allocate unbounded memory.
async fn next_line(
    reader: &mut (impl AsyncRead + Unpin),
    total: &mut usize,
) -> CliResult<Option<String>> {
    let mut bytes = Vec::new();
    loop {
        let mut byte = [0];
        let len = reader.read(&mut byte).await?;
        if len == 0 {
            if bytes.is_empty() {
                return Ok(None);
            }
            break;
        }
        *total += 1;
        if *total > MAX_TEXT_BYTES {
            return Err("stream input exceeds 1 MiB".into());
        }
        if byte[0] == b'\n' {
            break;
        }
        bytes.push(byte[0]);
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    Ok(Some(String::from_utf8(bytes)?))
}

async fn send_input(
    input: impl AsyncRead + Unpin,
    sender: WsSender,
    jsonl: bool,
    flush_each_line: bool,
    terminate_on_interrupt: bool,
    stdin_result: Option<tokio::sync::oneshot::Receiver<io::Result<()>>>,
) -> CliResult<()> {
    let mut reader = BufReader::new(input);
    let mut total = 0;
    while let Some(line) = next_line(&mut reader, &mut total).await? {
        if line.trim().is_empty() {
            continue;
        }
        if jsonl {
            let command: WsCommand = serde_json::from_str(&line)?;
            let close = matches!(command, WsCommand::Close);
            let interrupted = matches!(command, WsCommand::Interrupt);
            sender.send(command).await?;
            if close || (interrupted && terminate_on_interrupt) {
                return Ok(());
            }
        } else {
            sender.send_text(format!("{line}\n")).await?;
            if flush_each_line {
                sender.flush().await?;
            }
        }
    }
    if let Some(result) = stdin_result {
        result.await??;
    }
    sender.finish_input().await?;
    Ok(())
}

async fn receive(mut events: WsEvents, output: &mut Output) -> CliResult<()> {
    let metadata = events.metadata().clone();
    let mut finished = false;
    while let Some(event) = events.next_event().await {
        match event? {
            WsEvent::Audio { data, batch } => output.write(batch, &data)?,
            WsEvent::Alignment { alignment, batch } => {
                if output.subtitle.is_some() {
                    output
                        .alignments
                        .push(json!({"batch":batch,"alignment":alignment}));
                }
            }
            WsEvent::Usage { usage, batch } => eprintln!("Usage (batch {batch}): {usage}"),
            WsEvent::BatchFinished { batch } => {
                output.completed.insert(batch);
            }
            WsEvent::Interrupted { batch } => {
                output.interrupted.insert(batch);
                eprintln!("Interrupted batch {batch}; buffered audio will be discarded.");
            }
            WsEvent::Finished => finished = true,
            _ => {}
        }
    }
    if !finished {
        return Err("WebSocket ended without completion".into());
    }
    output.metadata = serde_json::to_value(&metadata)?;
    eprintln!("WebSocket complete ({metadata})");
    Ok(())
}

struct Output {
    single: Option<AudioOutput>,
    directory: Option<PathBuf>,
    extension: &'static str,
    force: bool,
    batches: BTreeMap<u32, AtomicOutput>,
    sizes: BTreeMap<u32, usize>,
    completed: BTreeSet<u32>,
    interrupted: BTreeSet<u32>,
    subtitle: Option<AtomicOutput>,
    alignments: Vec<Value>,
    metadata: Value,
}
impl Output {
    fn new(args: &StreamArgs, format: super::AudioFormat) -> CliResult<Self> {
        let directory = args
            .output_dir
            .as_ref()
            .map(|path| path.canonicalize())
            .transpose()?;
        if directory.as_ref().is_some_and(|path| !path.is_dir()) {
            return Err("--output-dir must be a directory".into());
        }
        let single = args
            .output
            .as_ref()
            .map(|path| AudioOutput::new(path, args.parameters.force))
            .transpose()?;
        let subtitle = args
            .parameters
            .subtitle_output
            .as_deref()
            .map(|path| AtomicOutput::new(path, args.parameters.force))
            .transpose()?;
        if let (Some(AudioOutput::File(audio)), Some(subtitle)) = (&single, &subtitle) {
            if audio.path == subtitle.path {
                return Err("audio and subtitle paths must differ".into());
            }
        }
        let extension = match format {
            super::AudioFormat::Mp3 => "mp3",
            super::AudioFormat::Pcm => "pcm",
            super::AudioFormat::OggOpus => "ogg",
        };
        Ok(Self {
            single,
            directory,
            extension,
            force: args.parameters.force,
            batches: BTreeMap::new(),
            sizes: BTreeMap::new(),
            completed: BTreeSet::new(),
            interrupted: BTreeSet::new(),
            subtitle,
            alignments: Vec::new(),
            metadata: Value::Null,
        })
    }
    fn write(&mut self, batch: u32, bytes: &[u8]) -> CliResult<()> {
        *self.sizes.entry(batch).or_default() += bytes.len();
        if let Some(single) = &mut self.single {
            if batch != 0 {
                return Err("multiple batches require --output-dir".into());
            }
            single.write_all(bytes)?;
        } else {
            if !self.batches.contains_key(&batch) {
                let path = self
                    .directory
                    .as_ref()
                    .ok_or("missing output directory")?
                    .join(format!("batch-{batch:04}.{}", self.extension));
                if self
                    .subtitle
                    .as_ref()
                    .is_some_and(|subtitle| subtitle.path == path)
                {
                    return Err("subtitle path conflicts with a batch audio path".into());
                }
                self.batches
                    .insert(batch, AtomicOutput::new(&path, self.force)?);
            }
            use std::io::Write;
            self.batches
                .get_mut(&batch)
                .unwrap()
                .file
                .write_all(bytes)?;
        }
        Ok(())
    }
    fn commit(mut self) -> CliResult<()> {
        let successful: Vec<_> = self
            .sizes
            .iter()
            .filter(|(batch, size)| {
                **size > 0 && self.completed.contains(batch) && !self.interrupted.contains(batch)
            })
            .map(|(batch, _)| *batch)
            .collect();
        if successful.is_empty() {
            return Err("WebSocket completed without a non-interrupted audio batch".into());
        }
        if let Some(single) = self.single.take() {
            single.commit()?;
        }
        for (batch, file) in self.batches {
            if successful.contains(&batch) {
                file.commit()?;
            }
        }
        if let Some(mut subtitle) = self.subtitle.take() {
            serde_json::to_writer_pretty(
                subtitle.file.as_file_mut(),
                &json!({"metadata":self.metadata,"alignments":self.alignments,"interrupted_batches":self.interrupted}),
            )?;
            subtitle.commit()?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../../tests/ws_support/mod.rs"]
mod ws_test_support;

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    #[test]
    fn stream_input_output_and_batch_rules() {
        let base = [
            "volc", "speech", "stream", "--model", "tts-3.0", "--voice", "v", "--stdin",
            "--output", "-",
        ];
        assert!(crate::Cli::try_parse_from(base).is_ok());
        let mut bad = base.to_vec();
        bad.push("--flush-each-line");
        assert!(crate::Cli::try_parse_from(bad).is_err());
        let mut bad = base.to_vec();
        bad.extend(["--text-file", "input"]);
        assert!(crate::Cli::try_parse_from(bad).is_err());
        assert!(crate::Cli::try_parse_from([
            "volc",
            "speech",
            "stream",
            "--model",
            "tts-2.0",
            "--voice",
            "v",
            "--stdin",
            "--output-dir",
            "target",
            "--jsonl"
        ])
        .is_ok());
    }
    fn stream_args(extra: &[&str]) -> StreamArgs {
        let mut args = vec![
            "volc", "speech", "stream", "--model", "tts-3.0", "--voice", "voice", "--stdin",
            "--output", "-",
        ];
        args.extend_from_slice(extra);
        let cli = crate::Cli::try_parse_from(args).unwrap();
        match cli.command {
            crate::Commands::Speech(super::super::SpeechCommand {
                subcommand: super::super::SpeechSubcommand::Stream(args),
                ..
            }) => *args,
            _ => panic!("not a stream command"),
        }
    }

    #[tokio::test]
    async fn files_are_published_only_after_complete_stream() {
        use ws_test_support::{Mode, Server};
        for legacy in [true, false] {
            for fail in [false, true] {
                let server =
                    Server::start(legacy, if fail { Mode::CloseEarly } else { Mode::Normal }).await;
                let client = TtsClient::with_config(
                    "test-key",
                    super::super::SpeechConfig {
                        legacy_endpoint: server.url.clone(),
                        tts3_endpoint: server.url.clone(),
                        ..Default::default()
                    },
                )
                .unwrap();
                let dir = tempfile::tempdir_in("target").unwrap();
                let mut args = stream_args(&[]);
                args.parameters.model = if legacy {
                    super::super::TtsModel::Tts2
                } else {
                    super::super::TtsModel::Tts3
                };
                args.output = Some(dir.path().join("output.mp3"));
                args.stdin = false;
                let input = dir.path().join("input.txt");
                std::fs::write(&input, "你好。\n第二句。\n").unwrap();
                args.text_file = Some(input);
                let output = args.output.clone().unwrap();
                let result = run(args, client).await;
                if fail {
                    assert!(result.is_err());
                    assert!(!output.exists());
                } else {
                    result.unwrap();
                    assert_eq!(std::fs::read(output).unwrap(), b"abcabc");
                }
                server.finish().await;
            }
        }
    }

    #[tokio::test]
    async fn batch_files_are_independent_and_interrupted_audio_is_discarded() {
        use ws_test_support::{Mode, Server};
        let server = Server::start(true, Mode::Normal).await;
        let client = TtsClient::with_config(
            "test-key",
            super::super::SpeechConfig {
                legacy_endpoint: server.url.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        let dir = tempfile::tempdir_in("target").unwrap();
        let mut args = stream_args(&[]);
        args.parameters.model = super::super::TtsModel::Tts2;
        args.output = None;
        args.output_dir = Some(dir.path().to_owned());
        args.jsonl = true;
        args.stdin = false;
        let input = dir.path().join("input.jsonl");
        std::fs::write(&input, "{\"event\":\"text\",\"content\":\"first\"}\n{\"event\":\"interrupt\"}\n{\"event\":\"text\",\"content\":\"second\"}\n{\"event\":\"flush\"}\n{\"event\":\"text\",\"content\":\"third\"}\n{\"event\":\"close\"}\n").unwrap();
        args.text_file = Some(input);
        run(args, client).await.unwrap();
        assert!(!dir.path().join("batch-0000.mp3").exists());
        assert_eq!(
            std::fs::read(dir.path().join("batch-0001.mp3")).unwrap(),
            b"abc"
        );
        assert_eq!(
            std::fs::read(dir.path().join("batch-0002.mp3")).unwrap(),
            b"abc"
        );
        server.finish().await;
    }

    #[test]
    fn merged_output_format_controls_extension() {
        let dir = tempfile::tempdir_in("target").unwrap();
        let mut args = stream_args(&[]);
        args.output = None;
        args.output_dir = Some(dir.path().to_owned());
        let mut output = Output::new(&args, super::super::AudioFormat::Pcm).unwrap();
        output.write(0, b"audio").unwrap();
        output.completed.insert(0);
        output.commit().unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("batch-0000.pcm")).unwrap(),
            b"audio"
        );
    }

    #[tokio::test]
    async fn incremental_line_reader_handles_crlf_unicode_and_eof() {
        let mut input = "你好\r\nworld".as_bytes();
        let mut total = 0;
        assert_eq!(
            next_line(&mut input, &mut total).await.unwrap().as_deref(),
            Some("你好")
        );
        assert_eq!(
            next_line(&mut input, &mut total).await.unwrap().as_deref(),
            Some("world")
        );
        assert!(next_line(&mut input, &mut total).await.unwrap().is_none());
        assert!(serde_json::from_str::<WsCommand>(
            r#"{"event":"text","content":"hi","wrong":true}"#
        )
        .is_err());
    }
}
