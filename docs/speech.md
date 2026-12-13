# 豆包语音 SDK 与 CLI

## 支持范围

模型版本与 URL 中的 API 版本不是同一回事。本项目中的 TTS 1.0 指豆包语音合成大模型 1.0，不是历史小模型。

| CLI 模型 | SDK 请求 | 合成域名与路径 | 资源选择 |
| --- | --- | --- | --- |
| `tts-1.0` | `TtsRequest::Tts1` | `openspeech.bytedance.com/api/v3/tts/unidirectional` | `seed-tts-1.0`，或显式选择并发计费 |
| `tts-2.0` | `TtsRequest::Tts2` | 同上 | `seed-tts-2.0` |
| `icl-2.0` | `TtsRequest::Icl2` | 同上 | `seed-icl-2.0` |
| `tts-3.0` | `TtsRequest::Tts3` | `voice.cn-beijing.volces.com/api/v3/text-to-speech/{voice_id}/streaming` | 路径中的音色，模型默认 `doubao-seed-tts-3.0` |

均使用 HTTPS 和 `X-Api-Key` 鉴权。3.0 不能直接使用 1.0/2.0 的预置音色；复刻音色以账号开通的模型能力和实际调用结果为准，不根据 `model_type` 推断版本。SDK 不自动猜测版本、替换音色或切换计费资源。

支持 HTTP 单向流式和 WebSocket 双向流式合成，覆盖上述四种模型，输出 `mp3`、`pcm`、`ogg_opus`。不支持旧 `/api/v1/tts`、小模型、异步长文本、自动播放。WAV 未开放：旧流式接口可能重复返回 WAV 文件头。

WebSocket 旧版入口为 `wss://openspeech.bytedance.com/api/v3/tts/bidirection`，3.0 为 `wss://voice.cn-beijing.volces.com/api/v3/text-to-speech/{voice_id}/streaming-input`。完整文本也可以作为一次 `send_text` 提交，不另实现旧版单向 WebSocket 入口。

## 凭据

CLI 从环境变量或当前目录及上级目录的 `.env` 读取 `VOLC_SPEECH_API_KEY`。请从豆包语音控制台的 API Key 管理中获取，不要使用火山引擎 AK/SK。

- `speech` 命令只要求 `VOLC_SPEECH_API_KEY`。
- `visual` 命令仍使用 `VOLC_ACCESS_KEY`、`VOLC_SECRET_KEY`。
- `--help`、根命令 `--version` 不要求凭据。
- SDK 不自动读取环境变量或 `.env`，由应用显式传入 API Key。

音色使用权限、账户额度、服务开通及计费以控制台为准。

## SDK

### TTS 3.0：完整结果

```rust,no_run
use volcengine_rs::services::speech::{Tts3Request, TtsClient, TtsRequest};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = TtsClient::new(std::env::var("VOLC_SPEECH_API_KEY")?)?;
    let request = Tts3Request::new(
        "multi_female_tuanzi_v3_uranus_bigtts",
        "你好，欢迎使用语音合成。",
    );
    let result = client.synthesize(TtsRequest::Tts3(request)).await?;
    std::fs::write("speech.mp3", &result.audio)?;
    println!("{}", result.metadata);
    Ok(())
}
```

`SynthesisResult` 包含音频字节、输出格式、alignment、可选用量、会话 ID 和请求标识。`synthesize` 复用流式逻辑；缺少完成标记或没有音频时返回错误。

### 流式接收

```rust,no_run
use std::io::Write;
use volcengine_rs::services::speech::{Tts3Request, TtsClient, TtsEvent, TtsRequest};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = TtsClient::new(std::env::var("VOLC_SPEECH_API_KEY")?)?;
    let request = TtsRequest::Tts3(Tts3Request::new(
        "multi_female_tuanzi_v3_uranus_bigtts", "你好",
    ));
    let mut stream = client.stream(request).await?;
    let mut file = std::fs::File::create("speech.partial.mp3")?;
    while let Some(event) = stream.next_event().await {
        match event? {
            TtsEvent::Audio(bytes) => file.write_all(&bytes)?,
            TtsEvent::Alignment(alignment) => println!("{}", alignment.text),
            _ => {}
        }
    }
    // 应用负责在整个流成功后完成文件发布；CLI 已内置临时文件机制。
    Ok(())
}
```

