//! Audio: PipeWire null-sink monitor -> Opus -> UDP -> PipeWire.
//!
//! Host loads a virtual null sink `fenkvm-audio`, makes it the
//! default and moves existing sink-inputs onto it, so fenbox's
//! physical speaker stays silent while streaming (capturing the
//! physical sink's monitor played audio in the room and fed back
//! through kimlaptop). Client re-sends hello every 2 s as a
//! heartbeat; after 6 s of silence the host restores the previous
//! default sink, moves inputs back and unloads the null sink.
//! Output is exclusive: if the user changes the host default
//! sink mid-session (e.g. picks the physical speaker in the
//! bar), that choice wins — inputs move there and the client
//! stream stops, so audio never plays on both machines.
//! Picking `fenkvm-audio` as default again resumes streaming.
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
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const NULL_SINK: &str = "fenkvm-audio";
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(6);
/// Monotonic across capture respawns (output switch back to
/// client, session restart): resetting seq to 0 made the client
/// drop every frame as "late" against its old expected seq.
static SEQ: AtomicU32 = AtomicU32::new(1_000_000_000);

pub const SAMPLE_RATE: i32 = 48000;
pub const CHANNELS: i32 = 2;
pub const FRAME_SAMPLES: usize = 480; // 10 ms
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
    println!("fenkvm audio host capturing {NULL_SINK} -> {addr}:{port}");
    capture_encode(addr, port, CHANNELS, bitrate_kbps, NULL_SINK, true,
        Some((generation, my_gen)))
}

