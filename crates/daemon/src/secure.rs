//! The encrypted session with the device: keys on disk, handshake, pairing,
//! and the reader and writer everything else goes through.

use std::{
    fs,
    io::{ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use nusb::{
    io::{EndpointRead, EndpointWrite},
    transfer::Bulk,
};
use panelink_channel::{
    Handshake, KEY_LEN, KEYPAIR_LEN, MAX_PLAINTEXT, Opener, Sealer, generate_keypair,
};
use panelink_protocol::{
    HEADER_LEN, MAX_SEALED, Message, StreamDecoder, sealed_header, video_frame_prefix,
};

use crate::{aoa::Link, confirm};

/// How often blocking waits look at the stop flag.
const POLL: Duration = Duration::from_millis(100);
/// A device that stops reading for this long is gone.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// Our key pair and the devices we have paired with, in
/// `$XDG_DATA_HOME/panelink`, readable only by the user.
struct Store {
    keys: [u8; KEYPAIR_LEN],
    peers: PathBuf,
}

impl Store {
    fn open(dir: &Path) -> Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join("key");
        let keys = match fs::read(&path) {
            Ok(bytes) => bytes.try_into().ok().with_context(|| {
                format!(
                    "{} is damaged; delete it and pair the device again",
                    path.display()
                )
            })?,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let keys = generate_keypair()?;
                write_private(&path, &keys)?;
                keys
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Ok(Self {
            keys,
            peers: dir.join("peers"),
        })
    }

    /// The paired devices' public keys, one after the other.
    fn read_peers(&self) -> Result<Vec<u8>> {
        match fs::read(&self.peers) {
            Ok(bytes) => Ok(bytes),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.peers.display())),
        }
    }

    fn knows(&self, peer: &[u8; KEY_LEN]) -> Result<bool> {
        Ok(self.read_peers()?.as_chunks::<KEY_LEN>().0.contains(peer))
    }

    fn remember(&self, peer: &[u8; KEY_LEN]) -> Result<()> {
        if self.knows(peer)? {
            return Ok(());
        }
        let mut all = self.read_peers()?;
        all.truncate(all.len() / KEY_LEN * KEY_LEN);
        all.extend_from_slice(peer);
        write_private(&self.peers, &all)
    }
}

/// Replace a file atomically, mode 0600.
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let write = || {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    };
    write().with_context(|| format!("writing {}", path.display()))
}

fn data_dir() -> Result<PathBuf> {
    let absolute = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    Ok(absolute("XDG_DATA_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local/share")))
        .context("neither XDG_DATA_HOME nor HOME is set")?
        .join("panelink"))
}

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
/// code here and on the device. Returns only when both ends trust each other: nothing else may be sent or acted on before.
pub fn establish(link: Link, timeout: Duration, quit: &AtomicBool) -> Result<(Reader, Writer)> {
    let store = Store::open(&data_dir()?)?;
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
        if !confirm::codes_match(session.code, quit)? {
            say_bye(&mut writer);
            bail!("pairing was not confirmed; nothing was shared with the device");
        }
        writer.send(&Message::Pairing { trusted: true })?;
        if !theirs {
            tracing::info!("waiting for \"Codes match\" on the device");
            let answer = reader.wait(Instant::now() + confirm::TIMEOUT, quit);
            if !matches!(answer, Ok(Message::Pairing { trusted: true })) {
                // So the device takes down its code and button.
                say_bye(&mut writer);
            }
            match answer.context("pairing was not confirmed on the device")? {
                Message::Pairing { trusted: true } => {}
                other => bail!("expected the device's confirmation, got {other:?}"),
            }
        }
        store.remember(&session.peer)?;
        tracing::info!("paired with the device");
    }
    Ok((reader, writer))
}

/// Best effort: the refusal is what matters, not whether the device hears it.
fn say_bye(writer: &mut Writer) {
    let _ = writer.send(&Message::Bye).and_then(|()| writer.flush());
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn keys_and_peers_persist_and_are_private() {
        let dir = std::env::temp_dir().join(format!("panelink-test-{}", std::process::id()));
        let store = Store::open(&dir).unwrap();
        assert!(!store.knows(&[1; KEY_LEN]).unwrap());
        store.remember(&[1; KEY_LEN]).unwrap();
        store.remember(&[2; KEY_LEN]).unwrap();
        store.remember(&[1; KEY_LEN]).unwrap();

        let again = Store::open(&dir).unwrap();
        assert_eq!(again.keys, store.keys);
        assert!(again.knows(&[1; KEY_LEN]).unwrap() && again.knows(&[2; KEY_LEN]).unwrap());
        assert_eq!(fs::read(&again.peers).unwrap().len(), 2 * KEY_LEN);
        for (path, mode) in [
            (dir.clone(), 0o700),
            (dir.join("key"), 0o600),
            (dir.join("peers"), 0o600),
        ] {
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                mode
            );
        }
        fs::write(dir.join("key"), b"short").unwrap();
        assert!(Store::open(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
