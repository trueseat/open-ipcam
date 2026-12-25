//! Encryption with a certificate the camera makes for itself.
//!
//! No authority vouches for that certificate. Instead the camera proves with the
//! password that it is its own (see [`Tls::proof`]), and clients remember it.
use crate::Config;
use std::path::Path;

/// Rounds of PBKDF2. Clients insist on this number, so a false camera cannot lower it.
pub const ITERATIONS: u32 = 600_000;
const FILE: &str = "identity.pem";

#[cfg(not(feature = "tls"))]
#[derive(Clone)]
pub enum Tls {}

#[cfg(not(feature = "tls"))]
impl Tls {
    pub fn load(config: &Config) -> Result<Option<Self>, String> {
        let _: Option<&Path> = config.tls_dir.as_deref();
        let _ = (ITERATIONS, FILE);
        match config.tls_dir {
            Some(_) => Err("this build has no support for encryption".into()),
            None => Ok(None),
        }
    }
    pub fn fingerprint(&self) -> String {
        match *self {}
    }
}

#[cfg(feature = "tls")]
pub use with_tls::{Proof, Tls};

#[cfg(feature = "tls")]
mod with_tls {
    use super::*;
    use ring::{digest, hmac, pbkdf2};
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
    use std::fs;
    use std::io::{self, Write};
    use std::sync::{Arc, OnceLock};
    use tokio_rustls::TlsAcceptor;

    const LABEL: &[u8] = b"open-ipcam identity v1\0";

    #[derive(Clone)]
    pub struct Tls(Arc<Inner>);

    struct Inner {
        acceptor: TlsAcceptor,
        /// SHA-256 of the certificate.
        fingerprint: [u8; 32],
        /// `user:password`; `None` without one.
        login: Option<String>,
        salt: [u8; 16],
        /// Slow to derive, see [`Tls::prepare`].
        key: OnceLock<hmac::Key>,
    }

    pub struct Proof {
        pub salt: String,
        pub proof: String,
    }

    impl Tls {
        /// Reads the certificate in `tls_dir`, or makes one on first use.
        pub fn load(config: &Config) -> Result<Option<Self>, String> {
            let Some(dir) = &config.tls_dir else { return Ok(None) };
            let path = dir.join(FILE);
            let (certs, key) = match fs::read(&path) {
                Ok(pem) => parse(&pem)
                    .map_err(|e| format!("{}: {e}; delete it to get a new certificate", path.display()))?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let pem = generate()?;
                    save(dir, &path, pem.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
                    parse(pem.as_bytes())?
                }
                Err(e) => return Err(format!("{}: {e}", path.display())),
            };
            let mut fingerprint = [0; 32];
            fingerprint.copy_from_slice(digest::digest(&digest::SHA256, &certs[0]).as_ref());
            // Deprecated for its lack of post-quantum key exchange. The alternative,
            // aws-lc-rs, is far harder to build for Android's three architectures.
            #[allow(deprecated)]
            let provider = rustls::crypto::ring::default_provider();
            let server = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
                .with_safe_default_protocol_versions()
                .and_then(|b| b.with_no_client_auth().with_single_cert(certs, key))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            let mut salt = [0; 16];
            getrandom::fill(&mut salt).map_err(|e| format!("no random numbers: {e}"))?;
            Ok(Some(Self(Arc::new(Inner {
                acceptor: TlsAcceptor::from(Arc::new(server)),
                fingerprint,
                login: config.auth_enabled().then(|| format!("{}:{}", config.username, config.password)),
                salt,
                key: OnceLock::new(),
            }))))
        }

        pub(crate) fn acceptor(&self) -> &TlsAcceptor {
            &self.0.acceptor
        }

        /// SHA-256 of the certificate, as browsers show it.
        pub fn fingerprint(&self) -> String {
            self.0.fingerprint.map(|b| format!("{b:02X}")).join(":")
        }

        /// Shows that whoever has this certificate knows the password, without telling
        /// it. Someone in the middle can pass on the question, but the answer names the
        /// real certificate and not theirs. `None` without a password.
        ///
        /// Slow the first time unless prepared; not for async tasks.
        pub fn proof(&self, nonce: &[u8; 32]) -> Option<Proof> {
            let tag = hmac::sign(self.key()?, &[LABEL, nonce, &self.0.fingerprint].concat());
            Some(Proof { salt: hex(&self.0.salt), proof: hex(tag.as_ref()) })
        }

        /// The slow part of [`Tls::proof`], which can take seconds on an old tablet.
        pub fn prepare(&self) {
            self.key();
        }

        fn key(&self) -> Option<&hmac::Key> {
            let Inner { login, salt, key, .. } = &*self.0;
            let login = login.as_ref()?;
            Some(key.get_or_init(|| {
                let mut k = [0; 32];
                let rounds = ITERATIONS.try_into().expect("not zero");
                pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, rounds, salt, login.as_bytes(), &mut k);
                hmac::Key::new(hmac::HMAC_SHA256, &k)
            }))
        }
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|b| format!("{b:02x}")).collect()
    }

    type Pair = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

    fn parse(pem: &[u8]) -> Result<Pair, String> {
        let certs: Vec<_> = CertificateDer::pem_slice_iter(pem)
            .collect::<Result<_, _>>()
            .map_err(|e| format!("bad certificate: {e}"))?;
        if certs.is_empty() {
            return Err("no certificate in it".into());
        }
        let key = PrivateKeyDer::from_pem_slice(pem).map_err(|e| format!("bad key: {e}"))?;
        Ok((certs, key))
    }

    fn generate() -> Result<String, String> {
        let make = || {
            let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
            let mut params = rcgen::CertificateParams::new(vec!["open-ipcam.local".into()])?;
            params.distinguished_name = rcgen::DistinguishedName::new();
            params.distinguished_name.push(rcgen::DnType::CommonName, "Open IPCam");
            let cert = params.self_signed(&key)?;
            Ok::<_, rcgen::Error>(cert.pem() + &key.serialize_pem())
        };
        make().map_err(|e| format!("cannot make a certificate: {e}"))
    }

    /// Never leaves half a file, or one that others can read.
    fn save(dir: &Path, path: &Path, pem: &[u8]) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let temporary = path.with_extension("tmp");
        let _ = fs::remove_file(&temporary);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut f = options.open(&temporary)?;
        f.write_all(pem)?;
        f.sync_all()?;
        fs::rename(&temporary, path)
    }
}
