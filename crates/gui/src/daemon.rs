//! The two services the app talks to: `panelinkd` over its D-Bus interface, and
//! the user's systemd for starting it.

use anyhow::Result;
use zbus::blocking::{Connection, Proxy};

const UNIT: &str = "panelinkd.service";

/// State, device, width, height, fps, encoder, pairing code, last error.
pub type Status = (String, String, u32, u32, u32, String, String, String);
/// Width, height, fps, encoder, kbit/s, position.
pub type Settings = (u32, u32, u32, String, u32, String);

#[derive(Clone)]
pub struct Daemon {
    panelink: Proxy<'static>,
    systemd: Proxy<'static>,
}

impl Daemon {
    pub fn connect() -> Result<Self> {
        let conn = Connection::session()?;
        Ok(Self {
            panelink: Proxy::new(
                &conn,
                "dev.panelink.Daemon",
                "/dev/panelink/Daemon",
                "dev.panelink.Daemon",
            )?,
            systemd: Proxy::new(
                &conn,
                "org.freedesktop.systemd1",
                "/org/freedesktop/systemd1",
                "org.freedesktop.systemd1.Manager",
            )?,
        })
    }

    pub fn status(&self) -> zbus::Result<Status> {
        self.panelink.call("GetStatus", &())
    }

    pub fn answer(&self, code: &str, accept: bool) -> zbus::Result<()> {
        self.panelink.call("Answer", &(code, accept))
    }

    /// Paired devices as (key, name).
    pub fn devices(&self) -> zbus::Result<Vec<(String, String)>> {
        self.panelink.call("GetDevices", &())
    }

    pub fn forget(&self, key: &str) -> zbus::Result<()> {
        self.panelink.call("Forget", &(key,))
    }

    pub fn settings(&self) -> zbus::Result<Settings> {
        self.panelink.call("GetSettings", &())
    }

    pub fn set_settings(&self, settings: Settings) -> zbus::Result<()> {
        self.panelink.call("SetSettings", &(settings,))
    }

    /// Start the service now, after systemd has seen a fresh install's unit.
    pub fn start(&self) -> zbus::Result<()> {
        self.systemd.call::<_, _, ()>("Reload", &())?;
        self.systemd
            .call::<_, _, zbus::zvariant::OwnedObjectPath>("StartUnit", &(UNIT, "replace"))
            .map(|_| ())
    }

    /// Whether the service starts at login.
    pub fn enabled(&self) -> zbus::Result<bool> {
        let state: String = self.systemd.call("GetUnitFileState", &(UNIT,))?;
        Ok(state == "enabled")
    }

    pub fn set_enabled(&self, on: bool) -> zbus::Result<()> {
        // The flags are "only until reboot" and "replace existing links".
        if on {
            self.systemd
                .call::<_, _, (bool, Vec<(String, String, String)>)>(
                    "EnableUnitFiles",
                    &([UNIT].as_slice(), false, false),
                )?;
        } else {
            self.systemd.call::<_, _, Vec<(String, String, String)>>(
                "DisableUnitFiles",
                &([UNIT].as_slice(), false),
            )?;
        }
        self.systemd.call("Reload", &())
    }
}
