use bytes::{Bytes, BytesMut};
use futures_util::Stream;
use headers::{ContentLength, HeaderMapExt};
use http_body_util::{combinators::BoxBody, BodyExt, Full};
use hyper::{
    body::{Body, Incoming},
    header::{HeaderMap, HeaderValue, CONTENT_TYPE, CONNECTION, COOKIE},
    Request, Response, StatusCode, Version,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::AsyncRead;
use tokio_util::io::poll_read_buf;

/// 统一响应体类型：`BoxBody<Bytes, anyhow::Error>`（`server::Response` 的别名源）。
pub type BoxResponse = Response<BoxBody<Bytes, anyhow::Error>>;

#[derive(Debug)]
pub struct IncomingStream {
    inner: Incoming,
}

impl IncomingStream {
    pub fn new(inner: Incoming) -> Self {
        Self { inner }
    }
}

impl Stream for IncomingStream {
    type Item = Result<Bytes, anyhow::Error>;

    #[inline]
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            match futures_util::ready!(Pin::new(&mut self.inner).poll_frame(cx)?) {
                Some(frame) => match frame.into_data() {
                    Ok(data) => return Poll::Ready(Some(Ok(data))),
                    Err(_frame) => {}
                },
                None => return Poll::Ready(None),
            }
        }
    }
}

pin_project_lite::pin_project! {
    pub struct LengthLimitedStream<R> {
        #[pin]
        reader: Option<R>,
        remaining: usize,
        buf: BytesMut,
        capacity: usize,
    }
}

impl<R> LengthLimitedStream<R> {
    pub fn new(reader: R, limit: usize) -> Self {
        Self {
            reader: Some(reader),
            remaining: limit,
            buf: BytesMut::new(),
            capacity: 4096,
        }
    }
}

impl<R: AsyncRead> Stream for LengthLimitedStream<R> {
    type Item = std::io::Result<Bytes>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut this = self.as_mut().project();

        if *this.remaining == 0 {
            self.project().reader.set(None);
            return Poll::Ready(None);
        }

        let reader = match this.reader.as_pin_mut() {
            Some(r) => r,
            None => return Poll::Ready(None),
        };

        if this.buf.capacity() == 0 {
            this.buf.reserve(*this.capacity);
        }

        match poll_read_buf(reader, cx, &mut this.buf) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(err)) => {
                self.project().reader.set(None);
                Poll::Ready(Some(Err(err)))
            }
            Poll::Ready(Ok(0)) => {
                self.project().reader.set(None);
                Poll::Ready(None)
            }
            Poll::Ready(Ok(_)) => {
                let mut chunk = this.buf.split();
                let chunk_size = (*this.remaining).min(chunk.len());
                chunk.truncate(chunk_size);
                *this.remaining -= chunk_size;
                Poll::Ready(Some(Ok(chunk.freeze())))
            }
        }
    }
}

pub fn body_full(content: impl Into<hyper::body::Bytes>) -> BoxBody<Bytes, anyhow::Error> {
    Full::new(content.into())
        .map_err(anyhow::Error::new)
        .boxed()
}

/// 解析 URL 查询串（`application/x-www-form-urlencoded`）。
/// WebDAV 入口、`/.cld/api` 与分享路由共用同一份实现。
pub fn query_params<B>(req: &Request<B>) -> HashMap<String, String> {
    form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// 读取 Cookie 头中指定名称的非空值（会话 Cookie 与分享提取码 Cookie 共用）。
pub fn cookie_value(headers: &HeaderMap<HeaderValue>, name: &str) -> Option<String> {
    let raw = headers.get(COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let part = part.trim();
        if let Some(v) = part
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('='))
        {
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 写出 JSON 响应：统一 `code/msg/data` 包裹、`application/json; charset=utf-8`、`no-store`。
pub fn json_reply(res: &mut BoxResponse, status: StatusCode, body: &Value) {
    let data = serde_json::to_vec(body).unwrap_or_else(|_| {
        b"{\"code\":500,\"msg\":\"serialize error\",\"data\":null}".to_vec()
    });
    res.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    res.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    res.headers_mut().typed_insert(ContentLength(data.len() as u64));
    *res.status_mut() = status;
    *res.body_mut() = body_full(Bytes::from(data));
}

/// 写出统一错误 JSON：`{"code": <HTTP 状态码>, "msg": <消息>, "data": null}`。
pub fn json_error(res: &mut BoxResponse, status: StatusCode, msg: &str) {
    json_reply(
        res,
        status,
        &serde_json::json!({"code": status.as_u16(), "msg": msg, "data": null}),
    );
}

const MAX_DRAIN_BYTES: usize = 64 * 1024;
const DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

fn has_connection_close<B>(res: &Response<B>) -> bool {
    res.headers().get_all(CONNECTION).iter().any(|v| {
        v.to_str().ok().is_some_and(|v| {
            v.split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("close"))
        })
    })
}

/// Drain small unread HTTP/1.1 request bodies (such as WebDAV `PROPFIND` XML or
/// rejected `401` requests) before returning a response so `hyper` keeps the
/// keep-alive connection open. If the unread body exceeds the cap or times out,
/// explicitly send `Connection: close` so clients do not pool a closing socket.
pub async fn drain_or_close_body<B>(
    mut body: Incoming,
    req_version: Version,
    expect_continue: bool,
    res: &mut Response<B>,
) {
    if req_version != Version::HTTP_11 || body.is_end_stream() {
        return;
    }
    if has_connection_close(res) {
        return;
    }

    // Polling the body would make hyper send `100 Continue` before the final
    // response. For a rejected request, that invites the client to upload the
    // body first. Skip draining and tell the client the connection will close.
    if expect_continue {
        res.headers_mut()
            .insert(CONNECTION, HeaderValue::from_static("close"));
        return;
    }

    let mut drained: usize = 0;
    let ok = tokio::time::timeout(DRAIN_TIMEOUT, async {
        while let Some(frame) = body.frame().await {
            match frame {
                Ok(frame) => {
                    if let Some(data) = frame.data_ref() {
                        drained = drained.saturating_add(data.len());
                        if drained > MAX_DRAIN_BYTES {
                            return false;
                        }
                    }
                }
                Err(_) => return false,
            }
        }
        true
    })
    .await
    .unwrap_or(false);

    if !ok {
        res.headers_mut()
            .insert(CONNECTION, HeaderValue::from_static("close"));
    }
}

#[cfg(test)]
mod tests {
    use super::{cookie_value, query_params};
    use hyper::header::{HeaderMap, HeaderValue, COOKIE};
    use hyper::Request;

    #[test]
    fn test_query_params_and_cookie_value() {
        let req = Request::builder()
            .uri("/x?path=%2Fa%2Bb&flag=&space=a+b")
            .body(())
            .unwrap();
        let q = query_params(&req);
        assert_eq!(q.get("path").map(String::as_str), Some("/a+b"));
        assert_eq!(q.get("flag").map(String::as_str), Some(""));
        assert_eq!(q.get("space").map(String::as_str), Some("a b"));

        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, HeaderValue::from_static("cld_sid=abc; cld_share_x=1"));
        assert_eq!(cookie_value(&headers, "cld_sid").as_deref(), Some("abc"));
        assert_eq!(cookie_value(&headers, "cld_share_x").as_deref(), Some("1"));
        assert_eq!(cookie_value(&headers, "cld_sid_x"), None);
        assert_eq!(cookie_value(&headers, "missing"), None);
    }
}
