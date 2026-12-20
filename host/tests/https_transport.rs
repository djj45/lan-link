//! Real TCP, certificate validation and WebSocket upgrades on a headless Host.
mod support;
use lan_control_host::{
    capabilities::CapabilityRegistry,
    file_transfer::FileTransferStore,
    pairing::PairingStore,
    screen_stream::ScreenStreamManager,
    server::{serve, AppState},
    transport::{CertificateFiles, LaunchOptions, Mode, Transport},
};
use std::{
    fs,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use support::SharedRecordingSink;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_rustls::{
    rustls::{pki_types::CertificateDer, ClientConfig, RootCertStore},
    TlsConnector,
};

struct Host {
    addr: SocketAddr,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
    sink: SharedRecordingSink,
}

impl Host {
    async fn start(db: PairingStore) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sink = SharedRecordingSink::default();
        let state = AppState::with_port_screen_and_files(
            db,
            CapabilityRegistry::with_defaults(),
            Box::new(sink.clone()),
            Arc::new(ScreenStreamManager::new_headless_for_test(Arc::new(
                Mutex::new(None),
            ))),
            FileTransferStore::new(std::env::temp_dir().join(format!(
                "lan-https-{}-{}",
                std::process::id(),
                addr.port()
            ))),
            addr.port(),
        );
        let task = tokio::spawn(serve(listener, state));
        Self { addr, task, sink }
    }
    async fn plain(&self, path: &str, extra: &str, body: &str) -> (u16, Vec<u8>) {
        request(
            TcpStream::connect(self.addr).await.unwrap(),
            self.addr,
            path,
            extra,
            body,
        )
        .await
    }
    async fn token(&self) -> String {
        let (code, body) = self.plain("/host", "", "").await;
        assert_eq!(code, 200);
        String::from_utf8(body)
            .unwrap()
            .split_once("name=\"console-token\" content=\"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap()
            .to_owned()
    }
    async fn change(&self, mode: &str) -> serde_json::Value {
        let header = format!(
            "Origin: http://{}\r\nX-Console-Token: {}\r\n",
            self.addr,
            self.token().await
        );
        let (code, body) = self
            .plain(
                "/api/host/mode",
                &header,
                &serde_json::json!({"mode":mode}).to_string(),
            )
            .await;
        assert_eq!(code, 200);
        serde_json::from_slice(&body).unwrap()
    }
    async fn root(&self) -> Vec<u8> {
        let (code, body) = self
            .plain(
                "/api/host/ca",
                &format!("X-Console-Token: {}\r\n", self.token().await),
                "",
            )
            .await;
        assert_eq!(code, 200);
        body
    }
    async fn tls(
        &self,
        ca: &[u8],
        name: &'static str,
    ) -> std::io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(ca.to_vec())).unwrap();
        let config = ClientConfig::builder_with_provider(Arc::new(
            tokio_rustls::rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        let stream = TcpStream::connect(self.addr).await?;
        TlsConnector::from(Arc::new(config))
            .connect(name.try_into().unwrap(), stream)
            .await
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.task.abort();
        assert!(self.sink.snapshot().is_empty());
    }
}

async fn request(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    addr: impl std::fmt::Display,
    path: &str,
    extra: &str,
    body: &str,
) -> (u16, Vec<u8>) {
    let method = if body.is_empty() { "GET" } else { "POST" };
    stream.write_all(format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    timeout(Duration::from_secs(3), stream.read_to_end(&mut raw))
        .await
        .unwrap()
        .unwrap();
    let boundary = raw.windows(4).position(|b| b == b"\r\n\r\n").unwrap();
    let status = std::str::from_utf8(&raw[..boundary])
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, raw.split_off(boundary + 4))
}

#[tokio::test]
async fn http_remote_is_bound_to_the_listener_and_disallows_cross_origin_browser_requests() {
    let host = Host::start(PairingStore::new()).await;
    let origin = format!("Origin: http://{}\r\n", host.addr);
    assert_eq!(host.plain("/api/session/epoch", &origin, "").await.0, 200);
    for headers in [
        "Origin: null\r\n".to_string(),
        "Origin: http://other.invalid\r\n".to_string(),
        format!("Origin: https://{}\r\n", host.addr),
        format!("{origin}{origin}"),
        format!("Host: {}\r\n", host.addr),
    ] {
        for path in ["/", "/api/session/epoch", "/ws"] {
            assert_eq!(host.plain(path, &headers, "").await.0, 403);
        }
    }
    for name in [
        "unrelated.test".into(),
        format!("unrelated.test:{}", host.addr.port()),
        format!("{}:80", host.addr),
        format!("127.0.0.2:{}", host.addr.port()),
    ] {
        let stream = TcpStream::connect(host.addr).await.unwrap();
        assert_eq!(request(stream, &name, "/", "", "").await.0, 403);
    }
    let mut stream = TcpStream::connect(host.addr).await.unwrap();
    let name = format!("localhost:{}", host.addr.port());
    let get = format!(
        "GET / HTTP/1.1\r\nHost: {name}\r\nOrigin: http://{name}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(get.as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    let head = reply.split_once("\r\n\r\n").unwrap().0.to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 200"));
    for directive in [
        "x-frame-options: deny",
        "referrer-policy: no-referrer",
        "x-content-type-options: nosniff",
        "cache-control: no-store",
        "content-security-policy:",
        "frame-ancestors 'none'",
        "object-src 'none'",
        "base-uri 'none'",
        "script-src 'self' 'wasm-unsafe-eval'",
        &format!("connect-src 'self' ws://{name};"),
    ] {
        assert!(head.contains(directive), "Missing {directive}");
    }
}