`TtsStream` 也实现 `futures_util::Stream<Item = Result<TtsEvent, SpeechError>>`。丢弃流会释放响应，SDK 不在后台继续缓存音频。

事件包括 `Ready`、解码后的 `Audio(Bytes)`、`Alignment`、`Usage`、`Finished` 和 `Unknown`。未知事件保留原始 JSON，不被当作成功结束。alignment 的字词、音素数据保留原始字段，避免误将 1.0 的 TN 后文本与 2.0/3.0 的原文时间戳视为同一格式。

### TTS 1.0、2.0 与复刻 2.0

```rust,no_run
use volcengine_rs::services::speech::{LegacyTtsRequest, TtsClient, TtsRequest};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = TtsClient::new(std::env::var("VOLC_SPEECH_API_KEY")?)?;
    let mut request = LegacyTtsRequest::new("zh_female_vv_uranus_bigtts", "你好");
    request.options.audio_params.speech_rate = Some(-20);
    request.options.return_usage = true;
    let result = client.synthesize(TtsRequest::Tts2(request)).await?;
    std::fs::write("speech.mp3", &result.audio)?;
    Ok(())
}
```

同一请求类型可放入 `TtsRequest::Tts1` 或 `TtsRequest::Icl2`，但音色、时间戳参数和资源必须与所选产品匹配。

- 1.0/2.0 的 `speech_rate`、`loudness_rate` 为整数 `-50..=100`，不是倍率。
- 3.0 的 `voice_settings.speed`、`volume` 为 `0.5..=2.0` 倍率，`pitch` 为 `-12..=12`。
- 1.0 使用 `enable_timestamp`；2.0 使用 `enable_subtitle`。
- `LegacyTtsOptions.additions` 是结构化 JSON 对象，SDK 在请求中转换为 JSON 字符串。
- 1.0 默认按字符计费。设置 `options.billing = Tts1Billing::Concurrency` 才使用 `seed-tts-1.0-concurr`；其他产品不接受此选项。
- ICL 2.0 可显式指定 `Icl2Variant::Standard` / `Expressive`。官方历史文档与最新文档对 expressive 指令/标签能力有差异，该高级能力未完成真实账号验证。`additions` 的原生字段由应用按对应文档选择。
- 输入用 `TtsInput::Text` 或 `TtsInput::Ssml` 表达互斥关系。ICL 2.0 的 SSML 支持尚未确认，因此拒绝该组合；TTS 2.0 SSML 的实际可用性取决于音色/语种，并要求 `disable_markdown_filter` 不为 `true`。

### 声音复刻

```rust,no_run
use volcengine_rs::services::speech::{
    CloneAudio, CloneVersion, SpeakerId, VoiceCloneClient, VoiceCloneRequest,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = VoiceCloneClient::new(std::env::var("VOLC_SPEECH_API_KEY")?)?;
    let speaker = SpeakerId::Existing(std::env::var("VOLC_SPEAKER_ID")?);
    let audio = CloneAudio::new(std::fs::read("sample.wav")?, "wav");
    let request = VoiceCloneRequest::new(speaker.clone(), audio);
    let registered = client.register(CloneVersion::V3, request).await?;
    println!("ready={}", registered.is_ready());
    let status = client.status(CloneVersion::V3, speaker).await?;
    println!("{status:?}");
    Ok(())
}
```

