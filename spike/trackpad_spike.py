#!/usr/bin/env python3
"""fenkvm trackpad spike: raw evdev multitouch -> UDP -> uinput virtual trackpad.
send: python3 trackpad_spike.py send <host> [port] [device]
recv: python3 trackpad_spike.py recv [port]
"""
import socket, struct, sys, fcntl, os

EV_SYN, EV_KEY, EV_ABS = 0, 1, 3
ABS_X, ABS_Y, ABS_MT_SLOT, ABS_MT_POSITION_X, ABS_MT_POSITION_Y = 0, 1, 0x2f, 0x35, 0x36
ABS_MT_TRACKING_ID, ABS_MT_PRESSURE, ABS_MT_TOOL_TYPE = 0x39, 0x3a, 0x37
BTN_TOUCH, BTN_TOOL_FINGER, BTN_TOOL_DOUBLETAP, BTN_TOOL_TRIPLETAP, BTN_TOOL_QUADTAP = 0x14a, 0x145, 0x14d, 0x14e, 0x14f
INPUT_PROP_POINTER, INPUT_PROP_BUTTONPAD = 0, 2
MAX_X, MAX_Y, RES = 3520, 1945, 31
EV_FMT = "llHHi"  # timeval sec,usec + type,code,value = 24 bytes on 64-bit
EV_SIZE = struct.calcsize(EV_FMT)

def send(host, port, dev):
    fd = os.open(dev, os.O_RDONLY)
    fcntl.ioctl(fd, 0x40044590, 1)  # EVIOCGRAB
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    print(f"grabbed {dev}, streaming to {host}:{port}", flush=True)
    batch = []
    try:
        while True:
            data = os.read(fd, EV_SIZE * 64)
            for off in range(0, len(data) - EV_SIZE + 1, EV_SIZE):
                _, _, typ, code, val = struct.unpack_from(EV_FMT, data, off)
                batch.append(struct.pack("HHi", typ, code, val))
                if typ == EV_SYN:
                    print(f"syn batch {len(batch)}", flush=True)
                    sock.sendto(b"".join(batch), (host, port))
                    batch = []
    finally:
        fcntl.ioctl(fd, 0x40044590, 0)

def recv(port):
    fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
    def ioctl(req, arg=0):
        fcntl.ioctl(fd, req, arg)
    ioctl(0x40045564, EV_SYN)   # UI_SET_EVBIT
    ioctl(0x40045564, EV_KEY)
    ioctl(0x40045564, EV_ABS)
    ioctl(0x40045564, 4)  # EV_MSC
    ioctl(0x40045568, 5)  # UI_SET_MSCBIT MSC_TIMESTAMP
    for code in (BTN_TOUCH, BTN_TOOL_FINGER, BTN_TOOL_DOUBLETAP, BTN_TOOL_TRIPLETAP, BTN_TOOL_QUADTAP, 0x110, 0x111, 0x112):
        ioctl(0x40045565, code)  # UI_SET_KEYBIT
    for code in (ABS_X, ABS_Y, ABS_MT_SLOT, ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_TRACKING_ID, ABS_MT_TOOL_TYPE):
        ioctl(0x40045567, code)  # UI_SET_ABSBIT
    for prop in (INPUT_PROP_POINTER, INPUT_PROP_BUTTONPAD):
        ioctl(0x4004556e, prop)  # UI_SET_PROPBIT
    # uinput_abs_setup: code u16, pad u16, absinfo{value,min,max,fuzz,flat,resolution i32 x6}
    for code, mx in ((ABS_X, MAX_X), (ABS_Y, MAX_Y), (ABS_MT_POSITION_X, MAX_X), (ABS_MT_POSITION_Y, MAX_Y)):
        ioctl(0x401c5504, struct.pack("HHiiiiii", code, 0, 0, 0, mx, 0, 0, RES))  # UI_ABS_SETUP
    ioctl(0x401c5504, struct.pack("HHiiiiii", ABS_MT_SLOT, 0, 0, 0, 4, 0, 0, 0))
    ioctl(0x401c5504, struct.pack("HHiiiiii", ABS_MT_TRACKING_ID, 0, 0, 0, 65535, 0, 0, 0))
    ioctl(0x401c5504, struct.pack("HHiiiiii", ABS_MT_TOOL_TYPE, 0, 0, 0, 1, 0, 0, 0))
    # uinput_setup: id{bustype,vendor,product,version u16x4}, name[80], ff_effects_max u32
    setup = struct.pack("HHHH80sI", 0x03, 0x04f3, 0x316c, 1, b"fenkvm trackpad", 0)
    ioctl(0x405c5503, setup)  # UI_DEV_SETUP
    ioctl(0x5501)             # UI_DEV_CREATE
    print(f"virtual trackpad created, listening udp {port}", flush=True)
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("0.0.0.0", port))
    n=0
    while True:
        data, addr = sock.recvfrom(65536)
        n+=1
        if n<=5 or n%100==0: print(f"pkt {n} {len(data)}B from {addr}", flush=True)
        out = b""
        for off in range(0, len(data) - 7, 8):
            typ, code, val = struct.unpack_from("HHi", data, off)
            out += struct.pack(EV_FMT, 0, 0, typ, code, val)
        if out:
            os.write(fd, out)

if __name__ == "__main__":
    mode = sys.argv[1]
    if mode == "send":
        send(sys.argv[2], int(sys.argv[3]) if len(sys.argv) > 3 else 53321,
             sys.argv[4] if len(sys.argv) > 4 else "/dev/input/event11")
    else:
        recv(int(sys.argv[2]) if len(sys.argv) > 2 else 53321)
