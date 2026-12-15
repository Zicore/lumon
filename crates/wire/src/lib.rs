//! Network protocol between the runner and the hub (ADR 0005, section 3, R7).
//!
//! Handwritten `prost` messages use Protobuf without generating code from `.proto` files. Stable
//! field numbers keep independently updated runners and apps compatible. Local `postcard` messages
//! in `mon-ipc` are reserved for processes from the same build.
//!
//! Frames use `length (u32, LE) | Protobuf`. Check the length against [`MAX_MESSAGE`] before
//! allocating. The [`convert`] module explicitly maps internal types to wire messages and enforces
//! limits on incoming data.

pub mod convert;
pub mod messages;
pub mod scan;

/// Protocol major version. The hub accepts only runners with a matching major version.
pub const PROTOCOL: u32 = 1;
/// Maximum message size in bytes (ADR 0005, section 4).
pub const MAX_MESSAGE: usize = 1024 * 1024;

/// Encodes a length-prefixed message, rejecting oversized messages before transmission.
pub fn encode(message: &impl prost::Message) -> Result<Vec<u8>, String> {
    let length = message.encoded_len();
    if length > MAX_MESSAGE {
        return Err(format!("message of {length} bytes, at most {MAX_MESSAGE}"));
    }
    let mut bytes = Vec::with_capacity(4 + length);
    bytes.extend_from_slice(&(length as u32).to_le_bytes());
    message
        .encode(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

/// Returns the message length from the prefix if valid.
pub fn body_length(prefix: [u8; 4], limit: usize) -> Option<usize> {
    let length = u32::from_le_bytes(prefix) as usize;
    (length <= limit.min(MAX_MESSAGE)).then_some(length)
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use super::*;
    use crate::messages::{HubBody, HubMessage, Reason, Refused, RunnerBody, RunnerMessage};

    #[test]
    fn framed_messages_round_trip_and_oversized_ones_are_refused() {
        let message = HubMessage {
            body: Some(HubBody::Refused(Refused {
                reason: Reason::Pending as i32,
                text: "waiting for confirmation".to_string(),
            })),
        };
        let bytes = encode(&message).unwrap();
        let length = body_length(bytes[..4].try_into().unwrap(), MAX_MESSAGE).unwrap();
        assert_eq!(length, bytes.len() - 4);
        assert_eq!(HubMessage::decode(&bytes[4..]).unwrap(), message);
        assert_eq!(
            body_length(((MAX_MESSAGE + 1) as u32).to_le_bytes(), MAX_MESSAGE),
            None
        );
        assert_eq!(body_length(100u32.to_le_bytes(), 64), None, "eigene Grenze");
        // Malformed input should return an error without panicking.
        assert!(RunnerMessage::decode(&[0xff, 0xff, 0xff][..]).is_err());
        let huge = RunnerMessage {
            body: Some(RunnerBody::Enroll(crate::messages::Enroll {
                token: vec![0; MAX_MESSAGE],
                ..Default::default()
            })),
        };
        assert!(encode(&huge).is_err());
    }

    #[test]
    fn an_unknown_reason_from_a_newer_hub_stays_readable() {
        let refused = Refused {
            reason: 99,
            text: String::new(),
        };
        let back = Refused::decode(refused.encode_to_vec().as_slice()).unwrap();
        assert!(Reason::try_from(back.reason).is_err());
    }
}
