use crate::error::{BackupError, Result};
use age::secrecy::ExposeSecret;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

/// Fixed copy buffer, so a multi-GB file never has to fit in memory.
const BUF_SIZE: usize = 64 * 1024;

fn io_err(what: &str, path: &Path, e: &io::Error) -> BackupError {
    BackupError::Io(format!("{what} {}: {e}", path.display()))
}

/// A fresh `age` X25519 key pair as `(identity, recipient)`:
/// `AGE-SECRET-KEY-1...` and `age1...`.
pub fn generate_identity() -> (String, String) {
    let identity = age::x25519::Identity::generate();
    let recipient = identity.to_public().to_string();
    (identity.to_string().expose_secret().to_owned(), recipient)
}

/// Creates `out` (it must not exist) with mode 0600 on unix.
fn create_output(out: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(out)
        .map_err(|e| io_err("cannot create", out, &e))
}

/// Runs `fill` against a freshly created `out`; if it fails, `out` is removed.
/// Failing to create `out` removes nothing: an existing file is never touched.
fn write_output(out: &Path, fill: impl FnOnce(File) -> Result<File>) -> Result<()> {
    let file = create_output(out)?;
    let done =
        fill(file).and_then(|file| file.sync_all().map_err(|e| io_err("cannot sync", out, &e)));
    if done.is_err() {
        // Best effort: the original error is the one worth reporting.
        let _ = fs::remove_file(out);
    }
    done
}

/// Streams `plain` into `out` as an `age` file for `recipient`.
/// Blocking. `out` must not exist and is removed again on any error.
pub fn encrypt_file(plain: &Path, out: &Path, recipient: &str) -> Result<()> {
    let recipient: age::x25519::Recipient = recipient
        .parse()
        .map_err(|_| BackupError::Crypto("invalid age recipient".into()))?;
    let encryptor = age::Encryptor::with_recipients(std::iter::once(&recipient as _))
        .map_err(|e| BackupError::Crypto(format!("cannot start encryption: {e}")))?;
    let mut input = File::open(plain).map_err(|e| io_err("cannot open", plain, &e))?;

    write_output(out, |file| {
        let mut writer = encryptor
            .wrap_output(file)
            .map_err(|e| io_err("cannot write", out, &e))?;
        let mut buf = vec![0u8; BUF_SIZE];
        loop {
            let n = input
                .read(&mut buf)
                .map_err(|e| io_err("cannot read", plain, &e))?;
            if n == 0 {
                break;
            }
            writer
                .write_all(&buf[..n])
                .map_err(|e| io_err("cannot write", out, &e))?;
        }
        writer.finish().map_err(|e| io_err("cannot write", out, &e))
    })
}

/// Streams the `age` file `enc` into `out` using `identity`.
/// Blocking. `out` must not exist and is removed again on any error.
pub fn decrypt_file(enc: &Path, out: &Path, identity: &str) -> Result<()> {
    let identity: age::x25519::Identity = identity
        .parse()
        .map_err(|_| BackupError::Crypto("invalid age identity".into()))?;
    let input = File::open(enc).map_err(|e| io_err("cannot open", enc, &e))?;
    let decryptor = age::Decryptor::new(input)
        .map_err(|e| BackupError::Crypto(format!("cannot read age header: {e}")))?;
    let mut reader = decryptor
        .decrypt(std::iter::once(&identity as _))
        .map_err(|e| BackupError::Crypto(format!("cannot decrypt: {e}")))?;

    write_output(out, |mut file| {
        let mut buf = vec![0u8; BUF_SIZE];
        loop {
            let n = match reader.read(&mut buf) {
                Ok(n) => n,
                // age reports failed authentication as InvalidData and a
                // truncated stream as UnexpectedEof; both mean a bad file.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                    ) =>
                {
                    return Err(BackupError::Crypto(format!(
                        "{} is corrupt or truncated: {e}",
                        enc.display()
                    )));
                }
                Err(e) => return Err(io_err("cannot read", enc, &e)),
            };
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])
                .map_err(|e| io_err("cannot write", out, &e))?;
        }
        Ok(file)
    })
}

