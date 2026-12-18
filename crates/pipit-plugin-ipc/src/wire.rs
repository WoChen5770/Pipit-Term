use pipit_core::external_tools::{MAX_REQUEST_BYTES, TOOL_COMMUNICATION_VERSION, ToolId};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::HandoffError;

pub const MAX_CONTROL_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "role",
    content = "tool",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum PeerRole {
    Tool(ToolId),
    Workbench,
}

/// This handshake is deliberately free of endpoints and credentials.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerHello {
    pub communication_version: u32,
    pub request_id: Uuid,
    pub role: PeerRole,
}

impl PeerHello {
    pub fn validate(&self) -> Result<(), HandoffError> {
        if self.communication_version != TOOL_COMMUNICATION_VERSION {
            return Err(HandoffError::ProtocolMismatch);
        }
        if self.request_id.is_nil() {
            return Err(HandoffError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerHello {
    pub communication_version: u32,
    pub accepted: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "url",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum WorkbenchControl {
    Activate,
    OpenUrl(String),
}

impl WorkbenchControl {
    pub fn validate(&self) -> Result<(), HandoffError> {
        if let Self::OpenUrl(url) = self
            && (url.is_empty()
                || url.len() > MAX_CONTROL_BYTES
                || url.chars().any(char::is_control))
        {
            return Err(HandoffError::InvalidRequest);
        }
        Ok(())
    }
}

impl std::fmt::Debug for WorkbenchControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Activate => "Activate",
            Self::OpenUrl(_) => "OpenUrl([REDACTED])",
        })
    }
}

/// Length-prefixed bytes are zeroized after decoding, including on an error.
pub async fn read_frame_bytes<R: AsyncRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> Result<Zeroizing<Vec<u8>>, HandoffError> {
    let length = reader
        .read_u32_le()
        .await
        .map_err(|_| HandoffError::Unavailable)? as usize;
    if length == 0 || length > limit.min(MAX_REQUEST_BYTES) {
        return Err(HandoffError::InvalidRequest);
    }
    let mut bytes = Zeroizing::new(vec![0; length]);
    reader
        .read_exact(bytes.as_mut_slice())
        .await
        .map_err(|_| HandoffError::Unavailable)?;
    Ok(bytes)
}

pub async fn write_frame_bytes<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
) -> Result<(), HandoffError> {
    if bytes.is_empty() || bytes.len() > MAX_REQUEST_BYTES {
        return Err(HandoffError::InvalidRequest);
    }
    writer
        .write_u32_le(bytes.len() as u32)
        .await
        .map_err(|_| HandoffError::Unavailable)?;
    writer
        .write_all(bytes)
        .await
        .map_err(|_| HandoffError::Unavailable)?;
    writer
        .flush()
        .await
        .map_err(|_| HandoffError::Unavailable)?;
    Ok(())
}

pub async fn read_frame<T: DeserializeOwned, R: AsyncRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> Result<T, HandoffError> {
    let bytes = read_frame_bytes(reader, limit).await?;
    serde_json::from_slice(&bytes).map_err(|_| HandoffError::InvalidRequest)
}

pub async fn write_frame<T: Serialize, W: AsyncWrite + Unpin>(
    writer: &mut W,
    value: &T,
) -> Result<(), HandoffError> {
    let bytes =
        Zeroizing::new(serde_json::to_vec(value).map_err(|_| HandoffError::InvalidRequest)?);
    write_frame_bytes(writer, &bytes).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_reject_large_allocations_and_unknown_handshake_fields() {
        let (mut client, mut server) = tokio::io::duplex(64);
        client.write_u32_le(u32::MAX).await.unwrap();
        assert_eq!(
            read_frame_bytes(&mut server, MAX_REQUEST_BYTES)
                .await
                .unwrap_err(),
            HandoffError::InvalidRequest
        );
        assert!(serde_json::from_str::<PeerHello>(r#"{"communication_version":1,"request_id":"00000000-0000-0000-0000-000000000001","role":{"role":"workbench"},"password":"simulated"}"#).is_err());
    }

    #[tokio::test]
    async fn frames_are_independent_and_round_trip_without_command_line_handoff() {
        let (mut client, mut server) = tokio::io::duplex(1024);
        write_frame(
            &mut client,
            &ServerHello {
                communication_version: 1,
                accepted: true,
            },
        )
        .await
        .unwrap();
        let hello: ServerHello = read_frame(&mut server, 1024).await.unwrap();
        assert!(hello.accepted);
        assert_eq!(hello.communication_version, TOOL_COMMUNICATION_VERSION);
    }
}
