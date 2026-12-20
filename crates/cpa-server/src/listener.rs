//! The API listener (Go internal/api/server.go `Start`): plain HTTP, or HTTPS when
//! `server.tls.enable` is set, with `server.tls.cert` and `server.tls.key` loaded once at
//! startup.
//!
//! On shutdown Go closes the server at once (`Server.Stop` calls `http.Server.Close`,
//! documented "without graceful draining"), so the caller simply drops the future.
//! Go v8.1's `server.shutdown-timeout` (73b86c7f) drains first: see [`serve_draining`].

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use btls::ssl::{AlpnError, Ssl, SslAcceptor, SslFiletype, SslMethod, select_next_proto};
use cpa_core::config::Config;
use socket2::{Domain, Socket, Type};
use tokio::net::{TcpListener, TcpStream};

/// Binds like Go's `net.Listen("tcp", host:port)`. An empty host is one dual-stack socket
/// on `[::]` with `IPV6_V6ONLY` cleared, falling back to `0.0.0.0` only when the host has
/// no usable IPv6. Other errors, such as the port being in use, are returned.
pub fn bind(host: &str, port: u16) -> io::Result<std::net::TcpListener> {
    if !host.is_empty() {
        let listener = std::net::TcpListener::bind((host, port))?;
        listener.set_nonblocking(true)?;
        return Ok(listener);
    }
    match listen(Domain::IPV6, SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)), true) {
        Err(e) if no_ipv6(&e) => listen(Domain::IPV4, SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)), false),
        other => other,
    }
}

/// The host has no usable IPv6: the address family is unsupported or `::` cannot be
/// assigned. Windows reports Winsock codes, not the C runtime's errno values.
fn no_ipv6(e: &io::Error) -> bool {
    #[cfg(not(windows))]
    const EAFNOSUPPORT: i32 = libc::EAFNOSUPPORT;
    #[cfg(windows)]
    const EAFNOSUPPORT: i32 = 10047; // WSAEAFNOSUPPORT
    e.kind() == io::ErrorKind::AddrNotAvailable || e.raw_os_error() == Some(EAFNOSUPPORT)
}

