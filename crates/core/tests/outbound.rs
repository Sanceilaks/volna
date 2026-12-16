//! Local-only transport contract tests: no public DNS or upstream services.
use std::{sync::Arc, time::Duration};

use reqwest::{Client, redirect::Policy};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};
use tokio_rustls::{TlsAcceptor, rustls};
use volna_core::{OutboundRoute, transport_failure_reason};

const WAIT: Duration = Duration::from_secs(3);

#[test]
fn ambient_proxy_variables_cannot_override_selected_routes() {
    // Child environments avoid process-global mutation in parallel async tests.
    for bypass in ["", "*"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "direct_bypasses_proxy_and_redirect_policy_still_applies",
            ])
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("http_proxy", "http://127.0.0.1:1")
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env("https_proxy", "http://127.0.0.1:1")
            .env("ALL_PROXY", "http://127.0.0.1:1")
            .env("all_proxy", "http://127.0.0.1:1")
            .env("NO_PROXY", bypass)
            .env("no_proxy", bypass)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

async fn headers(io: &mut (impl AsyncRead + Unpin)) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        bytes.push(timeout(WAIT, io.read_u8()).await.unwrap().unwrap());
        assert!(bytes.len() < 16 * 1024);
    }
    String::from_utf8(bytes).unwrap()
}

async fn reply(io: &mut (impl AsyncWrite + Unpin)) {
    io.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\naudio")
        .await
        .unwrap();
    io.flush().await.unwrap();
}

