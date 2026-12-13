#!/usr/bin/env bash
# Checks the Panelink development setup described in docs/DEVELOPMENT.md.
# Read-only: it changes nothing on your system.
set -u
pass=0; warn=0; fail=0
ok()   { printf '  \e[32m✓\e[0m %s\n' "$1"; pass=$((pass+1)); }
meh()  { printf '  \e[33m!\e[0m %s\n' "$1"; warn=$((warn+1)); }
bad()  { printf '  \e[31m✗\e[0m %s\n' "$1"; fail=$((fail+1)); }
have() { command -v "$1" >/dev/null 2>&1; }

echo "System"
. /etc/os-release 2>/dev/null && ok "$PRETTY_NAME"
case "${XDG_SESSION_TYPE:-}" in
  wayland) ok "Wayland session" ;;
  x11)     meh "X11 session: GNOME virtual monitor needs Wayland (EVDI fallback comes later)" ;;
  *)       meh "Unknown session type '${XDG_SESSION_TYPE:-}'" ;;
esac
if have gnome-shell; then ok "$(gnome-shell --version)"; else meh "gnome-shell not found"; fi
if have gdbus && gdbus introspect --session -d org.gnome.Mutter.ScreenCast -o /org/gnome/Mutter/ScreenCast >/dev/null 2>&1; then
  ok "Mutter ScreenCast API available"
else meh "Mutter ScreenCast API not reachable (not in a GNOME session?)"; fi

echo "GPU / encoders"
if have nvidia-smi && nvidia-smi -L >/dev/null 2>&1; then ok "NVIDIA driver: $(nvidia-smi --query-gpu=name,driver_version --format=csv,noheader | head -1)"; else meh "NVIDIA driver not loaded"; fi
if have vainfo && vainfo 2>/dev/null | grep -q EncSlice; then ok "VA-API encoding available"; else meh "VA-API encoding not found (vainfo)"; fi
for e in nvh264enc vah264enc x264enc; do
  if have gst-inspect-1.0 && gst-inspect-1.0 "$e" >/dev/null 2>&1; then ok "GStreamer $e"; else meh "GStreamer $e missing"; fi
done

echo "Build tools"
for t in git cc clang pkg-config cargo rustup; do have "$t" && ok "$t" || bad "$t missing"; done
for p in libpipewire-0.3 libudev dbus-1 gstreamer-1.0 gstreamer-app-1.0; do
  pkg-config --exists "$p" 2>/dev/null && ok "$p $(pkg-config --modversion $p)" || bad "$p development files missing"
done
if have rustup; then
  for t in aarch64-linux-android armv7-linux-androideabi x86_64-linux-android; do
    rustup target list --installed | grep -qx "$t" && ok "rust target $t" || meh "rust target $t (rustup target add $t)"
  done
fi
for c in cargo-ndk cargo-deny cargo-deb cargo-generate-rpm cargo-fuzz; do have "$c" && ok "$c" || meh "$c (cargo install $c)"; done

echo "Android"
if [ -n "${ANDROID_HOME:-}" ] && [ -d "$ANDROID_HOME" ]; then ok "ANDROID_HOME=$ANDROID_HOME"; else bad "ANDROID_HOME not set"; fi
if [ -n "${ANDROID_NDK_HOME:-}" ] && [ -d "$ANDROID_NDK_HOME" ]; then ok "ANDROID_NDK_HOME=$ANDROID_NDK_HOME"; else bad "ANDROID_NDK_HOME not set"; fi
have adb && ok "adb (only for installing dev builds)" || meh "adb not on PATH"

echo "USB"
[ -f /etc/udev/rules.d/70-panelink.rules ] && ok "udev rule installed" || bad "udev rule missing (see docs/DEVELOPMENT.md 1.5)"
[ -w /dev/uinput ] && ok "/dev/uinput writable" || bad "/dev/uinput not writable (see docs/DEVELOPMENT.md 1.5)"
if have lsusb; then
  if lsusb | grep -qiE '18d1:2d0[01]'; then ok "a device is in accessory mode"; fi
fi

echo
echo "$pass ok, $warn warnings, $fail missing"
[ "$fail" -eq 0 ]
