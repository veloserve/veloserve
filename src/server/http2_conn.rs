//! HTTP/2 connections, negotiated through ALPN on the TLS listener.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::{pin, Pin};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::{Body, Frame, SizeHint};
use hyper::header::{HeaderValue, CONTENT_LENGTH};
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper::{Method, Request, Response};
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use tokio::time::Instant;
use tracing::{debug, error};

use super::{handle_request, idle_timeout, is_benign_connection_error, CacheWarmer, TokioExecutor};
use crate::cache::CacheManager;
use crate::config::Config;
use crate::php::PhpPool;

/// Concurrent requests allowed on one connection. `max_connections` counts
/// connections, so this bounds what a single slot can carry. hyper's default is
/// the same today but is documented as subject to change.
const MAX_CONCURRENT_STREAMS: u32 = 200;

/// Response bytes handed to hyper at a time. hyper asks for the next chunk only
/// when the client has room for it, so a response counts as open until its last
/// chunk is accepted instead of from the moment it is buffered.
const CHUNK_SIZE: usize = 64 * 1024;

/// Serve one HTTP/2 connection to completion.
///
/// hyper's HTTP/2 server has no counterpart to HTTP/1's `header_read_timeout`,
/// so `keepalive_timeout` is enforced here. Without it a client could hold a
/// `max_connections` slot forever by opening a connection and going quiet.
pub(super) async fn serve<I>(
    io: TokioIo<I>,
    remote_addr: SocketAddr,
    config: Arc<Config>,
    cache: Arc<CacheManager>,
    warmer: Arc<CacheWarmer>,
    php_pool: Arc<PhpPool>,
) where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let idle = idle_timeout(&config);
    let activity = Arc::new(Activity::new());

    let service = {
        let activity = activity.clone();
        service_fn(move |req: Request<hyper::body::Incoming>| {
            let open = activity.open();
            let is_head = req.method() == Method::HEAD;
            let config = config.clone();
            let cache = cache.clone();
            let warmer = warmer.clone();
            let php_pool = php_pool.clone();
            async move {
                let response =
                    handle_request(req, remote_addr, config, cache, warmer, php_pool, true).await?;
                Ok::<_, hyper::Error>(track(response, is_head, open).await)
            }
        })
    };

    let mut conn = pin!(http2::Builder::new(TokioExecutor)
        .max_concurrent_streams(MAX_CONCURRENT_STREAMS)
        .serve_connection(io, service));

    let mut closing = false;
    let served = loop {
        let Some(limit) = idle else {
            break conn.await;
        };
        tokio::select! {
            served = conn.as_mut() => break served,
            _ = activity.idle_for(limit) => {}
        }
        if closing {
            debug!(
                "HTTP/2 connection from {} did not close, dropping it",
                remote_addr
            );
            return;
        }
        // Ask the client to leave, then give it one more idle period to do so.
        debug!("HTTP/2 connection from {} is idle, closing", remote_addr);
        conn.as_mut().graceful_shutdown();
        activity.touch();
        closing = true;
    };

    if let Err(e) = served {
        if is_benign_connection_error(&e) {
            debug!("HTTP/2 connection from {} closed: {}", remote_addr, e);
        } else {
            error!("HTTP/2 connection error from {}: {}", remote_addr, e);
        }
    }
}

/// Open requests on one connection, and when the last one finished.
struct Activity(Mutex<(usize, Instant)>);

impl Activity {
    fn new() -> Self {
        Self(Mutex::new((0, Instant::now())))
    }

    fn open(self: &Arc<Self>) -> OpenRequest {
        self.0.lock().0 += 1;
        OpenRequest(self.clone())
    }

    fn touch(&self) {
        self.0.lock().1 = Instant::now();
    }

    /// Resolve once no request has been open for `limit`.
    async fn idle_for(&self, limit: Duration) {
        loop {
            let now = Instant::now();
            let (open, last) = *self.0.lock();
            let deadline = if open > 0 { now } else { last } + limit;
            if deadline <= now {
                return;
            }
            tokio::time::sleep_until(deadline).await;
        }
    }
}

/// Counts as an open request until dropped, however the request ends.
struct OpenRequest(Arc<Activity>);

impl Drop for OpenRequest {
    fn drop(&mut self) {
        let mut state = self.0 .0.lock();
        state.0 -= 1;
        state.1 = Instant::now();
    }
}

/// Turn a handler response into one that keeps its request open until sent.
async fn track(
    response: Response<Full<Bytes>>,
    is_head: bool,
    open: OpenRequest,
) -> Response<TrackedBody> {
    use http_body_util::BodyExt;

    let (mut parts, body) = response.into_parts();
    let mut data = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(never) => match never {},
    };
    // hyper drops the body of a HEAD response on HTTP/1 but not on HTTP/2.
    if is_head && !data.is_empty() {
        parts
            .headers
            .entry(CONTENT_LENGTH)
            .or_insert_with(|| HeaderValue::from(data.len()));
        data = Bytes::new();
    }
    Response::from_parts(parts, TrackedBody { data, _open: open })
}

struct TrackedBody {
    data: Bytes,
    _open: OpenRequest,
}

impl Body for TrackedBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if self.data.is_empty() {
            return Poll::Ready(None);
        }
        let len = self.data.len().min(CHUNK_SIZE);
        Poll::Ready(Some(Ok(Frame::data(self.data.split_to(len)))))
    }

    fn is_end_stream(&self) -> bool {
        self.data.is_empty()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.data.len() as u64)
    }
}
