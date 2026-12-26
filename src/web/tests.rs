//! HTTP tests against the full router with temp-dir volumes.

use super::*;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use std::io::Cursor;
use std::net::SocketAddr;
use tower::ServiceExt;

struct Env {
    _tmp: tempfile::TempDir,
    state: Shared,
}

struct Res {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Res {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    }
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    std::fs::create_dir_all(r.join("medien/Urlaub Gardasee")).unwrap();
    std::fs::write(r.join("medien/Urlaub Gardasee/IMG_2041.jpg"), b"jpegdata").unwrap();
    std::fs::write(r.join("medien/a.txt"), b"0123456789").unwrap();
    std::fs::write(r.join("medien/page.html"), b"<script>alert(1)</script>").unwrap();
    std::fs::create_dir(r.join("medien/.git")).unwrap();
    std::fs::create_dir(r.join("medien/.chestcraft-trash")).unwrap();
    std::fs::write(r.join("outside.txt"), b"secret").unwrap();
    std::os::unix::fs::symlink(r.join("outside.txt"), r.join("medien/escape")).unwrap();
    std::fs::create_dir_all(r.join("share")).unwrap();
    std::fs::write(r.join("share/hello.txt"), b"hello").unwrap();
    std::fs::create_dir_all(r.join("backups")).unwrap();
    std::fs::write(r.join("backups/dump.bin"), b"x").unwrap();
    std::fs::create_dir_all(r.join("eingang")).unwrap();
    let cfg = Config::from_toml_str(&format!(
        r#"
        [server]
        public_url = "https://files.example.org"
        trusted_proxies = ["192.0.2.10", "192.0.2.11"]
        remote_proxies = ["192.0.2.10"]
        [paths]
        state_dir = "{0}/state"
        cache_dir = "{0}/cache"
        backup_dir = "{0}/backup"
        [volumes.Medien]
        path = "{0}/medien"
        [volumes.Share]
        path = "{0}/share"
        public = true
        [volumes.Backups]
        path = "{0}/backups"
        remote = false
        [volumes.Eingang]
        path = "{0}/eingang"
        stage_folder_uploads = true
        trash_days = 1
        [uploads]
        chunk_mib = 1
        [roles.familie]
        Medien = "rwmd"
        Eingang = "rw"
        [roles.leser]
        Medien = "r"
        [roles.teiler]
        Medien = "rwmds"
        "#,
        r.display()
    ))
    .unwrap();
    let db = open_db(&cfg).unwrap();
    let mut state = AppState::new(cfg, I18n::builtin(), db, &Default::default());
    // Tests pick their skins: the embedded ones would change what every page renders.
    state.skins = Vec::new();
    state.skin_pictures = Default::default();
    Env {
        state: Arc::new(state),
        _tmp: tmp,
    }
}

/// A full server state on temp-dir volumes, for tests in other modules.
pub(super) fn state_for_tests() -> (Shared, tempfile::TempDir) {
    let e = env();
    (e.state, e._tmp)
}

impl Env {
    fn act_as(&self, p: Option<Principal>) {
        *self.state.test_principal.lock().unwrap() = p;
    }

    async fn send(&self, method: &str, uri: &str, peer: &str, headers: &[(&str, &str)]) -> Res {
        self.send_body(method, uri, peer, headers, String::new())
            .await
    }

    async fn send_body(
        &self,
        method: &str,
        uri: &str,
        peer: &str,
        headers: &[(&str, &str)],
        body: String,
    ) -> Res {
        let mut b = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let mut req = b.body(Body::from(body)).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 40000)));
        let res = router(self.state.clone()).oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec();
        Res {
            status,
            headers,
            body,
        }
    }

    async fn get(&self, uri: &str) -> Res {
        self.send("GET", uri, "127.0.0.1", &[]).await
    }

    async fn get_h(&self, uri: &str, headers: &[(&str, &str)]) -> Res {
        self.send("GET", uri, "127.0.0.1", headers).await
    }
}

fn admin() -> Principal {
    Principal::Admin {
        name: "admin".into(),
    }
}

fn zip_names(body: &[u8]) -> Vec<String> {
    let archive = zip::ZipArchive::new(Cursor::new(body.to_vec())).unwrap();
    archive
        .file_names()
        .map(|n| n.unwrap().into_owned())
        .collect()
}

#[tokio::test]
async fn anonymous_sees_public_volumes_and_a_sign_in_link() {
    let e = env();
    let r = e.get("/").await;
    assert_eq!(r.status, StatusCode::OK);
    let t = r.text();
    assert!(
        t.contains(">Share<") && !t.contains("Medien") && !t.contains("Backups"),
        "{t}"
    );
    assert!(t.contains("/.cc/login"));
}

#[tokio::test]
async fn anonymous_is_sent_to_sign_in_for_private_volumes() {
    let e = env();
    let r = e.get("/Medien/Urlaub%20Gardasee/?zip").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(
        r.header("location"),
        "/.cc/login?next=%2FMedien%2FUrlaub%2520Gardasee%2F%3Fzip"
    );
}

#[tokio::test]
async fn admin_listing_hides_dotfiles_until_asked_and_never_shows_internals() {
    let e = env();
    e.act_as(Some(admin()));
    let t = e.get("/Medien/").await.text();
    assert!(t.contains("Urlaub Gardasee") && t.contains("a.txt"), "{t}");
    assert!(
        !t.contains(".git") && !t.contains(".chestcraft-trash") && !t.contains(">escape<"),
        "{t}"
    );
    let t = e.get("/Medien/?hidden=1").await.text();
    assert!(
        t.contains(".git") && !t.contains(".chestcraft-trash"),
        "{t}"
    );
}

#[tokio::test]
async fn non_admins_cant_reach_hidden_paths() {
    let e = env();
    e.act_as(Some(Principal::User {
        name: "jana".into(),
        role: "nobody".into(),
    }));
    // A user without a role on Share still reads it because it's public, but not dot-paths.
    assert_eq!(e.get("/Share/hello.txt").await.status, StatusCode::OK);
    assert_eq!(e.get("/Medien/").await.status, StatusCode::NOT_FOUND);
    e.act_as(Some(admin()));
    assert_eq!(e.get("/Medien/.git/").await.status, StatusCode::OK);
}

#[tokio::test]
async fn folders_without_trailing_slash_redirect() {
    let e = env();
    e.act_as(Some(admin()));
    let r = e.get("/Medien").await;
    assert_eq!(
        (r.status, r.header("location")),
        (StatusCode::PERMANENT_REDIRECT, "/Medien/")
    );
    let r = e.get("/Medien/Urlaub%20Gardasee?sort=size").await;
    assert_eq!(r.header("location"), "/Medien/Urlaub%20Gardasee/?sort=size");
    let r = e.get("/Medien/a.txt/").await;
    assert_eq!(r.header("location"), "/Medien/a.txt");
}

#[tokio::test]
async fn traversal_escapes_and_internals_are_not_found() {
    let e = env();
    e.act_as(Some(admin()));
    for uri in [
        "/Medien/../outside.txt",
        "/Medien/%2e%2e/outside.txt",
        "/Medien/..%2Foutside.txt",
        "/Medien/escape",
        "/Medien/.chestcraft-trash/",
        "/Nope/",
    ] {
        assert_eq!(e.get(uri).await.status, StatusCode::NOT_FOUND, "{uri}");
    }
    assert_eq!(e.get("/Medien/%ff").await.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn downloads_support_range_etag_and_head() {
    let e = env();
    e.act_as(Some(admin()));
    let r = e.get("/Medien/a.txt").await;
    assert_eq!(
        (r.status, r.text().as_str()),
        (StatusCode::OK, "0123456789")
    );
    assert_eq!(r.header("accept-ranges"), "bytes");
    assert_eq!(r.header("content-type"), "text/plain; charset=utf-8");
    assert!(r.header("content-disposition").starts_with("inline;"));
    let etag = r.header("etag").to_string();

    let r = e.get_h("/Medien/a.txt", &[("range", "bytes=2-5")]).await;
    assert_eq!(
        (r.status, r.text().as_str()),
        (StatusCode::PARTIAL_CONTENT, "2345")
    );
    assert_eq!(r.header("content-range"), "bytes 2-5/10");
    assert_eq!(
        e.get_h("/Medien/a.txt", &[("if-none-match", &etag)])
            .await
            .status,
        StatusCode::NOT_MODIFIED
    );
    let r = e.get_h("/Medien/a.txt", &[("range", "bytes=20-")]).await;
    assert_eq!(
        (r.status, r.header("content-range")),
        (StatusCode::RANGE_NOT_SATISFIABLE, "bytes */10")
    );
    let r = e
        .get_h(
            "/Medien/a.txt",
            &[("range", "bytes=2-5"), ("if-range", "\"old\"")],
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "stale If-Range sends the whole file"
    );
    assert!(
        e.get("/Medien/a.txt?dl")
            .await
            .header("content-disposition")
            .starts_with("attachment;")
    );

    let r = e.send("HEAD", "/Medien/a.txt", "127.0.0.1", &[]).await;
    assert_eq!(
        (r.status, r.header("content-length"), r.body.len()),
        (StatusCode::OK, "10", 0)
    );
}

#[tokio::test]
async fn html_files_download_sandboxed() {
    let e = env();
    e.act_as(Some(admin()));
    let r = e.get("/Medien/page.html").await;
    assert!(r.header("content-disposition").starts_with("attachment;"));
    assert!(r.header("content-security-policy").starts_with("sandbox"));
}

#[tokio::test]
async fn zip_of_a_folder_and_of_a_selection() {
    let e = env();
    e.act_as(Some(admin()));
    let r = e.get("/Medien/?zip").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), "application/zip");
    assert!(r.header("content-disposition").contains("Medien.zip"));
    assert_eq!(
        zip_names(&r.body),
        [
            "a.txt",
            "page.html",
            "Urlaub Gardasee/",
            "Urlaub Gardasee/IMG_2041.jpg"
        ]
    );

    let r = e.get("/Medien/?zip=1&n=a.txt&n=Urlaub+Gardasee").await;
    assert_eq!(
        zip_names(&r.body),
        ["a.txt", "Urlaub Gardasee/", "Urlaub Gardasee/IMG_2041.jpg"]
    );
    assert_eq!(
        e.get("/Medien/?zip=1&n=..%2Fx").await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        e.get("/Medien/?zip=1&n=.git").await.status,
        StatusCode::BAD_REQUEST
    );
    let names = zip_names(&e.get("/Medien/?zip=1&hidden=1&n=.git").await.body);
    assert_eq!(names, [".git/"]);
}

