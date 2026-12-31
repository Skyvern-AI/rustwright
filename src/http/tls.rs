use super::{Socket, Url};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{
    crypto, CertificateError, ClientConfig, DigitallySignedStruct, Error, ProtocolVersion,
    RootCertStore, SignatureScheme,
};
use rustls_pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    env, fs, io,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio_rustls::TlsConnector;

pub type Pem = (Vec<u8>, Vec<u8>);
pub type Identity = (String, Arc<dyn Fn() -> io::Result<Pem> + Send + Sync>);
pub type Roots = fn() -> io::Result<RootCertStore>;

pub(crate) fn client_certificate(
    provider: &crypto::CryptoProvider,
    cert: &[u8],
    private: &[u8],
) -> io::Result<CertifiedKey> {
    let failed =
        |reason: &str| io::Error::other(format!("Failed to load client certificate: {reason}"));
    let chain = CertificateDer::pem_slice_iter(cert)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| failed("invalid certificate PEM"))?;
    let leaf = chain.first().ok_or_else(|| failed("missing certificate"))?;
    let private =
        PrivateKeyDer::from_pem_slice(private).map_err(|_| failed("invalid private key PEM"))?;
    let key = provider
        .key_provider
        .load_private_key(private)
        .map_err(|_| failed("invalid private key"))?;
    // CertifiedKey::from_der checks the key through WebPKI, which rejects X.509 v1.
    let public = spki(leaf).map_err(|_| failed("invalid certificate"))?;
    if key.public_key().is_some_and(|k| k.as_ref() != public) {
        return Err(failed("private key and certificate do not match"));
    }
    Ok(CertifiedKey::new(chain, key))
}

#[derive(Clone, Default)]
pub struct Trust {
    pub roots: Option<Roots>,
    pub files: Vec<PathBuf>,
    pub directories: Vec<PathBuf>,
    pub override_roots: bool,
    pub node_insecure: bool,
    pub extra_pem: Option<String>,
}

