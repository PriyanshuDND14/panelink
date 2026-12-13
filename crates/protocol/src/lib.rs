//! Panelink wire protocol.
//!
//! This crate is shared by the Linux daemon and the Android app (through the
//! NDK), so both ends always agree on the format. Everything that arrives over
//! USB is untrusted, so decoding is strict:
//!
//! * every length is checked against hard limits before any allocation,
//! * unknown message types, versions and enum values are rejected,
//! * trailing bytes inside a frame are an error,
//! * decoding never panics (see the randomized test at the bottom).
//!
//! # Framing
//!
//! Each message is one frame: an 8 byte header followed by the payload.
//!
//! | offset | size | field                               |
//! |--------|------|-------------------------------------|
//! | 0      | 2    | magic `b"PL"`                       |
//! | 2      | 1    | protocol version ([`VERSION`])      |
//! | 3      | 1    | message type                        |
//! | 4      | 4    | payload length, little endian       |
//!
//! All integers are little endian. Strings are UTF-8 with a `u8` length.
//!
//! # Sessions
//!
//! Only [`Message::Hello`], [`Message::Handshake`] and [`Message::Sealed`] are
//! sent in the clear. Every other message is framed as above, encrypted, and
//! carried inside `Sealed` frames: their plaintexts, joined, are a stream of
//! frames. See the `panelink-channel` crate.

#![forbid(unsafe_code)]

use core::fmt;

/// Frame magic.
pub const MAGIC: [u8; 2] = *b"PL";
/// Protocol version spoken by this build.
pub const VERSION: u8 = 3;
/// Size of the frame header in bytes.
pub const HEADER_LEN: usize = 8;
/// Largest payload accepted. An encoded 4K keyframe fits comfortably.
pub const MAX_PAYLOAD: usize = 8 * 1024 * 1024;
/// Largest [`Message::Sealed`] or [`Message::Handshake`] payload: the largest
/// Noise message.
pub const MAX_SEALED: usize = 65535;
/// Largest number of simultaneous touch points in one input event.
pub const MAX_POINTERS: usize = 16;
/// Largest string length (device names and similar).
pub const MAX_STRING: usize = 64;

/// Decoding failure. Every variant means "drop the frame / connection".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    BadMagic,
    UnsupportedVersion(u8),
    UnknownMessage(u8),
    PayloadTooLarge(usize),
    Truncated,
    TrailingBytes,
    InvalidValue(&'static str),
    InvalidUtf8,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::BadMagic => write!(f, "bad frame magic"),
            Error::UnsupportedVersion(v) => write!(
                f,
                "the other end speaks protocol version {v}, not {VERSION}; \
                 update Panelink on the computer and the device"
            ),
            Error::UnknownMessage(t) => write!(f, "unknown message type {t}"),
            Error::PayloadTooLarge(n) => write!(f, "payload of {n} bytes exceeds limit"),
            Error::Truncated => write!(f, "truncated message"),
            Error::TrailingBytes => write!(f, "trailing bytes after message"),
            Error::InvalidValue(what) => write!(f, "invalid value for {what}"),
            Error::InvalidUtf8 => write!(f, "string is not valid UTF-8"),
        }
    }
}

impl std::error::Error for Error {}

/// Video codecs, used both as a single choice and as a capability bitmask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Codec {
    H264 = 0,
    Hevc = 1,
    Av1 = 2,
}

impl Codec {
    pub const ALL: [Codec; 3] = [Codec::H264, Codec::Hevc, Codec::Av1];

    fn from_u8(v: u8) -> Result<Self, Error> {
        Ok(match v {
            0 => Codec::H264,
            1 => Codec::Hevc,
            2 => Codec::Av1,
            _ => return Err(Error::InvalidValue("codec")),
        })
    }

    pub const fn bit(self) -> u8 {
        1 << (self as u8)
    }
}

/// What the Android device can do. Sent by the device right after `Hello`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Native panel size in pixels (landscape or portrait as currently held).
    pub width_px: u32,
    pub height_px: u32,
    /// Highest supported refresh rate in millihertz (60 Hz = 60_000).
    pub max_refresh_mhz: u32,
    /// Physical density, used to suggest a scale factor on Linux.
    pub dpi: u16,
    pub max_touch_points: u8,
    pub has_stylus: bool,
    /// Bitmask of [`Codec::bit`] values the hardware decoder supports.
    pub decoders: u8,
}

