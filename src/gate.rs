//! Front door of the HTTPS port.
//!
//! A browser that reaches it with plain http:// (a typed address, a browser
//! that drops the "s") would only report that it "cannot parse the response",
//! so those requests are redirected. Failed TLS handshakes are logged: they
//! are the only trace of a device that does not trust the certificate yet.

use std::{future::Future, io, pin::Pin, time::Duration};

use axum_server::{accept::Accept, tls_rustls::RustlsAcceptor};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

use crate::logfile;

#[derive(Clone)]
pub struct Gate {
    tls: RustlsAcceptor,
    /// `ip:port` to redirect to; never taken from the request.
    authority: String,
}

impl Gate {
    pub fn new(tls: RustlsAcceptor, authority: String) -> Gate {
        Gate { tls, authority }
    }
}

async fn redirect(mut stream: TcpStream, authority: &str) -> io::Result<()> {
    let mut buffer = [0u8; 2048];
    let length = timeout(Duration::from_secs(5), stream.read(&mut buffer)).await??;
    let request = String::from_utf8_lossy(&buffer[..length]);
    let path = request
        .split_whitespace()
        .nth(1)
        .filter(|p| p.starts_with('/'))
        .unwrap_or("/");
    let response = format!(
        "HTTP/1.1 301 Moved Permanently\r\nLocation: https://{authority}{path}\r\n\
         Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await
}

impl<S> Accept<TcpStream, S> for Gate
where
    S: Send + 'static,
    RustlsAcceptor: Accept<TcpStream, S>,
    <RustlsAcceptor as Accept<TcpStream, S>>::Future: Send + 'static,
{
    type Stream = <RustlsAcceptor as Accept<TcpStream, S>>::Stream;
    type Service = <RustlsAcceptor as Accept<TcpStream, S>>::Service;
    type Future =
        Pin<Box<dyn Future<Output = io::Result<(Self::Stream, Self::Service)>> + Send>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        let tls = self.tls.clone();
        let authority = self.authority.clone();
        Box::pin(async move {
            let peer = stream
                .peer_addr()
                .map_or_else(|_| "?".into(), |a| a.ip().to_string());
            let mut first = [0u8; 1];
            timeout(Duration::from_secs(10), stream.peek(&mut first)).await??;
            // Every TLS connection starts with a handshake record (0x16).
            if first[0] != 0x16 {
                logfile::line(&format!("plain http on the https port from {peer}: redirected"));
                redirect(stream, &authority).await?;
                return Err(io::Error::other("redirected plain http"));
            }
            tls.accept(stream, service).await.inspect_err(|e| {
                logfile::line(&format!("TLS handshake with {peer} failed: {e}"));
            })
        })
    }
}
