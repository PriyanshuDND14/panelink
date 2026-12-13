//! panelinkd: the Panelink Linux daemon.
//!
//! Step 1 provides three test commands that prove the hardest parts work on
//! real hardware before the full pipeline is built:
//!
//! * `panelinkd probe`           list Android devices that answer the AOA handshake
//! * `panelinkd link-test`       switch the phone to accessory mode and exchange messages with the app
//! * `panelinkd virtual-monitor` add a virtual monitor to GNOME and count the frames it renders

mod aoa;
mod vmon;

use std::{
    io::{Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use nusb::MaybeFuture;
use panelink_protocol::{Message, StreamDecoder};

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
    /// Switch the device to accessory mode and exchange Hello/Ping with the app.
    LinkTest {
        /// Seconds to wait for the user to accept the prompt on the device.
        #[arg(long, default_value_t = 30)]
        timeout: u64,
    },
    /// Create a GNOME virtual monitor and report the frame rate Mutter renders.
    VirtualMonitor {
        #[arg(long, default_value_t = 1920)]
        width: u32,
        #[arg(long, default_value_t = 1200)]
        height: u32,
        #[arg(long, default_value_t = 60)]
        fps: u32,
    },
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
        Cmd::VirtualMonitor { width, height, fps } => {
            if !(320..=7680).contains(&width)
                || !(240..=4320).contains(&height)
                || !(1..=240).contains(&fps)
            {
                bail!("mode out of range (320x240 to 7680x4320, 1 to 240 fps)");
            }
            let stop = Arc::new(AtomicBool::new(false));
            let s = stop.clone();
            ctrlc_flag(move || s.store(true, Ordering::Relaxed))?;
            vmon::run(vmon::Mode { width, height, fps }, stop)
        }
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
    let mut link = aoa::connect(timeout)?;

    let mut out = Vec::new();
    Message::Hello { name: hostname() }.encode(&mut out)?;
    let nonce = 0x5EED_u64;
    Message::Ping { nonce }.encode(&mut out)?;
    link.writer.write_all(&out)?;
    link.writer.flush()?;
    let sent_at = Instant::now();

    let mut dec = StreamDecoder::new();
    let mut buf = [0u8; 16 * 1024];
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut got_pong = false;
    while Instant::now() < deadline && !got_pong {
        let n = link.reader.read(&mut buf).context("reading from device")?;
        if n == 0 {
            bail!("device closed the link");
        }
        dec.push(&buf[..n]);
        while let Some(msg) = dec
            .next_message()
            .context("device sent an invalid message")?
        {
            match msg {
                Message::Hello { name } => println!("device says hello: {name}"),
                Message::DeviceInfo(info) => println!("device info: {info:?}"),
                Message::Pong { nonce: n } if n == nonce => {
                    println!(
                        "round trip over USB: {:.2} ms",
                        sent_at.elapsed().as_secs_f64() * 1000.0
                    );
                    got_pong = true;
                }
                other => tracing::debug!(?other, "ignoring message"),
            }
        }
    }
    if !got_pong {
        bail!("no Pong from the device within 10 s; is the Panelink app open?");
    }
    let mut bye = Vec::new();
    Message::Bye.encode(&mut bye)?;
    link.writer.write_all(&bye)?;
    link.writer.flush()?;
    println!("link test passed");
    Ok(())
}

fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|_| "linux".into())
}

/// Run `on_signal` on Ctrl+C or SIGTERM (systemd stop).
fn ctrlc_flag(on_signal: impl Fn() + Send + 'static) -> Result<()> {
    ctrlc::set_handler(on_signal).context("installing signal handler")
}
