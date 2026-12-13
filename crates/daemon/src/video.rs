//! Capture the virtual monitor and encode it to H.264 with GStreamer.
//!
//! `pipewiresrc` consumes Mutter's stream itself, so frame buffers never pass
//! through our code until they are encoded.

use std::{
    cell::Cell,
    fmt,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

use crate::vmon::{Mode, MutterSession};

/// H.264 encoder element, in order of preference.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Encoder {
    /// NVIDIA NVENC.
    #[value(name = "nvh264enc")]
    Nvenc,
    /// VA-API (AMD, Intel).
    #[value(name = "vah264enc")]
    Vaapi,
    /// Software.
    #[value(name = "x264enc")]
    X264,
}

impl Encoder {
    const ALL: [Encoder; 3] = [Encoder::Nvenc, Encoder::Vaapi, Encoder::X264];

    /// The encoder named by the settings, if they name one.
    pub fn chosen(setting: &str) -> Option<Self> {
        match setting {
            "nvenc" => Some(Encoder::Nvenc),
            "vaapi" => Some(Encoder::Vaapi),
            "software" => Some(Encoder::X264),
            _ => None,
        }
    }

    /// What the user is shown.
    pub fn label(self) -> &'static str {
        match self {
            Encoder::Nvenc => "NVENC",
            Encoder::Vaapi => "VA-API",
            Encoder::X264 => "Software",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Encoder::Nvenc => "nvh264enc",
            Encoder::Vaapi => "vah264enc",
            Encoder::X264 => "x264enc",
        }
    }

    fn available(self) -> bool {
        let converter = match self {
            Encoder::Vaapi => "vapostproc",
            Encoder::Nvenc | Encoder::X264 => "videoconvert",
        };
        [converter, self.name()]
            .iter()
            .all(|e| gst::ElementFactory::find(e).is_some())
    }

    fn chain(self, gop: u32, kbps: u32) -> String {
        match self {
            Encoder::Nvenc => format!(
                "videoconvert ! nvh264enc preset=low-latency-hp rc-mode=cbr zerolatency=true \
                 bframes=0 gop-size={gop} bitrate={kbps}"
            ),
            // No rate-control: its values differ per driver, and cbr is the default.
            Encoder::Vaapi => format!(
                "vapostproc ! vah264enc bitrate={kbps} key-int-max={gop} b-frames=0 \
                 target-usage=7 ref-frames=1"
            ),
            // I420, or x264 would keep RGB's full chroma in a 4:4:4 profile
            // that phone decoders do not support.
            Encoder::X264 => format!(
                "videoconvert ! video/x-raw,format=I420 ! x264enc tune=zerolatency \
                 speed-preset=ultrafast bitrate={kbps} key-int-max={gop} bframes=0"
            ),
        }
    }
}

/// One encoded access unit, borrowed from GStreamer's buffer.
pub struct Frame {
    pub data: gst::MappedBuffer<gst::buffer::Readable>,
    pub pts_us: u64,
    pub keyframe: bool,
    /// Time from the frame entering the pipeline to being ready to send.
    pub latency: Duration,
}

/// Longer than the source's one-second keepalive, so silence means a stall.
const STALL: Duration = Duration::from_millis(2500);

/// A virtual monitor being encoded.
pub struct Video {
    pipeline: gst::Pipeline,
    sink: gst_app::AppSink,
    bus: gst::Bus,
    /// When a frame last arrived, to notice a stalled capture.
    last_frame: Cell<Instant>,
    pub encoder: Encoder,
    // Declared last: the monitor is removed after the pipeline has stopped.
    _session: MutterSession,
}

