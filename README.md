# Panelink

Use an Android device (Android 13+) as a real second monitor for Linux over a
USB cable, with multitouch and pen pressure. **USB debugging is never needed.**

Targets: Ubuntu 22.04+ and Fedora 41+ (GNOME first, KDE and X11 later).
Working name; rename freely.

## How it works

| Piece | What it does |
|---|---|
| `crates/protocol` | Wire format shared by both ends (Rust, no `unsafe`, strict decoding, fuzz-style tests). |
| `crates/daemon` (`panelinkd`) | Runs as your user. Switches the phone to Android Open Accessory mode, creates a virtual monitor through GNOME's ScreenCast API, and later streams video and injects input. |
| `android/` | The app. Accepts the accessory link (one system prompt, no ADB). |
| `packaging/udev` | Gives the logged-in user USB access to phones, no root. |

## Plan

1. **Prove the USB link and the virtual monitor** (this step)
2. Low-latency video: PipeWire DMA-BUF capture, hardware encode (NVENC / VA-API / software fallback), MediaCodec decode, 60 fps and up
3. Touch and pen: multitouch, pressure and tilt through uinput, mapped to the new monitor
4. Hardening and packaging: pairing + encryption, privilege separation, fuzzing, .deb/.rpm/APK

Full development and release setup: [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md). Check your machine with `./scripts/check-env.sh`.

## Step 1: try it

Build (Ubuntu: `sudo apt install build-essential pkg-config libpipewire-0.3-dev clang`;
Fedora: `sudo dnf install gcc pkgconf pipewire-devel clang`; plus Rust from https://rustup.rs):

```sh
cargo build --release
cargo test
```

### Virtual monitor (GNOME on Wayland)

```sh
./target/release/panelinkd virtual-monitor --width 1920 --height 1200 --fps 60
```

A new monitor appears in **Settings > Displays**. Drag a window onto it and the
frame rate in the log goes up (GNOME only sends frames when something changes).
Press Ctrl+C and the monitor disappears.

### USB link (needs the Android app)

1. `sudo cp packaging/udev/70-panelink.rules /etc/udev/rules.d/ && sudo udevadm control --reload`
2. Build and install the app from `android/` with Android Studio.
3. Plug in the phone, unlock it, then:

```sh
./target/release/panelinkd probe       # lists Android devices, changes nothing
./target/release/panelinkd link-test   # tap "Allow" on the phone when asked
```

`link-test` prints the device's info and the USB round-trip time.
