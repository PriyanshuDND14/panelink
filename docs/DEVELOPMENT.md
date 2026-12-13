# Panelink development and release setup

This is the full setup for developing Panelink up to the v1 release, on your
own laptop (Ubuntu 22.04+ or Fedora 41+) and your Android 13+ device.

After installing, run `./scripts/check-env.sh`. It checks every item below and
tells you what is missing.

---

## 1. Laptop: system

### 1.1 Use a Wayland session (GNOME)

```sh
echo $XDG_SESSION_TYPE      # should print: wayland
```

If it prints `x11`: log out, click your name, then the gear icon at the bottom
right, and choose **Ubuntu** (not "Ubuntu on Xorg") or **GNOME**. Ubuntu 22.04
with an NVIDIA GPU often defaults to X11. If Wayland isn't offered, check that
`/etc/gdm3/custom.conf` (Ubuntu) or `/etc/gdm/custom.conf` (Fedora) does not
contain `WaylandEnable=false`. NVIDIA needs driver 535+ for good Wayland support.

Keep an X11 session available too: we test the EVDI fallback there later.

### 1.2 GPU drivers (for hardware video encoding)

Your laptop has **NVIDIA + AMD**, so set up both. Panelink picks the best encoder.

**Ubuntu**

```sh
sudo ubuntu-drivers install                 # proprietary NVIDIA driver (NVENC)
sudo apt install mesa-va-drivers vainfo     # AMD VA-API
```

**Fedora**: patented codecs are not in the default repos, so enable RPM Fusion:

```sh
FEDORA=$(rpm -E %fedora)    # e.g. 41
sudo dnf install https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$FEDORA.noarch.rpm https://mirrors.rpmfusion.org/nonfree/fedora/rpmfusion-nonfree-release-$FEDORA.noarch.rpm
sudo dnf install akmod-nvidia xorg-x11-drv-nvidia-cuda   # NVIDIA driver + NVENC
# wait ~5 min until `modinfo -F version nvidia` prints a version before rebooting
# Optional (AMD H.264/HEVC encode). If dnf reports a mesa version conflict,
# RPM Fusion hasn't caught up with Fedora's latest Mesa yet: skip it and retry
# in a few days after `sudo dnf upgrade --refresh`. Never force it with --allowerasing.
sudo dnf swap mesa-va-drivers mesa-va-drivers-freeworld
sudo dnf install libva-utils
```

Reboot, then check:

```sh
nvidia-smi                                   # NVIDIA driver loaded
vainfo | grep -i enc                         # AMD lists *EncSlice* entries
```

On Fedora with Secure Boot, `akmod-nvidia` asks you to enroll a signing key
(MOK) on the next boot. Follow the blue screen prompts.

### 1.3 Build dependencies

**Ubuntu 22.04 / 24.04**

```sh
sudo apt install build-essential git curl pkg-config clang \
  libpipewire-0.3-dev libudev-dev libdbus-1-dev \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libgtk-4-dev libadwaita-1-dev \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
  gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-libav \
  gstreamer1.0-pipewire \
  gstreamer1.0-tools usbutils evtest libinput-tools pipewire-bin \
  dkms linux-headers-$(uname -r)
```

**Fedora 41+**

```sh
sudo dnf install gcc gcc-c++ git curl pkgconf-pkg-config clang \
  pipewire-devel systemd-devel dbus-devel \
  gstreamer1-devel gstreamer1-plugins-base-devel gtk4-devel libadwaita-devel \
  gstreamer1-plugins-good gstreamer1-plugins-bad-free \
  gstreamer1-plugins-bad-freeworld gstreamer1-plugins-ugly gstreamer1-libav \
  pipewire-gstreamer \
  usbutils evtest libinput-utils pipewire-utils \
  dkms kernel-devel rpm-build
```

Check that the hardware encoders are visible to GStreamer:

