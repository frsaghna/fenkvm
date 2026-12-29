//! Config file: ~/.config/fenkvm/config.toml
//! Hand-rolled TOML subset (sections, string/bool/int) so the
//! daily driver gains no serde dependency. Unknown keys ignored,
//! missing keys keep defaults = current proven setup.

use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Config {
    pub role: String,            // "host" | "client"
    pub host_lan: String,
    pub host_tailscale: String,
    pub connect_via: String,     // "lan" | "tailscale"
    pub auto_bitrate: bool,      // adapt to loss/jitter; fixed bitrate locked in TUI
    pub bitrate_mbps: u32,       // fixed bitrate; auto ceiling/start when auto on
    pub qp: u32,
    pub fps: u32,
    pub vsync: bool,
    pub fullscreen: bool,
    pub display_behavior: String, // "disable" | "dpms" | "none"
    pub physical_output: String,
    pub headless_output: String,
    pub audio_enabled: bool,
    pub audio_output: String,    // "default" or PipeWire sink name
    pub audio_bitrate_kbps: u32,
    pub audio_input_enabled: bool, // mic forwarding, default off
    pub input_trackpad: bool,
    pub input_keyboard: bool,
    pub input_mouse: bool,
    pub autostart: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            role: "client".into(),
            host_lan: "192.168.1.38".into(),
            host_tailscale: "100.120.82.52".into(),
            connect_via: "lan".into(),
            auto_bitrate: false,
            bitrate_mbps: 25,
            qp: 18,
            fps: 60,
            vsync: false,
            fullscreen: true,
            display_behavior: "disable".into(),
            physical_output: "HDMI-A-1".into(),
            headless_output: "FENKVM1080".into(),
            audio_enabled: true,
            audio_output: "default".into(),
            audio_bitrate_kbps: 128,
            audio_input_enabled: false,
            input_trackpad: true,
            input_keyboard: true,
            input_mouse: true,
            autostart: true,
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let home = std::env::var_os("HOME").unwrap_or_default();
                PathBuf::from(home).join(".config")
            });
        base.join("fenkvm").join("config.toml")
    }

    pub fn load() -> Self {
        let mut cfg = Self::default();
        if let Ok(text) = std::fs::read_to_string(Self::path()) {
            cfg.apply_toml(&text);
        }
        cfg
    }

    pub fn apply_toml(&mut self, text: &str) {
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() || line.starts_with('[') { continue; }
            let Some((key, value)) = line.split_once('=') else { continue };
            let key = key.trim();
            let value = value.trim().trim_matches('"');
            match key {
                "role" => self.role = value.into(),
                "host_lan" => self.host_lan = value.into(),
                "host_tailscale" => self.host_tailscale = value.into(),
                "connect_via" => self.connect_via = value.into(),
                "auto_bitrate" => self.auto_bitrate = value == "true",
                "bitrate_mbps" => self.bitrate_mbps = value.parse().unwrap_or(self.bitrate_mbps),
                "qp" => self.qp = value.parse().unwrap_or(self.qp),
                "fps" => self.fps = value.parse().unwrap_or(self.fps),
                "vsync" => self.vsync = value == "true",
                "fullscreen" => self.fullscreen = value == "true",
                "display_behavior" => self.display_behavior = value.into(),
                "physical_output" => self.physical_output = value.into(),
                "headless_output" => self.headless_output = value.into(),
                "audio_enabled" => self.audio_enabled = value == "true",
                "audio_output" => self.audio_output = value.into(),
                "audio_bitrate_kbps" => self.audio_bitrate_kbps = value.parse().unwrap_or(self.audio_bitrate_kbps),
                "audio_input_enabled" => self.audio_input_enabled = value == "true",
                "input_trackpad" => self.input_trackpad = value == "true",
                "input_keyboard" => self.input_keyboard = value == "true",
                "input_mouse" => self.input_mouse = value == "true",
                "autostart" => self.autostart = value == "true",
                _ => {}
            }
        }
    }

    pub fn save(&self) -> std::io::Result<PathBuf> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, self.to_toml())?;
        Ok(path)
    }

    pub fn to_toml(&self) -> String {
        format!(
"# fenkvm config — edited by `fenkvm tui` / `fenkvm setup`, hand edits fine\n\
[general]\n\
role = \"{role}\"                # host | client\n\
autostart = {autostart}\n\
\n\
[connection]\n\
host_lan = \"{host_lan}\"\n\
host_tailscale = \"{host_tailscale}\"\n\
connect_via = \"{connect_via}\"        # lan | tailscale\n\
\n\
[video]\n\
auto_bitrate = {auto_bitrate}        # true adapts to loss/jitter, fixed bitrate locked\n\
bitrate_mbps = {bitrate}\n\
qp = {qp}\n\
fps = {fps}\n\
vsync = {vsync}                 # on adds up to a frame of delay\n\
fullscreen = {fullscreen}\n\
display_behavior = \"{display}\"   # disable | dpms | none (host physical panel)\n\
physical_output = \"{physical}\"\n\
headless_output = \"{headless}\"\n\
\n\
[audio]\n\
audio_enabled = {audio}\n\
audio_output = \"{audio_output}\"  # default or PipeWire sink name (client)\n\
audio_bitrate_kbps = {audio_bitrate}\n\
audio_input_enabled = {audio_input}  # client mic -> host virtual source fenkvm-mic\n\
\n\
[input]\n\
input_trackpad = {trackpad}\n\
input_keyboard = {keyboard}\n\
input_mouse = {mouse}\n",
            role = self.role, autostart = self.autostart,
            host_lan = self.host_lan, host_tailscale = self.host_tailscale,
            connect_via = self.connect_via,
            auto_bitrate = self.auto_bitrate, bitrate = self.bitrate_mbps, qp = self.qp, fps = self.fps,
            vsync = self.vsync, fullscreen = self.fullscreen,
            display = self.display_behavior,
            physical = self.physical_output, headless = self.headless_output,
            audio = self.audio_enabled, audio_output = self.audio_output,
            audio_bitrate = self.audio_bitrate_kbps, audio_input = self.audio_input_enabled,
            trackpad = self.input_trackpad, keyboard = self.input_keyboard, mouse = self.input_mouse,
        )
    }

    pub fn connect_addr(&self) -> &str {
        if self.connect_via == "tailscale" { &self.host_tailscale } else { &self.host_lan }
    }
}
