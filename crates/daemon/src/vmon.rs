//! Virtual monitor on GNOME (Wayland and GNOME 40+) via Mutter's ScreenCast
//! D-Bus API.
//!
//! `RecordVirtual` with `is-platform = true` makes Mutter add a real monitor
//! to the desktop layout: it shows up in Settings > Displays, windows can be
//! dragged onto it, and it behaves like a plugged-in screen. Mutter then
//! streams that monitor's contents to us through PipeWire. The monitor size
//! and refresh rate are whatever we request when we connect to the stream.
//!
//! The monitor lives exactly as long as our D-Bus connection and PipeWire
//! stream, so if the daemon crashes the monitor disappears on its own.
//! No kernel module and no root are needed, so this works with Secure Boot.

use std::{
    cell::Cell,
    collections::HashMap,
    rc::Rc,
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use pipewire as pw;
use pw::spa;
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{OwnedObjectPath, Value},
};

const BUS_NAME: &str = "org.gnome.Mutter.ScreenCast";
const SCREENCAST_PATH: &str = "/org/gnome/Mutter/ScreenCast";
const IFACE_SCREENCAST: &str = "org.gnome.Mutter.ScreenCast";
const IFACE_SESSION: &str = "org.gnome.Mutter.ScreenCast.Session";
const IFACE_STREAM: &str = "org.gnome.Mutter.ScreenCast.Stream";

/// Cursor drawn into the frames. "metadata" (2) would let the device render
/// it with lower latency.
const CURSOR_MODE_EMBEDDED: u32 = 1;

#[derive(Debug, Clone, Copy)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

/// Whether GNOME refuses screencasts, as it does while the screen is locked or
/// blanked. Asked by trying: GNOME reports "locked" and "screensaver active"
/// only some time after it has started refusing.
pub fn screencast_inhibited() -> bool {
    let create = || -> zbus::Result<OwnedObjectPath> {
        // Dropping the connection discards a session that was granted.
        let conn = Connection::session()?;
        let props: HashMap<&str, Value> = HashMap::new();
        Proxy::new(&conn, BUS_NAME, SCREENCAST_PATH, IFACE_SCREENCAST)?
            .call("CreateSession", &(props,))
    };
    create().is_err_and(|e| e.to_string().contains("Session creation inhibited"))
}

/// A live Mutter screencast session backing one virtual monitor.
pub struct MutterSession {
    _conn: Connection,
    session: Proxy<'static>,
    pub node_id: u32,
}

impl MutterSession {
    pub fn create() -> Result<Self> {
        let conn = Connection::session().context("connecting to the session D-Bus")?;
        let screencast = Proxy::new(&conn, BUS_NAME, SCREENCAST_PATH, IFACE_SCREENCAST)?;

        let version: Result<i32, _> = screencast.get_property("Version");
        match version {
            Ok(v) => tracing::info!(api_version = v, "found Mutter ScreenCast API"),
            Err(_) => bail!(
                "Mutter ScreenCast API not found. This backend needs GNOME 40 or newer; \
                 on X11 or other desktops use the EVDI backend (coming in a later step)"
            ),
        }

        let props: HashMap<&str, Value> = HashMap::new();
        let session_path: OwnedObjectPath = screencast
            .call("CreateSession", &(props,))
            .context("CreateSession")?;
        let session = Proxy::new(&conn, BUS_NAME, session_path, IFACE_SESSION)?;

        let mut props: HashMap<&str, Value> = HashMap::new();
        props.insert("cursor-mode", Value::U32(CURSOR_MODE_EMBEDDED));
        props.insert("is-platform", Value::Bool(true));
        let stream_path: OwnedObjectPath = session
            .call("RecordVirtual", &(props,))
            .context("RecordVirtual (needs GNOME 40+)")?;
        let stream = Proxy::new(&conn, BUS_NAME, stream_path, IFACE_STREAM)?;

        // Subscribe before Start so the signal can't be missed.
        let mut added = stream.receive_signal("PipeWireStreamAdded")?;
        session
            .call_method("Start", &())
            .context("starting screencast session")?;
        let msg = added
            .next()
            .context("Mutter closed the stream before it started")?;
        let (node_id,): (u32,) = msg.body().deserialize()?;
        tracing::info!(node_id, "virtual monitor stream is ready");

        Ok(Self {
            _conn: conn,
            session,
            node_id,
        })
    }
}

