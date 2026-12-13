use super::super::{ResponseMetadata, SpeechError};
use flate2::read::GzDecoder;
use serde_json::Value;
use std::io::Read;

pub(super) const START_CONNECTION: i32 = 1;
pub(super) const FINISH_CONNECTION: i32 = 2;
pub(super) const CONNECTION_STARTED: i32 = 50;
pub(super) const CONNECTION_FAILED: i32 = 51;
pub(super) const CONNECTION_FINISHED: i32 = 52;
pub(super) const START_SESSION: i32 = 100;
pub(super) const CANCEL_SESSION: i32 = 101;
pub(super) const FINISH_SESSION: i32 = 102;
pub(super) const SESSION_STARTED: i32 = 150;
pub(super) const SESSION_CANCELED: i32 = 151;
pub(super) const SESSION_FINISHED: i32 = 152;
pub(super) const SESSION_FAILED: i32 = 153;
pub(super) const TASK_REQUEST: i32 = 200;
pub(super) const AUDIO: i32 = 352;

#[derive(Debug)]
pub(super) struct Frame {
    pub event: Option<i32>,
    pub id: Option<String>,
    pub error_code: Option<u32>,
    pub payload: Vec<u8>,
    pub serialization: u8,
    pub message_type: u8,
}

pub(super) fn encode(event: i32, session: Option<&str>, body: &Value) -> Vec<u8> {
    let payload = body.to_string();
    let mut bytes = vec![0x11, 0x14, 0x10, 0];
    bytes.extend_from_slice(&event.to_be_bytes());
    if let Some(session) = session {
        bytes.extend_from_slice(&(session.len() as u32).to_be_bytes());
        bytes.extend_from_slice(session.as_bytes());
    }
    bytes.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    bytes.extend_from_slice(payload.as_bytes());
    bytes
}

pub(super) fn decode(
    bytes: &[u8],
    limit: usize,
    metadata: &ResponseMetadata,
) -> Result<Frame, SpeechError> {
    let invalid = |message| SpeechError::protocol(message, metadata);
    if bytes.len() < 4 || bytes[0] >> 4 != 1 {
        return Err(invalid("invalid binary protocol header"));
    }
    let header_size = usize::from(bytes[0] & 15) * 4;
    if header_size < 4 || header_size > bytes.len() {
        return Err(invalid("invalid binary header size"));
    }
    let message_type = bytes[1] >> 4;
    if ![9, 11, 15].contains(&message_type) {
        return Err(invalid("unsupported binary message type"));
    }
    let flags = bytes[1] & 15;
    if flags & !7 != 0 {
        return Err(invalid("unsupported binary message flags"));
    }
    let serialization = bytes[2] >> 4;
    let compression = bytes[2] & 15;
    if serialization > 1 || compression > 1 {
        return Err(invalid("unsupported serialization or compression"));
    }
    let mut cursor = Cursor {
        bytes,
        offset: header_size,
        metadata,
    };
    if flags & 1 != 0 {
        cursor.u32()?;
    }
    let event = if flags & 4 != 0 {
        Some(cursor.u32()? as i32)
    } else {
        None
    };
    let error_code = if message_type == 15 {
        Some(cursor.u32()?)
    } else {
        None
    };
    let id = if let Some(event) = event {
        if event >= 50 {
            Some(
                String::from_utf8(cursor.field(limit)?.to_vec())
                    .map_err(|_| invalid("invalid UTF-8 session/connection ID"))?,
            )
        } else {
            None
        }
    } else {
        None
    };
    let payload = cursor.field(limit)?;
    if cursor.offset != bytes.len() {
        return Err(invalid("trailing bytes in binary message"));
    }
    let payload = if compression == 1 {
        let mut decoded = Vec::new();
        GzDecoder::new(payload)
            .take(limit as u64 + 1)
            .read_to_end(&mut decoded)
            .map_err(|_| invalid("invalid gzip payload"))?;
        if decoded.len() > limit {
            return Err(invalid("decompressed payload exceeds limit"));
        }
        decoded
    } else {
        payload.to_vec()
    };
    Ok(Frame {
        event,
        id,
        error_code,
        payload,
        serialization,
        message_type,
    })
}

impl Frame {
    pub fn json(&self, metadata: &ResponseMetadata) -> Result<Value, SpeechError> {
        if self.serialization != 1 {
            return Err(SpeechError::protocol(
                "expected JSON binary payload",
                metadata,
            ));
        }
        serde_json::from_slice(&self.payload).map_err(|e| {
            SpeechError::protocol(format!("invalid binary JSON payload: {e}"), metadata)
        })
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
    metadata: &'a ResponseMetadata,
}
impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], SpeechError> {
        let end = self
            .offset
            .checked_add(len)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| SpeechError::protocol("truncated binary frame", self.metadata))?;
        let bytes = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(bytes)
    }
    fn u32(&mut self) -> Result<u32, SpeechError> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn field(&mut self, limit: usize) -> Result<&'a [u8], SpeechError> {
        let len = self.u32()? as usize;
        if len > limit {
            return Err(SpeechError::protocol(
                "binary field exceeds limit",
                self.metadata,
            ));
        }
        self.take(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn response(event: i32, id: &str, payload: &[u8], compression: u8) -> Vec<u8> {
        let mut frame = vec![0x11, 0x94, 0x10 | compression, 0];
        frame.extend(event.to_be_bytes());
        frame.extend((id.len() as u32).to_be_bytes());
        frame.extend(id.as_bytes());
        frame.extend((payload.len() as u32).to_be_bytes());
        frame.extend(payload);
        frame
    }

    #[test]
    fn client_events_have_big_endian_ids_and_lengths() {
        let bytes = encode(
            TASK_REQUEST,
            Some("session"),
            &serde_json::json!({"text":"你好"}),
        );
        assert_eq!(&bytes[..8], &[0x11, 0x14, 0x10, 0, 0, 0, 0, 200]);
        assert_eq!(&bytes[8..12], &7u32.to_be_bytes());
        assert_eq!(&bytes[12..19], b"session");
        assert_eq!(
            &encode(START_CONNECTION, None, &serde_json::json!({}))[8..12],
            &2u32.to_be_bytes()
        );
    }

    #[test]
    fn rejects_every_truncation_without_panicking() {
        let bytes = response(SESSION_STARTED, "session", b"{}", 0);
        for end in 0..bytes.len() {
            assert!(decode(&bytes[..end], 1024, &ResponseMetadata::default()).is_err());
        }
        let frame = decode(&bytes, 1024, &ResponseMetadata::default()).unwrap();
        assert_eq!(frame.id.as_deref(), Some("session"));
        assert_eq!(
            frame.json(&ResponseMetadata::default()).unwrap(),
            serde_json::json!({})
        );
        let mut bad = bytes;
        bad[15] = 0xff;
        assert!(decode(&bad, 1024, &ResponseMetadata::default()).is_err());
    }

    #[test]
    fn bounded_gzip_decompression() {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&vec![b'a'; 4096]).unwrap();
        let compressed = encoder.finish().unwrap();
        let bytes = response(SESSION_STARTED, "session", &compressed, 1);
        assert!(decode(&bytes, 1024, &ResponseMetadata::default()).is_err());
        assert_eq!(
            decode(&bytes, 8192, &ResponseMetadata::default())
                .unwrap()
                .payload
                .len(),
            4096
        );
    }
}
