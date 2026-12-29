//! Wire format: batches of raw evdev events, one UDP datagram per SYN frame.
//! Each event is 8 bytes: type u16, code u16, value i32 (little-endian).
//! Deliberately identical to the Python spike so both interoperate.

pub const TRACKPAD_PORT: u16 = 53321;
pub const KEYBOARD_PORT: u16 = 53322;
pub const VIDEO_PORT: u16 = 53323;
pub const AUDIO_PORT: u16 = 53325;
pub const AUDIO_HELLO_PORT: u16 = 53326;
pub const MOUSE_PORT: u16 = 53327;
pub const MIC_PORT: u16 = 53328;
pub const MIC_HELLO_PORT: u16 = 53329;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    pub typ: u16,
    pub code: u16,
    pub value: i32,
}

impl Event {
    pub fn encode_batch(events: &[Event], out: &mut Vec<u8>) {
        out.clear();
        for e in events {
            out.extend_from_slice(&e.typ.to_le_bytes());
            out.extend_from_slice(&e.code.to_le_bytes());
            out.extend_from_slice(&e.value.to_le_bytes());
        }
    }

    pub fn decode_batch(data: &[u8]) -> impl Iterator<Item = Event> + '_ {
        data.chunks_exact(8).map(|c| Event {
            typ: u16::from_le_bytes([c[0], c[1]]),
            code: u16::from_le_bytes([c[2], c[3]]),
            value: i32::from_le_bytes([c[4], c[5], c[6], c[7]]),
        })
    }
}

/// Client -> host video feedback, sent every second on the hello
/// port (VIDEO_PORT + 1) alongside heartbeats. Host adapts encoder
/// bitrate when auto bitrate is on (client flag or host config).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Feedback {
    pub auto: bool,
    pub loss_permille: u16,       // frames never completed / expected
    pub incomplete_permille: u16, // partial frames discarded / expected
    pub jitter_ms: f32,           // frame-interval deviation EMA
    pub fps: f32,                 // completed frames per second
    pub recv_kbps: u32,
}

impl Feedback {
    pub const MAGIC: &'static [u8; 4] = b"FKB1";

    pub fn encode(&self) -> [u8; 17] {
        let mut out = [0u8; 17];
        out[0..4].copy_from_slice(Self::MAGIC);
        out[4] = self.auto as u8;
        out[5..7].copy_from_slice(&self.loss_permille.to_le_bytes());
        out[7..9].copy_from_slice(&self.incomplete_permille.to_le_bytes());
        out[9..11].copy_from_slice(&((self.jitter_ms * 10.0) as u16).to_le_bytes());
        out[11..13].copy_from_slice(&((self.fps * 10.0) as u16).to_le_bytes());
        out[13..17].copy_from_slice(&self.recv_kbps.to_le_bytes());
        out
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < 17 || &data[0..4] != Self::MAGIC {
            return None;
        }
        Some(Self {
            auto: data[4] != 0,
            loss_permille: u16::from_le_bytes(data[5..7].try_into().ok()?),
            incomplete_permille: u16::from_le_bytes(data[7..9].try_into().ok()?),
            jitter_ms: u16::from_le_bytes(data[9..11].try_into().ok()?) as f32 / 10.0,
            fps: u16::from_le_bytes(data[11..13].try_into().ok()?) as f32 / 10.0,
            recv_kbps: u32::from_le_bytes(data[13..17].try_into().ok()?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feedback_roundtrip() {
        let fb = Feedback {
            auto: true,
            loss_permille: 42,
            incomplete_permille: 17,
            jitter_ms: 33.3,
            fps: 59.9,
            recv_kbps: 18_500,
        };
        let decoded = Feedback::decode(&fb.encode()).unwrap();
        assert!(decoded.auto);
        assert_eq!(decoded.loss_permille, 42);
        assert_eq!(decoded.incomplete_permille, 17);
        assert!((decoded.jitter_ms - 33.3).abs() < 0.1);
        assert!((decoded.fps - 59.9).abs() < 0.1);
        assert_eq!(decoded.recv_kbps, 18_500);
        assert!(Feedback::decode(b"fenkvm hello").is_none());
    }
}
