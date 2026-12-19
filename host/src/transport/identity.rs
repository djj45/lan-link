//! The offline root signs one constrained intermediate. Its signing key is
//! dropped before anything is persisted. Only the public root is exported.
use super::{invalid, CertificateFiles};
use crate::crypto::{base64url_decode, base64url_encode, hex_encode, random_bytes, sha256};
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, CidrSubnet, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    NameConstraints,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io,
    net::Ipv4Addr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use time::OffsetDateTime;
use tokio_rustls::{
    rustls::{
        client::WebPkiServerVerifier,
        crypto::aws_lc_rs,
        pki_types::{
            pem::PemObject, CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime,
        },
        version::TLS13,
        RootCertStore, ServerConfig,
    },
    TlsAcceptor,
};
use zeroize::{ZeroizeOnDrop, Zeroizing};

#[derive(Clone, Serialize, Deserialize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub(super) struct SavedAuthority {
    root: String,
    issuer: String,
    issuer_key: String,
}

fn ca_params(name: &str, depth: u8) -> CertificateParams {
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, name);
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(depth));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.not_before = OffsetDateTime::now_utc() - time::Duration::days(1);
    params.not_after = OffsetDateTime::now_utc() + time::Duration::days(3650);
    params
}

impl SavedAuthority {
    pub(super) fn generate() -> io::Result<Self> {
        let id = hex_encode(&random_bytes::<6>());
        let root = CertifiedIssuer::self_signed(
            ca_params(&format!("LAN Control Root {id}"), 1),
            KeyPair::generate().map_err(invalid)?,
        )
        .map_err(invalid)?;
        let mut params = ca_params(&format!("LAN Control Local IP {id}"), 0);
        params.use_authority_key_identifier_extension = true;
        // Limit the retained signer to local addresses. A reserved DNS suffix
        // prevents the absence of a DNS subtree from permitting all names.
        let mut allowed = vec![GeneralSubtree::DnsName(format!("{id}.lan-control.invalid"))];
        for (network, bits) in [
            ([10, 0, 0, 0], 8),
            ([172, 16, 0, 0], 12),
            ([192, 168, 0, 0], 16),
            ([127, 0, 0, 1], 32),
        ] {
            allowed.push(GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix(
                network, bits,
            )));
        }
        params.name_constraints = Some(NameConstraints {
            permitted_subtrees: allowed,
            excluded_subtrees: vec![],
        });
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let key = KeyPair::generate().map_err(invalid)?;
        let issuer = params.signed_by(&key, &root).map_err(invalid)?;
        let private = Zeroizing::new(key.serialize_der());
        Ok(Self {
            root: base64url_encode(root.der()),
            issuer: base64url_encode(issuer.der()),
            issuer_key: base64url_encode(&private),
        })
    }

    pub(super) fn load(&self) -> io::Result<LocalAuthority> {
        let decode = |text: &str| {
            base64url_decode(text).map_err(|_| io::Error::other("invalid local TLS identity"))
        };
        let root = CertificateDer::from(decode(&self.root)?);
        let intermediate = CertificateDer::from(decode(&self.issuer)?);
        let key_der = Zeroizing::new(decode(&self.issuer_key)?);
        let key = KeyPair::try_from(key_der.as_slice()).map_err(invalid)?;
        let signer = Issuer::from_ca_cert_der(&intermediate, key).map_err(invalid)?;
        let mut roots = RootCertStore::empty();
        roots.add(root.clone()).map_err(invalid)?;
        let verifier = WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::new(aws_lc_rs::default_provider()),
        )
        .build()
        .map_err(invalid)?;
        let identity = LocalAuthority {
            fingerprint: hex_encode(&sha256(&root)).to_uppercase(),
            root,
            intermediate,
            signer,
            verifier,
            cache: Mutex::new(HashMap::new()),
        };
        // Verify the saved chain and private key before publishing an HTTPS QR.
        identity.acceptor(Ipv4Addr::LOCALHOST)?;
        Ok(identity)
    }
}

