//! One-shot HTTP fixture for adapter tests.

use std::sync::{Arc, Mutex};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use url::Url;

pub(crate) struct Hit {
    pub(crate) path: String,
}

pub(crate) struct Reply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Reply {
    pub(crate) fn body(status: u16, content_type: &'static str, body: impl AsRef<[u8]>) -> Self {
        Self {
            status,
            content_type,
            body: body.as_ref().to_vec(),
        }
    }
}

pub(crate) async fn serve<F>(handler: F) -> (Url, Arc<Mutex<Vec<Hit>>>)
where
    F: Fn(&str, &str, &str) -> Reply + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let address = listener.local_addr().expect("address");
    let origin = Url::parse(&format!("http://{address}")).expect("origin");
    let hits = Arc::new(Mutex::new(Vec::new()));
    let handler = Arc::new(handler);
    let accept_hits = Arc::clone(&hits);
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let handler = Arc::clone(&handler);
            let hits = Arc::clone(&accept_hits);
            tokio::spawn(async move {
                let _ = handle(socket, &hits, handler.as_ref()).await;
            });
        }
    });
    (origin, hits)
}

async fn handle<F>(
    mut socket: TcpStream,
    hits: &Mutex<Vec<Hit>>,
    handler: &F,
) -> std::io::Result<()>
where
    F: Fn(&str, &str, &str) -> Reply,
{
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    let head_end = loop {
        if let Some(size) = header_end(&buf) {
            break size;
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
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut rest = buf[head_end..].to_vec();
    let length = head
        .lines()
        .find_map(|line| {
            line.split_once(':').and_then(|(name, value)| {
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
        })
        .unwrap_or(0);
    while rest.len() < length {
        let read = socket.read(&mut tmp).await?;
        if read == 0 {
            break;
        }
        rest.extend_from_slice(&tmp[..read]);
    }
    let body = String::from_utf8_lossy(&rest[..rest.len().min(length)]).into_owned();
    let request_target = head.split_whitespace().nth(1).unwrap_or("/");
    let (path, query) = request_target
        .split_once('?')
        .unwrap_or((request_target, ""));
    hits.lock().expect("hits").push(Hit {
        path: path.to_owned(),
    });
    let reply = handler(path, query, &body);
    let reason = match reply.status {
        200 => "OK",
        404 => "Not Found",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: {ctype}\r\ncontent-length: {len}\r\nconnection: close\r\n\r\n",
        status = reply.status,
        ctype = reply.content_type,
        len = reply.body.len(),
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