#[tokio::test]
async fn local_only_volumes_are_closed_from_the_internet() {
    let e = env();
    e.act_as(Some(admin()));
    let remote = [("cf-connecting-ip", "203.0.113.5")];
    assert_eq!(
        e.send("GET", "/Backups/", "192.0.2.10", &remote)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert!(
        !e.send("GET", "/", "192.0.2.10", &remote)
            .await
            .text()
            .contains("Backups")
    );
    assert_eq!(e.get("/Backups/").await.status, StatusCode::OK);
    assert!(e.get("/").await.text().contains("Backups"));
    // LAN through the reverse proxy is local.
    let lan = [("x-forwarded-for", "192.168.1.20")];
    assert_eq!(
        e.send("GET", "/Backups/", "192.0.2.11", &lan).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn every_response_carries_the_security_headers() {
    let e = env();
    let r = e.get("/").await;
    assert_eq!(r.header("x-content-type-options"), "nosniff");
    assert_eq!(r.header("referrer-policy"), "same-origin");
    assert_eq!(r.header("x-robots-tag"), "noindex, nofollow");
    assert_eq!(r.header("cache-control"), "private, no-cache");
    assert!(
        r.header("content-security-policy")
            .contains("default-src 'self'")
    );
    assert_eq!(r.header("x-frame-options"), "DENY");
    assert!(r.header("permissions-policy").contains("camera=()"));
    assert_eq!(r.header("cross-origin-opener-policy"), "same-origin");
    assert_eq!(r.header("cross-origin-resource-policy"), "same-origin");
    // HSTS only on HTTPS.
    assert_eq!(r.header("strict-transport-security"), "");
    let r = e.get("/Share/hello.txt").await;
    assert_eq!(r.header("cache-control"), "private, no-cache");
    assert_eq!(r.header("content-security-policy"), "");
    assert_eq!(r.header("cross-origin-resource-policy"), "same-origin");
}

#[tokio::test]
async fn api_tokens_post_needs_admin_and_a_csrf_token() {
    let e = env();
    // Anonymous → 404 (no leak that the admin route exists).
    let r = e
        .send_body(
            "POST",
            "/.cc/admin/api-tokens",
            "127.0.0.1",
            &[FORM],
            "op=add&label=sneaky".into(),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Signed-in non-admin with the right CSRF token → still 404.
    let gast = e.session("gast", "gast").await;
    let r = e
        .send_body(
            "POST",
            "/.cc/admin/api-tokens",
            "127.0.0.1",
            &[FORM, ("cookie", &gast.cookie), ("x-csrf-token", &gast.csrf)],
            form(&[("csrf", &gast.csrf), ("op", "add"), ("label", "sneaky")]),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Admin without a CSRF field → 403. The admin exists but the request fails the check.
    e.add_user("boss", "admin", PW, false);
    let cookie = cookie_of(&e.login("boss", PW).await);
    let page = e.get_h("/", &[("cookie", &cookie)]).await.text();
    let csrf = csrf_of(&page);
    let r = e
        .send_body(
            "POST",
            "/.cc/admin/api-tokens",
            "127.0.0.1",
            &[FORM, ("cookie", &cookie)],
            form(&[("op", "add"), ("label", "legit")]),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Admin with the right CSRF field and the right Origin → the page is served.
    let r = e
        .send_body(
            "POST",
            "/.cc/admin/api-tokens",
            "127.0.0.1",
            &[FORM, ("cookie", &cookie)],
            form(&[("csrf", &csrf), ("op", "add"), ("label", "legit")]),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.text().contains("ccs_"));
}

#[tokio::test]
async fn hsts_only_on_https_through_a_trusted_proxy() {
    let e = env();
    // Plain HTTP request from the LAN: no HSTS.
    let r = e.send("GET", "/", "127.0.0.1", &[]).await;
    assert_eq!(r.header("strict-transport-security"), "");
    // Through the tunnel (a trusted remote proxy) with HTTPS: HSTS is set.
    let r = e
        .send(
            "GET",
            "/",
            "192.0.2.10",
            &[
                ("cf-connecting-ip", "203.0.113.42"),
                ("x-forwarded-proto", "https"),
            ],
        )
        .await;
    assert!(
        r.header("strict-transport-security")
            .contains("max-age=31536000")
    );
    assert!(
        r.header("strict-transport-security")
            .contains("includeSubDomains")
    );
    // Untrusted peer forging the proto header: ignored, no HSTS.
    let r = e
        .send("GET", "/", "127.0.0.1", &[("x-forwarded-proto", "https")])
        .await;
    assert_eq!(r.header("strict-transport-security"), "");
}

#[tokio::test]
async fn robots_health_assets_and_methods() {
    let e = env();
    assert!(e.get("/robots.txt").await.text().contains("Disallow: /"));
    e.state.health.db_ok(now());
    e.state.health.set_latest(Snapshot::empty(now()));
    assert_eq!(e.get("/healthz").await.text(), "ok\n");
    let r = e.get("/.cc/assets/app.css").await;
    assert_eq!(
        (r.status, r.header("content-type")),
        (StatusCode::OK, "text/css; charset=utf-8")
    );
    let versioned = assets::url("app.css");
    assert!(
        e.get(&versioned)
            .await
            .header("cache-control")
            .contains("immutable")
    );
    assert_eq!(
        e.get("/.cc/assets/nope.css").await.status,
        StatusCode::NOT_FOUND
    );
    e.act_as(Some(admin()));
    let r = e.send("PATCH", "/Medien/", "127.0.0.1", &[]).await;
    assert_eq!(
        (r.status, r.header("allow")),
        (StatusCode::METHOD_NOT_ALLOWED, "GET, HEAD, POST")
    );
    let r = e.send("POST", "/Medien/a.txt", "127.0.0.1", &[]).await;
    assert_eq!(
        r.status,
        StatusCode::METHOD_NOT_ALLOWED,
        "forms post to folders"
    );
    let r = e
        .send_body(
            "POST",
            "/Medien/",
            "127.0.0.1",
            &[FORM],
            "op=mkdir&name=x".into(),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "changes need a session and its token"
    );
}

#[tokio::test]
async fn anonymous_downloads_are_limited_per_ip() {
    let e = env();
    let ip = "127.0.0.1".parse().unwrap();
    let held: Vec<_> = (0..4)
        .map(|_| e.state.limiter.try_acquire(ip, 4).unwrap())
        .collect();
    let r = e.get("/Share/hello.txt").await;
    assert_eq!(
        (r.status, r.header("retry-after")),
        (StatusCode::TOO_MANY_REQUESTS, "10")
    );
    drop(held);
    let r = e.get("/Share/hello.txt").await;
    assert_eq!((r.status, r.text().as_str()), (StatusCode::OK, "hello"));
    assert_eq!(
        e.state.limiter.active(ip),
        0,
        "the slot is released when the body is done"
    );
}

#[tokio::test]
async fn language_follows_cookie_then_browser() {
    let e = env();
    assert!(
        e.get_h("/", &[("accept-language", "de-DE,de;q=0.9")])
            .await
            .text()
            .contains("Öffentliche Ablagen")
    );
    let t = e
        .get_h(
            "/",
            &[("accept-language", "de"), ("cookie", "x=1; cc_lang=en")],
        )
        .await
        .text();
    assert!(
        t.contains("Public libraries") && t.contains("lang=\"en\""),
        "{t}"
    );
    let t = e.get_h("/", &[("cookie", "cc_theme=dark")]).await.text();
    assert!(t.contains("data-theme=\"dark\""), "{t}");
}

// --- accounts and sessions ---------------------------------------------------------------

use crate::auth::password;
use crate::db::{Session, User};

const FORM: (&str, &str) = ("content-type", "application/x-www-form-urlencoded");

fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| {
            format!(
                "{k}={}",
                percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn csrf_of(page: &str) -> String {
    let i = page.find("name=\"csrf\" value=\"").expect("csrf field") + 19;
    page[i..i + 32].to_string()
}

fn cookie_of(r: &Res) -> String {
    r.header("set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

impl Env {
    fn add_user(&self, name: &str, role: &str, pw: &str, must_change: bool) {
        self.state
            .db
            .put_user(&User {
                name: name.into(),
                role: role.into(),
                password_hash: password::hash(pw),
                must_change_password: must_change,
                disabled: false,
                created: 0,
                last_login: None,
                settings: Default::default(),
                known_remote_ips: vec![],
                kind: Default::default(),
            })
            .unwrap();
    }

    async fn login_from(
        &self,
        peer: &str,
        headers: &[(&str, &str)],
        user: &str,
        pw: &str,
        next: &str,
    ) -> Res {
        let mut h = vec![FORM];
        h.extend_from_slice(headers);
        let body = form(&[("username", user), ("password", pw), ("next", next)]);
        self.send_body("POST", "/.cc/login", peer, &h, body).await
    }

    async fn login(&self, user: &str, pw: &str) -> Res {
        self.login_from("127.0.0.1", &[], user, pw, "/").await
    }
}

const PW: &str = "richtig-lang-123";

#[tokio::test]
async fn sign_in_reach_private_volume_and_sign_out() {
    let e = env();
    e.add_user("Robin", "admin", PW, false);
    let r = e
        .login_from("127.0.0.1", &[], "robin", PW, "/Medien/")
        .await;
    assert_eq!(
        (r.status, r.header("location")),
        (StatusCode::SEE_OTHER, "/Medien/")
    );
    let set = r.header("set-cookie");
    assert!(
        set.contains("HttpOnly") && set.contains("SameSite=Lax") && !set.contains("Secure"),
        "{set}"
    );
    let cookie = cookie_of(&r);

    let page = e.get_h("/Medien/", &[("cookie", &cookie)]).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.text().contains("Signed in as Robin"));
    let csrf = csrf_of(&page.text());

    let out = e
        .send_body(
            "POST",
            "/.cc/logout",
            "127.0.0.1",
            &[FORM, ("cookie", &cookie)],
            form(&[("csrf", &csrf)]),
        )
        .await;
    assert_eq!(
        (out.status, out.header("location")),
        (StatusCode::SEE_OTHER, "/")
    );
    assert!(out.header("set-cookie").contains("Max-Age=0"));
    let after = e.get_h("/Medien/", &[("cookie", &cookie)]).await;
    assert_eq!(
        after.status,
        StatusCode::SEE_OTHER,
        "the old cookie no longer works"
    );

    let actions = e.audited(&["login", "logout"]).await;
    assert!(
        actions.contains(&"login".into()) && actions.contains(&"logout".into()),
        "{actions:?}"
    );
}

#[tokio::test]
async fn wrong_passwords_slow_down_that_address_only() {
    let e = env();
    e.add_user("jana", "familie", PW, false);
    for _ in 0..4 {
        let r = e.login("jana", "falsch-falsch").await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        assert!(r.text().contains("Username or password is wrong."));
    }
    let r = e.login("jana", "falsch-falsch").await;
    assert!(r.text().contains("Try again in 1 min"), "{}", r.text());
    let r = e.login("jana", PW).await;
    assert_eq!(
        r.status,
        StatusCode::TOO_MANY_REQUESTS,
        "even the right password waits"
    );
    // Someone else (another address through the LAN proxy) still gets in.
    let r = e
        .login_from(
            "192.0.2.11",
            &[("x-forwarded-for", "192.168.1.30")],
            "jana",
            PW,
            "/",
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn unknown_and_disabled_accounts_look_like_a_wrong_password() {
    let e = env();
    e.add_user("mika", "familie", PW, false);
    let mut u = e.state.db.user("mika").unwrap().unwrap();
    u.disabled = true;
    e.state.db.put_user(&u).unwrap();
    for user in ["nobody", "mika"] {
        let r = e.login(user, PW).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{user}");
        assert!(r.text().contains("Username or password is wrong."));
    }
}

#[tokio::test]
async fn first_sign_in_forces_a_new_password() {
    let e = env();
    e.add_user("Markus", "gast", "einmal-passwort", true);
    let r = e.login("markus", "einmal-passwort").await;
    assert_eq!(r.header("location"), "/.cc/password");
    let cookie = cookie_of(&r);
    let blocked = e.get_h("/", &[("cookie", &cookie)]).await;
    assert_eq!(
        (blocked.status, blocked.header("location")),
        (StatusCode::SEE_OTHER, "/.cc/password")
    );

    let page = e
        .get_h("/.cc/password", &[("cookie", &cookie)])
        .await
        .text();
    assert!(
        !page.contains("name=\"current\""),
        "no current password on the forced change"
    );
    let csrf = csrf_of(&page);
    let post = |new: &'static str, repeat: &'static str| {
        let body = form(&[("new", new), ("repeat", repeat), ("csrf", &csrf)]);
        let h = [FORM, ("cookie", cookie.as_str())];
        let e = &e;
        async move {
            e.send_body("POST", "/.cc/password", "127.0.0.1", &h, body)
                .await
        }
    };
    assert!(
        post("kurz", "kurz")
            .await
            .text()
            .contains("at least 10 characters")
    );
    assert!(
        post("lang-genug-1", "lang-genug-2")
            .await
            .text()
            .contains("don't match")
    );
    assert!(
        post("einmal-passwort", "einmal-passwort")
            .await
            .text()
            .contains("don't use here yet")
    );
    let ok = post("mein-neues-passwort", "mein-neues-passwort").await;
    assert_eq!(
        (ok.status, ok.header("location")),
        (StatusCode::SEE_OTHER, "/")
    );
    assert_eq!(
        e.get_h("/", &[("cookie", &cookie)]).await.status,
        StatusCode::OK
    );
    assert!(e.login("markus", "mein-neues-passwort").await.status == StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn csrf_and_origin_are_enforced() {
    let e = env();
    e.add_user("Robin", "admin", PW, false);
    let cookie = cookie_of(&e.login("robin", PW).await);
    let r = e
        .send_body(
            "POST",
            "/.cc/logout",
            "127.0.0.1",
            &[FORM, ("cookie", &cookie)],
            form(&[("csrf", "nope")]),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = e
        .login_from(
            "127.0.0.1",
            &[
                ("origin", "https://evil.example"),
                ("host", "files.example.org"),
            ],
            "robin",
            PW,
            "/",
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = e
        .login_from("127.0.0.1", &[], "robin", PW, "//evil.example")
        .await;
    assert_eq!(
        r.header("location"),
        "/",
        "foreign redirect targets are dropped"
    );
}

#[tokio::test]
async fn remote_admin_sessions_end_after_twelve_hours() {
    let e = env();
    e.add_user("Robin", "admin", PW, false);
    let now = super::auth::now();
    let old = crate::auth::session::create(
        "robin",
        "203.0.113.5".parse().unwrap(),
        true,
        now - 13 * 3600,
    );
    e.state
        .db
        .put_session(
            &old.id_hash,
            &Session {
                last_seen: now,
                ..old.session.clone()
            },
            true,
        )
        .unwrap();
    let cookie = format!("cc_session={}", old.cookie_value);
    let remote = [
        ("cf-connecting-ip", "203.0.113.5"),
        ("cookie", cookie.as_str()),
    ];
    let r = e.send("GET", "/Medien/", "192.0.2.10", &remote).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "treated as signed out");
    assert!(
        e.state.db.session(&old.id_hash).unwrap().is_none(),
        "and the session is gone"
    );
}

#[tokio::test]
async fn cookies_are_secure_behind_https() {
    let e = env();
    e.add_user("Robin", "admin", PW, false);
    let r = e
        .login_from(
            "192.0.2.10",
            &[
                ("cf-connecting-ip", "203.0.113.9"),
                ("x-forwarded-proto", "https"),
            ],
            "robin",
            PW,
            "/",
        )
        .await;
    let set = r.header("set-cookie");
    assert!(
        set.contains("; Secure") && set.contains(&format!("Max-Age={}", 12 * 3600)),
        "{set}"
    );
    let user = e.state.db.user("robin").unwrap().unwrap();
    assert_eq!(user.known_remote_ips, ["203.0.113.9"]);
}

// --- uploads, folders and the trash --------------------------------------------------------

const JSON: (&str, &str) = ("content-type", "application/json");
const MIB: usize = 1 << 20;

struct Login {
    cookie: String,
    csrf: String,
}

impl Env {
    fn root(&self) -> &std::path::Path {
        self._tmp.path()
    }

    async fn session(&self, name: &str, role: &str) -> Login {
        self.add_user(name, role, PW, false);
        let cookie = cookie_of(&self.login(name, PW).await);
        let page = self.get_h("/", &[("cookie", &cookie)]).await.text();
        Login {
            csrf: csrf_of(&page),
            cookie,
        }
    }

    async fn call(&self, s: &Login, method: &str, uri: &str, body: String) -> Res {
        self.send_body(
            method,
            uri,
            "127.0.0.1",
            &[JSON, ("cookie", &s.cookie), ("x-csrf-token", &s.csrf)],
            body,
        )
        .await
    }

    async fn put_chunk(&self, s: &Login, id: &str, n: u32, data: &[u8]) -> Res {
        self.put_chunk_at("/.cc", s, id, n, data).await
    }

    async fn put_chunk_at(&self, base: &str, s: &Login, id: &str, n: u32, data: &[u8]) -> Res {
        let mut b = Request::builder()
            .method("PUT")
            .uri(format!("{base}/upload/{id}/chunk/{n}"))
            .header("cookie", &s.cookie)
            .header("x-csrf-token", &s.csrf)
            .header("content-length", data.len());
        b = b.header("content-type", "application/octet-stream");
        let mut req = b.body(Body::from(data.to_vec())).unwrap();
        req.extensions_mut().insert(ConnectInfo(SocketAddr::new(
            "127.0.0.1".parse().unwrap(),
            40000,
        )));
        let res = router(self.state.clone()).oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec();
        Res {
            status,
            headers,
            body,
        }
    }

    /// Upload `data` completely; returns the response of `done`.
    async fn upload(
        &self,
        s: &Login,
        vol: &str,
        dir: &str,
        name: &str,
        data: &[u8],
        clash: &str,
    ) -> Res {
        self.upload_at("/.cc", s, vol, dir, name, data, clash).await
    }

    /// Like `upload`, against the API at `base` (`/s/<id>/.cc` for share visitors).
    #[allow(clippy::too_many_arguments)]
    async fn upload_at(
        &self,
        base: &str,
        s: &Login,
        vol: &str,
        dir: &str,
        name: &str,
        data: &[u8],
        clash: &str,
    ) -> Res {
        let body = serde_json::json!({
            "vol": vol, "dir": dir, "name": name, "size": data.len(),
            "mtime": 1_700_000_000_000i64, "clash": clash,
        });
        let r = self
            .call(s, "POST", &format!("{base}/upload"), body.to_string())
            .await;
        if r.status != StatusCode::CREATED {
            return r;
        }
        let st: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        let id = st["id"].as_str().unwrap().to_string();
        let chunk = st["chunk"].as_u64().unwrap() as usize;
        for (n, part) in data.chunks(chunk).enumerate().rev() {
            let c = self.put_chunk_at(base, s, &id, n as u32, part).await;
            assert_eq!(c.status, StatusCode::OK, "{}", c.text());
        }
        self.call(
            s,
            "POST",
            &format!("{base}/upload/{id}/done"),
            String::new(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_upload(
        &self,
        s: &Login,
        vol: &str,
        dir: &str,
        name: &str,
        size: usize,
        clash: &str,
        batch: Option<&str>,
    ) -> Res {
        let body = serde_json::json!({
            "vol": vol, "dir": dir, "name": name, "size": size,
            "mtime": 1_700_000_000_000i64, "clash": clash, "batch": batch,
        });
        self.call(s, "POST", "/.cc/upload", body.to_string()).await
    }

    async fn form_post(&self, s: &Login, uri: &str, pairs: &[(&str, &str)]) -> Res {
        let mut all = vec![("csrf", s.csrf.as_str())];
        all.extend_from_slice(pairs);
        self.send_body(
            "POST",
            uri,
            "127.0.0.1",
            &[FORM, ("cookie", &s.cookie)],
            form(&all),
        )
        .await
    }

    /// Audit actions, once `expected` are all written (audit writes don't block requests).
    async fn audited(&self, expected: &[&str]) -> Vec<String> {
        let mut actions = Vec::new();
        for _ in 0..100 {
            actions = self
                .state
                .db
                .recent_audit(50)
                .unwrap()
                .into_iter()
                .map(|a| a.action)
                .collect::<Vec<String>>();
            if expected.iter().all(|x| actions.iter().any(|a| a == x)) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        actions
    }
}

fn json_of(r: &Res) -> serde_json::Value {
    serde_json::from_slice(&r.body).unwrap_or_else(|_| panic!("not JSON: {}", r.text()))
}

#[tokio::test]
async fn chunked_upload_lands_with_its_mtime() {
    let e = env();
    let s = e.session("Robin", "admin").await;
    let data: Vec<u8> = (0..(2 * MIB + 123)).map(|i| (i % 251) as u8).collect();
    let r = e
        .upload(
            &s,
            "Medien",
            "Urlaub Gardasee",
            "Tag 1/Video.mp4",
            &data,
            "ask",
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        json_of(&r),
        serde_json::json!({"path": "Tag 1/Video.mp4", "renamed": false})
    );
    let path = e.root().join("medien/Urlaub Gardasee/Tag 1/Video.mp4");
    assert_eq!(std::fs::read(&path).unwrap(), data);
    use std::os::unix::fs::MetadataExt;
    assert_eq!(std::fs::metadata(&path).unwrap().mtime(), 1_700_000_000);
    assert!(e.audited(&["upload"]).await.contains(&"upload".to_string()));
    assert!(e.state.db.uploads().unwrap().is_empty());
}

#[tokio::test]
async fn upload_status_and_resume() {
    let e = env();
    let s = e.session("Robin", "admin").await;
    let data = vec![9u8; MIB + 10];
    let r = e
        .start_upload(&s, "Medien", "", "resume.bin", data.len(), "ask", None)
        .await;
    let id = json_of(&r)["id"].as_str().unwrap().to_string();
    assert_eq!(json_of(&r)["chunks"], 2);
    assert_eq!(
        e.put_chunk(&s, &id, 1, &data[MIB..]).await.status,
        StatusCode::OK
    );
    let st = json_of(
        &e.call(&s, "GET", &format!("/.cc/upload/{id}"), String::new())
            .await,
    );
    assert_eq!(st["have"], serde_json::json!([1]));
    // Wrong length and finishing early are refused.
    assert_eq!(
        e.put_chunk(&s, &id, 0, b"short").await.status,
        StatusCode::BAD_REQUEST
    );
    let early = e
        .call(&s, "POST", &format!("/.cc/upload/{id}/done"), String::new())
        .await;
    assert_eq!(
        (early.status, json_of(&early)["error"].as_str()),
        (StatusCode::CONFLICT, Some("incomplete"))
    );
    assert_eq!(
        e.put_chunk(&s, &id, 0, &data[..MIB]).await.status,
        StatusCode::OK
    );
    let done = e
        .call(&s, "POST", &format!("/.cc/upload/{id}/done"), String::new())
        .await;
    assert_eq!(done.status, StatusCode::OK);
    assert_eq!(
        std::fs::read(e.root().join("medien/resume.bin")).unwrap(),
        data
    );
}

#[tokio::test]
async fn name_clash_answers_and_replace_goes_to_the_trash() {
    let e = env();
    let s = e.session("Robin", "admin").await;
    let r = e
        .start_upload(&s, "Medien", "", "a.txt", 3, "ask", None)
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let j = json_of(&r);
    assert_eq!(j["clash"]["name"], "a.txt");
    assert_eq!(j["clash"]["size"], 10);
    assert_eq!(j["clash"]["can_replace"], true);
    assert!(j["message"].as_str().unwrap().contains("a.txt"));

    let r = e.upload(&s, "Medien", "", "a.txt", b"new", "rename").await;
    assert_eq!(json_of(&r)["path"], "a (1).txt");
    let r = e.upload(&s, "Medien", "", "a.txt", b"newer", "skip").await;
    assert_eq!(json_of(&r)["skipped"], true);
    let r = e
        .upload(&s, "Medien", "", "a.txt", b"newest", "replace")
        .await;
    assert_eq!(json_of(&r)["renamed"], false);
    assert_eq!(
        std::fs::read(e.root().join("medien/a.txt")).unwrap(),
        b"newest"
    );
    let trash = e.state.db.trash_items().unwrap();
    assert_eq!(trash.len(), 1);
    assert_eq!(
        (trash[0].path.as_str(), trash[0].reason.as_str()),
        ("a.txt", "replaced")
    );
}

#[tokio::test]
async fn upload_rights_are_checked() {
    let e = env();
    let leser = e.session("lena", "leser").await;
    let r = e
        .start_upload(&leser, "Medien", "", "x.txt", 1, "ask", None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Users without delete rights can't replace.
    let fam = e.session("jana", "familie").await;
    let r = e
        .start_upload(&fam, "Eingang", "", "x.txt", 1, "replace", None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = e
        .start_upload(&fam, "Backups", "", "x.txt", 1, "ask", None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = e
        .start_upload(&fam, "Medien", "", ".hidden", 1, "ask", None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "dot-names are admin-only");
    let r = e
        .start_upload(&fam, "Medien", "", "a/.chestcraft-trash/x", 1, "ask", None)
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = e
        .start_upload(&fam, "Medien", "", "../x", 1, "ask", None)
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Someone else's upload doesn't exist for you.
    let r = e
        .start_upload(&fam, "Medien", "", "mine.txt", 1, "ask", None)
        .await;
    let id = json_of(&r)["id"].as_str().unwrap().to_string();
    let admin = e.session("Robin", "admin").await;
    assert_eq!(
        e.put_chunk(&admin, &id, 0, b"x").await.status,
        StatusCode::NOT_FOUND
    );
    // No token, no session.
    let bad = Login {
        cookie: fam.cookie.clone(),
        csrf: "0".repeat(32),
    };
    assert_eq!(
        e.put_chunk(&bad, &id, 0, b"x").await.status,
        StatusCode::FORBIDDEN
    );
    let r = e
        .send_body("POST", "/.cc/upload", "127.0.0.1", &[JSON], "{}".into())
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // Cancel removes the data.
    let r = e
        .call(&fam, "DELETE", &format!("/.cc/upload/{id}"), String::new())
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        std::fs::read_dir(e.root().join("medien/.chestcraft-uploads"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn remote_uploads_to_a_home_only_volume_are_refused() {
    let e = env();
    let s = e.session("Robin", "admin").await;
    let body = serde_json::json!({"vol": "Backups", "dir": "", "name": "x", "size": 1});
    let r = e
        .send_body(
            "POST",
            "/.cc/upload",
            "192.0.2.10",
            &[
                JSON,
                ("cookie", &s.cookie),
                ("x-csrf-token", &s.csrf),
                ("cf-connecting-ip", "203.0.113.5"),
            ],
            body.to_string(),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn staged_folder_upload_appears_when_the_batch_is_done() {
    let e = env();
    let s = e.session("jana", "familie").await;
    let b = json_of(
        &e.call(
            &s,
            "POST",
            "/.cc/batch",
            r#"{"vol":"Eingang","dir":""}"#.into(),
        )
        .await,
    );
    assert_eq!(b["staged"], true);
    let batch = b["id"].as_str().unwrap().to_string();
    for name in ["Scan/a.pdf", "Scan/b/c.pdf"] {
        let r = e
            .start_upload(&s, "Eingang", "", name, 2, "ask", Some(&batch))
            .await;
        let id = json_of(&r)["id"].as_str().unwrap().to_string();
        e.put_chunk(&s, &id, 0, b"pd").await;
        let r = e
            .call(&s, "POST", &format!("/.cc/upload/{id}/done"), String::new())
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert!(!e.root().join("eingang/Scan").exists());
    }
    let r = e
        .call(
            &s,
            "POST",
            &format!("/.cc/batch/{batch}/done"),
            String::new(),
        )
        .await;
    assert_eq!(json_of(&r)["moved"], serde_json::json!([["Scan", "Scan"]]));
    assert!(e.root().join("eingang/Scan/b/c.pdf").is_file());
    assert!(
        e.audited(&["upload_folder"])
            .await
            .contains(&"upload_folder".to_string())
    );
}

#[tokio::test]
async fn listing_offers_changes_only_to_those_who_may() {
    let e = env();
    let fam = e.session("jana", "familie").await;
    let t = e.get_h("/Medien/", &[("cookie", &fam.cookie)]).await.text();
    assert!(
        t.contains("data-js=\"upload\"") && t.contains("value=\"mkdir\""),
        "{t}"
    );
    assert!(t.contains("value=\"delete\"") && t.contains("upload.js"));
    let leser = e.session("lena", "leser").await;
    let t = e
        .get_h("/Medien/", &[("cookie", &leser.cookie)])
        .await
        .text();
    assert!(!t.contains("data-js=\"upload\"") && !t.contains("value=\"delete\""));
    assert!(t.contains("value=\"zip\""));
    let t = e.get("/Share/").await.text();
    assert!(!t.contains("upload.js") && !t.contains("name=\"csrf\""));
}

/// The listing's script asks for folder sizes (`?du`) and sends the new-folder form with
/// `Accept: application/json`, so a taken name shows in the dialog.
#[tokio::test]
async fn folder_sizes_and_new_folder_json() {
    let e = env();
    e.put("medien/Urlaub/a.jpg", &[0u8; 300]);
    e.put("medien/Urlaub/Tag 1/b.jpg", &[0u8; 50]);
    e.put("medien/Urlaub/.dot", &[0u8; 7]);
    let json = |r: Res| serde_json::from_slice::<serde_json::Value>(&r.body).unwrap();
    let fam = e.session("jana", "familie").await;
    let c = [("cookie", fam.cookie.as_str())];
    let r = e.get_h("/Medien/Urlaub/?du", &c).await;
    assert_eq!(
        (r.status, r.header("cache-control")),
        (StatusCode::OK, "no-store")
    );
    assert_eq!(
        json(r),
        serde_json::json!({"bytes": 350, "files": 2, "dirs": 1, "complete": true})
    );
    // hidden=1 counts dot-names for admins only.
    let r = e.get_h("/Medien/Urlaub/?du&hidden=1", &c).await;
    assert_eq!(json(r)["bytes"], 350);
    // All folders of a listing at once, then the folder itself.
    e.put("medien/Urlaub/Tag 10/c.jpg", &[0u8; 5]);
    e.put("medien/Urlaub/Tag 2/d.jpg", &[0u8; 4]);
    let r = e.get_h("/Medien/Urlaub/?du=each&hidden=1", &c).await;
    assert_eq!(
        (r.status, r.header("cache-control")),
        (StatusCode::OK, "no-store")
    );
    assert_eq!(
        r.header("content-type"),
        "application/x-ndjson; charset=utf-8"
    );
    let lines: Vec<(Option<String>, u64)> = r
        .text()
        .lines()
        .map(|l| {
            let d: serde_json::Value = serde_json::from_str(l).unwrap();
            assert_eq!(d["complete"], true);
            (
                d.get("name").map(|n| n.as_str().unwrap().to_string()),
                d["bytes"].as_u64().unwrap(),
            )
        })
        .collect();
    let named = |n: &str, bytes| (Some(n.to_string()), bytes);
    assert_eq!(
        lines,
        [
            named("Tag 1", 50),
            named("Tag 2", 4),
            named("Tag 10", 5),
            (None, 359)
        ]
    );
    // No rights, no size; public volumes answer anonymous visitors.
    assert_ne!(e.get("/Medien/Urlaub/?du").await.status, StatusCode::OK);
    let r = e.get("/Medien/Urlaub/?du=each").await;
    assert_ne!(r.status, StatusCode::OK);
    assert_eq!(e.get("/Share/?du").await.status, StatusCode::OK);
    // Folder rows carry the hook the script fills.
    let t = e.get_h("/Medien/", &c).await.text();
    assert!(t.contains(r#"data-js="du""#), "{t}");

    let mkdir = |name: &'static str| {
        let body = form(&[("csrf", fam.csrf.as_str()), ("op", "mkdir"), ("name", name)]);
        let headers = [
            FORM,
            ("cookie", fam.cookie.as_str()),
            ("accept", "application/json"),
        ];
        let e = &e;
        async move {
            e.send_body("POST", "/Medien/", "127.0.0.1", &headers, body)
                .await
        }
    };
    let r = mkdir("Neu").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(json(r), serde_json::json!({"ok": true}));
    let r = mkdir("Neu").await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert!(json(r)["message"].as_str().unwrap().contains("Neu"));
    let r = mkdir(".chestcraft-x").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(json(r)["message"].is_string());
}

#[tokio::test]
async fn new_folder_delete_restore_and_empty() {
    let e = env();
    let fam = e.session("jana", "familie").await;
    let r = e
        .form_post(&fam, "/Medien/", &[("op", "mkdir"), ("name", " Neu ")])
        .await;
    assert_eq!(
        (r.status, r.header("location")),
        (StatusCode::SEE_OTHER, "/Medien/")
    );
    assert!(e.root().join("medien/Neu").is_dir());
    let r = e
        .form_post(&fam, "/Medien/", &[("op", "mkdir"), ("name", "Neu")])
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = e
        .form_post(
            &fam,
            "/Medien/",
            &[("op", "mkdir"), ("name", ".chestcraft-x")],
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Zip of a selection by POST works without a session too.
    let r = e
        .send_body(
            "POST",
            "/Share/",
            "127.0.0.1",
            &[FORM],
            "op=zip&n=hello.txt".into(),
        )
        .await;
    assert_eq!(zip_names(&r.body), ["hello.txt"]);

    let r = e
        .form_post(
            &fam,
            "/Medien/",
            &[
                ("op", "delete"),
                ("n", "Neu"),
                ("n", "a.txt"),
                ("n", "nope"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "one of three failed");
    assert!(r.text().contains("nope"));
    assert!(!e.root().join("medien/Neu").exists() && !e.root().join("medien/a.txt").exists());

    let page = e
        .get_h("/.cc/trash", &[("cookie", &fam.cookie)])
        .await
        .text();
    assert!(
        page.contains("a.txt") && page.contains("Neu") && page.contains("in 30 days"),
        "{page}"
    );
    // Another user doesn't see jana's trash; the admin sees everything.
    let leser = e.session("lena", "leser").await;
    let other = e
        .get_h("/.cc/trash", &[("cookie", &leser.cookie)])
        .await
        .text();
    assert!(!other.contains("a.txt"), "{other}");
    let admin = e.session("Robin", "admin").await;
    let all = e
        .get_h("/.cc/trash", &[("cookie", &admin.cookie)])
        .await
        .text();
    assert!(all.contains("a.txt") && all.contains(">jana<") && all.contains("/.cc/trash/empty"));

    let item = e
        .state
        .db
        .trash_items()
        .unwrap()
        .into_iter()
        .find(|i| i.path == "a.txt")
        .unwrap();
    let r = e
        .form_post(&leser, "/.cc/trash/restore", &[("id", &item.id)])
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "not lena's item");
    std::fs::write(e.root().join("medien/a.txt"), "taken").unwrap();
    let r = e
        .form_post(&fam, "/.cc/trash/restore", &[("id", &item.id)])
        .await;
    assert_eq!(
        (r.status, r.header("location")),
        (StatusCode::SEE_OTHER, "/.cc/trash")
    );
    assert_eq!(
        std::fs::read(e.root().join("medien/a (restored).txt")).unwrap(),
        b"0123456789"
    );

    // Only the admin empties, and only with the box ticked.
    let r = e
        .form_post(
            &fam,
            "/.cc/trash/empty",
            &[("vol", "Medien"), ("confirm", "1")],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = e
        .form_post(&admin, "/.cc/trash/empty", &[("vol", "Medien")])
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = e
        .form_post(
            &admin,
            "/.cc/trash/empty",
            &[("vol", "Medien"), ("confirm", "1")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(e.state.db.trash_items().unwrap().is_empty());
    assert_eq!(
        std::fs::read_dir(e.root().join("medien/.chestcraft-trash"))
            .unwrap()
            .count(),
        0
    );
    let expected = [
        "mkdir",
        "trash",
        "trash_restored",
        "trash_purged",
        "trash_emptied",
    ];
    let actions = e.audited(&expected).await;
    for a in expected {
        assert!(actions.contains(&a.to_string()), "{a}: {actions:?}");
    }
}

#[tokio::test]
async fn deleting_needs_the_right_and_a_token() {
    let e = env();
    let leser = e.session("lena", "leser").await;
    let r = e
        .form_post(&leser, "/Medien/", &[("op", "delete"), ("n", "a.txt")])
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert!(r.text().contains("can't delete"), "{}", r.text());
    let fam = e.session("jana", "familie").await;
    let r = e
        .send_body(
            "POST",
            "/Medien/",
            "127.0.0.1",
            &[FORM, ("cookie", &fam.cookie)],
            "op=delete&n=a.txt&csrf=wrong".into(),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(e.root().join("medien/a.txt").exists());
}

#[tokio::test]
async fn daily_cleanup_purges_what_is_due() {
    let e = env();
    let fam = e.session("jana", "familie").await;
    std::fs::write(e.root().join("eingang/alt.txt"), "x").unwrap();
    e.state
        .uploads
        .create_batch(
            e.state.volumes.get("Eingang").unwrap(),
            &crate::fs::path::RelPath::root(),
            "user:jana",
            0,
        )
        .unwrap();
    let vol = e.state.volumes.get("Eingang").unwrap().clone();
    let item = crate::fs::trash::delete(
        &e.state.db,
        &vol,
        &crate::fs::path::RelPath::parse("alt.txt").unwrap(),
        "user:jana",
        "delete",
        0,
    )
    .unwrap();
    super::jobs::run(e.state.clone()).await;
    assert!(
        e.state.db.trash_item(&item.id).unwrap().is_none(),
        "trash_days = 1 has passed"
    );
    assert!(
        e.state.db.batches().unwrap().is_empty(),
        "the abandoned batch is closed"
    );
    let _ = fam;
}

// ---------------------------------------------------------------------------------------
// WebDAV

fn base64(data: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn basic(user: &str, secret: &str) -> String {
    format!("Basic {}", base64(format!("{user}:{secret}").as_bytes()))
}

const PROPFIND_RCLONE: &str = r#"<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
 <d:prop><d:displayname/><d:getlastmodified/><d:getcontentlength/><d:resourcetype/>
 <d:getcontenttype/><oc:checksums/><oc:permissions/></d:prop>
</d:propfind>"#;

impl Env {
    /// An account with an app password; returns the `Authorization` value.
    fn dav_user(&self, name: &str, role: &str) -> String {
        self.add_user(name, role, PW, false);
        let (secret, _) =
            crate::auth::apppass::create(&self.state.db, name, "laptop rclone", 0).unwrap();
        basic(name, &secret)
    }

    async fn dav(
        &self,
        auth: &str,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Res {
        let mut h = vec![("authorization", auth)];
        h.extend_from_slice(headers);
        self.send_body(method, uri, "127.0.0.1", &h, body.to_string())
            .await
    }

    async fn propfind(&self, auth: &str, uri: &str, depth: &str) -> Res {
        self.dav(auth, "PROPFIND", uri, &[("depth", depth)], PROPFIND_RCLONE)
            .await
    }
}

fn hrefs(r: &Res) -> Vec<String> {
    let t = r.text();
    t.split("<D:href>")
        .skip(1)
        .map(|s| s.split("</D:href>").next().unwrap().to_string())
        .collect()
}

fn mtime_of(p: &std::path::Path) -> i64 {
    std::fs::metadata(p)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

#[tokio::test]
async fn webdav_needs_an_app_password_from_the_local_network() {
    let e = env();
    let auth = e.dav_user("Robin", "admin");
    // Nothing, the web password, a session cookie: all 401 with a Basic challenge.
    let r = e.send("PROPFIND", "/", "127.0.0.1", &[]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.header("www-authenticate").starts_with("Basic realm="));
    let r = e
        .dav(&basic("Robin", PW), "PROPFIND", "/", &[("depth", "0")], "")
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let cookie = cookie_of(&e.login("Robin", PW).await);
    let r = e
        .send("PROPFIND", "/Medien/", "127.0.0.1", &[("cookie", &cookie)])
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // Another account's name with Robin's secret.
    e.add_user("jana", "familie", PW, false);
    let (secret, _) = crate::auth::apppass::create(&e.state.db, "Robin", "phone", 0).unwrap();
    let r = e
        .dav(&basic("jana", &secret), "PROPFIND", "/", &[], "")
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = e
        .dav(&basic("robin", &secret), "PROPFIND", "/", &[], "")
        .await;
    assert_eq!(r.status, StatusCode::MULTI_STATUS, "user names ignore case");

    assert_eq!(
        e.propfind(&auth, "/", "1").await.status,
        StatusCode::MULTI_STATUS
    );
    // The internet is refused even with the right password, by Cloudflare headers or by
    // the tunnel's address.
    let h = [
        ("authorization", auth.as_str()),
        ("cf-connecting-ip", "203.0.113.5"),
    ];
    let r = e.send("PROPFIND", "/", "192.0.2.10", &h).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = e.send("PROPFIND", "/", "127.0.0.1", &h).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // OPTIONS needs credentials like everything else.
    let r = e.dav(&auth, "OPTIONS", "/Medien/", &[], "").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("dav"), "1, 2");
    assert!(r.header("allow").contains("PROPFIND"));
    // GET and HEAD go to the web handler, which takes the same credentials.
    let r = e.dav(&auth, "GET", "/Backups/dump.bin", &[], "").await;
    assert_eq!((r.status, r.text().as_str()), (StatusCode::OK, "x"));
    let actions = e.audited(&["webdav_login_failed"]).await;
    assert!(actions.iter().any(|a| a == "webdav_login_failed"));
}

#[tokio::test]
async fn webdav_sign_in_failures_back_off_and_revoked_passwords_stop_working() {
    let e = env();
    let auth = e.dav_user("jana", "familie");
    let wrong = basic("jana", "aaaaa-bbbbb-ccccc-ddddd-eeeee-fffff");
    for _ in 0..5 {
        let r = e.dav(&wrong, "PROPFIND", "/", &[], "").await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let r = e.dav(&auth, "PROPFIND", "/", &[], "").await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(!r.header("retry-after").is_empty());
    // Another address isn't slowed down.
    let h = [("authorization", auth.as_str())];
    let r = e.send("PROPFIND", "/", "192.168.1.30", &h).await;
    assert_eq!(r.status, StatusCode::MULTI_STATUS);

    // Revoked → refused. A reset password stops WebDAV too.
    let e = env();
    let auth = e.dav_user("jana", "familie");
    let key = crate::db::User::key("jana");
    let second = crate::auth::apppass::create(&e.state.db, "jana", "phone", 0)
        .unwrap()
        .0;
    crate::auth::apppass::revoke(&e.state.db, &key, "laptop rclone")
        .unwrap()
        .unwrap();
    assert_eq!(
        e.dav(&auth, "PROPFIND", "/", &[], "").await.status,
        StatusCode::UNAUTHORIZED
    );
    let phone = basic("jana", &second);
    assert_eq!(
        e.dav(&phone, "PROPFIND", "/", &[], "").await.status,
        StatusCode::MULTI_STATUS
    );
    let mut u = e.state.db.user("jana").unwrap().unwrap();
    u.must_change_password = true;
    e.state.db.put_user(&u).unwrap();
    assert_eq!(
        e.dav(&phone, "PROPFIND", "/", &[], "").await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn webdav_listings_follow_the_web_rules() {
    let e = env();
    let admin = e.dav_user("Robin", "admin");
    let jana = e.dav_user("jana", "familie");

    let r = e.propfind(&jana, "/", "1").await;
    assert_eq!(r.status, StatusCode::MULTI_STATUS);
    assert_eq!(hrefs(&r), ["/", "/Eingang/", "/Medien/", "/Share/"]);
    let r = e.propfind(&admin, "/", "1").await;
    assert!(hrefs(&r).contains(&"/Backups/".to_string()));
    assert_eq!(hrefs(&e.propfind(&jana, "/", "0").await), ["/"]);
    // `rclone about` asks the root for its space.
    let q = r#"<?xml version="1.0"?><D:propfind xmlns:D="DAV:"><D:prop><D:quota-available-bytes/><D:quota-used-bytes/></D:prop></D:propfind>"#;
    let t = e
        .dav(&jana, "PROPFIND", "/", &[("depth", "0")], q)
        .await
        .text();
    assert!(
        // (Not just "404": the byte counts may contain those digits.)
        t.contains("<D:quota-available-bytes>") && !t.contains("404 Not Found"),
        "{t}"
    );

    let r = e.propfind(&jana, "/Medien/", "1").await;
    let t = r.text();
    let mut h = hrefs(&r);
    h.sort();
    assert_eq!(
        h,
        [
            "/Medien/",
            "/Medien/Urlaub%20Gardasee/",
            "/Medien/a.txt",
            "/Medien/page.html"
        ]
    );
    assert!(
        t.contains("<D:getcontentlength>10</D:getcontentlength>"),
        "{t}"
    );
    assert!(
        t.contains("<D:resourcetype><D:collection/></D:resourcetype>"),
        "{t}"
    );
    // Unknown properties are listed as missing after the found ones.
    let found = t.find("HTTP/1.1 200 OK").unwrap();
    let missing = t.find("HTTP/1.1 404 Not Found").unwrap();
    assert!(found < missing && t.contains("checksums"), "{t}");

    // The admin also sees dot-names; nobody sees chestcraft's own folders.
    let h = hrefs(&e.propfind(&admin, "/Medien/", "1").await);
    assert!(h.contains(&"/Medien/.git/".to_string()), "{h:?}");
    assert!(!h.iter().any(|x| x.contains("chestcraft")), "{h:?}");
    assert_eq!(
        e.propfind(&jana, "/Medien/.git/", "0").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        e.propfind(&admin, "/Medien/.chestcraft-trash/", "0")
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // No role on Backups → as if it didn't exist. Traversal and escapes too.
    for uri in [
        "/Backups/",
        "/Medien/escape",
        "/Medien/%2e%2e/outside.txt",
        "/Nope/",
    ] {
        assert_eq!(
            e.propfind(&jana, uri, "0").await.status,
            StatusCode::NOT_FOUND,
            "{uri}"
        );
    }
    let r = e.propfind(&jana, "/Medien/", "infinity").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.text().contains("propfind-finite-depth"));
    // A file, and allprop.
    let r = e
        .dav(&jana, "PROPFIND", "/Medien/a.txt", &[("depth", "0")], "")
        .await;
    let t = r.text();
    assert!(t.contains("<D:getetag>") && t.contains("text/plain"), "{t}");
    // Entities are refused, not expanded.
    let evil = r#"<?xml version="1.0"?><!DOCTYPE x [<!ENTITY a "aaaa">]><D:propfind xmlns:D="DAV:"><D:prop><D:a>&a;</D:a></D:prop></D:propfind>"#;
    let r = e
        .dav(&jana, "PROPFIND", "/Medien/", &[("depth", "0")], evil)
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn webdav_put_keeps_the_mtime_and_replaces_in_place() {
    let e = env();
    let jana = e.dav_user("jana", "familie");
    let path = e.root().join("medien/Urlaub Gardasee/notes.txt");
    let oc = [("x-oc-mtime", "1700000000")];
    let r = e
        .dav(
            &jana,
            "PUT",
            "/Medien/Urlaub%20Gardasee/notes.txt",
            &oc,
            "first",
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(r.header("x-oc-mtime"), "accepted");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
    assert_eq!(mtime_of(&path), 1_700_000_000);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o644
    );
    // Nothing half-written stays behind.
    let uploads = e.root().join("medien/.chestcraft-uploads");
    assert!(std::fs::read_dir(&uploads).map_or(true, |mut d| d.next().is_none()));
    assert!(e.state.db.temps().unwrap().is_empty());

    // Replace: in place, nothing goes to the trash (snapshots keep history).
    let r = e
        .dav(
            &jana,
            "PUT",
            "/Medien/Urlaub%20Gardasee/notes.txt",
            &[],
            "second",
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "second");
    assert!(e.state.db.trash_items().unwrap().is_empty());
    // Conditional writes.
    let r = e
        .dav(
            &jana,
            "PUT",
            "/Medien/Urlaub%20Gardasee/notes.txt",
            &[("if-none-match", "*")],
            "third",
        )
        .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED);
    let r = e
        .dav(
            &jana,
            "PUT",
            "/Medien/a.txt",
            &[("if-match", "\"nope\"")],
            "x",
        )
        .await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(
        std::fs::read_to_string(e.root().join("medien/a.txt")).unwrap(),
        "0123456789"
    );
    // Missing parent, a folder in the way, a reserved name, a dot-name for a non-admin.
    for (uri, code) in [
        ("/Medien/nope/x.txt", StatusCode::CONFLICT),
        ("/Medien/Urlaub%20Gardasee", StatusCode::METHOD_NOT_ALLOWED),
        ("/Medien/.chestcraft-uploads", StatusCode::FORBIDDEN),
        ("/Medien/.hidden", StatusCode::FORBIDDEN),
        ("/Medien/", StatusCode::METHOD_NOT_ALLOWED),
    ] {
        assert_eq!(
            e.dav(&jana, "PUT", uri, &[], "x").await.status,
            code,
            "{uri}"
        );
    }
    assert!(!e.root().join("medien/.hidden").exists());
    let r = e
        .dav(
            &jana,
            "PUT",
            "/Medien/b.txt",
            &[("content-range", "bytes 0-0/1")],
            "x",
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // A body shorter than announced (a client that went away) leaves nothing behind.
    let r = e
        .dav(
            &jana,
            "PUT",
            "/Medien/short.txt",
            &[("content-length", "100")],
            "x",
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(!e.root().join("medien/short.txt").exists());
    for _ in 0..100 {
        if e.state.db.temps().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(e.state.db.temps().unwrap().is_empty());
    assert_eq!(std::fs::read_dir(&uploads).unwrap().count(), 0);
    e.audited(&["upload"]).await;
}

#[tokio::test]
async fn webdav_rights_decide_what_may_be_replaced() {
    let e = env();
    // familie has "rw" on Eingang: write, but no delete, so only empty files are replaced.
    let jana = e.dav_user("jana", "familie");
    let leser = e.dav_user("lena", "leser");
    std::fs::write(e.root().join("eingang/full.txt"), "data").unwrap();
    std::fs::write(e.root().join("eingang/empty.txt"), "").unwrap();
    let r = e.dav(&jana, "PUT", "/Eingang/full.txt", &[], "new").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        std::fs::read_to_string(e.root().join("eingang/full.txt")).unwrap(),
        "data"
    );
    // Windows and Finder create an empty file first, then write it.
    let r = e.dav(&jana, "PUT", "/Eingang/empty.txt", &[], "new").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = e.dav(&jana, "PUT", "/Eingang/neu.txt", &[], "new").await;
    assert_eq!(r.status, StatusCode::CREATED);
    for (method, uri) in [("DELETE", "/Eingang/neu.txt"), ("MOVE", "/Eingang/neu.txt")] {
        let h = [("destination", "/Eingang/other.txt")];
        assert_eq!(
            e.dav(&jana, method, uri, &h, "").await.status,
            StatusCode::FORBIDDEN
        );
    }
    // Read only: no changes at all, but reading works.
    assert_eq!(
        e.dav(&leser, "PUT", "/Medien/x.txt", &[], "x").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        e.dav(&leser, "MKCOL", "/Medien/neu", &[], "").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        e.dav(&leser, "DELETE", "/Medien/a.txt", &[], "")
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let h = [("destination", "/Medien/b.txt")];
    assert_eq!(
        e.dav(&leser, "COPY", "/Medien/a.txt", &h, "").await.status,
        StatusCode::FORBIDDEN
    );
    // A volume without access can't be a destination either.
    let h = [("destination", "/Backups/a.txt")];
    assert_eq!(
        e.dav(&jana, "COPY", "/Medien/a.txt", &h, "").await.status,
        StatusCode::FORBIDDEN
    );
    assert!(!e.root().join("backups/a.txt").exists());
    assert_eq!(
        e.dav(&jana, "PROPPATCH", "/Medien/a.txt", &[], "")
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn webdav_mkcol_move_copy_and_delete() {
    let e = env();
    let jana = e.dav_user("jana", "familie");
    let m = |p: &str| e.root().join("medien").join(p);
    assert_eq!(
        e.dav(&jana, "MKCOL", "/Medien/Neu", &[], "").await.status,
        StatusCode::CREATED
    );
    assert!(m("Neu").is_dir());
    assert_eq!(
        e.dav(&jana, "MKCOL", "/Medien/Neu", &[], "").await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        e.dav(&jana, "MKCOL", "/Medien/a/b", &[], "").await.status,
        StatusCode::CONFLICT
    );
    // MOVE into the new folder, with an absolute URL as rclone sends it.
    let h = [(
        "destination",
        "http://files.local:3923/Medien/Neu/a%20moved.txt",
    )];
    let r = e.dav(&jana, "MOVE", "/Medien/a.txt", &h, "").await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert!(!m("a.txt").exists());
    assert_eq!(
        std::fs::read_to_string(m("Neu/a moved.txt")).unwrap(),
        "0123456789"
    );
    // COPY a folder; Overwrite: F refuses an existing destination.
    let h = [("destination", "/Medien/Kopie/")];
    let r = e
        .dav(&jana, "COPY", "/Medien/Urlaub%20Gardasee/", &h, "")
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert_eq!(std::fs::read(m("Kopie/IMG_2041.jpg")).unwrap(), b"jpegdata");
    assert!(m("Urlaub Gardasee/IMG_2041.jpg").exists());
    let h = [("destination", "/Medien/Kopie"), ("overwrite", "F")];
    let r = e.dav(&jana, "COPY", "/Medien/Neu", &h, "").await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED);
    // MOVE over a file replaces it in place.
    std::fs::write(m("Neu/b.txt"), "b").unwrap();
    let h = [("destination", "/Medien/Neu/b.txt")];
    let r = e
        .dav(&jana, "MOVE", "/Medien/Neu/a%20moved.txt", &h, "")
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        std::fs::read_to_string(m("Neu/b.txt")).unwrap(),
        "0123456789"
    );
    // COPY over a folder sends the old one to the trash.
    let h = [("destination", "/Medien/Kopie")];
    let r = e.dav(&jana, "COPY", "/Medien/Neu", &h, "").await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(m("Kopie/b.txt").exists() && !m("Kopie/IMG_2041.jpg").exists());
    let trashed = e.state.db.trash_items().unwrap();
    assert_eq!(trashed.len(), 1);
    assert_eq!(
        (trashed[0].path.as_str(), trashed[0].reason.as_str()),
        ("Kopie", "replaced")
    );
    // Refused: onto itself, into a reserved name, the volume root, missing parents.
    for (method, src, dst, code) in [
        ("MOVE", "/Medien/Neu", "/Medien/Neu", StatusCode::FORBIDDEN),
        (
            "MOVE",
            "/Medien/Neu",
            "/Medien/.chestcraft-trash",
            StatusCode::FORBIDDEN,
        ),
        ("MOVE", "/Medien/", "/Medien/x", StatusCode::FORBIDDEN),
        (
            "COPY",
            "/Medien/Neu",
            "/Medien/nope/x",
            StatusCode::CONFLICT,
        ),
        ("MOVE", "/Medien/nope", "/Medien/x", StatusCode::NOT_FOUND),
    ] {
        let h = [("destination", dst)];
        assert_eq!(
            e.dav(&jana, method, src, &h, "").await.status,
            code,
            "{method} {src} {dst}"
        );
    }
    assert_eq!(
        e.dav(&jana, "MOVE", "/Medien/Neu", &[], "").await.status,
        StatusCode::BAD_REQUEST
    );

    // DELETE → trash.
    assert_eq!(
        e.dav(&jana, "DELETE", "/Medien/Neu", &[], "").await.status,
        StatusCode::NO_CONTENT
    );
    assert!(!m("Neu").exists());
    let items = e.state.db.trash_items().unwrap();
    let item = items.iter().find(|i| i.path == "Neu").unwrap();
    assert_eq!(
        (item.reason.as_str(), item.deleted_by.as_str()),
        ("delete", "user:jana")
    );
    assert_eq!(
        e.dav(&jana, "DELETE", "/Medien/", &[], "").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        e.dav(&jana, "DELETE", "/Medien/Neu", &[], "").await.status,
        StatusCode::NOT_FOUND
    );
    let actions = e.audited(&["mkdir", "move", "copy", "trash"]).await;
    for a in ["mkdir", "move", "copy", "trash"] {
        assert!(actions.iter().any(|x| x == a), "{a}: {actions:?}");
    }
    let ev = e.state.db.recent_audit(50).unwrap();
    assert!(
        ev.iter()
            .any(|a| a.action == "move" && a.detail.contains("webdav laptop rclone"))
    );
}

#[tokio::test]
async fn webdav_proppatch_sets_the_mtime_and_locks_are_advisory() {
    let e = env();
    let jana = e.dav_user("jana", "familie");
    let leser = e.dav_user("lena", "leser");
    let a = e.root().join("medien/a.txt");
    let body = r#"<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:"><d:set><d:prop><d:lastmodified xmlns="DAV:">1600000000</d:lastmodified></d:prop></d:set></d:propertyupdate>"#;
    let r = e.dav(&jana, "PROPPATCH", "/Medien/a.txt", &[], body).await;
    assert_eq!(r.status, StatusCode::MULTI_STATUS);
    assert!(r.text().contains("HTTP/1.1 200 OK"), "{}", r.text());
    assert_eq!(mtime_of(&a), 1_600_000_000);
    // Without the right to write, or for a property chestcraft doesn't keep: nothing changes.
    let r = e
        .dav(
            &leser,
            "PROPPATCH",
            "/Medien/a.txt",
            &[],
            &body.replace("16", "15"),
        )
        .await;
    assert!(r.text().contains("403"), "{}", r.text());
    let both = r#"<?xml version="1.0"?><D:propertyupdate xmlns:D="DAV:" xmlns:Z="urn:x"><D:set><D:prop><D:lastmodified>1500000000</D:lastmodified><Z:color>red</Z:color></D:prop></D:set></D:propertyupdate>"#;
    let r = e.dav(&jana, "PROPPATCH", "/Medien/a.txt", &[], both).await;
    let t = r.text();
    assert!(
        t.contains("424 Failed Dependency") && t.contains("403 Forbidden"),
        "{t}"
    );
    assert_eq!(mtime_of(&a), 1_600_000_000);

    let lock = r#"<?xml version="1.0"?><D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype><D:owner>me</D:owner></D:lockinfo>"#;
    let r = e
        .dav(&jana, "LOCK", "/Medien/a.txt", &[("depth", "0")], lock)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let token = r.header("lock-token").to_string();
    assert!(token.starts_with("<opaquelocktoken:"), "{token}");
    assert!(r.text().contains(&token[1..token.len() - 1]));
    // A refresh keeps the token.
    let r = e
        .dav(
            &jana,
            "LOCK",
            "/Medien/a.txt",
            &[("if", &format!("({token})"))],
            "",
        )
        .await;
    assert_eq!(r.header("lock-token"), token);
    let r = e
        .dav(
            &jana,
            "UNLOCK",
            "/Medien/a.txt",
            &[("lock-token", &token)],
            "",
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn startup_sweeps_temporaries_left_by_a_crash() {
    let e = env();
    let vol = e.state.volumes.get("Medien").unwrap().clone();
    let mut f = crate::fs::transfer::NewFile::create(
        &e.state.db,
        &vol,
        &crate::fs::path::RelPath::root(),
        "big.iso",
        None,
        0,
    )
    .unwrap();
    f.write_all(b"half").unwrap();
    // A crash: the temp entry and its record stay.
    std::mem::forget(f);
    assert_eq!(e.state.db.temps().unwrap().len(), 1);
    let uploads = e.root().join("medien/.chestcraft-uploads");
    assert_eq!(std::fs::read_dir(&uploads).unwrap().count(), 1);
    super::jobs::sweep_leftovers(e.state.clone()).await;
    assert!(e.state.db.temps().unwrap().is_empty());
    assert_eq!(std::fs::read_dir(&uploads).unwrap().count(), 0);
    assert!(!e.root().join("medien/big.iso").exists());
}

// ---------------------------------------------------------------------------------------
// Shares and public uploads

fn attr_after(page: &str, marker: &str, attr: &str) -> String {
    let i = page
        .find(marker)
        .unwrap_or_else(|| panic!("{marker} not in page: {page}"));
    let rest = &page[i..];
    let key = format!("{attr}=\"");
    let j = rest
        .find(&key)
        .unwrap_or_else(|| panic!("no {attr} after {marker}"))
        + key.len();
    let end = rest[j..].find('"').unwrap();
    rest[j..j + end].to_string()
}

fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// A share visitor: cookie + the CSRF token of the upload API.
fn visitor(cookie: String, csrf: String) -> Login {
    Login { cookie, csrf }
}

impl Env {
    /// Create a share through the form; returns (id, password). `extra` overrides fields.
    async fn create_share(
        &self,
        s: &Login,
        vol: &str,
        path: &str,
        extra: &[(&str, &str)],
    ) -> (String, String) {
        let page = self
            .get_h(
                &format!("/.cc/shares/new?vol={}&path={}", enc(vol), enc(path)),
                &[("cookie", &s.cookie)],
            )
            .await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.text());
        let pp = attr_after(&page.text(), "name=\"passphrase\"", "value");
        let mut pairs: Vec<(&str, &str)> = vec![
            ("vol", vol),
            ("path", path),
            ("passphrase", &pp),
            ("op", "create"),
            ("expiry", "30d"),
            ("mode", "view"),
        ];
        for (k, v) in extra {
            pairs.retain(|(pk, _)| pk != k);
            pairs.push((k, v));
        }
        let r = self.form_post(s, "/.cc/shares/new", &pairs).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let t = r.text();
        let link = attr_after(&t, "id=\"secret-link\"", "value");
        assert!(link.starts_with("https://files.example.org/s/"), "{link}");
        let password = attr_after(&t, "id=\"secret-password\"", "value");
        // Ready-to-send messages: the creator's language first, then the other one.
        let (en, de) = (t.find("Password: ").unwrap(), t.find("Passwort: ").unwrap());
        assert!(en < de && t.contains("Message (Deutsch)"), "{t}");
        assert!(t.contains("copy.js"), "{t}");
        (link.rsplit('/').next().unwrap().to_string(), password)
    }

    async fn unlock(&self, id: &str, pw: &str, peer: &str, headers: &[(&str, &str)]) -> Res {
        let mut h = vec![FORM];
        h.extend_from_slice(headers);
        self.send_body(
            "POST",
            &format!("/s/{id}/.cc/unlock"),
            peer,
            &h,
            form(&[("password", pw)]),
        )
        .await
    }

    /// Unlock from the LAN; returns the visitor's cookie.
    async fn visit(&self, id: &str, pw: &str) -> String {
        let r = self.unlock(id, pw, "127.0.0.1", &[]).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.text());
        assert!(
            r.header("set-cookie").contains(&format!("Path=/s/{id};")),
            "{}",
            r.header("set-cookie")
        );
        cookie_of(&r)
    }

    fn share(&self, id: &str) -> crate::db::Share {
        self.state.db.share(id).unwrap().unwrap()
    }

    /// Share log actions, once `expected` are all written.
    async fn share_log(&self, id: &str, expected: &[&str]) -> Vec<String> {
        let mut actions = Vec::new();
        for _ in 0..100 {
            actions = self
                .state
                .db
                .share_log_of(id, 100)
                .unwrap()
                .into_iter()
                .map(|e| e.action)
                .collect::<Vec<_>>();
            if expected.iter().all(|x| actions.iter().any(|a| a == x)) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        actions
    }
}

#[tokio::test]
async fn folder_share_round_trip() {
    let e = env();
    let admin = e.session("Admin", "admin").await;
    let (id, pw) = e
        .create_share(
            &admin,
            "Medien",
            "Urlaub Gardasee",
            &[("note", "Fotos vom See")],
        )
        .await;
    assert_eq!(pw.split('-').count(), 4, "{pw}");

    // Before the password: nothing about the content.
    let r = e.get(&format!("/s/{id}")).await;
    assert_eq!(r.status, StatusCode::OK);
    let t = r.text();
    assert!(
        t.contains("/.cc/unlock")
            && !t.contains("Urlaub")
            && !t.contains("IMG_2041")
            && !t.contains("Fotos vom See"),
        "{t}"
    );
    // A visitor's password page: no brand, no language switch.
    assert!(
        !t.contains("class=\"langswitch\"") && !t.contains("class=\"brand"),
        "{t}"
    );
    let r = e.get(&format!("/s/{id}/IMG_2041.jpg")).await;
    assert!(!r.text().contains("jpegdata"));

    let r = e.unlock(&id, "falsch-falsch", "127.0.0.1", &[]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(!r.text().contains("class=\"langswitch\""), "{}", r.text());
    // Case and separators don't matter for passphrases (phones capitalize).
    let typed = pw.replace('-', " ").to_uppercase();
    let r = e
        .unlock(
            &id,
            &typed,
            "192.0.2.10",
            &[("cf-connecting-ip", "203.0.113.9"), ("cf-ipcountry", "AT")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.text());
    assert_eq!(r.header("location"), format!("/s/{id}/"));
    let cookie = cookie_of(&r);
    let c = [("cookie", cookie.as_str())];

    let t = e.get_h(&format!("/s/{id}/"), &c).await.text();
    assert!(
        t.contains("IMG_2041.jpg") && t.contains("Fotos vom See") && t.contains("Admin"),
        "{t}"
    );
    assert!(t.contains("class=\"langswitch\""), "{t}");
    assert!(!t.contains("data-js=\"upload\""), "view only: {t}");
    // The download queue asks the share for free slots.
    assert!(
        t.contains(&format!(r#"data-slots="/s/{id}/.cc/dl-slots""#)),
        "{t}"
    );
    let r = e.get_h(&format!("/s/{id}/IMG_2041.jpg"), &c).await;
    assert_eq!(
        (r.status, r.body.as_slice()),
        (StatusCode::OK, b"jpegdata".as_slice())
    );
    let r = e.get_h(&format!("/s/{id}/?zip"), &c).await;
    assert_eq!(zip_names(&r.body), ["IMG_2041.jpg"]);
    let r = e
        .send_body(
            "POST",
            &format!("/s/{id}/"),
            "127.0.0.1",
            &[FORM, ("cookie", &cookie)],
            form(&[("op", "zip"), ("n", "IMG_2041.jpg")]),
        )
        .await;
    assert_eq!(zip_names(&r.body), ["IMG_2041.jpg"]);

    // Nothing outside the shared folder, and no uploads in view mode.
    for bad in ["/../a.txt", "/%2e%2e/a.txt", "/..%2fa.txt", "/.git/"] {
        let r = e.get_h(&format!("/s/{id}{bad}"), &c).await;
        assert!(
            matches!(r.status, StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST),
            "{bad}: {}",
            r.status
        );
    }
    let csrf = e
        .state
        .db
        .guest(&crate::auth::session::hash_id(
            cookie.trim_start_matches("cc_share="),
        ))
        .unwrap()
        .unwrap()
        .csrf;
    let v = visitor(cookie.clone(), csrf);
    let r = e
        .upload_at(&format!("/s/{id}/.cc"), &v, "", "", "x.txt", b"x", "rename")
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());

    // The owner sees opens, downloads and the log with the visitor's country.
    let log = e
        .share_log(&id, &["unlock", "download", "zip", "unlock_failed"])
        .await;
    assert!(log.contains(&"unlock_failed".to_string()), "{log:?}");
    let s = e.share(&id);
    assert_eq!((s.opens, s.downloads), (1, 3));
    let t = e
        .get_h(&format!("/.cc/shares/{id}"), &[("cookie", &admin.cookie)])
        .await
        .text();
    assert!(t.contains("203.0.113.9") && t.contains(">AT<"), "{t}");
    // Both the details and the list can copy the link again.
    let copy = format!("data-copy=\"share-link-{id}\"");
    let link = format!("/s/{id}\"");
    assert!(t.contains(&copy) && t.contains(&link), "{t}");
    let t = e
        .get_h("/.cc/shares", &[("cookie", &admin.cookie)])
        .await
        .text();
    assert!(t.contains("Medien/Urlaub Gardasee"), "{t}");
    assert!(
        t.contains(&copy) && t.contains(&link) && t.contains("/.cc/assets/copy.js"),
        "{t}"
    );

    // Revoked: the link says so, the cookie is dead.
    let r = e
        .form_post(
            &admin,
            &format!("/.cc/shares/{id}"),
            &[("op", "revoke"), ("confirm", "1")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    // A dead link isn't offered for copying.
    for page in ["/.cc/shares".to_string(), format!("/.cc/shares/{id}")] {
        let t = e.get_h(&page, &[("cookie", &admin.cookie)]).await.text();
        assert!(t.contains("Medien/Urlaub Gardasee"), "{t}");
        assert!(!t.contains(&copy), "{page}\n{t}");
    }
    let r = e.get_h(&format!("/s/{id}/"), &c).await;
    assert_eq!(r.status, StatusCode::GONE);
    assert!(
        e.state
            .db
            .guest(&crate::auth::session::hash_id(
                cookie.trim_start_matches("cc_share=")
            ))
            .unwrap()
            .is_none()
    );
    let r = e
        .form_post(&admin, &format!("/.cc/shares/{id}"), &[("op", "password")])
        .await;
    assert_eq!(
        r.status,
        StatusCode::CONFLICT,
        "revoked shares can't change"
    );
}

#[tokio::test]
async fn file_share_expiry_and_unknown_links() {
    let e = env();
    let admin = e.session("Admin", "admin").await;
    let (id, pw) = e
        .create_share(
            &admin,
            "Medien",
            "a.txt",
            &[("password_kind", "own"), ("own_password", "Mein Passwort")],
        )
        .await;
    assert_eq!(pw, "Mein Passwort");
    assert_eq!(
        e.unlock(&id, "mein passwort", "127.0.0.1", &[])
            .await
            .status,
        StatusCode::UNAUTHORIZED,
        "own passwords are exact"
    );
    let cookie = e.visit(&id, "Mein Passwort").await;
    let c = [("cookie", cookie.as_str())];
    let t = e.get_h(&format!("/s/{id}"), &c).await.text();
    assert!(
        t.contains("a.txt") && t.contains(&format!("/s/{id}/a.txt?dl")),
        "{t}"
    );
    let r = e.get_h(&format!("/s/{id}/a.txt"), &c).await;
    assert_eq!(r.body, b"0123456789");
    assert_eq!(
        e.get_h(&format!("/s/{id}/b.txt"), &c).await.status,
        StatusCode::NOT_FOUND
    );
    // The cookie belongs to this share only.
    let (other, _) = e.create_share(&admin, "Medien", "page.html", &[]).await;
    let t = e.get_h(&format!("/s/{other}"), &c).await.text();
    assert!(t.contains("/.cc/unlock"), "{t}");

    e.state
        .db
        .update_share(&id, true, |s| s.expires = Some(1))
        .unwrap();
    let r = e.get_h(&format!("/s/{id}/a.txt"), &c).await;
    assert_eq!(r.status, StatusCode::GONE);
    assert!(r.text().contains("expired"), "{}", r.text());
    assert_eq!(e.get("/s/123456789abc").await.status, StatusCode::NOT_FOUND);
    assert_eq!(e.get("/s/nope").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn upload_only_shares_never_overwrite_and_show_only_own_uploads() {
    let e = env();
    let jana = e.session("jana", "teiler").await;
    let (id, pw) = e
        .create_share(
            &jana,
            "Medien",
            "Urlaub Gardasee",
            &[("mode", "upload"), ("max_mib", "1")],
        )
        .await;
    let cookie = e.visit(&id, &pw).await;
    let c = [("cookie", cookie.as_str())];
    let page = e.get_h(&format!("/s/{id}"), &c).await.text();
    assert!(!page.contains("IMG_2041"), "{page}");
    assert!(
        page.contains(&format!("data-api=\"/s/{id}/.cc\"")),
        "{page}"
    );
    let csrf = attr_after(&page, "data-js=\"upload\"", "data-csrf");
    let v = visitor(cookie.clone(), csrf);
    let base = format!("/s/{id}/.cc");

    // A taken name is kept as a copy, even when "replace" is asked for.
    let r = e
        .upload_at(&base, &v, "", "", "IMG_2041.jpg", b"new photo", "replace")
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(json_of(&r)["path"], "IMG_2041 (1).jpg");
    let dir = e.root().join("medien/Urlaub Gardasee");
    assert_eq!(
        std::fs::read(dir.join("IMG_2041.jpg")).unwrap(),
        b"jpegdata"
    );
    assert_eq!(
        std::fs::read(dir.join("IMG_2041 (1).jpg")).unwrap(),
        b"new photo"
    );
    let r = e
        .upload_at(&base, &v, "", "", "Scan/sub/b.pdf", b"pdf", "ask")
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(dir.join("Scan/sub/b.pdf").is_file());

    // Above the size limit.
    let big = vec![0u8; MIB + 1];
    let r = e.upload_at(&base, &v, "", "", "big.bin", &big, "ask").await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.text());
    assert_eq!(json_of(&r)["error"], "too_large");

    // The page lists this visitor's uploads, nothing else; downloads don't exist.
    let page = e.get_h(&format!("/s/{id}"), &c).await.text();
    assert!(
        page.contains("IMG_2041 (1).jpg") && page.contains("Scan/sub/b.pdf"),
        "{page}"
    );
    assert!(!page.contains("IMG_2041.jpg<"), "{page}");
    assert_eq!(
        e.get_h(&format!("/s/{id}/IMG_2041.jpg"), &c).await.status,
        StatusCode::NOT_FOUND
    );
    // A second visitor doesn't see the first one's uploads.
    let other = e.visit(&id, &pw).await;
    let page = e
        .get_h(&format!("/s/{id}"), &[("cookie", &other)])
        .await
        .text();
    assert!(!page.contains("IMG_2041 (1).jpg"), "{page}");

    // No CSRF token, no upload.
    let r = e
        .send_body(
            "POST",
            &format!("{base}/upload"),
            "127.0.0.1",
            &[JSON, ("cookie", &cookie)],
            serde_json::json!({"dir": "", "name": "y.txt", "size": 1}).to_string(),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(e.share(&id).uploads, 2);
    let log = e.share_log(&id, &["upload"]).await;
    assert_eq!(log.iter().filter(|a| *a == "upload").count(), 2, "{log:?}");
}

#[tokio::test]
async fn view_and_upload_share_uploads_into_subfolders() {
    let e = env();
    let jana = e.session("jana", "teiler").await;
    std::fs::create_dir(e.root().join("medien/Urlaub Gardasee/Tag 2")).unwrap();
    let (id, pw) = e
        .create_share(
            &jana,
            "Medien",
            "Urlaub Gardasee",
            &[("mode", "view_upload")],
        )
        .await;
    let cookie = e.visit(&id, &pw).await;
    let page = e
        .get_h(&format!("/s/{id}/Tag%202/"), &[("cookie", &cookie)])
        .await
        .text();
    assert!(page.contains("data-dir=\"Tag 2\""), "{page}");
    let csrf = attr_after(&page, "data-js=\"upload\"", "data-csrf");
    let v = visitor(cookie, csrf);
    let r = e
        .upload_at(
            &format!("/s/{id}/.cc"),
            &v,
            "Medien",
            "Tag 2",
            "c.jpg",
            b"c",
            "ask",
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(
        e.root()
            .join("medien/Urlaub Gardasee/Tag 2/c.jpg")
            .is_file()
    );
    // `dir` is relative to the share: no way out.
    let r = e
        .upload_at(
            &format!("/s/{id}/.cc"),
            &v,
            "Medien",
            "../x",
            "d.jpg",
            b"d",
            "ask",
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
}

#[tokio::test]
async fn shares_never_exceed_the_creator_and_pause_with_them() {
    let e = env();
    let leser = e.session("mika", "leser").await;
    let r = e
        .get_h(
            "/.cc/shares/new?vol=Medien&path=a.txt",
            &[("cookie", &leser.cookie)],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let t = e
        .get_h("/Medien/", &[("cookie", &leser.cookie)])
        .await
        .text();
    assert!(!t.contains("/.cc/shares/new"), "{t}");

    // Home-only volumes can't be shared, with the reason in the listing.
    let admin = e.session("Admin", "admin").await;
    let t = e
        .get_h("/Backups/", &[("cookie", &admin.cookie)])
        .await
        .text();
    assert!(
        t.contains("only reachable at home") && !t.contains("/.cc/shares/new"),
        "{t}"
    );
    let r = e
        .get_h(
            "/.cc/shares/new?vol=Backups&path=dump.bin",
            &[("cookie", &admin.cookie)],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // A sharing role gets links and badges.
    let jana = e.session("jana", "teiler").await;
    let t = e
        .get_h("/Medien/", &[("cookie", &jana.cookie)])
        .await
        .text();
    assert!(
        t.contains("/.cc/shares/new?vol=Medien&amp;path=a.txt")
            || t.contains("/.cc/shares/new?vol=Medien&path=a.txt"),
        "{t}"
    );
    let r = e
        .get_h(
            "/.cc/shares/new?vol=Medien&path=a.txt",
            &[("cookie", &jana.cookie)],
        )
        .await
        .text();
    assert!(
        !r.contains("value=\"upload\""),
        "files can't take uploads: {r}"
    );
    let (id, pw) = e
        .create_share(&jana, "Medien", "Urlaub Gardasee", &[])
        .await;
    let t = e
        .get_h("/Medien/", &[("cookie", &jana.cookie)])
        .await
        .text();
    assert!(t.contains("class=\"sharebadge\""), "{t}");
    let cookie = e.visit(&id, &pw).await;
    let c = [("cookie", cookie.as_str())];

    // Creator disabled → paused; enabled again → works.
    let mut u = e.state.db.user("jana").unwrap().unwrap();
    u.disabled = true;
    e.state.db.put_user(&u).unwrap();
    assert_eq!(
        e.get_h(&format!("/s/{id}/"), &c).await.status,
        StatusCode::FORBIDDEN
    );
    u.disabled = false;
    e.state.db.put_user(&u).unwrap();
    assert_eq!(
        e.get_h(&format!("/s/{id}/"), &c).await.status,
        StatusCode::OK
    );
    // Role lost the right to share → paused.
    u.role = "leser".into();
    e.state.db.put_user(&u).unwrap();
    assert_eq!(
        e.get_h(&format!("/s/{id}/"), &c).await.status,
        StatusCode::FORBIDDEN
    );
    u.role = "teiler".into();
    e.state.db.put_user(&u).unwrap();

    // Target in the trash → paused; restored → works again.
    let r = e
        .form_post(
            &jana,
            "/Medien/",
            &[("op", "delete"), ("n", "Urlaub Gardasee")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.text());
    let r = e.get_h(&format!("/s/{id}/"), &c).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(r.text().contains("paused"), "{}", r.text());
    let item = e.state.db.trash_items().unwrap().pop().unwrap();
    let r = e
        .form_post(&jana, "/.cc/trash/restore", &[("id", &item.id)])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(
        e.get_h(&format!("/s/{id}/"), &c).await.status,
        StatusCode::OK
    );

    // Moved through WebDAV → the share follows; moved behind chestcraft's back → missing.
    let auth = e.dav_user("admin2", "admin");
    let h = [("destination", "/Medien/Urlaub%202025")];
    let r = e
        .dav(&auth, "MOVE", "/Medien/Urlaub%20Gardasee", &h, "")
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(e.share(&id).path, "Urlaub 2025");
    let t = e.get_h(&format!("/s/{id}/"), &c).await.text();
    assert!(t.contains("IMG_2041.jpg"), "{t}");
    std::fs::rename(
        e.root().join("medien/Urlaub 2025"),
        e.root().join("medien/weg"),
    )
    .unwrap();
    let r = e.get_h(&format!("/s/{id}/"), &c).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let t = e
        .get_h("/.cc/shares", &[("cookie", &jana.cookie)])
        .await
        .text();
    assert!(t.contains("data-state=\"missing\""), "{t}");
}

#[tokio::test]
async fn wrong_share_passwords_back_off_per_address() {
    let e = env();
    let admin = e.session("Admin", "admin").await;
    let (id, pw) = e.create_share(&admin, "Medien", "a.txt", &[]).await;
    let remote = |ip: &'static str| [("cf-connecting-ip", ip)];
    for _ in 0..crate::auth::backoff::FREE_TRIES {
        let r = e
            .unlock(&id, "nein-nein-nein", "192.0.2.10", &remote("203.0.113.5"))
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let r = e
        .unlock(&id, &pw, "192.0.2.10", &remote("203.0.113.5"))
        .await;
    assert_eq!(
        r.status,
        StatusCode::TOO_MANY_REQUESTS,
        "even the right password waits"
    );
    assert!(r.text().contains("min"), "{}", r.text());
    let r = e
        .unlock(&id, &pw, "192.0.2.10", &remote("203.0.113.6"))
        .await;
    assert_eq!(
        r.status,
        StatusCode::SEE_OTHER,
        "another address isn't affected"
    );
}

#[tokio::test]
async fn a_new_share_password_ends_visitor_sessions() {
    let e = env();
    let admin = e.session("Admin", "admin").await;
    let (id, pw) = e
        .create_share(&admin, "Medien", "Urlaub Gardasee", &[])
        .await;
    let cookie = e.visit(&id, &pw).await;
    let r = e
        .form_post(&admin, &format!("/.cc/shares/{id}"), &[("op", "password")])
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let new_pw = attr_after(&r.text(), "id=\"secret-password\"", "value");
    assert_ne!(new_pw, pw);
    let t = e
        .get_h(&format!("/s/{id}/"), &[("cookie", &cookie)])
        .await
        .text();
    assert!(t.contains("/.cc/unlock"), "{t}");
    assert_eq!(
        e.unlock(&id, &pw, "127.0.0.1", &[]).await.status,
        StatusCode::UNAUTHORIZED
    );
    e.visit(&id, &new_pw).await;

    // Edit: mode and expiry; a file can't become an upload share; others can't edit.
    let r = e
        .form_post(
            &admin,
            &format!("/.cc/shares/{id}"),
            &[
                ("op", "edit"),
                ("mode", "view_upload"),
                ("expiry", "1d"),
                ("note", "neu"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let s = e.share(&id);
    assert_eq!((s.mode.as_str(), s.note.as_str()), ("view_upload", "neu"));
    assert!(s.expires.unwrap() - crate::web::now() <= 86_400);
    let jana = e.session("jana", "teiler").await;
    let r = e
        .get_h(&format!("/.cc/shares/{id}"), &[("cookie", &jana.cookie)])
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = e
        .form_post(
            &jana,
            &format!("/.cc/shares/{id}"),
            &[("op", "revoke"), ("confirm", "1")],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(e.share(&id).revoked.is_none());
}

/// "Upload ▾" (review Q28): the main part picks files, the arrow (rendered hidden, the
/// script shows it; the stylesheet keeps it off phones) opens Files and Folder. Phones get
/// the same markup and see the main part only. Wherever uploads are allowed: accounts,
/// shares that take uploads (the dropbox page too) and open public uploads after the
/// password.
#[tokio::test]
async fn upload_entry_offers_files_and_folder_wherever_uploads_go() {
    let e = env();
    // (main part, arrow rendered hidden, Files item, Folder item, both inputs)
    let entry = |t: &str| {
        (
            t.matches(r#"data-js="upload-pick">"#).count(),
            t.matches(r#"popovertarget="upload-menu" aria-label="Upload files or a folder" title="Upload files or a folder" data-js="upload-toggle" hidden>"#).count(),
            t.matches(r#"data-js="upload-pick-files">"#).count(),
            t.matches(r#"data-js="upload-pick-folder">"#).count(),
            t.contains(r#"<input type="file" multiple data-js="upload-files">"#)
                && t.contains(
                    r#"<input type="file" webkitdirectory multiple data-js="upload-folder">"#,
                ),
        )
    };
    let full = (1, 1, 1, 1, true);
    let none = (0, 0, 0, 0, false);

    let fam = e.session("jana", "familie").await;
    let t = e.get_h("/Medien/", &[("cookie", &fam.cookie)]).await.text();
    assert_eq!(entry(&t), full, "{t}");
    assert!(
        t.contains(r#"<button class="btn btn--primary actionbar__upload upsplit__main" type="button" data-js="upload-pick">"#)
            && t.contains(r#"<button class="btn btn--primary dl__toggle upsplit__toggle""#)
            && t.contains(r#"<span class="menu__label">Files …</span><span class="menu__hint">One or several</span>"#)
            && t.contains(r#"<span class="menu__label">Folder …</span>"#)
            && t.contains("Or drop them anywhere on this page."),
        "{t}"
    );
    // The inputs are never shown: the button and the menu pick through them.
    assert!(
        t.contains(r#"<div class="upload" data-js="upload" hidden"#),
        "{t}"
    );

    let leser = e.session("lena", "leser").await;
    let t = e
        .get_h("/Medien/", &[("cookie", &leser.cookie)])
        .await
        .text();
    assert_eq!(entry(&t), none, "{t}");

    // Shares: view and upload (next to "Download all" the upload steps back from primary),
    // and upload only.
    let tom = e.session("tom", "teiler").await;
    let (id, pw) = e
        .create_share(
            &tom,
            "Medien",
            "Urlaub Gardasee",
            &[("mode", "view_upload")],
        )
        .await;
    let cookie = e.visit(&id, &pw).await;
    let t = e
        .get_h(&format!("/s/{id}/"), &[("cookie", &cookie)])
        .await
        .text();
    assert_eq!(entry(&t), full, "{t}");
    assert!(
        t.contains(r#"<button class="btn dl__toggle upsplit__toggle""#),
        "{t}"
    );
    let (id, pw) = e
        .create_share(
            &tom,
            "Medien",
            "Urlaub Gardasee",
            &[("mode", "upload"), ("max_mib", "1")],
        )
        .await;
    let cookie = e.visit(&id, &pw).await;
    let t = e
        .get_h(&format!("/s/{id}"), &[("cookie", &cookie)])
        .await
        .text();
    assert_eq!(entry(&t), full, "{t}");
    assert!(
        t.contains(r#"<div class="dropbox__pick"><div class="dl upsplit" data-js="menu-anchor"><button class="btn btn--primary upsplit__main""#)
            && t.contains(r#"<p class="dropbox__limit">Files up to"#)
            && t.contains(r#"<span class="menu__hint">Files up to"#),
        "{t}"
    );

    // Public uploads: the link to the password first, the entry after it.
    let admin = e.session("Admin", "admin").await;
    let r = e
        .form_post(
            &admin,
            "/.cc/admin/volumes",
            &[
                ("op", "open"),
                ("vol", "Share"),
                ("expiry", "1d"),
                ("own_password", "Briefkasten 7"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let t = e.get("/Share/").await.text();
    assert_eq!(entry(&t), none, "{t}");
    assert!(t.contains("/.cc/public-write?vol=Share"), "{t}");
    let r = e
        .send_body(
            "POST",
            "/.cc/public-write",
            "127.0.0.1",
            &[FORM],
            form(&[
                ("vol", "Share"),
                ("password", "Briefkasten 7"),
                ("next", "/Share/"),
            ]),
        )
        .await;
    let cookie = cookie_of(&r);
    let t = e.get_h("/Share/", &[("cookie", &cookie)]).await.text();
    assert_eq!(entry(&t), full, "{t}");
}

#[tokio::test]
async fn public_uploads_open_with_a_password_and_never_overwrite() {
    let e = env();
    // Closed: no upload offer, and the upload API refuses anonymous visitors.
    let t = e.get("/Share/").await.text();
    assert!(!t.contains("/.cc/public-write"), "{t}");
    let admin = e.session("Admin", "admin").await;
    let jana = e.session("jana", "teiler").await;
    assert_eq!(
        e.get_h("/.cc/admin/volumes", &[("cookie", &jana.cookie)])
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let r = e
        .form_post(
            &admin,
            "/.cc/admin/volumes",
            &[("op", "open"), ("vol", "Medien")],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let r = e
        .form_post(
            &admin,
            "/.cc/admin/volumes",
            &[
                ("op", "open"),
                ("vol", "Share"),
                ("expiry", "7d"),
                ("own_password", "Briefkasten 7"),
                ("max_mib", "1"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        attr_after(&r.text(), "id=\"secret-password\"", "value"),
        "Briefkasten 7"
    );
    let t = e
        .get_h("/.cc/admin/volumes", &[("cookie", &admin.cookie)])
        .await
        .text();
    assert!(t.contains("data-state=\"open\""), "{t}");

    let t = e.get("/Share/").await.text();
    assert!(t.contains("/.cc/public-write?vol=Share"), "{t}");
    let t = e
        .get("/.cc/public-write?vol=Share&next=%2FShare%2F")
        .await
        .text();
    assert!(
        t.contains("name=\"password\"")
            && !t.contains("class=\"langswitch\"")
            && !t.contains("class=\"brand"),
        "{t}"
    );
    let unlock = |pw: &str| form(&[("vol", "Share"), ("password", pw), ("next", "/Share/")]);
    let r = e
        .send_body(
            "POST",
            "/.cc/public-write",
            "127.0.0.1",
            &[FORM],
            unlock("falsch"),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = e
        .send_body(
            "POST",
            "/.cc/public-write",
            "127.0.0.1",
            &[FORM],
            unlock("Briefkasten 7"),
        )
        .await;
    assert_eq!(
        (r.status, r.header("location")),
        (StatusCode::SEE_OTHER, "/Share/")
    );
    assert!(
        r.header("set-cookie").contains("Path=/;"),
        "{}",
        r.header("set-cookie")
    );
    let cookie = cookie_of(&r);
    let page = e.get_h("/Share/", &[("cookie", &cookie)]).await.text();
    let csrf = attr_after(&page, "data-js=\"upload\"", "data-csrf");
    assert!(page.contains("name=\"op\" value=\"mkdir\""), "{page}");
    let v = visitor(cookie.clone(), csrf.clone());

    let r = e
        .upload(&v, "Share", "", "hello.txt", b"replaced?", "replace")
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(json_of(&r)["path"], "hello (1).txt");
    assert_eq!(
        std::fs::read(e.root().join("share/hello.txt")).unwrap(),
        b"hello"
    );
    let r = e
        .upload(&v, "Share", "", "big.bin", &vec![0u8; MIB + 1], "ask")
        .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    let r = e.upload(&v, "Medien", "", "x.txt", b"x", "ask").await;
    assert!(
        matches!(r.status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN),
        "{}",
        r.status
    );
    let r = e
        .form_post(&v, "/Share/", &[("op", "mkdir"), ("name", "Abgabe")])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.text());
    assert!(e.root().join("share/Abgabe").is_dir());
    let r = e
        .form_post(&v, "/Share/", &[("op", "delete"), ("n", "hello.txt")])
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(e.root().join("share/hello.txt").is_file());
    assert!(
        e.audited(&["public_upload", "public_unlock"])
            .await
            .contains(&"public_upload".to_string())
    );

    // Opening again sets a new password and ends the sessions; closing ends uploads.
    let r = e
        .form_post(
            &admin,
            "/.cc/admin/volumes",
            &[("op", "open"), ("vol", "Share"), ("expiry", "1d")],
        )
        .await;
    let generated = attr_after(&r.text(), "id=\"secret-password\"", "value");
    assert_eq!(generated.split('-').count(), 4);
    let r = e.upload(&v, "Share", "", "late.txt", b"x", "ask").await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.text());
    let r = e
        .send_body(
            "POST",
            "/.cc/public-write",
            "127.0.0.1",
            &[FORM],
            unlock(&generated),
        )
        .await;
    let v2 = visitor(cookie_of(&r), String::new());
    let page = e.get_h("/Share/", &[("cookie", &v2.cookie)]).await.text();
    let v2 = visitor(
        v2.cookie,
        attr_after(&page, "data-js=\"upload\"", "data-csrf"),
    );
    assert_eq!(
        e.upload(&v2, "Share", "", "ok.txt", b"ok", "ask")
            .await
            .status,
        StatusCode::OK
    );
    let r = e
        .form_post(
            &admin,
            "/.cc/admin/volumes",
            &[("op", "close"), ("vol", "Share")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(
        e.upload(&v2, "Share", "", "closed.txt", b"x", "ask")
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert!(!e.get("/Share/").await.text().contains("/.cc/public-write"));
    let _ = csrf;
}

#[tokio::test]
async fn public_uploads_close_by_themselves() {
    let e = env();
    e.state
        .db
        .put_public_write(&crate::db::PublicWrite {
            volume: "Share".into(),
            password_hash: crate::auth::password::hash("Briefkasten 7"),
            passphrase: false,
            opened: 0,
            until: Some(1),
            max_file: None,
            notify: false,
            by: "admin".into(),
        })
        .unwrap();
    assert!(!e.get("/Share/").await.text().contains("/.cc/public-write"));
    let r = e
        .send_body(
            "POST",
            "/.cc/public-write",
            "127.0.0.1",
            &[FORM],
            form(&[("vol", "Share"), ("password", "Briefkasten 7")]),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn language_switch_sets_a_cookie_and_stays_on_the_site() {
    let e = env();
    let r = e.get("/.cc/lang?set=de&next=%2Fs%2Fabc").await;
    assert_eq!(
        (r.status, r.header("location")),
        (StatusCode::SEE_OTHER, "/s/abc")
    );
    assert!(r.header("set-cookie").starts_with("cc_lang=de;"));
    let r = e
        .get("/.cc/lang?set=xx&next=https%3A%2F%2Fevil.example")
        .await;
    assert_eq!(r.header("location"), "/");
    assert!(r.header("set-cookie").is_empty());
}

// ---- Thumbnails and the viewer ---------------------------------------------------------

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        w,
        h,
        image::Rgb([90, 140, 200]),
    ))
    .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Jpeg)
    .unwrap();
    out
}

fn img_dims(body: &[u8]) -> (u32, u32) {
    use image::GenericImageView;
    image::load_from_memory(body).unwrap().dimensions()
}

impl Env {
    fn put(&self, rel: &str, bytes: &[u8]) {
        let p = self.root().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }
}

/// The folder page follows the design's browser markup: app shell with the folder tree
/// opened along the path, the action bar, the file table and the status bar; the
/// selection posts through the `sel` form.
#[tokio::test]
async fn folder_pages_use_the_app_shell_and_the_browser_markup() {
    let e = env();
    e.put("medien/Urlaub Gardasee/Tag 1/a.txt", b"x");
    e.put("medien/Urlaub Gardasee/Tag 1/b.txt", b"x");
    e.put("medien/Urlaub Gardasee/.versteckt", b"x");
    e.put("medien/Urlaub Gardasee/b.bin", &[0u8; 1500]);
    let s = e.session("jana", "teiler").await;
    let (id, _) = e
        .create_share(&s, "Medien", "Urlaub Gardasee/b.bin", &[])
        .await;
    assert!(!id.is_empty());
    let t = e
        .get_h("/Medien/Urlaub%20Gardasee/", &[("cookie", &s.cookie)])
        .await
        .text();
    for part in [
        r#"<body class="page page--app">"#,
        r#"<header class="appbar">"#,
        // The tree: the volume and the folder above this one lead here.
        r#"<a class="tree__link" href="/Medien/" aria-current="location">"#,
        r#"<a class="tree__link" href="/Medien/Urlaub%20Gardasee/" aria-current="page">"#,
        r#"<main class="browser" id="main" data-view="list""#,
        r#"data-slots="/.cc/dl-slots" data-folder="Urlaub Gardasee""#,
        r#"<div class="actionbar" role="toolbar""#,
        r#"<table class="files" data-js="files">"#,
        // A folder's size column counts its items; hidden files don't count.
        r#"<td class="files__size" data-js="du">2 items</td>"#,
        // Files' total: the folder's own files only.
        r#"<p class="browser__summary">3 items, 1.5 kB</p>"#,
        r#"class="sharebadge" title="Active share, runs out on "#,
        r#"<footer class="status" data-state="idle" data-js="status">"#,
        r#"<form id="sel" method="post" action="/Medien/Urlaub%20Gardasee/" hidden"#,
        r#"name="n" value="b.bin" form="sel""#,
        // The zip works without JS: a GET form in the download menu.
        r#"<form class="dl__form" method="get" action="/Medien/Urlaub%20Gardasee/"><input type="hidden" name="zip" value="">"#,
        r#"<nav class="tabbar""#,
        r#"<span class="sidenav__count">1</span>"#,
    ] {
        assert!(t.contains(part), "{part}\n{t}");
    }
    assert!(!t.contains(".versteckt"), "{t}");

    // Visitors without an account: no tab bar, no account menu, a sign-in link.
    let t = e.get("/Share/").await.text();
    assert!(
        t.contains(r#"href="/.cc/login""#)
            && !t.contains("class=\"tabbar\"")
            && !t.contains("account-menu"),
        "{t}"
    );
    // Gate pages: one card.
    let t = e.get("/.cc/login").await.text();
    assert!(
        t.contains(r#"<body class="page page--gate">"#) && t.contains("gate__card"),
        "{t}"
    );
}

/// The action bar says when it holds nothing but the folder download, so the stylesheet
/// can take it away on phones (the download sits in the title row there) instead of
/// floating an empty bar over the list: read-only accounts, anonymous visitors of a
/// public volume, visitors of a view-only share. Every folder page carries the download
/// menu twice, the title row's icon for phones and the action bar's button for the rest.
#[tokio::test]
async fn action_bar_without_folder_actions_is_marked_download_only() {
    let e = env();
    let bare = r#"<div class="actionbar" role="toolbar" aria-label="Folder actions" data-state="download-only"><div class="dl actionbar__download">"#;
    let downloads = |t: &str| {
        (
            t.matches(r#"<div class="dl browser__download"><button class="btn btn--icon dl__toggle" type="button" aria-haspopup="menu" popovertarget="dl-folder-m""#).count(),
            t.matches(r#"<div class="dl actionbar__download"><button class="btn btn--quiet dl__toggle" type="button" aria-haspopup="menu" popovertarget="dl-folder""#).count(),
        )
    };

    // May upload and create folders: an ordinary bar.
    let fam = e.session("jana", "familie").await;
    let t = e.get_h("/Medien/", &[("cookie", &fam.cookie)]).await.text();
    assert!(
        t.contains(r#"<div class="actionbar" role="toolbar" aria-label="Folder actions"><div class="dl upsplit" data-js="menu-anchor"><button class="btn btn--primary actionbar__upload upsplit__main""#)
            && t.contains("actionbar__newfolder")
            && !t.contains("download-only"),
        "{t}"
    );
    assert_eq!(downloads(&t), (1, 1), "{t}");

    // Signed in, read only.
    let leser = e.session("lena", "leser").await;
    let t = e
        .get_h("/Medien/", &[("cookie", &leser.cookie)])
        .await
        .text();
    assert!(t.contains(bare), "{t}");
    assert!(
        !t.contains("actionbar__upload")
            && !t.contains("actionbar__newfolder")
            && !t.contains("actionbar__paste"),
        "{t}"
    );
    assert_eq!(downloads(&t), (1, 1), "{t}");

    // Anonymous on a public volume.
    let t = e.get("/Share/").await.text();
    assert!(t.contains(bare), "{t}");
    assert_eq!(downloads(&t), (1, 1), "{t}");

    // A visitor of a view-only folder share: no bar at all, the download is the page's
    // primary button with the menu next to it (tests/share_view.rs).
    let teiler = e.session("tom", "teiler").await;
    let (id, pw) = e
        .create_share(&teiler, "Medien", "Urlaub Gardasee", &[])
        .await;
    let cookie = e.visit(&id, &pw).await;
    let t = e
        .get_h(&format!("/s/{id}/"), &[("cookie", &cookie)])
        .await
        .text();
    assert!(
        t.contains("IMG_2041.jpg") && !t.contains(r#"class="actionbar""#),
        "{t}"
    );
    assert_eq!(downloads(&t), (0, 0), "{t}");
    assert_eq!(t.matches(r#"popovertarget="dl-folder""#).count(), 1, "{t}");

    // A share that takes uploads keeps its bar.
    let (id, pw) = e
        .create_share(
            &teiler,
            "Medien",
            "Urlaub Gardasee",
            &[("mode", "view_upload")],
        )
        .await;
    let cookie = e.visit(&id, &pw).await;
    let t = e
        .get_h(&format!("/s/{id}/"), &[("cookie", &cookie)])
        .await
        .text();
    assert!(
        t.contains("actionbar__upload") && !t.contains("download-only"),
        "{t}"
    );
}

/// `?dirs` lists folders for the move/copy dialog, with the rights in the folder itself;
/// `/?dirs` the readable volumes. Folder pages of accounts carry the clipboard and the
/// rename/move/copy controls; visitors' pages don't.
#[tokio::test]
async fn folder_picker_json_and_the_ops_controls() {
    let e = env();
    e.put("medien/Urlaub Gardasee/Tag 1/a.txt", b"x");
    e.put("medien/Urlaub Gardasee/.git/x", b"x");
    let json = |r: Res| serde_json::from_slice::<serde_json::Value>(&r.body).unwrap();
    let s = e.session("jana", "familie").await;
    let c = [("cookie", s.cookie.as_str())];
    let r = e.get_h("/Medien/Urlaub%20Gardasee/?dirs", &c).await;
    assert_eq!(r.header("cache-control"), "no-store");
    assert_eq!(
        json(r),
        serde_json::json!({"dirs": ["Tag 1"], "write": true, "move": true})
    );
    assert_eq!(
        json(e.get_h("/?dirs", &c).await),
        serde_json::json!({"dirs": ["Eingang", "Medien", "Share"], "write": false, "move": false})
    );
    let leser = e.session("lena", "leser").await;
    assert_eq!(
        json(e.get_h("/Medien/?dirs", &[("cookie", &leser.cookie)]).await),
        serde_json::json!({"dirs": ["Urlaub Gardasee"], "write": false, "move": false})
    );
    // Anonymous visitors see public volumes only.
    assert_eq!(
        json(e.get("/?dirs").await),
        serde_json::json!({"dirs": ["Share"], "write": false, "move": false})
    );

    let t = e.get_h("/Medien/Urlaub%20Gardasee/", &c).await.text();
    for part in [
        r#"data-vol="Medien" data-csrf=""#,
        r#"<span class="actionbar__paste" data-js="paste" hidden>"#,
        r#"<button class="btn" type="button" data-js="move">"#,
        r#"<button class="btn status__overflow" type="button" data-js="rename" hidden>"#,
        r#"popovertarget="sel-more""#,
        r#"data-js="picker""#,
        r#"data-js="op-clash""#,
        r#"data-js="keys-help""#,
        "/.cc/assets/ops.js",
        "/.cc/assets/keys.js",
        // The folders along the path, for the script that scrolls to the current one.
        r#"<ul class="tree__children" data-js="tree-level">"#,
    ] {
        assert!(t.contains(part), "{part}\n{t}");
    }
    let t = e.get("/Share/").await.text();
    assert!(
        !t.contains("data-js=\"paste\"") && !t.contains("ops.js") && !t.contains("data-vol="),
        "{t}"
    );
}

#[tokio::test]
async fn listings_link_files_to_the_viewer_with_thumbnails_or_icons() {
    let e = env();
    e.put("medien/Urlaub Gardasee/IMG_2041.jpg", &jpeg(1200, 800));
    e.put("medien/Urlaub Gardasee/Halterung_v3.step", b"ISO-10303-21;");
    e.act_as(Some(admin()));
    let t = e.get("/Medien/Urlaub%20Gardasee/").await.text();
    assert!(t.contains(r#"href="IMG_2041.jpg?view""#), "{t}");
    assert!(t.contains(r#"data-dl="IMG_2041.jpg?dl""#), "{t}");
    assert!(
        t.contains(r#"class="thumb" src="IMG_2041.jpg?thumb&amp;v="#),
        "{t}"
    );
    // A thumbnail that fails to load gives way to the type icon (app.js).
    assert!(
        t.contains(r#"<td class="files__icon" data-js="thumb-box"><img class="thumb""#)
            && t.contains(r#"data-js="thumb"><template data-js="thumb-fallback"><span class="ficon" data-type="image">"#),
        "{t}"
    );
    assert!(
        t.contains(r#"data-type="model""#)
            && t.contains(r#"<td class="files__icon"><span class="ficon" data-type="model""#),
        "{t}"
    );
    assert!(t.contains(r#"data-view="list""#), "{t}");
    let t = e
        .get("/Medien/Urlaub%20Gardasee/?layout=grid&sort=size")
        .await
        .text();
    assert!(t.contains(r#"data-view="grid""#), "{t}");
    // Sorting and paging links keep the layout.
    assert!(t.contains("?layout=grid&amp;sort=modified"), "{t}");
}

#[tokio::test]
async fn thumbnails_are_cached_by_version_and_revalidate() {
    let e = env();
    e.put("medien/Urlaub Gardasee/IMG_2041.jpg", &jpeg(1200, 800));
    e.put("medien/broken.jpg", b"not a picture");
    e.act_as(Some(admin()));
    let page = e.get("/Medien/Urlaub%20Gardasee/").await.text();
    let src = attr_after(&page, "class=\"thumb\"", "src").replace("&amp;", "&");
    let url = format!("/Medien/Urlaub%20Gardasee/{src}");
    let r = e.get(&url).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), "image/jpeg");
    assert!(
        r.header("cache-control").contains("immutable"),
        "{}",
        r.header("cache-control")
    );
    assert_eq!(img_dims(&r.body), (480, 320));
    // Without the version the browser has to ask again; the ETag answers 304.
    let plain = e.get("/Medien/Urlaub%20Gardasee/IMG_2041.jpg?thumb").await;
    assert_eq!(plain.header("cache-control"), "private, no-cache");
    let etag = plain.header("etag").to_string();
    let r = e
        .get_h(
            "/Medien/Urlaub%20Gardasee/IMG_2041.jpg?thumb",
            &[("if-none-match", &etag)],
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_MODIFIED);
    let big = e
        .get("/Medien/Urlaub%20Gardasee/IMG_2041.jpg?thumb=view")
        .await;
    assert_eq!(img_dims(&big.body), (1200, 800));
    assert_ne!(big.header("etag"), etag);

    assert_eq!(
        e.get("/Medien/broken.jpg?thumb").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        e.get("/Medien/a.txt?thumb").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        e.get("/Medien/Urlaub%20Gardasee/IMG_2041.jpg?thumb=huge")
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn svg_thumbnails_are_pictures_not_documents() {
    let e = env();
    e.put(
        "medien/Schild Werkstatt.svg",
        br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><script>alert(1)</script><rect width="10" height="10"/></svg>"#,
    );
    e.act_as(Some(admin()));
    let r = e.get("/Medien/Schild%20Werkstatt.svg?thumb").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.header("content-type").starts_with("image/"),
        "{}",
        r.header("content-type")
    );
    assert!(!r.header("content-type").contains("svg"));
    assert!(!r.text().contains("<script"));
}

#[tokio::test]
async fn private_thumbnails_need_access() {
    let e = env();
    e.put("medien/Urlaub Gardasee/IMG_2041.jpg", &jpeg(64, 64));
    let r = e.get("/Medien/Urlaub%20Gardasee/IMG_2041.jpg?thumb").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let r = e.get("/Medien/Urlaub%20Gardasee/IMG_2041.jpg?view").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn anonymous_visitors_get_a_limited_number_of_new_thumbnails() {
    let e = env();
    e.put("share/a.jpg", &jpeg(32, 32));
    e.put("share/b.jpg", &jpeg(32, 32));
    let r = e.get("/Share/a.jpg?thumb").await;
    assert_eq!(r.status, StatusCode::OK);
    let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    while e.state.thumb_limiter.check_key(&ip).is_ok() {}
    // Cached thumbnails still come; new ones wait.
    assert_eq!(e.get("/Share/a.jpg?thumb").await.status, StatusCode::OK);
    let r = e.get("/Share/b.jpg?thumb").await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(!r.header("retry-after").is_empty());
    // Another address isn't affected, and neither are signed-in users.
    let r = e
        .send("GET", "/Share/b.jpg?thumb", "192.168.1.20", &[])
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn viewer_shows_pictures_text_and_markdown_safely() {
    let e = env();
    e.put("medien/Urlaub Gardasee/IMG_2040.jpg", &jpeg(64, 64));
    e.put("medien/Urlaub Gardasee/IMG_2041.jpg", &jpeg(64, 64));
    e.put("medien/Urlaub Gardasee/IMG_2042.jpg", &jpeg(64, 64));
    e.put(
        "medien/notes.md",
        b"# Werkbank\n\n<script>alert(1)</script>\n\n[link](javascript:alert(1)) **fett**\n",
    );
    e.put("medien/README", b"plain <b>text</b>\n");
    e.put("medien/blob", b"\0\x01\x02binary");
    let leser = e.session("Leser", "leser").await;
    let cookie = [("cookie", leser.cookie.as_str())];

    let t = e
        .get_h("/Medien/Urlaub%20Gardasee/IMG_2041.jpg?view", &cookie)
        .await
        .text();
    assert!(t.contains(r#"data-state="image""#), "{t}");
    assert!(t.contains("IMG_2041.jpg?thumb=view&amp;v="), "{t}");
    // If the picture fails to load, app.js shows the "no preview" stage instead.
    assert!(
        t.contains(r#"data-state="image" data-js="viewer-stage thumb-box""#)
            && t.contains(
                r#"<template data-js="thumb-fallback" data-state="none"><div class="viewer__nothing"><span class="ficon""#
            ),
        "{t}"
    );
    assert!(
        t.contains(r#"href="/Medien/Urlaub%20Gardasee/IMG_2040.jpg?view""#),
        "{t}"
    );
    assert!(
        t.contains(r#"href="/Medien/Urlaub%20Gardasee/IMG_2042.jpg?view""#),
        "{t}"
    );
    assert!(
        t.contains(r#"href="/Medien/Urlaub%20Gardasee/#row-1""#),
        "close: {t}"
    );
    assert!(t.contains("IMG_2041.jpg?dl"), "{t}");
    // Read-only role: no delete, no share.
    assert!(
        !t.contains("viewer__delete") && !t.contains("viewer__share"),
        "{t}"
    );

    let t = e.get_h("/Medien/notes.md?view", &cookie).await.text();
    assert!(
        t.contains("<h1>Werkbank</h1>") && t.contains("<strong>fett</strong>"),
        "{t}"
    );
    assert!(
        !t.contains("<script>alert") && !t.contains("javascript:"),
        "{t}"
    );

    let t = e.get_h("/Medien/README?view", &cookie).await.text();
    assert!(
        t.contains(r#"data-state="text""#) && t.contains("plain &lt;b&gt;text"),
        "{t}"
    );
    let t = e.get_h("/Medien/blob?view", &cookie).await.text();
    assert!(t.contains(r#"data-state="none""#), "{t}");
    let t = e.get_h("/Medien/a.txt?view", &cookie).await.text();
    assert!(t.contains("0123456789"), "{t}");
}

#[tokio::test]
async fn viewer_offers_delete_and_share_to_those_who_may() {
    let e = env();
    let teiler = e.session("Teiler", "teiler").await;
    let t = e
        .get_h("/Medien/a.txt?view", &[("cookie", &teiler.cookie)])
        .await
        .text();
    assert!(
        t.contains("viewer__delete") && t.contains(r#"action="/Medien/""#),
        "{t}"
    );
    assert!(
        t.contains("/.cc/shares/new?vol=Medien&amp;path=a.txt"),
        "{t}"
    );
    // The delete form posts to the folder like the listing does.
    let r = e
        .form_post(&teiler, "/Medien/", &[("op", "delete"), ("n", "a.txt")])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.text());
    assert!(!e.root().join("medien/a.txt").exists());
}

#[tokio::test]
async fn share_visitors_get_thumbnails_and_the_viewer() {
    let e = env();
    e.put("medien/Urlaub Gardasee/IMG_2041.jpg", &jpeg(900, 600));
    let admin = e.session("Admin", "admin").await;
    let (id, pw) = e
        .create_share(&admin, "Medien", "Urlaub Gardasee", &[])
        .await;
    // Locked: the password page, no picture.
    let r = e.get(&format!("/s/{id}/IMG_2041.jpg?thumb")).await;
    assert!(
        r.header("content-type").starts_with("text/html"),
        "{}",
        r.header("content-type")
    );
    assert!(r.text().contains("/.cc/unlock"));
    let cookie = e.visit(&id, &pw).await;
    let h = [("cookie", cookie.as_str())];
    let t = e.get_h(&format!("/s/{id}/"), &h).await.text();
    assert!(t.contains("IMG_2041.jpg?thumb&amp;v="), "{t}");
    let r = e.get_h(&format!("/s/{id}/IMG_2041.jpg?thumb"), &h).await;
    assert_eq!((r.status, img_dims(&r.body)), (StatusCode::OK, (480, 320)));
    let t = e
        .get_h(&format!("/s/{id}/IMG_2041.jpg?view"), &h)
        .await
        .text();
    // The viewer has no "shared by" line: the folder page says it.
    assert!(
        !t.contains("share-line") && t.contains(r#"data-state="image""#),
        "{t}"
    );
    assert!(
        !t.contains("viewer__delete") && !t.contains("/.cc/shares/new"),
        "{t}"
    );
    // Thumbnails and the viewer aren't downloads.
    assert_eq!(e.share(&id).downloads, 0);

    // A single shared picture: the card shows it.
    let (id, pw) = e
        .create_share(&admin, "Medien", "Urlaub Gardasee/IMG_2041.jpg", &[])
        .await;
    let cookie = e.visit(&id, &pw).await;
    let h = [("cookie", cookie.as_str())];
    let t = e.get_h(&format!("/s/{id}"), &h).await.text();
    assert!(
        t.contains("file-card") && t.contains("IMG_2041.jpg?thumb=view&amp;v="),
        "{t}"
    );
    let r = e
        .get_h(&format!("/s/{id}/IMG_2041.jpg?thumb=view"), &h)
        .await;
    assert_eq!((r.status, img_dims(&r.body)), (StatusCode::OK, (900, 600)));
}

// --- dashboard and alerts --------------------------------------------------------------

use crate::health::{self, Probe, SmartFile, Snapshot};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn sent_titles(e: &Env) -> Vec<String> {
    e.state
        .notifier
        .sent
        .lock()
        .unwrap()
        .iter()
        .map(|m| m.title.clone())
        .collect()
}

/// A pool resilvering after a disk failed, an md mirror, a failing disk; no ZFS datasets.
fn degraded_snapshot(taken: i64) -> Snapshot {
    let mut s = Snapshot::empty(taken);
    let mut pools = health::zpool::parse(
        &fixture("zpool-status-degraded.json"),
        &fixture("zpool-list-two.json"),
    )
    .unwrap();
    pools[1].vdevs[0].children[1].disk = Some("sdb".into());
    s.pools = Probe::Ok(pools);
    s.md = Probe::Ok(health::mdstat::parse(
        "md0 : active raid1 nvme1n1p2[1] nvme0n1p2[0]\n      1 blocks super 1.2 [2/2] [UU]\n",
    ));
    let v: serde_json::Value =
        serde_json::from_slice(&fixture("smartctl-ata-failing.json")).unwrap();
    let smart = health::smart::parse(&v, taken - 60);
    s.disks = vec![health::disks::Disk {
        name: "sdb".into(),
        kind: health::disks::Kind::Hdd,
        model: smart.model.clone().unwrap(),
        serial: smart.serial.clone(),
        size: 3_000_592_982_016,
        label: Some("Bay 3".into()),
        roles: vec![health::disks::Role::Pool("fast".into())],
        smart: Some(smart),
        smart_state: health::disks::SmartState::Ok,
    }];
    s.smart = SmartFile::Ok {
        collected: taken - 60,
    };
    s.host.root_fs = Some(health::host::FsUse {
        total: 100 << 30,
        used: 5 << 30,
        avail: 95 << 30,
    });
    s
}

/// Like a monitor tick, with a given snapshot instead of this machine's.
fn tick_with(e: &Env, snap: Snapshot) -> Vec<crate::notify::Message> {
    let changes = monitor::apply(&e.state, &snap).unwrap();
    let msgs: Vec<_> = changes
        .iter()
        .map(|c| monitor::message(&e.state, c, snap.taken))
        .collect();
    e.state.health.set_latest(snap);
    msgs
}

#[tokio::test]
async fn dashboard_is_for_the_admin_and_shows_what_the_machine_has() {
    let e = env();
    let admin = e.session("Admin", "admin").await;
    let jana = e.session("jana", "familie").await;
    assert_eq!(
        e.get("/.cc/admin/dashboard").await.status,
        StatusCode::NOT_FOUND
    );
    let r = e
        .get_h("/.cc/admin/dashboard", &[("cookie", &jana.cookie)])
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let t = e
        .get_h("/.cc/admin/dashboard", &[("cookie", &admin.cookie)])
        .await
        .text();
    assert!(
        t.contains("first reading") && t.contains("data-verdict=\"stale\""),
        "{t}"
    );

    tick_with(&e, degraded_snapshot(now()));
    let r = e
        .get_h("/.cc/admin/dashboard", &[("cookie", &admin.cookie)])
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(e.state.health.watched(now()));
    let t = r.text();
    for want in [
        "data-verdict=\"critical\"",
        "dashboard.js",
        "Pool fast is DEGRADED: Bay 3 (WDC WD30EFRX-68AX9N0, …LE0004) FAULTED",
        "Resilver running: 37 %",
        "R 3 · W 0 · C 12",
        "mirror-1 (special)",
        "Spares",
        "Bay 3",
        "Failing",
        "Completed: read failure",
        "184 / 16 / 16",
        "dash-section--md",
        "nvme1n1p2",
        "Never scrubbed",
    ] {
        assert!(t.contains(want), "{want} missing:\n{t}");
    }
    // No datasets were read (Absent): no empty section for them.
    assert!(!t.contains("dash-section--datasets"), "{t}");

    // The landing page tells the admin, and only the admin.
    let t = e.get_h("/", &[("cookie", &admin.cookie)]).await.text();
    assert!(
        t.contains("class=\"health-line\" data-state=\"critical\"")
            && t.contains("href=\"/.cc/admin/dashboard\""),
        "{t}"
    );
    let t = e.get_h("/", &[("cookie", &jana.cookie)]).await.text();
    assert!(
        !t.contains("health-line") && !t.contains("/.cc/admin/dashboard"),
        "{t}"
    );
}

/// Per-minute readings and hourly samples, oldest first.
type ActivityFixture = (
    Vec<(i64, health::history::Activity)>,
    Vec<(i64, health::history::Sample)>,
);

/// A day of per-minute activity and 90 days of hourly samples: a quiet machine that
/// scrubs and backs up at night.
fn synthetic_activity(now: i64) -> ActivityFixture {
    use health::history::{Activity, Sample};
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % 10_000) as f64 / 10_000.0
    };
    let mut at = |t: i64| {
        let hour = (t.rem_euclid(86_400)) as f64 / 3600.0;
        let night = (-(hour - 4.0).powi(2) / 0.6).exp();
        let evening = (-(hour - 20.5).powi(2) / 2.0).exp();
        Activity {
            cpu: Some(3.0 + 4.0 * rnd() + 45.0 * night + 12.0 * evening * rnd()),
            iowait: Some(0.5 + 18.0 * night * rnd()),
            mem: Some(9.5e9 + 1.2e9 * night + 3e8 * rnd()),
            arc: Some(5.8e9 + 6e8 * night),
            net_rx: Some(2e4 + 4e4 * rnd() + 2.2e7 * evening * rnd() + 8e6 * night),
            net_tx: Some(1e4 + 2e4 * rnd() + 3e6 * evening * rnd()),
            disk_read: Some(1e5 * rnd() + 1.8e8 * night + 2e7 * evening * rnd()),
            disk_write: Some(5e4 * rnd() + 4e7 * night + 6e6 * evening * rnd()),
        }
    };
    let minutes = (0..1440)
        .rev()
        .map(|k| (now - k * 60, at(now - k * 60)))
        .collect();
    let first = now - 1439 * 60;
    let hours = (1..=90 * 24)
        .rev()
        .map(|k| first - first.rem_euclid(3600) - (k - 1) * 3600)
        .map(|h| {
            let mut s = Sample {
                activity: Some(at(h - 1800)),
                ..Sample::default()
            };
            let days = (h - (now - 90 * 86_400)) as f64 / 86_400.0;
            s.pools.insert(
                "tank".into(),
                ((2.9e12 + days * 1.2e10) as u64, 4_000_000_000_000),
            );
            s.temps.insert(
                "WD-WCC4N0000004".into(),
                34 + (4.0 * at(h).cpu.unwrap() / 50.0) as i32,
            );
            (h, s)
        })
        .collect();
    (minutes, hours)
}

#[tokio::test]
async fn activity_charts_follow_the_range_and_mark_events() {
    let mut e = env();
    Arc::get_mut(&mut e.state).unwrap().skins = ["anime", "classic", "gaming", "modern", "sleek"]
        .map(String::from)
        .into();
    let admin = e.session("Admin", "admin").await;
    let t = now();
    let (minutes, hours) = synthetic_activity(t);
    let mut snap = degraded_snapshot(t);
    snap.host.mem_total = Some(16_000_000_000);
    snap.host.mem_available = Some(6_000_000_000);
    tick_with(&e, snap);
    e.state.health.set_recent(minutes);
    e.state.health.set_history(hours);
    let page = |q: &'static str| {
        let (e, cookie) = (&e, admin.cookie.clone());
        async move {
            e.get_h(&format!("/.cc/admin/dashboard{q}"), &[("cookie", &cookie)])
                .await
                .text()
        }
    };
    let day = page("").await;
    for want in [
        "dashboard.css",
        "data-range=\"24h\"",
        "data-n=\"288\"",
        "data-kind=\"cpu\"",
        "data-kind=\"memory\"",
        "data-kind=\"network\"",
        "data-kind=\"disks\"",
        // Memory is drawn against the machine's total.
        "data-max=\"16000000000\"",
        "href=\"?range=24h\" aria-current=\"true\"",
        "pulse__mark--job",
        "Daily cleanup and backup (04:00)",
        // The alert the degraded snapshot fired is marked on the time axis.
        "pulse__flag--critical",
        "Processor, last 24 hours: busy averaged",
    ] {
        assert!(day.contains(want), "{want} missing:\n{day}");
    }
    let cpu = day.split("data-kind=\"cpu\"").nth(1).unwrap();
    let a = cpu
        .split("data-a=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert_eq!(a.split(',').count(), 288);
    assert!(a.split(',').all(|v| !v.is_empty()), "{a}");

    let week = page("?range=7d").await;
    assert!(
        week.contains("data-n=\"168\"")
            && week.contains("href=\"?range=7d\" aria-current=\"true\""),
        "{week}"
    );
    // The nightly cleanup is marked on the day view only.
    assert!(!week.contains("pulse__mark--job"));
    let quarter = page("?range=90d").await;
    assert!(quarter.contains("data-n=\"90\"") && quarter.contains("daily averages"));

    // Before the first reading: the section says so instead of drawing empty charts.
    let e2 = env();
    let admin2 = e2.session("Admin", "admin").await;
    tick_with(&e2, Snapshot::empty(t));
    let t2 = e2
        .get_h("/.cc/admin/dashboard", &[("cookie", &admin2.cookie)])
        .await
        .text();
    assert!(t2.contains("activity__empty"), "{t2}");

    // A machine that reads only some of it (no ZFS, no physical NIC): charts and series
    // without readings stay out.
    let only = health::history::Activity {
        cpu: Some(12.0),
        mem: Some(4e9),
        ..Default::default()
    };
    e2.state
        .health
        .set_recent(vec![(t - 120, only), (t - 60, only)]);
    let t3 = e2
        .get_h("/.cc/admin/dashboard", &[("cookie", &admin2.cookie)])
        .await
        .text();
    assert!(
        t3.contains("data-kind=\"cpu\"")
            && t3.contains("data-kind=\"memory\"")
            && !t3.contains("data-kind=\"network\"")
            && !t3.contains("ZFS cache")
            && !t3.contains("waiting for disks")
            && t3.contains(">12 %<"),
        "{t3}"
    );
}

#[tokio::test]
async fn alerts_fire_once_resolve_and_show_on_the_alerts_page() {
    let e = env();
    let admin = e.session("Admin", "admin").await;
    // All snapshots in one hour, so one hourly reading is kept (now() at :59 would span two).
    let t0 = now() / 3600 * 3600;
    let msgs = tick_with(&e, degraded_snapshot(t0));
    let titles: Vec<&str> = msgs.iter().map(|m| m.title.as_str()).collect();
    assert!(
        titles.contains(&"Pool fast is DEGRADED: Bay 3 (WDC WD30EFRX-68AX9N0, …LE0004) FAULTED"),
        "{titles:?}"
    );
    assert!(
        titles.contains(&"Bay 3 (WDC WD30EFRX-68AX9N0, …LE0004): SMART says the disk is failing")
    );
    assert!(titles.contains(&"Pool fast is resilvering (37 %)"));
    let crit = msgs
        .iter()
        .find(|m| m.title.starts_with("Pool fast is DEGRADED"))
        .unwrap();
    assert_eq!(crit.level, crate::notify::Level::Critical);
    assert!(
        crit.body
            .contains("https://files.example.org/.cc/admin/dashboard"),
        "{}",
        crit.body
    );
    // A minute later nothing new is sent.
    assert!(tick_with(&e, degraded_snapshot(t0 + 60)).is_empty());

    // The pool is whole again, the disk was replaced.
    let mut ok = Snapshot::empty(t0 + 120);
    let mut pools = health::zpool::parse(
        &fixture("zpool-status-raidz1.json"),
        &fixture("zpool-list.json"),
    )
    .unwrap();
    // The fixture's scrub has a fixed date; a recent one, or it counts as overdue.
    for scan in pools.iter_mut().filter_map(|p| p.scan.as_mut()) {
        scan.end = Some(t0 - 86_400);
    }
    ok.pools = Probe::Ok(pools);
    ok.smart = SmartFile::Ok {
        collected: t0 + 100,
    };
    ok.host = degraded_snapshot(t0).host;
    let msgs = tick_with(&e, ok);
    assert!(
        msgs.iter()
            .all(|m| m.level == crate::notify::Level::Resolved),
        "{msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.title == "Pool fast finished resilvering")
    );
    assert!(
        msgs.iter()
            .any(|m| m.title == "Resolved: Pool fast has 2 files with permanent errors")
    );

    let t = e
        .get_h("/.cc/admin/alerts", &[("cookie", &admin.cookie)])
        .await
        .text();
    assert!(t.contains("Nothing is wrong right now."), "{t}");
    assert!(
        t.contains("data-what=\"fired\"") && t.contains("data-what=\"resolved\""),
        "{t}"
    );
    assert!(t.contains("No channel is set up"), "{t}");
    // Its alert cards use the dashboard's styles.
    assert!(t.contains("/.cc/assets/dashboard.css"), "{t}");
    // An hourly reading was kept for the charts.
    let h: Vec<(i64, health::history::Sample)> = e.state.db.history(0).unwrap();
    assert_eq!(h.len(), 1);
    assert!(h[0].1.pools.contains_key("fast"));

    // Test messages need a configured channel and a CSRF token.
    let r = e
        .send_body(
            "POST",
            "/.cc/admin/alerts",
            "127.0.0.1",
            &[FORM, ("cookie", &admin.cookie)],
            form(&[("op", "test"), ("channel", "telegram")]),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = e
        .form_post(
            &admin,
            "/.cc/admin/alerts",
            &[("op", "test"), ("channel", "telegram")],
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_GATEWAY);
    assert!(
        r.text().contains("telegram is not configured"),
        "{}",
        r.text()
    );
}

#[tokio::test]
async fn sign_ins_and_share_lockouts_raise_events_once() {
    let e = env();
    e.add_user("Robin", "admin", PW, false);
    let remote = [("cf-connecting-ip", "203.0.113.9"), ("cf-ipcountry", "AT")];
    e.login_from("192.0.2.10", &remote, "robin", PW, "/").await;
    e.login_from("192.0.2.10", &remote, "robin", PW, "/").await;
    e.login("robin", PW).await;
    assert_eq!(
        sent_titles(&e),
        ["Admin Robin signed in from a new address: 203.0.113.9 (AT)"]
    );

    let admin = e.session("Admin", "admin").await;
    let (id, _) = e.create_share(&admin, "Medien", "a.txt", &[]).await;
    let peer = [("cf-connecting-ip", "203.0.113.5")];
    for _ in 0..crate::auth::backoff::FREE_TRIES + 2 {
        e.unlock(&id, "nein-nein-nein", "192.0.2.10", &peer).await;
    }
    let titles = sent_titles(&e);
    assert_eq!(titles.len(), 2, "{titles:?}");
    assert_eq!(
        titles[1],
        format!("Wrong passwords for share {id} from 203.0.113.5: slowed down for 1 min")
    );
    // The events are in the alert history.
    for _ in 0..50 {
        let log: Vec<health::alerts::LogEntry> = e.state.db.alert_log(10).unwrap();
        if log.len() == 2 {
            assert!(log.iter().all(|l| l.what == "event"));
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("events not logged");
}

#[tokio::test]
async fn public_uploads_notify_once_per_burst() {
    let e = env();
    let admin = e.session("Admin", "admin").await;
    let r = e
        .form_post(
            &admin,
            "/.cc/admin/volumes",
            &[
                ("op", "open"),
                ("vol", "Share"),
                ("expiry", "1d"),
                ("own_password", "Briefkasten 7"),
                ("notify", "1"),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = e
        .send_body(
            "POST",
            "/.cc/public-write",
            "127.0.0.1",
            &[FORM],
            form(&[
                ("vol", "Share"),
                ("password", "Briefkasten 7"),
                ("next", "/Share/"),
            ]),
        )
        .await;
    let cookie = cookie_of(&r);
    let page = e.get_h("/Share/", &[("cookie", &cookie)]).await.text();
    let v = visitor(
        cookie.clone(),
        attr_after(&page, "data-js=\"upload\"", "data-csrf"),
    );
    for name in ["eins.txt", "zwei.txt"] {
        let r = e.upload(&v, "Share", "", name, b"x", "ask").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    let titles = sent_titles(&e);
    assert_eq!(titles.len(), 1, "{titles:?}");
    assert!(
        titles[0].starts_with("Public upload in Share: Share/eins.txt from 127.0.0.1"),
        "{titles:?}"
    );
}

mod admin;
mod appearance;
mod ops;
mod phone;
mod search;
mod share_dialog;
mod share_view;
mod status;
mod users;
mod viewer;

#[tokio::test]
async fn visitor_pages_take_the_language_from_cookie_or_browser() {
    let e = env();
    let admin = e.session("Admin", "admin").await;
    let (id, _) = e
        .create_share(&admin, "Medien", "Urlaub Gardasee", &[])
        .await;
    let page = format!("/s/{id}");
    let t = e
        .get_h(&page, &[("accept-language", "de-AT,de;q=0.9")])
        .await
        .text();
    assert!(
        t.contains("lang=\"de\"") && t.contains("Geschützte Freigabe"),
        "{t}"
    );
    let t = e
        .get_h(
            &page,
            &[("accept-language", "de"), ("cookie", "cc_lang=en")],
        )
        .await
        .text();
    assert!(
        t.contains("lang=\"en\"") && t.contains("Protected share"),
        "{t}"
    );

    // The sign-in page keeps the brand and the language switch, back to itself.
    let t = e.get("/.cc/login?next=%2FMedien%2F").await.text();
    assert!(
        t.contains("class=\"brand")
            && t.contains("/.cc/lang?set=de&amp;next=%2F.cc%2Flogin%3Fnext%3D%252FMedien%252F"),
        "{t}"
    );
    let r = e
        .get("/.cc/lang?set=de&next=%2F.cc%2Flogin%3Fnext%3D%252FMedien%252F")
        .await;
    assert_eq!(r.header("location"), "/.cc/login?next=%2FMedien%2F");
    assert!(r.header("set-cookie").starts_with("cc_lang=de;"));
}

fn tree_paths(body: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(body)
        .lines()
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            v["path"].as_str().unwrap().to_string()
        })
        .collect()
}

#[tokio::test]
async fn tree_of_a_folder_and_of_a_selection() {
    let e = env();
    e.act_as(Some(admin()));
    let r = e.get("/Medien/?tree").await;
    assert_eq!(
        (
            r.status,
            r.header("content-type"),
            r.header("cache-control")
        ),
        (
            StatusCode::OK,
            "application/x-ndjson; charset=utf-8",
            "no-store"
        )
    );
    // Like the zip: no internal names, no symlinks, no dot-names unless asked.
    assert_eq!(
        tree_paths(&r.body),
        [
            "a.txt",
            "page.html",
            "Urlaub Gardasee",
            "Urlaub Gardasee/IMG_2041.jpg"
        ]
    );
    let first: serde_json::Value = serde_json::from_str(r.text().lines().next().unwrap()).unwrap();
    assert_eq!(
        (first["dir"].as_bool(), first["size"].as_u64()),
        (Some(false), Some(10))
    );
    assert!(first["mtime"].as_str().unwrap().ends_with('Z'), "{first}");
    let hidden = tree_paths(&e.get("/Medien/?tree&hidden=1").await.body);
    assert_eq!(hidden[0], ".git", "{hidden:?}");

    let r = e
        .send_body(
            "POST",
            "/Medien/",
            "127.0.0.1",
            &[FORM],
            form(&[("op", "tree"), ("n", "Urlaub Gardasee"), ("n", "a.txt")]),
        )
        .await;
    assert_eq!(
        tree_paths(&r.body),
        ["a.txt", "Urlaub Gardasee", "Urlaub Gardasee/IMG_2041.jpg"]
    );
    for bad in ["/Medien/?tree&n=..%2Fx", "/Medien/?tree&n=.git"] {
        assert_eq!(e.get(bad).await.status, StatusCode::BAD_REQUEST, "{bad}");
    }

    // Others: hidden=1 does nothing; without read rights, nothing at all.
    e.act_as(Some(Principal::User {
        name: "jana".into(),
        role: "familie".into(),
    }));
    let names = tree_paths(&e.get("/Medien/?tree&hidden=1").await.body);
    assert!(!names.iter().any(|n| n.starts_with('.')), "{names:?}");
    e.act_as(None);
    let r = e.get("/Medien/?tree").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    // A public volume: anonymous visitors use a download slot for it.
    assert_eq!(tree_paths(&e.get("/Share/?tree").await.body), ["hello.txt"]);
    let ip = "127.0.0.1".parse().unwrap();
    let held: Vec<_> = (0..4)
        .map(|_| e.state.limiter.try_acquire(ip, 4).unwrap())
        .collect();
    assert_eq!(
        e.get("/Share/?tree").await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    drop(held);
}

#[tokio::test]
async fn download_slots_for_visitors() {
    let e = env();
    let json = |r: Res| serde_json::from_slice::<serde_json::Value>(&r.body).unwrap();
    let r = e.get("/.cc/dl-slots").await;
    assert_eq!(r.header("cache-control"), "no-store");
    assert_eq!(json(r), serde_json::json!({"max": 4, "free": 4}));
    let ip = "127.0.0.1".parse().unwrap();
    let held = e.state.limiter.try_acquire(ip, 4).unwrap();
    assert_eq!(
        json(e.get("/.cc/dl-slots").await),
        serde_json::json!({"max": 4, "free": 3})
    );
    let s = e.session("jana", "familie").await;
    let r = e.get_h("/.cc/dl-slots", &[("cookie", &s.cookie)]).await;
    assert_eq!(json(r), serde_json::json!({"max": null, "active": 0}));
    // Accounts' downloads aren't limited but counted while their body streams.
    let dl = e.get_h("/Medien/a.txt?dl", &[("cookie", &s.cookie)]).await;
    assert_eq!(dl.status, StatusCode::OK);
    let held2 = e.state.account_downloads.track(ip);
    let r = e.get_h("/.cc/dl-slots", &[("cookie", &s.cookie)]).await;
    assert_eq!(json(r), serde_json::json!({"max": null, "active": 1}));
    drop(held2);

    // Shares: below the share, after the password; visitors always count.
    let admin = e.session("Admin", "admin").await;
    let (id, pw) = e
        .create_share(&admin, "Medien", "Urlaub Gardasee", &[])
        .await;
    let slots = format!("/s/{id}/.cc/dl-slots");
    assert_eq!(e.get(&slots).await.status, StatusCode::UNAUTHORIZED);
    let cookie = cookie_of(&e.unlock(&id, &pw, "127.0.0.1", &[]).await);
    let c = [("cookie", cookie.as_str())];
    assert_eq!(
        json(e.get_h(&slots, &c).await),
        serde_json::json!({"max": 4, "free": 3})
    );
    drop(held);
    let r = e.get_h(&format!("/s/{id}/?tree"), &c).await;
    assert_eq!(tree_paths(&r.body), ["IMG_2041.jpg"]);
    let r = e
        .send_body(
            "POST",
            &format!("/s/{id}/"),
            "127.0.0.1",
            &[FORM, ("cookie", &cookie)],
            form(&[("op", "tree"), ("n", "IMG_2041.jpg")]),
        )
        .await;
    assert_eq!(tree_paths(&r.body), ["IMG_2041.jpg"]);
    let r = e
        .send_body(
            "POST",
            &format!("/s/{id}/"),
            "127.0.0.1",
            &[FORM, ("cookie", &cookie)],
            form(&[("op", "bogus")]),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // Without the password: the password page, nothing about the content.
    let r = e.get(&format!("/s/{id}/?tree")).await;
    assert!(
        r.header("content-type").starts_with("text/html") && !r.text().contains("IMG_2041"),
        "{}",
        r.text()
    );
}
