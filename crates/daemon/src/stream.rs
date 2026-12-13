//! Stream a virtual monitor to the device over the accessory link, and inject
//! the device's touch and pen input.

use std::{
    io::{ErrorKind, Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use nusb::{
    io::{EndpointRead, EndpointWrite},
    transfer::Bulk,
};
use panelink_protocol::{
    Codec, DeviceInfo, DisplayConfig, Message, StreamDecoder, video_frame_prefix,
};

use crate::{
    aoa,
    input::Input,
    mapping::{self, Mapping},
    video, vmon,
};

/// How often blocking waits look at the stop flag.
const POLL: Duration = Duration::from_millis(100);
/// A device that stops reading for this long is gone.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// Run until Ctrl+C, the device leaving, or an error.
pub fn run(
    timeout: Duration,
    encoder: Option<video::Encoder>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let link = aoa::connect(timeout)?;
    let (mut reader, mut writer) = (link.reader, link.writer);
    reader.set_read_timeout(POLL);
    writer.set_write_timeout(WRITE_TIMEOUT);

    // Not flushed: it stays queued until the user has allowed the app to read.
    send(
        &mut writer,
        &Message::Hello {
            name: crate::hostname(),
        },
    )?;
    let mut decoder = StreamDecoder::new();
    let info = wait_for_device_info(&mut reader, &mut decoder, timeout, &stop)?;
    tracing::info!(?info, "device connected");
    let mode = mode_for(&info)?;
    send(
        &mut writer,
        &Message::DisplayConfig(DisplayConfig {
            width_px: mode.width,
            height_px: mode.height,
            refresh_mhz: mode.fps * 1000,
            codec: Codec::H264,
        }),
    )?;

    // Before the video, so a missing udev rule is reported straight away.
    let input = Input::create(mode.width, mode.height, info.dpi)?;
    let monitors_before = mapping::virtual_monitors()?;
    let video = video::Video::start(mode, encoder)?;
    // Before reading any input, or it would land on the laptop's panel.
    let _mapping = Mapping::to_new_monitor(&monitors_before)?;
    tracing::info!(
        encoder = ?video.encoder,
        "streaming {}x{}@{}; Ctrl+C to stop",
        mode.width,
        mode.height,
        mode.fps
    );

    let keyframe_wanted = Arc::new(AtomicBool::new(false));
    let listener = thread::spawn({
        let (stop, keyframe_wanted) = (stop.clone(), keyframe_wanted.clone());
        move || {
            let result = listen(reader, decoder, input, &keyframe_wanted, &stop);
            stop.store(true, Ordering::Relaxed);
            result
        }
    });

    let mut stats = video::Stats::default();
    let mut since = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if keyframe_wanted.swap(false, Ordering::Relaxed) {
            video.force_keyframe();
        }
        let Some(frame) = video.next_frame()? else {
            continue;
        };
        let prefix = video_frame_prefix(frame.pts_us, frame.keyframe, frame.data.len())?;
        writer
            .write_all(&prefix)
            .and_then(|()| writer.write_all(&frame.data))
            .context("sending video")?;
        // Without this, a frame that fills whole USB packets can sit in the
        // device's read until the next one arrives.
        writer.submit_end();

        stats.add(&frame);
        if since.elapsed() >= Duration::from_secs(1) {
            tracing::info!("{}", stats.report(since.elapsed()));
            stats = video::Stats::default();
            since = Instant::now();
        }
    }

    // Best effort: the device may already be gone.
    let _ = send(&mut writer, &Message::Bye).and_then(|()| Ok(writer.flush()?));
    listener
        .join()
        .map_err(|_| anyhow!("the USB reader thread panicked"))?
}

fn send(writer: &mut EndpointWrite<Bulk>, message: &Message) -> Result<()> {
    writer.write_all(&message.to_bytes()?)?;
    writer.submit_end();
    Ok(())
}

/// Feed the decoder with whatever arrives within the reader's timeout.
fn receive(reader: &mut EndpointRead<Bulk>, decoder: &mut StreamDecoder) -> Result<()> {
    let mut buf = [0; 16 * 1024];
    match reader.read(&mut buf) {
        Ok(0) => bail!("the device closed the link"),
        Ok(n) => decoder.push(&buf[..n]),
        Err(e) if e.kind() == ErrorKind::TimedOut => {}
        Err(e) => return Err(e).context("reading from the device"),
    }
    Ok(())
}

fn wait_for_device_info(
    reader: &mut EndpointRead<Bulk>,
    decoder: &mut StreamDecoder,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<DeviceInfo> {
    let deadline = Instant::now() + timeout;
    while !stop.load(Ordering::Relaxed) {
        while let Some(message) = decoder
            .next_message()
            .context("the device sent an invalid message")?
        {
            match message {
                Message::DeviceInfo(info) => return Ok(info),
                other => tracing::debug!(?other, "ignoring message"),
            }
        }
        if Instant::now() >= deadline {
            bail!("no reply from the device; is the Panelink app open? Replug the cable and retry");
        }
        receive(reader, decoder)?;
    }
    bail!("interrupted")
}

/// Handle what the device sends while video is flowing.
fn listen(
    mut reader: EndpointRead<Bulk>,
    mut decoder: StreamDecoder,
    mut input: Input,
    keyframe_wanted: &AtomicBool,
    stop: &AtomicBool,
) -> Result<()> {
    while !stop.load(Ordering::Relaxed) {
        while let Some(message) = decoder
            .next_message()
            .context("the device sent an invalid message")?
        {
            match message {
                Message::RequestKeyframe => keyframe_wanted.store(true, Ordering::Relaxed),
                Message::Input(event) => input.inject(&event.pointers)?,
                Message::Bye => return Ok(()),
                other => tracing::debug!(?other, "ignoring message"),
            }
        }
        receive(&mut reader, &mut decoder)?;
    }
    Ok(())
}

/// The monitor to create for a device: landscape, at its fastest refresh rate.
fn mode_for(info: &DeviceInfo) -> Result<vmon::Mode> {
    if info.decoders & Codec::H264.bit() == 0 {
        bail!("the device has no H.264 decoder");
    }
    // H.264 with 4:2:0 chroma needs even dimensions.
    let width = info.width_px.max(info.height_px) & !1;
    let height = info.width_px.min(info.height_px) & !1;
    let fps = info.max_refresh_mhz.saturating_add(500) / 1000;
    crate::checked_mode(width, height, fps)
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
        let mode = mode_for(&device(1201, 2001, 119_880)).unwrap();
        assert_eq!((mode.width, mode.height, mode.fps), (2000, 1200, 120));
    }

    #[test]
    fn rejects_hostile_device_info() {
        assert!(mode_for(&device(0, 0, 60_000)).is_err());
        assert!(mode_for(&device(u32::MAX, u32::MAX, 60_000)).is_err());
        assert!(mode_for(&device(1920, 1200, u32::MAX)).is_err());
        let no_h264 = DeviceInfo {
            decoders: 0,
            ..device(1920, 1200, 60_000)
        };
        assert!(mode_for(&no_h264).is_err());
    }
}
