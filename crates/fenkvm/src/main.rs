mod config;
mod egl_presenter;
mod setup;
mod tui;

use fenkvm_input::{find_keyboard, find_mouse, find_trackpad, list_devices, Grabbed, Virtual};
use fenkvm_proto::{Event, KEYBOARD_PORT, MOUSE_PORT, TRACKPAD_PORT};
use std::net::UdpSocket;

fn usage() -> ! {
    eprintln!("fenkvm — LAN KVM that feels native\n\n\
        fenkvm setup [--role host|client]  detect role, write config, autostart\n\
        fenkvm tui                     dashboard + settings\n\
        fenkvm status                  config + service status\n\
        fenkvm config                  print config path + contents\n\
        fenkvm connect [host-ip]       video+audio+input (config default)\n\
        fenkvm devices                 list input devices\n\
        fenkvm host                    receive trackpad+keyboard+mouse (run on PC)\n\
        fenkvm client <host-ip>        send trackpad+keyboard+mouse (run on laptop)\n\
        both Shift keys releases the client");
    std::process::exit(2);
}

fn host() -> std::io::Result<()> {
    let mut trackpad = Virtual::trackpad("fenkvm trackpad", 3520, 1945, 31)?;
    let mut keyboard = Virtual::keyboard("fenkvm keyboard")?;
    let mut mouse = Virtual::mouse("fenkvm mouse")?;
    let tp_sock = UdpSocket::bind(("0.0.0.0", TRACKPAD_PORT))?;
    let kb_sock = UdpSocket::bind(("0.0.0.0", KEYBOARD_PORT))?;
    let mouse_sock = UdpSocket::bind(("0.0.0.0", MOUSE_PORT))?;
    kb_sock.set_nonblocking(true)?;
    mouse_sock.set_nonblocking(true)?;
    println!("fenkvm host listening (trackpad {TRACKPAD_PORT}, keyboard {KEYBOARD_PORT}, mouse {MOUSE_PORT})");
    let mut buf = [0u8; 65536];
    loop {
        if let Ok((n, _)) = kb_sock.recv_from(&mut buf) {
            keyboard.write_events(Event::decode_batch(&buf[..n]))?;
        }
        while let Ok((n, _)) = mouse_sock.recv_from(&mut buf) {
            mouse.write_events(Event::decode_batch(&buf[..n]))?;
        }
        tp_sock.set_read_timeout(Some(std::time::Duration::from_millis(2)))?;
        if let Ok((n, _)) = tp_sock.recv_from(&mut buf) {
            trackpad.write_events(Event::decode_batch(&buf[..n]))?;
        }
    }
}

fn client(host: &str) -> std::io::Result<()> {
    client_opts(host, true, true, true)
}