pub(super) struct LocalAuthority {
    pub(super) fingerprint: String,
    pub(super) root: CertificateDer<'static>,
    intermediate: CertificateDer<'static>,
    signer: Issuer<'static, KeyPair>,
    verifier: Arc<WebPkiServerVerifier>,
    cache: Mutex<HashMap<Ipv4Addr, (Instant, TlsAcceptor)>>,
}

impl LocalAuthority {
    pub(super) fn acceptor(&self, ip: Ipv4Addr) -> io::Result<TlsAcceptor> {
        use tokio_rustls::rustls::client::danger::ServerCertVerifier;
        if !ip.is_private() && ip != Ipv4Addr::LOCALHOST {
            return Err(io::Error::other("HTTPS requires a private LAN address"));
        }
        let mut cache = self.cache.lock().expect("certificate cache");
        if let Some((until, acceptor)) = cache.get(&ip) {
            if *until > Instant::now() {
                return Ok(acceptor.clone());
            }
        }
        // Only the actual local socket address can select a certificate.
        // Never use the Host header or untrusted SNI as a signing request.
        let mut params = CertificateParams::new(vec![ip.to_string()]).map_err(invalid)?;
        params.distinguished_name = DistinguishedName::new();
        // The IP is already encoded as an iPAddress SAN. Repeating it as
        // a common name makes some validators treat it as a DNS name.
        params
            .distinguished_name
            .push(DnType::OrganizationName, "LAN Control");
        params.use_authority_key_identifier_extension = true;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let now = OffsetDateTime::now_utc();
        params.not_before = now - time::Duration::days(1);
        params.not_after = now + time::Duration::days(30);
        let key = KeyPair::generate().map_err(invalid)?;
        let leaf = params.signed_by(&key, &self.signer).map_err(invalid)?;
        self.verifier
            .verify_server_cert(
                leaf.der(),
                std::slice::from_ref(&self.intermediate),
                &ServerName::IpAddress(ip.into()),
                &[],
                UnixTime::now(),
            )
            .map_err(invalid)?;
        let tls = server_config(
            vec![leaf.der().clone(), self.intermediate.clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )?;
        if cache.len() >= 16 {
            cache.clear();
        }
        cache.insert(
            ip,
            (Instant::now() + Duration::from_secs(24 * 3600), tls.clone()),
        );
        Ok(tls)
    }
}

pub(super) struct SuppliedCertificate {
    pub(super) host: String,
    pub(super) fingerprint: String,
    pub(super) tls: TlsAcceptor,
}

impl SuppliedCertificate {
    pub(super) fn load(files: &CertificateFiles) -> io::Result<Self> {
        let name = ServerName::try_from(files.host.as_str()).map_err(invalid)?;
        if files.host.ends_with('.')
            || files.host.len() > 253
            || !files
                .host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return Err(io::Error::other("expected a DNS name or IPv4 address"));
        }
        let chain = CertificateDer::pem_file_iter(&files.chain)
            .map_err(invalid)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(invalid)?;
        let key = PrivateKeyDer::from_pem_file(&files.key).map_err(invalid)?;
        let leaf = chain
            .first()
            .ok_or_else(|| io::Error::other("no TLS certificate in PEM"))?;
        webpki::EndEntityCert::try_from(leaf)
            .map_err(invalid)?
            .verify_is_valid_for_subject_name(&name)
            .map_err(invalid)?;
        for cert in &chain {
            let (_, parsed) = x509_parser::parse_x509_certificate(cert).map_err(invalid)?;
            if !parsed.validity().is_valid() {
                return Err(io::Error::other("certificate outside validity period"));
            }
        }
        Ok(Self {
            host: files.host.to_lowercase(),
            fingerprint: hex_encode(&sha256(leaf)).to_uppercase(),
            tls: server_config(chain, key)?,
        })
    }
}

fn server_config(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> io::Result<TlsAcceptor> {
    let mut config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_protocol_versions(&[&TLS13])
        .map_err(invalid)?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(invalid)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}
