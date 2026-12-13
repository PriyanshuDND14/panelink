//! Whether the computer is locked. GNOME Shell closes every screencast on the
//! lock screen, so there can be no virtual monitor while it is up.

use anyhow::Result;
use zbus::blocking::{Connection, Proxy};

pub struct Lock(Proxy<'static>);

impl Lock {
    pub fn connect() -> Result<Self> {
        Ok(Self(Proxy::new(
            &Connection::session()?,
            "org.gnome.ScreenSaver",
            "/org/gnome/ScreenSaver",
            "org.gnome.ScreenSaver",
        )?))
    }

    /// False on a desktop without this service, which then streams as usual.
    pub fn is_locked(&self) -> bool {
        self.0.call("GetActive", &()).unwrap_or_else(|e| {
            tracing::debug!("asking whether the screen is locked: {e}");
            false
        })
    }
}