#[tokio::test]
async fn secure_mode_serves_only_verified_https_and_keeps_the_console_local() {
    let host = Host::start(PairingStore::new()).await;
    assert_eq!(host.plain("/", "", "").await.0, 200);
    let status = host.change("https").await;
    assert_eq!(status["mode"], "https");
    let ca = host.root().await;
    for url in [
        "/",
        "/api/health",
        "/api/session/epoch",
        "/vendor/lan-crypto/lan_crypto_bg.wasm",
        "/vendor/lan-crypto/lan_crypto_simd.wasm",
        "/ws",
    ] {
        assert_eq!(
            host.plain(url, "X-Forwarded-Proto: https\r\n", "").await.0,
            403
        );
    }
    assert!(host.tls(&ca, "other.invalid").await.is_err());
    let secure = host.tls(&ca, "127.0.0.1").await.unwrap();
    assert_eq!(
        secure.get_ref().1.protocol_version(),
        Some(tokio_rustls::rustls::ProtocolVersion::TLSv1_3)
    );
    let (status, body) = request(secure, host.addr, "/", "", "").await;
    assert_eq!(status, 200);
    assert!(String::from_utf8(body)
        .unwrap()
        .contains("/assets/bootstrap.js"));
    for path in ["/host", "/api/host/ca", "/api/host/status"] {
        let stream = host.tls(&ca, "127.0.0.1").await.unwrap();
        let header = format!("X-Console-Token: {}\r\n", host.token().await);
        assert_eq!(request(stream, host.addr, path, &header, "").await.0, 403);
    }
    let forged = host.tls(&ca, "127.0.0.1").await.unwrap();
    assert_eq!(
        request(
            forged,
            host.addr,
            "/api/session/epoch",
            "Origin: http://unrelated.test\r\n",
            ""
        )
        .await
        .0,
        403
    );
    for hostname in [format!("{}:443", host.addr), "unrelated.test".into()] {
        let stream = host.tls(&ca, "127.0.0.1").await.unwrap();
        assert_eq!(request(stream, hostname, "/", "", "").await.0, 403);
    }
    host.change("http").await;
    assert!(host.tls(&ca, "127.0.0.1").await.is_err());
    assert_eq!(host.plain("/", "", "").await.0, 200);
}

#[tokio::test]
async fn supplied_pem_identity_uses_only_the_configured_authority_and_never_exports_a_ca() {
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
    use time::OffsetDateTime;
    let dir = std::env::temp_dir().join(format!("lan-control-pem-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let config = dir.join("config.json");
    let files = CertificateFiles {
        host: "office.example.test".into(),
        chain: dir.join("leaf.pem"),
        key: dir.join("private.pem"),
    };
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let root = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec![files.host.clone()]).unwrap();
    let write = |params: CertificateParams| {
        fs::write(&files.chain, params.signed_by(&key, &root).unwrap().pem()).unwrap()
    };
    let load = |files: CertificateFiles| {
        Transport::load(
            &config,
            LaunchOptions {
                mode: Some(Mode::Https),
                certificate: Some(files),
                local_certificate: false,
            },
        )
    };
    write(leaf.clone());
    fs::write(&files.key, KeyPair::generate().unwrap().serialize_pem()).unwrap();
    assert!(load(files.clone()).is_err());
    fs::write(&files.key, key.serialize_pem()).unwrap();
    for bad in [
        "other.example.test",
        "office.example.test:9845",
        "foo@example.test",
        "office.example.test/",
    ] {
        assert!(load(CertificateFiles {
            host: bad.into(),
            ..files.clone()
        })
        .is_err());
    }
    let mut expired = leaf.clone();
    expired.not_after = OffsetDateTime::now_utc() - time::Duration::days(2);
    write(expired);
    assert!(load(files.clone()).is_err());
    assert!(!config.exists());
    write(leaf);
    let policy = load(files.clone()).unwrap();
    let stored = fs::read_to_string(&config).unwrap();
    assert!(!stored.contains("PRIVATE KEY"));
    let host = Host::start(PairingStore::new().with_transport(policy)).await;
    let status = host.change("https").await;
    assert_eq!(status["tls"]["source"], "external");
    assert_eq!(status["tls"]["host"], "office.example.test");
    assert_eq!(status["nics"].as_array().unwrap().len(), 1);
    assert!(status["nics"][0]["pairingUrl"]
        .as_str()
        .unwrap()
        .starts_with("https://office.example.test:"));
    assert!(!status.to_string().contains("private.pem"));
    assert_eq!(
        host.plain(
            "/api/host/ca",
            &format!("X-Console-Token: {}\r\n", host.token().await),
            ""
        )
        .await
        .0,
        404
    );
    let tls = host.tls(root.der(), "office.example.test").await.unwrap();
    let name = format!("office.example.test:{}", host.addr.port());
    assert_eq!(
        request(tls, &name, "/", &format!("Origin: https://{name}\r\n"), "")
            .await
            .0,
        200
    );
    let tls = host.tls(root.der(), "office.example.test").await.unwrap();
    assert_eq!(request(tls, host.addr, "/", "", "").await.0, 403);
    drop(host);
    assert_eq!(
        Transport::load(&config, Default::default()).unwrap().mode(),
        Mode::Https
    );
    fs::remove_file(&files.key).unwrap();
    assert!(Transport::load(&config, Default::default()).is_err());
    assert_eq!(fs::read_to_string(&config).unwrap(), stored);
    fs::remove_dir_all(dir).unwrap();
}