/// Lowercase hex SHA-256 of `path`, read in fixed-size chunks.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).map_err(|e| io_err("cannot open", path, &e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; BUF_SIZE];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| io_err("cannot read", path, &e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Deterministic pseudo-random bytes (xorshift64*), so tests need no RNG crate.
    fn pseudo_random(len: usize, mut seed: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            let word = seed.wrapping_mul(0x2545_F491_4F6C_DD1D);
            out.extend_from_slice(&word.to_le_bytes());
        }
        out.truncate(len);
        out
    }

    struct Fixture {
        dir: tempfile::TempDir,
        identity: String,
        recipient: String,
    }

    impl Fixture {
        fn new() -> Self {
            let (identity, recipient) = generate_identity();
            Self {
                dir: tempfile::tempdir().unwrap(),
                identity,
                recipient,
            }
        }

        fn path(&self, name: &str) -> std::path::PathBuf {
            self.dir.path().join(name)
        }

        fn write(&self, name: &str, bytes: &[u8]) -> std::path::PathBuf {
            let p = self.path(name);
            fs::write(&p, bytes).unwrap();
            p
        }

        /// Encrypts `plain` bytes to `enc` and returns the ciphertext path.
        fn encrypted(&self, plain: &[u8]) -> std::path::PathBuf {
            let src = self.write("plain.bin", plain);
            let enc = self.path("plain.bin.age");
            encrypt_file(&src, &enc, &self.recipient).unwrap();
            enc
        }
    }

    #[test]
    fn round_trips_a_5_mib_random_file() {
        let fx = Fixture::new();
        let plain = pseudo_random(5 * 1024 * 1024, 0x9E37_79B9_7F4A_7C15);
        let enc = fx.encrypted(&plain);
        let encrypted = fs::read(&enc).unwrap();
        assert!(encrypted.len() > plain.len());
        assert_ne!(&encrypted[..64], &plain[..64]);

        let dec = fx.path("roundtrip.bin");
        decrypt_file(&enc, &dec, &fx.identity).unwrap();
        assert_eq!(fs::read(&dec).unwrap(), plain);
    }

    #[test]
    fn round_trips_an_empty_file() {
        let fx = Fixture::new();
        let enc = fx.encrypted(&[]);
        let dec = fx.path("empty.out");
        decrypt_file(&enc, &dec, &fx.identity).unwrap();
        assert_eq!(fs::read(&dec).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn wrong_identity_is_a_crypto_error_and_leaves_no_output() {
        let fx = Fixture::new();
        let enc = fx.encrypted(b"secret ledger");
        let (other_identity, _) = generate_identity();
        let dec = fx.path("wrong.out");
        let err = decrypt_file(&enc, &dec, &other_identity).unwrap_err();
        assert!(matches!(err, BackupError::Crypto(_)), "{err:?}");
        assert!(!dec.exists());
    }

    #[test]
    fn a_flipped_byte_in_the_middle_fails_and_leaves_no_output() {
        let fx = Fixture::new();
        let plain = pseudo_random(300_000, 7);
        let enc = fx.encrypted(&plain);
        let mut bytes = fs::read(&enc).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0x01;
        fs::write(&enc, &bytes).unwrap();

        let dec = fx.path("flipped.out");
        let err = decrypt_file(&enc, &dec, &fx.identity).unwrap_err();
        assert!(matches!(err, BackupError::Crypto(_)), "{err:?}");
        assert!(!dec.exists());
    }

    #[test]
    fn a_file_cut_short_fails_and_leaves_no_output() {
        let fx = Fixture::new();
        let plain = pseudo_random(300_000, 11);
        let enc = fx.encrypted(&plain);
        let bytes = fs::read(&enc).unwrap();
        // Cut one byte, half the file, and the 16-byte final tag.
        for keep in [bytes.len() - 1, bytes.len() / 2, bytes.len() - 16] {
            fs::write(&enc, &bytes[..keep]).unwrap();
            let dec = fx.path("cut.out");
            let err = decrypt_file(&enc, &dec, &fx.identity).unwrap_err();
            assert!(
                matches!(err, BackupError::Crypto(_)),
                "keep={keep}: {err:?}"
            );
            assert!(!dec.exists(), "keep={keep}");
        }
    }

    #[test]
    fn garbage_recipient_and_identity_are_crypto_errors() {
        let fx = Fixture::new();
        let src = fx.write("plain.bin", b"data");
        let enc = fx.path("garbage.age");
        let err = encrypt_file(&src, &enc, "not-a-recipient").unwrap_err();
        assert!(matches!(err, BackupError::Crypto(_)), "{err:?}");
        assert!(!enc.exists());

        let good = fx.encrypted(b"data");
        let dec = fx.path("garbage.out");
        let err = decrypt_file(&good, &dec, "AGE-SECRET-KEY-1NOTAKEY").unwrap_err();
        assert!(matches!(err, BackupError::Crypto(_)), "{err:?}");
        assert!(!dec.exists());
        // The secret must not be echoed back in the message.
        assert!(!err.to_string().contains("NOTAKEY"));
    }

    #[test]
    fn generated_identity_and_recipient_decrypt_each_other() {
        let (identity, recipient) = generate_identity();
        assert!(identity.starts_with("AGE-SECRET-KEY-1"), "{identity}");
        assert!(recipient.starts_with("age1"), "{recipient}");

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("p");
        fs::write(&src, b"pair").unwrap();
        let enc = dir.path().join("p.age");
        let dec = dir.path().join("p.out");
        encrypt_file(&src, &enc, &recipient).unwrap();
        decrypt_file(&enc, &dec, &identity).unwrap();
        assert_eq!(fs::read(&dec).unwrap(), b"pair");

        let (identity2, recipient2) = generate_identity();
        assert_ne!(identity, identity2);
        assert_ne!(recipient, recipient2);
    }

    #[test]
    fn two_encryptions_of_the_same_file_differ() {
        let fx = Fixture::new();
        let src = fx.write("plain.bin", b"same input");
        let a = fx.path("a.age");
        let b = fx.path("b.age");
        encrypt_file(&src, &a, &fx.recipient).unwrap();
        encrypt_file(&src, &b, &fx.recipient).unwrap();
        assert_ne!(fs::read(&a).unwrap(), fs::read(&b).unwrap());
    }

    #[test]
    fn sha256_of_abc_matches_the_known_digest() {
        let fx = Fixture::new();
        let p = fx.write("abc", b"abc");
        assert_eq!(
            sha256_file(&p).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn sha256_streams_a_file_larger_than_its_buffer() {
        let fx = Fixture::new();
        let p = fx.write("big", &vec![b'a'; 1_000_000]);
        assert_eq!(
            sha256_file(&p).unwrap(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn existing_output_is_an_io_error_and_is_not_touched() {
        let fx = Fixture::new();
        let src = fx.write("plain.bin", b"data");
        let existing = fx.write("existing.age", b"precious");
        let err = encrypt_file(&src, &existing, &fx.recipient).unwrap_err();
        assert!(matches!(err, BackupError::Io(_)), "{err:?}");
        assert_eq!(fs::read(&existing).unwrap(), b"precious");

        let enc = fx.encrypted(b"data");
        let err = decrypt_file(&enc, &existing, &fx.identity).unwrap_err();
        assert!(matches!(err, BackupError::Io(_)), "{err:?}");
        assert_eq!(fs::read(&existing).unwrap(), b"precious");
    }

    #[test]
    fn missing_input_is_an_io_error_and_creates_no_output() {
        let fx = Fixture::new();
        let out = fx.path("never.age");
        let err = encrypt_file(&fx.path("absent"), &out, &fx.recipient).unwrap_err();
        assert!(matches!(err, BackupError::Io(_)), "{err:?}");
        assert!(!out.exists());
        let err = sha256_file(&fx.path("absent")).unwrap_err();
        assert!(matches!(err, BackupError::Io(_)), "{err:?}");
    }

    #[cfg(unix)]
    #[test]
    fn outputs_are_created_with_mode_0600() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new();
        let enc = fx.encrypted(b"private");
        let dec = fx.path("private.out");
        decrypt_file(&enc, &dec, &fx.identity).unwrap();
        for p in [&enc, &dec] {
            let mode = fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{}", p.display());
        }
    }
}
