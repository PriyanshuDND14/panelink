//! The settings group. Changes are sent together by the Apply button, because
//! each one reconnects the device.

use std::cell::Cell;

use adw::prelude::*;

use crate::daemon::{Daemon, Settings};

const REFRESH: [u32; 5] = [0, 30, 60, 90, 120];
const ENCODERS: [&str; 4] = ["auto", "nvenc", "vaapi", "software"];
const BITRATES: [u32; 5] = [0, 8_000, 15_000, 30_000, 60_000];
const POSITIONS: [&str; 5] = ["auto", "left", "right", "above", "below"];

pub struct Panel {
    pub group: adw::PreferencesGroup,
    pub apply: gtk::Button,
    resolution: adw::ComboRow,
    width: gtk::SpinButton,
    height: gtk::SpinButton,
    refresh: adw::ComboRow,
    encoder: adw::ComboRow,
    bitrate: adw::ComboRow,
    position: adw::ComboRow,
    loaded: Cell<bool>,
}

fn combo(title: &str, choices: &[&str]) -> adw::ComboRow {
    let row = adw::ComboRow::new();
    row.set_title(title);
    row.set_model(Some(&gtk::StringList::new(choices)));
    row
}

fn spin(min: f64, max: f64, value: f64) -> gtk::SpinButton {
    let spin = gtk::SpinButton::with_range(min, max, 2.0);
    spin.set_value(value);
    spin.set_valign(gtk::Align::Center);
    spin
}

fn index<T: PartialEq>(choices: &[T], value: &T) -> u32 {
    choices.iter().position(|c| c == value).unwrap_or(0) as u32
}

fn pick<T: Copy>(choices: &[T], row: &adw::ComboRow) -> T {
    choices[(row.selected() as usize).min(choices.len() - 1)]
}

impl Panel {
    pub fn new() -> Self {
        let group = adw::PreferencesGroup::new();
        group.set_title("Display");
        let apply = gtk::Button::with_label("Apply");
        apply.set_sensitive(false);
        group.set_header_suffix(Some(&apply));

        let resolution = combo("Resolution", &["Automatic (the tablet's)", "Custom"]);
        let width = spin(320.0, 7680.0, 1920.0);
        let height = spin(240.0, 4320.0, 1200.0);
        let size = adw::ActionRow::new();
        size.set_title("Width × height");
        size.add_suffix(&width);
        size.add_suffix(&height);
        size.set_visible(false);
        let refresh = combo(
            "Refresh rate",
            &["Automatic", "30 Hz", "60 Hz", "90 Hz", "120 Hz"],
        );
        let encoder = combo("Encoder", &["Automatic", "NVENC", "VA-API", "Software"]);
        let bitrate = combo(
            "Quality",
            &[
                "Automatic",
                "Low (8 Mbit/s)",
                "Medium (15 Mbit/s)",
                "High (30 Mbit/s)",
                "Maximum (60 Mbit/s)",
            ],
        );
        let position = combo(
            "Position",
            &[
                "Chosen by GNOME",
                "Left of this screen",
                "Right",
                "Above",
                "Below",
            ],
        );
        group.add(&resolution);
        group.add(&size);
        for row in [&refresh, &encoder, &bitrate, &position] {
            group.add(row);
        }

        resolution.connect_selected_notify({
            let size = size.clone();
            move |row| size.set_visible(row.selected() == 1)
        });
        for row in [&resolution, &refresh, &encoder, &bitrate, &position] {
            let apply = apply.clone();
            row.connect_selected_notify(move |_| apply.set_sensitive(true));
        }
        for spin in [&width, &height] {
            let apply = apply.clone();
            spin.connect_value_changed(move |_| apply.set_sensitive(true));
        }

        Self {
            group,
            apply,
            resolution,
            width,
            height,
            refresh,
            encoder,
            bitrate,
            position,
            loaded: Cell::new(false),
        }
    }

    /// Show the daemon's settings, once it answers. Later edits are the user's.
    pub fn load(&self, daemon: &Daemon) {
        if self.loaded.get() {
            return;
        }
        let Ok((width, height, fps, encoder, bitrate, position)) = daemon.settings() else {
            return;
        };
        self.resolution.set_selected(u32::from(width != 0));
        if width != 0 {
            self.width.set_value(width.into());
            self.height.set_value(height.into());
        }
        self.refresh.set_selected(index(&REFRESH, &fps));
        self.encoder
            .set_selected(index(&ENCODERS, &encoder.as_str()));
        self.bitrate.set_selected(index(&BITRATES, &bitrate));
        self.position
            .set_selected(index(&POSITIONS, &position.as_str()));
        self.apply.set_sensitive(false);
        self.loaded.set(true);
    }

    /// What the rows say now.
    pub fn chosen(&self) -> Settings {
        let custom = self.resolution.selected() == 1;
        let size = |spin: &gtk::SpinButton| if custom { spin.value() as u32 } else { 0 };
        (
            size(&self.width),
            size(&self.height),
            pick(&REFRESH, &self.refresh),
            pick(&ENCODERS, &self.encoder).into(),
            pick(&BITRATES, &self.bitrate),
            pick(&POSITIONS, &self.position).into(),
        )
    }
}
