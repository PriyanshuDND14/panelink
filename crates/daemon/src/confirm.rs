//! Ask the user whether the pairing code on the device matches ours: on the
//! terminal when there is one, otherwise with a desktop notification.

use std::{
    collections::HashMap,
    io::{IsTerminal, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::Value,
};

use crate::control::Control;

/// How long the user has to answer, here and then on the device.
pub const TIMEOUT: Duration = Duration::from_secs(60);

/// The bus name of the desktop app, which asks the question itself.
const APP: &str = "dev.panelink.Panelink";

/// True only if the user says the device shows `code`; silence means no. The
/// desktop app answers through `control`. Without it, ask on the terminal when
/// there is one, otherwise with a notification. `check_device` is called while
/// waiting, takes about 100 ms, and fails if the device gives up.
pub fn codes_match(
    code: &str,
    control: &Control,
    quit: &AtomicBool,
    mut check_device: impl FnMut() -> Result<()>,
) -> Result<bool> {
    let mut notification = None;
    let answer = if app_is_open()? {
        None
    } else if std::io::stdin().is_terminal() {
        Some(ask_terminal(code)?)
    } else {
        let (answer, shown) = ask_notification(code)?;
        notification = Some(shown);
        Some(answer)
    };

    let deadline = Instant::now() + TIMEOUT;
    let result = loop {
        if quit.load(Ordering::Relaxed) || Instant::now() >= deadline {
            break Ok(false);
        }
        if let Some(yes) = control.take_answer(code) {
            break Ok(yes);
        }
        match answer.as_ref().map(mpsc::Receiver::try_recv) {
            Some(Ok(yes)) => break Ok(yes),
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                break Err(anyhow!("could not read the answer"));
            }
            Some(Err(mpsc::TryRecvError::Empty)) | None => {}
        }
        if let Err(e) = check_device() {
            break Err(e);
        }
    };
    if let Some((notifications, id)) = notification {
        // It may already be gone.
        let _: zbus::Result<()> = notifications.call("CloseNotification", &(id,));
    }
    result
}

fn app_is_open() -> Result<bool> {
    let bus = zbus::blocking::fdo::DBusProxy::new(&Connection::session()?)?;
    Ok(bus.name_has_owner(APP.try_into()?)?)
}

fn ask_terminal(code: &str) -> Result<mpsc::Receiver<bool>> {
    print!(
        "\nPairing with a new device.\nDoes the device show the code {code}? Type y here and press Codes match there: "
    );
    std::io::stdout().flush()?;
    let (sender, answer) = mpsc::channel();
    // Reading stdin cannot be interrupted, so it gets its own thread.
    thread::spawn(move || {
        let mut line = String::new();
        let yes = std::io::stdin().read_line(&mut line).is_ok()
            && matches!(line.trim(), "y" | "Y" | "yes");
        let _ = sender.send(yes);
    });
    Ok(answer)
}

/// The answer, and what is needed to take the notification down again.
fn ask_notification(code: &str) -> Result<(mpsc::Receiver<bool>, (Proxy<'static>, u32))> {
    let conn = Connection::session()?;
    let notifications = Proxy::new(
        &conn,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )?;
    let signals = notifications.receive_all_signals()?;
    let body = format!(
        "Pair only if the device shows {code}, then press Codes match there too. \
         Otherwise, or if you did not just plug a device in, choose Reject."
    );
    let id: u32 = notifications
        .call(
            "Notify",
            &(
                "Panelink",
                0u32,
                "video-display",
                format!("Pair a new device? Code {code}"),
                body,
                vec!["confirm", "Codes match", "reject", "Reject"],
                // Critical: stays on screen until answered.
                HashMap::from([("urgency", Value::U8(2))]),
                0i32,
            ),
        )
        .context(
            "showing the pairing notification; run `panelinkd stream` in a terminal instead",
        )?;
    tracing::info!("confirm the pairing code {code} in the desktop notification");

    let (sender, answer) = mpsc::channel();
    thread::spawn(move || {
        for signal in signals {
            let body = signal.body();
            let header = signal.header();
            let yes = match header.member().map(|m| m.as_str()) {
                Some("ActionInvoked") => match body.deserialize::<(u32, String)>() {
                    Ok((n, action)) if n == id => action == "confirm",
                    _ => continue,
                },
                Some("NotificationClosed") => match body.deserialize::<(u32, u32)>() {
                    Ok((n, _)) if n == id => false,
                    _ => continue,
                },
                _ => continue,
            };
            let _ = sender.send(yes);
            break;
        }
    });
    Ok((answer, (notifications, id)))
}
