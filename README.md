# volcengine-rs

[火山引擎](https://www.volcengine.com) Rust SDK，提供通用 HTTP 请求签名、视觉服务，以及豆包语音 HTTP 合成与声音复刻。附带 `volc` 命令行工具。

- 视觉服务：通用 OCR、文生图。
- 语音合成：TTS 1.0、2.0、ICL 2.0、TTS 3.0；HTTP 流式事件与完整音频结果、WebSocket 增量输入和多批次会话。
- 声音复刻：2.0/3.0 注册、状态查询，以及旧 V1 音色注册升级。

语音接口使用独立的 `VOLC_SPEECH_API_KEY`，不使用视觉服务的 AK/SK。详见 [语音 SDK 与 CLI 使用指南](docs/speech.md)。

## Usage

`cargo add volcengine-rs`

```rust
use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize, Debug)]
struct Text2ImgData {
    image_urls: Vec<String>,
}

#[derive(Deserialize, Debug)]
struct Text2Img {
    code: i64,
    message: String,
    data: Option<Text2ImgData>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let access_key = "AK***";
    let secret_key = "***==";

    let region = "cn-north-1";
    let endpoint = "https://visual.volcengineapi.com";
    let service = "cv";
    let content_type = "application/json";
    let method = "POST";

    // use BTreeMap to ensure the parameter order
    let mut query_params = BTreeMap::new();
    query_params.insert("Action", "CVProcess");
    query_params.insert("Version", "2022-08-31");

    let payload = json!({
        "req_key": "high_aes_general_v20",
        "prompt": "一只可爱的小猫",
        "model_version": "general_v2.0",
        "seed":-1,
        "scale":3.5,
        "ddim_steps":16,
        "width":512,
        "height":512,
        "use_sr":true,
        "return_url":true,
    });

    let result = volcengine_rs::send_request::<Text2Img>(
        access_key,
        secret_key,
        endpoint,
        region,
        service,
        method,
        content_type,
        query_params,
        payload.to_string(),
    )
    .await?;

    println!(
        "code:{} message:{} images:{:?}",
        result.code,
        result.message,
        result.data.map(|data| data.image_urls).unwrap_or_default()
    );

    Ok(())
}
```

## CLI

```bash
cargo build --bin volc
cargo run --bin volc -- --help

# 设置 VOLC_SPEECH_API_KEY 后合成；音色需要账号授权
cargo run --bin volc -- speech tts \
  --model tts-3.0 \
  --voice multi_female_tuanzi_v3_uranus_bigtts \
  --text "你好，欢迎使用语音合成。" \
  --output speech.mp3

# WebSocket：按行增量输入，EOF 结束输入
printf '你好。\n欢迎使用。\n' | cargo run --bin volc -- speech stream \
  --model tts-3.0 \
  --voice multi_female_tuanzi_v3_uranus_bigtts \
  --stdin --output speech.mp3 --force
```

`speech tts` 使用 HTTP；`speech stream` 使用 WebSocket。多批次、取消和高级参数的用法见 [语音 SDK 与 CLI 使用指南](docs/speech.md)。

## Tests

```bash
cargo test --locked
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
```

默认测试只使用本地模拟 HTTP 服务，不调用付费接口或读取真实语音凭据。另有显式启用的真实 SDK 测试，运行方式和联调结果见 [语音使用指南](docs/speech.md)。
