#!/bin/bash
# fenkvm v0 toggle: run on kimlaptop. both shifts releases keyboard;
# Ctrl+C in this terminal releases everything.
HOST=100.120.82.52
ffplay -fflags nobuffer -flags low_delay -framedrop -sync video udp://0.0.0.0:53323 >/tmp/fenkvm-ffplay.log 2>&1 &
FF=$!
python3 ~/Projects/fenkvm/spike/trackpad_spike.py send $HOST >/tmp/fenkvm-send.log 2>&1 &
TP=$!
python3 ~/Projects/fenkvm/spike/keyboard_spike.py send $HOST >/tmp/fenkvm-kbd-send.log 2>&1 &
KB=$!
cleanup(){ kill $FF $TP $KB 2>/dev/null; sleep 0.5
  export XDG_RUNTIME_DIR=/run/user/1000
  export HYPRLAND_INSTANCE_SIGNATURE=$(ls /run/user/1000/hypr | head -1)
  hyprctl eval 'hl.device({name="elan0733:00-04f3:316c-touchpad", enabled=false})' >/dev/null
  sleep 0.5
  hyprctl eval 'hl.device({name="elan0733:00-04f3:316c-touchpad", enabled=true})' >/dev/null
  echo "fenkvm released"; }
trap cleanup INT TERM
echo "fenkvm v0 running. both shifts = keyboard release, Ctrl+C here = all release"
wait $KB
cleanup
