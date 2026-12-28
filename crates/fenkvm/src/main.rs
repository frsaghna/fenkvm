use fenkvm_input::{find_keyboard, find_trackpad, list_devices, Grabbed, Virtual};
use fenkvm_proto::{Event, KEYBOARD_PORT, TRACKPAD_PORT};
use std::net::UdpSocket;

fn usage() -> ! {
    eprintln!("fenkvm — LAN KVM that feels native\n\n\
        fenkvm devices                 list input devices\n\
        fenkvm host                    receive trackpad+keyboard (run on PC)\n\
        fenkvm client <host-ip>        send trackpad+keyboard (run on laptop)\n\
        both Shift keys releases the client");
    std::process::exit(2);
}

fn host() -> std::io::Result<()> {
    let mut trackpad = Virtual::trackpad("fenkvm trackpad", 3520, 1945, 31)?;
    let mut keyboard = Virtual::keyboard("fenkvm keyboard")?;
    let tp_sock = UdpSocket::bind(("0.0.0.0", TRACKPAD_PORT))?;
    let kb_sock = UdpSocket::bind(("0.0.0.0", KEYBOARD_PORT))?;
    kb_sock.set_nonblocking(true)?;
    println!("fenkvm host listening (trackpad {TRACKPAD_PORT}, keyboard {KEYBOARD_PORT})");
    let mut buf = [0u8; 65536];
    loop {
        if let Ok((n, _)) = kb_sock.recv_from(&mut buf) {
            keyboard.write_events(Event::decode_batch(&buf[..n]))?;
        }
        tp_sock.set_read_timeout(Some(std::time::Duration::from_millis(2)))?;
        if let Ok((n, _)) = tp_sock.recv_from(&mut buf) {
            trackpad.write_events(Event::decode_batch(&buf[..n]))?;
        }
    }
}

fn client(host: &str) -> std::io::Result<()> {
    let tp = find_trackpad()?;
    let kb = find_keyboard()?;
    println!("trackpad: {} ({})", tp.name, tp.path);
    println!("keyboard: {} ({})", kb.name, kb.path);
    // Let the launching Enter key release first, else the compositor
    // key-repeat timer keeps firing Enter into the local terminal
    // because it never sees the release (we grabbed it).
    std::thread::sleep(std::time::Duration::from_millis(400));
    let mut tp_dev = Grabbed::open(&tp.path)?;
    let mut kb_dev = Grabbed::open(&kb.path)?;
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    println!("grabbed both; both Shift keys = release");
    let tp_sock = sock.try_clone()?;
    let tp_host = host.to_string();
    std::thread::spawn(move || {
        let mut buf = [0u8; 24 * 64];
        let mut events = Vec::new();
        let mut wire = Vec::new();
        while tp_dev.read_frame(&mut buf, &mut events).is_ok() {
            Event::encode_batch(&events, &mut wire);
            let _ = tp_sock.send_to(&wire, (tp_host.as_str(), TRACKPAD_PORT));
        }
    });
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
            std::process::exit(0);
        }
        Event::encode_batch(&events, &mut wire);
        sock.send_to(&wire, (host, KEYBOARD_PORT))?;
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
        Some("video-client") => video_client(),
        Some("connect") => match args.get(2) {
            Some(h) => connect(h),
            None => usage(),
        },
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

fn video_host(addr: &str) -> std::io::Result<()> {
    if addr == "auto" {
        // Wait for a client hello so autostart needs no fixed IP.
        let sock = UdpSocket::bind(("0.0.0.0", fenkvm_proto::VIDEO_PORT + 1))?;
        println!("fenkvm video host waiting for hello on {}", fenkvm_proto::VIDEO_PORT + 1);
        let mut buf = [0u8; 64];
        let (_, from) = sock.recv_from(&mut buf)?;
        let ip = from.ip().to_string();
        println!("fenkvm video host -> {ip}:{}", fenkvm_proto::VIDEO_PORT);
        return fenkvm_video::Host::start()?.run(&ip, fenkvm_proto::VIDEO_PORT);
    }
    println!("fenkvm video host -> {addr}:{}", fenkvm_proto::VIDEO_PORT);
    fenkvm_video::Host::start()?.run(addr, fenkvm_proto::VIDEO_PORT)
}

fn video_client() -> std::io::Result<()> {
    use openh264::decoder::Decoder;
    use openh264::formats::YUVSource;
    let mut decoder = Decoder::new()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(2);
    std::thread::spawn(move || {
        let mut receiver = match fenkvm_video::Receiver::bind(fenkvm_proto::VIDEO_PORT) {
            Ok(r) => r,
            Err(e) => { eprintln!("bind: {e}"); return; }
        };
        loop {
            match receiver.next_frame() {
                Ok(frame) => { let _ = tx.try_send(frame); }
                Err(_) => return,
            }
        }
    });
    let sdl = sdl2::init().map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    let video = sdl.video().map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    let (w, h) = (1600u32, 900u32);
    let window = video.window("fenkvm", w, h)
        .position_centered().resizable().build()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
    let mut canvas = window.into_canvas().accelerated().present_vsync().build()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
    let creator = canvas.texture_creator();
    let mut texture = creator.create_texture_streaming(
        sdl2::pixels::PixelFormatEnum::IYUV, w, h)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
    let mut events = sdl.event_pump()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    println!("fenkvm video client listening {}", fenkvm_proto::VIDEO_PORT);
    loop {
        for event in events.poll_iter() {
            if matches!(event, sdl2::event::Event::Quit { .. }) { return Ok(()); }
        }
        let data = rx.recv()
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "receiver"))?;
        match decoder.decode(&data) {
            Ok(Some(frame)) => {
                let (fw, fh) = frame.dimensions();
                if fw as u32 == w && fh as u32 == h {
                    let strides = frame.strides();
                    texture.update_yuv(None,
                        frame.y(), strides.0,
                        frame.u(), strides.1,
                        frame.v(), strides.2)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
                    canvas.copy(&texture, None, None)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
                    canvas.present();
                }
            }
            Ok(None) => {}
            Err(e) => eprintln!("decode: {e}"),
        }
    }
}

fn connect(host: &str) -> std::io::Result<()> {
    let hello = UdpSocket::bind("0.0.0.0:0")?;
    hello.send_to(b"fenkvm hello", (host, fenkvm_proto::VIDEO_PORT + 1))?;
    let host = host.to_string();
    std::thread::spawn(move || {
        if let Err(e) = client(&host) {
            eprintln!("input client: {e}");
        }
        std::process::exit(0);
    });
    video_client()
}
