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

fenkvm streams **raw input devices**: the client's trackpad and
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
