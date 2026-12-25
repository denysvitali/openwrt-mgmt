//! Encrypts what contains Wi-Fi passwords before it goes into the database.

use crate::random;
use openwrt_mgmt_proto::Message;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};

pub struct Vault {
    key: LessSafeKey,
    /// The one before, which only opens things.
    old: Option<LessSafeKey>,
}

pub const WRONG: &str = "ENCRYPTION_KEY does not fit the stored settings. After restoring a backup, \
    it takes the key from that time, see the README";

impl Vault {
    /// The key is 64 hex digits, such as from `openssl rand -hex 32`.
    pub fn new(key: &str, old: Option<&str>) -> Result<Self, &'static str> {
        Ok(Self {
            key: Self::parse(key)?,
            old: old.map(Self::parse).transpose()?,
        })
    }

    fn parse(key: &str) -> Result<LessSafeKey, &'static str> {
        const WRONG: &str =
            "ENCRYPTION_KEY and ENCRYPTION_KEY_OLD must be 64 hex digits: openssl rand -hex 32";
        let digits: Option<Vec<u8>> = (key.trim().chars())
            .map(|c| c.to_digit(16).map(|d| d as u8))
            .collect();
        let digits = digits.filter(|d| d.len() == 64).ok_or(WRONG)?;
        let bytes: Vec<u8> = digits.chunks(2).map(|d| d[0] << 4 | d[1]).collect();
        let key = UnboundKey::new(&CHACHA20_POLY1305, &bytes).map_err(|_| WRONG)?;
        Ok(LessSafeKey::new(key))
    }

    /// `place` says where the result is stored, so that it is worthless elsewhere.
    pub fn seal(&self, place: &str, message: &impl Message) -> Vec<u8> {
        self.seal_bytes(place, message.encode_to_vec())
    }

    fn seal_bytes(&self, place: &str, mut data: Vec<u8>) -> Vec<u8> {
        let nonce = random::<NONCE_LEN>();
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(place),
                &mut data,
            )
            .expect("settings are far below the size limit");
        [nonce.as_slice(), &data].concat()
    }

    pub fn open<T: Message + Default>(
        &self,
        place: &str,
        sealed: &[u8],
    ) -> Result<T, &'static str> {
        let old = || open_with(self.old.as_ref()?, place, sealed);
        let plain = open_with(&self.key, place, sealed).or_else(old);
        T::decode(&*plain.ok_or(WRONG)?).map_err(|_| WRONG)
    }

    /// The same with the current key, if it still has the old one.
    pub fn renew(&self, place: &str, sealed: &[u8]) -> Result<Option<Vec<u8>>, &'static str> {
        if open_with(&self.key, place, sealed).is_some() {
            return Ok(None);
        }
        let old = self.old.as_ref();
        let plain = old.and_then(|old| open_with(old, place, sealed));
        Ok(Some(self.seal_bytes(place, plain.ok_or(WRONG)?)))
    }
}

fn open_with(key: &LessSafeKey, place: &str, sealed: &[u8]) -> Option<Vec<u8>> {
    let (nonce, data) = sealed.split_at_checked(NONCE_LEN)?;
    let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
    let mut data = data.to_vec();
    let plain = key.open_in_place(nonce, Aad::from(place), &mut data).ok()?;
    let length = plain.len();
    data.truncate(length);
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwrt_mgmt_proto::settings::SiteSettings;

    #[test]
    fn only_opens_with_the_same_key_and_place() {
        let settings = SiteSettings {
            country: "CH".into(),
            ..Default::default()
        };
        let vault = Vault::new(&"0f".repeat(32), None).unwrap();
        let sealed = vault.seal("site 1", &settings);
        assert_eq!(vault.open("site 1", &sealed), Ok(settings));
        assert!(vault.open::<SiteSettings>("site 2", &sealed).is_err());
        let other = Vault::new(&"f0".repeat(32), None).unwrap();
        assert!(other.open::<SiteSettings>("site 1", &sealed).is_err());
        assert!(Vault::new("short", None).is_err());

        // While the key changes, both work.
        let both = Vault::new(&"f0".repeat(32), Some(&"0f".repeat(32))).unwrap();
        assert!(both.open::<SiteSettings>("site 1", &sealed).is_ok());
        assert!(both.open::<SiteSettings>("site 2", &sealed).is_err());
        let renewed = both.renew("site 1", &sealed).unwrap().unwrap();
        assert!(other.open::<SiteSettings>("site 1", &renewed).is_ok());
        assert_eq!(both.renew("site 1", &renewed), Ok(None));
    }
}
