#!/usr/bin/env python3
"""fenkvm keyboard spike: evdev grab -> UDP -> uinput virtual keyboard.
Release combo: both Shift keys together. Media/Fn keys included.
send: keyboard_spike.py send <host> [port] [device]
recv: keyboard_spike.py recv [port]
"""
import socket, struct, sys, fcntl, os
EV_FMT = "llHHi"; EV_SIZE = struct.calcsize(EV_FMT)
KEY_LEFTSHIFT, KEY_RIGHTSHIFT = 42, 54

def send(host, port, dev):
    fd = os.open(dev, os.O_RDONLY)
    fcntl.ioctl(fd, 0x40044590, 1)  # EVIOCGRAB
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    print(f"grabbed {dev} -> {host}:{port}; both shifts = release", flush=True)
    batch, shifts = [], set()
    try:
        while True:
            data = os.read(fd, EV_SIZE * 64)
            for off in range(0, len(data) - EV_SIZE + 1, EV_SIZE):
                _, _, typ, code, val = struct.unpack_from(EV_FMT, data, off)
                if typ == 1 and code in (KEY_LEFTSHIFT, KEY_RIGHTSHIFT):
                    (shifts.add if val else shifts.discard)(code)
                    if len(shifts) == 2:
                        print("release combo, ungrabbing", flush=True); return
                batch.append(struct.pack("HHi", typ, code, val))
                if typ == 0:
                    sock.sendto(b"".join(batch), (host, port)); batch = []
    finally:
        fcntl.ioctl(fd, 0x40044590, 0)

def recv(port):
    fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
    fcntl.ioctl(fd, 0x40045564, 0)  # EV_SYN
    fcntl.ioctl(fd, 0x40045564, 1)  # EV_KEY
    fcntl.ioctl(fd, 0x40045564, 4)  # EV_MSC
    fcntl.ioctl(fd, 0x40045568, 4)  # MSC_SCAN
    for code in range(0, 0x300):
        try: fcntl.ioctl(fd, 0x40045565, code)
        except OSError: pass
    setup = struct.pack("HHHH80sI", 0x03, 0x04f3, 0x316c, 1, b"fenkvm keyboard", 0)
    fcntl.ioctl(fd, 0x405c5503, setup)
    fcntl.ioctl(fd, 0x5501)
    print(f"virtual keyboard created, udp {port}", flush=True)
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("0.0.0.0", port)); n = 0
    while True:
        data, addr = sock.recvfrom(65536); n += 1
        if n <= 3 or n % 100 == 0: print(f"pkt {n} {len(data)}B", flush=True)
        out = b"".join(struct.pack(EV_FMT, 0, 0, *struct.unpack_from("HHi", data, o))
                       for o in range(0, len(data) - 7, 8))
        if out: os.write(fd, out)

if __name__ == "__main__":
    if sys.argv[1] == "send":
        send(sys.argv[2], int(sys.argv[3]) if len(sys.argv) > 3 else 53322,
             sys.argv[4] if len(sys.argv) > 4 else "/dev/input/event4")
    else:
        recv(int(sys.argv[2]) if len(sys.argv) > 2 else 53322)
