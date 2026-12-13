//! Stream a virtual monitor to the device over the accessory link, and inject
//! the device's touch and pen input.

use std::{
    cell::Cell,
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use nusb::MaybeFuture;
use panelink_protocol::{Codec, DeviceInfo, DisplayConfig, Message};

use crate::{
    aoa,
    control::Control,
    input::Input,
    layout,
    lock::Lock,
    mapping::{self, Mapping},
    secure,
    store::{Settings, Store},
    video, vmon,
};

/// Stream to each Android device as it is plugged in, until `quit` is set. A
/// device is tried once: after its session ends, replug it to start again.
pub fn serve(
    timeout: Duration,
    encoder: Option<video::Encoder>,
    control: &Arc<Control>,
    quit: &Arc<AtomicBool>,
) -> Result<()> {
    let mut seen = HashSet::new();
    tracing::info!("waiting for a device");
    while !quit.load(Ordering::Relaxed) {
        let devices: Vec<_> = nusb::list_devices().wait()?.collect();
        // Forget what has left, and nothing else: a device replugged while a
        // session was ending is new and must still be tried.
        seen.retain(|id| devices.iter().any(|d| d.id() == *id));
        for info in &devices {
            if !seen.insert(info.id()) {
                continue;
            }
            let session = aoa::open(info, timeout).and_then(|link| {
                link.map(|link| {
                    seen.insert(link.device);
                    control.update(|status| {
                        status.state = "connecting";
                        status.error.clear();
                    });
                    let device = link.device;
                    let result = run(link, timeout, encoder, control, quit);
                    let error = result.as_ref().err().map(|e| format!("{e:#}"));
                    if control.session_ended(error.unwrap_or_default()) {
                        seen.remove(&device);
                    }
                    result
                })
                .transpose()
            });
            match session {
                Ok(None) => continue,
                Ok(Some(())) => tracing::info!("session ended"),
                Err(e) => tracing::warn!("session ended: {e:#}"),
            }
            break;
        }
        thread::sleep(Duration::from_secs(1));
    }
    Ok(())
}

/// How often the lock screen is looked for while streaming.
const LOCK_POLL: Duration = Duration::from_millis(500);
/// GNOME closes the screencast as it starts to lock, and reports the screen
/// locked only once the lock screen is up.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// Stream to the device behind `link` until `quit` is set, the device leaving,
/// or an error. While the computer is locked the link stays open and the device
/// is told to wait.
pub fn run(
    link: aoa::Link,
    timeout: Duration,
    encoder: Option<video::Encoder>,
    control: &Control,
    quit: &AtomicBool,
) -> Result<()> {
    // Pairs a new device. No monitor, video or input before this succeeds.
    let (mut reader, mut writer, peer) = secure::establish(link, timeout, control, quit)?;
    let (info, name) = wait_for_device_info(&mut reader, timeout, quit)?;
    tracing::info!(?info, "device connected");
    Store::open_default()?.remember(&peer, &name)?;
    let lock = Lock::connect()?;
    let over = || quit.load(Ordering::Relaxed) || control.session_should_end();

    let mut outcome = Ok(());
    while !over() {
        if lock.is_locked() {
            tracing::info!("the computer is locked; waiting");
            control.update(|status| status.state = "locked");
            writer.send(&Message::Pause)?;
            writer.flush()?;
            while !over() && lock.is_locked() {
                if said_goodbye(&mut reader)? {
                    return Ok(());
                }
            }
            continue;
        }
        let session = Session {
            info: &info,
            name: &name,
            encoder,
            lock: &lock,
        };
        let result = session.stream(&mut reader, &mut writer, control, quit);
        if matches!(result, Ok(true)) {
            return Ok(());
        }
        let deadline = Instant::now() + LOCK_WAIT;
        while !over() && !lock.is_locked() && Instant::now() < deadline {
            if said_goodbye(&mut reader)? {
                return Ok(());
            }
        }
        if !lock.is_locked() {
            outcome = result.map(drop);
            break;
        }
    }
    // Also after an error, so the device does not keep showing its last frame.
    // Best effort: it may already be gone.
    let _ = writer.send(&Message::Bye).and_then(|()| writer.flush());
    outcome
}

/// Read while there is no monitor. Nothing is injected: there are no input
/// devices. True if the device said goodbye.
fn said_goodbye(reader: &mut secure::Reader) -> Result<bool> {
    while let Some(message) = reader.next_message()? {
        if message == Message::Bye {
            return Ok(true);
        }
    }
    reader.receive()?;
    Ok(false)
}

/// One virtual monitor's lifetime on an established link.
struct Session<'a> {
    info: &'a DeviceInfo,
    name: &'a str,
    encoder: Option<video::Encoder>,
    lock: &'a Lock,
}

