//! Audio: PipeWire null-sink monitor -> Opus -> UDP -> PipeWire.
//!
//! Host loads a virtual null sink `fenkvm-audio`, makes it the
//! default and moves existing sink-inputs onto it, so fenbox's
//! physical speaker stays silent while streaming (capturing the
//! physical sink's monitor played audio in the room and fed back
//! through kimlaptop). Client re-sends hello every 2 s as a
//! heartbeat; after 6 s of silence the host restores the previous
//! default sink, moves inputs back and unloads the null sink.
//! Capture is `pw-record --raw` on `fenkvm-audio.monitor`,
//! encodes 10 ms stereo frames (480 samples @ 48 kHz) with libopus
//! restricted-lowdelay at 128 kbps, one UDP datagram per frame:
//! seq u32 LE + Opus payload. Client decodes with a tiny reorder
//! buffer (max ~4 frames), PLC on gaps, writes raw s16 to
//! `pw-play --raw` stdin. No new crates: libopus via FFI,
//! pw-record/pw-play are the PipeWire tools already on Arch.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::net::UdpSocket;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const NULL_SINK: &str = "fenkvm-audio";
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(6);

pub const SAMPLE_RATE: i32 = 48000;
pub const CHANNELS: i32 = 2;
pub const FRAME_SAMPLES: usize = 480; // 10 ms
const FRAME_BYTES: usize = FRAME_SAMPLES * CHANNELS as usize * 2;
const MAX_PACKET: usize = 1500;

#[link(name = "opus")]
extern "C" {
    fn opus_encoder_create(fs: i32, channels: i32, application: i32, error: *mut i32) -> *mut c_void;
    fn opus_encode(enc: *mut c_void, pcm: *const i16, frame_size: i32, data: *mut u8, max_data_bytes: i32) -> i32;
    fn opus_encoder_ctl(enc: *mut c_void, request: i32, ...) -> i32;
    fn opus_encoder_destroy(enc: *mut c_void);
    fn opus_decoder_create(fs: i32, channels: i32, error: *mut i32) -> *mut c_void;
    fn opus_decode(dec: *mut c_void, data: *const u8, len: i32, pcm: *mut i16, frame_size: i32, decode_fec: i32) -> i32;
    fn opus_decoder_destroy(dec: *mut c_void);
}

const OPUS_APPLICATION_RESTRICTED_LOWDELAY: i32 = 2051;
const OPUS_SET_BITRATE_REQUEST: i32 = 4002;
const OPUS_SET_COMPLEXITY_REQUEST: i32 = 4010;
const OPUS_SET_INBAND_FEC_REQUEST: i32 = 4012;
const OPUS_SET_PACKET_LOSS_PERC_REQUEST: i32 = 4014;

fn err(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Other, msg.to_string())
}

fn runtime_env(cmd: &mut Command) {
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        cmd.env("XDG_RUNTIME_DIR", "/run/user/1000");
    }
}

