//! Requests from VeloServe to a local server, over TCP or a Unix socket.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use anyhow::Result;
use bytes::Bytes;
use hyper::body::{Body, Incoming};
use hyper::{Request, Response};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;

use crate::config::ListenAddr;

/// Send `request`, whose URI is only a path and query, to the server at `addr`.
pub(crate) async fn send<B>(addr: &ListenAddr, request: Request<B>) -> Result<Response<Incoming>>
where
    B: Body<Data = Bytes> + Send + Unpin + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    match addr {
        ListenAddr::Tcp(addr) => send_tcp(&tcp_origin(*addr), request).await,
        ListenAddr::Unix(path) => send_unix(path, request).await,
    }
}

/// Send `request` to an `http://host:port` origin.
pub(crate) async fn send_tcp<B>(origin: &str, mut request: Request<B>) -> Result<Response<Incoming>>
where
    B: Body<Data = Bytes> + Send + Unpin + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    *request.uri_mut() = format!("{}{}", origin, request.uri()).parse()?;
    let client: Client<_, B> = Client::builder(TokioExecutor::new()).build(HttpConnector::new());
    Ok(client.request(request).await?)
}

#[cfg(unix)]
async fn send_unix<B>(path: &std::path::Path, request: Request<B>) -> Result<Response<Incoming>>
where
    B: Body<Data = Bytes> + Send + Unpin + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    use anyhow::Context;
    use hyper_util::rt::TokioIo;

    let stream = tokio::net::UnixStream::connect(path)
        .await
        .with_context(|| format!("cannot connect to {}", path.display()))?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(conn);
    Ok(sender.send_request(request).await?)
}

#[cfg(not(unix))]
async fn send_unix<B>(_path: &std::path::Path, _request: Request<B>) -> Result<Response<Incoming>> {
    anyhow::bail!("Unix sockets are not supported on this platform")
}

/// Where to reach a TCP listener from this machine.
fn tcp_origin(mut addr: SocketAddr) -> String {
    if addr.ip().is_unspecified() {
        addr.set_ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    format!("http://{addr}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_listeners_are_reached_over_loopback() {
        for (listen, origin) in [
            ("0.0.0.0:8080", "http://127.0.0.1:8080"),
            ("[::]:80", "http://127.0.0.1:80"),
            ("192.0.2.1:80", "http://192.0.2.1:80"),
            ("[::1]:8080", "http://[::1]:8080"),
        ] {
            assert_eq!(tcp_origin(listen.parse().unwrap()), origin);
        }
    }
}
