//! Tests HTTPS via HTTP CONNECT proxy using a TLS-terminating proxy fixture and a reserved .invalid
//! host reachable only through the proxy; test-only client skips cert wall-clock checks.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsFd;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use seeddesk_app_network::http::Client;
use seeddesk_app_services::proxy::Endpoint;
use seeddesk_wait::{first_ready, Flag, Forever, Interest};

// Public test-only self-signed P-256 DER fixture for secure.invalid / 127.0.0.1, not credentials.
const CERT: &[u8] = include_bytes!("../fixtures/proxy-https-cert.der");
const KEY: &[u8] = include_bytes!("../fixtures/proxy-https-test-key.der");

// The same hang guard as the shared HTTP loopback tests: no elapsed-time
// assertion, and the reply/protocol decides the result.
const HANG: Duration = Duration::from_secs(600);

#[derive(Debug)]
struct Conversation {
    connect: String,
    request: String,
    server_name: Option<String>,
    encrypted: bool,
}

#[derive(Default)]
struct Live {
    stopped: bool,
    socket: Option<TcpStream>,
}

/// Drop wakes listener, shuts down sockets (breaks reads across concurrent forks), and joins
/// workers.
struct TlsProxy {
    address: SocketAddr,
    live: Arc<Mutex<Live>>,
    stop: Arc<Flag>,
    thread: Option<JoinHandle<io::Result<Conversation>>>,
}

impl TlsProxy {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a private loopback listener");
        listener
            .set_nonblocking(true)
            .expect("a stoppable listener");
        let address = listener.local_addr().expect("the listener's address");
        let live = Arc::new(Mutex::new(Live::default()));
        let stop = Arc::new(Flag::new().expect("a stop event"));
        let shared = Arc::clone(&live);
        let stopped = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            let ready = first_ready(
                &[
                    (listener.as_fd(), Interest::Readable),
                    (stopped.as_fd(), Interest::Readable),
                ],
                &Forever,
            )?;
            if ready != Some(0) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "proxy stopped"));
            }
            let (socket, _) = listener.accept()?;
            socket.set_nonblocking(false)?;
            {
                let mut live = shared.lock().unwrap_or_else(PoisonError::into_inner);
                if live.stopped {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "proxy stopped"));
                }
                live.socket = Some(socket.try_clone()?);
            }
            exchange(socket)
        });
        Self {
            address,
            live,
            stop,
            thread: Some(thread),
        }
    }

    fn endpoint(&self) -> Endpoint {
        Endpoint::parse(&format!("http://{}", self.address)).expect("a loopback HTTP proxy")
    }

    fn finish(mut self) -> Conversation {
        self.thread
            .take()
            .expect("one worker")
            .join()
            .expect("the proxy worker did not panic")
            .expect("a complete CONNECT and TLS conversation")
    }
}

impl Drop for TlsProxy {
    fn drop(&mut self) {
        {
            let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            live.stopped = true;
            if let Some(socket) = &live.socket {
                let _ = socket.shutdown(Shutdown::Both);
            }
        }
        self.stop.raise();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn head(stream: &mut impl Read) -> io::Result<String> {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        if bytes.len() == 16 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "oversized request head",
            ));
        }
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        bytes.push(byte[0]);
    }
    String::from_utf8(bytes).map_err(io::Error::other)
}

fn exchange(mut socket: TcpStream) -> io::Result<Conversation> {
    let connect = head(&mut socket)?;
    socket.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
    socket.flush()?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_no_client_auth()
        .with_single_cert(
            vec![rustls::pki_types::CertificateDer::from(CERT.to_vec())],
            rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
                KEY.to_vec(),
            )),
        )
        .map_err(io::Error::other)?;
    let connection = rustls::ServerConnection::new(Arc::new(config)).map_err(io::Error::other)?;
    let mut tls = rustls::StreamOwned::new(connection, socket);
    let request = head(&mut tls)?;
    let encrypted = !tls.conn.is_handshaking() && tls.conn.negotiated_cipher_suite().is_some();
    let server_name = tls.conn.server_name().map(str::to_owned);
    tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nencrypted")?;
    tls.flush()?;
    Ok(Conversation {
        connect,
        request,
        server_name,
        encrypted,
    })
}

#[test]
fn an_https_destination_completes_connect_and_tls_through_the_selected_proxy() {
    let proxy = TlsProxy::start();
    let client = Client::builder("SeedDesk-Test/1")
        .patience(HANG)
        .proxy_protocol_fixture(proxy.endpoint())
        .expect("a fixture client routed through the loopback proxy");
    let answer = client.get("https://secure.invalid/through-proxy").text();
    assert_eq!(answer, Ok("encrypted".to_owned()));
    let conversation = proxy.finish();
    assert_eq!(
        conversation.connect.lines().next(),
        Some("CONNECT secure.invalid:443 HTTP/1.1")
    );
    assert!(!conversation.connect.contains("/through-proxy"));
    assert!(conversation.encrypted, "the destination negotiated TLS");
    assert_eq!(conversation.server_name.as_deref(), Some("secure.invalid"));
    assert_eq!(
        conversation.request.lines().next(),
        Some("GET /through-proxy HTTP/1.1")
    );
}