fn listen(domain: Domain, addr: SocketAddr, dual_stack: bool) -> io::Result<std::net::TcpListener> {
    let socket = Socket::new(domain, Type::STREAM, None)?;
    if dual_stack {
        socket.set_only_v6(false)?;
    }
    // Go sets SO_REUSEADDR except on Windows, where it would let another socket bind a
    // port already in use (net/sockopt_windows.go).
    #[cfg(not(windows))]
    socket.set_reuse_address(true)?;
    socket.bind(&addr.into())?;
    socket.listen(1024)?;
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

#[cfg(all(test, unix))]
#[test]
fn only_missing_ipv6_falls_back_to_ipv4() {
    assert!(no_ipv6(&io::Error::from_raw_os_error(libc::EAFNOSUPPORT)));
    assert!(no_ipv6(&io::Error::from_raw_os_error(libc::EADDRNOTAVAIL)));
    assert!(!no_ipv6(&io::Error::from_raw_os_error(libc::EADDRINUSE)));
    assert!(!no_ipv6(&io::Error::from_raw_os_error(libc::EACCES)));
}

/// ALPN offer in wire form, in Go's order (`NextProtos: {"h2", "http/1.1"}`); the
/// server's preference wins, as in Go's `negotiateALPN`.
const ALPN: &[u8] = b"\x02h2\x08http/1.1";

/// Go `muxSniffDeadline`: a connection must finish its handshake and send its first
/// byte within this.
const HANDSHAKE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// The configured TLS settings (`server.tls`, legacy `tls`).
fn tls_settings(cfg: &Config) -> (bool, String, String) {
    let tls = cfg.document.get("server").and_then(|s| s.get("tls"));
    let get = |k: &str| tls.and_then(|t| t.get(k));
    let text = |k: &str| {
        get(k)
            .and_then(serde_yaml_ng::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let enable = get("enable").and_then(serde_yaml_ng::Value::as_bool).unwrap_or(false);
    (enable, text("cert"), text("key"))
}

/// Go's TLS setup in `Server.Start`: `None` when `server.tls.enable` is off; an error,
/// worded as Go's, when the certificate or key path is empty or the pair does not load.
// ponytail: load failures carry BoringSSL's reason, not Go's `tls.LoadX509KeyPair`
// text; the "failed to start HTTPS server: " prefix and the startup abort match.
pub fn tls_acceptor(cfg: &Config) -> anyhow::Result<Option<Arc<SslAcceptor>>> {
    let (enable, cert, key) = tls_settings(cfg);
    if !enable {
        return Ok(None);
    }
    if cert.is_empty() || key.is_empty() {
        anyhow::bail!("failed to start HTTPS server: tls.cert or tls.key is empty");
    }
    let fail = |e: &dyn std::fmt::Display| anyhow::anyhow!("failed to start HTTPS server: {e}");
    let read = |path: &str| std::fs::read(path).map_err(|e| fail(&format!("open {path}: {e}")));
    // Read first so a missing file reports the path, as Go's os.ReadFile error does.
    read(&cert)?;
    read(&key)?;
    let mut builder = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls()).map_err(|e| fail(&e))?;
    builder.set_certificate_chain_file(&cert).map_err(|e| fail(&e))?;
    builder
        .set_private_key_file(&key, SslFiletype::PEM)
        .map_err(|e| fail(&e))?;
    builder
        .check_private_key()
        .map_err(|_| fail(&"tls: private key does not match public key"))?;
    // Go `negotiateALPN`: a client offering ALPN without a common protocol fails the
    // handshake with no_application_protocol; one offering none gets no protocol.
    builder.set_alpn_select_callback(|_, client| select_next_proto(ALPN, client).ok_or(AlpnError::ALERT_FATAL));
    Ok(Some(Arc::new(builder.build())))
}

/// Serves `app` on `listener` with the peer address as connect info, over TLS when
/// `tls` is set. Returns only if accepting fails for good; drop the future to stop.
/// RESP connections are closed, as Go does while management is disabled; see
/// [`serve_with_resp`].
pub async fn serve(listener: TcpListener, app: Router, tls: Option<Arc<SslAcceptor>>) -> std::io::Result<()> {
    serve_with_resp(listener, app, tls, None).await
}

/// [`serve`] with Go's protocol routing (protocol_multiplexer.go `routeMuxConnection`):
/// a TLS connection that negotiated `h2` goes to the HTTP/2 server and one that
/// negotiated `http/1.1` to the HTTP/1.1 server. Any other connection, plain or TLS
/// without ALPN, is sniffed: a RESP type prefix goes to the Redis protocol
/// (`management`'s usage queue, closed without it), anything else to HTTP/1.1, which
/// never speaks h2c. A connection must finish its handshake and send its first byte
/// within Go's 10 s sniff deadline.
pub async fn serve_with_resp(
    listener: TcpListener,
    app: Router,
    tls: Option<Arc<SslAcceptor>>,
    management: Option<Arc<crate::management::Management>>,
) -> std::io::Result<()> {
    serve_draining(
        listener,
        app,
        tls,
        management,
        std::future::pending::<tokio::time::Instant>(),
    )
    .await
}

/// What the server tells its connections: keep serving, drain, or close now.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Serving,
    Draining,
    Closing,
}

/// [`serve_with_resp`] that drains once `stop` resolves to a deadline, as Go v8.1's
/// `Server.Stop` with a positive `server.shutdown-timeout` (73b86c7f): the listener
/// closes, connections without a request in flight close (including ones still in TLS
/// or protocol detection), and each other HTTP connection finishes its requests and
/// closes. At the deadline every HTTP connection still open is closed, as Go's `Close`
/// after `Shutdown`, and the future returns. Upgraded connections (WebSockets) and RESP
/// connections are neither waited for nor closed, as Go does not track hijacked
/// connections. Once `stop` resolves it wins over any connection already waiting.
pub async fn serve_draining(
    listener: TcpListener,
    app: Router,
    tls: Option<Arc<SslAcceptor>>,
    management: Option<Arc<crate::management::Management>>,
    stop: impl std::future::Future<Output = tokio::time::Instant>,
) -> std::io::Result<()> {
    // Each HTTP connection holds a receiver until it ends; `closed` waits for them all.
    let (phase, _) = tokio::sync::watch::channel(Phase::Serving);
    tokio::pin!(stop);
    let deadline = loop {
        let accepted = tokio::select! {
            biased;
            deadline = &mut stop => break deadline,
            accepted = listener.accept() => accepted,
        };
        let (stream, peer) = match accepted {
            Ok(conn) => conn,
            // As axum's serve loop: connection errors are the peer's problem; anything
            // else (EMFILE) backs off.
            Err(e) if is_connection_error(&e) => continue,
            Err(e) => {
                tracing::error!("accept error: {e}");
                tokio::select! {
                    biased;
                    deadline = &mut stop => break deadline,
                    _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => continue,
                }
            }
        };
        go_socket_defaults(&stream);
        // Subscribed before the task starts, so a stop sent meanwhile still reaches it.
        let mut watcher = phase.subscribe();
        let (app, management, tls) = (app.clone(), management.clone(), tls.clone());
        let deadline = tokio::time::Instant::now() + HANDSHAKE_DEADLINE;
        tokio::spawn(async move {
            let Some(acceptor) = tls else {
                let mut first = [0u8; 1];
                let peeked = before_drain(&mut watcher, async {
                    matches!(tokio::time::timeout_at(deadline, stream.peek(&mut first)).await, Ok(Ok(n)) if n > 0)
                        .then_some(())
                });
                if peeked.await.is_none() {
                    return;
                }
                if crate::resp::is_resp_prefix(first[0]) {
                    drop(watcher);
                    if let Some(management) = management {
                        crate::resp::serve(stream, peer, management).await;
                    }
                    return;
                }
                return serve_connection(stream, peer, app, false, watcher).await;
            };
            let Some(mut tls) = before_drain(&mut watcher, handshake(&acceptor, stream, peer, deadline)).await else {
                return;
            };
            match tls.ssl().selected_alpn_protocol() {
                Some(b"h2") => return serve_connection(tls, peer, app, true, watcher).await,
                Some(b"http/1.1") => return serve_connection(tls, peer, app, false, watcher).await,
                _ => {}
            }
            let read = before_drain(&mut watcher, async {
                tokio::time::timeout_at(deadline, tokio::io::AsyncReadExt::read_u8(&mut tls))
                    .await
                    .ok()?
                    .ok()
            });
            let Some(first) = read.await else {
                return;
            };
            let io = Prefixed {
                first: Some(first),
                inner: tls,
            };
            if crate::resp::is_resp_prefix(first) {
                drop(watcher);
                if let Some(management) = management {
                    crate::resp::serve(io, peer, management).await;
                }
                return;
            }
            serve_connection(io, peer, app, false, watcher).await;
        });
    };
    drop(listener);
    let _ = phase.send(Phase::Draining);
    tokio::select! {
        biased;
        _ = phase.closed() => {}
        _ = tokio::time::sleep_until(deadline) => {
            let _ = phase.send(Phase::Closing);
            phase.closed().await;
        }
    }
    Ok(())
}

/// Runs a protocol-detection step (sniffing, the TLS handshake) unless the server starts
/// draining first: a connection that has sent no request yet then closes instead of
/// holding the drain until the handshake deadline, as Go's `Shutdown` closes new idle
/// connections. A drain already signalled wins over a ready step.
async fn before_drain<T>(
    watcher: &mut tokio::sync::watch::Receiver<Phase>,
    step: impl std::future::Future<Output = Option<T>>,
) -> Option<T> {
    tokio::select! {
        biased;
        Ok(()) = watcher.changed() => None,
        out = step => out,
    }
}

/// A stream whose first byte was already read for sniffing (Go `bufferedConn`).
struct Prefixed<I> {
    first: Option<u8>,
    inner: I,
}

impl<I: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for Prefixed<I> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if buf.remaining() > 0
            && let Some(byte) = this.first.take()
        {
            buf.put_slice(&[byte]);
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl<I: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for Prefixed<I> {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

fn is_connection_error(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{ConnectionAborted, ConnectionRefused, ConnectionReset};
    matches!(e.kind(), ConnectionRefused | ConnectionAborted | ConnectionReset)
}

/// Go's accepted TCP connections: `TCP_NODELAY` and keep-alive probes after 15 s idle,
/// every 15 s, 9 times (net `newTCPConn`, `defaultTCPKeepAlive*`).
fn go_socket_defaults(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    let interval = std::time::Duration::from_secs(15);
    let keepalive = socket2::TcpKeepalive::new().with_time(interval).with_interval(interval);
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
    let keepalive = keepalive.with_retries(9);
    let _ = socket2::SockRef::from(stream).set_tcp_keepalive(&keepalive);
}

/// The TLS handshake within Go's sniff deadline; failures close the connection.
async fn handshake(
    acceptor: &SslAcceptor,
    stream: TcpStream,
    peer: SocketAddr,
    deadline: tokio::time::Instant,
) -> Option<tokio_btls::SslStream<TcpStream>> {
    let ssl = Ssl::new(acceptor.context()).ok()?;
    let mut tls = tokio_btls::SslStream::new(ssl, stream).ok()?;
    match tokio::time::timeout_at(deadline, std::pin::Pin::new(&mut tls).accept()).await {
        Ok(Ok(())) => Some(tls),
        Ok(Err(e)) => {
            tracing::debug!(%peer, "TLS handshake error: {e}");
            None
        }
        Err(_) => {
            tracing::debug!(%peer, "TLS handshake timed out");
            None
        }
    }
}

/// Serves one connection as HTTP/2 or HTTP/1.1 (with upgrades, for WebSockets). The
/// HTTP/2 server keeps Go's defaults where they are visible to clients: 250 concurrent
/// streams and no extended CONNECT (x/net http2 `defaultMaxStreams`,
/// `disableExtendedConnectProtocol`).
// ponytail: other HTTP/2 settings (window sizes, frame and header-list limits) are
// hyper's defaults, not Go's.
async fn serve_connection<I>(io: I, peer: SocketAddr, app: Router, h2: bool, phase: tokio::sync::watch::Receiver<Phase>)
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    // Whether a request has reached the service yet; see `until_drained`.
    let served = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let service = {
        let served = served.clone();
        hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
            served.store(true, std::sync::atomic::Ordering::Release);
            req.extensions_mut().insert(axum::extract::ConnectInfo(peer));
            let mut app = app.clone();
            tower_service::Service::call(&mut app, req.map(axum::body::Body::new))
        })
    };
    let io = hyper_util::rt::TokioIo::new(io);
    let result = if h2 {
        let conn = hyper::server::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new())
            .max_concurrent_streams(250)
            .serve_connection(io, service);
        until_drained(conn, phase, &served, true, |c| c.graceful_shutdown()).await
    } else {
        let conn = hyper::server::conn::http1::Builder::new()
            .serve_connection(io, service)
            .with_upgrades();
        until_drained(conn, phase, &served, false, |c| c.graceful_shutdown()).await
    };
    if let Err(e) = result {
        tracing::trace!(%peer, "connection error: {e}");
    }
}

