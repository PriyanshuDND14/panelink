//! Android Open Accessory (AOA) handshake and bulk link.
//!
//! This is how we talk to the phone **without USB debugging**. The steps,
//! from the Android AOA specification:
//!
//! 1. Send vendor control request 51 (`GET_PROTOCOL`). An Android device
//!    answers with its AOA version (1 or 2). Anything else stalls the
//!    request, so non-Android devices are left alone.
//! 2. Send our identification strings (request 52). Android uses
//!    manufacturer + model to find the app that declared it handles us, and
//!    shows the "Allow Panelink to access this USB accessory?" prompt.
//! 3. Send request 53 (`START`). The device disconnects and comes back with
//!    Google's accessory vendor/product id and two bulk endpoints.

use std::{thread, time::Duration};

use anyhow::{Context, Result, bail};
use nusb::{
    DeviceId, DeviceInfo, MaybeFuture,
    descriptors::TransferType,
    io::{EndpointRead, EndpointWrite},
    transfer::{Bulk, ControlIn, ControlOut, ControlType, Direction, In, Out, Recipient},
};

/// Google's vendor id, used by every device in accessory mode.
pub const GOOGLE_VID: u16 = 0x18D1;
/// Accessory mode, and accessory mode with ADB also enabled.
pub const ACCESSORY_PIDS: [u16; 2] = [0x2D00, 0x2D01];

const AOA_GET_PROTOCOL: u8 = 51;
const AOA_SEND_STRING: u8 = 52;
const AOA_START: u8 = 53;

const TIMEOUT: Duration = Duration::from_secs(1);

/// Must match `android/app/src/main/res/xml/accessory_filter.xml`.
pub const MANUFACTURER: &str = "Panelink";
pub const MODEL: &str = "Panelink Display";
const DESCRIPTION: &str = "Use this device as a second monitor for Linux";
const VERSION: &str = "1";
/// Shown by Android when the app is not installed. TODO: point at the real project page.
const URI: &str = "https://github.com/panelink/panelink";
const SERIAL: &str = "panelink-0001";

/// USB device classes that are never phones; skipped without probing so we
/// don't send vendor requests to keyboards, hubs, webcams, and so on.
fn obviously_not_a_phone(info: &DeviceInfo) -> bool {
    matches!(info.class(), 0x03 | 0x07 | 0x08 | 0x09 | 0x0E | 0xE0)
}

pub fn is_accessory(info: &DeviceInfo) -> bool {
    info.vendor_id() == GOOGLE_VID && ACCESSORY_PIDS.contains(&info.product_id())
}

/// Ask a device for its AOA protocol version. `Ok(None)` means "not Android".
pub fn probe(info: &DeviceInfo) -> Result<Option<u16>> {
    if obviously_not_a_phone(info) || is_accessory(info) {
        return Ok(None);
    }
    let dev = info
        .open()
        .wait()
        .context("opening USB device (check the udev rule)")?;
    let reply = dev
        .control_in(
            ControlIn {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request: AOA_GET_PROTOCOL,
                value: 0,
                index: 0,
                length: 2,
            },
            TIMEOUT,
        )
        .wait();
    match reply {
        Ok(v) if v.len() == 2 => {
            let version = u16::from_le_bytes([v[0], v[1]]);
            Ok((version >= 1).then_some(version))
        }
        _ => Ok(None),
    }
}

/// Send identification strings and switch the device into accessory mode.
pub fn start_accessory_mode(info: &DeviceInfo) -> Result<()> {
    let dev = info.open().wait()?;
    let strings = [MANUFACTURER, MODEL, DESCRIPTION, VERSION, URI, SERIAL];
    for (index, s) in strings.iter().enumerate() {
        let mut data = s.as_bytes().to_vec();
        data.push(0); // AOA strings are NUL-terminated
        dev.control_out(
            ControlOut {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request: AOA_SEND_STRING,
                value: 0,
                index: index as u16,
                data: &data,
            },
            TIMEOUT,
        )
        .wait()
        .with_context(|| format!("sending AOA string {index}"))?;
    }
    dev.control_out(
        ControlOut {
            control_type: ControlType::Vendor,
            recipient: Recipient::Device,
            request: AOA_START,
            value: 0,
            index: 0,
            data: &[],
        },
        TIMEOUT,
    )
    .wait()
    .context("sending AOA start")?;
    Ok(())
}

