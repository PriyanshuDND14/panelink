//! panelinkd: the Panelink Linux daemon.
//!
//! Test commands that prove each part works on real hardware:
//!
//! * `panelinkd probe`           list Android devices that answer the AOA handshake
//! * `panelinkd link-test`       switch the phone to accessory mode and exchange messages with the app
//! * `panelinkd virtual-monitor` add a virtual monitor to GNOME and count the frames it renders
//! * `panelinkd video-test`      capture and encode a virtual monitor without a phone
//!
//! `panelinkd stream` uses the device as a second monitor with touch and pen
//! input, and `panelinkd service` does so for every device plugged in.

mod aoa;
mod confirm;
mod control;
mod input;
mod layout;
mod lock;
mod mapping;
mod secure;
mod store;
mod stream;
mod video;
mod vmon;

use control::Control;

use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use nusb::MaybeFuture;
use panelink_protocol::Message;

#[derive(Parser)]
#[command(version, about = "Use an Android device as a second monitor over USB")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List connected Android devices (no changes are made to them).
    Probe,
    /// Pair with the app if needed, then exchange messages with it.
    LinkTest {
        /// Seconds to wait for the user to accept the prompt on the device.
        #[arg(long, default_value_t = 30)]
        timeout: u64,
    },
    /// Create a GNOME virtual monitor and report the frame rate Mutter renders.
    VirtualMonitor {
        #[command(flatten)]
        mode: ModeArgs,
    },
    /// Use the device as a second monitor.
    Stream {
        /// Seconds to wait for the user to accept the prompt on the device.
        #[arg(long, default_value_t = 30)]
        timeout: u64,
        /// Use this encoder instead of the best one available.
        #[arg(long)]
        encoder: Option<video::Encoder>,
    },
    /// Stream to each device as it is plugged in (what the systemd unit runs).
    Service {
        /// Seconds to wait for the user to accept the prompt on the device.
        #[arg(long, default_value_t = 60)]
        timeout: u64,
        /// Use this encoder instead of the best one available.
        #[arg(long)]
        encoder: Option<video::Encoder>,
    },
    /// Encode a virtual monitor without a device and report the frame rate.
    VideoTest {
        #[arg(long, default_value_t = 5)]
        seconds: u64,
        /// Also write the H.264 stream to this file.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Use this encoder instead of the best one available.
        #[arg(long)]
        encoder: Option<video::Encoder>,
        #[command(flatten)]
        mode: ModeArgs,
    },
}

#[derive(Args)]
struct ModeArgs {
    #[arg(long, default_value_t = 1920)]
    width: u32,
    #[arg(long, default_value_t = 1200)]
    height: u32,
    #[arg(long, default_value_t = 60)]
    fps: u32,
}

impl ModeArgs {
    fn mode(&self) -> Result<vmon::Mode> {
        checked_mode(self.width, self.height, self.fps)
    }
}

fn checked_mode(width: u32, height: u32, fps: u32) -> Result<vmon::Mode> {
    if !(320..=7680).contains(&width)
        || !(240..=4320).contains(&height)
        || !(1..=240).contains(&fps)
    {
        bail!("mode out of range (320x240 to 7680x4320, 1 to 240 fps)");
    }
    Ok(vmon::Mode { width, height, fps })
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    match Cli::parse().cmd {
        Cmd::Probe => probe(),
        Cmd::LinkTest { timeout } => link_test(Duration::from_secs(timeout)),
        Cmd::VirtualMonitor { mode } => vmon::run(mode.mode()?, stop_on_signal()?),
        Cmd::Stream { timeout, encoder } => {
            let quit = stop_on_signal()?;
            let timeout = Duration::from_secs(timeout);
            let control = Control::default();
            stream::run(aoa::connect(timeout)?, timeout, encoder, &control, &quit)
        }
        Cmd::Service { timeout, encoder } => {
            let quit = stop_on_signal()?;
            let control = Arc::new(Control::default());
            let _bus = control::serve(control.clone())?;
            stream::serve(Duration::from_secs(timeout), encoder, &control, &quit)
        }
        Cmd::VideoTest {
            seconds,
            out,
            encoder,
            mode,
        } => video_test(
            Duration::from_secs(seconds),
            out.as_deref(),
            encoder,
            mode.mode()?,
        ),
    }
}

fn probe() -> Result<()> {
    let mut found = 0;
    for info in nusb::list_devices().wait()? {
        let label = format!(
            "{:04x}:{:04x} {} {}",
            info.vendor_id(),
            info.product_id(),
            info.manufacturer_string().unwrap_or(""),
            info.product_string().unwrap_or("")
        );
        if aoa::is_accessory(&info) {
            println!("{label}  -> already in accessory mode");
            found += 1;
            continue;
        }
        match aoa::probe(&info) {
            Ok(Some(v)) => {
                println!("{label}  -> Android, AOA version {v}");
                found += 1;
            }
            Ok(None) => {}
            Err(e) => tracing::debug!("{label}: {e:#}"),
        }
    }
    if found == 0 {
        println!(
            "No Android devices found. Use a data-capable cable, unlock the device, and check the udev rule is installed."
        );
    }
    Ok(())
}

fn link_test(timeout: Duration) -> Result<()> {
    let quit = stop_on_signal()?;
    let control = Control::default();
    let (mut reader, mut writer, _) =
        secure::establish(aoa::connect(timeout)?, timeout, &control, &quit)?;

    let nonce = 0x5EED_u64;
    writer.send(&Message::Ping { nonce })?;
    writer.flush()?;
    let sent_at = Instant::now();

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match reader
            .wait(deadline, &quit)
            .context("no Pong from the device")?
        {
            Message::Hello { name } => println!("device says hello: {name}"),
            Message::DeviceInfo(info) => println!("device info: {info:?}"),
            Message::Pong { nonce: n } if n == nonce => break,
            other => tracing::debug!(?other, "ignoring message"),
        }
    }
    println!(
        "encrypted round trip over USB: {:.2} ms",
        sent_at.elapsed().as_secs_f64() * 1000.0
    );
    writer.send(&Message::Bye)?;
    writer.flush()?;
    println!("link test passed");
    Ok(())
}

fn video_test(
    duration: Duration,
    out: Option<&Path>,
    encoder: Option<video::Encoder>,
    mode: vmon::Mode,
) -> Result<()> {
    let stop = stop_on_signal()?;
    let mut file = out.map(File::create).transpose()?;
    let video = video::Video::start(mode, encoder, None)?;
    println!("encoder: {:?}", video.encoder);
    let mut stats = video::Stats::default();
    let start = Instant::now();
    while start.elapsed() < duration && !stop.load(Ordering::Relaxed) {
        let Some(frame) = video.next_frame()? else {
            continue;
        };
        if let Some(file) = &mut file {
            file.write_all(&frame.data)?;
        }
        stats.add(&frame);
    }
    if stats.frames == 0 {
        bail!("no frames were encoded");
    }
    println!("{}", stats.report(start.elapsed()));
    Ok(())
}

fn hostname() -> String {
    // The kernel's: /etc/hostname is empty on some installs.
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|_| "linux".into())
}

/// A flag that is set on Ctrl+C or SIGTERM (systemd stop).
fn stop_on_signal() -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    ctrlc::set_handler(move || s.store(true, Ordering::Relaxed))
        .context("installing signal handler")?;
    Ok(stop)
}
