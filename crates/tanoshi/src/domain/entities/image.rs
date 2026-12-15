use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use anyhow::{Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

const IV_LEN: usize = 16;
const TAG_LEN: usize = 16;

/// Where an image comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageLocation {
    /// An address given by the source, which only the source may open.
    Source(String),
    /// A page in the archive of a downloaded chapter.
    Downloaded(String),
}

impl ImageLocation {
    /// A link for clients. Nobody else can make one or use it for another
    /// source, so a link doubles as the permission to open the image. The same
    /// image always gets the same link, which lets browsers cache it.
    pub fn to_link(&self, secret: &str, source_id: i64) -> Result<String> {
        let location = postcard::to_allocvec(self)?;
        let iv = &mac(secret, "iv", source_id, &[&location])?
            .finalize()
            .into_bytes()[..IV_LEN];
        let encrypted = cbc::Encryptor::<aes::Aes128>::new_from_slices(&key(secret)?, iv)
            .map_err(|e| anyhow!("{e}"))?
            .encrypt_padded_vec::<Pkcs7>(&location);
        let tag = mac(secret, "tag", source_id, &[iv, &encrypted])?
            .finalize()
            .into_bytes();

        Ok(URL_SAFE_NO_PAD.encode([iv, &encrypted, &tag[..TAG_LEN]].concat()))
    }

    pub fn from_link(secret: &str, source_id: i64, link: &str) -> Result<Self> {
        let link = URL_SAFE_NO_PAD.decode(link)?;
        if link.len() < IV_LEN + TAG_LEN {
            bail!("link is too short");
        }
        let (iv, rest) = link.split_at(IV_LEN);
        let (encrypted, tag) = rest.split_at(rest.len() - TAG_LEN);
        mac(secret, "tag", source_id, &[iv, encrypted])?
            .verify_truncated_left(tag)
            .map_err(|_| anyhow!("link is not from this server"))?;
        let location = cbc::Decryptor::<aes::Aes128>::new_from_slices(&key(secret)?, iv)
            .map_err(|e| anyhow!("{e}"))?
            .decrypt_padded_vec::<Pkcs7>(encrypted)
            .map_err(|e| anyhow!("{e}"))?;

        Ok(postcard::from_bytes(&location)?)
    }
}

/// The secret also signs sessions, so each use here gets its own key.
fn derive(secret: &str, purpose: &str) -> Result<Hmac<Sha256>> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())?;
    mac.update(b"tanoshi image link ");
    mac.update(purpose.as_bytes());
    Ok(mac)
}

fn key(secret: &str) -> Result<[u8; 16]> {
    let key = derive(secret, "key")?.finalize().into_bytes();
    Ok(key[..16].try_into()?)
}

fn mac(secret: &str, purpose: &str, source_id: i64, data: &[&[u8]]) -> Result<Hmac<Sha256>> {
    let key = derive(secret, purpose)?.finalize().into_bytes();
    let mut mac = Hmac::<Sha256>::new_from_slice(&key)?;
    mac.update(&source_id.to_le_bytes());
    for part in data {
        mac.update(part);
    }
    Ok(mac)
}

#[derive(Deserialize, Serialize)]
pub struct Image {
    pub content_type: String,
    pub data: Bytes,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_only_work_as_they_were_made() {
        // Any length, as the secret comes from the config file.
        for secret in [
            "0123456789abcdef",
            "short",
            "a secret that is longer than one block",
        ] {
            for location in [
                ImageLocation::Source("https://example.test/1.jpg".into()),
                ImageLocation::Source("https://example.test/".to_string() + &"a".repeat(5000)),
                ImageLocation::Source(String::new()),
                ImageLocation::Downloaded("/downloads/1.cbz/1.jpg".into()),
            ] {
                let link = location.to_link(secret, 1).unwrap();
                assert_eq!(location.to_link(secret, 1).unwrap(), link);
                assert_eq!(
                    ImageLocation::from_link(secret, 1, &link).unwrap(),
                    location
                );
                ImageLocation::from_link(secret, 2, &link).unwrap_err();
                ImageLocation::from_link("another secret", 1, &link).unwrap_err();
            }
        }

        let secret = "0123456789abcdef";
        let link = ImageLocation::Source("https://example.test/1.jpg".into())
            .to_link(secret, 1)
            .unwrap();
        let bytes = URL_SAFE_NO_PAD.decode(&link).unwrap();
        for index in 0..bytes.len() {
            let mut changed = bytes.clone();
            changed[index] ^= 1;
            let changed = URL_SAFE_NO_PAD.encode(changed);
            ImageLocation::from_link(secret, 1, &changed).unwrap_err();
            let cut = URL_SAFE_NO_PAD.encode(&bytes[..index]);
            ImageLocation::from_link(secret, 1, &cut).unwrap_err();
        }
        for link in ["", "/etc/passwd", "config.yml"] {
            ImageLocation::from_link(secret, 1, link).unwrap_err();
        }
    }
}
