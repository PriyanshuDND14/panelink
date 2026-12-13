//! The encrypted session with the device: keys on disk, handshake, pairing,
//! and the reader and writer everything else goes through.

use std::{
    io::{ErrorKind, Read, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use nusb::{
    io::{EndpointRead, EndpointWrite},
    transfer::Bulk,
};
use panelink_channel::{Handshake, KEY_LEN, MAX_PLAINTEXT, Opener, Sealer};
use panelink_protocol::{
    HEADER_LEN, MAX_SEALED, Message, StreamDecoder, sealed_header, video_frame_prefix,
};

use crate::{aoa::Link, confirm, control::Control, store::Store};

/// How often blocking waits look at the stop flag.
const POLL: Duration = Duration::from_millis(100);
/// A device that stops reading for this long is gone.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// Encrypts and sends.
pub struct Writer {
    usb: EndpointWrite<Bulk>,
    sealer: Sealer,
    /// Reused for every record, so video costs no allocation.
    record: Box<[u8]>,
}

impl Writer {
    /// Send one message.
    pub fn send(&mut self, message: &Message) -> Result<()> {
        self.seal(&message.to_bytes()?)?;
        self.usb.submit_end();
        Ok(())
    }

    /// Send a video frame without copying it into a message.
    pub fn send_video(&mut self, pts_us: u64, keyframe: bool, data: &[u8]) -> Result<()> {
        self.seal(&video_frame_prefix(pts_us, keyframe, data.len())?)?;
        self.seal(data)?;
        // Without this, a frame that fills whole USB packets can sit in the
        // device's read until the next one arrives.
        self.usb.submit_end();
        Ok(())
    }

    /// Wait until everything has left.
    pub fn flush(&mut self) -> Result<()> {
        Ok(self.usb.flush()?)
    }

    fn seal(&mut self, plaintext: &[u8]) -> Result<()> {
        for chunk in plaintext.chunks(MAX_PLAINTEXT) {
            let n = self.sealer.seal(chunk, &mut self.record[HEADER_LEN..])?;
            self.record[..HEADER_LEN].copy_from_slice(&sealed_header(n)?);
            self.usb
                .write_all(&self.record[..HEADER_LEN + n])
                .context("writing to the device")?;
        }
        Ok(())
    }
}

/// Receives and decrypts.
pub struct Reader {
    usb: EndpointRead<Bulk>,
    /// Frames as they arrive on the wire.
    outer: StreamDecoder,
    /// Frames inside the decrypted records.
    inner: StreamDecoder,
    opener: Opener,
    plain: Box<[u8]>,
}

impl Reader {
    /// The next message already received, if any. Anything unencrypted or
    /// forged is an error.
    pub fn next_message(&mut self) -> Result<Option<Message>> {
        loop {
            if let Some(message) = self
                .inner
                .next_message()
                .context("the device sent an invalid message")?
            {
                return Ok(Some(message));
            }
            match self
                .outer
                .next_message()
                .context("the device sent an invalid message")?
            {
                Some(Message::Sealed(record)) => {
                    let n = self.opener.open(&record, &mut self.plain)?;
                    self.inner.push(&self.plain[..n]);
                }
                Some(other) => bail!("the device sent {other:?} unencrypted"),
                None => return Ok(None),
            }
        }
    }

    /// Feed the decoder with whatever arrives within the read timeout.
    pub fn receive(&mut self) -> Result<()> {
        receive(&mut self.usb, &mut self.outer)
    }

    /// Wait for the next message.
    pub fn wait(&mut self, deadline: Instant, quit: &AtomicBool) -> Result<Message> {
        while !quit.load(Ordering::Relaxed) {
            if let Some(message) = self.next_message()? {
                return Ok(message);
            }
            if Instant::now() >= deadline {
                bail!("no reply from the device");
            }
            self.receive()?;
        }
        bail!("interrupted")
    }
}

fn receive(usb: &mut EndpointRead<Bulk>, decoder: &mut StreamDecoder) -> Result<()> {
    let mut buf = [0; 16 * 1024];
    match usb.read(&mut buf) {
        Ok(0) => bail!("the device closed the link"),
        Ok(n) => decoder.push(&buf[..n]),
        Err(e) if e.kind() == ErrorKind::TimedOut => {}
        Err(e) => return Err(e).context("reading from the device"),
    }
    Ok(())
}

fn send_clear(usb: &mut EndpointWrite<Bulk>, message: &Message) -> Result<()> {
    usb.write_all(&message.to_bytes()?)?;
    usb.submit_end();
    Ok(())
}

/// Run the handshake and, for an unknown device, pairing: the user confirms the
/// code here and on the device. Returns only when both ends trust each other:
/// nothing else may be sent or acted on before. Also returns the device's key.
pub fn establish(
    link: Link,
    timeout: Duration,
    control: &Control,
    quit: &AtomicBool,
) -> Result<(Reader, Writer, [u8; KEY_LEN])> {
    let store = Store::open_default()?;
    let (mut usb_in, mut usb_out) = (link.reader, link.writer);
    usb_in.set_read_timeout(POLL);
    usb_out.set_write_timeout(WRITE_TIMEOUT);

    // Not flushed: these stay queued until the user has allowed the app to read.
    send_clear(
        &mut usb_out,
        &Message::Hello {
            name: crate::hostname(),
        },
    )?;
    let (mut handshake, first) = Handshake::initiate(&store.keys)?;
    send_clear(&mut usb_out, &Message::Handshake(first))?;

    let mut outer = StreamDecoder::new();
    let deadline = Instant::now() + timeout;
    let reply = 'reply: loop {
        while let Some(message) = outer
            .next_message()
            .context("the device sent an invalid message")?
        {
            match message {
                Message::Handshake(reply) => break 'reply reply,
                // Left over from an earlier session.
                other => tracing::debug!(?other, "ignoring message"),
            }
        }
        if quit.load(Ordering::Relaxed) {
            bail!("interrupted");
        }
        if Instant::now() >= deadline {
            bail!("no reply from the device; is the Panelink app open? Replug the cable and retry");
        }
        receive(&mut usb_in, &mut outer)?;
    };
    let third = handshake
        .read(&reply)?
        .context("the handshake ended early")?;
    send_clear(&mut usb_out, &Message::Handshake(third))?;
    let session = handshake.finish()?;

    let mut writer = Writer {
        usb: usb_out,
        sealer: session.sealer,
        record: vec![0; HEADER_LEN + MAX_SEALED].into_boxed_slice(),
    };
    let mut reader = Reader {
        usb: usb_in,
        outer,
        inner: StreamDecoder::new(),
        opener: session.opener,
        plain: vec![0; MAX_SEALED].into_boxed_slice(),
    };

    let known = store.knows(&session.peer)?;
    writer.send(&Message::Pairing { trusted: known })?;
    let theirs = match reader.wait(Instant::now() + timeout, quit)? {
        Message::Pairing { trusted } => trusted,
        other => bail!("expected the device's pairing state, got {other:?}"),
    };
    if !(known && theirs) {
        let code = format!("{:03} {:03}", session.code / 1000, session.code % 1000);
        control.update(|status| {
            status.state = "pairing";
            status.code.clone_from(&code);
        });
        let mut device_confirmed = theirs;
        let accepted = confirm::codes_match(&code, control, quit, || {
            reader.receive()?;
            while let Some(message) = reader.next_message()? {
                match message {
                    Message::Pairing { trusted: true } => device_confirmed = true,
                    Message::Bye => bail!("pairing was cancelled on the device"),
                    other => bail!("unexpected message while pairing: {other:?}"),
                }
            }
            Ok(())
        })?;
        if !accepted {
            say_bye(&mut writer);
            bail!("pairing was not confirmed; nothing was shared with the device");
        }
        writer.send(&Message::Pairing { trusted: true })?;
        if !device_confirmed {
            tracing::info!("waiting for \"Codes match\" on the device");
            let answer = reader.wait(Instant::now() + confirm::TIMEOUT, quit);
            if !matches!(answer, Ok(Message::Pairing { trusted: true })) {
                // So the device takes down its code and button.
                say_bye(&mut writer);
            }
            match answer.context("pairing was not confirmed on the device")? {
                Message::Pairing { trusted: true } => {}
                Message::Bye => bail!("pairing was cancelled on the device"),
                other => bail!("expected the device's confirmation, got {other:?}"),
            }
        }
        // Its name follows in the device's Hello.
        store.remember(&session.peer, "Android device")?;
        control.update(|status| status.code.clear());
        tracing::info!("paired with the device");
    }
    Ok((reader, writer, session.peer))
}

/// Best effort: the refusal is what matters, not whether the device hears it.
fn say_bye(writer: &mut Writer) {
    let _ = writer.send(&Message::Bye).and_then(|()| writer.flush());
}