/// The display mode the daemon chose. Sent by the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayConfig {
    pub width_px: u32,
    pub height_px: u32,
    pub refresh_mhz: u32,
    pub codec: Codec,
}

/// One encoded video access unit. Sent by the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    /// Presentation time in microseconds since the stream started.
    pub pts_us: u64,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Tool {
    Finger = 0,
    Stylus = 1,
    Eraser = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Action {
    Down = 0,
    Move = 1,
    Up = 2,
    /// Stylus hovering above the screen without touching it.
    Hover = 3,
    /// Gesture cancelled by the system (palm rejection etc.). For a stylus
    /// or eraser this also means it has left hover range.
    Cancel = 4,
}

/// One contact point. Coordinates are normalised to `0..=65535` across the
/// display so the daemon never trusts the device's idea of pixel sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pointer {
    pub id: u8,
    pub tool: Tool,
    pub action: Action,
    pub x: u16,
    pub y: u16,
    /// Normalised pressure, `0..=65535`.
    pub pressure: u16,
    /// Stylus tilt in degrees, `-90..=90`.
    pub tilt_x: i8,
    pub tilt_y: i8,
    /// Stylus barrel button pressed.
    pub button: bool,
}

/// A batch of pointer updates that happened at the same moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputEvent {
    pub timestamp_us: u64,
    pub pointers: Vec<Pointer>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// First message in each direction.
    Hello {
        name: String,
    },
    DeviceInfo(DeviceInfo),
    DisplayConfig(DisplayConfig),
    VideoFrame(VideoFrame),
    /// Device asks for a keyframe (decoder reset, packet loss).
    RequestKeyframe,
    Input(InputEvent),
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
    Bye,
    /// One Noise handshake message.
    Handshake(Vec<u8>),
    /// One Noise transport message.
    Sealed(Vec<u8>),
    /// Whether the sender accepts the other end's key. Sent after the
    /// handshake, and again once the user has compared the pairing codes.
    Pairing {
        trusted: bool,
    },
    /// The computer is locked: there is no video until the next
    /// `DisplayConfig`. Sent by the daemon.
    Pause,
}

/// Frame header plus the VideoFrame fields that precede the encoded data.
pub const VIDEO_FRAME_PREFIX_LEN: usize = HEADER_LEN + 9;

/// Everything of a [`Message::VideoFrame`] frame except the data, which the
/// caller writes right after it, so encoded video is never copied.
pub fn video_frame_prefix(
    pts_us: u64,
    keyframe: bool,
    data_len: usize,
) -> Result<[u8; VIDEO_FRAME_PREFIX_LEN], Error> {
    let len = data_len.saturating_add(VIDEO_FRAME_PREFIX_LEN - HEADER_LEN);
    if len > MAX_PAYLOAD {
        return Err(Error::PayloadTooLarge(len));
    }
    let mut out = [0; VIDEO_FRAME_PREFIX_LEN];
    out[..2].copy_from_slice(&MAGIC);
    out[2] = VERSION;
    out[3] = ty::VIDEO_FRAME;
    out[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    out[8..16].copy_from_slice(&pts_us.to_le_bytes());
    out[16] = keyframe as u8;
    Ok(out)
}

mod ty {
    pub const HELLO: u8 = 1;
    pub const DEVICE_INFO: u8 = 2;
    pub const DISPLAY_CONFIG: u8 = 3;
    pub const VIDEO_FRAME: u8 = 4;
    pub const REQUEST_KEYFRAME: u8 = 5;
    pub const INPUT: u8 = 6;
    pub const PING: u8 = 7;
    pub const PONG: u8 = 8;
    pub const BYE: u8 = 9;
    pub const HANDSHAKE: u8 = 10;
    pub const SEALED: u8 = 11;
    pub const PAIRING: u8 = 12;
    pub const PAUSE: u8 = 13;
}

/// Header of a [`Message::Sealed`] frame whose `len` bytes the caller writes
/// right after it.
pub fn sealed_header(len: usize) -> Result<[u8; HEADER_LEN], Error> {
    if len > MAX_SEALED {
        return Err(Error::PayloadTooLarge(len));
    }
    let mut out = [0; HEADER_LEN];
    out[..2].copy_from_slice(&MAGIC);
    out[2] = VERSION;
    out[3] = ty::SEALED;
    out[4..].copy_from_slice(&(len as u32).to_le_bytes());
    Ok(out)
}

// ---------------------------------------------------------------- encoding

struct Writer<'a>(&'a mut Vec<u8>);

