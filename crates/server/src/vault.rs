//! Encrypts what contains Wi-Fi passwords before it goes into the database.

use crate::random;
use openwrt_mgmt_proto::Message;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};

pub struct Vault(LessSafeKey);

impl Vault {
    /// The key is 64 hex digits, such as from `openssl rand -hex 32`.
    pub fn new(key: &str) -> Result<Self, &'static str> {
        const WRONG: &str = "ENCRYPTION_KEY must be 64 hex digits: openssl rand -hex 32";
        let digits: Option<Vec<u8>> = (key.trim().chars())
            .map(|c| c.to_digit(16).map(|d| d as u8))
            .collect();
        let digits = digits.filter(|d| d.len() == 64).ok_or(WRONG)?;
        let bytes: Vec<u8> = digits.chunks(2).map(|d| d[0] << 4 | d[1]).collect();
        let key = UnboundKey::new(&CHACHA20_POLY1305, &bytes).map_err(|_| WRONG)?;
        Ok(Self(LessSafeKey::new(key)))
    }

    /// `place` says where the result is stored, so that it is worthless elsewhere.
    pub fn seal(&self, place: &str, message: &impl Message) -> Vec<u8> {
        let nonce = random::<NONCE_LEN>();
        let mut data = message.encode_to_vec();
        self.0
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
        const WRONG: &str = "ENCRYPTION_KEY does not fit the stored settings";
        let (nonce, data) = sealed.split_at_checked(NONCE_LEN).ok_or(WRONG)?;
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| WRONG)?;
        let mut data = data.to_vec();
        let plain = self
            .0
            .open_in_place(nonce, Aad::from(place), &mut data)
            .map_err(|_| WRONG)?;
        T::decode(&*plain).map_err(|_| WRONG)
    }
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
        let vault = Vault::new(&"0f".repeat(32)).unwrap();
        let sealed = vault.seal("site 1", &settings);
        assert_eq!(vault.open("site 1", &sealed), Ok(settings));
        assert!(vault.open::<SiteSettings>("site 2", &sealed).is_err());
        let other = Vault::new(&"f0".repeat(32)).unwrap();
        assert!(other.open::<SiteSettings>("site 1", &sealed).is_err());
        assert!(Vault::new("short").is_err());
    }
}
