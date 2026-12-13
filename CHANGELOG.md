# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Bidirectional WebSocket SDK for TTS 1.0/2.0, ICL 2.0 and TTS 3.0, with incremental text, bounded event streams, batch flush and interruption.
- `volc speech stream` CLI with incremental stdin/file input, JSONL controls and independent batch output.
- WebSocket protocol/handshake/CLI regression tests and opt-in live batch synthesis tests.
- HTTP speech synthesis for Doubao TTS 1.0, 2.0, ICL 2.0 and TTS 3.0, with streaming events and complete audio results.
- Voice clone registration and status queries for 2.0/3.0, and legacy V1 registration upgrade.
- `volc speech` CLI with versioned options, binary stdout and atomic audio/subtitle file output.
- Offline unit and local HTTP integration tests, plus speech SDK/CLI documentation.

### Fixed

- Parse CLI help/version before loading credentials and load credentials per service.
- Propagate OCR CLI failures instead of returning success after a failed request.
- Update the README request example to match the Rust crate name and string body API.
- Send explicit format-specific sample rate and bit rate defaults, verified against live TTS 2.0/3.0 APIs.
- Parse legacy permission errors nested under the response header, retaining error codes and request IDs.

## [0.1.2](https://github.com/AllenDang/volcengine-rs/compare/v0.1.1...v0.1.2) - 2025-02-20

### Other

- Delete redundant content in CHANGELOG

## [0.1.1](https://github.com/AllenDang/volcengine-rs/compare/v0.1.0...v0.1.1) - 2025-02-20

### Other

- Refine README and add CHANGELOG