fn client_opts(host: &str, use_trackpad: bool, use_keyboard: bool, use_mouse: bool) -> std::io::Result<()> {
    let tp = find_trackpad()?;
    let kb = find_keyboard()?;
    println!("trackpad: {} ({})", tp.name, tp.path);
    println!("keyboard: {} ({})", kb.name, kb.path);
    let mouse = if use_mouse { find_mouse() } else { None };
    match &mouse {
        Some(m) => println!("mouse: {} ({})", m.name, m.path),
        None if use_mouse => println!("mouse: none found (trackpad only)"),
        None => println!("mouse: disabled in config"),
    }
    // Let the launching Enter key release first, else the compositor
    // key-repeat timer keeps firing Enter into the local terminal
    // because it never sees the release (we grabbed it).
    std::thread::sleep(std::time::Duration::from_millis(400));
    if !use_trackpad && !use_keyboard && mouse.is_none() {
        println!("input disabled in config; parking");
        loop { std::thread::sleep(std::time::Duration::from_secs(3600)); }
    }
    let mut tp_dev = if use_trackpad { Some(Grabbed::open(&tp.path)?) } else { None };
    let mouse_dev = match &mouse {
        Some(m) => match Grabbed::open(&m.path) {
            Ok(d) => Some(d),
            Err(e) => { eprintln!("mouse grab failed ({e}), continuing without"); None }
        },
        None => None,
    };
    let mut kb_dev = Grabbed::open(&kb.path)?;
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    println!("grabbed; both Shift keys = release");
    let tp_sock = sock.try_clone()?;
    let tp_host = host.to_string();
    std::thread::spawn(move || {
        let Some(mut tp_dev) = tp_dev else { return };
        let mut buf = [0u8; 24 * 64];
        let mut events = Vec::new();
        let mut wire = Vec::new();
        while tp_dev.read_frame(&mut buf, &mut events).is_ok() {
            Event::encode_batch(&events, &mut wire);
            let _ = tp_sock.send_to(&wire, (tp_host.as_str(), TRACKPAD_PORT));
        }
    });
    if let Some(mut mouse_dev) = mouse_dev {
        let mouse_sock = sock.try_clone()?;
        let mouse_host = host.to_string();
        std::thread::spawn(move || {
            let mut buf = [0u8; 24 * 64];
            let mut events = Vec::new();
            let mut wire = Vec::new();
            while mouse_dev.read_frame(&mut buf, &mut events).is_ok() {
                Event::encode_batch(&events, &mut wire);
                let _ = mouse_sock.send_to(&wire, (mouse_host.as_str(), MOUSE_PORT));
            }
        });
    }
    let mut buf = [0u8; 24 * 64];
    let mut events = Vec::new();
    let mut wire = Vec::new();
    let mut shifts = std::collections::HashSet::new();
    // Swallow the Enter that launched us until it is released or
    // another key is pressed. read_frame blocks, so a time window
    // does not work: repeats arrive whenever the key repeats.
    let mut swallow_enter = true;
    loop {
        kb_dev.read_frame(&mut buf, &mut events)?;
        if swallow_enter {
            let enter_up = events.iter().any(|e| e.typ == 1 && e.code == 28 && e.value == 0);
            let other_key = events.iter().any(|e| e.typ == 1 && e.code != 28 && e.value == 1);
            events.retain(|e| !(e.typ == 1 && e.code == 28));
            if enter_up || other_key { swallow_enter = false; }
            if events.iter().all(|e| e.typ == 0) { continue; }
        }
        for e in &events {
            if e.typ == 1 && (e.code == 42 || e.code == 54) {
                if e.value != 0 { shifts.insert(e.code); } else { shifts.remove(&e.code); }
            }
        }
        if shifts.len() == 2 {
            // All keys up on host so nothing sticks (Enter spam),
            // then reset local trackpad in Hyprland (libinput state).
            for _ in 0..2 {
                for chunk in (0..0x300u16).collect::<Vec<_>>().chunks(100) {
                    let ups: Vec<Event> = chunk.iter()
                        .map(|&code| Event { typ: 1, code, value: 0 }).collect();
                    Event::encode_batch(&ups, &mut wire);
                    let _ = sock.send_to(&wire, (host, KEYBOARD_PORT));
                }
            }
            // Mouse buttons up so no click sticks on host.
            let ups: Vec<Event> = (0x110u16..=0x117)
                .map(|code| Event { typ: 1, code, value: 0 }).collect();
            Event::encode_batch(&ups, &mut wire);
            let _ = sock.send_to(&wire, (host, MOUSE_PORT));
            println!("release combo; ungrabbing");
            // libinput keeps stuck finger state after ungrab. Toggle
            // must happen AFTER this process exits and releases the
            // grab, so spawn a detached helper that waits, then toggles.
            let dev = tp.name.to_lowercase().replace(' ', "-").replace(':', "-");
            let script = format!(
                "sleep 0.7; export XDG_RUNTIME_DIR=/run/user/1000; \
                 export HYPRLAND_INSTANCE_SIGNATURE=$(ls /run/user/1000/hypr | head -1); \
                 hyprctl eval 'hl.device({{name=\"{dev}\", enabled=false}})' >/dev/null; \
                 sleep 0.4; \
                 hyprctl eval 'hl.device({{name=\"{dev}\", enabled=true}})' >/dev/null");
            let _ = std::process::Command::new("setsid")
                .args(["bash", "-c", &script])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            // Hard exit: SDL/VAAPI teardown races crash on release.
            unsafe { libc::_exit(0) }
        }
        if use_keyboard {
            Event::encode_batch(&events, &mut wire);
            sock.send_to(&wire, (host, KEYBOARD_PORT))?;
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let result = match args.get(1).map(String::as_str) {
        Some("devices") => list_devices().map(|ds| {
            for d in ds { println!("{}  {}", d.path, d.name); }
        }),
        Some("host") => host(),
        Some("video-host") => match args.get(2) {
            Some(h) => video_host(h),
            None => usage(),
        },
        Some("video-client") => video_client(None),
        Some("setup") => setup::setup(&args[2..]),
        Some("tui") => match tui::run() {
            Ok(tui::TuiExit::Connect) => connect(config::Config::load().connect_addr()),
            Ok(tui::TuiExit::Quit) => Ok(()),
            Err(e) => Err(e),
        },
        Some("status") => {
            for line in setup::status_lines() { println!("{line}"); }
            Ok(())
        }
        Some("config") => {
            let cfg = config::Config::load();
            println!("# {}", config::Config::path().display());
            print!("{}", cfg.to_toml());
            Ok(())
        }
        Some("audio-host") => fenkvm_audio::host_auto_bitrate(
            fenkvm_proto::AUDIO_HELLO_PORT, fenkvm_proto::AUDIO_PORT,
            config::Config::load().audio_bitrate_kbps),
        Some("audio-client") => fenkvm_audio::client_output(
            fenkvm_proto::AUDIO_PORT, &config::Config::load().audio_output),
        Some("mic-host") => fenkvm_audio::mic_host_auto(
            fenkvm_proto::MIC_HELLO_PORT, fenkvm_proto::MIC_PORT),
        Some("mic-client") => match args.get(2) {
            Some(h) => {
                let hello = UdpSocket::bind("0.0.0.0:0")
                    .expect("bind mic hello socket");
                let host = h.to_string();
                std::thread::spawn(move || loop {
                    let _ = hello.send_to(b"fenkvm mic hello",
                        (host.as_str(), fenkvm_proto::MIC_HELLO_PORT));
                    std::thread::sleep(std::time::Duration::from_secs(2));
                });
                fenkvm_audio::mic_client(h, fenkvm_proto::MIC_PORT)
            }
            None => usage(),
        },
        Some("connect") => {
            let cfg = config::Config::load();
            let addr = args.get(2).map(String::as_str).unwrap_or_else(|| cfg.connect_addr());
            connect(addr)
        }
        Some("client") => match args.get(2) {
            Some(h) => client(h),
            None => usage(),
        },
        _ => usage(),
    };
    if let Err(e) = result {
        eprintln!("fenkvm: {e}");
        std::process::exit(1);
    }
}

// --- Hyprland helpers (host display lifecycle) ---
//
// Boot lifecycle rule: never disable the physical panel until the
// headless capture target exists and is verified. Headless outputs
// do not survive reboot, so a hello after boot must create
// FENKVM1080 first; previously the panel was disabled anyway,
// wf-recorder died on the missing output, the process exited and
// took the restore watchdog with it, leaving the panel off.

fn hyprctl(args: &[&str]) -> Option<String> {
    let runtime = std::env::var("XDG_RUNTIME_DIR")
        .unwrap_or_else(|_| format!("/run/user/{}", unsafe { libc::getuid() }));
    let mut cmd = std::process::Command::new("hyprctl");
    cmd.args(args).env("XDG_RUNTIME_DIR", &runtime);
    // Service env has no HYPRLAND_INSTANCE_SIGNATURE; discover it
    // fresh each call (it changes when Hyprland restarts).
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        if let Ok(entries) = std::fs::read_dir(format!("{runtime}/hypr")) {
            if let Some(sig) = entries.flatten().next() {
                cmd.env("HYPRLAND_INSTANCE_SIGNATURE", sig.file_name());
            }
        }
    }
    match cmd.output() {
        Ok(out) if out.status.success() => {
            Some(String::from_utf8_lossy(&out.stdout).to_string())
        }
        Ok(out) => {
            eprintln!("hyprctl {} failed: {}", args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim());
            None
        }
        Err(e) => {
            eprintln!("hyprctl {} failed: {e}", args.join(" "));
            None
        }
    }
}

fn hypr_eval(lua: &str) -> bool {
    hyprctl(&["eval", lua]).is_some()
}

/// Monitor names from `hyprctl monitors` (enabled only) or
/// `hyprctl monitors all` (including disabled).
fn monitor_names(all: bool) -> Vec<String> {
    let args: &[&str] = if all { &["monitors", "all"] } else { &["monitors"] };
    hyprctl(args)
        .map(|out| out.lines()
            .filter_map(|l| l.strip_prefix("Monitor "))
            .filter_map(|l| l.split_whitespace().next().map(String::from))
            .collect())
        .unwrap_or_default()
}

fn wait_monitor(name: &str, present: bool, tries: u32) -> bool {
    for _ in 0..tries {
        if monitor_names(false).iter().any(|m| m == name) == present {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    monitor_names(false).iter().any(|m| m == name) == present
}

/// Create the headless capture output if missing (reboot) and
/// verify it is present and enabled before returning true.
fn ensure_headless(cfg: &config::Config) -> bool {
    let name = &cfg.headless_output;
    if !monitor_names(true).iter().any(|m| m == name) {
        println!("fenkvm video host creating headless output {name}");
        if hyprctl(&["output", "create", "headless", name]).is_none() {
            return false;
        }
        if !wait_monitor(name, true, 12) {
            eprintln!("fenkvm video host headless {name} did not appear");
            return false;
        }
    }
    let lua = format!(
        "hl.monitor({{output=\"{name}\", mode=\"1920x1080@60\", position=\"1600x0\", scale=1, disabled=false}})");
    if !hypr_eval(&lua) {
        return false;
    }
    if wait_monitor(name, true, 12) {
        true
    } else {
        eprintln!("fenkvm video host headless {name} not enabled after configure");
        false
    }
}

fn workspace_rules(monitor: &str) {
    let lua = format!("for i=1,9 do hl.workspace_rule({{workspace=tostring(i), monitor=\"{monitor}\"}}) end");
    hypr_eval(&lua);
}


/// Existing numbered workspaces 1-9 and which monitor each is on,
/// parsed from `hyprctl workspaces` text (no serde in this crate).
fn parse_workspaces(out: &str) -> Vec<(i32, String)> {
    out.lines().filter_map(|l| {
        let rest = l.strip_prefix("workspace ")?;
        let (id, rest) = rest.split_once(' ')?;
        let id: i32 = id.parse().ok()?;
        if !(1..=9).contains(&id) { return None; }
        let monitor = rest.split(" on monitor ").nth(1)?
            .trim().trim_end_matches(':').to_string();
        Some((id, monitor))
    }).collect()
}

fn existing_workspaces() -> Vec<(i32, String)> {
    hyprctl(&["workspaces"]).map(|o| parse_workspaces(&o)).unwrap_or_default()
}

fn active_workspace() -> Option<i32> {
    let out = hyprctl(&["activeworkspace"])?;
    parse_workspaces(&out).first().map(|(id, _)| *id)
}

/// Move existing workspaces 1-9 from `from` to `to` and put focus
/// on `to` showing the previously active workspace. Rules alone
/// only affect future workspaces; existing ones (and focus, and
/// shell surfaces anchored to the focused monitor) stay behind,
/// which left the quickshell launcher opening on the invisible
/// headless output after release.
fn transfer_workspaces(from: &str, to: &str) {
    let active = active_workspace();
    workspace_rules(to);
    // Move inactive first, active last, so focus lands naturally.
    let mut ids: Vec<i32> = existing_workspaces().into_iter()
        .filter(|(_, m)| m == from).map(|(id, _)| id).collect();
    ids.sort_by_key(|id| Some(*id) == active);
    for id in &ids {
        let lua = format!(
            "hl.dispatch(hl.dsp.workspace.move({{workspace=\"{id}\", monitor=\"{to}\"}}))");
        hypr_eval(&lua);
    }
    if !ids.is_empty() {
        println!("fenkvm video host moved workspaces {ids:?} {from} -> {to}");
    }
    let focus = format!("hl.dispatch(hl.dsp.focus({{monitor=\"{to}\"}}))");
    hypr_eval(&focus);
    if let Some(id) = active.filter(|id| (1..=9).contains(id)) {
        let lua = format!("hl.dispatch(hl.dsp.focus({{workspace=\"{id}\"}}))");
        hypr_eval(&lua);
    }
}

fn dpms(action: &str, monitor: &str) {
    let lua = format!("hl.dsp.dpms({{ action = \"{action}\", monitor = \"{monitor}\" }})");
    hyprctl(&["dispatch", &lua]);
}

/// Restore the physical panel and verify it came back; retry,
/// because a panel left off is the worst failure mode here.
fn restore_physical(cfg: &config::Config) {
    for attempt in 1..=5 {
        match cfg.display_behavior.as_str() {
            "disable" => {
                let lua = format!(
                    "hl.monitor({{output=\"{}\", mode=\"1600x900@60\", position=\"0x0\", scale=1, disabled=false}})",
                    cfg.physical_output);
                hypr_eval(&lua);
            }
            _ => {}
        }
        dpms("on", &cfg.physical_output);
        if wait_monitor(&cfg.physical_output, true, 4) {
            transfer_workspaces(&cfg.headless_output, &cfg.physical_output);
            println!("fenkvm video host panel on (verified)");
            return;
        }
        eprintln!("fenkvm video host panel restore attempt {attempt} not verified, retrying");
    }
    eprintln!("fenkvm video host WARNING panel restore not verified");
}

static TERMINATE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_terminate(_sig: libc::c_int) {
    TERMINATE.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// QP paired with an auto-bitrate step: lower bitrate needs a
/// higher QP or rate control fights itself and text smears anyway.
fn auto_qp(bitrate_kbps: u32) -> u32 {
    let mbps = bitrate_kbps as f32 / 1000.0;
    (18.0 + (20.0 - mbps).max(0.0) * 0.6).round().clamp(18.0, 30.0) as u32
}

/// Auto-bitrate AIMD step: drop fast on loss/jitter/fps collapse,
/// recover +25% only after 8 clean seconds. Returns the factor to
/// apply (if any) and the updated clean streak.
fn auto_factor(loss: f32, jitter_ms: f32, fps_ratio: f32,
               clean_streak: u32, current_kbps: u32, max_kbps: u32)
               -> (Option<f32>, u32) {
    if loss >= 0.10 || jitter_ms >= 120.0 || fps_ratio < 0.4 {
        (Some(0.55), 0)
    } else if loss >= 0.04 || jitter_ms >= 60.0 || fps_ratio < 0.65 {
        (Some(0.75), 0)
    } else if loss >= 0.02 || jitter_ms >= 30.0 {
        (Some(0.90), 0)
    } else if loss < 0.005 && jitter_ms < 15.0 && fps_ratio > 0.9 {
        let streak = clean_streak + 1;
        if streak >= 8 && current_kbps < max_kbps {
            (Some(1.25), 0)
        } else {
            (None, streak)
        }
    } else {
        (None, 0)
    }
}

fn video_host(addr: &str) -> std::io::Result<()> {
    if addr != "auto" {
        let cfg = config::Config::load();
        if !ensure_headless(&cfg) {
            return Err(std::io::Error::new(std::io::ErrorKind::Other,
                "headless capture output unavailable"));
        }
        println!("fenkvm video host -> {addr}:{}", fenkvm_proto::VIDEO_PORT);
        return fenkvm_video::Host::start_with(&cfg.headless_output, cfg.bitrate_mbps, cfg.qp, cfg.fps)?
            .run(addr, fenkvm_proto::VIDEO_PORT);
    }
    // Wait for a client hello so autostart needs no fixed IP.
    // Client re-sends hello every 2s as heartbeat. Watchdog thread
    // owns display lifecycle: on first hello create+verify the
    // headless output, only then disable the physical panel; after
    // 6s heartbeat silence (release or client crash) stop the
    // stream and restore the panel. Main thread streams and
    // restarts capture if wf-recorder dies, so a capture failure
    // can never kill the watchdog and strand the panel off.
    unsafe {
        libc::signal(libc::SIGTERM, on_terminate as usize);
        libc::signal(libc::SIGINT, on_terminate as usize);
    }
    // Self-heal a panel left disabled by a crashed previous run.
    {
        let cfg = config::Config::load();
        if cfg.display_behavior == "disable"
            && !monitor_names(false).iter().any(|m| m == &cfg.physical_output)
            && monitor_names(true).iter().any(|m| m == &cfg.physical_output)
        {
            println!("fenkvm video host physical panel left disabled, restoring");
            restore_physical(&cfg);
        }
    }
    let sock = UdpSocket::bind(("0.0.0.0", fenkvm_proto::VIDEO_PORT + 1))?;
    sock.set_read_timeout(Some(std::time::Duration::from_secs(1)))?;
    println!("fenkvm video host waiting for hello on {}", fenkvm_proto::VIDEO_PORT + 1);
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let watchdog_stop = stop.clone();
    // Auto bitrate shared state: watchdog decides from client
    // feedback, streaming loop restarts the encoder at the new rate.
    let restart_capture = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bitrate_kbps = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(25_000));
    let auto_active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watchdog_restart = restart_capture.clone();
    let watchdog_bitrate = bitrate_kbps.clone();
    let watchdog_auto = auto_active.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 64];
        let mut last: Option<std::time::Instant> = None;
        let mut session = false;
        let mut last_change: Option<std::time::Instant> = None;
        let mut clean_streak: u32 = 0;
        loop {
            if TERMINATE.load(std::sync::atomic::Ordering::SeqCst) {
                watchdog_stop.store(true, std::sync::atomic::Ordering::SeqCst);
                if session {
                    restore_physical(&config::Config::load());
                }
                std::process::exit(0);
            }
            match sock.recv_from(&mut buf) {
                Ok((n, from)) => {
                    last = Some(std::time::Instant::now());
                    if !session {
                        let cfg = config::Config::load();
                        // Verify capture target BEFORE touching the
                        // physical panel. On failure stay inactive;
                        // the next heartbeat retries.
                        if !ensure_headless(&cfg) {
                            eprintln!("fenkvm video host hello ignored: no capture target, panel untouched");
                            continue;
                        }
                        transfer_workspaces(&cfg.physical_output, &cfg.headless_output);
                        match cfg.display_behavior.as_str() {
                            "disable" => {
                                let lua = format!("hl.monitor({{output=\"{}\", disabled=true}})", cfg.physical_output);
                                hypr_eval(&lua);
                                if !wait_monitor(&cfg.physical_output, false, 8) {
                                    eprintln!("fenkvm video host physical panel disable not verified");
                                }
                            }
                            "dpms" => dpms("off", &cfg.physical_output),
                            _ => {}
                        }
                        session = true;
                        watchdog_bitrate.store(cfg.bitrate_mbps * 1000,
                            std::sync::atomic::Ordering::SeqCst);
                        watchdog_auto.store(cfg.auto_bitrate,
                            std::sync::atomic::Ordering::SeqCst);
                        last_change = None;
                        clean_streak = 0;
                        watchdog_stop.store(false, std::sync::atomic::Ordering::SeqCst);
                        println!("fenkvm video host panel off");
                        let _ = tx.send(from.ip().to_string());
                    } else if let Some(fb) = fenkvm_proto::Feedback::decode(&buf[..n]) {
                        // Auto bitrate AIMD: drop fast on loss/jitter,
                        // recover slow after a clean streak. Either
                        // side's config can enable it; feedback always
                        // arrives so toggling works live.
                        let cfg = config::Config::load();
                        let effective_auto = fb.auto || cfg.auto_bitrate;
                        let was_auto = watchdog_auto.swap(effective_auto,
                            std::sync::atomic::Ordering::SeqCst);
                        let max_kbps = (cfg.bitrate_mbps * 1000).max(2_000);
                        let current = watchdog_bitrate.load(
                            std::sync::atomic::Ordering::SeqCst);
                        if !effective_auto {
                            clean_streak = 0;
                            if was_auto && current != cfg.bitrate_mbps * 1000 {
                                watchdog_bitrate.store(cfg.bitrate_mbps * 1000,
                                    std::sync::atomic::Ordering::SeqCst);
                                watchdog_restart.store(true,
                                    std::sync::atomic::Ordering::SeqCst);
                                println!("fenkvm auto bitrate off, back to {} Mbps",
                                    cfg.bitrate_mbps);
                            }
                            continue;
                        }
                        let loss = fb.loss_permille.max(fb.incomplete_permille) as f32 / 1000.0;
                        let fps_ratio = if cfg.fps > 0 { fb.fps / cfg.fps as f32 } else { 1.0 };
                        let (factor, streak) = auto_factor(
                            loss, fb.jitter_ms, fps_ratio,
                            clean_streak, current, max_kbps);
                        clean_streak = streak;
                        if let Some(factor) = factor {
                            let target = ((current as f32 * factor) as u32)
                                .clamp(2_000, max_kbps);
                            let cooldown = if factor < 1.0 { 3 } else { 8 };
                            let cooled = last_change.map_or(true,
                                |t| t.elapsed().as_secs() >= cooldown);
                            let big_enough = target.abs_diff(current)
                                >= (current / 10).max(500);
                            if cooled && big_enough && target != current {
                                watchdog_bitrate.store(target,
                                    std::sync::atomic::Ordering::SeqCst);
                                watchdog_restart.store(true,
                                    std::sync::atomic::Ordering::SeqCst);
                                last_change = Some(std::time::Instant::now());
                                println!("fenkvm auto bitrate {:.1} -> {:.1} Mbps \
                                    (loss {:.1}% jitter {:.0}ms fps {:.0})",
                                    current as f32 / 1000.0, target as f32 / 1000.0,
                                    loss * 100.0, fb.jitter_ms, fb.fps);
                            }
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {
                    if session
                        && last.map_or(false, |t| t.elapsed() > std::time::Duration::from_secs(6))
                    {
                        watchdog_stop.store(true, std::sync::atomic::Ordering::SeqCst);
                        session = false;
                        restore_physical(&config::Config::load());
                        println!("fenkvm video host panel restored (heartbeat timeout)");
                    }
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_secs(1)),
            }
        }
    });
    let mut frame_id: u32 = 0;
    loop {
        let ip = match rx.recv() {
            Ok(ip) => ip,
            Err(_) => return Ok(()),
        };
        // Stream until session ends (stop) ; restart capture if it
        // dies mid-session instead of exiting with the watchdog.
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            let cfg = config::Config::load();
            if !ensure_headless(&cfg) {
                eprintln!("fenkvm video host capture target missing, retrying");
                std::thread::sleep(std::time::Duration::from_secs(1));
                continue;
            }
            restart_capture.store(false, std::sync::atomic::Ordering::SeqCst);
            let auto = auto_active.load(std::sync::atomic::Ordering::SeqCst);
            let kbps = if auto {
                bitrate_kbps.load(std::sync::atomic::Ordering::SeqCst)
            } else {
                cfg.bitrate_mbps * 1000
            };
            let qp = if auto { auto_qp(kbps) } else { cfg.qp };
            println!("fenkvm video host -> {ip}:{} ({:.1} Mbps qp{qp} auto={auto})",
                fenkvm_proto::VIDEO_PORT, kbps as f32 / 1000.0);
            match fenkvm_video::Host::start_with_kbps(
                &cfg.headless_output, kbps, qp, cfg.fps, frame_id) {
                Ok(mut host) => {
                    if let Err(e) = host.run_with_stop(
                        &ip, fenkvm_proto::VIDEO_PORT, &stop, &restart_capture) {
                        eprintln!("fenkvm video host stream ended: {e}");
                    }
                    frame_id = host.frame_id();
                }
                Err(e) => eprintln!("fenkvm video host capture start failed: {e}"),
            }
            if restart_capture.load(std::sync::atomic::Ordering::SeqCst)
                && !stop.load(std::sync::atomic::Ordering::SeqCst) {
                // Encoder restart at the new auto-bitrate rate; brief
                // freeze, fresh SPS/IDR, frame_id continues.
                continue;
            }
            if !stop.load(std::sync::atomic::Ordering::SeqCst) {
                eprintln!("fenkvm video host capture died mid-session, restarting");
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
    }
}

fn video_client(host: Option<String>) -> std::io::Result<()> {
    use ffmpeg_next::sys::*;
    use std::ffi::CString;
    unsafe { ffmpeg_next::sys::av_log_set_level(ffmpeg_next::sys::AV_LOG_QUIET) };
    ffmpeg_next::init().map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(8);
    std::thread::spawn(move || {
        let mut receiver = match fenkvm_video::Receiver::bind(fenkvm_proto::VIDEO_PORT) {
            Ok(r) => r,
            Err(e) => { eprintln!("bind: {e}"); return; }
        };
        // Auto-bitrate feedback: diff receiver stats every second
        // and report loss/incomplete/jitter to the host hello port.
        // Always sent; host decides from either side's config.
        let feedback_sock = UdpSocket::bind("0.0.0.0:0").ok();
        let auto = config::Config::load().auto_bitrate;
        let mut prev = receiver.stats();
        let mut prev_at = std::time::Instant::now();
        let mut empty_streak: u32 = 0;
        loop {
            match receiver.next_frame() {
                Ok(frame) => { let _ = tx.send(frame); }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => return,
            }
            if prev_at.elapsed() >= std::time::Duration::from_secs(1) {
                if let (Some(sock), Some(host)) = (&feedback_sock, &host) {
                    let now = std::time::Instant::now();
                    let secs = now.duration_since(prev_at).as_secs_f32();
                    let cur = receiver.stats();
                    let completed = cur.completed - prev.completed;
                    let dropped = cur.dropped - prev.dropped;
                    let expected = if cur.highest_seen >= prev.highest_seen {
                        (cur.highest_seen - prev.highest_seen) as u64
                    } else {
                        completed + dropped
                    };
                    let (loss, incomplete) = if expected > 0 {
                        empty_streak = 0;
                        (((expected.saturating_sub(completed)) * 1000 / expected).min(1000) as u16,
                         (dropped * 1000 / expected).min(1000) as u16)
                    } else if cur.completed > 0 {
                        // Stream started then stalled: report heavy
                        // loss only after 2 empty seconds so an
                        // encoder restart freeze does not spiral.
                        empty_streak += 1;
                        if empty_streak >= 2 { (500, 500) } else { (0, 0) }
                    } else {
                        (0, 0)
                    };
                    let fb = fenkvm_proto::Feedback {
                        auto,
                        loss_permille: loss,
                        incomplete_permille: incomplete,
                        jitter_ms: cur.jitter_ms,
                        fps: completed as f32 / secs,
                        recv_kbps: ((cur.bytes - prev.bytes) as f32 * 8.0
                            / secs / 1000.0) as u32,
                    };
                    let _ = sock.send_to(&fb.encode(),
                        (host.as_str(), fenkvm_proto::VIDEO_PORT + 1));
                    prev = cur;
                    prev_at = now;
                } else {
                    prev = receiver.stats();
                    prev_at = std::time::Instant::now();
                }
            }
        }
    });
    // VAAPI hardware decode in-process (Moonlight path), no pipe.
    let codec = unsafe { avcodec_find_decoder(AVCodecID::AV_CODEC_ID_H264) };
    if codec.is_null() { return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "h264")); }
    let ctx = unsafe { avcodec_alloc_context3(codec) };
    let mut hw_ctx: *mut AVBufferRef = std::ptr::null_mut();
    let device = CString::new("/dev/dri/renderD128").unwrap();
    let ret = unsafe {
        av_hwdevice_ctx_create(&mut hw_ctx, AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
            device.as_ptr(), std::ptr::null_mut(), 0)
    };
    if ret < 0 { return Err(std::io::Error::new(std::io::ErrorKind::Other, "vaapi device")); }
    unsafe {
        (*ctx).hw_device_ctx = av_buffer_ref(hw_ctx);
        (*ctx).get_format = Some(get_vaapi_format);
        (*ctx).thread_count = 1;
        // Surfaces held by presenter/compositor cannot be reused.
        (*ctx).extra_hw_frames = 8;
        if avcodec_open2(ctx, codec, std::ptr::null_mut()) < 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::Other, "codec open"));
        }
    }
    let (w, h) = (1920u32, 1080u32);
    // EGLImage DMA-BUF presenter first (zero-copy); SDL NV12 upload
    // remains as fallback when EGL import is unavailable.
    enum Presenter {
        Egl(egl_presenter::EglPresenter),
        Sdl {
            canvas: sdl2::render::Canvas<sdl2::video::Window>,
            texture: sdl2::render::Texture<'static>,
            events: sdl2::EventPump,
            // Texture borrows creator; leaked creator keeps it valid
            // for process lifetime (hard _exit on release anyway).
            _creator: Box<sdl2::render::TextureCreator<sdl2::video::WindowContext>>,
        },
    }
    let cfg = config::Config::load();
    let mut presenter = match egl_presenter::EglPresenter::new_opts(w, h, cfg.vsync, cfg.fullscreen) {
        Ok(p) => {
            println!("fenkvm presenter: EGLImage DMA-BUF (zero-copy)");
            Presenter::Egl(p)
        }
        Err(e) => {
            eprintln!("EGL presenter unavailable ({e}), SDL fallback");
            sdl2::hint::set("SDL_RENDER_SCALE_QUALITY", "linear");
            let sdl = sdl2::init().map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
            let video = sdl.video().map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
            let window = video.window("fenkvm", w, h)
                .position_centered().resizable().build()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
            let canvas = window.into_canvas().accelerated().build()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
            let creator = Box::new(canvas.texture_creator());
            let texture = unsafe {
                let creator_ref: &'static sdl2::render::TextureCreator<sdl2::video::WindowContext> =
                    &*(&*creator as *const _);
                creator_ref.create_texture_streaming(sdl2::pixels::PixelFormatEnum::NV12, w, h)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?
            };
            let events = sdl.event_pump()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
            Presenter::Sdl { canvas, texture, events, _creator: creator }
        }
    };
    println!("fenkvm video client listening {} (vaapi)", fenkvm_proto::VIDEO_PORT);
    let packet = unsafe { av_packet_alloc() };
    let frame = unsafe { av_frame_alloc() };
    let sw_frame = unsafe { av_frame_alloc() };
    // Previous decoded frame kept alive one extra present: its
    // surface may still be sampled after swap.
    let mut prev_frame: *mut AVFrame = std::ptr::null_mut();
    loop {
        match &mut presenter {
            Presenter::Egl(p) => {
                if !p.pump() { return Ok(()); }
            }
            Presenter::Sdl { events, .. } => {
                for event in events.poll_iter() {
                    if matches!(event, sdl2::event::Event::Quit { .. }) { return Ok(()); }
                }
            }
        }
        let data = match rx.recv_timeout(std::time::Duration::from_millis(8)) {
            Ok(d) => d,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "receiver")),
        };
        unsafe {
            av_packet_unref(packet);
            if av_new_packet(packet, data.len() as i32) < 0 { continue; }
            std::ptr::copy_nonoverlapping(data.as_ptr(), (*packet).data, data.len());
            if avcodec_send_packet(ctx, packet) < 0 { continue; }
            while avcodec_receive_frame(ctx, frame) == 0 {
                let fw = (*frame).width as u32;
                let fh = (*frame).height as u32;
                let presented = match &mut presenter {
                    Presenter::Egl(p) => p.present(frame, fw, fh).is_ok(),
                    Presenter::Sdl { .. } => false,
                };
                if presented {
                    if !prev_frame.is_null() {
                        av_frame_free(&mut prev_frame);
                    }
                    prev_frame = av_frame_clone(frame);
                    continue;
                }
                // SDL fallback path (also used if EGL present fails).
                if let Presenter::Sdl { canvas, texture, .. } = &mut presenter {
                    av_frame_unref(sw_frame);
                    (*sw_frame).format = AVPixelFormat::AV_PIX_FMT_NV12 as i32;
                    if av_hwframe_transfer_data(sw_frame, frame, 0) < 0 { continue; }
                    let stride = (*sw_frame).linesize[0] as usize;
                    let uv_stride = (*sw_frame).linesize[1] as usize;
                    let mut buf = vec![0u8; (w * h * 3 / 2) as usize];
                    for row in 0..h as usize {
                        let src = (*sw_frame).data[0].add(row * stride);
                        std::ptr::copy_nonoverlapping(src, buf.as_mut_ptr().add(row * w as usize), w as usize);
                    }
                    for row in 0..(h / 2) as usize {
                        let src = (*sw_frame).data[1].add(row * uv_stride);
                        std::ptr::copy_nonoverlapping(src,
                            buf.as_mut_ptr().add((w * h) as usize + row * w as usize), w as usize);
                    }
                    texture.update(None, &buf, w as usize)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
                    canvas.copy(texture, None, None)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
                    canvas.present();
                } else {
                    eprintln!("EGL present failed, frame dropped");
                }
            }
        }
    }
}

