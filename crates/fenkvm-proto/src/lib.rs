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
