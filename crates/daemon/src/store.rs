//! What the daemon keeps on disk, in `$XDG_DATA_HOME/panelink`, readable only
//! by the user: its key pair, the paired devices and the settings.

use std::{
    fs,
    io::{ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use panelink_channel::{KEY_LEN, KEYPAIR_LEN, generate_keypair};

pub struct Store {
    pub keys: [u8; KEYPAIR_LEN],
    dir: PathBuf,
}

/// A paired device: its public key in hex, and the name it gave.
pub type Peer = (String, String);

/// What the user can choose. Zero or "auto" means: follow the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// "auto", "nvenc", "vaapi" or "software".
    pub encoder: String,
    pub bitrate_kbps: u32,
    /// "auto", "left", "right", "above" or "below" the primary monitor.
    pub position: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            fps: 0,
            encoder: "auto".into(),
            bitrate_kbps: 0,
            position: "auto".into(),
        }
    }
}

impl Settings {
    /// Whether every value is one the daemon can act on.
    pub fn is_valid(&self) -> bool {
        let size = (self.width, self.height);
        (size == (0, 0)
            || ((320..=7680).contains(&self.width) && (240..=4320).contains(&self.height)))
            && self.fps <= 240
            && ["auto", "nvenc", "vaapi", "software"].contains(&self.encoder.as_str())
            && (self.bitrate_kbps == 0 || (1_000..=100_000).contains(&self.bitrate_kbps))
            && ["auto", "left", "right", "above", "below"].contains(&self.position.as_str())
    }

    fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            let number = || value.parse().unwrap_or(0);
            match key {
                "width" => settings.width = number(),
                "height" => settings.height = number(),
                "fps" => settings.fps = number(),
                "encoder" => settings.encoder = value.into(),
                "bitrate_kbps" => settings.bitrate_kbps = number(),
                "position" => settings.position = value.into(),
                _ => {}
            }
        }
        if settings.is_valid() {
            settings
        } else {
            Self::default()
        }
    }

    fn to_text(&self) -> String {
        format!(
            "width={}\nheight={}\nfps={}\nencoder={}\nbitrate_kbps={}\nposition={}\n",
            self.width, self.height, self.fps, self.encoder, self.bitrate_kbps, self.position
        )
    }
}

/// A peer's key as it is written in the file and passed over D-Bus.
pub fn key_hex(key: &[u8; KEY_LEN]) -> String {
    key.iter().map(|b| format!("{b:02x}")).collect()
}

impl Store {
    /// The store in the user's data directory.
    pub fn open_default() -> Result<Self> {
        let absolute = |name| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let data = absolute("XDG_DATA_HOME")
            .or_else(|| absolute("HOME").map(|home| home.join(".local/share")))
            .context("neither XDG_DATA_HOME nor HOME is set")?;
        Self::open(&data.join("panelink"))
    }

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
            dir: dir.into(),
        })
    }

    fn read(&self, name: &str) -> Result<String> {
        let path = self.dir.join(name);
        // Lossy, so that damage (or the binary list of earlier builds) costs a
        // new pairing instead of failing every session.
        match fs::read(&path) {
            Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// The paired devices, one per line of the file.
    pub fn peers(&self) -> Result<Vec<Peer>> {
        Ok(self
            .read("peers")?
            .lines()
            .filter_map(|line| {
                let (key, name) = line.split_once(' ')?;
                (key.len() == 2 * KEY_LEN && key.bytes().all(|b| b.is_ascii_hexdigit()))
                    .then(|| (key.to_owned(), name.to_owned()))
            })
            .collect())
    }

    fn write_peers(&self, peers: &[Peer]) -> Result<()> {
        let text: String = peers
            .iter()
            .map(|(key, name)| format!("{key} {name}\n"))
            .collect();
        write_private(&self.dir.join("peers"), text.as_bytes())
    }

    pub fn knows(&self, peer: &[u8; KEY_LEN]) -> Result<bool> {
        let key = key_hex(peer);
        Ok(self.peers()?.iter().any(|(k, _)| *k == key))
    }

    /// Add a device, or update the name of one already paired.
    pub fn remember(&self, peer: &[u8; KEY_LEN], name: &str) -> Result<()> {
        let key = key_hex(peer);
        // The name came from the device: keep it on one line.
        let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
        let mut peers = self.peers()?;
        match peers.iter_mut().find(|(k, _)| *k == key) {
            Some(entry) => entry.1 = name,
            None => peers.push((key, name)),
        }
        self.write_peers(&peers)
    }

    pub fn forget(&self, key: &str) -> Result<()> {
        let mut peers = self.peers()?;
        peers.retain(|(k, _)| k != key);
        self.write_peers(&peers)
    }

    pub fn settings(&self) -> Result<Settings> {
        Ok(Settings::parse(&self.read("settings")?))
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        write_private(&self.dir.join("settings"), settings.to_text().as_bytes())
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

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("panelink-{name}-{}", std::process::id()))
    }

    #[test]
    fn keys_and_peers_persist_and_are_private() {
        let dir = temp("store");
        let store = Store::open(&dir).unwrap();
        assert!(!store.knows(&[1; KEY_LEN]).unwrap());
        store.remember(&[1; KEY_LEN], "Tab\nS6").unwrap();
        store.remember(&[2; KEY_LEN], "Pixel Tablet").unwrap();
        store.remember(&[1; KEY_LEN], "Tab S6 Lite").unwrap();

        let again = Store::open(&dir).unwrap();
        assert_eq!(again.keys, store.keys);
        assert_eq!(
            again.peers().unwrap(),
            [
                (key_hex(&[1; KEY_LEN]), "Tab S6 Lite".into()),
                (key_hex(&[2; KEY_LEN]), "Pixel Tablet".into()),
            ]
        );
        again.forget(&key_hex(&[1; KEY_LEN])).unwrap();
        assert!(!again.knows(&[1; KEY_LEN]).unwrap() && again.knows(&[2; KEY_LEN]).unwrap());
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

    #[test]
    fn an_unreadable_peer_list_means_nothing_is_paired() {
        let dir = temp("old-peers");
        let store = Store::open(&dir).unwrap();
        fs::write(dir.join("peers"), [0xff; KEY_LEN]).unwrap();
        assert!(!store.knows(&[0xff; KEY_LEN]).unwrap());
        store.remember(&[1; KEY_LEN], "Tab").unwrap();
        assert_eq!(store.peers().unwrap().len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_roundtrip_and_refuse_nonsense() {
        let dir = temp("settings");
        let store = Store::open(&dir).unwrap();
        assert_eq!(store.settings().unwrap(), Settings::default());
        let chosen = Settings {
            width: 1920,
            height: 1200,
            fps: 90,
            encoder: "vaapi".into(),
            bitrate_kbps: 20_000,
            position: "left".into(),
        };
        assert!(chosen.is_valid());
        store.save_settings(&chosen).unwrap();
        assert_eq!(store.settings().unwrap(), chosen);
        for bad in [
            Settings {
                width: 100_000,
                ..chosen.clone()
            },
            Settings {
                height: 0,
                ..chosen.clone()
            },
            Settings {
                encoder: "x264enc ! fakesink".into(),
                ..chosen.clone()
            },
            Settings {
                bitrate_kbps: u32::MAX,
                ..chosen.clone()
            },
        ] {
            assert!(!bad.is_valid());
            store.save_settings(&bad).unwrap();
            assert_eq!(store.settings().unwrap(), Settings::default());
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
