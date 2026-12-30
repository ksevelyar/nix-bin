use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

pub const DEFAULT_UPSTREAM_KEY: &str =
    "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=";

pub struct UpstreamKey {
    name: String,
    key: VerifyingKey,
}

#[doc = "# Errors\nReturns an error if a signing key is malformed."]
pub fn parse_upstream_keys(values: &[String]) -> Result<Vec<UpstreamKey>> {
    values
        .iter()
        .filter(|value| !value.is_empty())
        .map(|value| {
            let (name, encoded) = value.split_once(':').context("invalid signing key")?;
            ensure!(!name.is_empty(), "invalid signing key name");
            let bytes: [u8; 32] = STANDARD
                .decode(encoded)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid signing key length"))?;
            Ok(UpstreamKey {
                name: name.to_owned(),
                key: VerifyingKey::from_bytes(&bytes)?,
            })
        })
        .collect()
}

pub struct CacheSigningKey {
    name: String,
    key: SigningKey,
}

impl CacheSigningKey {
    #[doc = "# Errors\nReturns an error if the secret key is malformed."]
    pub fn parse(value: &str) -> Result<Self> {
        let (name, encoded) = value
            .trim()
            .split_once(':')
            .context("invalid signing key")?;
        ensure!(!name.is_empty(), "invalid signing key name");
        let bytes: [u8; 64] = STANDARD
            .decode(encoded)
            .context("invalid signing key encoding")?
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid signing key length"))?;
        Ok(Self {
            name: name.to_owned(),
            key: SigningKey::from_keypair_bytes(&bytes).context("invalid signing key")?,
        })
    }

    #[doc = "# Errors\nReturns an error if the cache metadata is malformed."]
    pub fn sign_narinfo(&self, metadata: &[u8]) -> Result<Vec<u8>> {
        let contents = std::str::from_utf8(metadata)?;
        let field = |name| contents.lines().find_map(|line| line.strip_prefix(name));
        let store_path = field("StorePath: ").context("missing store path")?;
        let nar_hash = field("NarHash: ").context("missing NAR hash")?;
        let nar_size: u64 = field("NarSize: ").context("missing NAR size")?.parse()?;
        ensure!(nar_size > 0, "invalid NAR size");
        let references = field("References: ")
            .unwrap_or("")
            .split_whitespace()
            .map(|name| format!("/nix/store/{name}"))
            .collect::<Vec<_>>();
        let fingerprint = render_fingerprint(store_path, nar_hash, nar_size, &references);
        let signature = format!(
            "{}:{}",
            self.name,
            STANDARD.encode(self.key.sign(fingerprint.as_bytes()).to_bytes())
        );
        if contents
            .lines()
            .any(|line| line.strip_prefix("Sig: ") == Some(signature.as_str()))
        {
            return Ok(metadata.to_vec());
        }
        let mut signed = contents.to_owned();
        if !signed.ends_with('\n') {
            signed.push('\n');
        }
        signed.push_str("Sig: ");
        signed.push_str(&signature);
        signed.push('\n');
        Ok(signed.into_bytes())
    }
}

#[derive(PartialEq, Eq)]
pub enum SignatureStatus {
    Absent,
    Valid,
    Invalid,
}

#[doc = "# Errors\nReturns an error if the SHA-256 SRI hash is invalid."]
pub fn convert_to_nix32(hash: &str) -> Result<String> {
    const ALPHABET: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";

    let encoded = hash
        .strip_prefix("sha256-")
        .context("unsupported hash format")?;
    let digest: [u8; 32] = STANDARD
        .decode(encoded)
        .context("invalid SHA-256 encoding")?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid SHA-256 length"))?;

    let mut result = String::with_capacity(52);
    for group in (0..52).rev() {
        let bit = group * 5;
        let byte = bit / 8;
        let shift = bit % 8;
        let value =
            u16::from(digest[byte]) | (u16::from(digest.get(byte + 1).copied().unwrap_or(0)) << 8);
        result.push(char::from(ALPHABET[((value >> shift) & 31) as usize]));
    }
    Ok(result)
}

#[doc = "# Errors\nReturns an error if the NAR hash cannot be converted."]
pub fn check_signatures(
    keys: &[UpstreamKey],
    store_path: &str,
    nar_hash: &str,
    nar_size: u64,
    references: &[String],
    signatures: &[String],
) -> Result<SignatureStatus> {
    let matching: Vec<_> = signatures
        .iter()
        .filter_map(|signature| {
            let (name, encoded) = signature.split_once(':')?;
            keys.iter()
                .find(|key| key.name == name)
                .map(|key| (key, encoded))
        })
        .collect();
    if matching.is_empty() {
        return Ok(SignatureStatus::Absent);
    }
    let fingerprint = render_fingerprint(
        store_path,
        &format!("sha256:{}", convert_to_nix32(nar_hash)?),
        nar_size,
        references,
    );
    for (key, encoded) in matching {
        let Ok(bytes) = STANDARD.decode(encoded) else {
            return Ok(SignatureStatus::Invalid);
        };
        let Ok(signature) = Signature::from_slice(&bytes) else {
            return Ok(SignatureStatus::Invalid);
        };
        if key
            .key
            .verify_strict(fingerprint.as_bytes(), &signature)
            .is_err()
        {
            return Ok(SignatureStatus::Invalid);
        }
    }
    Ok(SignatureStatus::Valid)
}

fn render_fingerprint(
    store_path: &str,
    nar_hash: &str,
    nar_size: u64,
    references: &[String],
) -> String {
    let mut references = references.to_vec();
    references.sort_unstable();
    references.dedup();
    format!(
        "1;{store_path};{nar_hash};{nar_size};{}",
        references.join(",")
    )
}