unsafe extern "C" fn get_vaapi_format(
    _ctx: *mut ffmpeg_next::sys::AVCodecContext,
    formats: *const ffmpeg_next::sys::AVPixelFormat,
) -> ffmpeg_next::sys::AVPixelFormat {
    use ffmpeg_next::sys::AVPixelFormat;
    let mut p = formats;
    while *p != AVPixelFormat::AV_PIX_FMT_NONE {
        if *p == AVPixelFormat::AV_PIX_FMT_VAAPI {
            return *p;
        }
        p = p.add(1);
    }
    AVPixelFormat::AV_PIX_FMT_NONE
}

fn connect(host: &str) -> std::io::Result<()> {
    let cfg = config::Config::load();
    println!("fenkvm connect {host} (auto_bitrate={} audio={} mic={} trackpad={} keyboard={} mouse={})",
        cfg.auto_bitrate, cfg.audio_enabled, cfg.audio_input_enabled,
        cfg.input_trackpad, cfg.input_keyboard, cfg.input_mouse);
    let hello = UdpSocket::bind("0.0.0.0:0")?;
    hello.send_to(b"fenkvm hello", (host, fenkvm_proto::VIDEO_PORT + 1))?;
    hello.send_to(b"fenkvm hello", (host, fenkvm_proto::AUDIO_HELLO_PORT))?;
    // Audio heartbeat: host restores fenbox's real sink when these stop.
    // Mic hello rides along only when audio input is enabled; host
    // removes the fenkvm-mic virtual source when it stops.
    {
        let host = host.to_string();
        let mic = cfg.audio_input_enabled;
        if mic {
            let _ = hello.send_to(b"fenkvm mic hello", (host.as_str(), fenkvm_proto::MIC_HELLO_PORT));
        }
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let _ = hello.send_to(b"fenkvm hello", (host.as_str(), fenkvm_proto::AUDIO_HELLO_PORT));
            let _ = hello.send_to(b"fenkvm hello", (host.as_str(), fenkvm_proto::VIDEO_PORT + 1));
            if mic {
                let _ = hello.send_to(b"fenkvm mic hello", (host.as_str(), fenkvm_proto::MIC_HELLO_PORT));
            }
        });
    }
    if cfg.audio_input_enabled {
        let host = host.to_string();
        std::thread::spawn(move || {
            if let Err(e) = fenkvm_audio::mic_client(&host, fenkvm_proto::MIC_PORT) {
                eprintln!("mic client: {e}");
            }
        });
    }
    if cfg.audio_enabled {
        let output = cfg.audio_output.clone();
        std::thread::spawn(move || {
            if let Err(e) = fenkvm_audio::client_output(fenkvm_proto::AUDIO_PORT, &output) {
                eprintln!("audio client: {e}");
            }
        });
    }
    let host = host.to_string();
    let (use_tp, use_kb, use_mouse) = (cfg.input_trackpad, cfg.input_keyboard, cfg.input_mouse);
    let video_host = host.clone();
    std::thread::spawn(move || {
        if let Err(e) = client_opts(&host, use_tp, use_kb, use_mouse) {
            eprintln!("input client: {e}");
        }
        std::process::exit(0);
    });
    video_client(Some(video_host))
}