impl Writer<'_> {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bool(&mut self, v: bool) {
        self.u8(v as u8);
    }
    fn str(&mut self, s: &str) {
        // Truncate on a char boundary rather than produce an invalid frame.
        let mut end = s.len().min(MAX_STRING);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        self.u8(end as u8);
        self.0.extend_from_slice(&s.as_bytes()[..end]);
    }
}

impl Message {
    fn type_byte(&self) -> u8 {
        match self {
            Message::Hello { .. } => ty::HELLO,
            Message::DeviceInfo(_) => ty::DEVICE_INFO,
            Message::DisplayConfig(_) => ty::DISPLAY_CONFIG,
            Message::VideoFrame(_) => ty::VIDEO_FRAME,
            Message::RequestKeyframe => ty::REQUEST_KEYFRAME,
            Message::Input(_) => ty::INPUT,
            Message::Ping { .. } => ty::PING,
            Message::Pong { .. } => ty::PONG,
            Message::Bye => ty::BYE,
            Message::Handshake(_) => ty::HANDSHAKE,
            Message::Sealed(_) => ty::SEALED,
            Message::Pairing { .. } => ty::PAIRING,
            Message::Pause => ty::PAUSE,
        }
    }

    /// Append this message as one complete frame to `out`.
    ///
    /// Fails only if the payload would exceed [`MAX_PAYLOAD`] or an input
    /// event carries more than [`MAX_POINTERS`] points, so the sender can
    /// never produce a frame the receiver would reject.
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), Error> {
        let start = out.len();
        out.extend_from_slice(&MAGIC);
        out.push(VERSION);
        out.push(self.type_byte());
        out.extend_from_slice(&[0; 4]);
        let body = out.len();
        let mut w = Writer(out);
        match self {
            Message::Hello { name } => w.str(name),
            Message::DeviceInfo(d) => {
                w.u32(d.width_px);
                w.u32(d.height_px);
                w.u32(d.max_refresh_mhz);
                w.u16(d.dpi);
                w.u8(d.max_touch_points);
                w.bool(d.has_stylus);
                w.u8(d.decoders);
            }
            Message::DisplayConfig(c) => {
                w.u32(c.width_px);
                w.u32(c.height_px);
                w.u32(c.refresh_mhz);
                w.u8(c.codec as u8);
            }
            Message::VideoFrame(f) => {
                w.u64(f.pts_us);
                w.bool(f.keyframe);
                w.0.extend_from_slice(&f.data);
            }
            Message::Input(e) => {
                if e.pointers.len() > MAX_POINTERS {
                    out.truncate(start);
                    return Err(Error::InvalidValue("pointer count"));
                }
                w.u64(e.timestamp_us);
                w.u8(e.pointers.len() as u8);
                for p in &e.pointers {
                    w.u8(p.id);
                    w.u8(p.tool as u8);
                    w.u8(p.action as u8);
                    w.u16(p.x);
                    w.u16(p.y);
                    w.u16(p.pressure);
                    w.u8(p.tilt_x as u8);
                    w.u8(p.tilt_y as u8);
                    w.bool(p.button);
                }
            }
            Message::Ping { nonce } | Message::Pong { nonce } => w.u64(*nonce),
            Message::RequestKeyframe | Message::Bye | Message::Pause => {}
            Message::Handshake(b) | Message::Sealed(b) => w.0.extend_from_slice(b),
            Message::Pairing { trusted } => w.bool(*trusted),
        }
        let len = out.len() - body;
        if len > max_len(self.type_byte()) {
            out.truncate(start);
            return Err(Error::PayloadTooLarge(len));
        }
        out[start + 4..start + 8].copy_from_slice(&(len as u32).to_le_bytes());
        Ok(())
    }

    /// Convenience wrapper around [`Message::encode`].
    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        let mut v = Vec::new();
        self.encode(&mut v)?;
        Ok(v)
    }
}

