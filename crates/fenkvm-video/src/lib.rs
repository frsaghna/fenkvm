//! Latest-frame-only video transport.
//!
//! The spike's latency grew because generic players queue stale
//! frames. Here every frame carries an id, chunks are capped under
//! tunnel MTU, and the receiver keeps only the newest complete
//! frame: a late frame is dropped, never displayed late.

use std::collections::HashMap;
use std::io::{self, Read};
use std::net::UdpSocket;
use std::process::{Child, Command, Stdio};

pub const MAX_PAYLOAD: usize = 1100; // under Tailscale 1280 MTU with headers
const HEADER: usize = 8;

pub struct Host {
    child: Child,
    frame_id: u32,
}

impl Host {
    /// Capture via wf-recorder (wlr-screencopy DMA-BUF, VAAPI H.264)
    /// as raw Annex B on stdout. Native capture replaces this later;
    /// transport and receiver stay the same.
    pub fn start() -> io::Result<Self> {
        Self::start_with("FENKVM1080", 25, 18, 60)
    }

    pub fn start_with(output: &str, bitrate_mbps: u32, qp: u32, fps: u32) -> io::Result<Self> {
        let child = Command::new("wf-recorder")
            .args([
                "-D", "-o", output, "-r", &fps.to_string(), "-c", "h264_vaapi", "-d", "/dev/dri/renderD128",
                "-p", "g=30", "-p", "bf=0", "-p", &format!("qp={qp}"),
                "-p", &format!("b={bitrate_mbps}M"), "-p", &format!("maxrate={bitrate_mbps}M"),
                "-p", &format!("bufsize={}M", (bitrate_mbps / 2).max(2)),
                "-m", "h264", "-f", "pipe:1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        Ok(Self { child, frame_id: 0 })
    }

    /// Stream access units to `addr` until capture ends.
    pub fn run(&mut self, addr: &str, port: u16) -> io::Result<()> {
        let never = std::sync::atomic::AtomicBool::new(false);
        self.run_with_stop(addr, port, &never)
    }

    /// Like `run`, but returns promptly when `stop` is set (client
    /// session ended) so the host can restart capture fresh on the
    /// next connect instead of streaming to a gone client forever.
    pub fn run_with_stop(&mut self, addr: &str, port: u16,
                         stop: &std::sync::atomic::AtomicBool) -> io::Result<()> {
        let sock = UdpSocket::bind("0.0.0.0:0")?;
        let mut out = self.child.stdout.take().expect("piped stdout");
        // Nonblocking pipe: poll stop flag between reads.
        unsafe {
            use std::os::unix::io::AsRawFd;
            let flags = libc::fcntl(out.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(out.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        let mut buf = vec![0u8; 65536];
        let mut pending: Vec<u8> = Vec::new();
        loop {
            if stop.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(());
            }
            match out.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    pending.extend_from_slice(&buf[..n]);
                    while let Some(pos) = find_next_frame(&pending) {
                        let frame: Vec<u8> = pending.drain(..pos).collect();
                        if frame.len() > 4 {
                            if self.frame_id < 5 || self.frame_id % 60 == 0 {
                                eprintln!("frame {} {}B", self.frame_id + 1, frame.len());
                            }
                            self.send_frame(&sock, addr, port, &frame)?;
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if let Ok(Some(status)) = self.child.try_wait() {
                        return Err(io::Error::new(io::ErrorKind::Other,
                            format!("wf-recorder exited: {status}")));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn send_frame(&mut self, sock: &UdpSocket, addr: &str, port: u16, frame: &[u8]) -> io::Result<()> {
        self.frame_id = self.frame_id.wrapping_add(1);
        let chunks: Vec<&[u8]> = frame.chunks(MAX_PAYLOAD).collect();
        let count = chunks.len() as u16;
        let mut pkt = vec![0u8; HEADER + MAX_PAYLOAD];
        for (i, chunk) in chunks.iter().enumerate() {
            pkt[0..4].copy_from_slice(&self.frame_id.to_le_bytes());
            pkt[4..6].copy_from_slice(&(i as u16).to_le_bytes());
            pkt[6..8].copy_from_slice(&count.to_le_bytes());
            pkt[HEADER..HEADER + chunk.len()].copy_from_slice(chunk);
            sock.send_to(&pkt[..HEADER + chunk.len()], (addr, port))?;
            if i % 32 == 31 {
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        }
        Ok(())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn find_next_frame(data: &[u8]) -> Option<usize> {
    // Next access unit starts at SPS (7), AUD (9), or a slice
    // (1/5) whose first_mb_in_slice ue(v) is 0 (first byte 0x80..).
    // wf-recorder emits no AUD, so slice detection is the workhorse.
    let mut i = 4;
    while i + 5 < data.len() {
        if data[i..i + 4] == [0, 0, 0, 1] {
            return Some(i);
        }
        i += 1;
    }
    None
}

struct Partial {
    count: u16,
    chunks: HashMap<u16, Vec<u8>>,
}

pub struct Receiver {
    sock: UdpSocket,
    partials: HashMap<u32, Partial>,
    newest_delivered: u32,
    pub dropped: u64,
}

impl Receiver {
    pub fn bind(port: u16) -> io::Result<Self> {
        let sock = UdpSocket::bind(("0.0.0.0", port))?;
        // 8 MiB receive buffer: keyframe bursts overflow the default.
        unsafe {
            use std::os::unix::io::AsRawFd;
            let size: libc::c_int = 8 * 1024 * 1024;
            libc::setsockopt(sock.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF,
                &size as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t);
        }
        Ok(Self {
            sock,
            partials: HashMap::new(),
            newest_delivered: 0,
            dropped: 0,
        })
    }

    /// Block until the next complete frame newer than any delivered.
    /// Incomplete older frames are discarded, never waited on.
    pub fn next_frame(&mut self) -> io::Result<Vec<u8>> {
        let mut buf = vec![0u8; HEADER + MAX_PAYLOAD + 64];
        loop {
            let (n, _) = self.sock.recv_from(&mut buf)?;
            if n <= HEADER { continue; }
            let frame_id = u32::from_le_bytes(buf[0..4].try_into().unwrap());
            let idx = u16::from_le_bytes(buf[4..6].try_into().unwrap());
            let count = u16::from_le_bytes(buf[6..8].try_into().unwrap());
            if frame_id <= self.newest_delivered { continue; }
            let partial = self.partials.entry(frame_id)
                .or_insert_with(|| Partial { count, chunks: HashMap::new() });
            partial.chunks.insert(idx, buf[HEADER..n].to_vec());
            if partial.chunks.len() == count as usize {
                let partial = self.partials.remove(&frame_id).unwrap();
                self.dropped += self.partials.len() as u64;
                self.partials.clear();
                self.newest_delivered = frame_id;
                let mut frame = Vec::new();
                for i in 0..count {
                    frame.extend_from_slice(&partial.chunks[&i]);
                }
                return Ok(frame);
            }
            // Bound memory: keep only the newest few partial frames.
            if self.partials.len() > 4 {
                let oldest = *self.partials.keys().min().unwrap();
                self.partials.remove(&oldest);
                self.dropped += 1;
            }
        }
    }
}
