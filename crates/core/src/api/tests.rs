use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn ok(data: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "status": 200, "message": "Success", "data": data, "timestamp": "now"
    }))
}

fn fail(status: u16, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "status": status, "message": message, "data": null, "timestamp": "now"
    }))
}

fn client(server: &MockServer) -> Api {
    Api::new(&server.uri(), Some(Secret::new("kdxd_secret")))
        .unwrap()
        .with_timing(Timing::fast())
}

#[test]
fn only_https_or_loopback_http_is_allowed() {
    for url in [
        "https://komikdex.net/api",
        "http://localhost:3000",
        "http://127.0.0.1:3000/api",
    ] {
        assert!(Api::new(url, None).is_ok(), "{url}");
    }
    for url in [
        "http://komikdex.net/api",
        "http://localhost.evil.test",
        "ftp://localhost",
        "https://user:pw@komikdex.net",
        "komikdex.net",
    ] {
        assert!(
            matches!(Api::new(url, None), Err(Error::BadApiUrl)),
            "{url}"
        );
    }
}

#[tokio::test]
async fn unwraps_the_envelope_and_sends_the_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/groups/mine"))
        .and(header("authorization", "Bearer kdxd_secret"))
        .respond_with(ok(
            json!([{"id": 3, "slug": "a", "name": "A", "role": null, "x": 1}]),
        ))
        .mount(&server)
        .await;
    let api = Api::new(
        &format!("{}/api/", server.uri()),
        Some(Secret::new("kdxd_secret")),
    )
    .unwrap();
    let groups = api.groups().await.unwrap();
    assert_eq!((groups[0].id, groups[0].name.as_str()), (3, "A"));
}

#[tokio::test]
async fn maps_errors_and_keeps_the_server_message() {
    let server = MockServer::start().await;
    Mock::given(path("/groups/mine"))
        .respond_with(fail(403, "Kamu bukan anggota grup ini"))
        .mount(&server)
        .await;
    Mock::given(path("/desktop/me"))
        .respond_with(fail(401, "Unauthorized"))
        .mount(&server)
        .await;
    let api = client(&server);
    let error = api.groups().await.unwrap_err();
    assert_eq!(error.message(), "Kamu bukan anggota grup ini");
    assert!(matches!(api.me().await, Err(Error::SignedOut)));
}

