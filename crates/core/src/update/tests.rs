use std::sync::Mutex;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

const LATEST: &str = "/repos/Alterkai/komikdex-desktop/releases/latest";
const NAME: &str = "KomikDex-Setup-1.1.0.exe";
const BODY: &[u8] = b"pretend installer";

fn config(base: &str) -> UpdateConfig {
    UpdateConfig {
        api_base: base.into(),
        download_base: base.into(),
        current: "1.0.0".into(),
        installed: true,
        max_bytes: 1000,
        ..UpdateConfig::default()
    }
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn url(base: &str, tag: &str, name: &str) -> String {
    format!("{base}/{REPO}/releases/download/{tag}/{name}")
}

fn release(base: &str, tag: &str) -> Value {
    let name = format!("KomikDex-Setup-{}.exe", tag.trim_start_matches('v'));
    json!({
        "tag_name": tag,
        "draft": false,
        "prerelease": false,
        "assets": [{
            "name": name,
            "browser_download_url": url(base, tag, &name),
            "size": BODY.len(),
            "digest": format!("sha256:{}", digest(BODY)),
        }],
    })
}

fn judged(raw: Value) -> Option<Release> {
    judge(
        &config("https://github.com"),
        serde_json::from_value(raw).unwrap(),
    )
}

fn asset(base: &str) -> Asset {
    Asset {
        name: NAME.into(),
        url: url(base, "v1.1.0", NAME),
        size: BODY.len() as u64,
        sha256: digest(BODY),
    }
}

async fn serve(status: u16, body: impl Into<Vec<u8>>) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(status).set_body_bytes(body.into()))
        .mount(&server)
        .await;
    server
}

async fn fetched(server: &MockServer, asset: &Asset) -> Result<Package, UpdateError> {
    let data = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let result = download(&config(&server.uri()), asset, data.path(), &cancel, |_| {}).await;
    if result.is_err() {
        let left = std::fs::read_dir(data.path().join("updates"))
            .map(Iterator::count)
            .unwrap_or(0);
        assert_eq!(left, 0, "a failed download leaves nothing behind");
    }
    result
}

#[test]
fn only_a_newer_full_version_is_offered() {
    let base = "https://github.com";
    for newer in ["v1.0.1", "v1.1.0", "v2.0.0", "v1.0.10"] {
        assert!(judged(release(base, newer)).is_some(), "{newer}");
    }
    for not in [
        "v1.0.0",
        "v0.9.9",
        "1.1.0",
        "v1.1",
        "v1.1.0.1",
        "v1.1.0-rc.1",
        "v1.1.x",
        "v+1.1.0",
        "v1..0",
        "release-2",
        "v",
    ] {
        assert_eq!(judged(release(base, not)), None, "{not}");
    }
    for flag in ["draft", "prerelease"] {
        let mut raw = release(base, "v1.1.0");
        raw[flag] = json!(true);
        assert_eq!(judged(raw), None, "{flag}");
    }
}

#[test]
fn a_release_without_our_installer_is_ignored() {
    let good = url("https://github.com", "v1.1.0", NAME);
    for (field, value) in [
        ("name", "KomikDex-Setup-1.1.1.exe".to_string()),
        ("browser_download_url", good.replace("https:", "http:")),
        (
            "browser_download_url",
            good.replace("github.com", "github.com.evil.test"),
        ),
        (
            "browser_download_url",
            good.replace("github.com", "user@github.com"),
        ),
        ("browser_download_url", good.replace("Alterkai", "someone")),
        (
            "browser_download_url",
            good.replace("v1.1.0/", "v1.1.0/../../../../other/"),
        ),
    ] {
        let mut raw = release("https://github.com", "v1.1.0");
        raw["assets"][0][field] = json!(value);
        assert_eq!(judged(raw), None, "{field} {value}");
    }
}

#[test]
fn without_a_checksum_only_the_page_is_offered() {
    for digest in [json!(null), json!("sha1:abc"), json!("sha256:1234")] {
        let mut raw = release("https://github.com", "v1.1.0");
        raw["assets"][0]["digest"] = digest;
        let release = judged(raw).unwrap();
        assert_eq!(release.asset, None);
        assert_eq!(
            release.page,
            "https://github.com/Alterkai/komikdex-desktop/releases/tag/v1.1.0"
        );
    }
}

