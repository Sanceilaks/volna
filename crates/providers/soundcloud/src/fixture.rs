//! One-shot HTTP fixture for adapter tests.
//!
//! Each connection is read, answered, and closed. The handler sees the path and
//! query so a test can assert that a client id stayed on the API request.

use std::sync::{Arc, Mutex};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use url::Url;

pub(crate) struct Hit {
    pub(crate) path: String,
    pub(crate) request: String,
}

pub(crate) struct Reply {
    status: u16,
    content_type: &'static str,
    extra: String,
    body: Vec<u8>,
    ready: Option<tokio::sync::oneshot::Receiver<()>>,
}

impl Reply {
    pub(crate) fn body(status: u16, content_type: &'static str, body: impl AsRef<[u8]>) -> Self {
        Self {
            status,
            content_type,
            extra: String::new(),
            body: body.as_ref().to_vec(),
            ready: None,
        }
    }

    pub(crate) fn redirect(location: &str) -> Self {
        Self {
            status: 302,
            content_type: "text/plain",
            extra: format!("location: {location}\r\n"),
            body: Vec::new(),
            ready: None,
        }
    }

    pub(crate) fn when_ready(mut self, ready: tokio::sync::oneshot::Receiver<()>) -> Self {
        self.ready = Some(ready);
        self
    }
}

pub(crate) async fn serve<F>(handler: F) -> (Url, Arc<Mutex<Vec<Hit>>>)
where
    F: Fn(&Url, &str, &str) -> Reply + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let address = listener.local_addr().expect("address");
    let origin = Url::parse(&format!("http://{address}")).expect("origin");
    let hits = Arc::new(Mutex::new(Vec::new()));
    let handler = Arc::new(handler);
    let accept_origin = origin.clone();
    let accept_hits = Arc::clone(&hits);
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let handler = Arc::clone(&handler);
            let hits = Arc::clone(&accept_hits);
            let origin = accept_origin.clone();
            tokio::spawn(async move {
                let _ = handle(socket, &origin, &hits, handler.as_ref()).await;
            });
        }
    });
    (origin, hits)
}

async fn handle<F>(
    mut socket: TcpStream,
    origin: &Url,
    hits: &Mutex<Vec<Hit>>,
    handler: &F,
) -> std::io::Result<()>
where
    F: Fn(&Url, &str, &str) -> Reply,
{
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    let head = loop {
        if let Some(size) = header_end(&buf) {
            break String::from_utf8_lossy(&buf[..size]).into_owned();
        }
        if buf.len() > 64 * 1024 {
            return Ok(());
        }
        let read = socket.read(&mut tmp).await?;
        if read == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..read]);
    };
    let request_target = head.split_whitespace().nth(1).unwrap_or("/");
    // Proxy requests use absolute-form; ordinary fixtures use origin-form.
    let absolute = Url::parse(request_target).ok();
    let normalized = absolute
        .as_ref()
        .map(|url| &url[url::Position::BeforePath..]);
    let request_target = normalized.unwrap_or(request_target);
    let (path, query) = request_target
        .split_once('?')
        .unwrap_or((request_target, ""));
    hits.lock().expect("hits").push(Hit {
        path: path.to_owned(),
        request: head.clone(),
    });
    let mut reply = handler(origin, path, query);
    if let Some(ready) = reply.ready.take() {
        let _ = ready.await;
    }
    let reason = match reply.status {
        200 => "OK",
        302 => "Found",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: {ctype}\r\ncontent-length: {len}\r\nconnection: close\r\n{extra}\r\n",
        status = reply.status,
        ctype = reply.content_type,
        len = reply.body.len(),
        extra = reply.extra,
    );
    socket.write_all(header.as_bytes()).await?;
    socket.write_all(&reply.body).await?;
    let _ = socket.shutdown().await;
    Ok(())
}

fn header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|end| end + 4)
}