impl Video {
    /// Without a `bitrate` in kbit/s, one is chosen from the mode.
    pub fn start(mode: Mode, encoder: Option<Encoder>, bitrate: Option<u32>) -> Result<Self> {
        gst::init().context("initialising GStreamer")?;
        let encoder = match encoder {
            Some(e) if e.available() => e,
            Some(e) => bail!("GStreamer cannot provide {}", e.name()),
            None => Encoder::ALL
                .into_iter()
                .find(|e| e.available())
                .context("no H.264 encoder found; see docs/DEVELOPMENT.md")?,
        };
        let session = MutterSession::create()?;

        let Mode { width, height, fps } = mode;
        // About 0.1 bit per pixel per frame (14 Mbit/s at 1920x1200@60): sharp
        // text, and far below what a USB 2 cable carries.
        let kbps = bitrate.unwrap_or_else(|| {
            (u64::from(width) * u64::from(height) * u64::from(fps) / 10_000) as u32
        });
        // Keyframes are large and only needed to recover, which the device can
        // also request, so space them a few seconds apart.
        let gop = fps * 4;
        // max-framerate, not framerate: Mutter's stream has a variable rate.
        // keepalive-time resends the last frame, so a requested keyframe
        // arrives even when nothing on the monitor changes.
        let description = format!(
            "pipewiresrc path={node} do-timestamp=true keepalive-time=1000 \
             ! video/x-raw,width={width},height={height},max-framerate={fps}/1 \
             ! {chain} \
             ! h264parse config-interval=-1 \
             ! video/x-h264,stream-format=byte-stream,alignment=au \
             ! appsink name=sink sync=false max-buffers=1",
            node = session.node_id,
            chain = encoder.chain(gop, kbps),
        );
        let pipeline = gst::parse::launch(&description)
            .context("building the video pipeline")?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("video pipeline is not a pipeline"))?;
        let sink = pipeline
            .by_name("sink")
            .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
            .context("video pipeline has no appsink")?;
        let bus = pipeline.bus().context("video pipeline has no bus")?;
        let video = Self {
            pipeline,
            sink,
            bus,
            last_frame: Cell::new(Instant::now()),
            encoder,
            _session: session,
        };
        video.play()?;
        Ok(video)
    }

    fn play(&self) -> Result<()> {
        if self.pipeline.set_state(gst::State::Playing).is_err() {
            self.check_bus()?;
            bail!("the video pipeline did not start");
        }
        self.last_frame.set(Instant::now());
        Ok(())
    }

    /// A change of monitor layout (closing the lid, say) can leave the capture
    /// silent for good, with no error. Reconnecting to the same stream recovers
    /// it, and the virtual monitor stays.
    fn restart(&self) -> Result<()> {
        tracing::warn!("no video (did the monitor layout change?); restarting the capture");
        self.pipeline
            .set_state(gst::State::Null)
            .context("stopping the video pipeline")?;
        self.play()
    }

    /// Wait up to 100 ms for the next encoded frame.
    pub fn next_frame(&self) -> Result<Option<Frame>> {
        self.check_bus()?;
        let Some(sample) = self
            .sink
            .try_pull_sample(gst::ClockTime::from_mseconds(100))
        else {
            if self.last_frame.get().elapsed() >= STALL {
                self.restart()?;
            }
            return Ok(None);
        };
        self.last_frame.set(Instant::now());
        let buffer = sample.buffer_owned().context("sample without a buffer")?;
        // The running time, because encoders may shift raw timestamps
        // (x264enc adds 1000 hours).
        let time = sample
            .segment()
            .and_then(|s| s.downcast_ref::<gst::ClockTime>())
            .and_then(|s| s.to_running_time(buffer.pts()))
            .context("encoded frame without a timestamp")?;
        let latency = self
            .pipeline
            .current_running_time()
            .map_or(Duration::ZERO, |now| {
                Duration::from_nanos(now.saturating_sub(time).nseconds())
            });
        Ok(Some(Frame {
            keyframe: !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT),
            pts_us: time.useconds(),
            latency,
            data: buffer
                .into_mapped_buffer_readable()
                .map_err(|_| anyhow!("cannot read the encoded frame"))?,
        }))
    }

    /// Make the next frame a keyframe with SPS and PPS.
    pub fn force_keyframe(&self) {
        let request = gst::Structure::builder("GstForceKeyUnit")
            .field("all-headers", true)
            .build();
        if !self
            .sink
            .send_event(gst::event::CustomUpstream::new(request))
        {
            tracing::warn!("the encoder did not accept the keyframe request");
        }
    }

    fn check_bus(&self) -> Result<()> {
        let Some(msg) = self
            .bus
            .pop_filtered(&[gst::MessageType::Error, gst::MessageType::Eos])
        else {
            return Ok(());
        };
        match msg.view() {
            gst::MessageView::Error(e) => {
                tracing::debug!(debug = ?e.debug(), "pipeline error details");
                bail!("video pipeline: {}", e.error())
            }
            _ => bail!("video stream ended (was the virtual monitor removed?)"),
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Totals over a period, for the frame rate, frame size and latency report.
#[derive(Default)]
pub struct Stats {
    pub frames: u32,
    keyframes: u32,
    bytes: u64,
    latency: Duration,
}

impl Stats {
    pub fn add(&mut self, frame: &Frame) {
        self.frames += 1;
        self.keyframes += u32::from(frame.keyframe);
        self.bytes += frame.data.len() as u64;
        self.latency += frame.latency;
    }

    /// Describe what was added over `elapsed`.
    pub fn report(&self, elapsed: Duration) -> impl fmt::Display {
        let n = self.frames.max(1);
        format!(
            "{:.1} fps, {} keyframes, {:.1} KB/frame, {:.1} ms capture to encoded",
            f64::from(self.frames) / elapsed.as_secs_f64(),
            self.keyframes,
            self.bytes as f64 / f64::from(n) / 1000.0,
            (self.latency / n).as_secs_f64() * 1000.0,
        )
    }
}
