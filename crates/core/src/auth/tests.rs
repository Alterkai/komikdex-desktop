use super::*;
use crate::api::Timing;
use crate::error::Error;
use serde_json::{Value, json};
use std::sync::Mutex;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn ok(data: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"status": 200, "data": data}))
}

async fn server(verify_url: Option<&str>) -> MockServer {
    let server = MockServer::start().await;
    let verify_url = verify_url.map_or_else(
        || format!("{}/desktop?code=BCDF-GHJK", server.uri()),
        str::to_string,
    );
    Mock::given(path("/desktop/login/start"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "status": 201,
            "data": {"deviceCode": "secret-device", "userCode": "BCDF-GHJK",
                     "verifyUrl": verify_url, "expiresIn": 600, "interval": 3}
        })))
        .mount(&server)
        .await;
    server
}

async fn poll(server: &MockServer, response: ResponseTemplate, times: Option<u64>) {
    let mock = Mock::given(path("/desktop/login/poll")).respond_with(response);
    match times {
        Some(n) => mock.up_to_n_times(n).mount(server).await,
        None => mock.mount(server).await,
    }
}

fn api(server: &MockServer) -> Api {
    Api::new(&server.uri(), None)
        .unwrap()
        .with_timing(Timing::fast())
}

struct Outcome {
    result: Result<User>,
    opened: Vec<String>,
    codes: Vec<String>,
    stored: Option<Secret>,
}

async fn run(api: &Api, cancel: &CancellationToken) -> Outcome {
    let dir = tempfile::tempdir().unwrap();
    let store = FileTokenStore::new(dir.path().join("token"));
    let opened = Mutex::new(Vec::new());
    let codes = Mutex::new(Vec::new());
    let result = login(
        api,
        "My PC",
        &store,
        &|url| opened.lock().unwrap().push(url.to_string()),
        &|prompt| codes.lock().unwrap().push(prompt.user_code.clone()),
        cancel,
    )
    .await;
    Outcome {
        result,
        opened: opened.into_inner().unwrap(),
        codes: codes.into_inner().unwrap(),
        stored: store.load().unwrap(),
    }
}

#[tokio::test]
async fn polls_through_blips_until_approved_then_stores_the_token() {
    let server = server(None).await;
    poll(&server, ok(json!({"status": "pending"})), Some(1)).await;
    poll(&server, ResponseTemplate::new(502), Some(2)).await;
    poll(
        &server,
        ok(json!({"status": "approved", "token": "kdxd_new",
                  "user": {"id": 7, "username": "budi", "displayName": null}})),
        None,
    )
    .await;
    let api = api(&server);
    let out = run(&api, &CancellationToken::new()).await;
    assert_eq!(out.result.unwrap().username, "budi");
    assert_eq!(out.stored, Some(Secret::new("kdxd_new")));
    assert_eq!(out.codes, ["BCDF-GHJK"]);
    assert_eq!(out.opened.len(), 1);
    assert!(api.has_token());
}

#[tokio::test]
async fn denied_and_expired_end_the_wait() {
    for (status, check) in [
        ("denied", Error::LoginDenied),
        ("expired", Error::LoginExpired),
    ] {
        let server = server(None).await;
        poll(&server, ok(json!({ "status": status })), None).await;
        let out = run(&api(&server), &CancellationToken::new()).await;
        assert_eq!(out.result.unwrap_err().to_string(), check.to_string());
        assert_eq!(out.stored, None);
    }
}

#[tokio::test]
async fn cancel_ends_the_wait() {
    let server = server(None).await;
    poll(&server, ok(json!({"status": "pending"})), None).await;
    let cancel = CancellationToken::new();
    let later = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        later.cancel();
    });
    let out = run(&api(&server), &cancel).await;
    assert!(matches!(out.result, Err(Error::Cancelled)));
}

#[tokio::test]
async fn never_opens_an_unexpected_address() {
    let server = server(Some("https://evil.test/desktop")).await;
    let out = run(&api(&server), &CancellationToken::new()).await;
    assert!(matches!(out.result, Err(Error::UnsafeVerifyUrl)));
    assert!(out.opened.is_empty() && out.codes.is_empty());
}

#[test]
fn verify_url_rules() {
    let base = Url::parse("https://komikdex.net/api").unwrap();
    assert!(check_verify_url(&base, "https://komikdex.net/desktop?code=X").is_ok());
    for bad in [
        "http://komikdex.net/desktop",
        "https://komikdex.net.evil.test/desktop",
        "https://komikdex.net@evil.test/",
        "https://user@komikdex.net/",
        "file:///C:/Windows/System32/cmd.exe",
        "javascript:alert(1)",
        "cmd.exe",
        "",
    ] {
        assert!(check_verify_url(&base, bad).is_err(), "{bad}");
    }
    let local = Url::parse("http://localhost:3000").unwrap();
    assert!(check_verify_url(&local, "http://localhost:5173/desktop").is_ok());
    assert!(check_verify_url(&local, "http://127.0.0.1:5173/desktop").is_err());
}

#[test]
fn file_store_is_private_and_deletable() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileTokenStore::new(dir.path().join("sub/token"));
    assert_eq!(store.load().unwrap(), None);
    store.save(&Secret::new("kdxd_a")).unwrap();
    store.save(&Secret::new("kdxd_b")).unwrap();
    assert_eq!(store.load().unwrap(), Some(Secret::new("kdxd_b")));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(dir.path().join("sub/token")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }
    store.delete().unwrap();
    store.delete().unwrap();
    assert_eq!(store.load().unwrap(), None);
}
