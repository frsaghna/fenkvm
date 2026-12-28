//! Raw input device streaming: grab evdev on the client, recreate the
//! device via uinput on the host. The host compositor sees a real
//! trackpad/keyboard — gestures and Fn keys work natively.
//!
//! Hard-won lesson from the spike: the virtual device's capability
//! bitmap must match the real device (ABS_MT_TOOL_TYPE, EV_MSC /
//! MSC_TIMESTAMP, INPUT_PROP_POINTER + INPUT_PROP_BUTTONPAD) or
//! libinput silently ignores it.

use fenkvm_proto::Event;
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::unix::io::AsRawFd;

const EVIOCGRAB: libc::c_ulong = 0x40044590;
const UI_SET_EVBIT: libc::c_ulong = 0x40045564;
const UI_SET_KEYBIT: libc::c_ulong = 0x40045565;
const UI_SET_RELBIT: libc::c_ulong = 0x40045566;
const UI_SET_ABSBIT: libc::c_ulong = 0x40045567;
const UI_SET_MSCBIT: libc::c_ulong = 0x40045568;
const UI_SET_PROPBIT: libc::c_ulong = 0x4004556e;
const UI_ABS_SETUP: libc::c_ulong = 0x401c5504;
const UI_DEV_SETUP: libc::c_ulong = 0x405c5503;
const UI_DEV_CREATE: libc::c_ulong = 0x5501;

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub name: String,
    pub path: String,
    /// Capability bitmaps from /proc (hex words), for mouse detection.
    pub ev: String,
    pub key: String,
    pub rel: String,
    pub abs: String,
}

/// Bitmap strings are space-separated hex words, last word = bits 0..63.
fn has_bit(bitmap: &str, bit: usize) -> bool {
    let words: Vec<&str> = bitmap.split_whitespace().collect();
    let idx = words.len().saturating_sub(1 + bit / 64);
    if words.is_empty() || bit / 64 >= words.len() { return false; }
    u64::from_str_radix(words[idx], 16).map_or(false, |w| w >> (bit % 64) & 1 == 1)
}

/// Find input devices by capability: trackpads expose ABS_MT_POSITION_X,
/// keyboards expose KEY_A..KEY_Z. Parsed from /proc/bus/input/devices.
pub fn list_devices() -> io::Result<Vec<DeviceInfo>> {
    let text = std::fs::read_to_string("/proc/bus/input/devices")?;
    let mut out = Vec::new();
    for block in text.split("\n\n") {
        let name = block.lines().find_map(|l| l.strip_prefix("N: Name="))
            .map(|s| s.trim_matches('"').to_string());
        let handler = block.lines().find_map(|l| l.strip_prefix("H: Handlers="))
            .and_then(|h| h.split_whitespace().find(|w| w.starts_with("event")).map(str::to_string));
        let cap = |prefix: &str| block.lines()
            .find_map(|l| l.strip_prefix(prefix)).unwrap_or("").trim().to_string();
        if let (Some(name), Some(ev)) = (name, handler) {
            out.push(DeviceInfo {
                name, path: format!("/dev/input/{ev}"),
                ev: cap("B: EV="), key: cap("B: KEY="),
                rel: cap("B: REL="), abs: cap("B: ABS="),
            });
        }
    }
    Ok(out)
}

pub fn find_trackpad() -> io::Result<DeviceInfo> {
    list_devices()?.into_iter()
        .find(|d| d.name.to_lowercase().contains("touchpad") || d.name.to_lowercase().contains("trackpad"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no trackpad found"))
}

/// Relative mouse by capability: REL_X/Y + REL_WHEEL + BTN_LEFT, no
/// ABS_MT (touchpad). Excludes virtual devices (zeiger/airpad/fenkvm)
/// and touchpad PS/2 fallback companions (ELAN "... Mouse", REL=3,
/// no wheel) — grabbing those would fight the trackpad stream.
pub fn find_mouse() -> Option<DeviceInfo> {
    list_devices().ok()?.into_iter().find(|d| {
        let n = d.name.to_lowercase();
        !n.contains("touchpad") && !n.contains("trackpad")
            && !n.contains("virtual") && !n.contains("zeiger")
            && !n.contains("airpad") && !n.contains("fenkvm")
            && has_bit(&d.rel, 0) && has_bit(&d.rel, 1) // REL_X, REL_Y
            && has_bit(&d.rel, 8) // REL_WHEEL
            && has_bit(&d.key, 0x110) // BTN_LEFT
            && !has_bit(&d.abs, 0x35) // no ABS_MT_POSITION_X
    })
}

pub fn find_keyboard() -> io::Result<DeviceInfo> {
    list_devices()?.into_iter()
        .find(|d| d.name.to_lowercase().contains("keyboard"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no keyboard found"))
}

/// Grabbed evdev device; grab releases on drop.
pub struct Grabbed {
    file: std::fs::File,
}

impl Grabbed {
    pub fn open(path: &str) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).open(path)?;
        let rc = unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGRAB, 1) };
        if rc < 0 { return Err(io::Error::last_os_error()); }
        Ok(Self { file })
    }

    /// Read one SYN frame of events.
    pub fn read_frame(&mut self, buf: &mut [u8], events: &mut Vec<Event>) -> io::Result<()> {
        events.clear();
        loop {
            let n = self.file.read(buf)?;
            for chunk in buf[..n].chunks_exact(24) {
                let typ = u16::from_le_bytes([chunk[16], chunk[17]]);
                let code = u16::from_le_bytes([chunk[18], chunk[19]]);
                let value = i32::from_le_bytes([chunk[20], chunk[21], chunk[22], chunk[23]]);
                events.push(Event { typ, code, value });
                if typ == 0 { return Ok(()); }
            }
        }
    }
}

