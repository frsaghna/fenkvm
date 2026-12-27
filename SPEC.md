# fenkvm — draft spec

fen + Fern-KVM. LAN/tailscale KVM with video. Rust. Interfaces: TUI, web GUI, quickshell bar popup. No Qt, no relay, no accounts.

## Problem
fenbox's 900p burned TN panel hurts Kaf's eyes. Sunshine/Moonlight works but: Qt tray popup broken on Wayland, no trackpad gestures, manual headless-output/workspace duct tape, no honest route/latency stats. Campus use over tailscale is the bigger prize: kimlaptop as thin client, fenbox power from bedroom.

## Architecture
- Workspace crates: fenkvm (bin, host+client modes), fenkvm-proto, fenkvm-trackpad (library), fenkvm-capture, fenkvm-encode.
- Transport: QUIC (quinn). Reliable streams: control, keyboard, clipboard. Datagrams: video, audio, trackpad contacts, mouse.
- Pairing: host prints PIN + QR (Zeiger pattern), one-time pair, cert pinning after. mDNS LAN discovery; tailscale hostname/IP manual.
- Host capture: wlr-screencopy, DMA-BUF; virtual headless output created at client resolution on connect, removed on disconnect; workspace rules 1-9 virtual, 10 physical.
- Encode: VAAPI H.264 (proven Vega 8), HEVC later, software fallback last. Adaptive bitrate by loss/RTT; LAN 30-50 Mbps, campus 10-20.
- Client: VAAPI decode, SDL2 display, fullscreen, stats overlay (capture/encode/network/decode ms, route: LAN/tailscale-direct/DERP).
- Input: keyboard evdev grab -> uinput; mouse relative/absolute + sensitivity; **trackpad raw multitouch stream -> virtual MT trackpad uinput, native Hyprland gestures**; clipboard sync.
- Audio: PipeWire -> Opus 128 kbps -> client.
- Wake: WoL magic packet support in client (fenbox board + future RTL8125 PCIe both support; BIOS PCIE Devices Power On).
- Interfaces: ratatui TUI (host+client), lightweight web GUI (host status/settings/pairing), quickshell bar popup (status/connect). Same core API under all three.

## Milestones
0. Tonight spike (27 Dec, trackpad-first): Sunshine keeps doing video. Stream raw multitouch contacts kimlaptop evdev -> LAN -> fenbox virtual MT trackpad via uinput. Success = 3-finger workspace swipe + natural scroll/cursor feel inside the Moonlight session. This proves the differentiator in an evening before touching capture/encode.
1. Spike (weekend): capture -> VAAPI encode -> QUIC datagrams -> decode -> SDL window. Ugly, LAN only, hardcoded 1080p.
2. Input: keyboard+mouse, trackpad crate hardened from the spike.
3. Pairing/discovery/TUI, virtual output lifecycle, workspace rules.
4. Audio, clipboard, adaptive bitrate, tailscale stats, WoL.
5. Web GUI + quickshell popup. Daily-driver polish on Kaf's machines.

## Non-goals v1
Windows/macOS, multi-monitor streaming, relay/NAT traversal of our own, strangers' hardware.