#[tokio::test]
async fn asking_tells_github_nothing_about_komikdex() {
    let server = MockServer::start().await;
    Mock::given(path(LATEST))
        .respond_with(ResponseTemplate::new(200).set_body_json(release(&server.uri(), "v1.1.0")))
        .mount(&server)
        .await;
    let found = check(&config(&server.uri())).await.unwrap().unwrap();
    assert_eq!(found.asset, Some(asset(&server.uri())));

    let requests = server.received_requests().await.unwrap();
    let headers = &requests[0].headers;
    assert_eq!(headers["user-agent"], "komikdex-desktop/1.0.0");
    let mut names: Vec<&str> = headers.keys().map(|name| name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["accept", "host", "user-agent"]);
}

#[tokio::test]
async fn trouble_is_quiet() {
    let none = serve(404, "").await;
    assert_eq!(check(&config(&none.uri())).await, Ok(None));
    for (status, body) in [(403, "rate limit"), (500, ""), (200, "<html>")] {
        let server = serve(status, body).await;
        assert_eq!(
            check(&config(&server.uri())).await,
            Err(UpdateError::Network)
        );
    }
    let offline = config("http://127.0.0.1:1");
    assert_eq!(check(&offline).await, Err(UpdateError::Network));
}

#[tokio::test]
async fn a_download_is_kept_only_when_it_matches() {
    let server = serve(200, BODY).await;
    let good = asset(&server.uri());

    let data = tempfile::tempdir().unwrap();
    let seen = Mutex::new(Vec::new());
    let package = download(
        &config(&server.uri()),
        &good,
        data.path(),
        &CancellationToken::new(),
        |percent| seen.lock().unwrap().push(percent),
    )
    .await
    .unwrap();
    assert_eq!(package.path, data.path().join("updates").join(NAME));
    assert_eq!(std::fs::read(&package.path).unwrap(), BODY);
    assert_eq!(seen.lock().unwrap().last(), Some(&100));
    assert!(package.verify().is_ok());

    // Changed after the download: it must not be started.
    std::fs::write(&package.path, b"something elsexxx").unwrap();
    assert_eq!(package.launch(), Err(UpdateError::Mismatch));
    std::fs::remove_file(&package.path).unwrap();
    assert_eq!(package.launch(), Err(UpdateError::Mismatch));

    clean(data.path());
    assert!(!data.path().join("updates").exists());

    let wrong_hash = Asset {
        sha256: digest(b"other"),
        ..good.clone()
    };
    for size in [good.size - 1, good.size + 1, 0] {
        let wrong = Asset {
            size,
            ..good.clone()
        };
        assert_eq!(fetched(&server, &wrong).await, Err(UpdateError::Mismatch));
    }
    assert_eq!(
        fetched(&server, &wrong_hash).await,
        Err(UpdateError::Mismatch)
    );
}

#[tokio::test]
async fn a_download_over_the_limit_is_not_started() {
    let server = serve(200, vec![0; 2000]).await;
    let big = Asset {
        size: 2000,
        sha256: digest(&[0; 2000]),
        ..asset(&server.uri())
    };
    assert_eq!(fetched(&server, &big).await, Err(UpdateError::Mismatch));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_refused_download_is_a_network_error() {
    let server = serve(404, "").await;
    let wanted = asset(&server.uri());
    assert_eq!(fetched(&server, &wanted).await, Err(UpdateError::Network));
}

#[tokio::test]
async fn real_releases_never_redirect_to_plain_http() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/elsewhere", server.uri()).as_str()),
        )
        .mount(&server)
        .await;
    let production = UpdateConfig {
        api_base: "https://api.github.com".into(),
        ..config(&server.uri())
    };
    let data = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let result = download(
        &production,
        &asset(&server.uri()),
        data.path(),
        &cancel,
        |_| {},
    )
    .await;
    assert_eq!(result, Err(UpdateError::Network));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn cancelling_half_way_removes_the_file() {
    // Sends half of the file and then nothing.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut [0; 4096]).await;
        let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", BODY.len());
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&BODY[..BODY.len() / 2]).await.unwrap();
        std::future::pending::<()>().await;
    });
    let data = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let result = download(&config(&base), &asset(&base), data.path(), &cancel, |_| {
        cancel.cancel()
    })
    .await;
    assert_eq!(result, Err(UpdateError::Cancelled));
    let left = std::fs::read_dir(data.path().join("updates")).unwrap();
    assert_eq!(left.count(), 0);
}