- `CloneVersion::V2` 使用旧域名，`V3` 使用新域名，接口路径分别为 `/api/v3/tts/voice_clone`、`/api/v3/tts/get_voice`。
- `client.upgrade(speaker)` 仅通过旧域名迁移 **V1 注册到 V3 注册体系**，不是将声音升级到 TTS 3.0。
- `SpeakerId::Custom("StudioVoice_01".into())` 自动构造官方要求的 `speaker_id="custom_speaker_id"` 与自定义名称字段。
- 2.0 参考转录写入 `request.reference_text`；3.0 写入 `request.extra_params.prompt_text`。`prosody_boost` 为 3.0 参数。
- 注册响应可能不包含 `code`、`message`，SDK 不因此判为错误。状态 `2`（Success）和 `4`（Active）视为可合成，其他状态原样保留。
- `model_type` 是服务端原始值，不能用 `5` 等数字推断产品版本。
- 使用有授权的单人录音。3.0 要求 10–60 秒；文件最大 10 MB，支持 wav/mp3/ogg/m4a/aac/pcm，PCM 必须 24 kHz 单声道。SDK 校验格式名和文件大小，**不解析媒体时长、声道或采样率，也不自动转码**，调用方负责提供合规音频。
- SDK 不自动轮询、试听下载或正式合成。后付费音色首次正式合成可能激活槽位并收费，务必先确认试听效果。

`TtsClient::voice_clone_client()` 可以让两种能力共用 HTTP 连接池。

## WebSocket SDK

WebSocket 用于增量文本输入，例如 LLM 边生成文本边合成语音。与 HTTP 的完整文本输入不同，使用独立的 `WsRequest` 配置和 `open_session` 会话 API。

```rust,no_run
use std::collections::BTreeMap;
use volcengine_rs::services::speech::{
    SpeechError, TtsClient, TtsModel, WsEvent, WsRequest,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = TtsClient::new(std::env::var("VOLC_SPEECH_API_KEY")?)?;
    let request = WsRequest::new(
        TtsModel::Tts3, "multi_female_tuanzi_v3_uranus_bigtts",
    );
    let (sender, mut events) = client.open_session(request).await?.split();
    let send = async move {
        sender.send_text("你好。").await?;
        sender.flush().await?;
        sender.send_text("欢迎使用语音合成。").await?;
        sender.finish_input().await?;
        Ok::<(), SpeechError>(())
    };
    let receive = async move {
        let mut audio = BTreeMap::<u32, Vec<u8>>::new();
        while let Some(event) = events.next_event().await {
            match event? {
                WsEvent::Audio { data, batch } => {
                    audio.entry(batch).or_default().extend_from_slice(&data);
                }
                WsEvent::Alignment { alignment, batch } => {
                    eprintln!("alignment batch={batch:?}: {}", alignment.text);
                }
                _ => {}
            }
        }
        Ok::<_, SpeechError>(audio)
    };
    let (_, audio) = tokio::try_join!(send, receive)?;
    for (batch, bytes) in audio {
        std::fs::write(format!("batch-{batch}.mp3"), bytes)?;
    }
    Ok(())
}
```

