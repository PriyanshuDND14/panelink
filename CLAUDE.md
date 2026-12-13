# Panelink: rules for Claude Code

Panelink turns an Android 13+ device into a real second monitor for Linux
(Ubuntu 22.04+, Fedora 41+) over USB, with multitouch and pen pressure.
Read `README.md` for the plan and `docs/DEVELOPMENT.md` for setup.

## Fixed stack (do not change without the owner's explicit approval)

| Area | Choice |
|---|---|
| Linux daemon | Rust 2024, `crates/daemon` (`panelinkd`), runs as a systemd **user** service |
| Wire protocol | Rust, `crates/protocol`, zero dependencies, shared by both ends |
| USB link | Android Open Accessory via `nusb`. **Never ADB**, never require USB debugging |
| Virtual monitor | Mutter ScreenCast `RecordVirtual` (`zbus` 5 blocking + `pipewire` 0.10). EVDI for X11/KDE later |
| Video (step 2) | PipeWire DMA-BUF capture, GStreamer: NVENC / VA-API / software fallback. Android: MediaCodec |
| Input (step 3) | uinput on Linux, mapped to the virtual monitor |
| Android app | Kotlin, `minSdk 33`, `targetSdk 35`, JDK 17, no INTERNET permission. Shared Rust core via `cargo-ndk` when needed |
| Permissions | `packaging/udev/70-panelink.rules` with `TAG+="uaccess"`. No root, no setuid |

Hard rules:
- No new language, framework, crate, Gradle dependency or system service
  without asking first. Say what it adds and why the existing stack can't do it.
- No network sockets, no telemetry. The only transport is the USB cable.
- Targets are 60 fps minimum (90/120 Hz when the device supports it), and
  latency matters more than throughput.

## Scope

- Do only the task you were given. No drive-by refactors, renames, reformatting
  of untouched files, or "while I'm here" features.
- Follow the 4-step plan in `README.md`. Don't build ahead of the current step.
- If the task needs an architecture change, stop and ask instead of improvising.
- Keep docs in sync when behaviour or commands change (`README.md`,
  `docs/DEVELOPMENT.md`).

## Code style

- Write the least code that does the job correctly. No dead code, commented-out
  code, unused parameters, TODO stubs, or speculative traits/generics/config.
- Idiomatic Rust: `Result` and `?`, `anyhow` only in the daemon binary, typed
  errors in `protocol`. No `unwrap`/`expect` outside tests and provable
  invariants (comment why).
- Comments explain *why*, not *what*. Public items get a one-line doc comment.
- Kotlin: platform APIs first, no AndroidX/Compose/coroutine libs unless approved.

## Security

- `unsafe_code = "forbid"` is set workspace-wide. Don't relax it. If FFI truly
  needs `unsafe`, isolate it in one small module with a `// SAFETY:` comment
  per block, and ask first.
- Treat every byte from USB, D-Bus and PipeWire as hostile. Validate lengths
  and ranges before use, respect `MAX_PAYLOAD`, `MAX_POINTERS` and
  `MAX_STRING`, never allocate from an unchecked length, never panic on bad input.
- Protocol changes: bump `VERSION`, update both ends, add encode/decode
  round-trip and malformed-input tests.
- Least privilege: udev rules only by vendor/product id with `uaccess`, never
  `MODE="0666"`. uinput access the same way. Never ask for root at runtime.
- Never commit secrets (`*.jks`, minisign secret keys, `local.properties`, `.env`).
- Before adding a crate, check it with `cargo deny check`; prefer the std library.

## Performance

- Hot paths (frame capture, encode, USB send, input): no per-frame allocation,
  reuse buffers, avoid copies (DMA-BUF, borrowed slices), no locks held across I/O.
- Don't add threads or async runtimes casually. The daemon uses blocking I/O
  with dedicated threads; keep it that way unless approved.
- Measure before optimising, and report numbers (fps, latency) when you claim a win.

## Commands (all must pass before you say you're done)

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check                         # when dependencies change
cd android && ./gradlew lint assembleDebug   # when the app changes
```

Android can't be built in the cloud container (no access to dl.google.com).
Say so instead of claiming it builds.

## Git

- Small, focused commits, one logical change each. Imperative subject under
  72 characters, body explains why.
- Don't commit build output (`target/`, `android/build`) or unrelated files.
- Never force-push, rewrite shared history, or skip hooks.