/// Wait for a device to re-enumerate in accessory mode.
pub fn wait_for_accessory(timeout: Duration) -> Result<DeviceInfo> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(d) = nusb::list_devices().wait()?.find(is_accessory) {
            return Ok(d);
        }
        if std::time::Instant::now() >= deadline {
            bail!(
                "device did not come back in accessory mode (was the prompt on the phone declined?)"
            );
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// An open accessory link: a reader and writer over the two bulk endpoints.
pub struct Link {
    /// The device in accessory mode, which is a new one after a switch.
    pub device: DeviceId,
    pub reader: EndpointRead<Bulk>,
    pub writer: EndpointWrite<Bulk>,
}

/// udev grants the user access a moment after a device appears.
const UDEV_GRACE: Duration = Duration::from_secs(2);

pub fn open_link(info: &DeviceInfo) -> Result<Link> {
    let deadline = std::time::Instant::now() + UDEV_GRACE;
    loop {
        match claim(info) {
            Err(_) if std::time::Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

fn claim(info: &DeviceInfo) -> Result<Link> {
    let dev = info.open().wait()?;
    let iface = dev
        .claim_interface(0)
        .wait()
        .context("claiming accessory interface")?;
    let desc = iface
        .descriptor()
        .context("accessory interface has no descriptor")?;
    let mut ep_in = None;
    let mut ep_out = None;
    for ep in desc.endpoints() {
        if ep.transfer_type() != TransferType::Bulk {
            continue;
        }
        match ep.direction() {
            Direction::In => ep_in = Some(ep.address()),
            Direction::Out => ep_out = Some(ep.address()),
        }
    }
    let (Some(ep_in), Some(ep_out)) = (ep_in, ep_out) else {
        bail!("accessory interface is missing bulk endpoints");
    };
    // 256 KiB buffers keep several video frames in flight at USB 2 speeds.
    let reader = iface.endpoint::<Bulk, In>(ep_in)?.reader(256 * 1024);
    let writer = iface.endpoint::<Bulk, Out>(ep_out)?.writer(256 * 1024);
    Ok(Link {
        device: info.id(),
        reader,
        writer,
    })
}

/// Open the link to `info`, switching it to accessory mode first. `Ok(None)`
/// means it is not an Android device.
pub fn open(info: &DeviceInfo, timeout: Duration) -> Result<Option<Link>> {
    if is_accessory(info) {
        return open_link(info).map(Some);
    }
    let version = match probe(info) {
        Ok(Some(version)) => version,
        Ok(None) => return Ok(None),
        Err(e) => {
            tracing::debug!("skipping device: {e:#}");
            return Ok(None);
        }
    };
    tracing::info!(
        vid = format_args!("{:04x}", info.vendor_id()),
        pid = format_args!("{:04x}", info.product_id()),
        product = info.product_string().unwrap_or("?"),
        version,
        "found Android device, switching to accessory mode"
    );
    start_accessory_mode(info)?;
    open_link(&wait_for_accessory(timeout)?).map(Some)
}

/// Find an Android device (already in accessory mode, or switch one) and open
/// the link to it.
pub fn connect(timeout: Duration) -> Result<Link> {
    if let Some(d) = nusb::list_devices().wait()?.find(is_accessory) {
        tracing::info!("device already in accessory mode");
        return open_link(&d);
    }
    for info in nusb::list_devices().wait()? {
        if let Some(link) = open(&info, timeout)? {
            return Ok(link);
        }
    }
    bail!("no Android device found; plug it in with a data-capable USB cable and unlock it")
}
