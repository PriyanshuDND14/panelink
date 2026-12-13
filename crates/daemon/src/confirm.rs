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

use anyhow::{Context, Result, bail};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::Value,
};

/// How long the user has to answer, here and then on the device.
pub const TIMEOUT: Duration = Duration::from_secs(60);

/// True only if the user says the device shows `code`. Silence means no.
pub fn codes_match(code: u32, quit: &AtomicBool) -> Result<bool> {
    let code = format!("{:03} {:03}", code / 1000, code % 1000);
    if std::io::stdin().is_terminal() {
        ask_terminal(&code, quit)
    } else {
        ask_notification(&code, quit)
    }
}

fn wait(answer: &mpsc::Receiver<bool>, quit: &AtomicBool) -> Result<bool> {
    let deadline = Instant::now() + TIMEOUT;
    while !quit.load(Ordering::Relaxed) && Instant::now() < deadline {
        match answer.recv_timeout(Duration::from_millis(100)) {
            Ok(yes) => return Ok(yes),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("could not read the answer"),
        }
    }
    Ok(false)
}

fn ask_terminal(code: &str, quit: &AtomicBool) -> Result<bool> {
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
    wait(&answer, quit)
}

fn ask_notification(code: &str, quit: &AtomicBool) -> Result<bool> {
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
    let yes = wait(&answer, quit);
    // It may already be gone.
    let _: zbus::Result<()> = notifications.call("CloseNotification", &(id,));
    yes
}
