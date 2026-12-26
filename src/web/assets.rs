//! Static files embedded at build time (see build.rs), served under /.cc/assets/.

use super::compress;
use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

/// One embedded file.
struct Asset {
    name: &'static str,
    /// Of its contents: the version in its URL and its ETag.
    hash: &'static str,
    bytes: &'static [u8],
    /// The same, compressed, where that is worth it.
    gzip: Option<&'static [u8]>,
}

// `ASSETS`, sorted by name.
include!(concat!(env!("OUT_DIR"), "/assets.rs"));

fn find(path: &str) -> Option<&'static Asset> {
    let at = ASSETS.binary_search_by(|a| a.name.cmp(path)).ok()?;
    Some(&ASSETS[at])
}

/// URL of an asset with a content version, so browsers may cache it for a year.
pub fn url(path: &str) -> String {
    match find(path) {
        Some(a) => format!("/.cc/assets/{path}?v={}", &a.hash[..12]),
        None => format!("/.cc/assets/{path}"),
    }
}

/// Is `path` embedded?
pub fn has(path: &str) -> bool {
    find(path).is_some()
}

/// Stylesheet URL of a skin, if that skin is embedded.
pub fn skin_css(skin: &str) -> Option<String> {
    let path = format!("skins/{skin}.css");
    has(&path).then(|| url(&path))
}

/// Skins found in the embedded assets (`skins/<name>.css`), sorted.
pub fn skins() -> Vec<&'static str> {
    ASSETS
        .iter()
        .filter_map(|a| a.name.strip_prefix("skins/")?.strip_suffix(".css"))
        .collect()
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next() {
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("jpg") => "image/jpeg",
        Some("woff2") => "font/woff2",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("webmanifest") => "application/manifest+json",
        Some("json") => "application/json",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

pub async fn serve(Path(path): Path<String>, uri: Uri, headers: HeaderMap) -> Response {
    let Some(asset) = find(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let packed = asset.gzip.filter(|_| compress::accepts_gzip(&headers));
    // Each encoding has its own tag (RFC 9110, 8.8.3).
    let encoding = if packed.is_some() { "-gz" } else { "" };
    let etag = format!("\"{}{encoding}\"", asset.hash);
    let version = format!("v={}", &asset.hash[..12]);
    let versioned = uri
        .query()
        .is_some_and(|q| q.split('&').any(|kv| kv == version));
    let cache = if versioned {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600"
    };
    let not_modified = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag || t.trim() == "*"));
    if not_modified {
        return (
            StatusCode::NOT_MODIFIED,
            [(header::ETAG, etag), (header::CACHE_CONTROL, cache.into())],
        )
            .into_response();
    }
    let mut res = (
        [
            (header::CONTENT_TYPE, content_type(&path).to_string()),
            (header::ETAG, etag),
            (header::CACHE_CONTROL, cache.to_string()),
        ],
        packed.unwrap_or(asset.bytes),
    )
        .into_response();
    if asset.gzip.is_some() {
        compress::mark(res.headers_mut(), packed.is_some());
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_found_and_text_has_a_small_copy() {
        assert!(ASSETS.windows(2).all(|w| w[0].name < w[1].name));
        for a in ASSETS {
            assert!(std::ptr::eq(find(a.name).unwrap(), a));
        }
        assert!(!has("nothing.css"));
        let css = find("app.css").unwrap();
        let mut plain = Vec::new();
        std::io::Read::read_to_end(
            &mut flate2::read::GzDecoder::new(css.gzip.unwrap()),
            &mut plain,
        )
        .unwrap();
        assert!(plain == css.bytes);
        assert!(css.gzip.unwrap().len() * 3 < css.bytes.len());
        assert!(
            ASSETS
                .iter()
                .all(|a| !a.name.ends_with(".woff2") || a.gzip.is_none())
        );
    }

    #[tokio::test]
    async fn the_small_copy_goes_to_who_takes_it() {
        let get = async |accept: Option<&str>, etag: Option<&str>| {
            let mut h = HeaderMap::new();
            if let Some(a) = accept {
                h.insert(header::ACCEPT_ENCODING, a.parse().unwrap());
            }
            if let Some(t) = etag {
                h.insert(header::IF_NONE_MATCH, t.parse().unwrap());
            }
            let uri: Uri = url("app.css").parse().unwrap();
            let res = serve(Path("app.css".into()), uri, h).await;
            let (parts, body) = res.into_parts();
            let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            (parts, body.len())
        };
        let (plain, len) = get(None, None).await;
        assert_eq!(len, find("app.css").unwrap().bytes.len());
        assert!(!plain.headers.contains_key(header::CONTENT_ENCODING));
        assert_eq!(plain.headers[header::VARY], "accept-encoding");
        let (packed, small) = get(Some("gzip, br"), None).await;
        assert_eq!(packed.headers[header::CONTENT_ENCODING], "gzip");
        assert!(small < len);
        let tag = packed.headers[header::ETAG].to_str().unwrap().to_string();
        assert_ne!(tag, plain.headers[header::ETAG]);
        let (again, none) = get(Some("gzip, br"), Some(&tag)).await;
        assert_eq!((again.status, none), (StatusCode::NOT_MODIFIED, 0));
    }

    /// The skin default backgrounds from the design branch are embedded, a light twin for
    /// every dark one; they take effect once the skin stylesheets are embedded too.
    #[test]
    fn skin_pictures_are_embedded_in_both_themes() {
        let skins: Vec<String> = ["anime", "classic", "gaming", "modern", "sleek"]
            .map(String::from)
            .into();
        let p = crate::appearance::skin_pictures(&skins, has);
        assert_eq!(
            p.keys().map(String::as_str).collect::<Vec<_>>(),
            ["anime", "gaming", "sleek"]
        );
        for (skin, pic) in &p {
            assert_eq!(pic.dark, format!("backgrounds/default-{skin}-dark.svg"));
            assert_eq!(
                pic.light.as_deref(),
                Some(format!("backgrounds/default-{skin}-light.svg").as_str())
            );
            assert_eq!(content_type(&pic.dark), "image/svg+xml");
        }
    }
}
