//! gzip for pages and JSON. A folder of 2,000 files is 2.5 MB of very repetitive HTML; it
//! packs to a few percent of that in a few milliseconds, which counts most over the home
//! line's upload.
//!
//! Only answers whose whole body is ready are packed: pages, JSON and generated
//! stylesheets. Users' files go out as they are (ranges, checksums, and most are packed
//! already), and streamed answers (search, tree) keep flowing.
//!
//! Sizes of packed pages can leak a secret next to text an attacker chooses (BREACH). What
//! our pages hold is the CSRF token, and it is worth nothing alone: a forged request also
//! needs the session cookie, which browsers don't send with other sites' POSTs
//! (`SameSite=Lax`), and the right `Origin`.

use super::client::ClientInfo;
use crate::auth::perm::Origin;
use axum::body::{Body, HttpBody};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;
use flate2::Compression;
use flate2::write::GzEncoder;
use std::io::Write;

/// Smaller answers aren't worth it: over the internet (they fit in one packet anyway), and
/// at home, where the line is faster than the packing.
const MIN_REMOTE: u64 = 1400;
const MIN_LOCAL: u64 = 32 << 10;
/// From this size on, packing runs off the async threads.
const OFFLOAD: usize = 256 << 10;

/// Does the client take gzip?
pub fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|item| {
            let mut parts = item.split(';').map(str::trim);
            let gzip = parts.next().is_some_and(|c| c.eq_ignore_ascii_case("gzip"));
            // `gzip;q=0` refuses it.
            let refused = parts
                .filter_map(|p| p.strip_prefix("q="))
                .any(|q| q.parse::<f32>().is_ok_and(|q| q <= 0.0));
            gzip && !refused
        })
}

/// Say that the answer depends on the client's encodings, and whether it is packed.
pub fn mark(headers: &mut HeaderMap, packed: bool) {
    headers.append(header::VARY, HeaderValue::from_static("accept-encoding"));
    if packed {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
}

/// Our own pages, JSON and stylesheets. Everything with a validator or ranges is a file (or
/// an asset, which has its packed copy).
fn packable(h: &HeaderMap) -> bool {
    let ours = h
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| {
            ["text/html", "application/json", "text/css"]
                .iter()
                .any(|own| t.starts_with(own))
        });
    ours && ![
        header::CONTENT_ENCODING,
        header::CONTENT_RANGE,
        header::CONTENT_DISPOSITION,
        header::ACCEPT_RANGES,
        header::ETAG,
    ]
    .iter()
    .any(|name| h.contains_key(name))
}

pub async fn layer(req: Request, next: Next) -> Response {
    let gzip = accepts_gzip(req.headers());
    let min = match req.extensions().get::<ClientInfo>() {
        Some(c) if c.origin == Origin::Local => MIN_LOCAL,
        _ => MIN_REMOTE,
    };
    let mut res = next.run(req).await;
    if !packable(res.headers()) {
        return res;
    }
    // The exact size is known when the body is complete, not for a stream.
    let ready = res.body().size_hint().exact().is_some_and(|n| n >= min);
    if !gzip || !ready {
        mark(res.headers_mut(), false);
        return res;
    }
    let (mut parts, body) = res.into_parts();
    let Ok(plain) = axum::body::to_bytes(body, usize::MAX).await else {
        // A complete body has nothing left that can fail.
        return Response::from_parts(parts, Body::empty());
    };
    let packed = if plain.len() >= OFFLOAD {
        let plain = plain.clone();
        tokio::task::spawn_blocking(move || pack(&plain))
            .await
            .ok()
            .flatten()
    } else {
        pack(&plain)
    };
    mark(&mut parts.headers, packed.is_some());
    parts.headers.remove(header::CONTENT_LENGTH);
    match packed {
        Some(p) => Response::from_parts(parts, Body::from(p)),
        None => Response::from_parts(parts, Body::from(plain)),
    }
}

fn pack(plain: &[u8]) -> Option<Vec<u8>> {
    let mut z = GzEncoder::new(
        Vec::with_capacity(plain.len() / 8),
        // The fastest level: markup repeats so much that the others save little.
        Compression::fast(),
    );
    z.write_all(plain).ok()?;
    z.finish().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn who_takes_gzip() {
        let takes = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::ACCEPT_ENCODING, v.parse().unwrap());
            accepts_gzip(&h)
        };
        assert!(takes("gzip, deflate, br, zstd"));
        assert!(takes("br;q=1.0, GZIP;q=0.5"));
        assert!(!takes("gzip;q=0, br"));
        assert!(!takes("br"));
        assert!(!takes(""));
        assert!(!accepts_gzip(&HeaderMap::new()));
    }

    #[test]
    fn only_our_own_answers() {
        let h = |list: &[(&'static str, &str)]| {
            let mut h = HeaderMap::new();
            for (k, v) in list {
                h.insert(*k, v.parse().unwrap());
            }
            packable(&h)
        };
        assert!(h(&[("content-type", "text/html; charset=utf-8")]));
        assert!(h(&[("content-type", "application/json")]));
        assert!(!h(&[("content-type", "image/jpeg")]));
        // A user's own HTML file.
        assert!(!h(&[
            ("content-type", "text/html; charset=utf-8"),
            ("accept-ranges", "bytes")
        ]));
    }

    #[test]
    fn packs_and_unpacks() {
        let page = "<tr class=\"files__row\"><td>Größe</td></tr>\n".repeat(5000);
        let packed = pack(page.as_bytes()).unwrap();
        assert!(packed.len() * 20 < page.len());
        let mut back = String::new();
        flate2::read::GzDecoder::new(&packed[..])
            .read_to_string(&mut back)
            .unwrap();
        assert!(back == page);
    }
}