- `WsRequest::new(model, voice)` 使用默认配置。各变体 `Tts1/Tts2/Icl2 { voice, options: LegacyTtsOptions }` 与 `Tts3 { voice, options: Tts3Options }` 接受原有版本对应选项，复用验证、格式默认值和鉴权。
- `open_session` 等待服务端 ready 后返回。`session.sender()` 返回可克隆的发送端，`session.next_event()` 可直接接收事件；`split()` 返回独立的 `WsSender`、`WsEvents`，后者也实现 `Stream`。
- `send_text` 发送非空增量文本，不需要先切句。每条文本最长 10000 字符且受消息字节上限限制。
- **发送和接收必须并发运行。** 内部发送和事件队列各为 32 项，慢消费者会产生背压；只发送而不接收可能因队列填满而超时。
- `flush()` 等待当前批次完成。3.0 发送 flush；旧版发送 FinishSession，收到 SessionFinished 后以新 UUID 在同一连接 StartSession，等待 SessionStarted 再允许继续发送。同连接不并发运行多个旧版会话。
- `finish_input()` 提交剩余文本并结束输入，**不是立即断开连接**。继续消费事件直到 `Finished`。旧版依次处理 SessionFinished、FinishConnection、ConnectionFinished；3.0 等待 `TTS_STREAM_FINAL_REASON_CLOSED`。
- 音频事件带从 0 开始的 `batch`。每批 MP3/Ogg 有独立容器头，分别保存，不直接串接文件。`BatchFinished` 不等于连接完成。
- 字幕可能晚于批次完成。旧版通过 session ID 保留批次归属；3.0 的 alignment 不提供可靠批次标识，因此 `batch=None`，不依据接收顺序猜测归属。直到整个会话结束都继续接收字幕。
- `interrupt()`：旧版发送 CancelSession，收到 SessionCanceled 后丢弃当前批次、开启新 session，可在同一连接继续发送。3.0 发送 interrupt 后关闭本地会话，发出 `Interrupted` 和 `Finished`；官方未明确同会话恢复协议，因此需重新 `open_session`，**不承诺服务端取消确认或原会话续传**。
- 已经交给应用的音频无法撤回，播放端负责清理尚未播放的缓存。`Interrupted` 表示该批次不应作为完整音频发布。
- 丢弃 `WsEvents` 会终止内部任务并释放连接；丢弃所有发送端也会结束内部任务，但不会制造成功完成事件。不自动重连或重发文本。
- WebSocket 仅接收普通增量文本，不接收 SSML；HTTP-only 的 `silence_duration`、`voice_settings.fidelity_boost` 被明确拒绝，不悄悄丢弃。
- 使用 `SpeechConfig.connect_timeout` 控制握手，`request_timeout` 控制初始化、写入、空闲与控制等待。控制等待有固定截止时间，不会被 Ping/Pong 无限延长。消息和解压缩数据、整次连接音频均有上限。
- 旧版二进制协议处理大端长度、事件、session ID、原始音频、JSON/gzip 和错误帧；3.0 使用 JSON 文本与 Base64 音频。握手、协议和业务错误保留请求 ID、日志 ID，不跟随重定向。

## CLI

以下命令假定已设置 `VOLC_SPEECH_API_KEY`。可用 `cargo run --bin volc --` 替代 `volc`。

### 合成

```bash
volc speech tts --model tts-1.0 --voice "<1.0音色ID>" \
  --text "你好" --output speech.mp3

volc speech tts --model tts-2.0 --voice zh_female_vv_uranus_bigtts \
  --text-file article.txt --speech-rate -20 --output speech.mp3

volc speech tts --model icl-2.0 --voice "<已注册的复刻音色ID>" \
  --text "这是我的声音" --output speech.mp3

volc speech tts --model tts-3.0 \
  --voice multi_female_tuanzi_v3_uranus_bigtts \
  --text "你好，欢迎使用语音合成。" --speed 1.1 \
  --output speech.mp3 --subtitle-output speech.json

printf '你好' | volc speech tts --model tts-3.0 \
  --voice multi_female_tuanzi_v3_uranus_bigtts --stdin --output - > speech.mp3
```

- `--model`、`--voice`、`--output` 必填。
- `--text`、`--text-file`、`--stdin`、`--ssml-file` 必须且只能选择一个；文件/stdin 输入限制 1 MiB，3.0 普通文本另限制 10000 字符。
- `--format` 默认 mp3，不根据文件扩展名自动推断。SDK 显式发送默认采样率（mp3/pcm 为 24000 Hz，ogg_opus 为 48000 Hz）与压缩音频默认码率 64000 bps，不依赖服务端补默认值。PCM 是原始音频，没有 WAV 头；播放时需要正确指定采样率等信息。
- `--sample-rate`、`--bit-rate` 按格式与版本校验。ogg_opus 只支持 48000 Hz；PCM 不接受比特率。
- `--speech-rate`、`--loudness-rate` 只适用于 1.0/2.0；`--speed`、`--volume`、`--pitch` 只适用于 3.0。
- `--return-usage` 适用于旧域名合成接口，用量输出到 stderr。
- `--subtitle-output` 保存带 metadata 的 alignment JSON，不是 SRT；字幕是否返回取决于音色、语种和输入类型，未返回时数组为空。
- `--timeout-secs` 默认 120，包含完整流的读取时间。
- 文件在合成成功后通过临时文件落盘；默认不覆盖已有文件，`--force` 才替换。中途失败不覆盖原文件，临时文件自动清理。
- stdout 输出音频时已经发送的字节无法撤回，调用方必须检查退出码。所有日志、用量和错误在 stderr，失败退出码非零。
- 音频与字幕分别完成文件发布，不构成跨文件事务。

