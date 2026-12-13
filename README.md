# Panelink

Use an Android device (Android 13+) as a real second monitor for Linux over a
USB cable, with multitouch and pen pressure. **USB debugging is never needed.**

Targets: Ubuntu 22.04+ and Fedora 41+ (GNOME first, KDE and X11 later).
Working name; rename freely.

## How it works

| Piece | What it does |
|---|---|
| `crates/protocol` | Wire format shared by both ends (Rust, no `unsafe`, strict decoding, fuzzed). |
| `crates/channel` | Pairing and Noise encryption, shared by both ends. |
| `crates/jni` | Lets the app call `crates/channel`. The only place `unsafe` is allowed, for the JNI export attribute. |
| `crates/daemon` (`panelinkd`) | Runs as your user. Switches the phone to Android Open Accessory mode, creates a virtual monitor through GNOME's ScreenCast API, streams it as H.264, and injects the phone's touch and pen input. |
| `crates/gui` (`panelink`) | The desktop app: status, pairing, paired devices and settings. It talks to the daemon over the session D-Bus. |
| `android/` | The app. Accepts the accessory link (one system prompt, no ADB), shows the video and sends touch and pen input. |
| `packaging/udev` | Gives the logged-in user USB access to phones, no root. |

## Plan

1. Prove the USB link and the virtual monitor
2. Low-latency video: PipeWire capture, hardware encode (NVENC / VA-API / software fallback), MediaCodec decode, 60 fps and up. DMA-BUF zero-copy comes later, once measured.
3. Touch and pen: multitouch, pressure and tilt through uinput, mapped to the new monitor
4. Hardening and packaging: pairing + encryption, sandboxing, fuzzing, .deb/.rpm/APK
5. **Apps with a user interface** (this step): a desktop app, and first, pairing and disconnect screens on the device

Full development and release setup: [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md). Check your machine with `./scripts/check-env.sh`.

## Step 1: try it

Build (Ubuntu: `sudo apt install build-essential pkg-config libpipewire-0.3-dev clang libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libgtk-4-dev libadwaita-1-dev`;
Fedora: `sudo dnf install gcc pkgconf pipewire-devel clang gstreamer1-devel gstreamer1-plugins-base-devel gtk4-devel libadwaita-devel`; plus Rust from https://rustup.rs):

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

`link-test` pairs first if needed (see step 4), then prints the device's info and
the encrypted round-trip time.

## Step 2: try it

Streaming needs the GStreamer plugins from
[docs/DEVELOPMENT.md](docs/DEVELOPMENT.md#13-build-dependencies), including the
PipeWire one.

First check capture and encoding without a phone. This adds a virtual monitor
for 5 seconds:

```sh
./target/release/panelinkd video-test --out /tmp/test.h264
```

It prints the encoder used (NVENC, then VA-API, then x264; override with
`--encoder`), the frame rate, the average frame size and the time from capture to
encoded frame. GNOME only sends frames when something changes, so an idle monitor
shows about 1 fps: drag a playing video onto it to see the full rate.

Then use the phone. Install the app, plug the phone in, unlock it, and run:

```sh
cd android && ./gradlew assembleDebug installDebug && cd ..
./target/release/panelinkd stream
```

Allow the prompt on the phone. The new monitor has the phone's size and fastest
refresh rate. Ctrl+C removes it. If the daemon was killed instead and the next
run gets no reply, replug the cable.

## Step 3: try it

Install the `/dev/uinput` permission once
([docs/DEVELOPMENT.md](docs/DEVELOPMENT.md#15-usb-and-input-permissions-one-time)),
rebuild, reinstall the app and run `panelinkd stream` as in step 2. Touching the
device or using its pen now controls the new monitor.

`stream` creates two input devices, **Panelink Touchscreen** and **Panelink
Pen**, and tells GNOME they belong to the virtual monitor. To watch their events:

```sh
sudo evtest    # pick one of the Panelink devices
```

Ctrl+C removes the devices and resets GNOME's settings for them.

## Install and use

Install the package ([how to build it](docs/DEVELOPMENT.md#52-build-the-packages))
on the computer and the app on the device:

```sh
sudo dnf install ./panelink-*.rpm      # Ubuntu: sudo apt install ./panelink_*.deb
```

Open **Panelink** from the app grid (this starts the background service), turn on
**Start when the tablet is plugged in**, and connect the cable. Allow the
accessory prompt on the device. The first time, both screens show a 6-digit code:
if the codes are the same, press **Accept** on the computer and **Codes match**
on the device. From then on, plugging the device in starts the second monitor and
unplugging removes it. Closing the window leaves the service running.

The window also lists paired devices (with **Forget**) and sets resolution,
refresh rate (never above the device's), encoder, quality and where the monitor sits. Changing them
reconnects the device. On the device, the back gesture shows **Disconnect**.

While the computer is locked there is no second monitor (GNOME stops all screen
casting on the lock screen): the device says so and resumes after you unlock.

Without the app, the service asks with a notification, and `panelinkd stream`
asks on the terminal. A device that is not paired gets no video and its input is
never injected. To forget all devices from a terminal:
`rm ~/.local/share/panelink/peers`.
