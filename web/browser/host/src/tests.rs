use super::*;
use axum::body::{Body, to_bytes};
use std::fs;
use tower::ServiceExt;

fn get(path: &str) -> axum::http::request::Builder {
    Request::get(path).header(header::HOST, "localhost:3000")
}

async fn response(router: &Router, request: axum::http::request::Builder) -> Response {
    router
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn page(router: &Router, path: &str) -> String {
    let reply = response(router, get(path)).await;
    assert_eq!(reply.status(), 200);
    String::from_utf8(to_bytes(reply.into_body(), 256).await.unwrap().to_vec()).unwrap()
}

#[tokio::test]
async fn proxy_keeps_offline_play_on_the_configured_https_host() {
    let site = tempfile::tempdir().unwrap();
    fs::write(site.path().join("index.html"), "game").unwrap();
    let hosts = site_hosts(3000, Some("https://play.example.org")).unwrap();
    let host = router(site.path().into(), hosts, Some(3001));
    let offline = Request::get("/index.html?offline").header(header::HOST, "play.example.org");
    let reply = response(&host, offline).await;
    assert_eq!(reply.status(), 200);
    assert_eq!(reply.headers()["cross-origin-opener-policy"], "same-origin");
    let other = get("/index.html").header("x-forwarded-host", "play.example.org");
    assert_eq!(response(&host, other).await.status(), 403);
}

#[tokio::test]
async fn both_modes_use_the_same_static_game_without_a_running_backend() {
    let site = tempfile::tempdir().unwrap();
    fs::write(site.path().join("index.html"), "game").unwrap();
    fs::write(site.path().join("launcher.html"), "launcher").unwrap();
    fs::write(site.path().join("session"), "private").unwrap();
    let single = router(site.path().into(), site_hosts(3000, None).unwrap(), None);
    assert_eq!(page(&single, "/?world=Test").await, "game");
    assert_eq!(response(&single, get("/session")).await.status(), 404);

    // Port zero cannot be a TCP listener. Both pages still have to work.
    let multi = router(site.path().into(), site_hosts(3000, None).unwrap(), Some(0));
    let failed = response(&multi, get("/session")).await;
    assert_eq!(failed.status(), 503);
    assert_eq!(failed.headers()["cache-control"], "no-store");
    assert_eq!(page(&multi, "/?error=expired").await, "launcher");
    assert_eq!(page(&multi, "/index.html?online").await, "game");
    assert_eq!(page(&multi, "/index.html?offline").await, "game");

    // A browser revalidating the launcher after a switch to singleplayer
    // must get the game even if index.html is older than launcher.html.
    let launcher = response(&multi, get("/")).await;
    let reload = get("/").header(
        header::IF_MODIFIED_SINCE,
        &launcher.headers()["last-modified"],
    );
    assert_eq!(response(&single, reload).await.status(), 200);
}

#[tokio::test]
async fn compressed_wasm_keeps_its_type_isolation_and_cache_validator() {
    let site = tempfile::tempdir().unwrap();
    fs::write(site.path().join("horizon.wasm"), "plain").unwrap();
    fs::write(site.path().join("horizon.wasm.br"), "compressed").unwrap();
    let host = router(site.path().into(), site_hosts(3000, None).unwrap(), None);
    let wasm = || get("/horizon.wasm").header(header::ACCEPT_ENCODING, "br");
    let reply = response(&host, wasm()).await;
    assert_eq!(reply.status(), 200);
    assert_eq!(reply.headers()["content-type"], "application/wasm");
    assert_eq!(reply.headers()["content-encoding"], "br");
    assert_eq!(reply.headers()["vary"], "Accept-Encoding");
    assert_eq!(reply.headers()["cross-origin-opener-policy"], "same-origin");
    assert_eq!(
        reply.headers()["cross-origin-embedder-policy"],
        "require-corp"
    );
    let date = &reply.headers()["last-modified"];
    let cached = response(&host, wasm().header(header::IF_MODIFIED_SINCE, date)).await;
    assert_eq!(cached.status(), 304);

    // Rolling back a release can replace this file with an older, same-size one.
    let restored = site.path().join("horizon.wasm.br");
    fs::write(&restored, "older wasm").unwrap();
    fs::File::options()
        .write(true)
        .open(restored)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let rollback = response(&host, wasm().header(header::IF_MODIFIED_SINCE, date)).await;
    assert_eq!(rollback.status(), 200);
    assert_eq!(
        to_bytes(rollback.into_body(), 256).await.unwrap(),
        "older wasm"
    );
    assert_eq!(page(&host, "/horizon.wasm").await, "plain");
}

#[tokio::test]
async fn only_content_addressed_media_is_immutable_and_private_files_are_hidden() {
    let site = tempfile::tempdir().unwrap();
    let media = site.path().join("media");
    fs::create_dir(&media).unwrap();
    let name = format!("{}.bin", "abc1".repeat(16));
    fs::write(media.join(&name), "music").unwrap();
    fs::write(media.join("secrets.bin"), "private").unwrap();
    fs::write(site.path().join("invites"), "private").unwrap();
    let host = router(site.path().into(), site_hosts(3000, None).unwrap(), None);
    let reply = response(&host, get(&format!("/media/{name}"))).await;
    assert_eq!(reply.status(), 200);
    assert_eq!(
        reply.headers()["cache-control"],
        "private, max-age=31536000, immutable"
    );
    for path in [
        "/invites",
        "/media/secrets.bin",
        "/media/%2e%2e/invites",
        "/media/",
    ] {
        assert_eq!(response(&host, get(path)).await.status(), 404);
    }
    let foreign = Request::get("/").header(header::HOST, "other.example");
    assert_eq!(response(&host, foreign).await.status(), 403);
}
