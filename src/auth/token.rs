//! ADB AUTH token signing / verification helpers.

use rsa::pkcs1v15::{Signature, SigningKey, VerifyingKey};
use rsa::signature::{RandomizedSigner, SignatureEncoding, Verifier};
use sha1::Sha1;

use crate::auth::AuthKey;

/// Sign a token (SHA1 + PKCS#1 v1.5) using the persisted key.
pub fn sign(key: &AuthKey, token: &[u8]) -> crate::error::Result<Vec<u8>> {
    let signing_key = SigningKey::<Sha1>::from(key.private.clone());
    let sig = signing_key
        .try_sign_with_rng(&mut rand::rng(), token)
        .map_err(|e| crate::anyhow!("token sign failed: {e}"))?;
    Ok(sig.to_vec())
}

/// Verify a token signature against the public key.
pub fn verify(key: &AuthKey, token: &[u8], sig: &[u8]) -> bool {
    let Ok(signature) = Signature::try_from(sig) else {
        return false;
    };
    let verifying_key = VerifyingKey::<Sha1>::new(key.public.clone());
    verifying_key.verify(token, &signature).is_ok()
}

/// The payload for `AUTH RSAPUBLICKEY`: base64(mincrypt key) + comment + NUL.
pub fn public_key_payload(key: &AuthKey) -> Vec<u8> {
    let mut payload = key.public_key_string.as_bytes().to_vec();
    payload.push(0);
    payload
}