/// x/net http2 `goAwayTimeout`: how long a draining HTTP/2 connection that never served a
/// stream waits for the client to acknowledge the shutdown before it closes.
const GO_AWAY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// Runs `conn` to its end, or through a drain. A connection that has never served a
/// request closes: HTTP/1 at once (a partial first request is never dispatched), HTTP/2
/// after a GOAWAY and up to [`GO_AWAY_TIMEOUT`] for the client to acknowledge it, unless
/// it opens a stream meanwhile. A used connection refuses new requests (hyper's
/// `graceful_shutdown`), finishes and flushes the ones it has, and closes. A used, idle
/// HTTP/2 peer that never acknowledges the GOAWAY keeps its connection until the drain
/// deadline, so it can take the rest of the budget. At the deadline the connection closes
/// whatever it is doing. `phase` is held until the connection ends, which is what the
/// drain waits for.
async fn until_drained<C, E>(
    conn: C,
    mut phase: tokio::sync::watch::Receiver<Phase>,
    served: &std::sync::atomic::AtomicBool,
    h2: bool,
    shutdown: impl FnOnce(std::pin::Pin<&mut C>),
) -> Result<(), E>
where
    C: std::future::Future<Output = Result<(), E>>,
{
    let served = || served.load(std::sync::atomic::Ordering::Acquire);
    tokio::pin!(conn);
    tokio::select! {
        biased;
        Ok(()) = phase.changed() => {}
        result = conn.as_mut() => return result,
    }
    if *phase.borrow_and_update() == Phase::Closing || (!h2 && !served()) {
        return Ok(());
    }
    shutdown(conn.as_mut());
    if !served() {
        tokio::select! {
            biased;
            Ok(()) = phase.changed() => return Ok(()),
            result = conn.as_mut() => return result,
            () = tokio::time::sleep(GO_AWAY_TIMEOUT) => {}
        }
        if !served() {
            return Ok(());
        }
    }
    tokio::select! {
        biased;
        Ok(()) = phase.changed() => Ok(()),
        result = conn.as_mut() => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use btls::asn1::Asn1Time;
    use btls::bn::BigNum;
    use btls::ec::{EcGroup, EcKey};
    use btls::hash::MessageDigest;
    use btls::nid::Nid;
    use btls::pkey::PKey;
    use btls::ssl::{SslConnector, SslVerifyMode};
    use btls::x509::extension::SubjectAlternativeName;
    use btls::x509::{X509, X509NameBuilder};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn cfg(yaml: &str) -> Config {
        Config::parse(yaml).unwrap()
    }

    fn error(yaml: &str) -> String {
        match tls_acceptor(&cfg(yaml)) {
            Ok(_) => panic!("expected an error for {yaml}"),
            Err(e) => e.to_string(),
        }
    }

    /// A throwaway self-signed P-256 certificate for 127.0.0.1, written as PEM files.
    fn self_signed(dir: &std::path::Path) -> (String, String) {
        let key =
            PKey::from_ec_key(EcKey::generate(&EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).unwrap()).unwrap())
                .unwrap();
        let mut name = X509NameBuilder::new().unwrap();
        name.append_entry_by_nid(Nid::COMMONNAME, "127.0.0.1").unwrap();
        let name = name.build();
        let mut x509 = X509::builder().unwrap();
        x509.set_version(2).unwrap();
        x509.set_serial_number(&BigNum::from_u32(1).unwrap().to_asn1_integer().unwrap())
            .unwrap();
        x509.set_subject_name(&name).unwrap();
        x509.set_issuer_name(&name).unwrap();
        x509.set_pubkey(&key).unwrap();
        x509.set_not_before(&Asn1Time::days_from_now(0).unwrap()).unwrap();
        x509.set_not_after(&Asn1Time::days_from_now(1).unwrap()).unwrap();
        let san = SubjectAlternativeName::new()
            .ip("127.0.0.1")
            .build(&x509.x509v3_context(None, None))
            .unwrap();
        x509.append_extension(&san).unwrap();
        x509.sign(&key, MessageDigest::sha256()).unwrap();
        let (cert, key_path) = (dir.join("cert.pem"), dir.join("key.pem"));
        std::fs::write(&cert, x509.build().to_pem().unwrap()).unwrap();
        std::fs::write(&key_path, key.private_key_to_pem_pkcs8().unwrap()).unwrap();
        (cert.display().to_string(), key_path.display().to_string())
    }

    #[test]
    fn tls_settings_follow_go_start() {
        assert!(tls_acceptor(&cfg("{}\n")).unwrap().is_none());
        assert!(
            tls_acceptor(&cfg("server: {tls: {enable: false, cert: x, key: y}}\n"))
                .unwrap()
                .is_none()
        );
        let err = error("server: {tls: {enable: true, cert: ' ', key: k.pem}}\n");
        assert_eq!(err, "failed to start HTTPS server: tls.cert or tls.key is empty");
        // Legacy top-level `tls` maps to server.tls.
        let err = error("tls: {enable: true, cert: /nonexistent/c.pem, key: /nonexistent/k.pem}\n");
        assert!(
            err.starts_with("failed to start HTTPS server: open /nonexistent/c.pem"),
            "{err}"
        );
        let dir = std::env::temp_dir().join(format!("cpa-tls-mismatch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (cert, _) = self_signed(&dir);
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let (_, key) = self_signed(&other);
        let err = error(&format!(
            "server: {{tls: {{enable: true, cert: {cert}, key: {key}}}}}\n"
        ));
        assert!(err.starts_with("failed to start HTTPS server: "), "{err}");
    }

    /// The route every listener test serves: the protocol version the server saw and the
    /// peer address from connect info.
    fn app() -> Router {
        Router::new().route(
            "/peer",
            axum::routing::get(
                |axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
                 req: axum::extract::Request| async move { format!("{:?} {}", req.version(), peer.ip()) },
            ),
        )
    }

    /// Sends the HTTP/2 client preface and returns what came back before the connection
    /// closed or went quiet.
    async fn h2_preface<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(mut io: S) -> Vec<u8> {
        io.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n").await.unwrap();
        let mut buf = Vec::new();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), io.read_to_end(&mut buf)).await;
        buf
    }

    /// An HTTP/2 SETTINGS frame header (type 4) starts the server's h2 preface.
    fn is_h2_settings(reply: &[u8]) -> bool {
        reply.len() >= 9 && reply[3] == 4
    }

    /// HTTPS end to end with a locally generated certificate, against Go's
    /// `NextProtos: {"h2", "http/1.1"}` and `negotiateALPN`: the server's preference
    /// wins, `h2` is served as HTTP/2, `http/1.1` and no ALPN as HTTP/1.1, a client
    /// without a common protocol fails the handshake, and handlers see the peer address.
    #[tokio::test]
    async fn serves_https_h2_and_http1_by_alpn() {
        let dir = std::env::temp_dir().join(format!("cpa-tls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (cert, key) = self_signed(&dir);
        let acceptor = tls_acceptor(&cfg(&format!(
            "server: {{tls: {{enable: true, cert: {cert}, key: {key}}}}}\n"
        )))
        .unwrap()
        .unwrap();
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        tokio::spawn(serve(tcp, app(), Some(acceptor)));

        let handshake = |alpn: Option<&'static [u8]>| async move {
            let mut connector = SslConnector::builder(SslMethod::tls()).unwrap();
            connector.set_verify(SslVerifyMode::NONE);
            if let Some(alpn) = alpn {
                connector.set_alpn_protos(alpn).unwrap();
            }
            let ssl = connector.build().configure().unwrap().into_ssl("127.0.0.1").unwrap();
            let tcp = TcpStream::connect(addr).await.unwrap();
            let mut tls = tokio_btls::SslStream::new(ssl, tcp).unwrap();
            std::pin::Pin::new(&mut tls).connect().await.map(|()| tls)
        };
        let selected = |tls: &tokio_btls::SslStream<TcpStream>| tls.ssl().selected_alpn_protocol().map(<[u8]>::to_vec);
        // Server preference, whatever the client's order.
        let both = handshake(Some(b"\x08http/1.1\x02h2")).await.unwrap();
        assert_eq!(selected(&both), Some(b"h2".to_vec()));
        // No common protocol: Go sends no_application_protocol and fails the handshake.
        assert!(handshake(Some(b"\x06spdy/3")).await.is_err());

        // A real HTTP/2 request.
        let client = wreq::Client::builder()
            .tls_cert_verification(false)
            .http2_only()
            .build()
            .unwrap();
        let res = client.get(format!("https://{addr}/peer")).send().await.unwrap();
        assert_eq!(res.version(), wreq::Version::HTTP_2);
        assert_eq!(res.text().await.unwrap(), "HTTP/2.0 127.0.0.1");

        // http/1.1, and no ALPN at all, are served as HTTP/1.1.
        for alpn in [Some(&b"\x08http/1.1"[..]), None] {
            let mut http1 = handshake(alpn).await.unwrap();
            let want = alpn.map(|_| b"http/1.1".to_vec());
            assert_eq!(selected(&http1), want);
            http1
                .write_all(b"GET /peer HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            let mut reply = String::new();
            http1.read_to_string(&mut reply).await.unwrap();
            assert!(reply.starts_with("HTTP/1.1 200 OK"), "{reply}");
            assert!(reply.ends_with("HTTP/1.1 127.0.0.1"), "{reply}");
        }
        // Without ALPN, Go hands the connection to the HTTP/1.1 server: no HTTP/2.
        let reply = h2_preface(handshake(None).await.unwrap()).await;
        assert!(!is_h2_settings(&reply), "{reply:?}");

        // Plain HTTP on the TLS port fails the handshake and is never served.
        let mut plain = TcpStream::connect(addr).await.unwrap();
        plain.write_all(b"GET /peer HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
        let mut buf = Vec::new();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), plain.read_to_end(&mut buf)).await;
        assert!(!String::from_utf8_lossy(&buf).contains("200 OK"));
    }

    /// Plain HTTP is HTTP/1.1 only, as Go's server without `UnencryptedHTTP2`: no h2c by
    /// prior knowledge.
    #[tokio::test]
    async fn plain_http_is_http1_only() {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        tokio::spawn(serve(tcp, app(), None));
        let res = wreq::Client::new()
            .get(format!("http://{addr}/peer"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.version(), wreq::Version::HTTP_11);
        assert_eq!(res.text().await.unwrap(), "HTTP/1.1 127.0.0.1");
        let reply = h2_preface(TcpStream::connect(addr).await.unwrap()).await;
        assert!(!is_h2_settings(&reply), "{reply:?}");
    }

    /// Go net `newTCPConn` on accepted connections: no delay, keep-alive 15 s / 15 s / 9.
    #[tokio::test]
    async fn accepted_sockets_get_go_defaults() {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _client = TcpStream::connect(tcp.local_addr().unwrap()).await.unwrap();
        let (accepted, _) = tcp.accept().await.unwrap();
        go_socket_defaults(&accepted);
        assert!(accepted.nodelay().unwrap());
        let socket = socket2::SockRef::from(&accepted);
        assert!(socket.keepalive().unwrap());
        // Windows cannot read keep-alive timings back.
        #[cfg(target_os = "linux")]
        {
            assert_eq!(socket.tcp_keepalive_time().unwrap(), std::time::Duration::from_secs(15));
            assert_eq!(
                socket.tcp_keepalive_interval().unwrap(),
                std::time::Duration::from_secs(15)
            );
            assert_eq!(socket.tcp_keepalive_retries().unwrap(), 9);
        }
    }

    /// WebSocket upgrades (the Responses and realtime sockets) work through the listener
    /// over plain HTTP and over TLS with http/1.1.
    #[tokio::test]
    async fn websocket_upgrades_over_http1() {
        let echo = Router::new().route(
            "/ws",
            axum::routing::get(|ws: axum::extract::ws::WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    while let Some(Ok(message)) = socket.recv().await {
                        if socket.send(message).await.is_err() {
                            break;
                        }
                    }
                })
            }),
        );
        let dir = std::env::temp_dir().join(format!("cpa-tls-ws-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (cert, key) = self_signed(&dir);
        let acceptor = tls_acceptor(&cfg(&format!(
            "server: {{tls: {{enable: true, cert: {cert}, key: {key}}}}}\n"
        )))
        .unwrap()
        .unwrap();
        for (scheme, tls) in [("ws", None), ("wss", Some(acceptor))] {
            let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = tcp.local_addr().unwrap();
            tokio::spawn(serve(tcp, echo.clone(), tls));
            let client = wreq::Client::builder()
                .tls_cert_verification(false)
                .http1_only()
                .build()
                .unwrap();
            let mut socket = client
                .websocket(format!("{scheme}://{addr}/ws"))
                .send()
                .await
                .unwrap()
                .into_websocket()
                .await
                .unwrap();
            socket.send(wreq::ws::message::Message::text("ping")).await.unwrap();
            let reply = socket.recv().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(reply.as_str(), "ping", "{scheme}");
        }
    }

    type Server = tokio::task::JoinHandle<io::Result<()>>;

    /// `serve_draining` on a task; sending a deadline starts the drain.
    fn draining(
        tcp: TcpListener,
        app: Router,
        tls: Option<Arc<SslAcceptor>>,
    ) -> (tokio::sync::oneshot::Sender<tokio::time::Instant>, Server) {
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(serve_draining(tcp, app, tls, None, async { stopped.await.unwrap() }));
        (stop, server)
    }

    /// A drain deadline the tests never reach.
    fn far() -> tokio::time::Instant {
        tokio::time::Instant::now() + std::time::Duration::from_secs(60)
    }

    async fn finished(server: Server, within_ms: u64, what: &str) {
        tokio::time::timeout(std::time::Duration::from_millis(within_ms), server)
            .await
            .unwrap_or_else(|_| panic!("{what}"))
            .unwrap()
            .unwrap();
    }

    /// An HTTPS listener with a throwaway certificate, and a client connected with ALPN h2.
    async fn h2_over_tls(
        app: Router,
    ) -> (
        tokio::sync::oneshot::Sender<tokio::time::Instant>,
        Server,
        tokio_btls::SslStream<TcpStream>,
    ) {
        let dir = std::env::temp_dir().join(format!(
            "cpa-tls-h2-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (cert, key) = self_signed(&dir);
        let acceptor = tls_acceptor(&cfg(&format!(
            "server: {{tls: {{enable: true, cert: {cert}, key: {key}}}}}\n"
        )))
        .unwrap()
        .unwrap();
        std::fs::remove_dir_all(&dir).ok();
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let (stop, server) = draining(tcp, app, Some(acceptor));
        let mut connector = SslConnector::builder(SslMethod::tls()).unwrap();
        connector.set_verify(SslVerifyMode::NONE);
        connector.set_alpn_protos(b"\x02h2").unwrap();
        let ssl = connector.build().configure().unwrap().into_ssl("127.0.0.1").unwrap();
        let mut tls = tokio_btls::SslStream::new(ssl, TcpStream::connect(addr).await.unwrap()).unwrap();
        std::pin::Pin::new(&mut tls).connect().await.unwrap();
        assert_eq!(tls.ssl().selected_alpn_protocol(), Some(&b"h2"[..]));
        (stop, server, tls)
    }

    /// The server's HTTP/2 SETTINGS go out as soon as h2 is negotiated, before the client
    /// sends its preface, as Go's server does.
    #[tokio::test]
    async fn h2_settings_are_not_held_for_the_client_preface() {
        let (_stop, _server, mut tls) = h2_over_tls(app()).await;
        let mut head = [0u8; 9];
        tokio::time::timeout(std::time::Duration::from_secs(2), tls.read_exact(&mut head))
            .await
            .expect("SETTINGS before the client preface")
            .unwrap();
        assert!(is_h2_settings(&head), "{head:?}");
    }

    /// An idle HTTP/2 connection closes at once on drain, even when the client never
    /// answers the shutdown PING.
    #[tokio::test]
    async fn drain_closes_idle_h2_connection_without_ping_ack() {
        let (stop, server, mut tls) = h2_over_tls(app()).await;
        tls.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0")
            .await
            .unwrap();
        let mut head = [0u8; 9];
        tls.read_exact(&mut head).await.unwrap();
        assert!(is_h2_settings(&head), "{head:?}");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        stop.send(far()).unwrap();
        finished(server, 2000, "an idle h2 connection holds the drain").await;
    }

    /// Item 1: at the deadline the server closes a connection whose response is still
    /// unfinished and returns; the process may go on (credential saves) without it.
    #[tokio::test]
    async fn drain_force_closes_unfinished_responses_at_the_deadline() {
        let app = app().route(
            "/stuck",
            axum::routing::get(|| async { std::future::pending::<&'static str>().await }),
        );
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let (stop, server) = draining(tcp, app, None);
        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(b"GET /stuck HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let start = tokio::time::Instant::now();
        stop.send(start + std::time::Duration::from_millis(300)).unwrap();
        let mut buf = [0u8; 64];
        let read = tokio::time::timeout(std::time::Duration::from_secs(2), client.read(&mut buf)).await;
        assert!(
            matches!(read, Ok(Ok(0)) | Ok(Err(_))),
            "the connection closes at the deadline: {read:?}"
        );
        assert!(
            start.elapsed() >= std::time::Duration::from_millis(290),
            "{:?}",
            start.elapsed()
        );
        finished(server, 1000, "the drain returns at its deadline").await;
    }

    /// A response whose headers are sent but whose body is still streaming counts as in
    /// flight: the drain lets the body finish.
    #[tokio::test]
    async fn drain_waits_for_a_streaming_body() {
        let release = Arc::new(tokio::sync::Notify::new());
        let r = release.clone();
        let app = app().route(
            "/stream",
            axum::routing::get(move || async move {
                let tail = futures_util::stream::once(async move {
                    r.notified().await;
                    Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"tail"))
                });
                let head = futures_util::stream::iter([Ok(axum::body::Bytes::from_static(b"head"))]);
                axum::body::Body::from_stream(futures_util::StreamExt::chain(head, tail))
            }),
        );
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let (stop, server) = draining(tcp, app, None);
        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(b"GET /stream HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let mut got = Vec::new();
        while !String::from_utf8_lossy(&got).contains("head") {
            let mut buf = [0u8; 512];
            let n = client.read(&mut buf).await.unwrap();
            assert!(n > 0, "{got:?}");
            got.extend_from_slice(&buf[..n]);
        }
        stop.send(far()).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(2), client.read_to_end(&mut got))
            .await
            .unwrap()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&got).contains("tail"),
            "{:?}",
            String::from_utf8_lossy(&got)
        );
        finished(server, 2000, "the drain returns once the body ends").await;
    }

    /// A response whose body Hyper has taken but not yet written to a slow reader is still
    /// in flight: the drain lets it flush instead of closing the connection as idle.
    #[tokio::test]
    async fn drain_flushes_a_response_to_a_slow_reader() {
        const LEN: usize = 16 << 20;
        let app = app().route(
            "/big",
            axum::routing::get(|| async { axum::body::Bytes::from(vec![b'x'; LEN]) }),
        );
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let (stop, server) = draining(tcp, app, None);
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(b"GET /big HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        stop.send(far()).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let mut got = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(5), client.read_to_end(&mut got))
            .await
            .unwrap()
            .unwrap();
        let body = got
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map_or(0, |i| got.len() - i - 4);
        assert_eq!(body, LEN);
        finished(server, 2000, "the drain returns once the response is sent").await;
    }

    /// An HTTP/2 stream the client opens after the drain starts, before it acknowledges
    /// the shutdown PING, is still served to the end; the go-away cutoff does not cut it.
    #[tokio::test]
    async fn drain_serves_an_h2_stream_opened_during_the_go_away_wait() {
        let app = app().route(
            "/slow",
            axum::routing::get(|| async {
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                "done"
            }),
        );
        let (stop, server, mut tls) = h2_over_tls(app).await;
        tls.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0")
            .await
            .unwrap();
        let mut head = [0u8; 9];
        tls.read_exact(&mut head).await.unwrap();
        assert!(is_h2_settings(&head), "{head:?}");
        stop.send(far()).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        // HEADERS, END_STREAM | END_HEADERS, stream 1: GET https x /slow (HPACK static
        // table entries and literals without indexing).
        let block = b"\x82\x87\x01\x01x\x04\x05/slow";
        let mut frame = vec![0, 0, block.len() as u8, 1, 5, 0, 0, 0, 1];
        frame.extend_from_slice(block);
        tls.write_all(&frame).await.unwrap();
        let mut got = Vec::new();
        let read = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !got.windows(4).any(|w| w == b"done") {
                let mut buf = [0u8; 4096];
                match tls.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => got.extend_from_slice(&buf[..n]),
                }
            }
        });
        read.await.unwrap();
        assert!(got.windows(4).any(|w| w == b"done"), "the stream was cut: {got:?}");
        // The connection is used now and the client never acknowledges the PING, so it
        // may stay open until the drain deadline.
        drop(server);
    }

    /// Frames from `tls` until stream 1 ends: the DATA bytes, or `None` if the connection
    /// closes first.
    async fn h2_stream_1_data(tls: &mut tokio_btls::SslStream<TcpStream>) -> Option<usize> {
        let mut total = 0;
        loop {
            let mut head = [0u8; 9];
            tls.read_exact(&mut head).await.ok()?;
            let len = (head[0] as usize) << 16 | (head[1] as usize) << 8 | head[2] as usize;
            let mut payload = vec![0u8; len];
            tls.read_exact(&mut payload).await.ok()?;
            let stream = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) & 0x7fff_ffff;
            if head[3] == 0 && stream == 1 {
                total += len;
                if head[4] & 1 != 0 {
                    return Some(total);
                }
            }
        }
    }

    /// Item 2: a used HTTP/2 connection is not cut while hyper still holds a response it
    /// has taken from the body but flow control has not let out.
    #[tokio::test]
    async fn drain_lets_h2_flow_control_release_a_buffered_response() {
        const LEN: usize = 1 << 20;
        let app = app().route(
            "/big",
            axum::routing::get(|| async { axum::body::Bytes::from(vec![b'x'; LEN]) }),
        );
        let (stop, _server, mut tls) = h2_over_tls(app).await;
        tls.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0")
            .await
            .unwrap();
        let block = b"\x82\x87\x01\x01x\x04\x04/big";
        let mut frame = vec![0, 0, block.len() as u8, 1, 5, 0, 0, 0, 1];
        frame.extend_from_slice(block);
        tls.write_all(&frame).await.unwrap();
        // Hyper sends the first 64 KiB window and buffers the rest.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        stop.send(far()).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        for stream in [0u8, 1] {
            tls.write_all(&[0, 0, 4, 8, 0, 0, 0, 0, stream, 0x7f, 0, 0, 0])
                .await
                .unwrap();
        }
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), h2_stream_1_data(&mut tls))
            .await
            .unwrap();
        assert_eq!(got, Some(LEN));
    }

    /// Item 3: a fresh HTTP/1 connection still sending its first request's headers when
    /// the drain starts is closed, not served once the headers complete.
    #[tokio::test]
    async fn drain_closes_h1_connection_with_partial_first_request() {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let (stop, server) = draining(tcp, app(), None);
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(b"GET /peer HTTP/1.1\r\nHost: x\r\n").await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        stop.send(far()).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let _ = client.write_all(b"\r\n").await;
        let mut got = Vec::new();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), client.read_to_end(&mut got)).await;
        assert!(got.is_empty(), "{:?}", String::from_utf8_lossy(&got));
        finished(server, 1000, "the drain returns").await;
    }

    /// Item 1: an upgraded WebSocket neither holds the drain nor closes at its deadline.
    #[tokio::test]
    async fn drain_leaves_upgraded_websockets_open() {
        let echo = Router::new().route(
            "/ws",
            axum::routing::get(|ws: axum::extract::ws::WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    while let Some(Ok(message)) = socket.recv().await {
                        if socket.send(message).await.is_err() {
                            break;
                        }
                    }
                })
            }),
        );
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let (stop, server) = draining(tcp, echo, None);
        let client = wreq::Client::builder().http1_only().build().unwrap();
        let mut socket = client
            .websocket(format!("ws://{addr}/ws"))
            .send()
            .await
            .unwrap()
            .into_websocket()
            .await
            .unwrap();
        stop.send(tokio::time::Instant::now() + std::time::Duration::from_millis(200))
            .unwrap();
        finished(server, 150, "an upgraded WebSocket holds the drain").await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        socket.send(wreq::ws::message::Message::text("ping")).await.unwrap();
        let reply = socket.recv().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(reply.as_str(), "ping");
    }

    /// Item 4: a stop that is already signalled wins over ready I/O, so a request that is
    /// waiting in the socket when the drain starts is never served.
    #[tokio::test]
    async fn signalled_stop_wins_over_ready_io() {
        for round in 0..40 {
            let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = tcp.local_addr().unwrap();
            let mut client = TcpStream::connect(addr).await.unwrap();
            client
                .write_all(b"GET /peer HTTP/1.1\r\nHost: x\r\n\r\n")
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            let server = tokio::spawn(serve_draining(tcp, app(), None, None, async { far() }));
            finished(server, 2000, "the drain returns").await;
            let mut got = Vec::new();
            let _ = tokio::time::timeout(std::time::Duration::from_secs(1), client.read_to_end(&mut got)).await;
            assert!(got.is_empty(), "round {round}: {:?}", String::from_utf8_lossy(&got));
        }
    }

    /// A drain closes an HTTPS connection that negotiated h2 but has not sent its
    /// preface, instead of waiting for it.
    #[tokio::test]
    async fn drain_closes_h2_connection_awaiting_preface() {
        let dir = std::env::temp_dir().join(format!("cpa-tls-drain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (cert, key) = self_signed(&dir);
        let acceptor = tls_acceptor(&cfg(&format!(
            "server: {{tls: {{enable: true, cert: {cert}, key: {key}}}}}\n"
        )))
        .unwrap()
        .unwrap();
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let (stop, server) = draining(tcp, app(), Some(acceptor));
        let mut connector = SslConnector::builder(SslMethod::tls()).unwrap();
        connector.set_verify(SslVerifyMode::NONE);
        connector.set_alpn_protos(b"\x02h2").unwrap();
        let ssl = connector.build().configure().unwrap().into_ssl("127.0.0.1").unwrap();
        let mut tls = tokio_btls::SslStream::new(ssl, TcpStream::connect(addr).await.unwrap()).unwrap();
        std::pin::Pin::new(&mut tls).connect().await.unwrap();
        assert_eq!(tls.ssl().selected_alpn_protocol(), Some(&b"h2"[..]));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        stop.send(far()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), server)
            .await
            .expect("the drain closes a connection still awaiting its preface")
            .unwrap()
            .unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Go v8.1 `Server.Stop` with `server.shutdown-timeout` (73b86c7f), a listed
    /// addition: a drain refuses new connections, closes idle keep-alive ones and ones
    /// that have sent nothing yet, lets the in-flight request finish and returns without
    /// waiting for an upgraded WebSocket.
    #[tokio::test]
    async fn drain_finishes_in_flight_requests_only() {
        use std::time::Duration;
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let (e, r) = (entered.clone(), release.clone());
        let app = app()
            .route(
                "/slow",
                axum::routing::get(move || async move {
                    e.notify_one();
                    r.notified().await;
                    "done"
                }),
            )
            .route(
                "/ws",
                axum::routing::any(|ws: axum::extract::ws::WebSocketUpgrade| async move {
                    ws.on_upgrade(|mut socket| async move {
                        while let Some(Ok(message)) = socket.recv().await {
                            if socket.send(message).await.is_err() {
                                break;
                            }
                        }
                    })
                }),
            );
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let (stop, server) = draining(tcp, app, None);

        // Connected but silent: still in protocol detection, which must not hold the drain
        // until the 10 s handshake deadline.
        let _silent = TcpStream::connect(addr).await.unwrap();
        let mut idle = TcpStream::connect(addr).await.unwrap();
        idle.write_all(b"GET /peer HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
        let mut buf = [0u8; 512];
        assert!(idle.read(&mut buf).await.unwrap() > 0);
        let mut socket = wreq::Client::new()
            .websocket(format!("ws://{addr}/ws"))
            .send()
            .await
            .unwrap()
            .into_websocket()
            .await
            .unwrap();
        let mut slow = TcpStream::connect(addr).await.unwrap();
        slow.write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
        entered.notified().await;

        stop.send(far()).unwrap();
        let closed = tokio::time::timeout(Duration::from_secs(2), idle.read(&mut buf)).await;
        assert_eq!(closed.unwrap().unwrap(), 0, "the idle connection closes");
        assert!(TcpStream::connect(addr).await.is_err(), "the listener is closed");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!server.is_finished(), "the drain waits for the in-flight request");

        release.notify_one();
        let mut reply = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), slow.read_to_end(&mut reply))
            .await
            .unwrap()
            .unwrap();
        assert!(String::from_utf8_lossy(&reply).ends_with("done"), "{reply:?}");
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .expect("the drain waits only for HTTP requests in flight")
            .unwrap()
            .unwrap();
        socket.send(wreq::ws::message::Message::text("ping")).await.unwrap();
        let echo = socket.recv().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(echo.as_str(), "ping");
    }
}
