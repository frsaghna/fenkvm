# fenkvm — feature plan

Name: **fenkvm** (fen + Fern-KVM, fern fen). Decided 27 December 2026.
LAN/tailscale KVM with video, Rust. Interfaces: TUI, lightweight web GUI, quickshell bar popup. Own product, separate from Zeiger (KM may join Zeiger; fenkvm is video+input).
Why: fenbox 900p burned TN panel hurts Kaf's eyes; use fenbox from kimlaptop screen, later from campus over tailscale. Sunshine/Moonlight works today; fenkvm edge = TUI, no Qt, trackpad-gesture streaming nobody ships, honest stats.

## Principles
- Own machines, own network. LAN first, tailscale direct second, no relay of ours, ever.
- One command, PIN/QR pairing like Zeiger. No Qt tray; quickshell bar popup tray is good (Kaf correction 27 Dec), web GUI lightweight works everywhere.
- Linux/Wayland first (Hyprland), personal-use polish before strangers.
- Feel over features: latency budget shown in TUI, always.

## Features, in build order

### 1. Skeleton + protocol
- Rust workspace: fenkvm-host, fenkvm-client, fenkvm-proto, fenkvm-trackpad (library crate).
- Transport: QUIC (quinn) — streams for control/input, datagrams for video/audio/trackpad.
- Pairing: host prints PIN/QR, client pairs once, certs pinned after.
- mDNS discovery on LAN; tailscale IP/hostname manual add.

### 2. Video
- Capture: wlr-screencopy (wlroots/Hyprland), DMA-BUF zero-copy where possible.
- Encode: VAAPI H.264 first (Vega 8 proven), HEVC later; software fallback last.
- Virtual output management: host creates headless output at client resolution (1920x1080), workspace rules pin 1-9 to it, 10 to physical panel; teardown on disconnect. Resolution/bitrate/fps set from TUI.
- Client decode: VAAPI, SDL2/wgpu display, fullscreen, frame pacing stats.
- Adaptive bitrate: LAN 30-50 Mbps, tailscale/campus 10-20 Mbps, drop on loss.

### 3. Input
- Keyboard: evdev grab on client (system shortcuts captured), uinput inject on host.
- Mouse: relative + absolute modes, per-device sensitivity tuning.
- **Trackpad streaming (the differentiator):** raw multitouch contacts from client evdev, virtual MT trackpad via uinput on host, Hyprland gestures native (3-finger workspace swipe). Own library crate, extractable for Zeiger.
- Clipboard sync both ways.

### 4. Audio
- PipeWire capture host, Opus ~128 kbps, client playback, sync offset shown.

### 5. Interfaces: TUI (ratatui) + web GUI + quickshell popup
- Host: pairing PIN/QR, connected client, resolution/bitrate controls, latency breakdown (capture/encode/network/decode), route indicator (LAN / tailscale direct / DERP relay warning).
- Client: host list, connect, stats overlay toggle, capture release shortcut.

### 6. Tailscale/campus mode
- Works over tailscale IPs unchanged; TUI shows direct vs DERP.
- Reconnect/resume session, wake-on-LAN for fenbox later.

### Later / maybe
- Windows/macOS host+client, multi-monitor, file transfer, phone client, KM mode shared with Zeiger.

## Estimates (with Helfen, personal scope)
- Weekend spike: ugly stream fenbox -> kimlaptop.
- 1-2 weeks evenings: daily-driver on Kaf's two machines.
- Trackpad crate: an evening to prototype, days to feel right.
- Polished for strangers: months. Not the initial goal.

## Non-goals
- No relay servers, no accounts, no IT-support features, no Qt.
- Idle inhibit while connected (Kaf asked 27 Dec): host must hold idle inhibitor so screensaver/lock/dpms do not trigger mid-stream; release on disconnect. Sunshine: input activity resets hypridle, passive viewing does not.
- Host screen off while streaming (Kaf 27 Dec): disable/dpms-off physical panel on connect, restore on disconnect; also solves burned-panel glow in bedroom.