impl Trust {
    pub fn capture() -> Self {
        Self {
            node_insecure: env::var("NODE_TLS_REJECT_UNAUTHORIZED").ok().as_deref() == Some("0"),
            files: ["NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE"]
                .into_iter()
                .filter_map(env::var_os)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect(),
            directories: env::var_os("SSL_CERT_DIR")
                .map(|v| {
                    env::split_paths(&v)
                        .filter(|p| !p.as_os_str().is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            override_roots: env::var_os("SSL_CERT_FILE").is_some()
                || env::var_os("SSL_CERT_DIR").is_some(),
            ..Self::default()
        }
    }

    fn load(&self) -> io::Result<RootCertStore> {
        let mut roots = RootCertStore::empty();
        if !self.override_roots {
            if let Some(load) = self.roots {
                roots = load()?;
            }
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
        let bad = || io::Error::other("Invalid TLS certificate bundle");
        let mut add = |pem: &[u8]| {
            roots
                .add_parsable_certificates(CertificateDer::pem_slice_iter(pem).flatten())
                .0
        };
        let entries = self
            .directories
            .iter()
            .filter_map(|dir| fs::read_dir(dir).ok())
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_file());
        for path in self.files.iter().cloned().chain(entries) {
            if !fs::read(path).is_ok_and(|pem| add(&pem) > 0) && env::var_os("DEBUG").is_some() {
                eprintln!("rustwright: skipping unreadable or empty CA file");
            }
        }
        if let Some(pem) = &self.extra_pem {
            if add(pem.as_bytes()) == 0 {
                return Err(bad());
            }
        }
        if roots.is_empty() {
            return Err(bad());
        }
        Ok(roots)
    }
}

#[derive(Debug)]
struct IgnoreChain(crypto::WebPkiSupportedAlgorithms);

impl ServerCertVerifier for IgnoreChain {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let mut encoded = spki(cert)?;
        let mut sequence = field(&mut encoded, 48).ok_or(CertificateError::BadEncoding)?;
        let id = field(&mut sequence, 48).ok_or(CertificateError::BadEncoding)?;
        let key = field(&mut sequence, 3)
            .and_then(|bits| bits.strip_prefix(&[0]))
            .filter(|key| !key.is_empty() && sequence.is_empty())
            .ok_or(CertificateError::BadEncoding)?;
        let valid = self
            .0
            .mapping
            .iter()
            .filter(|(scheme, _)| *scheme == sig.scheme)
            .flat_map(|(_, algs)| algs.iter())
            .any(|alg| {
                alg.public_key_alg_id().as_ref() == id
                    && alg.verify_signature(key, msg, sig.signature()).is_ok()
            });
        if !valid {
            return Err(CertificateError::BadSignature.into());
        }
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        crypto::verify_tls13_signature_with_raw_key(msg, &spki(cert)?.into(), sig, &self.0)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

type ConfigKey = (bool, Option<usize>);
#[derive(Default)]
pub(super) struct Tls {
    pub trust: Trust,
    pub identities: Vec<Identity>,
    cache: Mutex<HashMap<ConfigKey, Arc<ClientConfig>>>,
}

impl Tls {
    pub fn new(trust: Trust, identities: Vec<Identity>) -> Self {
        Self {
            trust,
            identities,
            ..Self::default()
        }
    }
    pub fn identity(&self, url: &Url) -> Option<usize> {
        self.identities
            .iter()
            .position(|(origin, _)| crate::api_request::same_origin(origin, url))
    }
    async fn config(&self, key: ConfigKey) -> io::Result<Arc<ClientConfig>> {
        if let Some(config) = self.cache.lock().unwrap().get(&key) {
            return Ok(config.clone());
        }
        let trust = self.trust.clone();
        let identity = key.1.map(|i| self.identities[i].1.clone());
        let config = tokio::task::spawn_blocking(move || -> io::Result<_> {
            let provider = crypto::ring::default_provider();
            let algorithms = provider.signature_verification_algorithms;
            let builder = ClientConfig::builder_with_provider(Arc::new(provider))
                .with_safe_default_protocol_versions()
                .map_err(io::Error::other)?;
            let builder = if key.0 {
                builder
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(IgnoreChain(algorithms)))
            } else {
                builder.with_root_certificates(trust.load()?)
            };
            let mut config = if let Some(load) = identity {
                let (cert, key) = load().map_err(|e| {
                    io::Error::other(format!("Failed to load client certificate: {e}"))
                })?;
                let identity = client_certificate(builder.crypto_provider(), &cert, &key)?;
                builder.with_client_cert_resolver(Arc::new(SingleCertAndKey::from(identity)))
            } else {
                builder.with_no_client_auth()
            };
            config.alpn_protocols.push(b"http/1.1".to_vec());
            Ok(Arc::new(config))
        })
        .await??;
        Ok(self
            .cache
            .lock()
            .unwrap()
            .entry(key)
            .or_insert(config)
            .clone())
    }

    pub async fn wrap(
        &self,
        io: Socket,
        name: &str,
        key: ConfigKey,
    ) -> io::Result<(Socket, Value)> {
        let server = ServerName::try_from(name.to_owned())
            .map_err(|_| io::Error::other("Invalid TLS server name"))?;
        let stream = TlsConnector::from(self.config(key).await?)
            .connect(server, io)
            .await
            .map_err(|e| io::Error::other(format!("TLS handshake failed: {e}")))?;
        let session = stream.get_ref().1;
        let mut info = session
            .peer_certificates()
            .and_then(|chain| leaf(chain.first()?.as_ref()))
            .unwrap_or_else(|| json!({}));
        info["protocol"] = json!(match session.protocol_version() {
            Some(ProtocolVersion::TLSv1_3) => "TLSv1.3",
            Some(ProtocolVersion::TLSv1_2) => "TLSv1.2",
            _ => "unknown",
        });
        Ok((Box::new(stream), info))
    }
}

// Consume one definite-length DER field. The caller fixes the depth.
fn field<'a>(bytes: &mut &'a [u8], tag: u8) -> Option<&'a [u8]> {
    let (&kind, rest) = bytes.split_first()?;
    if kind != tag {
        return None;
    }
    let (&n, mut rest) = rest.split_first()?;
    let len = if n < 128 {
        n as usize
    } else {
        let count = (n & 127) as usize;
        if !(1..=4).contains(&count) || *rest.first()? == 0 {
            return None;
        }
        let (size, tail) = rest.split_at_checked(count)?;
        rest = tail;
        let len = size
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
        if len < 128 {
            return None;
        }
        len
    };
    let (value, tail) = rest.split_at_checked(len)?;
    *bytes = tail;
    Some(value)
}

fn cn(mut name: &[u8]) -> Option<String> {
    while !name.is_empty() {
        let mut set = field(&mut name, 49)?;
        while !set.is_empty() {
            let mut pair = field(&mut set, 48)?;
            if field(&mut pair, 6)? == [85, 4, 3] {
                let tag = *pair.first()?;
                let text = field(&mut pair, tag)?;
                return match tag {
                    30 if text.len() % 2 == 0 => {
                        let units: Vec<_> = text
                            .chunks_exact(2)
                            .map(|p| u16::from_be_bytes([p[0], p[1]]))
                            .collect();
                        Some(String::from_utf16_lossy(&units))
                    }
                    20 => Some(text.iter().copied().map(char::from).collect()),
                    _ => Some(String::from_utf8_lossy(text).into_owned()),
                };
            }
        }
    }
    None
}

fn time(input: &mut &[u8]) -> Option<i64> {
    let tag = *input.first()?;
    let bytes = field(input, tag)?.strip_suffix(b"Z")?;
    if !matches!((tag, bytes.len()), (23, 12) | (24, 14)) || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let s = std::str::from_utf8(bytes).ok()?;
    let (year, rest) = s.split_at(s.len() - 10);
    let mut y = year.parse::<i64>().ok()?;
    if tag == 23 {
        y += if y < 50 { 2000 } else { 1900 };
    }
    let part = |i: usize| rest[i..i + 2].parse::<i64>().ok();
    crate::cookies::request::timestamp(
        y,
        (part(0)? as usize).checked_sub(1)?,
        part(2)?,
        part(4)?,
        part(6)?,
        part(8)?,
    )
}

fn names(mut der: &[u8]) -> Option<&[u8]> {
    let mut cert = field(&mut der, 48)?;
    let mut tbs = field(&mut cert, 48)?;
    if tbs.first() == Some(&160) {
        field(&mut tbs, 160)?;
    }
    field(&mut tbs, 2)?;
    field(&mut tbs, 48)?;
    Some(tbs)
}

// WebPKI requires v3 certificates. Even with chain checks disabled the peer
// must prove possession of the leaf key, including for X.509 v1.
fn spki(der: &[u8]) -> Result<&[u8], Error> {
    let mut tbs = names(der).ok_or(CertificateError::BadEncoding)?;
    for _ in 0..3 {
        field(&mut tbs, 48).ok_or(CertificateError::BadEncoding)?;
    }
    let start = tbs;
    field(&mut tbs, 48).ok_or(CertificateError::BadEncoding)?;
    Ok(&start[..start.len() - tbs.len()])
}

fn leaf(der: &[u8]) -> Option<Value> {
    let mut tbs = names(der)?;
    let issuer = cn(field(&mut tbs, 48)?);
    let mut dates = field(&mut tbs, 48)?;
    let from = time(&mut dates)?;
    let to = time(&mut dates)?;
    let subject = cn(field(&mut tbs, 48)?);
    let mut info = json!({"validFrom":from,"validTo":to});
    if let Some(s) = issuer {
        info["issuer"] = json!(s);
    }
    if let Some(s) = subject {
        info["subjectName"] = json!(s);
    }
    Some(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_der() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let pem = |label: &str, der: &[u8]| {
            format!(
                "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
                STANDARD.encode(der)
            )
            .into_bytes()
        };
        // PKCS#8 Ed25519 with a fresh seed.
        let provider = crypto::ring::default_provider();
        let mut private =
            b"\x30\x2e\x02\x01\0\x30\x05\x06\x03\x2b\x65\x70\x04\x22\x04\x20".to_vec();
        private.resize(48, 0);
        crate::fill_random(&mut private[16..]).unwrap();
        let key_pem = pem("PRIVATE KEY", &private);
        let key = provider
            .key_provider
            .load_private_key(PrivateKeyDer::Pkcs8(private.into()))
            .unwrap();
        let public = key.public_key().unwrap();
        // A v1 certificate has no explicit version. Only the signature is a placeholder.
        let mut bytes = b"\x30\x81\0\x30\0\x02\x01\x01".to_vec();
        let algorithm = b"\x30\x05\x06\x03\x2b\x65\x70";
        let name = b"\x30\x0c1\x0a0\x08\x06\x03U\x04\x03\x0c\x01a";
        bytes.extend(algorithm);
        bytes.extend(name);
        bytes.extend(b"\x30\x20\x17\r700101000000Z\x18\x0f20500101000000Z");
        bytes.extend(name);
        bytes.extend_from_slice(public.as_ref());
        let key_end = bytes.len();
        bytes[4] = (bytes.len() - 5) as u8;
        bytes.extend(algorithm);
        bytes.extend([3, 65, 0]);
        bytes.extend([1; 64]);
        bytes[2] = (bytes.len() - 3) as u8;
        assert_eq!(spki(&bytes).unwrap(), public.as_ref());
        assert_eq!(leaf(&bytes).unwrap()["validFrom"], 0);
        client_certificate(&provider, &pem("CERTIFICATE", &bytes), &key_pem).unwrap();
        let mut mismatch = bytes.clone();
        mismatch[key_end - 1] ^= 1;
        let error =
            client_certificate(&provider, &pem("CERTIFICATE", &mismatch), &key_pem).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Failed to load client certificate: private key and certificate do not match"
        );
        for i in 0..bytes.len() {
            assert!(leaf(&bytes[..i]).is_none());
            assert!(spki(&bytes[..i]).is_err());
            for b in [0, 1, 31, 127, 128, 132, 255] {
                let mut wrong = bytes.clone();
                wrong[i] = b;
                let _ = leaf(&wrong);
                let _ = spki(&wrong);
            }
        }
        assert_eq!(
            cn(b"1\x0a0\x08\x06\x03U\x04\x03\x0c\x01a1\x0a0\x08\x06\x03U\x04\x03\x0c\x01b")
                .unwrap(),
            "a"
        );
    }
}