impl Drop for MutterSession {
    fn drop(&mut self) {
        let _ = self.session.call_method("Stop", &());
    }
}

/// Create a virtual monitor and consume its frames until `stop` is set.
///
/// Frames are only counted, to prove the monitor exists and Mutter renders to
/// it at the requested rate. Streaming uses [`crate::video`] instead.
pub fn run(mode: Mode, stop: Arc<AtomicBool>) -> Result<()> {
    let session = MutterSession::create()?;

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None).context("connecting to PipeWire")?;

    let stream = pw::stream::StreamBox::new(
        &core,
        "panelink-virtual-monitor",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;

    let frames = Rc::new(Cell::new(0u64));
    let frames_cb = frames.clone();
    let _listener = stream
        .add_local_listener_with_user_data(())
        .state_changed(|_, _, old, new| tracing::debug!(?old, ?new, "stream state"))
        .param_changed(|_, _, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let mut info = spa::param::video::VideoInfoRaw::default();
            if info.parse(param).is_ok() {
                tracing::info!(
                    width = info.size().width,
                    height = info.size().height,
                    fps = format_args!("{}/{}", info.framerate().num, info.framerate().denom),
                    format = ?info.format(),
                    "virtual monitor mode negotiated"
                );
            }
        })
        .process(move |stream, _| {
            if let Some(mut buffer) = stream.dequeue_buffer()
                && !buffer.datas_mut().is_empty()
            {
                frames_cb.set(frames_cb.get() + 1);
            }
        })
        .register()?;

    let format = format_pod(mode)?;
    let mut params = [spa::pod::Pod::from_bytes(&format).context("building format")?];
    stream.connect(
        spa::utils::Direction::Input,
        Some(session.node_id),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;

    tracing::info!(
        "virtual monitor {}x{}@{} requested; open Settings > Displays to arrange it. Ctrl+C to remove it.",
        mode.width,
        mode.height,
        mode.fps
    );

    // Report the frame rate once a second and watch for Ctrl+C.
    let last = Cell::new((Instant::now(), 0u64));
    let ml = mainloop.clone();
    let timer = mainloop.loop_().add_timer(move |_| {
        if stop.load(Ordering::Relaxed) {
            ml.quit();
            return;
        }
        let now = Instant::now();
        let n = frames.get();
        let (t0, n0) = last.get();
        let fps = (n - n0) as f64 / now.duration_since(t0).as_secs_f64();
        tracing::info!(
            fps = format_args!("{fps:.1}"),
            total = n,
            "frames from Mutter"
        );
        last.set((now, n));
    });
    timer
        .update_timer(Some(Duration::from_secs(1)), Some(Duration::from_secs(1)))
        .into_result()?;

    mainloop.run();
    drop(session); // Stop the session; Mutter removes the monitor.
    Ok(())
}

fn format_pod(mode: Mode) -> Result<Vec<u8>> {
    use spa::param::{
        format::FormatProperties as F, format::MediaSubtype, format::MediaType, video::VideoFormat,
    };
    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(F::MediaType, Id, MediaType::Video),
        spa::pod::property!(F::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            F::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::RGBx,
            VideoFormat::BGRA,
            VideoFormat::RGBA
        ),
        // A fixed size: for virtual streams Mutter sizes the new monitor to
        // match what the consumer asks for.
        spa::pod::property!(
            F::VideoSize,
            Rectangle,
            spa::utils::Rectangle {
                width: mode.width,
                height: mode.height
            }
        ),
        spa::pod::property!(
            F::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction {
                num: mode.fps,
                denom: 1
            },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction {
                num: mode.fps,
                denom: 1
            }
        ),
    );
    Ok(spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )?
    .0
    .into_inner())
}