#[cfg(test)]
mod tests {
    use super::{auto_factor, auto_qp, parse_workspaces};

    #[test]
    fn auto_bitrate_aimd() {
        // Severe loss drops fast, moderate/mild step down.
        assert_eq!(auto_factor(0.15, 5.0, 1.0, 3, 25_000, 25_000), (Some(0.55), 0));
        assert_eq!(auto_factor(0.05, 5.0, 1.0, 0, 25_000, 25_000).0, Some(0.75));
        assert_eq!(auto_factor(0.01, 45.0, 1.0, 0, 25_000, 25_000).0, Some(0.90));
        assert_eq!(auto_factor(0.0, 5.0, 0.3, 0, 25_000, 25_000).0, Some(0.55));
        // Clean seconds accumulate; recovery only on the 8th.
        assert_eq!(auto_factor(0.0, 5.0, 1.0, 0, 10_000, 25_000), (None, 1));
        assert_eq!(auto_factor(0.0, 5.0, 1.0, 7, 10_000, 25_000), (Some(1.25), 0));
        // No recovery past the ceiling; dirty second resets streak.
        assert_eq!(auto_factor(0.0, 5.0, 1.0, 7, 25_000, 25_000), (None, 8));
        assert_eq!(auto_factor(0.01, 20.0, 1.0, 5, 10_000, 25_000), (None, 0));
    }

    #[test]
    fn parse_existing_workspaces() {
        let out = "workspace 2 (2) on monitor FENKVM1080:\n\twindows: 1\n\nworkspace 1 (1) on monitor HDMI-A-1:\n\twindows: 1\nworkspace 10 (10) on monitor HDMI-A-1:\nworkspace -99 (special:scratchpad) on monitor HDMI-A-1:\n";
        assert_eq!(parse_workspaces(out), vec![
            (2, "FENKVM1080".to_string()), (1, "HDMI-A-1".to_string())]);
    }

    #[test]
    fn auto_qp_scales_with_bitrate() {
        assert_eq!(auto_qp(25_000), 18);
        assert_eq!(auto_qp(10_000), 24);
        assert_eq!(auto_qp(2_000), 29);
    }
}
