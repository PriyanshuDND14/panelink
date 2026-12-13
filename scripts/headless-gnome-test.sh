#!/usr/bin/env bash
# Runs a private, invisible GNOME compositor and checks that panelinkd can add
# and remove a virtual monitor. Does not touch your real desktop.
# Needs: mutter, pipewire, wireplumber, dbus-run-session.
set -euo pipefail
BIN=${1:-./target/debug/panelinkd}
export XDG_RUNTIME_DIR=$(mktemp -d); chmod 700 "$XDG_RUNTIME_DIR"
trap 'rm -rf "$XDG_RUNTIME_DIR"' EXIT
exec dbus-run-session -- bash -c '
  set -u
  pipewire >/dev/null 2>&1 & sleep 1
  wireplumber >/dev/null 2>&1 &
  mutter --headless --wayland --no-x11 --virtual-monitor 1920x1080 >/dev/null 2>&1 &
  sleep 4
  monitors() { gdbus call --session -d org.gnome.Mutter.DisplayConfig -o /org/gnome/Mutter/DisplayConfig \
      -m org.gnome.Mutter.DisplayConfig.GetCurrentState | grep -oE "Meta-[0-9]+" | sort -u | wc -l; }
  before=$(monitors)
  timeout 6 "'"$BIN"'" virtual-monitor --width 1280 --height 800 --fps 60 >/dev/null 2>&1 & sleep 4
  during=$(monitors); sleep 4
  after=$(monitors)
  echo "monitors: before=$before during=$during after=$after"
  if [ "$during" -eq $((before+1)) ] && [ "$after" -eq "$before" ]; then echo PASS; else echo FAIL; exit 1; fi
'
