//! Pairing: a short PIN shown on the PC is exchanged once for a long device token.

use std::{
    fs,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use ring::rand::{SecureRandom, SystemRandom};

const MAX_FAILS: u32 = 5;
/// First lock; it doubles every time, up to a day.
const LOCK: Duration = Duration::from_secs(60);
const LONGEST_LOCK: Duration = Duration::from_secs(24 * 3600);

struct State {
    pin: String,
    fails: u32,
    lockouts: u32,
    locked_until: Option<Instant>,
    /// SHA-256 (hex) of every paired token.
    devices: Vec<String>,
}

pub struct Auth {
    state: Mutex<State>,
    file: PathBuf,
}

pub enum PairError {
    Wrong,
    /// Refused without looking; try again after this long.
    Locked(Duration),
    /// This attempt started a lock.
    LockedNow(Duration),
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

pub fn device_id(token: &str) -> String {
    hash(token)
}

fn hash(token: &str) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, token.as_bytes()).as_ref())
}

fn random<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    SystemRandom::new()
        .fill(&mut buf)
        .expect("system random source");
    buf
}

fn new_pin() -> String {
    // Rejection sampling keeps all six-digit values equally likely.
    loop {
        let n = u32::from_le_bytes(random::<4>());
        if n < u32::MAX - (u32::MAX % 1_000_000) {
            return format!("{:06}", n % 1_000_000);
        }
    }
}

impl Auth {
    pub fn load(file: PathBuf) -> Self {
        let devices = fs::read_to_string(&file)
            .map(|s| s.lines().map(str::to_owned).collect())
            .unwrap_or_default();
        Auth {
            state: Mutex::new(State {
                pin: new_pin(),
                fails: 0,
                lockouts: 0,
                locked_until: None,
                devices,
            }),
            file,
        }
    }

    pub fn pin(&self) -> String {
        self.state.lock().unwrap().pin.clone()
    }

    pub fn pair(&self, code: &str) -> Result<String, PairError> {
        let mut s = self.state.lock().unwrap();
        if let Some(until) = s.locked_until {
            let left = until.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                return Err(PairError::Locked(left));
            }
        }
        if ring::digest::digest(&ring::digest::SHA256, code.as_bytes()).as_ref()
            != ring::digest::digest(&ring::digest::SHA256, s.pin.as_bytes()).as_ref()
        {
            s.fails += 1;
            if s.fails >= MAX_FAILS {
                s.fails = 0;
                s.lockouts += 1;
                let lock = LOCK
                    .saturating_mul(1 << (s.lockouts - 1).min(16))
                    .min(LONGEST_LOCK);
                s.locked_until = Some(Instant::now() + lock);
                s.pin = new_pin();
                return Err(PairError::LockedNow(lock));
            }
            return Err(PairError::Wrong);
        }
        let token = hex(&random::<32>());
        s.devices.push(hash(&token));
        s.fails = 0;
        s.lockouts = 0;
        s.pin = new_pin();
        if let Err(e) = fs::write(&self.file, s.devices.join("\n")) {
            crate::logfile::line(&format!("could not save paired devices: {e}"));
        }
        Ok(token)
    }

    pub fn has_devices(&self) -> bool {
        !self.state.lock().unwrap().devices.is_empty()
    }

    /// A fresh challenge for one connection.
    pub fn nonce(&self) -> String {
        hex(&random::<16>())
    }

    /// `proof` is HMAC-SHA256(SHA256(token), nonce). Over plain HTTP the token
    /// itself then only crosses the network once, when the device is paired.
    /// Returns which paired device answered.
    pub fn check(&self, nonce: &str, proof: &str) -> Option<String> {
        let proof = unhex(proof)?;
        self.state
            .lock()
            .unwrap()
            .devices
            .iter()
            .find(|device| {
                let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, device.as_bytes());
                ring::hmac::verify(&key, nonce.as_bytes(), &proof).is_ok()
            })
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::{Auth, PairError};

    #[test]
    fn a_paired_device_answers_the_challenge() {
        let dir = std::env::temp_dir().join(format!("t2remote-auth-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let auth = Auth::load(dir.join("devices.txt"));
        let Ok(token) = auth.pair(&auth.pin()) else {
            panic!("pairing failed")
        };
        let nonce = auth.nonce();
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, super::hash(&token).as_bytes());
        let proof = super::hex(ring::hmac::sign(&key, nonce.as_bytes()).as_ref());
        assert!(auth.check(&nonce, &proof).is_some());
        assert!(auth.check(&auth.nonce(), &proof).is_none(), "a proof must not be reusable");
        assert!(auth.check(&nonce, "zz").is_none());
        assert!(matches!(auth.pair("abc"), Err(PairError::Wrong)));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn repeated_guessing_is_locked_out_longer_each_time() {
        let auth = Auth::load(std::env::temp_dir().join("t2remote-no-such-file"));
        for _ in 0..4 {
            assert!(matches!(auth.pair("x"), Err(PairError::Wrong)));
        }
        let Err(PairError::LockedNow(first)) = auth.pair("x") else {
            panic!("the fifth miss locks")
        };
        assert!(matches!(auth.pair(&auth.pin()), Err(PairError::Locked(_))));
        auth.state.lock().unwrap().locked_until = None;
        for _ in 0..4 {
            assert!(matches!(auth.pair("x"), Err(PairError::Wrong)));
        }
        let Err(PairError::LockedNow(second)) = auth.pair("x") else {
            panic!("and locks again")
        };
        assert_eq!(second, first * 2);
    }
}