```sh
gst-inspect-1.0 nvh264enc     # NVIDIA
gst-inspect-1.0 vah264enc     # AMD/Intel (newer "va" plugin)
gst-inspect-1.0 x264enc       # software fallback
```

> **Ubuntu 22.04 note:** it ships PipeWire 0.3.48 and GNOME 42. Both work for
> the virtual monitor. If `cargo build` fails in `pipewire-sys` because the
> version is too old, tell me and we'll pin an older `pipewire` crate for
> 22.04 rather than ask users to upgrade system PipeWire.

### 1.4 Rust toolchain

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source ~/.cargo/env
rustup component add clippy rustfmt
rustup toolchain install nightly --profile minimal     # only for cargo-fuzz
# The app build runs cargo-ndk itself, so cargo must be on Gradle's PATH.

# Android targets: the shared Rust core runs on the phone too
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android

cargo install cargo-ndk         # builds Rust for Android
cargo install cargo-fuzz        # fuzzing the protocol (step 4)
cargo install cargo-deny        # licence and vulnerability checks on dependencies
cargo install cargo-deb         # builds the .deb
cargo install cargo-generate-rpm # builds the .rpm
```

### 1.5 USB and input permissions (one time)

```sh
sudo cp packaging/udev/70-panelink.rules /etc/udev/rules.d/
sudo cp packaging/modules-load.d/panelink.conf /etc/modules-load.d/
sudo modprobe uinput
sudo udevadm control --reload && sudo udevadm trigger
```

This lets **only the logged-in user** open Android devices and `/dev/uinput`
(the virtual touchscreen and pen), no root. Access to `/dev/uinput` means any
program you run can create input devices. If `panelinkd probe` doesn't list your
phone, run `lsusb`, find its vendor id (the 4 hex digits before the colon), and
add a line for it to the rule.

### 1.6 Editor

Either one works:

* **VS Code** with the *rust-analyzer*, *CodeLLDB* and *Kotlin* extensions, or
* **RustRover** (JetBrains) for Rust, with Android Studio for the app.

### 1.7 Pairing and encryption

Every session is `Noise_XX_25519_ChaChaPoly_BLAKE2s` (the `snow` crate), and
every message after the handshake is encrypted, both directions. Only `Hello`
and the handshake itself are sent in the clear.

**Why Noise XX and a comparison code, not SPAKE2:** sessions after pairing need
Noise with stored static keys anyway, so this uses one protocol and one crypto
library for both. SPAKE2 would add a second one, and the user would have to type
the code. Neither `snow` nor RustCrypto's `spake2` has, as far as we know, had a
formal audit; re-check before a release.

**The code** is derived from the handshake hash. A hash alone is not enough: a
man in the middle could try keys until both codes matched. So the computer first
commits to its static key and a random value, and reveals the value only after
the device has sent its own (`crates/channel`). An attacker gets one guess in a
million.

**Both ends confirm.** The user presses **Codes match** on the device and in the
computer's notification (or answers on the terminal). Each end saves the other's
key only when both have accepted, so neither a hostile computer nor a hostile
device can pair itself.

**Keys:** the computer keeps its key pair and the paired devices' public keys in
`$XDG_DATA_HOME/panelink` (files 0600). The device stores its key pair encrypted
with an Android Keystore key.

**Cost** (2000x1200@60, about 35 KB frames; Ryzen/NVIDIA laptop and Galaxy Tab
S6 Lite): sealing 0.08 ms per frame on the computer, opening 0.65 to 0.69 ms on
the tablet (worst single frame 3.4 ms).

### 1.8 The service and its sandbox

`packaging/systemd/panelinkd.service` runs `panelinkd service`, which streams to
each Android device as it is plugged in. Note that **any** Android device from a
vendor in the udev rule is switched to accessory mode when plugged in. Logs:
`journalctl --user -u panelinkd`.

**Why `/dev/uinput` still uses `uaccess`:** a dedicated group would not narrow
it. A systemd *user* service cannot have a group its user is not in, and once the
user is in the group, every program of theirs has it too. Real separation needs a
privileged system service that owns uinput, which Panelink's no-root rule rules
out. So any program in your session can create input devices while the rule is
installed.

### 1.9 Fuzzing

```sh
cd crates/protocol
cargo +nightly fuzz run decode -- -max_total_time=600 -max_len=70000
```

---

## 2. Laptop: Android tooling

### 2.1 Android Studio

* Ubuntu: `sudo snap install android-studio --classic`
* Fedora: `flatpak install flathub com.google.AndroidStudio`, or the tarball from developer.android.com

Open it once. Then go to **Settings > Languages & Frameworks > Android SDK** and install:

| Tab | Install |
|---|---|
| SDK Platforms | Android 15 (API 35), and Android 13 (API 33) for testing the minimum |
| SDK Tools | Android SDK Build-Tools, **NDK (Side by side)** r27 or newer, CMake, Android SDK Platform-Tools |

Add to `~/.bashrc` (adjust the NDK version to the one installed):

```sh
export ANDROID_HOME=$HOME/Android/Sdk
export ANDROID_NDK_HOME=$ANDROID_HOME/ndk/27.2.12479018
export PATH=$PATH:$ANDROID_HOME/platform-tools
```

Open the `android/` folder of the repo as the project.

To build from a terminal, Gradle needs a JDK from 17 to 23. If `java -version`
is newer (Fedora 44 ships 25), point `JAVA_HOME` at a JDK that Android Studio
downloaded, for example:

```sh
cd android
JAVA_HOME=$HOME/.jdks/jbr-21.0.11 ./gradlew lint assembleDebug installDebug
```

---

## 3. Phone: Android 13+

### 3.1 For development only: installing your builds

To put development builds on **your own test phone**, you need one of these.
End users never need any of this. They just install the APK and tap "Allow".

| Option | How | When to use |
|---|---|---|
| **A. Wireless debugging (recommended)** | Settings > About phone > tap *Build number* 7 times. Then Developer options > *Wireless debugging* > *Pair device with pairing code*, and in Android Studio: *Device Manager > Pair Devices Using Wi-Fi* | Day-to-day development. The USB cable stays free for Panelink, and debugging turns itself off when Wi-Fi changes. |
| B. USB debugging | Developer options > *USB debugging* | Only if Wi-Fi pairing fails. Turn it off when you're done. |
| C. No debugging at all | `./gradlew assembleDebug`, copy `app/build/outputs/apk/debug/app-debug.apk` to the phone, and open it (allow "Install unknown apps" for your file manager) | Testing exactly what users will experience. |

With option A you also get logs: `adb logcat -s Panelink`.

Panelink itself **never** uses ADB. It works with all debugging switched off,
and testing with it off before each release is part of the checklist below.

### 3.2 Phone settings for testing

* Use a **USB-C data cable** (many charging-only cables have no data wires). USB 3 speeds help at high resolutions.
* Keep the phone **unlocked** when you plug in. Android only offers the accessory prompt while unlocked.
* The first time, tick **"Always open Panelink for this accessory"**. That's the single permission.
* For 90/120 Hz: Settings > Display > *Smooth display / Refresh rate* > highest.

---

## 4. Repository and daily workflow

1. Create an empty GitHub repository (for example `panelink`) and send me its name. I push the code and set up:
   * **CI on every push** (GitHub Actions): `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`, `cargo deny check`, the Android debug build, and short fuzz runs.
   * Branch protection on `main`: changes go through pull requests and CI must pass.
2. Day to day:

```sh
git pull
cargo build && cargo test                       # Linux side
cargo clippy --all-targets -- -D warnings
./target/debug/panelinkd virtual-monitor        # try the monitor
./target/debug/panelinkd link-test              # try the USB link
./target/debug/panelinkd video-test             # try capture and encoding
./target/debug/panelinkd stream                 # phone as a second monitor
# Android: Run ▶ in Android Studio (wireless debugging)
```

3. Useful debugging tools:

| Tool | For |
|---|---|
| `RUST_LOG=debug panelinkd ...` | Verbose daemon logs |
| `lsusb -t`, `udevadm monitor --udev` | Is the phone seen, and does it re-appear as `18d1:2d00` after the switch? |
| `sudo modprobe usbmon` + Wireshark | Inspect the raw USB traffic |
| `pw-top`, `pw-dump` | PipeWire stream state and frame timing |
| `sudo evtest`, `sudo libinput debug-events` | Check the virtual touchscreen and pen |
| `scripts/headless-gnome-test.sh` | Run the virtual monitor test without touching your desktop |

---

## 5. Releasing v1

### 5.1 One-time setup

* **Android signing key.** Generate it once and keep it **backed up offline**. If you lose it, you can never ship updates to the same app.
  ```sh
  keytool -genkeypair -v -keystore ~/panelink-release.jks -alias panelink \
    -keyalg RSA -keysize 4096 -validity 10000
  ```
  It is never committed to git. For CI releases it goes into GitHub *Secrets*.
  Tell Gradle where it is in `~/.gradle/gradle.properties` (mode 600), outside
  the repository. Without these lines the release APK is left unsigned.
  ```properties
  panelinkStoreFile=/home/you/panelink-release.jks
  panelinkStorePassword=...
  panelinkKeyAlias=panelink
  panelinkKeyPassword=...
  ```
* **Release signing key** for the Linux packages and checksums:
  ```sh
  sudo apt install minisign   # or: sudo dnf install minisign
  minisign -G -p panelink.pub -s ~/.minisign/panelink.key
  ```
  `panelink.pub` is committed to the repo so users can verify downloads.

### 5.2 Build the packages

```sh
cargo build --release
cargo deb -p panelinkd                    # target/debian/
cargo generate-rpm -p crates/daemon       # target/generate-rpm/
cd android && ./gradlew lint assembleRelease   # app/build/outputs/apk/release/
```

Build each package on the oldest distribution it targets: the binary needs at
least the build machine's glibc, so a `.deb` built on Fedora will not run on
Ubuntu 22.04.

### 5.3 What v1 ships

| Artifact | Contents | Built with |
|---|---|---|
| `panelink_1.0.0_amd64.deb` | `panelink` (desktop app, menu entry, icon), `panelinkd`, udev rule, modules-load file, systemd **user** service | `cargo deb -p panelinkd` |
| `panelink-1.0.0.x86_64.rpm` | same, for Fedora | `cargo generate-rpm -p crates/daemon` |
| `panelink-1.0.0.apk` | Android app, release-signed | `./gradlew assembleRelease` |
| `SHA256SUMS` + `.minisig` | checksums and signature | `sha256sum`, `minisign -S` |

Installing does not enable the service. Opening **Panelink** starts it, and its
**Start when the tablet is plugged in** switch enables it (without the app:
`systemctl --user enable --now panelinkd`). From then on: plug in the phone,
allow it and confirm the pairing code once, and the second monitor appears.

### 5.4 Release checklist

1. All CI green on `main`; `cargo deny check` has no advisories.
2. Fuzzers run for at least 1 hour each without crashes.
3. Manual test matrix (fresh VMs or spare installs where possible):

| | GNOME Wayland | GNOME X11 (EVDI) | KDE Wayland |
|---|---|---|---|
| Ubuntu 22.04 | ✓ | ✓ | later |
| Ubuntu 24.04 | ✓ | ✓ | later |
| Fedora 41+ | ✓ | only if the X11 session is installed (not by default) | later |

   Each test: phone with **all debugging off**, plug in, Allow, monitor appears,
   video at 60 fps, multitouch, pen pressure, unplug and replug, suspend and resume.
4. Tag `v1.0.0`. CI builds the artifacts, signs them, and drafts a GitHub Release.
5. Later channels: a Fedora COPR repository and an Ubuntu PPA (automatic
   updates via `dnf`/`apt`), and F-Droid or Google Play for the app.