/// Capture `target` with pw-record, Opus-encode, send seq+payload
/// datagrams. capture_sink=true records a sink's monitor (host
/// audio); false records a real source (client mic) — never a
/// monitor, so forwarded host audio cannot loop back into the mic.
fn capture_encode(addr: &str, port: u16, channels: i32, bitrate_kbps: u32,
                  target: &str, capture_sink: bool,
                  generation: Option<(Arc<AtomicU64>, u64)>) -> io::Result<()> {
    let channels_s = channels.to_string();
    let mut rec_args = vec![
        "--raw", "--rate", "48000", "--channels", &channels_s,
        "--format", "s16", "--latency", "50ms", "--target", target,
    ];
    if capture_sink {
        rec_args.push("-P");
        rec_args.push("{ stream.capture.sink=true }");
    }
    rec_args.push("-");
    let mut cmd = Command::new("pw-record");
    runtime_env(&mut cmd);
    let mut child: Child = cmd
        .args(&rec_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdout = child.stdout.take().unwrap();
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    let mut enc_err = 0i32;
    let enc = unsafe {
        opus_encoder_create(SAMPLE_RATE, channels, OPUS_APPLICATION_RESTRICTED_LOWDELAY, &mut enc_err)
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
    let mut pcm = vec![0u8; FRAME_SAMPLES * channels as usize * 2];
    let mut packet = vec![0u8; 4 + MAX_PACKET];
    let result = (|| -> io::Result<()> {
        loop {
            if let Some((generation, my_gen)) = &generation {
                if generation.load(Ordering::Relaxed) != *my_gen {
                    return Ok(());
                }
            }
            stdout.read_exact(&mut pcm)?;
            // Re-check after a possibly blocking read: a stopped
            // stream must not emit one stray packet on wake.
            if let Some((generation, my_gen)) = &generation {
                if generation.load(Ordering::Relaxed) != *my_gen {
                    return Ok(());
                }
            }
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
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            packet[..4].copy_from_slice(&seq.to_le_bytes());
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
    /// True while the user has picked a host sink (bar) as
    /// default: audio plays there only, client stream stopped.
    local_output: bool,
}

fn spawn_stream(ip: String, audio_port: u16, generation: Arc<AtomicU64>,
                bitrate_kbps: u32) {
    let my_gen = generation.fetch_add(1, Ordering::Relaxed) + 1;
    std::thread::spawn(move || {
        if let Err(e) = host_stream_bitrate(&ip, audio_port, generation, my_gen, bitrate_kbps) {
            eprintln!("fenkvm audio host stream: {e}");
        }
    });
}

/// Audio host: hello starts a session (route to null sink +
/// capture); repeated hellos from the same client are heartbeats.
/// Watchdog restores the previous sink after HEARTBEAT_TIMEOUT
/// and keeps output exclusive if the user changes the host
/// default sink mid-session.
pub fn host_auto(hello_port: u16, audio_port: u16) -> io::Result<()> {
    host_auto_bitrate(hello_port, audio_port, 128)
}

pub fn host_auto_bitrate(hello_port: u16, audio_port: u16, bitrate_kbps: u32) -> io::Result<()> {
    let sock = UdpSocket::bind(("0.0.0.0", hello_port))?;
    println!("fenkvm audio host waiting for hello on {hello_port}");
    let generation = Arc::new(AtomicU64::new(0));
    let session: Arc<Mutex<Option<Session>>> = Arc::new(Mutex::new(None));

    // Watchdog: client gone (release/crash) -> stop stream,
    // restore. Default-sink change -> exclusive output switch.
    {
        let generation = generation.clone();
        let session = session.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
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
                continue;
            }
            // Snapshot, then check the live default sink.
            let snap = {
                let guard = session.lock().unwrap();
                guard.as_ref().map(|s| (s.ip.clone(), s.local_output, s.routed.previous.clone()))
            };
            let Some((ip, local, previous)) = snap else { continue };
            let Ok(default) = pactl(&["get-default-sink"]) else { continue };
            if !local && default != NULL_SINK {
                // User picked a host sink in the bar: respect it.
                // Move every input there and stop the client
                // stream so only that sink plays.
                let mut guard = session.lock().unwrap();
                if let Some(s) = guard.as_mut() {
                    if s.ip == ip && !s.local_output {
                        s.local_output = true;
                        s.routed.previous = default.clone();
                        generation.fetch_add(1, Ordering::Relaxed);
                        move_sink_inputs(NULL_SINK, &default);
                        println!("fenkvm audio host output -> {default} (host only, client muted)");
                    }
                }
            } else if local && default == NULL_SINK {
                // User picked fenkvm-audio again: resume client.
                let resume = {
                    let mut guard = session.lock().unwrap();
                    match guard.as_mut() {
                        Some(s) if s.ip == ip && s.local_output => {
                            s.local_output = false;
                            move_sink_inputs(&previous, NULL_SINK);
                            println!("fenkvm audio host output -> {NULL_SINK} (client only, host silent)");
                            true
                        }
                        _ => false,
                    }
                };
                if resume {
                    spawn_stream(ip, audio_port, generation.clone(), bitrate_kbps);
                }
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
            local_output: false,
        });
        drop(guard);
        spawn_stream(ip, audio_port, generation.clone(), bitrate_kbps);
    }
}

/// Audio client: bind UDP, decode Opus, play via pw-play.
/// Runs until playback pipe breaks.
pub fn client(port: u16) -> io::Result<()> {
    client_output(port, "default")
}

pub fn client_output(port: u16, output: &str) -> io::Result<()> {
    decode_play(port, output, CHANNELS, None)
}

/// Receive seq+Opus datagrams, decode, play via pw-play into
/// `output` sink ("default" or a sink name). With a generation,
/// returns when it changes (session teardown kills pw-play).
fn decode_play(port: u16, output: &str, channels: i32,
               generation: Option<(Arc<AtomicU64>, u64)>) -> io::Result<()> {
    let sock = UdpSocket::bind(("0.0.0.0", port))?;
    sock.set_read_timeout(Some(std::time::Duration::from_millis(5)))?;
    let channels_s = channels.to_string();
    let mut cmd = Command::new("pw-play");
    runtime_env(&mut cmd);
    let mut play_args = vec![
        "--raw", "--rate", "48000", "--channels", &channels_s,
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
    let dec = unsafe { opus_decoder_create(SAMPLE_RATE, channels, &mut dec_err) };
    if dec.is_null() || dec_err != 0 {
        let _ = child.kill();
        return Err(err("opus_decoder_create"));
    }
    println!("fenkvm audio decode listening {port} (opus, {channels}ch -> {output})");
    let mut buf = [0u8; 4 + MAX_PACKET];
    let mut pending: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
    let mut expected: Option<u32> = None;
    let mut last_played = Instant::now();
    let mut pcm = vec![0i16; FRAME_SAMPLES * channels as usize];
    let result = (|| -> io::Result<()> {
        loop {
            if let Some((generation, my_gen)) = &generation {
                if generation.load(Ordering::Relaxed) != *my_gen {
                    return Ok(());
                }
            }
            match sock.recv_from(&mut buf) {
                Ok((n, _)) if n > 4 => {
                    let seq = u32::from_le_bytes(buf[..4].try_into().unwrap());
                    if expected.is_none() {
                        expected = Some(seq);
                    }
                    // Stream restarted with seq reset (host service
                    // restart): seq far behind expected after a
                    // silence gap is a new stream, not a late frame.
                    let behind = expected.unwrap().wrapping_sub(seq);
                    if behind > 100 && behind < 0x8000_0000
                        && last_played.elapsed() > Duration::from_millis(300) {
                        pending.clear();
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
                        write_pcm(&mut stdin, &pcm[..n as usize * channels as usize])?;
                    }
                    expected = Some(exp.wrapping_add(1));
                    last_played = Instant::now();
                } else if pending.len() > 4 {
                    // Gap: packet-loss concealment frame.
                    let silence = vec![0i16; FRAME_SAMPLES * channels as usize];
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
    let _ = child.wait();
    result
}

fn write_pcm(w: &mut impl Write, samples: &[i16]) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    w.write_all(&bytes)
}

// ----------------------------------------------------------------
// Mic forwarding (reverse direction): client mic -> Opus -> host
// virtual source `fenkvm-mic` that host apps can select.
//
// Feedback safety: client captures the real default *source*
// (never a .monitor), host plays into a dedicated null sink
// `fenkvm-mic-sink` that is NOT the default sink and NOT routed
// anywhere audible; a remap-source exposes its monitor as the
// selectable `fenkvm-mic` source. It is deliberately not made
// the default source, so host apps only hear the mic when the
// user picks it — and an app echoing mic into the fenkvm-audio
// stream (which the client plays on speakers) stays opt-in.
// Hello heartbeat like audio: 6 s silence unloads both modules.

pub const MIC_SINK: &str = "fenkvm-mic-sink";
pub const MIC_SOURCE: &str = "fenkvm-mic";
const MIC_CHANNELS: i32 = 1;
const MIC_BITRATE_KBPS: u32 = 64;

/// (id, name) pairs from `pactl list <kind> short`.
fn pactl_list(kind: &str) -> Vec<(String, String)> {
    pactl(&["list", kind, "short"])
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

/// Module id whose argument contains `needle` (crash leftovers).
fn find_module(needle: &str) -> Option<String> {
    pactl(&["list", "modules", "short"]).ok().and_then(|out| {
        out.lines().find_map(|l| {
            let mut f = l.split('\t');
            let id = f.next()?;
            let _name = f.next()?;
            let arg = f.next().unwrap_or("");
            arg.contains(needle).then(|| id.to_string())
        })
    })
}

struct MicSource {
    sink_module: Option<String>,
    remap_module: Option<String>,
}

/// Load null sink + remap source so apps see `fenkvm-mic`.
fn create_mic_source() -> io::Result<MicSource> {
    let sink_module = if pactl_list("sinks").iter().any(|(_, n)| n == MIC_SINK) {
        find_module(&format!("sink_name={MIC_SINK}"))
    } else {
        Some(pactl(&[
            "load-module", "module-null-sink",
            &format!("sink_name={MIC_SINK}"),
            "sink_properties=device.description=fenkvm-mic-sink",
        ])?)
    };
    let remap_module = if pactl_list("sources").iter().any(|(_, n)| n == MIC_SOURCE) {
        find_module(&format!("source_name={MIC_SOURCE}"))
    } else {
        Some(pactl(&[
            "load-module", "module-remap-source",
            &format!("master={MIC_SINK}.monitor"),
            &format!("source_name={MIC_SOURCE}"),
            "source_properties=device.description=fenkvm-mic",
        ])?)
    };
    println!("fenkvm mic host virtual source {MIC_SOURCE} ready (select it in apps)");
    Ok(MicSource { sink_module, remap_module })
}

fn destroy_mic_source(mic: MicSource) {
    // Remap first, then the sink it monitors.
    if let Some(m) = mic.remap_module {
        let _ = pactl(&["unload-module", &m]);
    }
    if let Some(m) = mic.sink_module {
        let _ = pactl(&["unload-module", &m]);
    }
    println!("fenkvm mic host virtual source removed");
}

struct MicSession {
    ip: String,
    last_hello: Instant,
    source: MicSource,
}

/// Mic host: hello creates the virtual source and starts the
/// Opus receiver; heartbeats keep it, 6 s silence removes it.
pub fn mic_host_auto(hello_port: u16, mic_port: u16) -> io::Result<()> {
    let sock = UdpSocket::bind(("0.0.0.0", hello_port))?;
    println!("fenkvm mic host waiting for hello on {hello_port}");
    let generation = Arc::new(AtomicU64::new(0));
    let session: Arc<Mutex<Option<MicSession>>> = Arc::new(Mutex::new(None));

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
                destroy_mic_source(s.source);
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
            let old = guard.take().unwrap();
            generation.fetch_add(1, Ordering::Relaxed);
            destroy_mic_source(old.source);
        }
        let source = match create_mic_source() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("fenkvm mic host create source: {e}");
                continue;
            }
        };
        *guard = Some(MicSession { ip, last_hello: Instant::now(), source });
        drop(guard);
        let my_gen = generation.fetch_add(1, Ordering::Relaxed) + 1;
        let gen = generation.clone();
        std::thread::spawn(move || {
            if let Err(e) = decode_play(mic_port, MIC_SINK, MIC_CHANNELS, Some((gen, my_gen))) {
                eprintln!("fenkvm mic host receiver: {e}");
            }
        });
    }
}

/// Mic client: capture the real default source (mic), Opus mono,
/// stream to host. Refuses monitor sources (feedback loop).
pub fn mic_client(host: &str, mic_port: u16) -> io::Result<()> {
    let source = pactl(&["get-default-source"])?;
    if source.ends_with(".monitor") || source.starts_with("fenkvm") {
        return Err(err(&format!(
            "default source {source} is a monitor/virtual source, refusing mic capture (feedback)")));
    }
    println!("fenkvm mic client capturing {source} -> {host}:{mic_port}");
    capture_encode(host, mic_port, MIC_CHANNELS, MIC_BITRATE_KBPS,
        &source, false, None)
}
