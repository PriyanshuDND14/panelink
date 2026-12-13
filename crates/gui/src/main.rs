//! `panelink`: the desktop app. It shows what `panelinkd` is doing, answers
//! pairing and changes settings; all the work happens in the daemon, which keeps
//! running when this window is closed.

mod daemon;
mod settings;

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use adw::prelude::*;
use gtk::glib;

use daemon::{Daemon, Status};

/// The daemon looks for this name to know that the app will ask about pairing.
const APP_ID: &str = "dev.panelink.Panelink";

struct Ui {
    daemon: Daemon,
    window: adw::ApplicationWindow,
    status: adw::ActionRow,
    pairing: adw::PreferencesGroup,
    code: adw::ActionRow,
    accept: gtk::Button,
    reject: gtk::Button,
    devices: adw::PreferencesGroup,
    device_rows: RefCell<Vec<adw::ActionRow>>,
    listed: RefCell<Vec<(String, String)>>,
    settings: settings::Panel,
    /// The code on screen, and whether it has been answered here.
    showing: RefCell<String>,
    answered: Cell<bool>,
}

fn main() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(|app| match app.active_window() {
        Some(window) => window.present(),
        None => {
            if let Err(e) = build(app) {
                eprintln!("panelink: {e:#}");
            }
        }
    });
    app.run()
}

fn button(label: &str, style: Option<&str>) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    button.set_valign(gtk::Align::Center);
    if let Some(style) = style {
        button.add_css_class(style);
    }
    button
}

fn build(app: &adw::Application) -> anyhow::Result<()> {
    let daemon = Daemon::connect()?;

    let page = adw::PreferencesPage::new();
    let status_group = adw::PreferencesGroup::new();
    let status = adw::ActionRow::new();
    status_group.add(&status);
    page.add(&status_group);

    let pairing = adw::PreferencesGroup::new();
    pairing.set_title("Pairing");
    let code = adw::ActionRow::new();
    let accept = button("Accept", Some("suggested-action"));
    let reject = button("Reject", Some("destructive-action"));
    code.add_suffix(&reject);
    code.add_suffix(&accept);
    pairing.add(&code);
    pairing.set_visible(false);
    page.add(&pairing);

    let devices = adw::PreferencesGroup::new();
    devices.set_title("Paired devices");
    page.add(&devices);

    let settings = settings::Panel::new();
    page.add(&settings.group);

    let service = adw::PreferencesGroup::new();
    let autostart = adw::ActionRow::new();
    autostart.set_title("Start when the tablet is plugged in");
    autostart.set_subtitle("Runs Panelink in the background from the moment you log in");
    let switch = gtk::Switch::new();
    switch.set_valign(gtk::Align::Center);
    autostart.add_suffix(&switch);
    autostart.set_activatable_widget(Some(&switch));
    service.add(&autostart);
    page.add(&service);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&adw::HeaderBar::new());
    page.set_vexpand(true);
    content.append(&page);
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Panelink")
        .default_width(560)
        .default_height(800)
        .content(&content)
        .build();

    // Without the service nothing happens when the tablet is plugged in.
    if daemon.status().is_err()
        && let Err(e) = daemon.start()
    {
        eprintln!("panelink: starting the service: {e}");
    }
    switch.set_active(daemon.enabled().unwrap_or(false));

    let ui = Rc::new(Ui {
        daemon,
        window,
        status,
        pairing,
        code,
        accept,
        reject,
        devices,
        device_rows: RefCell::default(),
        listed: RefCell::default(),
        settings,
        showing: RefCell::default(),
        answered: Cell::new(false),
    });

    switch.connect_active_notify({
        let ui = ui.clone();
        move |switch| {
            if let Err(e) = ui.daemon.set_enabled(switch.is_active()) {
                ui.status
                    .set_subtitle(&format!("Could not change that: {e}"));
            }
        }
    });
    for (button, accept) in [(&ui.accept, true), (&ui.reject, false)] {
        let ui = ui.clone();
        button.connect_clicked(move |_| ui.answer(accept));
    }
    ui.settings.apply.connect_clicked({
        let ui = ui.clone();
        move |_| match ui.daemon.set_settings(ui.settings.chosen()) {
            Ok(()) => ui.settings.apply.set_sensitive(false),
            Err(e) => ui.status.set_subtitle(&format!("Could not save: {e}")),
        }
    });

    ui.refresh();
    ui.window.present();
    glib::timeout_add_local(Duration::from_millis(500), move || {
        ui.refresh();
        glib::ControlFlow::Continue
    });
    Ok(())
}