// ---------------------------------------------------------------- decoding

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if self.0.len() < n {
            return Err(Error::Truncated);
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut a = [0; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    fn bool(&mut self) -> Result<bool, Error> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::InvalidValue("bool")),
        }
    }
    fn str(&mut self) -> Result<String, Error> {
        let n = self.u8()? as usize;
        if n > MAX_STRING {
            return Err(Error::InvalidValue("string length"));
        }
        let bytes = self.take(n)?;
        core::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| Error::InvalidUtf8)
    }
    fn rest(&mut self) -> &'a [u8] {
        core::mem::take(&mut self.0)
    }
    fn finish(self) -> Result<(), Error> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Error::TrailingBytes)
        }
    }
}

/// Parse and validate a frame header, returning `(message type, payload length)`.
pub fn parse_header(h: &[u8; HEADER_LEN]) -> Result<(u8, usize), Error> {
    if h[0..2] != MAGIC {
        return Err(Error::BadMagic);
    }
    if h[2] != VERSION {
        return Err(Error::UnsupportedVersion(h[2]));
    }
    let len = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize;
    if len > max_len(h[3]) {
        return Err(Error::PayloadTooLarge(len));
    }
    Ok((h[3], len))
}

fn max_len(kind: u8) -> usize {
    match kind {
        ty::HANDSHAKE | ty::SEALED => MAX_SEALED,
        _ => MAX_PAYLOAD,
    }
}

fn decode_payload(kind: u8, payload: &[u8]) -> Result<Message, Error> {
    let mut r = Reader(payload);
    let msg = match kind {
        ty::HELLO => Message::Hello { name: r.str()? },
        ty::DEVICE_INFO => Message::DeviceInfo(DeviceInfo {
            width_px: r.u32()?,
            height_px: r.u32()?,
            max_refresh_mhz: r.u32()?,
            dpi: r.u16()?,
            max_touch_points: r.u8()?,
            has_stylus: r.bool()?,
            decoders: r.u8()?,
        }),
        ty::DISPLAY_CONFIG => Message::DisplayConfig(DisplayConfig {
            width_px: r.u32()?,
            height_px: r.u32()?,
            refresh_mhz: r.u32()?,
            codec: Codec::from_u8(r.u8()?)?,
        }),
        ty::VIDEO_FRAME => Message::VideoFrame(VideoFrame {
            pts_us: r.u64()?,
            keyframe: r.bool()?,
            data: r.rest().to_vec(),
        }),
        ty::REQUEST_KEYFRAME => Message::RequestKeyframe,
        ty::INPUT => {
            let timestamp_us = r.u64()?;
            let n = r.u8()? as usize;
            if n > MAX_POINTERS {
                return Err(Error::InvalidValue("pointer count"));
            }
            let mut pointers = Vec::with_capacity(n);
            for _ in 0..n {
                pointers.push(Pointer {
                    id: r.u8()?,
                    tool: match r.u8()? {
                        0 => Tool::Finger,
                        1 => Tool::Stylus,
                        2 => Tool::Eraser,
                        _ => return Err(Error::InvalidValue("tool")),
                    },
                    action: match r.u8()? {
                        0 => Action::Down,
                        1 => Action::Move,
                        2 => Action::Up,
                        3 => Action::Hover,
                        4 => Action::Cancel,
                        _ => return Err(Error::InvalidValue("action")),
                    },
                    x: r.u16()?,
                    y: r.u16()?,
                    pressure: r.u16()?,
                    tilt_x: tilt(r.u8()?)?,
                    tilt_y: tilt(r.u8()?)?,
                    button: r.bool()?,
                });
            }
            Message::Input(InputEvent {
                timestamp_us,
                pointers,
            })
        }
        ty::PING => Message::Ping { nonce: r.u64()? },
        ty::PONG => Message::Pong { nonce: r.u64()? },
        ty::BYE => Message::Bye,
        ty::HANDSHAKE => Message::Handshake(r.rest().to_vec()),
        ty::SEALED => Message::Sealed(r.rest().to_vec()),
        ty::PAUSE => Message::Pause,
        ty::PAIRING => Message::Pairing { trusted: r.bool()? },
        other => return Err(Error::UnknownMessage(other)),
    };
    r.finish()?;
    Ok(msg)
}

fn tilt(b: u8) -> Result<i8, Error> {
    let t = b as i8;
    if (-90..=90).contains(&t) {
        Ok(t)
    } else {
        Err(Error::InvalidValue("tilt"))
    }
}

