//! The EGS unit's secp256k1 key pair.

use k256::ecdsa::{Signature, SigningKey, signature::Signer};
use k256::pkcs8::LineEnding;
use k256::{SecretKey, elliptic_curve::sec1::ToSec1Point};

use crate::{Error, der};

/// A secp256k1 private key, kept as SEC1 PEM (`EC PRIVATE KEY`), the form
/// ZATCA's SDK and OpenSSL use.
pub struct PrivateKey(SigningKey);

impl PrivateKey {
    /// A new random key from the operating system's generator.
    pub fn generate() -> Self {
        loop {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).expect("the OS random generator works");
            // Out of range (zero or not below the group order) is rare; draw again.
            if let Ok(k) = SecretKey::from_slice(&bytes) {
                return Self(SigningKey::from(k));
            }
        }
    }

    pub fn from_pem(pem: &str) -> Result<Self, Error> {
        SecretKey::from_sec1_pem(pem)
            .map(|k| Self(SigningKey::from(k)))
            .map_err(|_| Error::InvalidKey)
    }

    pub fn to_pem(&self) -> String {
        SecretKey::from(&self.0)
            .to_sec1_pem(LineEnding::LF)
            .expect("a valid key encodes")
            .to_string()
    }

    /// The DER SubjectPublicKeyInfo (id-ecPublicKey, secp256k1, uncompressed point).
    pub fn public_key_info(&self) -> Vec<u8> {
        let point = self.0.verifying_key().as_affine().to_sec1_point(false);
        let mut bits = vec![0u8];
        bits.extend_from_slice(point.as_bytes());
        der::cons(
            der::SEQUENCE,
            &[
                der::cons(
                    der::SEQUENCE,
                    &[der::oid("1.2.840.10045.2.1"), der::oid("1.3.132.0.10")],
                ),
                der::tlv(der::BIT_STRING, &bits),
            ],
        )
    }

    /// ECDSA with SHA-256 over `message`, DER-encoded.
    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        let sig: Signature = self.0.sign(message);
        sig.to_der().as_bytes().to_vec()
    }

    #[cfg(test)]
    pub(crate) fn verify(&self, message: &[u8], der_sig: &[u8]) -> bool {
        use k256::ecdsa::signature::Verifier;
        Signature::from_der(der_sig)
            .is_ok_and(|s| self.0.verifying_key().verify(message, &s).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pem_round_trip_and_sign() {
        let key = PrivateKey::generate();
        let pem = key.to_pem();
        assert!(pem.starts_with("-----BEGIN EC PRIVATE KEY-----"));
        let back = PrivateKey::from_pem(&pem).unwrap();
        let sig = back.sign(b"hello");
        assert!(key.verify(b"hello", &sig));
        assert!(!key.verify(b"other", &sig));
        assert_eq!(key.public_key_info(), back.public_key_info());
        assert_eq!(key.public_key_info().len(), 88);
    }
}