/// The status row's title and subtitle.
fn describe(status: &Status) -> (&'static str, String) {
    let (state, device, width, height, fps, encoder, _, error) = status;
    match state.as_str() {
        "connecting" => (
            "Device found",
            "Open Panelink on the tablet if asked".into(),
        ),
        "pairing" => ("Pairing", "Compare the code with the tablet".into()),
        "locked" => ("Paused", "Resumes when you unlock".into()),
        "connected" => (
            "Connected",
            format!("{device} · {width} × {height} at {fps} Hz · {encoder}"),
        ),
        _ if error.is_empty() => ("No device", "Connect your tablet with a USB cable".into()),
        _ => ("No device", format!("{error}. Replug the cable to retry")),
    }
}

impl Ui {
    fn refresh(&self) {
        let Ok(status) = self.daemon.status() else {
            self.status.set_title("Background service not running");
            self.status
                .set_subtitle("Close and reopen Panelink, or log in again after installing");
            self.pairing.set_visible(false);
            return;
        };
        let (title, subtitle) = describe(&status);
        self.status.set_title(title);
        // Errors can contain characters that Pango reads as markup.
        self.status
            .set_subtitle(&glib::markup_escape_text(&subtitle));
        self.show_code(&status.6);
        self.list_devices();
        self.settings.load(&self.daemon);
    }

    fn show_code(&self, code: &str) {
        self.pairing.set_visible(!code.is_empty());
        if *self.showing.borrow() == code {
            return;
        }
        *self.showing.borrow_mut() = code.to_owned();
        if code.is_empty() {
            return;
        }
        self.answered.set(false);
        self.code.set_title(&format!("Code {code}"));
        self.code
            .set_subtitle("Accept only if the tablet shows the same code");
        self.accept.set_visible(true);
        self.reject.set_visible(true);
        self.window.present();
    }

    fn answer(&self, accept: bool) {
        if self.answered.replace(true) {
            return;
        }
        let code = self.showing.borrow().clone();
        match self.daemon.answer(&code, accept) {
            Ok(()) => {
                self.accept.set_visible(false);
                self.reject.set_visible(false);
                self.code.set_subtitle(if accept {
                    "Now press Codes match on the tablet"
                } else {
                    "Rejected"
                });
            }
            Err(e) => {
                self.answered.set(false);
                self.code.set_subtitle(&format!("Could not answer: {e}"));
            }
        }
    }

    fn list_devices(&self) {
        let Ok(devices) = self.daemon.devices() else {
            return;
        };
        if *self.listed.borrow() == devices && !self.device_rows.borrow().is_empty() {
            return;
        }
        for row in self.device_rows.borrow_mut().drain(..) {
            self.devices.remove(&row);
        }
        for (key, name) in &devices {
            let row = adw::ActionRow::new();
            row.set_title(&glib::markup_escape_text(name));
            let forget = button("Forget", None);
            let (daemon, key) = (self.daemon.clone(), key.clone());
            forget.connect_clicked(move |button| {
                if daemon.forget(&key).is_ok() {
                    button.set_sensitive(false);
                }
            });
            row.add_suffix(&forget);
            self.add_device_row(row);
        }
        if devices.is_empty() {
            let row = adw::ActionRow::new();
            row.set_title("None yet");
            self.add_device_row(row);
        }
        *self.listed.borrow_mut() = devices;
    }

    fn add_device_row(&self, row: adw::ActionRow) {
        self.devices.add(&row);
        self.device_rows.borrow_mut().push(row);
    }
}