### WebSocket 增量输入

`speech tts` 仍是 HTTP 完整文本输入；`speech stream` 才是 WebSocket 增量输入。

```bash
# 一行一条增量文本，EOF 结束输入；默认只输出一个批次
printf '你好。\n欢迎使用。\n' | volc speech stream \
  --model tts-3.0 --voice multi_female_tuanzi_v3_uranus_bigtts \
  --stdin --output speech.mp3 --subtitle-output speech.json

# 2.0 与复刻 2.0 使用同样的命令
volc speech stream --model icl-2.0 --voice "<复刻音色ID>" \
  --text-file article.txt --output speech.mp3 --return-usage

# 每行独立一批；目录需预先创建
mkdir -p audio-batches
printf '你好。\n欢迎使用。\n' | volc speech stream \
  --model tts-2.0 --voice zh_female_vv_uranus_bigtts \
  --stdin --flush-each-line --output-dir audio-batches

# 单批音频可直接输出到 stdout，日志仍在 stderr
printf '你好。\n' | volc speech stream \
  --model tts-3.0 --voice multi_female_tuanzi_v3_uranus_bigtts \
  --stdin --output - > speech.mp3
```

- `--stdin` 与 `--text-file` 二选一，均按行逐步读取；不会等整个输入文件读完再发送。输入总大小上限 1 MiB，空行跳过。
- `--output` 与 `--output-dir` 二选一；后者生成 `batch-0000.mp3`、`batch-0001.mp3` 等独立文件，格式扩展名按合并后的选项确定。
- 默认不逐行 flush；使用 `--flush-each-line` 才把每行提交为独立批次，且必须使用 `--output-dir`。
- 公共模型、音色、格式、语速、音量、选项文件、字幕和 `--force` 与 HTTP CLI 一致。
- `--subtitle-output` 输出 `{"metadata":...,"alignments":[{"batch":null,"alignment":...}],"interrupted_batches":[]}`；3.0 的 batch 为 null，保留迟到字幕而不错误分配批次。
- 文件仅在连接完整结束后发布。被取消批次丢弃；失败时清理临时音频，不发布未完成文件。多文件发布不是跨文件事务；stdout 已输出字节仍需由调用方检查退出码。
- 不内置录音、播放、LLM、自动打断检测或网络重连。

### WebSocket JSONL 控制

`--jsonl` 可以明确发送 text、flush、interrupt、close，必须使用 `--output-dir`，不能与 `--flush-each-line` 同时使用。每行一个 JSON 对象，未知字段报错。

```jsonl
{"event":"text","content":"你好。"}
{"event":"flush"}
{"event":"text","content":"第二段。"}
{"event":"close"}
```

```bash
mkdir -p audio-batches
volc speech stream --model tts-3.0 \
  --voice multi_female_tuanzi_v3_uranus_bigtts \
  --text-file commands.jsonl --jsonl --output-dir audio-batches
```

EOF 自动发送 close；显式 close 后停止读取输入。旧版 interrupt 取消当前批次并开启新 session 后可以继续发送；3.0 interrupt 后停止输入并终止本地会话。取消后没有任何完整音频批次时 CLI 返回非零，不把取消结果误报成成功音频。

### 高级选项文件

`--options-file` 读取版本对应的结构，命令行显式选项优先。未知顶层字段报错，避免拼写错误被忽略。

