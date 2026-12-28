//! `fenkvm setup [--role host|client] [--host <lan-ip>]`
//! Detects role from hostname when not given (fenbox=host,
//! kimlaptop=client, else asks via flag), writes config, installs
//! autostart user services on host, prints firewall hints.

use crate::config::Config;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Command;

fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn detect_role() -> Option<&'static str> {
    match hostname().as_str() {
        "fenbox" => Some("host"),
        "kimlaptop" => Some("client"),
        _ => None,
    }
}

fn exe_path() -> String {
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "fenkvm".into())
}

fn unit_dir() -> PathBuf {
    let home = std::env::var_os("HOME").unwrap_or_default();
    PathBuf::from(home).join(".config/systemd/user")
}

fn install_host_services(exe: &str) -> io::Result<Vec<String>> {
    let dir = unit_dir();
    std::fs::create_dir_all(&dir)?;
    let units = [
        ("fenkvm-host", "fenkvm host receiver (input)", "host"),
        ("fenkvm-video", "fenkvm video host", "video-host auto"),
        ("fenkvm-audio", "fenkvm audio host", "audio-host"),
        ("fenkvm-mic", "fenkvm mic host (virtual source)", "mic-host"),
    ];
    let mut names = Vec::new();
    for (name, desc, args) in units {
        let unit = format!(
"[Unit]\nDescription={desc}\nAfter=graphical-session.target\n\n\
[Service]\nEnvironment=WAYLAND_DISPLAY=wayland-1\n\
ExecStart={exe} {args}\nRestart=on-failure\nRestartSec=2\n\n\
[Install]\nWantedBy=graphical-session.target\n");
        std::fs::write(dir.join(format!("{name}.service")), unit)?;
        names.push(name.to_string());
    }
    let _ = Command::new("systemctl").args(["--user", "daemon-reload"]).status();
    for name in &names {
        let _ = Command::new("systemctl")
            .args(["--user", "enable", "--now", &format!("{name}.service")])
            .status();
    }
    Ok(names)
}

pub fn setup(args: &[String]) -> io::Result<()> {
    let mut cfg = Config::load();
    let mut role: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--role" => { role = args.get(i + 1).cloned(); i += 1; }
            "--host" => {
                if let Some(h) = args.get(i + 1) { cfg.host_lan = h.clone(); }
                i += 1;
            }
            "--tailscale" => {
                if let Some(h) = args.get(i + 1) { cfg.host_tailscale = h.clone(); }
                i += 1;
            }
            other => eprintln!("fenkvm setup: ignoring {other}"),
        }
        i += 1;
    }
    let role = match role.or_else(|| detect_role().map(String::from)) {
        Some(r) => r,
        None => {
            print!("role for this machine [host/client]: ");
            io::stdout().flush()?;
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            line.trim().to_string()
        }
    };
    if role != "host" && role != "client" {
        return Err(io::Error::new(io::ErrorKind::InvalidInput,
            "role must be host or client (fenkvm setup --role host|client)"));
    }
    cfg.role = role.clone();
    let path = cfg.save()?;
    println!("fenkvm setup: role={role} config={}", path.display());
    println!("  host lan={} tailscale={} via={}", cfg.host_lan, cfg.host_tailscale, cfg.connect_via);

    if role == "host" {
        if cfg.autostart {
            let names = install_host_services(&exe_path())?;
            println!("  autostart services enabled: {}", names.join(", "));
        }
        println!("  firewall (host, run once with sudo):");
        println!("    sudo ufw allow from 192.168.1.0/24 to any port 53321:53329 proto udp comment fenkvm-lan");
        println!("  headless output {} must exist for video (recreate after reboot):", cfg.headless_output);
        println!("    hyprctl output create headless {}", cfg.headless_output);
    } else {
        println!("  firewall (client, run once with sudo):");
        println!("    sudo ufw allow from {} to any port 53323 proto udp comment fenkvm-video", cfg.host_lan);
        println!("    sudo ufw allow from {} to any port 53325 proto udp comment fenkvm-audio", cfg.host_lan);
        println!("  connect: fenkvm connect        (uses config, via={})", cfg.connect_via);
        println!("  dashboard: fenkvm tui");
    }
    Ok(())
}

pub fn status_lines() -> Vec<String> {
    let cfg = Config::load();
    let mut lines = vec![
        format!("role: {}   via: {}   host: {}", cfg.role, cfg.connect_via, cfg.connect_addr()),
        format!("video: {} Mbps qp{} {}fps vsync={} fullscreen={}",
            cfg.bitrate_mbps, cfg.qp, cfg.fps, cfg.vsync, cfg.fullscreen),
        format!("display: {} ({})   audio: {} -> {} @ {} kbps   mic: {}",
            cfg.display_behavior, cfg.physical_output,
            cfg.audio_enabled, cfg.audio_output, cfg.audio_bitrate_kbps,
            cfg.audio_input_enabled),
        format!("input: trackpad={} keyboard={} mouse={}   autostart={}",
            cfg.input_trackpad, cfg.input_keyboard, cfg.input_mouse, cfg.autostart),
    ];
    for svc in ["fenkvm-host", "fenkvm-video", "fenkvm-audio", "fenkvm-mic"] {
        let out = Command::new("systemctl")
            .args(["--user", "is-active", &format!("{svc}.service")])
            .output();
        let state = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_else(|_| "unknown".into());
        lines.push(format!("service {svc}: {state}"));
    }
    lines
}
