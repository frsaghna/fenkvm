# fenkvm

A LAN KVM that feels native. Your laptop's keyboard and trackpad, your
desktop's screen — gestures, Fn keys and all.

> fen + Fern-KVM. The unbuilt cable between a college laptop and the
> work PC that stays home.

## Why

Existing tools split the problem badly:

- **Sunshine/Moonlight** — great video, but input is a mouse, not a
  trackpad. No gestures, Fn/media keys get eaten.
- **Deskflow/Input Leap** — keyboard/mouse only, no video, no trackpad.
- **AnyDesk/RustDesk** — built for IT support over relays, not for
  feel on your own LAN.

fenkvm streams **raw input devices**: the client's trackpad, mouse and
keyboard are grabbed at the evdev level and recreated as virtual
uinput devices on the host. The host compositor thinks a real
trackpad is plugged in — 3-finger workspace swipes, natural scroll,
volume keys, everything works natively, with no perceptible latency.

## Status

Spike proven 28 December 2026, in one night:

- [x] Raw multitouch trackpad stream (evdev → UDP → uinput),
      native gestures, no felt latency
- [x] Keyboard stream incl. Fn/media keys (volume works,
      brightness correctly stays local via ACPI)
- [x] Video skeleton (wlr-screencopy DMA-BUF → VAAPI H.264 → UDP),
      ugly latency/bitrate, alive
- [ ] Rust workspace: QUIC transport, pairing, adaptive bitrate
- [ ] Virtual headless output at client resolution
- [ ] TUI / web GUI / quickshell popup

See [PLAN.md](PLAN.md) and [SPEC.md](SPEC.md).

## Spike

Linux only (evdev/uinput). Needs `input` group membership.

```bash
# host (the PC being controlled)
python3 spike/trackpad_spike.py recv 53321
python3 spike/keyboard_spike.py recv 53322

# client (the laptop)
python3 spike/trackpad_spike.py send <host-ip>
python3 spike/keyboard_spike.py send <host-ip>
# both Shift keys = release keyboard
```

Device path/ranges in the spike are hardcoded for one ELAN trackpad;
auto-detection lands with the Rust crate.

## Non-goals (v1)

Relay servers, accounts, IT-support features, Qt, Windows/macOS,
multi-monitor streaming, strangers' hardware. Own machines, own
network, feel first.

## Install

```bash
./install.sh            # asks role, host LAN/Tailscale addresses,
                        # autostart, audio + input defaults; builds
                        # release, installs ~/.local/bin/fenkvm, adds
                        # it to PATH if missing, runs `fenkvm setup`,
                        # prints the firewall commands
```

Non-interactive and dry-run modes exist for scripting and previews:

```bash
./install.sh --yes --role client --host-lan 192.168.1.38 \
    --host-tailscale 100.120.82.52 --audio-input no --mouse yes
./install.sh --dry-run --yes --role host   # print actions, change nothing
./install.sh --help                        # all flags / env vars
```

Re-running is safe: existing config values become the prompt defaults,
the binary is replaced atomically, and the PATH entry is added once.
Run it on both machines — once as `host`, once as `client`.

## Setup / TUI

```bash
fenkvm setup            # detect host/client, write ~/.config/fenkvm/config.toml,
                        # install autostart user services on host, firewall hints
fenkvm tui              # role-aware dashboard: host shows encoder/display/autostart,
                        # client shows connect/presentation/audio/input; auto on both
fenkvm status           # config + service status
fenkvm config           # print config
fenkvm connect          # uses config (lan/tailscale, audio/input toggles)
fenkvm connect <ip>     # explicit host still works
```

Config underneath (`~/.config/fenkvm/config.toml`), TUI edits it.
Defaults are the proven daily driver: LAN host, 25 Mbps qp18 60fps,
vsync off, fullscreen, physical panel disabled while connected,
audio on, trackpad+keyboard on. `auto_bitrate = true` (TUI toggle)
adapts encoder bitrate to client-reported loss/jitter — drop fast,
recover slow, fixed bitrate locked while on; either side can enable.