TTS 3.0 文件：

```json
{
  "language_code": "zh",
  "output_format": {"format": "mp3", "sample_rate": 24000},
  "voice_settings": {"instructions": ["温柔自然"], "fidelity_boost": true},
  "enable_markdown_filter": true,
  "enable_inline_tag": false
}
```

中文 `language_code` 使用官方语种列表中的 `zh`，不要自行替换为 `zh-CN`；实测该区域接口会拒绝 `zh-CN`。方言使用对应的官方代码。

1.0/2.0 文件：

```json
{
  "audio_params": {"format": "mp3", "sample_rate": 24000},
  "additions": {"context_texts": ["用温柔自然的语气朗读"]},
  "return_usage": true
}
```

1.0 并发计费可增加 `"billing": "concurrency"`；仅 ICL 2.0 可增加 `"model": "seed-tts-2.0-standard"` 或 `"seed-tts-2.0-expressive"`。

### 注册、查询与迁移

```bash
volc speech clone register --version 2.0 --speaker-id "<音色ID>" \
  --audio-file sample.wav --language 0 --json

volc speech clone register --version 3.0 --custom-speaker-id StudioVoice_01 \
  --audio-file sample.wav --language 0 --reference-text "与录音一致的文本" --json

volc speech clone status --version 3.0 --custom-speaker-id StudioVoice_01 --json

volc speech clone upgrade --version 2.0 --speaker-id "<旧V1注册音色ID>" --json
```

`--speaker-id` 与 `--custom-speaker-id` 互斥。音频格式默认由扩展名获取，可用 `--audio-format` 显式指定。`--demo-text` 配置试听文本；`--options-file` 读取 `CloneExtraParams`，如 3.0 的 `{"prosody_boost":true}`。

`--json` 在 stdout 输出服务端状态与 metadata，不自动发起正式合成。

## 错误、超时与资源限制

`SpeechError` 区分本地参数、网络传输、协议及 API 业务错误。通过 `metadata()` 获取客户端请求 ID 和服务端 `X-Tt-Logid`。API 错误保留 HTTP 状态、数字/字符串错误码、错误类别、字段路径及服务端请求 ID，不按错误文案做判断。

默认连接超时 10 秒、整次请求超时 120 秒、单个 JSON 事件最大 4 MiB、整次音频最大 128 MiB。SDK 可通过 `SpeechConfig` 和 `with_config` 调整。endpoint 覆盖只接受无路径、无凭据的 HTTPS origin，另允许 loopback HTTP 用于本地测试。不会跟随 HTTP 重定向以免转发 API Key。

没有应用层自动重试：合成重试可能重复音频或计费，注册重试可能消耗训练次数。应用应结合错误码、已输出音频和自身幂等策略决定是否重试。

## 验证

```bash
cargo test --locked
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
```

默认单元和集成测试只使用回环地址模拟服务器，覆盖全版本鉴权/正文、流拆包、UTF-8 跨包、完成标记、错误码、超时、资源限制、复刻流程和 CLI 文件发布，不消耗额度。

`tests/speech_live.rs` 的 SDK 真实测试默认被忽略。设置有权限的 `VOLC_SPEECH_API_KEY` 后，显式执行下列命令才会调用真实 HTTP/WebSocket 2.0/3.0 服务并产生少量合成费用；设置 `VOLC_SPEAKER_ID` 还会测试既有复刻音色的 WebSocket 合成：

```bash
cargo test --locked --test speech_live -- --ignored --nocapture
```

### 真实联调结果（2026-12-13）

