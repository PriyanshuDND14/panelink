//! Pairing and encryption, shared by the daemon and (through JNI) the app.
//!
//! Every session is a `Noise_XX_25519_ChaChaPoly_BLAKE2s` handshake, in which
//! both ends prove they hold their static key, followed by encrypted records.
//! The computer initiates.
//!
//! Two ends that do not know each other's key show the user a 6-digit code to
//! compare. A plain hash of the handshake would not do: a man in the middle
//! could try keys until both codes matched, at about a million tries. So the
//! initiator first commits to its static key and a random value, and reveals
//! the value only after the responder has sent its own. An attacker must then
//! fix everything it chooses before it can learn the code, and gets a single
//! one in a million guess.

use std::{fmt, sync::Arc};

use blake2::{Blake2s256, Digest};
use snow::{Builder, HandshakeState, StatelessTransportState};

const PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
/// Binds the handshake to this application and protocol.
const PROLOGUE: &[u8] = b"panelink 2";
/// Commitment or random value carried by each handshake message.
const VALUE_LEN: usize = 32;
/// Length of a public or private key.
pub const KEY_LEN: usize = 32;
/// A private key followed by its public key.
pub const KEYPAIR_LEN: usize = 2 * KEY_LEN;
/// Authentication tag added to every record.
pub const TAG_LEN: usize = 16;
/// Largest plaintext that fits one Noise message.
pub const MAX_PLAINTEXT: usize = 65535 - TAG_LEN;