fn client(route: &OutboundRoute) -> Client {
    route
        .apply(Client::builder())
        .timeout(WAIT)
        .build()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pooled_metadata_and_media_use_authenticated_proxy() {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    let route: OutboundRoute = format!("http://user:p%40ss@{address}").parse().unwrap();
    let server = tokio::spawn(async move {
        // A single accepted connection serves both requests (pooling).
        let (mut stream, _) = proxy.accept().await.unwrap();
        for path in ["metadata", "media"] {
            let request = headers(&mut stream).await;
            assert!(request.starts_with(&format!("GET http://catalog.test/{path} HTTP/1.1")));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("proxy-authorization: basic dxnlcjpwqhnz")
            );
            reply(&mut stream).await;
        }
    });
    let http = client(&route);
    for path in ["metadata", "media"] {
        assert_eq!(
            http.get(format!("http://catalog.test/{path}"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "audio"
        );
    }
    server.await.unwrap();
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

async fn tunnel_case(secure_proxy: bool) {
    let key = rcgen::KeyPair::generate().unwrap();
    let certificate = rcgen::CertificateParams::new(vec![
        "localhost".into(),
        "catalog.test".into(),
        "media.test".into(),
    ])
    .unwrap()
    .self_signed(&key)
    .unwrap();
    let der = certificate.der().clone();
    // Match reqwest's ring backend; post-quantum negotiation is not under test.
    #[allow(deprecated)]
    let server_config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![der.clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(server_config));
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = proxy.local_addr().unwrap().port();
    let route: OutboundRoute = format!(
        "{}://user:p%40ss@localhost:{port}",
        if secure_proxy { "https" } else { "http" }
    )
    .parse()
    .unwrap();
    let server = tokio::spawn(async move {
        for host in ["catalog.test", "media.test"] {
            let (socket, _) = proxy.accept().await.unwrap();
            let mut socket: Box<dyn Io> = if secure_proxy {
                Box::new(acceptor.accept(socket).await.unwrap())
            } else {
                Box::new(socket)
            };
            let connect = headers(&mut socket).await.to_ascii_lowercase();
            assert!(connect.starts_with(&format!("connect {host}:443 http/1.1")));
            assert!(connect.contains("proxy-authorization: basic dxnlcjpwqhnz"));
            assert!(!connect.contains("origin-token"));
            socket
                .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .await
                .unwrap();
            socket.flush().await.unwrap();
            let mut origin = acceptor.accept(socket).await.unwrap();
            let request = headers(&mut origin).await.to_ascii_lowercase();
            assert!(request.starts_with("get /asset http/1.1"));
            assert!(!request.contains("proxy-authorization"));
            assert!(!request.contains("p%40ss"));
            assert_eq!(
                request.contains("authorization: origin-token"),
                host == "catalog.test"
            );
            reply(&mut origin).await;
        }
    });
    let http = route
        .apply(Client::builder())
        .add_root_certificate(reqwest::Certificate::from_der(&der).unwrap())
        .timeout(WAIT)
        .build()
        .unwrap();
    for host in ["catalog.test", "media.test"] {
        let request = http.get(format!("https://{host}/asset"));
        let request = if host == "catalog.test" {
            request.header("Authorization", "origin-token")
        } else {
            request
        };
        assert_eq!(request.send().await.unwrap().text().await.unwrap(), "audio");
    }
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authenticated_http_connect_keeps_credentials_outside_tunnel() {
    tunnel_case(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authenticated_https_proxy_encrypts_connect_and_isolates_origin_credentials() {
    tunnel_case(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authentication_and_connection_failure_never_fall_back_to_origin() {
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_url = format!("https://{}/secret", origin.local_addr().unwrap());
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    let route: OutboundRoute = format!("http://user:secret@{address}").parse().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        assert!(headers(&mut stream).await.starts_with("CONNECT "));
        stream
            .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });
    let error = client(&route).get(&origin_url).send().await.unwrap_err();
    assert_eq!(transport_failure_reason(&error), "proxy_auth");
    server.await.unwrap();
    let error = client(&route).get(&origin_url).send().await.unwrap_err();
    assert_eq!(transport_failure_reason(&error), "connect");
    assert!(
        timeout(Duration::from_millis(100), origin.accept())
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_bypasses_proxy_and_redirect_policy_still_applies() {
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/metadata", origin.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = origin.accept().await.unwrap();
        let request = headers(&mut stream).await.to_ascii_lowercase();
        assert!(request.starts_with("get /metadata "));
        assert!(!request.contains("proxy-authorization"));
        reply(&mut stream).await;
    });
    assert_eq!(
        client(&OutboundRoute::default())
            .get(url)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "audio"
    );
    server.await.unwrap();

    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let route: OutboundRoute = format!("http://{}", proxy.local_addr().unwrap())
        .parse()
        .unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        headers(&mut stream).await;
        stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://forbidden.test/\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        // A rejected redirect must not produce another request to the proxy.
        let mut byte = [0];
        assert!(matches!(
            timeout(Duration::from_millis(100), stream.read(&mut byte)).await,
            Err(_) | Ok(Ok(0))
        ));
    });
    let http = route
        .apply(Client::builder())
        .redirect(Policy::custom(|attempt| {
            if attempt.url().host_str() == Some("catalog.test") {
                attempt.follow()
            } else {
                attempt.error("redirect refused")
            }
        }))
        .build()
        .unwrap();
    assert!(
        http.get("http://catalog.test/")
            .send()
            .await
            .unwrap_err()
            .is_redirect()
    );
    server.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_media_response_cancels_the_proxy_body() {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let route: OutboundRoute = format!("http://{}", proxy.local_addr().unwrap())
        .parse()
        .unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        headers(&mut stream).await;
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000000000\r\n\r\naudio")
            .await
            .unwrap();
        let mut byte = [0];
        assert_eq!(
            timeout(WAIT, stream.read(&mut byte))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    });
    let http = client(&route);
    let mut response = http.get("http://media.test/audio").send().await.unwrap();
    assert_eq!(response.chunk().await.unwrap().unwrap(), "audio");
    drop(response);
    timeout(WAIT, server).await.unwrap().unwrap();
}

/// Reproducible loopback comparison, not a live-service throughput claim.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run with --release --ignored --nocapture"]
async fn release_transport_measurement() {
    for proxied in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            for _ in 0..1100 {
                headers(&mut socket).await;
                reply(&mut socket).await;
            }
        });
        let route = if proxied {
            format!("http://{address}").parse().unwrap()
        } else {
            OutboundRoute::default()
        };
        let http = client(&route);
        let url = if proxied {
            "http://media.test/audio".into()
        } else {
            format!("http://{address}/audio")
        };
        let mut startup = Vec::new();
        let mut complete = Vec::new();
        for index in 0..1100 {
            let started = std::time::Instant::now();
            let mut response = http.get(&url).send().await.unwrap();
            let opened = started.elapsed();
            assert!(response.chunk().await.unwrap().is_some());
            assert!(response.chunk().await.unwrap().is_none());
            if index >= 100 {
                startup.push(opened.as_micros());
                complete.push(started.elapsed().as_micros());
            }
        }
        startup.sort_unstable();
        complete.sort_unstable();
        println!(
            "route={} samples=1000 pooled_header_p50_us={} pooled_header_p95_us={} first_chunk_p50_us={} first_chunk_p95_us={}",
            if proxied { "proxy" } else { "direct" },
            startup[500],
            startup[950],
            complete[500],
            complete[950]
        );
        server.await.unwrap();
    }
}