impl Session<'_> {
    /// Stream until something ends it. True if the device said goodbye.
    fn stream(
        &self,
        reader: &mut secure::Reader,
        writer: &mut secure::Writer,
        control: &Control,
        quit: &AtomicBool,
    ) -> Result<bool> {
        // Read each time, so a change made while locked applies on unlock.
        let settings = Store::open_default()?.settings()?;
        let mode = mode_for(self.info, &settings)?;
        let encoder = self
            .encoder
            .or_else(|| video::Encoder::chosen(&settings.encoder));
        writer.send(&Message::DisplayConfig(DisplayConfig {
            width_px: mode.width,
            height_px: mode.height,
            refresh_mhz: mode.fps * 1000,
            codec: Codec::H264,
        }))?;

        // Before the video, so a missing udev rule is reported straight away.
        let input = Input::create(mode.width, mode.height, self.info.dpi)?;
        let monitors_before = mapping::virtual_monitors()?;
        let bitrate = Some(settings.bitrate_kbps).filter(|&kbps| kbps != 0);
        let video = video::Video::start(mode, encoder, bitrate)?;
        // Before reading any input, or it would land on the laptop's panel.
        let mapping = Mapping::to_new_monitor(&monitors_before)?;
        // Only a convenience: the stream works wherever the monitor is.
        if let Err(e) = layout::apply(&mapping.serial, &settings.position) {
            tracing::warn!("{e:#}");
        }
        control.update(|status| {
            status.state = "connected";
            status.device = self.name.into();
            status.width = mode.width;
            status.height = mode.height;
            status.fps = mode.fps;
            status.encoder = video.encoder.label().into();
        });
        tracing::info!(
            encoder = ?video.encoder,
            "streaming {}x{}@{}; Ctrl+C to stop",
            mode.width,
            mode.height,
            mode.fps
        );

        // Set when either direction ends this session.
        let done = AtomicBool::new(false);
        let keyframe_wanted = AtomicBool::new(false);
        thread::scope(|scope| {
            let listener = scope.spawn(|| {
                let stop = || quit.load(Ordering::Relaxed) || done.load(Ordering::Relaxed);
                let result = listen(reader, input, &keyframe_wanted, stop);
                done.store(true, Ordering::Relaxed);
                result
            });

            let checked = Cell::new(Instant::now());
            let locked = || {
                checked.get().elapsed() >= LOCK_POLL && {
                    checked.set(Instant::now());
                    self.lock.is_locked()
                }
            };
            let stop = || {
                quit.load(Ordering::Relaxed)
                    || done.load(Ordering::Relaxed)
                    || control.session_should_end()
                    || locked()
            };
            let sent = send_video(&video, writer, &keyframe_wanted, stop);
            // Always, so the listener and its input devices never outlive the session.
            done.store(true, Ordering::Relaxed);
            let heard = listener
                .join()
                .map_err(|_| anyhow!("the USB reader thread panicked"))?;
            // The reader usually sees an unplugged cable first and says it best.
            let goodbye = heard?;
            sent.map(|()| goodbye)
        })
    }
}

fn send_video(
    video: &video::Video,
    writer: &mut secure::Writer,
    keyframe_wanted: &AtomicBool,
    stop: impl Fn() -> bool,
) -> Result<()> {
    let mut stats = video::Stats::default();
    let mut since = Instant::now();
    while !stop() {
        if keyframe_wanted.swap(false, Ordering::Relaxed) {
            video.force_keyframe();
        }
        let Some(frame) = video.next_frame()? else {
            continue;
        };
        writer
            .send_video(frame.pts_us, frame.keyframe, &frame.data)
            .context("sending video")?;

        stats.add(&frame);
        if since.elapsed() >= Duration::from_secs(1) {
            tracing::info!("{}", stats.report(since.elapsed()));
            stats = video::Stats::default();
            since = Instant::now();
        }
    }
    Ok(())
}