/// Why a handshake or record was refused. Any error ends the session.
#[derive(Debug)]
pub enum Error {
    /// Noise refused the message: forged, corrupted or out of order.
    Noise(snow::Error),
    /// The peer broke the handshake's rules.
    Handshake(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Noise(e) => write!(f, "encryption failed: {e}"),
            Error::Handshake(what) => write!(f, "handshake failed: {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<snow::Error> for Error {
    fn from(e: snow::Error) -> Self {
        Error::Noise(e)
    }
}

fn builder<'a>() -> Result<Builder<'a>, Error> {
    Ok(Builder::new(PARAMS.parse()?))
}

/// A new static key pair, private half first.
pub fn generate_keypair() -> Result<[u8; KEYPAIR_LEN], Error> {
    let pair = builder()?.generate_keypair()?;
    let mut out = [0; KEYPAIR_LEN];
    out[..KEY_LEN].copy_from_slice(&pair.private);
    out[KEY_LEN..].copy_from_slice(&pair.public);
    Ok(out)
}

fn commitment(static_key: &[u8], value: &[u8]) -> [u8; VALUE_LEN] {
    Blake2s256::new()
        .chain_update(static_key)
        .chain_update(value)
        .finalize()
        .into()
}

/// A handshake in progress.
pub struct Handshake {
    state: HandshakeState,
    /// The initiator's random value, or the commitment to it at the responder.
    value: [u8; VALUE_LEN],
    /// Messages read so far.
    read: u8,
}

impl Handshake {
    /// Start as the computer. Returns the first message to send.
    pub fn initiate(keys: &[u8; KEYPAIR_LEN]) -> Result<(Self, Vec<u8>), Error> {
        let state = builder()?
            .prologue(PROLOGUE)?
            .local_private_key(&keys[..KEY_LEN])?
            .build_initiator()?;
        // A private key is 32 bytes from the system's random generator.
        let mut value = [0; VALUE_LEN];
        value.copy_from_slice(&generate_keypair()?[..VALUE_LEN]);
        let mut this = Self {
            state,
            value,
            read: 0,
        };
        let first = this.write(&commitment(&keys[KEY_LEN..], &value))?;
        Ok((this, first))
    }

    /// Start as the device, waiting for the first message.
    pub fn respond(keys: &[u8; KEYPAIR_LEN]) -> Result<Self, Error> {
        let state = builder()?
            .prologue(PROLOGUE)?
            .local_private_key(&keys[..KEY_LEN])?
            .build_responder()?;
        Ok(Self {
            state,
            value: [0; VALUE_LEN],
            read: 0,
        })
    }

    fn write(&mut self, payload: &[u8]) -> Result<Vec<u8>, Error> {
        let mut message = vec![0; 256];
        let n = self.state.write_message(payload, &mut message)?;
        message.truncate(n);
        Ok(message)
    }

    /// Process the peer's next message and return the reply, if there is one.
    pub fn read(&mut self, message: &[u8]) -> Result<Option<Vec<u8>>, Error> {
        let mut payload = [0; 256];
        if message.len() > payload.len() {
            return Err(Error::Handshake("message too long"));
        }
        let n = self.state.read_message(message, &mut payload)?;
        // Exactly one value: anything more would be a choice an attacker could
        // make after seeing ours.
        let value: [u8; VALUE_LEN] = payload[..n]
            .try_into()
            .map_err(|_| Error::Handshake("wrong payload length"))?;
        self.read += 1;
        if self.state.is_initiator() {
            // The device's random value is in the transcript; reveal ours.
            let mine = self.value;
            return self.write(&mine).map(Some);
        }
        if self.read == 1 {
            self.value = value;
            let pair = generate_keypair()?;
            return self.write(&pair[..VALUE_LEN]).map(Some);
        }
        let peer = self
            .state
            .get_remote_static()
            .ok_or(Error::Handshake("no static key"))?;
        if commitment(peer, &value) != self.value {
            return Err(Error::Handshake("commitment does not match"));
        }
        Ok(None)
    }

    /// Whether [`Handshake::finish`] can be called.
    pub fn is_finished(&self) -> bool {
        self.state.is_handshake_finished()
    }

    /// Turn a finished handshake into a session.
    pub fn finish(self) -> Result<Session, Error> {
        let peer = self
            .state
            .get_remote_static()
            .and_then(|k| <[u8; KEY_LEN]>::try_from(k).ok())
            .ok_or(Error::Handshake("no static key"))?;
        let mut hash = [0; 8];
        hash.copy_from_slice(&self.state.get_handshake_hash()[..8]);
        let code = (u64::from_le_bytes(hash) % 1_000_000) as u32;
        let transport = Arc::new(self.state.into_stateless_transport_mode()?);
        Ok(Session {
            peer,
            code,
            sealer: Sealer {
                transport: transport.clone(),
                nonce: 0,
            },
            opener: Opener {
                transport,
                nonce: 0,
            },
        })
    }
}

/// An established session.
pub struct Session {
    /// The peer's static public key.
    pub peer: [u8; KEY_LEN],
    /// The pairing code, the same at both ends.
    pub code: u32,
    /// Encrypts what this end sends.
    pub sealer: Sealer,
    /// Decrypts what this end receives.
    pub opener: Opener,
}

/// The sending half of a session.
pub struct Sealer {
    transport: Arc<StatelessTransportState>,
    nonce: u64,
}

impl Sealer {
    /// Encrypt up to [`MAX_PLAINTEXT`] bytes into `out`, which must hold them
    /// and [`TAG_LEN`] more. Returns the record's length.
    pub fn seal(&mut self, plaintext: &[u8], out: &mut [u8]) -> Result<usize, Error> {
        let n = self.transport.write_message(self.nonce, plaintext, out)?;
        self.nonce += 1;
        Ok(n)
    }
}

/// The receiving half of a session.
pub struct Opener {
    transport: Arc<StatelessTransportState>,
    nonce: u64,
}

impl Opener {
    /// Decrypt the next record into `out`. Records must arrive in order, so a
    /// replayed, dropped or altered one is refused.
    pub fn open(&mut self, record: &[u8], out: &mut [u8]) -> Result<usize, Error> {
        let n = self.transport.read_message(self.nonce, record, out)?;
        self.nonce += 1;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handshake(a: &[u8; KEYPAIR_LEN], b: &[u8; KEYPAIR_LEN]) -> (Session, Session) {
        let (mut computer, first) = Handshake::initiate(a).unwrap();
        let mut device = Handshake::respond(b).unwrap();
        let second = device.read(&first).unwrap().unwrap();
        let third = computer.read(&second).unwrap().unwrap();
        assert!(device.read(&third).unwrap().is_none());
        assert!(computer.is_finished() && device.is_finished());
        (computer.finish().unwrap(), device.finish().unwrap())
    }

    #[test]
    fn both_ends_agree_and_learn_each_others_key() {
        let (a, b) = (generate_keypair().unwrap(), generate_keypair().unwrap());
        let (computer, device) = handshake(&a, &b);
        assert_eq!(computer.peer, b[KEY_LEN..]);
        assert_eq!(device.peer, a[KEY_LEN..]);
        assert_eq!(computer.code, device.code);
        assert!(computer.code < 1_000_000);
        // Fresh random values give a new code every time.
        let codes: std::collections::HashSet<_> =
            (0..8).map(|_| handshake(&a, &b).0.code).collect();
        assert!(codes.len() > 1);
    }

    #[test]
    fn records_roundtrip_and_reject_tampering_and_replay() {
        let (a, b) = (generate_keypair().unwrap(), generate_keypair().unwrap());
        let (mut computer, mut device) = handshake(&a, &b);
        let plain = vec![42; MAX_PLAINTEXT];
        let mut record = vec![0; MAX_PLAINTEXT + TAG_LEN];
        let mut out = vec![0; record.len()];
        let n = computer.sealer.seal(&plain, &mut record).unwrap();
        assert_eq!(n, record.len());

        let mut tampered = record.clone();
        tampered[100] ^= 1;
        assert!(device.opener.open(&tampered, &mut out).is_err());
        let m = device.opener.open(&record, &mut out).unwrap();
        assert_eq!(&out[..m], &plain[..]);
        assert!(device.opener.open(&record, &mut out).is_err(), "replay");
        // The other direction has its own key.
        assert!(computer.opener.open(&record, &mut out).is_err());
        assert!(
            computer
                .sealer
                .seal(&vec![0; MAX_PLAINTEXT + 1], &mut record)
                .is_err()
        );
    }

    #[test]
    fn a_static_key_other_than_the_committed_one_is_refused() {
        let keys = generate_keypair().unwrap();
        let other = generate_keypair().unwrap();
        // Commit to one public key, then prove possession of another.
        let mut claimed = keys;
        claimed[KEY_LEN..].copy_from_slice(&other[KEY_LEN..]);
        let (mut computer, first) = Handshake::initiate(&claimed).unwrap();
        let mut device = Handshake::respond(&generate_keypair().unwrap()).unwrap();
        let second = device.read(&first).unwrap().unwrap();
        let third = computer.read(&second).unwrap().unwrap();
        assert!(matches!(device.read(&third), Err(Error::Handshake(_))));
    }

    #[test]
    fn garbage_is_refused_without_panicking() {
        let keys = generate_keypair().unwrap();
        for len in [0, 1, 31, 32, 64, 96, 256, 4096] {
            let junk = vec![0x5A; len];
            let mut device = Handshake::respond(&keys).unwrap();
            let _ = device.read(&junk);
            let (mut computer, _) = Handshake::initiate(&keys).unwrap();
            assert!(computer.read(&junk).is_err());
        }
    }
}