| 能力 | 结果 |
| --- | --- |
| SDK 2.0 完整音频及用量 | 通过 |
| SDK 3.0 完整音频、会话及 alignment | 通过 |
| CLI 2.0/3.0 MP3 文件输出 | 通过，24 kHz 单声道，FFmpeg 完整解码成功 |
| CLI 3.0 字级时间戳 JSON | 通过，包含原文及 startTime/endTime |
| CLI 2.0 二进制 stdout + 用量 | 通过，音频管道直接交给 FFmpeg 解码；日志与用量在 stderr |
| CLI 3.0 Ogg Opus | 通过，48 kHz 单声道 |
| CLI 2.0 PCM | 通过，按 24 kHz 单声道 s16le 解码 |
| TTS 1.0 | 当前测试 Key 无资源权限：HTTP 403，45000030，`volc.service_type.10029` 未获授；尚未验证成功合成 |
| 既有复刻音色 2.0/3.0 状态查询 | 通过，返回训练成功状态，合成前后剩余训练次数一致 |
| ICL 2.0 既有音色合成、用量及字幕 | 通过，24 kHz 单声道 MP3，完整解码成功 |
| TTS 3.0 既有复刻音色合成及字幕 | 通过，显式指定 `doubao-seed-tts-3.0` 和 `language_code=zh`，完整解码成功 |
| 复刻注册、旧注册升级 | 未执行，不重新训练或升级用户已有音色；仍需合规录音样本进行注册联调 |
| WebSocket SDK 2.0/3.0/ICL 2.0 分批合成 | 通过，两批独立音频 |
| WebSocket CLI 2.0/3.0/ICL 2.0 增量文本、音频及字幕 | 通过，MP3 完整解码成功 |
| WebSocket CLI 2.0/3.0 分批输出 | 通过，同连接两批独立 MP3，完整解码成功 |
| WebSocket ICL 2.0 取消后续传 | 通过，SessionCanceled 后创建新 session，被取消批次不发布 |
| WebSocket 3.0 二进制 stdout | 通过，直接管道给 FFmpeg 解码 |

联调发现并修复了两处问题：3.0 实际要求显式发送正数采样率，SDK 现统一补齐格式对应的采样率/码率；1.0 权限错误的嵌套 `header` 结构现可正确解析错误码、原因和 reqid。两者均有离线回归测试。

生成的音频及字幕位于 `target/live-smoke/`，不纳入版本控制。Key 仅临时传入进程环境，没有写入项目文件。

## 官方文档

核对的 3.0 HTTP 文档更新时间为 2026-12-07。1.0 参考历史 V3 文档；2.0/3.0 优先采用各产品最新页面。

- [1.0/2.0 HTTP Chunked/SSE V3](https://docs.volcengine.com/docs/doubao-voice/http-chunked-sse-unidirectional-streaming-v3?lang=zh)
- [2.0 HTTP 单向流式](https://docs.volcengine.com/docs/doubao-voice/unidirectional-streaming-text-to-speech-http?lang=zh)
- [3.0 HTTP 单向流式](https://docs.volcengine.com/docs/doubao-voice/seed-tts-3-0-http-streaming?lang=zh)
- [1.0/2.0 WebSocket 双向流式 V3](https://docs.volcengine.com/docs/doubao-voice/websocket-bidirectional-streaming-v3?lang=zh)
- [3.0 WebSocket 双向流式](https://docs.volcengine.com/docs/doubao-voice/seed-tts-3-0-websocket?lang=zh)
- [2.0 音色注册](https://docs.volcengine.com/docs/doubao-voice/tone-training-http?lang=zh)
- [2.0 音色查询](https://docs.volcengine.com/docs/doubao-voice/tone-query-http?lang=zh)
- [旧音色升级](https://docs.volcengine.com/docs/doubao-voice/tone-upgrade-http?lang=zh)
- [3.0 音色注册](https://docs.volcengine.com/docs/doubao-voice/seed-tts-3-0-voice-cloning-register?lang=zh)
- [3.0 音色查询](https://docs.volcengine.com/docs/doubao-voice/seed-tts-3-0-voice-query?lang=zh)
- [3.0 合成错误码](https://docs.volcengine.com/docs/doubao-voice/seed-tts-3-0-errors?lang=zh)
- [3.0 复刻错误码](https://docs.volcengine.com/docs/doubao-voice/seed-tts-3-0-voice-cloning-errors?lang=zh)