#[tokio::test]
async fn retries_server_errors_and_rate_limits() {
    let server = MockServer::start().await;
    Mock::given(path("/groups/mine"))
        .respond_with(fail(503, "down"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(path("/groups/mine"))
        .respond_with(fail(429, "slow").insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(path("/groups/mine"))
        .respond_with(ok(json!([])))
        .mount(&server)
        .await;
    assert!(client(&server).groups().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_long_retry_after_is_reported_instead_of_waited_for() {
    let server = MockServer::start().await;
    Mock::given(path("/desktop/login/start"))
        .respond_with(ResponseTemplate::new(429).set_body_json(
            json!({"status": 429, "message": "Terlalu sering.", "retryAfter": 600, "data": null}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let error = client(&server).login_start("pc").await.unwrap_err();
    assert_eq!(
        error.message(),
        "Terlalu sering. Coba lagi dalam 600 detik."
    );
}

#[tokio::test]
async fn finalize_is_never_repeated() {
    let server = MockServer::start().await;
    Mock::given(path("/chapters/finalize"))
        .respond_with(fail(500, "boom"))
        .expect(1)
        .mount(&server)
        .await;
    let request = FinalizeRequest {
        manga_id: "m",
        group_id: 1,
        number: 1.0,
        title: None,
        staging_keys: &[],
        compress_images: true,
        pipeline: "client",
        rules_version: "v",
        draft: false,
        publish_at: None,
    };
    assert!(client(&server).finalize(&request).await.is_err());
}

#[tokio::test]
async fn redirects_to_another_origin_are_not_followed() {
    let other = MockServer::start().await;
    Mock::given(path("/groups/mine"))
        .respond_with(ok(json!([])))
        .expect(0)
        .mount(&other)
        .await;
    let server = MockServer::start().await;
    Mock::given(path("/groups/mine"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/groups/mine", other.uri()).as_str()),
        )
        .mount(&server)
        .await;
    assert!(client(&server).groups().await.is_err());
}

#[tokio::test]
async fn errors_and_debug_output_hide_secrets() {
    let api = Api::new("http://127.0.0.1:1", Some(Secret::new("kdxd_secret")))
        .unwrap()
        .with_timing(Timing::fast());
    let url = Secret::new("http://127.0.0.1:1/bucket/key?X-Amz-Signature=sig");
    let file = tempfile::NamedTempFile::new().unwrap();
    let put = api
        .put_page(&url, file.path(), "image/webp", 0)
        .await
        .unwrap_err();
    let get = api.groups().await.unwrap_err();
    for error in [put, get] {
        let text = format!("{error} {error:?}");
        assert!(!text.contains("sig") && !text.contains("kdxd_"), "{text}");
    }
    assert!(!format!("{api:?}").contains("kdxd_"));
}

#[tokio::test]
async fn presigned_uploads_carry_no_token() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), b"12345").unwrap();
    let url = Secret::new(format!("{}/bucket/a", server.uri()));
    client(&server)
        .put_page(&url, file.path(), "image/webp", 5)
        .await
        .unwrap();
    let request = &server.received_requests().await.unwrap()[0];
    assert!(!request.headers.contains_key("authorization"));
    assert_eq!(request.headers["content-type"], "image/webp");
    assert_eq!(request.headers["content-length"], "5");
    assert_eq!(request.body, b"12345");
}

#[test]
fn an_account_without_a_username_can_sign_in() {
    let answer = r#"{"status":"approved","token":"kdxd_x",
        "user":{"id":1,"username":null,"displayName":null}}"#;
    let poll: LoginPoll = serde_json::from_str(answer).unwrap();
    let LoginPoll::Approved { user, .. } = poll else {
        panic!("not approved");
    };
    assert_eq!(user.label(), "akunmu");
}

fn too_old(extra: Value) -> ResponseTemplate {
    let mut body = json!({
        "status": 426, "message": "Perbarui aplikasinya.", "data": null, "timestamp": "now",
        "code": "APP_OUTDATED"
    });
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    ResponseTemplate::new(426).set_body_json(body)
}

#[tokio::test]
async fn a_refused_version_is_reported_once_and_nothing_more_is_sent() {
    for (extra, wanted) in [
        (json!({"minVersion": "1.2.0"}), Some("1.2.0")),
        (json!({}), None),
        (json!({"minVersion": null}), None),
        // Unexpected shapes must not hide that the version was refused.
        (json!({"minVersion": 2}), None),
    ] {
        let server = MockServer::start().await;
        Mock::given(path("/groups/mine"))
            .respond_with(too_old(extra))
            .expect(2)
            .mount(&server)
            .await;
        let told = Arc::new(AtomicUsize::new(0));
        let count = told.clone();
        let api = client(&server).with_outdated_hook(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        for _ in 0..2 {
            let error = api.groups().await.unwrap_err();
            assert!(
                matches!(&error, Error::Outdated { min_version } if min_version.as_deref() == wanted),
                "{error:?}"
            );
            assert!(!is_transient(&error));
            assert!(error.message().contains("tidak didukung"));
        }
        // Nothing else reaches the server until asked to try again.
        assert!(matches!(api.me().await, Err(Error::Outdated { .. })));
        assert_eq!(told.load(Ordering::SeqCst), 1);
        assert_eq!(api.outdated().unwrap().min_version.as_deref(), wanted);
        api.forget_outdated();
        assert!(api.outdated().is_none());
        assert!(matches!(api.groups().await, Err(Error::Outdated { .. })));
    }
}

#[tokio::test]
async fn a_426_without_the_code_is_an_ordinary_server_error() {
    let server = MockServer::start().await;
    Mock::given(path("/groups/mine"))
        .respond_with(fail(426, "Upgrade Required"))
        .mount(&server)
        .await;
    let api = client(&server);
    let error = api.groups().await.unwrap_err();
    assert!(
        matches!(error, Error::Server { status: 426, .. }),
        "{error:?}"
    );
    assert!(api.outdated().is_none());
}

#[tokio::test]
async fn a_refused_replacement_says_the_version_is_too_old() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(too_old(json!({"minVersion": "1.2.0"})))
        .expect(1)
        .mount(&server)
        .await;
    let api = client(&server);
    for _ in 0..2 {
        let error = api.replace_pages("c1", &[]).await.unwrap_err();
        assert!(matches!(error, Error::Outdated { .. }), "{error:?}");
    }
}

#[tokio::test]
async fn a_wordpress_site_gets_the_route_in_the_query() {
    let server = MockServer::start().await;
    let ajax = "/wp-admin/admin-ajax.php";
    let route = |name: &str| {
        Mock::given(path(ajax))
            .and(query_param("action", "komikdex"))
            .and(query_param("route", name))
            .and(header("x-komikdex-token", "kdxwp_secret"))
    };
    route("chapters/by-manga/12")
        .respond_with(ok(json!([{"number": 1.5, "groupId": 1}])))
        .expect(1)
        .mount(&server)
        .await;
    // The website lists titles for everyone; here that takes the token too.
    route("manga")
        .and(query_param("search", "toko & buku"))
        .respond_with(ok(json!({"data": [
            {"id": "12", "title": "Toko", "alternativeTitles": []}
        ]})))
        .expect(1)
        .mount(&server)
        .await;
    let site = format!("{}{ajax}", server.uri());
    let api = Api::new(&site, Some(Secret::new("kdxwp_secret"))).unwrap();
    assert!(api.is_wordpress());
    assert_eq!(api.chapters("12").await.unwrap()[0].number, 1.5);
    assert_eq!(
        api.search_manga("toko & buku", 5).await.unwrap()[0].id,
        "12"
    );
}

#[tokio::test]
async fn the_website_gets_neither_the_extra_header_nor_the_token_for_public_lists() {
    let server = MockServer::start().await;
    Mock::given(path("/groups/mine"))
        .respond_with(ok(json!([])))
        .mount(&server)
        .await;
    Mock::given(path("/chapters/by-manga/12"))
        .respond_with(ok(json!([])))
        .mount(&server)
        .await;
    let api = client(&server);
    assert!(!api.is_wordpress());
    api.groups().await.unwrap();
    api.chapters("12").await.unwrap();
    let seen = server.received_requests().await.unwrap();
    assert!(
        seen.iter()
            .all(|r| !r.headers.contains_key("x-komikdex-token"))
    );
    assert!(!seen[1].headers.contains_key("authorization"));
}

#[tokio::test]
async fn a_page_from_a_place_that_is_gone_is_missing_not_offline() {
    let server = MockServer::start().await;
    let ajax = "/wp-admin/admin-ajax.php";
    Mock::given(path(ajax))
        .and(query_param("route", "info"))
        .respond_with(ok(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    let api = Api::new(&format!("{}{ajax}", server.uri()), None)
        .unwrap()
        .with_timing(Timing::fast());
    let dir = tempfile::tempdir().unwrap();
    // Nothing listens there, and the name is not that of the site.
    let gone = Secret::new("http://localhost:1/1.jpg");
    let error = api.get_page(&gone, &dir.path().join("1")).await;
    assert!(matches!(error, Err(Error::Storage(404))), "{error:?}");
    // The site itself may come back.
    let away = Secret::new("http://127.0.0.1:1/1.jpg");
    let error = api.get_page(&away, &dir.path().join("1")).await;
    assert!(matches!(error, Err(Error::Network(_))), "{error:?}");
}

#[tokio::test]
async fn a_host_that_is_gone_is_not_asked_four_times_for_every_page() {
    let server = MockServer::start().await;
    // The same server under another name than that of the site.
    let images = format!("http://localhost:{}", server.address().port());
    let ajax = "/wp-admin/admin-ajax.php";
    let api = Api::new(&format!("{}{ajax}", server.uri()), None)
        .unwrap()
        .with_timing(Timing::fast());
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("1");
    let page = Secret::new(format!("{images}/1.webp"));
    let asked = async || server.received_requests().await.unwrap().len();

    // What Cloudflare says about a name that leads nowhere.
    let down = Mock::given(path("/1.webp"))
        .respond_with(ResponseTemplate::new(530))
        .mount_as_scoped(&server)
        .await;
    for requests in [4, 8, 12, 13, 14] {
        let error = api.get_page(&page, &to).await;
        assert!(matches!(error, Err(Error::Storage(404))), "{error:?}");
        assert_eq!(asked().await, requests);
    }
    drop(down);

    // One page that comes makes it a host like any other again.
    let up = Mock::given(path("/1.webp"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"page"))
        .mount_as_scoped(&server)
        .await;
    assert_eq!(api.get_page(&page, &to).await.unwrap(), 4);
    drop(up);
    let before = asked().await;
    Mock::given(path("/1.webp"))
        .respond_with(ResponseTemplate::new(530))
        .mount(&server)
        .await;
    assert!(api.get_page(&page, &to).await.is_err());
    assert_eq!(asked().await, before + 4);
}

#[tokio::test]
async fn signed_out_the_old_search_is_used() {
    let server = MockServer::start().await;
    Mock::given(path("/manga"))
        .respond_with(ok(json!({"data": [{"id": "a", "title": "A"}]})))
        .mount(&server)
        .await;
    let api = Api::new(&server.uri(), None).unwrap();
    assert_eq!(api.search_manga("a", 10).await.unwrap()[0].id, "a");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn signed_in_drafts_are_found_and_an_older_server_still_works() {
    let server = MockServer::start().await;
    Mock::given(path("/desktop/titles"))
        .and(header("authorization", "Bearer kdxd_secret"))
        .and(query_param("search", "a"))
        .respond_with(ok(json!([{"id": "d", "title": "A", "isDraft": true}])))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(path("/desktop/titles"))
        .respond_with(fail(404, "Not Found"))
        .mount(&server)
        .await;
    Mock::given(path("/manga"))
        .respond_with(ok(json!({"data": [{"id": "a", "title": "A"}]})))
        .mount(&server)
        .await;
    let api = client(&server);
    let new = api.search_manga("a", 10).await.unwrap();
    assert!(new[0].is_draft);
    let old = api.search_manga("a", 10).await.unwrap();
    assert_eq!((old[0].id.as_str(), old[0].is_draft), ("a", false));
}

#[tokio::test]
async fn an_older_server_lets_nobody_add_titles() {
    let server = MockServer::start().await;
    Mock::given(path("/desktop/titles/access"))
        .respond_with(fail(404, "Not Found"))
        .mount(&server)
        .await;
    let access = client(&server).title_access().await.unwrap();
    assert!(!access.direct && access.groups.is_empty());
}

#[tokio::test]
async fn titles_and_lookups_are_never_sent_twice() {
    let server = MockServer::start().await;
    Mock::given(path("/desktop/titles"))
        .respond_with(fail(503, "down"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/desktop/titles/metadata"))
        .and(query_param("title", "https://anilist.co/manga/7"))
        .respond_with(fail(429, "Terlalu sering.").insert_header("retry-after", "20"))
        .expect(1)
        .mount(&server)
        .await;
    let api = client(&server);
    let title = NewTitle {
        title: "A".into(),
        ..Default::default()
    };
    assert!(api.create_title(&title).await.is_err());
    let error = api
        .title_metadata("https://anilist.co/manga/7")
        .await
        .unwrap_err();
    assert_eq!(error.message(), "Terlalu sering. Coba lagi dalam 20 detik.");
}

#[test]
fn view_as_may_be_missing_null_or_filled() {
    let me = |extra: Value| {
        let mut body = json!({
            "user": {"id": 1, "username": "a", "displayName": null},
            "device": {"id": 1, "name": "PC"},
        });
        if let Value::Object(extra) = extra {
            body.as_object_mut().unwrap().extend(extra);
        }
        serde_json::from_value::<Me>(body).unwrap().view_as
    };
    assert!(me(json!({})).is_none());
    assert!(me(json!({"viewAs": null})).is_none());
    let filled = me(json!({"viewAs": {"label": "Uploader", "expiresAt": "2027-01-21T00:00:00Z"}}));
    assert_eq!(filled.unwrap().label, "Uploader");
}

#[test]
fn a_group_without_a_role_is_ones_own_unless_it_says_otherwise() {
    let group = |role: &str| -> Group {
        serde_json::from_str(&format!(r#"{{"id":1,"slug":"a","name":"A"{role}}}"#)).unwrap()
    };
    assert!(group("").is_member());
    assert!(group(r#","role":"LEADER""#).is_member());
    assert!(!group(r#","role":null"#).is_member());
}
