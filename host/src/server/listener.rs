//! Select the LAN protocol before parsing any HTTP. The only plaintext
//! exception in HTTPS mode is the loopback-only management surface.
use super::{build_router, is_loopback_peer, AppState};
use crate::transport::{Mode, Policy};
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Router,
};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    time::timeout,
};
use tower::ServiceExt;

const START_TIMEOUT: Duration = Duration::from_secs(8);

// Added only by a successful TLS handshake. Never infer TLS from headers.
#[derive(Clone)]
pub(super) struct TlsAuthority(String);

#[derive(Clone, Copy)]
struct LocalEndpoint(SocketAddr);

pub async fn serve(listener: TcpListener, state: Arc<AppState>) -> io::Result<()> {
    let policies = state
        .pairing
        .lock()
        .expect("pairing lock")
        .transport
        .subscribe();
    let router = build_router(state);
    let remote = Arc::new(Semaphore::new(256));
    let local = Arc::new(Semaphore::new(64));
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(connection) => connection,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(error) => {
                eprintln!("Cannot accept a new connection ({error}), retrying");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let slots = if is_loopback_peer(peer) {
            &local
        } else {
            &remote
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let mut changes = policies.clone();
        let policy = changes.borrow_and_update().clone();
        let router = router.clone();
        let Ok(local_addr) = stream.local_addr() else {
            continue;
        };
        tokio::spawn(async move {
            let _permit = permit;
            let _ = stream.set_nodelay(true);
            if is_loopback_peer(peer) {
                let mut prefix = [0];
                if !matches!(
                    timeout(START_TIMEOUT, stream.peek(&mut prefix)).await,
                    Ok(Ok(1))
                ) {
                    return;
                }
                if prefix[0] != 0x16 {
                    // Console mode switches must be able to finish their response.
                    // Every Remote request is separately checked by the guard.
                    http(stream, peer, local_addr, router, None).await;
                    return;
                }
            }
            tokio::select! {
                biased;
                _ = changes.changed() => (),
                _ = serve_remote(stream, peer, local_addr, policy, router) => (),
            }
        });
    }
}

async fn serve_remote(
    stream: TcpStream,
    peer: SocketAddr,
    local_addr: SocketAddr,
    policy: Arc<Policy>,
    router: Router,
) {
    if policy.mode() == Mode::Http {
        http(stream, peer, local_addr, router, None).await;
        return;
    }
    let SocketAddr::V4(local) = local_addr else {
        return;
    };
    let Ok(acceptor) = policy.acceptor(*local.ip()) else {
        return;
    };
    let host = policy
        .external_host()
        .map(str::to_owned)
        .unwrap_or_else(|| local.ip().to_string());
    let authority = if local.port() == 443 {
        host
    } else {
        format!("{host}:{}", local.port())
    };
    if let Ok(Ok(tls)) = timeout(START_TIMEOUT, acceptor.accept(stream)).await {
        http(tls, peer, local_addr, router, Some(TlsAuthority(authority))).await;
    }
}

async fn http(
    socket: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    peer: SocketAddr,
    local_addr: SocketAddr,
    router: Router,
    tls: Option<TlsAuthority>,
) {
    let service = service_fn(move |mut request: hyper::Request<hyper::body::Incoming>| {
        request.extensions_mut().insert(ConnectInfo(peer));
        request.extensions_mut().insert(LocalEndpoint(local_addr));
        if let Some(authority) = tls.clone() {
            request.extensions_mut().insert(authority);
        }
        router.clone().oneshot(request)
    });
    let _ = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(15))
        .serve_connection(TokioIo::new(socket), service)
        .with_upgrades()
        .await;
}

// HTTP QR links use an IP literal. Build the browser policy only from the
// accepted TCP address (or the configured TLS identity), never a forwarded host.
fn remote_authority(request: &Request, tls: Option<&TlsAuthority>) -> Option<String> {
    let headers = request.headers();
    if headers.get_all(header::HOST).iter().count() > 1
        || headers.get_all(header::ORIGIN).iter().count() > 1
    {
        return None;
    }
    let local = request.extensions().get::<LocalEndpoint>();
    // Direct Router calls (no network listener) may omit Host. They cannot
    // supply an Origin or contribute a host name to the response policy.
    if local.is_none() && tls.is_none() && !headers.contains_key(header::ORIGIN) {
        return Some(String::new());
    }
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let (scheme, expected) = if let Some(TlsAuthority(expected)) = tls {
        let candidate = if !expected.contains(':') {
            host.strip_suffix(":443").unwrap_or(host)
        } else {
            host
        };
        if !candidate.eq_ignore_ascii_case(expected) {
            return None;
        }
        ("https", expected.clone())
    } else {
        let LocalEndpoint(addr) = local?;
        let mut name = match addr {
            SocketAddr::V4(v4) => v4.ip().to_string(),
            SocketAddr::V6(v6) => format!("[{}]", v6.ip()),
        };
        if addr.ip().is_loopback() && host.split(':').next()?.eq_ignore_ascii_case("localhost") {
            name = "localhost".into();
        }
        let authority = if addr.port() == 80 {
            name
        } else {
            format!("{name}:{}", addr.port())
        };
        let candidate = if addr.port() == 80 {
            host.strip_suffix(":80").unwrap_or(host)
        } else {
            host
        };
        if !candidate.eq_ignore_ascii_case(&authority) {
            return None;
        }
        ("http", authority)
    };
    if let Some(origin) = headers.get(header::ORIGIN) {
        if origin != format!("{scheme}://{expected}").as_str() {
            return None;
        }
    }
    Some(expected)
}

pub(super) async fn guard(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    let mut changes = state
        .pairing
        .lock()
        .expect("pairing lock")
        .transport
        .subscribe();
    let mode = changes.borrow_and_update().mode();
    let actual = request.extensions().get::<TlsAuthority>();
    let deny = || (StatusCode::FORBIDDEN, "wrong_transport").into_response();
    if (mode == Mode::Https) != actual.is_some() {
        return deny();
    }
    let Some(host) = remote_authority(&request, actual) else {
        return deny();
    };

    let mut response = tokio::select! {
        biased;
        _ = changes.changed() => return deny(),
        response = next.run(request) => response,
    };
    let h = response.headers_mut();
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let socket = if host.is_empty() {
        String::new()
    } else if mode == Mode::Https {
        format!(" wss://{host}")
    } else {
        format!(" ws://{host}")
    };
    let csp = format!(
        "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; \
         connect-src 'self'{socket}; style-src 'self'; \
         img-src 'self' blob: data:; media-src 'self' blob:; object-src 'none'; \
         frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        csp.parse().expect("validated Remote authority"),
    );
    response
}
