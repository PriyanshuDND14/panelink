//! JNI exports for `dev.panelink.Channel`. All logic is in `panelink-channel`;
//! this only moves bytes across the boundary. Errors and panics become Java
//! `RuntimeException`s.

use std::sync::{Mutex, MutexGuard, PoisonError};

use jni::{
    EnvUnowned,
    errors::ThrowRuntimeExAndDefault,
    objects::{JByteArray, JObject},
    sys::jint,
};
use panelink_channel::{Handshake, KEYPAIR_LEN, MAX_PLAINTEXT, Opener, Sealer, TAG_LEN};

/// Why a call failed; becomes the Java exception's message.
#[derive(Debug)]
struct Failure(String);

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Failure {}

impl From<&str> for Failure {
    fn from(what: &str) -> Self {
        Failure(what.to_owned())
    }
}

impl From<jni::errors::Error> for Failure {
    fn from(e: jni::errors::Error) -> Self {
        Failure(e.to_string())
    }
}

impl From<panelink_channel::Error> for Failure {
    fn from(e: panelink_channel::Error) -> Self {
        Failure(e.to_string())
    }
}

type Result<T> = std::result::Result<T, Failure>;

/// The one session: a device has one accessory link at a time. Keeping it here
/// means no pointer ever crosses into Java.
struct Sending {
    handshake: Option<Handshake>,
    sealer: Option<Sealer>,
}

/// Separate from [`Sending`] so decrypting video never waits for input to be
/// encrypted. The buffers are reused for every record.
struct Receiving {
    opener: Option<Opener>,
    record: Vec<i8>,
    bytes: Vec<u8>,
    plain: Vec<u8>,
}

static SENDING: Mutex<Sending> = Mutex::new(Sending {
    handshake: None,
    sealer: None,
});
static RECEIVING: Mutex<Receiving> = Mutex::new(Receiving {
    opener: None,
    record: Vec::new(),
    bytes: Vec::new(),
    plain: Vec::new(),
});

fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic cannot leave a session half updated: every field is an Option
    // that is replaced whole.
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `Channel.keypair()`: a new private key followed by its public key.
#[allow(unsafe_code)]
// SAFETY: the symbol name is unique to this method of this app's class.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_panelink_Channel_keypair<'local>(
    mut env: EnvUnowned<'local>,
    _this: JObject<'local>,
) -> JByteArray<'local> {
    env.with_env(|env| -> Result<_> {
        Ok(env.byte_array_from_slice(&panelink_channel::generate_keypair()?)?)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `Channel.respond(keys)`: drop any session and wait for a new handshake.
#[allow(unsafe_code)]
// SAFETY: the symbol name is unique to this method of this app's class.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_panelink_Channel_respond<'local>(
    mut env: EnvUnowned<'local>,
    _this: JObject<'local>,
    keys: JByteArray<'local>,
) {
    env.with_env(|env| -> Result<_> {
        let keys: [u8; KEYPAIR_LEN] = env
            .convert_byte_array(&keys)?
            .try_into()
            .map_err(|_| "stored key has the wrong length")?;
        lock(&RECEIVING).opener = None;
        let mut sending = lock(&SENDING);
        sending.sealer = None;
        sending.handshake = Some(Handshake::respond(&keys)?);
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `Channel.handshake(message, length)`: the reply to send, or null.
#[allow(unsafe_code)]
// SAFETY: the symbol name is unique to this method of this app's class.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_panelink_Channel_handshake<'local>(
    mut env: EnvUnowned<'local>,
    _this: JObject<'local>,
    message: JByteArray<'local>,
    length: jint,
) -> JByteArray<'local> {
    env.with_env(|env| -> Result<_> {
        // Handshake messages are tiny; refuse to copy anything larger.
        let mut signed = [0i8; 256];
        let signed = usize::try_from(length)
            .ok()
            .and_then(|n| signed.get_mut(..n))
            .ok_or("handshake message too long")?;
        message.get_region(env, 0, signed)?;
        let bytes: Vec<u8> = signed.iter().map(|&b| b as u8).collect();
        let reply = lock(&SENDING)
            .handshake
            .as_mut()
            .ok_or("no handshake in progress")?
            .read(&bytes)?;
        Ok(match reply {
            Some(reply) => env.byte_array_from_slice(&reply)?,
            None => JByteArray::null(),
        })
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `Channel.finish()`: once the handshake is complete, the peer's public key
/// followed by the pairing code (little endian `u32`); null before that.
#[allow(unsafe_code)]
// SAFETY: the symbol name is unique to this method of this app's class.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_panelink_Channel_finish<'local>(
    mut env: EnvUnowned<'local>,
    _this: JObject<'local>,
) -> JByteArray<'local> {
    env.with_env(|env| -> Result<_> {
        let mut sending = lock(&SENDING);
        let Some(handshake) = sending.handshake.take_if(|h| h.is_finished()) else {
            return Ok(JByteArray::null());
        };
        let session = handshake.finish()?;
        let mut out = session.peer.to_vec();
        out.extend_from_slice(&session.code.to_le_bytes());
        sending.sealer = Some(session.sealer);
        lock(&RECEIVING).opener = Some(session.opener);
        Ok(env.byte_array_from_slice(&out)?)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `Channel.seal(plaintext)`: one encrypted record.
#[allow(unsafe_code)]
// SAFETY: the symbol name is unique to this method of this app's class.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_panelink_Channel_seal<'local>(
    mut env: EnvUnowned<'local>,
    _this: JObject<'local>,
    plaintext: JByteArray<'local>,
) -> JByteArray<'local> {
    env.with_env(|env| -> Result<_> {
        let plain = env.convert_byte_array(&plaintext)?;
        if plain.len() > MAX_PLAINTEXT {
            return Err("message too long for one record".into());
        }
        let mut record = vec![0; plain.len() + TAG_LEN];
        let n = lock(&SENDING)
            .sealer
            .as_mut()
            .ok_or("no session")?
            .seal(&plain, &mut record)?;
        Ok(env.byte_array_from_slice(&record[..n])?)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `Channel.open(record, length, out)`: decrypt into `out`, returning the
/// plaintext's length. `out` must be at least as long as the record.
#[allow(unsafe_code)]
// SAFETY: the symbol name is unique to this method of this app's class.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_panelink_Channel_open<'local>(
    mut env: EnvUnowned<'local>,
    _this: JObject<'local>,
    record: JByteArray<'local>,
    length: jint,
    out: JByteArray<'local>,
) -> jint {
    env.with_env(|env| -> Result<_> {
        let n = usize::try_from(length)
            .ok()
            .filter(|&n| (TAG_LEN..=MAX_PLAINTEXT + TAG_LEN).contains(&n))
            .ok_or("record length out of range")?;
        let mut receiving = lock(&RECEIVING);
        let Receiving {
            opener,
            record: signed,
            bytes,
            plain,
        } = &mut *receiving;
        signed.resize(n, 0);
        record.get_region(env, 0, signed)?;
        bytes.clear();
        bytes.extend(signed.iter().map(|&b| b as u8));
        plain.resize(n, 0);
        let len = opener.as_mut().ok_or("no session")?.open(bytes, plain)?;
        signed.clear();
        signed.extend(plain[..len].iter().map(|&b| b as i8));
        out.set_region(env, 0, signed)?;
        Ok(len as jint)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