fn wait_for_device_info(
    reader: &mut secure::Reader,
    timeout: Duration,
    quit: &AtomicBool,
) -> Result<(DeviceInfo, String)> {
    let deadline = Instant::now() + timeout;
    let mut name = String::from("Android device");
    loop {
        match reader.wait(deadline, quit)? {
            Message::DeviceInfo(info) => return Ok((info, name)),
            Message::Hello { name: theirs } => name = theirs,
            other => tracing::debug!(?other, "ignoring message"),
        }
    }
}

/// Handle what the device sends while video is flowing. True if it said goodbye.
fn listen(
    reader: &mut secure::Reader,
    mut input: Input,
    keyframe_wanted: &AtomicBool,
    stop: impl Fn() -> bool,
) -> Result<bool> {
    while !stop() {
        while let Some(message) = reader.next_message()? {
            match message {
                Message::RequestKeyframe => keyframe_wanted.store(true, Ordering::Relaxed),
                Message::Input(event) => input.inject(&event.pointers)?,
                Message::Bye => return Ok(true),
                other => tracing::debug!(?other, "ignoring message"),
            }
        }
        reader.receive()?;
    }
    Ok(false)
}

/// The monitor to create: what the user chose, or else the device's screen,
/// landscape, at its fastest refresh rate.
fn mode_for(info: &DeviceInfo, settings: &Settings) -> Result<vmon::Mode> {
    if info.decoders & Codec::H264.bit() == 0 {
        bail!("the device has no H.264 decoder");
    }
    let (width, height) = if settings.width == 0 {
        (
            info.width_px.max(info.height_px),
            info.width_px.min(info.height_px),
        )
    } else {
        (settings.width, settings.height)
    };
    // Frames beyond the panel's refresh rate would be decoded and never shown.
    let panel = info.max_refresh_mhz.saturating_add(500) / 1000;
    let fps = match settings.fps {
        0 => panel,
        chosen => chosen.min(panel),
    };
    // H.264 with 4:2:0 chroma needs even dimensions.
    crate::checked_mode(width & !1, height & !1, fps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(width_px: u32, height_px: u32, max_refresh_mhz: u32) -> DeviceInfo {
        DeviceInfo {
            width_px,
            height_px,
            max_refresh_mhz,
            dpi: 240,
            max_touch_points: 10,
            has_stylus: false,
            decoders: Codec::H264.bit(),
        }
    }

    #[test]
    fn mode_is_landscape_even_and_at_the_device_rate() {
        let mode = mode_for(&device(1201, 2001, 119_880), &Settings::default()).unwrap();
        assert_eq!((mode.width, mode.height, mode.fps), (2000, 1200, 120));
    }

    #[test]
    fn rejects_hostile_device_info() {
        let auto = Settings::default();
        assert!(mode_for(&device(0, 0, 60_000), &auto).is_err());
        assert!(mode_for(&device(u32::MAX, u32::MAX, 60_000), &auto).is_err());
        assert!(mode_for(&device(1920, 1200, u32::MAX), &auto).is_err());
        let no_h264 = DeviceInfo {
            decoders: 0,
            ..device(1920, 1200, 60_000)
        };
        assert!(mode_for(&no_h264, &auto).is_err());
    }

    #[test]
    fn a_chosen_mode_replaces_the_devices() {
        let chosen = Settings {
            width: 1281,
            height: 800,
            fps: 30,
            ..Settings::default()
        };
        let mode = mode_for(&device(1200, 2000, 60_000), &chosen).unwrap();
        assert_eq!((mode.width, mode.height, mode.fps), (1280, 800, 30));
        let too_fast = Settings { fps: 120, ..chosen };
        let mode = mode_for(&device(1200, 2000, 60_000), &too_fast).unwrap();
        assert_eq!(mode.fps, 60);
    }
}
