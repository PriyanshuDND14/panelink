//! The daemon's state, and the `dev.panelink.Daemon` session D-Bus interface
//! the desktop app uses to see it and to answer pairing.

use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result};
use zbus::{blocking::connection, fdo, interface};

use crate::store::{Peer, Settings, Store};

pub const NAME: &str = "dev.panelink.Daemon";
pub const PATH: &str = "/dev/panelink/Daemon";

/// What the daemon is doing.
#[derive(Debug, Clone, Default)]
pub struct Status {
    /// "idle", "connecting", "pairing", "connected" or "locked".
    pub state: &'static str,
    pub device: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub encoder: String,
    /// The six digits to compare, while pairing.
    pub code: String,
    /// Why the last session ended, if it failed.
    pub error: String,
}

/// Shared between the streaming threads and the D-Bus interface.
#[derive(Default)]
pub struct Control {
    status: Mutex<Status>,
    /// The user's answer to the pairing code it names.
    answer: Mutex<Option<(String, bool)>>,
    end_session: AtomicBool,
    reconnect: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Every value is replaced whole, so a panic cannot leave one half written.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Control {
    pub fn status(&self) -> Status {
        let mut status = lock(&self.status).clone();
        if status.state.is_empty() {
            status.state = "idle";
        }
        status
    }

    pub fn update(&self, change: impl FnOnce(&mut Status)) {
        change(&mut lock(&self.status));
    }

    /// The answer to `code`, if the user has given one.
    pub fn take_answer(&self, code: &str) -> Option<bool> {
        lock(&self.answer)
            .take_if(|(for_code, _)| for_code == code)
            .map(|(_, accept)| accept)
    }

    /// Ask the running session to end; with `reconnect`, to start again.
    pub fn end_session(&self, reconnect: bool) {
        self.reconnect.store(reconnect, Ordering::Relaxed);
        self.end_session.store(true, Ordering::Relaxed);
    }

    pub fn session_should_end(&self) -> bool {
        self.end_session.load(Ordering::Relaxed)
    }

    /// Clear a finished session. True if it should be started again.
    pub fn session_ended(&self, error: String) -> bool {
        self.update(|status| {
            *status = Status {
                error,
                ..Status::default()
            }
        });
        self.end_session.store(false, Ordering::Relaxed);
        self.reconnect.swap(false, Ordering::Relaxed)
    }
}

struct Interface(Arc<Control>);

fn failed(e: anyhow::Error) -> fdo::Error {
    fdo::Error::Failed(format!("{e:#}"))
}

/// Settings as they cross D-Bus: width, height, fps, encoder, kbit/s, position.
type Wire = (u32, u32, u32, String, u32, String);

#[interface(name = "dev.panelink.Daemon")]
impl Interface {
    /// State, device, width, height, fps, encoder, pairing code, last error.
    fn get_status(&self) -> (String, String, u32, u32, u32, String, String, String) {
        let s = self.0.status();
        (
            s.state.into(),
            s.device,
            s.width,
            s.height,
            s.fps,
            s.encoder,
            s.code,
            s.error,
        )
    }

    /// Accept or reject the pairing that shows `code`. The device's user still
    /// has to accept it too.
    fn answer(&self, code: String, accept: bool) {
        *lock(&self.0.answer) = Some((code, accept));
    }

    fn get_devices(&self) -> fdo::Result<Vec<Peer>> {
        Store::open_default()
            .and_then(|s| s.peers())
            .map_err(failed)
    }

    fn forget(&self, key: String) -> fdo::Result<()> {
        Store::open_default()
            .and_then(|s| s.forget(&key))
            .map_err(failed)?;
        // It may be the one connected.
        self.0.end_session(false);
        Ok(())
    }

    fn get_settings(&self) -> fdo::Result<Wire> {
        let s = Store::open_default()
            .and_then(|s| s.settings())
            .map_err(failed)?;
        Ok((
            s.width,
            s.height,
            s.fps,
            s.encoder,
            s.bitrate_kbps,
            s.position,
        ))
    }

    fn set_settings(&self, settings: Wire) -> fdo::Result<()> {
        let (width, height, fps, encoder, bitrate_kbps, position) = settings;
        let settings = Settings {
            width,
            height,
            fps,
            encoder,
            bitrate_kbps,
            position,
        };
        if !settings.is_valid() {
            return Err(fdo::Error::InvalidArgs("setting out of range".into()));
        }
        Store::open_default()
            .and_then(|s| s.save_settings(&settings))
            .map_err(failed)?;
        if self.0.status().state == "connected" {
            self.0.end_session(true);
        }
        Ok(())
    }
}

/// Offer the interface. It stays until the returned connection is dropped.
pub fn serve(control: Arc<Control>) -> Result<zbus::blocking::Connection> {
    connection::Builder::session()?
        .name(NAME)?
        .serve_at(PATH, Interface(control))?
        .build()
        .context("offering the D-Bus interface; is another daemon running?")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_only_counts_for_the_code_it_names() {
        let control = Control::default();
        assert_eq!(control.status().state, "idle");
        *lock(&control.answer) = Some(("111 222".into(), true));
        assert_eq!(control.take_answer("333 444"), None);
        assert_eq!(control.take_answer("111 222"), Some(true));
        assert_eq!(control.take_answer("111 222"), None);
        control.end_session(true);
        assert!(control.session_should_end());
        assert!(control.session_ended("x".into()));
        assert!(!control.session_should_end());
        assert_eq!(control.status().error, "x");
    }
}