/// Decode exactly one complete frame.
pub fn decode_frame(frame: &[u8]) -> Result<Message, Error> {
    if frame.len() < HEADER_LEN {
        return Err(Error::Truncated);
    }
    let header: [u8; HEADER_LEN] = frame[..HEADER_LEN].try_into().expect("length checked");
    let (kind, len) = parse_header(&header)?;
    let payload = &frame[HEADER_LEN..];
    if payload.len() < len {
        return Err(Error::Truncated);
    }
    if payload.len() > len {
        return Err(Error::TrailingBytes);
    }
    decode_payload(kind, payload)
}

/// Incremental decoder for a byte stream (USB bulk transfers do not respect
/// message boundaries). Feed bytes with [`StreamDecoder::push`] and pull
/// messages with [`StreamDecoder::next_message`].
///
/// After any error the stream is out of sync and the connection must be
/// closed; the decoder stays in the failed state.
#[derive(Default)]
pub struct StreamDecoder {
    buf: Vec<u8>,
    failed: Option<Error>,
}

impl StreamDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, bytes: &[u8]) {
        if self.failed.is_none() {
            self.buf.extend_from_slice(bytes);
        }
    }

    /// Returns `Ok(None)` when more bytes are needed.
    pub fn next_message(&mut self) -> Result<Option<Message>, Error> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        let result = self.try_next();
        if let Err(e) = &result {
            self.failed = Some(e.clone());
            self.buf = Vec::new();
        }
        result
    }

    fn try_next(&mut self) -> Result<Option<Message>, Error> {
        if self.buf.len() < HEADER_LEN {
            return Ok(None);
        }
        let header: [u8; HEADER_LEN] = self.buf[..HEADER_LEN].try_into().expect("length checked");
        // Validate the header before waiting for the body, so a hostile
        // length is rejected immediately instead of buffering 4 GiB.
        let (kind, len) = parse_header(&header)?;
        let total = HEADER_LEN + len;
        if self.buf.len() < total {
            return Ok(None);
        }
        let msg = decode_payload(kind, &self.buf[HEADER_LEN..total])?;
        self.buf.drain(..total);
        Ok(Some(msg))
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Vec<Message> {
        vec![
            Message::Hello {
                name: "Pixel Tablet".into(),
            },
            Message::DeviceInfo(DeviceInfo {
                width_px: 2560,
                height_px: 1600,
                max_refresh_mhz: 120_000,
                dpi: 276,
                max_touch_points: 10,
                has_stylus: true,
                decoders: Codec::H264.bit() | Codec::Hevc.bit(),
            }),
            Message::DisplayConfig(DisplayConfig {
                width_px: 2560,
                height_px: 1600,
                refresh_mhz: 60_000,
                codec: Codec::Hevc,
            }),
            Message::VideoFrame(VideoFrame {
                pts_us: 16_666,
                keyframe: true,
                data: vec![0, 0, 0, 1, 0x65, 9, 9],
            }),
            Message::RequestKeyframe,
            Message::Input(InputEvent {
                timestamp_us: 42,
                pointers: vec![
                    Pointer {
                        id: 0,
                        tool: Tool::Finger,
                        action: Action::Down,
                        x: 100,
                        y: 65535,
                        pressure: 30000,
                        tilt_x: 0,
                        tilt_y: 0,
                        button: false,
                    },
                    Pointer {
                        id: 1,
                        tool: Tool::Stylus,
                        action: Action::Hover,
                        x: 0,
                        y: 1,
                        pressure: 0,
                        tilt_x: -45,
                        tilt_y: 90,
                        button: true,
                    },
                ],
            }),
            Message::Ping { nonce: u64::MAX },
            Message::Pong { nonce: 7 },
            Message::Bye,
            Message::Handshake(vec![1; 96]),
            Message::Sealed(vec![2; MAX_SEALED]),
            Message::Pairing { trusted: true },
            Message::Pause,
        ]
    }

    #[test]
    fn roundtrip_every_message() {
        for m in samples() {
            let bytes = m.to_bytes().unwrap();
            assert_eq!(decode_frame(&bytes).unwrap(), m);
        }
    }

    #[test]
    fn video_frame_prefix_matches_encode() {
        for (keyframe, data) in [(true, vec![0, 0, 0, 1, 0x65]), (false, Vec::new())] {
            let mut split = video_frame_prefix(16_666, keyframe, data.len())
                .unwrap()
                .to_vec();
            split.extend_from_slice(&data);
            let whole = Message::VideoFrame(VideoFrame {
                pts_us: 16_666,
                keyframe,
                data,
            });
            assert_eq!(split, whole.to_bytes().unwrap());
        }
        assert!(video_frame_prefix(0, false, MAX_PAYLOAD - 9).is_ok());
        assert!(video_frame_prefix(0, false, MAX_PAYLOAD - 8).is_err());
        assert!(video_frame_prefix(0, false, usize::MAX).is_err());
    }

    #[test]
    fn stream_decoder_handles_arbitrary_chunking() {
        let mut all = Vec::new();
        for m in samples() {
            m.encode(&mut all).unwrap();
        }
        for chunk in [1, 2, 3, 7, 64, all.len()] {
            let mut d = StreamDecoder::new();
            let mut got = Vec::new();
            for c in all.chunks(chunk) {
                d.push(c);
                while let Some(m) = d.next_message().unwrap() {
                    got.push(m);
                }
            }
            assert_eq!(got, samples(), "chunk size {chunk}");
        }
    }

    #[test]
    fn rejects_bad_headers() {
        let mut f = Message::Bye.to_bytes().unwrap();
        f[0] = b'X';
        assert_eq!(decode_frame(&f), Err(Error::BadMagic));

        let mut f = Message::Bye.to_bytes().unwrap();
        f[2] = 99;
        assert_eq!(decode_frame(&f), Err(Error::UnsupportedVersion(99)));

        let mut f = Message::Bye.to_bytes().unwrap();
        f[3] = 200;
        assert_eq!(decode_frame(&f), Err(Error::UnknownMessage(200)));
    }

    #[test]
    fn rejects_a_pause_with_a_payload() {
        let mut f = Message::Pause.to_bytes().unwrap();
        f[4] = 1;
        f.push(0);
        assert_eq!(decode_frame(&f), Err(Error::TrailingBytes));
    }

    #[test]
    fn rejects_the_previous_protocol_version_clearly() {
        let mut f = Message::Bye.to_bytes().unwrap();
        f[2] = 2;
        let error = decode_frame(&f).unwrap_err();
        assert_eq!(error, Error::UnsupportedVersion(2));
        assert!(error.to_string().contains("update Panelink"));
    }

    #[test]
    fn sealed_records_are_limited_to_a_noise_message() {
        let mut split = sealed_header(3).unwrap().to_vec();
        split.extend_from_slice(&[7; 3]);
        assert_eq!(split, Message::Sealed(vec![7; 3]).to_bytes().unwrap());
        assert!(sealed_header(MAX_SEALED + 1).is_err());
        for kind in [ty::SEALED, ty::HANDSHAKE] {
            let mut h = sealed_header(0).unwrap();
            h[3] = kind;
            h[4..].copy_from_slice(&(MAX_SEALED as u32 + 1).to_le_bytes());
            assert!(matches!(decode_frame(&h), Err(Error::PayloadTooLarge(_))));
        }
        assert!(Message::Sealed(vec![0; MAX_SEALED + 1]).to_bytes().is_err());
    }

    #[test]
    fn rejects_huge_length_before_buffering() {
        let mut h = Message::Bye.to_bytes().unwrap();
        h[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut d = StreamDecoder::new();
        d.push(&h);
        assert!(matches!(d.next_message(), Err(Error::PayloadTooLarge(_))));
        // Stays failed.
        d.push(&Message::Bye.to_bytes().unwrap());
        assert!(d.next_message().is_err());
    }

    #[test]
    fn rejects_truncation_and_trailing_bytes() {
        let f = Message::Ping { nonce: 1 }.to_bytes().unwrap();
        assert_eq!(decode_frame(&f[..f.len() - 1]), Err(Error::Truncated));
        let mut long = f.clone();
        long.push(0);
        assert_eq!(decode_frame(&long), Err(Error::TrailingBytes));
        // Length field claims more than the message body needs.
        let mut padded = f.clone();
        padded.push(0);
        padded[4..8].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(decode_frame(&padded), Err(Error::TrailingBytes));
    }

    #[test]
    fn rejects_invalid_field_values() {
        let input = |tilt: i8, tool: u8| {
            let m = Message::Input(InputEvent {
                timestamp_us: 0,
                pointers: vec![Pointer {
                    id: 0,
                    tool: Tool::Finger,
                    action: Action::Move,
                    x: 0,
                    y: 0,
                    pressure: 0,
                    tilt_x: tilt,
                    tilt_y: 0,
                    button: false,
                }],
            });
            let mut b = m.to_bytes().unwrap();
            b[HEADER_LEN + 9 + 1] = tool;
            b
        };
        assert_eq!(
            decode_frame(&input(91, 0)),
            Err(Error::InvalidValue("tilt"))
        );
        assert_eq!(decode_frame(&input(0, 3)), Err(Error::InvalidValue("tool")));

        let too_many = Message::Input(InputEvent {
            timestamp_us: 0,
            pointers: vec![
                Pointer {
                    id: 0,
                    tool: Tool::Finger,
                    action: Action::Move,
                    x: 0,
                    y: 0,
                    pressure: 0,
                    tilt_x: 0,
                    tilt_y: 0,
                    button: false
                };
                MAX_POINTERS + 1
            ],
        });
        assert!(too_many.to_bytes().is_err());
    }

    fn input_bytes(pointers: Vec<Pointer>) -> Vec<u8> {
        Message::Input(InputEvent {
            timestamp_us: u64::MAX,
            pointers,
        })
        .to_bytes()
        .unwrap()
    }

    const EXTREME: Pointer = Pointer {
        id: u8::MAX,
        tool: Tool::Eraser,
        action: Action::Cancel,
        x: u16::MAX,
        y: u16::MAX,
        pressure: u16::MAX,
        tilt_x: -90,
        tilt_y: 90,
        button: true,
    };

    #[test]
    fn input_roundtrips_at_the_limits() {
        for pointers in [Vec::new(), vec![EXTREME; MAX_POINTERS]] {
            let expected = Message::Input(InputEvent {
                timestamp_us: u64::MAX,
                pointers: pointers.clone(),
            });
            assert_eq!(decode_frame(&input_bytes(pointers)), Ok(expected));
        }
    }

    #[test]
    fn rejects_malformed_input_events() {
        // Offsets in the payload: u64 timestamp, u8 count, then 12 per pointer.
        let count = HEADER_LEN + 8;
        let first = count + 1;
        let patched = |at: usize, value: u8| {
            let mut bytes = input_bytes(vec![EXTREME]);
            bytes[at] = value;
            decode_frame(&bytes)
        };
        let invalid = |what| Err(Error::InvalidValue(what));
        assert_eq!(patched(first + 2, 5), invalid("action"));
        assert_eq!(patched(first + 9, (-91i8) as u8), invalid("tilt"));
        assert_eq!(patched(first + 10, 91), invalid("tilt"));
        assert_eq!(patched(first + 11, 2), invalid("bool"));
        assert_eq!(
            patched(count, MAX_POINTERS as u8 + 1),
            invalid("pointer count")
        );
        // The count must match the data exactly.
        assert_eq!(patched(count, 2), Err(Error::Truncated));
        assert_eq!(patched(count, 0), Err(Error::TrailingBytes));
    }

    #[test]
    fn long_strings_are_truncated_on_char_boundary() {
        let name = "é".repeat(40); // 80 bytes
        let bytes = Message::Hello { name }.to_bytes().unwrap();
        match decode_frame(&bytes).unwrap() {
            Message::Hello { name } => assert_eq!(name, "é".repeat(32)),
            _ => unreachable!(),
        }
    }

    /// Cheap stand-in for a fuzzer until cargo-fuzz is wired up in step 4:
    /// random bytes and random mutations of valid frames must never panic.
    #[test]
    fn random_input_never_panics() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut rand = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let valid: Vec<Vec<u8>> = samples().iter().map(|m| m.to_bytes().unwrap()).collect();
        for i in 0..200_000 {
            let mut bytes = if i % 2 == 0 {
                valid[(rand() as usize) % valid.len()].clone()
            } else {
                (0..(rand() % 64)).map(|_| rand() as u8).collect()
            };
            if !bytes.is_empty() {
                for _ in 0..(rand() % 4) {
                    let idx = (rand() as usize) % bytes.len();
                    bytes[idx] = rand() as u8;
                }
            }
            let _ = decode_frame(&bytes);
            let mut d = StreamDecoder::new();
            d.push(&bytes);
            while let Ok(Some(_)) = d.next_message() {}
        }
    }
}
