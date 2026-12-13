//! Tell GNOME which monitor the virtual touchscreen and pen belong to.
//!
//! Mutter maps a touchscreen or tablet to the monitor named by the `output`
//! setting for its vendor and product id. Without it, touches land on the
//! laptop's own panel. The virtual monitor's serial number changes with every
//! session, so the setting is written each time.

use std::{
    collections::HashMap,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::OwnedValue,
};

use crate::input::{PEN_PRODUCT, TOUCH_PRODUCT, VENDOR};

/// What Mutter calls every virtual monitor.
const MONITOR_VENDOR: &str = "MetaVendor";
const MONITOR_PRODUCT: &str = "Virtual remote monitor";

pub type Props = HashMap<String, OwnedValue>;
/// Connector, vendor, product, serial.
pub type MonitorId = (String, String, String, String);
pub type Mode = (String, i32, i32, f64, f64, Vec<f64>, Props);
pub type Monitor = (MonitorId, Vec<Mode>, Props);
pub type LogicalMonitor = (i32, i32, f64, u32, bool, Vec<MonitorId>, Props);
pub type State = (u32, Vec<Monitor>, Vec<LogicalMonitor>, Props);

pub fn display_config(conn: &Connection) -> zbus::Result<Proxy<'_>> {
    Proxy::new(
        conn,
        "org.gnome.Mutter.DisplayConfig",
        "/org/gnome/Mutter/DisplayConfig",
        "org.gnome.Mutter.DisplayConfig",
    )
}

/// The serial numbers of the virtual monitors that exist now.
pub fn virtual_monitors() -> Result<Vec<String>> {
    let conn = Connection::session().context("connecting to the session D-Bus")?;
    let display = display_config(&conn)?;
    let (_, monitors, _, _): State = display
        .call("GetCurrentState", &())
        .context("reading the monitor list")?;
    Ok(monitors
        .into_iter()
        .map(|(id, _, _)| id)
        .filter(|(_, vendor, product, _)| vendor == MONITOR_VENDOR && product == MONITOR_PRODUCT)
        .map(|(_, _, _, serial)| serial)
        // It goes into a settings value below.
        .filter(|serial| serial.chars().all(|c| c.is_ascii_alphanumeric()))
        .collect())
}

/// The mapping of both input devices. Dropping it restores the defaults.
pub struct Mapping {
    /// The virtual monitor's serial number.
    pub serial: String,
}

impl Mapping {
    /// Wait for the monitor that is not in `before`, and map the devices to it.
    pub fn to_new_monitor(before: &[String]) -> Result<Self> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let serial = loop {
            let new = virtual_monitors()?
                .into_iter()
                .find(|s| !before.contains(s));
            if let Some(serial) = new {
                break serial;
            }
            if Instant::now() >= deadline {
                bail!("GNOME did not add the virtual monitor");
            }
            thread::sleep(Duration::from_millis(50));
        };
        let value = format!("['{MONITOR_VENDOR}', '{MONITOR_PRODUCT}', '{serial}']");
        // Created first, so a half-done mapping is undone too.
        let mapping = Self { serial };
        for device in devices() {
            gsettings(&["set", &device, "output", &value])?;
        }
        Ok(mapping)
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // The ids are ours alone, so the default is what was there before.
        for device in devices() {
            if let Err(e) = gsettings(&["reset", &device, "output"]) {
                tracing::warn!("{e:#}");
            }
        }
    }
}

/// The `schema:path` of each device's settings.
fn devices() -> [String; 2] {
    [
        ("touchscreen", TOUCH_PRODUCT),
        ("tablet", PEN_PRODUCT),
    ]
    .map(|(kind, product)| {
        format!(
            "org.gnome.desktop.peripherals.{kind}:/org/gnome/desktop/peripherals/{kind}s/{VENDOR:04x}:{product:04x}/"
        )
    })
}

fn gsettings(args: &[&str]) -> Result<()> {
    let status = Command::new("gsettings")
        .args(args)
        .status()
        .context("running gsettings")?;
    if !status.success() {
        bail!("gsettings {} failed", args.join(" "));
    }
    Ok(())
}