impl Drop for Grabbed {
    fn drop(&mut self) {
        unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCGRAB, 0) };
    }
}

/// Virtual uinput device on the host.
pub struct Virtual {
    file: std::fs::File,
}

fn ioctl(fd: i32, req: libc::c_ulong, arg: libc::c_ulong) -> io::Result<()> {
    let rc = unsafe { libc::ioctl(fd, req, arg) };
    if rc < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

impl Virtual {
    fn base(name: &str) -> io::Result<Self> { Self::base_ev(name, &[0, 1, 3, 4]) }

    fn base_ev(name: &str, evs: &[u64]) -> io::Result<Self> {
        let file = OpenOptions::new().write(true).open("/dev/uinput")?;
        let fd = file.as_raw_fd();
        for &ev in evs { ioctl(fd, UI_SET_EVBIT, ev)?; }
        ioctl(fd, UI_SET_MSCBIT, 5)?; // MSC_TIMESTAMP
        ioctl(fd, UI_SET_MSCBIT, 4)?; // MSC_SCAN
        let mut setup = [0u8; 92];
        setup[0..2].copy_from_slice(&0x03u16.to_le_bytes()); // BUS_USB
        setup[2..4].copy_from_slice(&0x04f3u16.to_le_bytes());
        setup[4..6].copy_from_slice(&0x316cu16.to_le_bytes());
        setup[6..8].copy_from_slice(&1u16.to_le_bytes());
        setup[8..8 + name.len()].copy_from_slice(name.as_bytes());
        let rc = unsafe { libc::ioctl(fd, UI_DEV_SETUP, setup.as_ptr()) };
        if rc < 0 { return Err(io::Error::last_os_error()); }
        Ok(Self { file })
    }

    pub fn trackpad(name: &str, max_x: i32, max_y: i32, res: i32) -> io::Result<Self> {
        let dev = Self::base(name)?;
        let fd = dev.file.as_raw_fd();
        ioctl(fd, UI_SET_PROPBIT, 0)?; // INPUT_PROP_POINTER
        ioctl(fd, UI_SET_PROPBIT, 2)?; // INPUT_PROP_BUTTONPAD
        for key in [0x110u64, 0x111, 0x112, 0x14a, 0x145, 0x14d, 0x14e, 0x14f] {
            ioctl(fd, UI_SET_KEYBIT, key)?;
        }
        // ABS_X, ABS_Y, MT_SLOT, MT_POSITION_X/Y, MT_TOOL_TYPE, MT_TRACKING_ID
        let abs: [(u16, i32, i32, i32); 7] = [
            (0x00, 0, max_x, res), (0x01, 0, max_y, res),
            (0x2f, 0, 4, 0), (0x35, 0, max_x, res), (0x36, 0, max_y, res),
            (0x37, 0, 1, 0), (0x39, 0, 65535, 0),
        ];
        for (code, min, max, resolution) in abs {
            ioctl(fd, UI_SET_ABSBIT, code as u64)?;
            let mut s = [0u8; 28];
            s[0..2].copy_from_slice(&code.to_le_bytes());
            s[8..12].copy_from_slice(&min.to_le_bytes());
            s[12..16].copy_from_slice(&max.to_le_bytes());
            s[24..28].copy_from_slice(&resolution.to_le_bytes());
            let rc = unsafe { libc::ioctl(fd, UI_ABS_SETUP, s.as_ptr()) };
            if rc < 0 { return Err(io::Error::last_os_error()); }
        }
        ioctl(fd, UI_DEV_CREATE, 0)?;
        Ok(dev)
    }

    pub fn mouse(name: &str) -> io::Result<Self> {
        // SYN KEY REL MSC — no ABS, or libinput may classify oddly.
        let dev = Self::base_ev(name, &[0, 1, 2, 4])?;
        let fd = dev.file.as_raw_fd();
        ioctl(fd, UI_SET_PROPBIT, 0)?; // INPUT_PROP_POINTER
        for key in 0x110u64..=0x117 { // BTN_LEFT..BTN_TASK
            ioctl(fd, UI_SET_KEYBIT, key)?;
        }
        // REL_X, REL_Y, REL_HWHEEL, REL_WHEEL, hi-res wheels
        for rel in [0u64, 1, 6, 8, 11, 12] {
            ioctl(fd, UI_SET_RELBIT, rel)?;
        }
        ioctl(fd, UI_DEV_CREATE, 0)?;
        Ok(dev)
    }

    pub fn keyboard(name: &str) -> io::Result<Self> {
        let dev = Self::base(name)?;
        let fd = dev.file.as_raw_fd();
        for code in 0..0x300u64 {
            let _ = ioctl(fd, UI_SET_KEYBIT, code);
        }
        ioctl(fd, UI_DEV_CREATE, 0)?;
        Ok(dev)
    }

    pub fn write_events(&mut self, events: impl Iterator<Item = Event>) -> io::Result<()> {
        let mut out = Vec::with_capacity(24 * 16);
        for e in events {
            out.extend_from_slice(&[0u8; 16]);
            out.extend_from_slice(&e.typ.to_le_bytes());
            out.extend_from_slice(&e.code.to_le_bytes());
            out.extend_from_slice(&e.value.to_le_bytes());
        }
        self.file.write_all(&out)
    }
}