fn pactl(args: &[&str]) -> io::Result<String> {
    let mut cmd = Command::new("pactl");
    runtime_env(&mut cmd);
    let out = cmd.args(args).output()?;
    if !out.status.success() {
        return Err(err(&format!(
            "pactl {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// (id, name) pairs from `pactl list sinks short`.
fn sinks() -> Vec<(String, String)> {
    pactl(&["list", "sinks", "short"])
        .map(|out| {
            out.lines()
                .filter_map(|l| {
                    let mut f = l.split('\t');
                    Some((f.next()?.to_string(), f.next()?.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Move every sink-input currently on `from` sink to `to` sink.
fn move_sink_inputs(from: &str, to: &str) {
    let Some((from_id, _)) = sinks().into_iter().find(|(_, n)| n == from) else {
        return;
    };
    if let Ok(out) = pactl(&["list", "sink-inputs", "short"]) {
        for line in out.lines() {
            let mut f = line.split('\t');
            if let (Some(id), Some(sink_id)) = (f.next(), f.next()) {
                if sink_id == from_id {
                    let _ = pactl(&["move-sink-input", id, to]);
                }
            }
        }
    }
}

/// Routing state to undo on disconnect.
struct RoutedSink {
    previous: String,
    module: Option<String>,
}

/// Load null sink (if needed), make it default, move live inputs
/// onto it so the physical speaker goes silent.
fn route_to_null_sink() -> io::Result<RoutedSink> {
    let current = pactl(&["get-default-sink"])?;
    // If a crashed session left the null sink as default, fall back
    // to the first real sink as the one to restore to.
    let previous = if current != NULL_SINK {
        current
    } else {
        sinks()
            .into_iter()
            .map(|(_, n)| n)
            .find(|n| n != NULL_SINK)
            .ok_or_else(|| err("no real sink to restore to"))?
    };
    let module = if sinks().iter().any(|(_, n)| n == NULL_SINK) {
        None
    } else {
        Some(pactl(&[
            "load-module",
            "module-null-sink",
            &format!("sink_name={NULL_SINK}"),
            "sink_properties=device.description=fenkvm-audio",
        ])?)
    };
    pactl(&["set-default-sink", NULL_SINK])?;
    move_sink_inputs(&previous, NULL_SINK);
    println!("fenkvm audio host routed {previous} -> {NULL_SINK} (speaker silent)");
    Ok(RoutedSink { previous, module })
}

fn restore_sink(routed: RoutedSink) {
    move_sink_inputs(NULL_SINK, &routed.previous);
    let _ = pactl(&["set-default-sink", &routed.previous]);
    if let Some(module) = routed.module {
        let _ = pactl(&["unload-module", &module]);
    }
    println!("fenkvm audio host restored default sink {}", routed.previous);
}

/// Stream host audio to `addr:port` until `generation` changes
/// (new hello) or capture ends.
pub fn host_stream(addr: &str, port: u16, generation: Arc<AtomicU64>, my_gen: u64) -> io::Result<()> {
    host_stream_bitrate(addr, port, generation, my_gen, 128)
}

pub fn host_stream_bitrate(addr: &str, port: u16, generation: Arc<AtomicU64>, my_gen: u64, bitrate_kbps: u32) -> io::Result<()> {
    let monitor = NULL_SINK.to_string();
    println!("fenkvm audio host capturing {monitor} -> {addr}:{port}");
    let mut cmd = Command::new("pw-record");
    runtime_env(&mut cmd);
    let mut child: Child = cmd
        .args([
            "--raw", "--rate", "48000", "--channels", "2",
            "--format", "s16", "--latency", "50ms",
            "--target", &monitor, "-P", "{ stream.capture.sink=true }", "-",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdout = child.stdout.take().unwrap();
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    let mut enc_err = 0i32;
    let enc = unsafe {
        opus_encoder_create(SAMPLE_RATE, CHANNELS, OPUS_APPLICATION_RESTRICTED_LOWDELAY, &mut enc_err)
    };
    if enc.is_null() || enc_err != 0 {
        let _ = child.kill();
        return Err(err("opus_encoder_create"));
    }
    unsafe {
        opus_encoder_ctl(enc, OPUS_SET_BITRATE_REQUEST, (bitrate_kbps * 1000) as i32);
        opus_encoder_ctl(enc, OPUS_SET_COMPLEXITY_REQUEST, 5i32);
        opus_encoder_ctl(enc, OPUS_SET_INBAND_FEC_REQUEST, 1i32);
        opus_encoder_ctl(enc, OPUS_SET_PACKET_LOSS_PERC_REQUEST, 5i32);
    }
    let mut pcm = vec![0u8; FRAME_BYTES];
    let mut packet = vec![0u8; 4 + MAX_PACKET];
    let mut seq: u32 = 0;
    let result = (|| -> io::Result<()> {
        loop {
            if generation.load(Ordering::Relaxed) != my_gen {
                return Ok(());
            }
            stdout.read_exact(&mut pcm)?;
            let samples: Vec<i16> = pcm
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]))
                .collect();
            let n = unsafe {
                opus_encode(enc, samples.as_ptr(), FRAME_SAMPLES as i32,
                    packet[4..].as_mut_ptr(), MAX_PACKET as i32)
            };
            if n < 0 {
                return Err(err("opus_encode"));
            }
            packet[..4].copy_from_slice(&seq.to_le_bytes());
            seq = seq.wrapping_add(1);
            let _ = sock.send_to(&packet[..4 + n as usize], (addr, port));
        }
    })();
    unsafe { opus_encoder_destroy(enc) };
    let _ = child.kill();
    let _ = child.wait();
    result
}

struct Session {
    ip: String,
    last_hello: Instant,
    routed: RoutedSink,
}

/// Audio host: hello starts a session (route to null sink +
/// capture); repeated hellos from the same client are heartbeats.
/// Watchdog restores the previous sink after HEARTBEAT_TIMEOUT.
pub fn host_auto(hello_port: u16, audio_port: u16) -> io::Result<()> {
    host_auto_bitrate(hello_port, audio_port, 128)
}

pub fn host_auto_bitrate(hello_port: u16, audio_port: u16, bitrate_kbps: u32) -> io::Result<()> {
    let sock = UdpSocket::bind(("0.0.0.0", hello_port))?;
    println!("fenkvm audio host waiting for hello on {hello_port}");
    let generation = Arc::new(AtomicU64::new(0));
    let session: Arc<Mutex<Option<Session>>> = Arc::new(Mutex::new(None));

    // Watchdog: client gone (release/crash) -> stop stream, restore.
    {
        let generation = generation.clone();
        let session = session.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(1));
            let expired = {
                let mut guard = session.lock().unwrap();
                match guard.as_ref() {
                    Some(s) if s.last_hello.elapsed() > HEARTBEAT_TIMEOUT => guard.take(),
                    _ => None,
                }
            };
            if let Some(s) = expired {
                generation.fetch_add(1, Ordering::Relaxed);
                restore_sink(s.routed);
            }
        });
    }

    let mut buf = [0u8; 64];
    loop {
        let (_, from) = sock.recv_from(&mut buf)?;
        let ip = from.ip().to_string();
        let mut guard = session.lock().unwrap();
        if let Some(s) = guard.as_mut() {
            if s.ip == ip {
                s.last_hello = Instant::now();
                continue;
            }
            // Different client: tear the old session down first.
            let old = guard.take().unwrap();
            generation.fetch_add(1, Ordering::Relaxed);
            restore_sink(old.routed);
        }
        let routed = match route_to_null_sink() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("fenkvm audio host route: {e}");
                continue;
            }
        };
        *guard = Some(Session {
            ip: ip.clone(),
            last_hello: Instant::now(),
            routed,
        });
        drop(guard);
        let my_gen = generation.fetch_add(1, Ordering::Relaxed) + 1;
        let gen = generation.clone();
        std::thread::spawn(move || {
            if let Err(e) = host_stream_bitrate(&ip, audio_port, gen, my_gen, bitrate_kbps) {
                eprintln!("fenkvm audio host stream: {e}");
            }
        });
    }
}

/// Audio client: bind UDP, decode Opus, play via pw-play.
/// Runs until playback pipe breaks.
pub fn client(port: u16) -> io::Result<()> {
    client_output(port, "default")
}

pub fn client_output(port: u16, output: &str) -> io::Result<()> {
    let sock = UdpSocket::bind(("0.0.0.0", port))?;
    sock.set_read_timeout(Some(std::time::Duration::from_millis(5)))?;
    let mut cmd = Command::new("pw-play");
    runtime_env(&mut cmd);
    let mut play_args = vec![
        "--raw", "--rate", "48000", "--channels", "2",
        "--format", "s16", "--latency", "80ms",
    ];
    if output != "default" && !output.is_empty() {
        play_args.push("--target");
        play_args.push(output);
    }
    play_args.push("-");
    let mut child: Child = cmd
        .args(&play_args)
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let mut dec_err = 0i32;
    let dec = unsafe { opus_decoder_create(SAMPLE_RATE, CHANNELS, &mut dec_err) };
    if dec.is_null() || dec_err != 0 {
        let _ = child.kill();
        return Err(err("opus_decoder_create"));
    }
    println!("fenkvm audio client listening {port} (opus)");
    let mut buf = [0u8; 4 + MAX_PACKET];
    let mut pending: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
    let mut expected: Option<u32> = None;
    let mut pcm = vec![0i16; FRAME_SAMPLES * CHANNELS as usize];
    let result = (|| -> io::Result<()> {
        loop {
            match sock.recv_from(&mut buf) {
                Ok((n, _)) if n > 4 => {
                    let seq = u32::from_le_bytes(buf[..4].try_into().unwrap());
                    if expected.is_none() {
                        expected = Some(seq);
                    }
                    // Drop late frames already played past.
                    if seq.wrapping_sub(expected.unwrap()) < 0x8000_0000 {
                        pending.insert(seq, buf[4..n].to_vec());
                    }
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut => {}
                Err(e) => return Err(e),
            }
            // Play everything contiguous; if buffer grows past
            // ~40 ms, PLC the gap instead of adding latency.
            loop {
                let exp = match expected {
                    Some(e) => e,
                    None => break,
                };
                if let Some(payload) = pending.remove(&exp) {
                    let n = unsafe {
                        opus_decode(dec, payload.as_ptr(), payload.len() as i32,
                            pcm.as_mut_ptr(), FRAME_SAMPLES as i32, 0)
                    };
                    if n > 0 {
                        write_pcm(&mut stdin, &pcm[..n as usize * CHANNELS as usize])?;
                    }
                    expected = Some(exp.wrapping_add(1));
                } else if pending.len() > 4 {
                    // Gap: packet-loss concealment frame.
                    let silence = vec![0i16; FRAME_SAMPLES * CHANNELS as usize];
                    write_pcm(&mut stdin, &silence)?;
                    expected = Some(exp.wrapping_add(1));
                } else {
                    break;
                }
            }
            // Stream restarted (seq jumped far): resync.
            if let (Some(exp), Some(&first)) = (expected, pending.keys().next()) {
                if first.wrapping_sub(exp) > 1000 {
                    expected = Some(first);
                }
            }
        }
    })();
    unsafe { opus_decoder_destroy(dec) };
    let _ = child.kill();
    result
}

fn write_pcm(w: &mut impl Write, samples: &[i16]) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    w.write_all(&bytes)
}
