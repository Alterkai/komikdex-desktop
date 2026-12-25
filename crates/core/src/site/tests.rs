use serde_json::{Value, json};
use wiremock::matchers::{path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

const AJAX: &str = "/wp-admin/admin-ajax.php";

fn info(api: &str, supported: bool) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "data": {
        "plugin": "1.0.0", "name": " Situs Dua ", "supported": supported, "api": api,
    }}))
}

async fn answer(server: &MockServer, at: &str, response: ResponseTemplate) {
    Mock::given(path(at))
        .and(query_param("action", "komikdex"))
        .and(query_param("route", "info"))
        .respond_with(response)
        .mount(server)
        .await;
}

async fn why(address: &str) -> SiteProblem {
    match find(address, Timing::fast()).await {
        Err(Error::Site { problem, .. }) => problem,
        other => panic!("{other:?}"),
    }
}

fn asked(address: &str) -> Vec<String> {
    let page = page(address).unwrap();
    places(&page).iter().map(Url::to_string).collect()
}

#[test]
fn any_address_of_the_site_will_do() {
    let root = "https://situs.com/wp-admin/admin-ajax.php";
    for address in [
        "situs.com",
        "  situs.com/ ",
        "https://situs.com",
        "http://situs.com",
        "HTTPS://Situs.com/?utm=1#atas",
        "situs.com/wp-login.php?redirect_to=x",
        "situs.com/wp-admin/plugins.php",
        "situs.com/wp-admin/admin-ajax.php?action=komikdex&route=info",
    ] {
        assert_eq!(asked(address), [root], "{address}");
    }
    assert_eq!(
        asked("situs.com/manga/judul/"),
        [
            root,
            "https://situs.com/manga/wp-admin/admin-ajax.php",
            "https://situs.com/manga/judul/wp-admin/admin-ajax.php"
        ]
    );
    // The folder is known here, so it comes first.
    assert_eq!(
        asked("situs.com/blog/wp-admin/"),
        ["https://situs.com/blog/wp-admin/admin-ajax.php", root]
    );
    for address in [
        "",
        "situs",
        "situs komik",
        "ftp://situs.com",
        "a@situs.com/x",
    ] {
        assert!(page(address).is_none(), "{address}");
    }
}

#[test]
fn only_www_may_differ_between_the_hosts_of_a_site() {
    let url = |s: &str| Url::parse(s).unwrap();
    let site = url("https://situs.com/a");
    assert!(same_site(&site, &url("https://www.situs.com/b")));
    for other in [
        "https://situs.com.evil.test",
        "https://evil.test/situs.com",
        "https://img.situs.com",
        "https://situs.com:8443",
    ] {
        assert!(!same_site(&site, &url(other)), "{other}");
    }
    assert_eq!(
        label(&url("https://www.situs.com/wp-admin/admin-ajax.php")),
        "situs.com"
    );
    assert_eq!(
        label(&url("https://situs.com/blog/wp-admin/admin-ajax.php")),
        "situs.com/blog"
    );
}

#[tokio::test]
async fn the_plugin_is_found_and_names_the_site() {
    let server = MockServer::start().await;
    let api = format!("{}{AJAX}", server.uri());
    answer(&server, AJAX, info(&api, true)).await;
    let found = find(&format!("{}/manga/x", server.uri()), Timing::fast())
        .await
        .unwrap();
    assert_eq!(
        (found.api.as_str(), found.name.as_str()),
        (api.as_str(), "Situs Dua")
    );
    // Nobody is signed in yet, and nothing else is sent either.
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .all(|r| !r.headers.contains_key("authorization"))
    );
}

#[tokio::test]
async fn a_site_in_a_folder_is_found_too() {
    let server = MockServer::start().await;
    let api = format!("{}/blog{AJAX}", server.uri());
    answer(
        &server,
        AJAX,
        ResponseTemplate::new(400).set_body_string("0"),
    )
    .await;
    answer(&server, &format!("/blog{AJAX}"), info(&api, true)).await;
    let address = format!("{}/blog/", server.uri());
    let found = find(&address, Timing::fast()).await.unwrap();
    assert_eq!(found.api.as_str(), api);
}

#[tokio::test]
async fn an_address_on_another_host_is_not_believed() {
    let (server, other) = (MockServer::start().await, MockServer::start().await);
    let elsewhere = format!("{}{AJAX}", other.uri());
    answer(&other, AJAX, info(&elsewhere, true)).await;
    // What the site says about itself.
    answer(&server, AJAX, info(&elsewhere, true)).await;
    let found = find(&server.uri(), Timing::fast()).await.unwrap();
    assert_eq!(found.api.as_str(), format!("{}{AJAX}", server.uri()));
    assert!(other.received_requests().await.unwrap().is_empty());

    // Where it leads.
    let server = MockServer::start().await;
    let moved = ResponseTemplate::new(301).insert_header("location", elsewhere.as_str());
    answer(&server, AJAX, moved).await;
    assert_eq!(
        why(&server.uri()).await,
        SiteProblem::Elsewhere("127.0.0.1".into())
    );
    assert!(other.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_redirect_within_the_site_is_followed() {
    let server = MockServer::start().await;
    let api = format!("{}/wp{AJAX}", server.uri());
    let moved = format!("{api}?action=komikdex&route=info");
    let moved = ResponseTemplate::new(301).insert_header("location", moved.as_str());
    answer(&server, AJAX, moved).await;
    answer(&server, &format!("/wp{AJAX}"), info(&api, true)).await;
    let found = find(&server.uri(), Timing::fast()).await.unwrap();
    assert_eq!(found.api.as_str(), api);

    let server = MockServer::start().await;
    let again = ResponseTemplate::new(302).insert_header("location", "?action=komikdex&route=info");
    answer(&server, AJAX, again).await;
    assert_eq!(why(&server.uri()).await, SiteProblem::NoPlugin);
}

#[tokio::test]
async fn every_obstacle_has_its_own_words() {
    let html = |status| ResponseTemplate::new(status).set_body_string("<html>");
    for (response, problem) in [
        (
            ResponseTemplate::new(400).set_body_string("0"),
            SiteProblem::NoPlugin,
        ),
        (html(404), SiteProblem::NoPlugin),
        (html(200), SiteProblem::NoPlugin),
        (
            ResponseTemplate::new(200).set_body_json(json!({ "data": Value::Null })),
            SiteProblem::NoPlugin,
        ),
        (html(403), SiteProblem::Refused),
        (html(503), SiteProblem::Broken),
        (info("https://x.test/", false), SiteProblem::Theme),
    ] {
        let server = MockServer::start().await;
        answer(&server, AJAX, response).await;
        assert_eq!(why(&server.uri()).await, problem);
    }
    assert_eq!(why("bukan alamat").await, SiteProblem::BadAddress);
    // Nobody listens there.
    assert_eq!(why("http://127.0.0.1:9").await, SiteProblem::Unreachable);
}
