//! A stateful stand-in for the backend and its presigned storage.

pub mod library;
#[allow(unused_imports)] // Each test binary uses some of these.
pub use library::{LibraryWorld, RemoteChapter};

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post, put};
use komikdex_core::schedule;
use serde_json::{Value, json};
use tower::ServiceExt;

/// How the next finalize request behaves; `Normal` once the queue is empty.
#[allow(dead_code)] // Each test binary uses some of these.
pub enum Finalize {
    Normal,
    /// Fails without creating anything.
    Fail,
    /// Creates and publishes the chapter, then loses the answer.
    PublishThenFail,
    /// Creates a job that only runs later, then loses the answer.
    QueueThenFail,
    /// Publishes, then answers too late.
    PublishThenHang,
    /// The server's rules change just before this request.
    ChangeRules,
    /// The job fails validating these page positions.
    Reject(Vec<usize>),
}

#[derive(Clone)]
struct Job {
    number: f64,
    group: i64,
    keys: Vec<String>,
    /// "draft" or a time; `None` publishes at once.
    publish: Option<String>,
    reject: Vec<usize>,
    result: Option<Result<(), (String, Vec<usize>)>>,
}

#[derive(Default)]
pub struct World {
    pub rules_version: u32,
    /// `webpQuality`, when not the usual one.
    pub quality: Option<f64>,
    /// The only token it knows.
    pub token: String,
    /// Requests that came with the token of somewhere else.
    pub strange_tokens: usize,
    /// Answers as our WordPress plugin does; its theme may be another one.
    pub wordpress: bool,
    pub unsupported: bool,
    /// (group, number, page keys)
    pub chapters: Vec<(i64, f64, Vec<String>)>,
    /// Drafts and scheduled chapters, which the website does not list: also
    /// "draft" or the time.
    pub unpublished: Vec<(i64, f64, Vec<String>, String)>,
    pub objects: HashMap<String, Vec<u8>>,
    pub put_count: usize,
    pub presign_sizes: Vec<usize>,
    pub finalize_count: usize,
    pub finalize_plan: VecDeque<Finalize>,
    /// Status for the n-th PUT (from 1).
    pub put_failures: HashMap<usize, u16>,
    pub put_delay: Duration,
    /// Presign calls answered before the token stops working.
    pub presigns_before_401: Option<usize>,
    /// Every rules fetch after a finalize rejection sees a newer version.
    pub rules_always_change: bool,
    pub job_stays_pending: bool,
    pub token_leaked: bool,
    /// (id, title, alternative titles as the server would send them)
    pub manga: Vec<(String, String, Value)>,
    pub groups: Vec<(i64, String)>,
    /// Of `groups`, those listed only because the account is staff. While there
    /// are none, no role is sent at all, as by an old server.
    pub not_member: Vec<i64>,
    pub searches: Vec<String>,
    /// Every request fails as behind a broken gateway.
    pub offline: bool,
    /// The token stops working until someone signs in again.
    pub revoked: bool,
    /// The person approved the sign-in in the browser.
    pub approved: bool,
    pub device_name: String,
    pub logouts: usize,
    /// This version is too old: everything but storage and signing out answers 426.
    pub outdated: bool,
    /// Turns `outdated` on at the n-th request (from 1) whose path starts so.
    pub outdated_from: Option<(&'static str, usize)>,
    /// `minVersion` of a 426 answer.
    pub min_version: Option<&'static str>,
    /// `viewAs` of the account; `None` leaves the field out.
    pub view_as: Option<Value>,
    /// Refuses every new chapter with this.
    pub forbid_presign: Option<&'static str>,
    /// A server from before titles could be added.
    pub old_server: bool,
    /// Whether the account is staff, and else the groups it leads.
    pub direct: bool,
    pub leads: Vec<(i64, String)>,
    /// (id, title) of titles that staff did not review yet.
    pub unreviewed: Vec<(String, String)>,
    /// What AniList answers; `anilist_down` overrides it.
    pub anilist: Vec<Value>,
    pub anilist_down: bool,
    /// Refuses a new title with this.
    pub refuse_title: Option<(u16, &'static str)>,
    /// Makes the title, then loses the answer.
    pub lose_title: bool,
    /// The body of every request to add a title.
    pub added_titles: Vec<Value>,
    /// Paths of the API requests, in order.
    pub requests: Vec<String>,
    jobs: Vec<Job>,
    /// The library routes; see `library.rs`.
    pub library: LibraryWorld,
    /// `compressImages` of every finalize request.
    pub finalize_compressed: Vec<bool>,
    /// What every finalize request asked for: "draft", a time or nothing.
    pub finalize_publish: Vec<Option<String>>,
    presigned: HashMap<String, (u64, String)>,
    next_key: usize,
    pub base: String,
}

impl World {
    /// Counts what is not published yet too, as the real check does.
    fn has(&self, group: i64, number: f64) -> bool {
        let published = self.chapters.iter().map(|c| (c.0, c.1));
        let others = self.unpublished.iter().map(|c| (c.0, c.1));
        published.chain(others).any(|c| c == (group, number))
    }

    /// Forgets the finalize jobs, as the server does after a while.
    #[allow(dead_code)]
    pub fn forget_jobs(&mut self) {
        self.run_jobs();
        self.jobs.clear();
    }

    /// Runs queued jobs in order, like the server's job runner.
    fn run_jobs(&mut self) {
        for i in 0..self.jobs.len() {
            let job = self.jobs[i].clone();
            if job.result.is_some() {
                continue;
            }
            let result = if !job.reject.is_empty() {
                Err((
                    "halaman tidak memenuhi aturan".to_string(),
                    job.reject.clone(),
                ))
            } else if self.has(job.group, job.number) {
                Err(("Chapter dari grup ini sudah ada".to_string(), Vec::new()))
            } else if job.keys.iter().any(|k| !self.objects.contains_key(k)) {
                Err(("File staging hilang".to_string(), Vec::new()))
            } else {
                let (group, number, keys) = (job.group, job.number, job.keys.clone());
                match job.publish.clone() {
                    None => self.chapters.push((group, number, keys)),
                    Some(when) => self.unpublished.push((group, number, keys, when)),
                }
                Ok(())
            };
            // The real handler deletes staged files either way; keep the published
            // ones readable for assertions.
            if result.is_err() && !job.reject.is_empty() {
                for key in &job.keys {
                    self.objects.remove(key);
                }
            }
            self.jobs[i].result = Some(result);
        }
    }
}

pub type Shared = Arc<Mutex<World>>;

fn ok(status: u16, data: Value) -> Response {
    let body = json!({"status": status, "message": "Success", "data": data, "timestamp": ""});
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

fn fail(status: u16, message: &str) -> Response {
    let body = json!({"status": status, "message": message, "data": null, "timestamp": ""});
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

fn authorized(world: &World, headers: &HeaderMap) -> bool {
    !world.revoked
        && headers
            .get("authorization")
            .is_some_and(|v| *v == format!("Bearer {}", world.token))
}

async fn rules(State(world): State<Shared>, headers: HeaderMap) -> Response {
    let world = world.lock().unwrap();
    if !authorized(&world, &headers) {
        return fail(401, "Unauthorized");
    }
    let version = world.rules_version;
    let mut rules = json!(komikdex_core::rules::ImageRules::default());
    rules["version"] = json!(format!("v{version}"));
    if let Some(quality) = world.quality {
        rules["webpQuality"] = json!(quality);
    }
    ok(200, rules)
}

async fn chapters(
    State(world): State<Shared>,
    Path(manga): Path<String>,
    headers: HeaderMap,
) -> Response {
    let world = world.lock().unwrap();
    if world.wordpress && !authorized(&world, &headers) {
        return fail(401, "Unauthorized");
    }
    let uploaded = world.chapters.iter().map(|c| (c.0, c.1));
    let listed = world
        .library
        .chapters
        .iter()
        .filter(|c| c.manga == manga)
        .map(|c| (c.group, c.number));
    let list: Vec<Value> = uploaded
        .chain(listed)
        .map(|(group, number)| {
            json!({"id": "c", "number": number, "groupId": group, "group": {"id": group}})
        })
        .collect();
    ok(200, json!(list))
}

async fn presign(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    if !authorized(&world, &headers) || world.presigns_before_401 == Some(0) {
        return fail(401, "Unauthorized");
    }
    if let Some(left) = &mut world.presigns_before_401 {
        *left -= 1;
    }
    if let Some(message) = world.forbid_presign {
        return fail(403, message);
    }
    if body["rulesVersion"] != json!(format!("v{}", world.rules_version)) {
        return fail(409, "Aturan upload sudah berubah; muat ulang aturan");
    }
    let files = body["files"].as_array().unwrap();
    assert!(files.len() <= 50);
    world.presign_sizes.push(files.len());
    let urls: Vec<Value> = files
        .iter()
        .map(|file| {
            world.next_key += 1;
            let key = format!("staging/chapters/m1/{}.webp", world.next_key);
            let size = file["size"].as_u64().unwrap();
            let kind = file["contentType"].as_str().unwrap().to_string();
            world.presigned.insert(key.clone(), (size, kind));
            let url = format!("{}/storage/{key}?X-Amz-Signature=s", world.base);
            json!({"key": key, "url": url, "publicUrl": url})
        })
        .collect();
    ok(201, json!(urls))
}

async fn store(
    State(world): State<Shared>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let delay = world.lock().unwrap().put_delay;
    tokio::time::sleep(delay).await;
    let mut world = world.lock().unwrap();
    world.put_count += 1;
    world.token_leaked |= headers.contains_key("authorization");
    if let Some(status) = world.put_failures.get(&world.put_count) {
        return StatusCode::from_u16(*status).unwrap();
    }
    let Some((size, kind)) = world.presigned.get(&key).cloned() else {
        return StatusCode::BAD_REQUEST;
    };
    let length = headers
        .get("content-length")
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    if size != body.len() as u64
        || length != Some(size)
        || headers
            .get("content-type")
            .is_none_or(|v| v != kind.as_str())
    {
        return StatusCode::BAD_REQUEST;
    }
    world.objects.insert(key, body.to_vec());
    StatusCode::OK
}

async fn finalize(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let hang;
    let response = {
        let mut world = world.lock().unwrap();
        if !authorized(&world, &headers) {
            return fail(401, "Unauthorized");
        }
        world.finalize_count += 1;
        let step = world.finalize_plan.pop_front().unwrap_or(Finalize::Normal);
        hang = matches!(step, Finalize::PublishThenHang);
        if matches!(step, Finalize::Fail) {
            return fail(500, "boom");
        }
        if matches!(step, Finalize::ChangeRules) || world.rules_always_change {
            world.rules_version += 1;
        }
        if body["rulesVersion"] != json!(format!("v{}", world.rules_version)) {
            return fail(409, "Aturan upload sudah berubah; muat ulang aturan");
        }
        world
            .finalize_compressed
            .push(body["compressImages"].as_bool().unwrap());
        let publish = match (body.get("draft"), body.get("publishAt")) {
            (Some(_), Some(_)) => return fail(400, "Pilih draf atau jadwal"),
            (Some(draft), None) => {
                assert_eq!(draft, true);
                Some("draft".to_string())
            }
            (None, Some(at)) => {
                let at = at.as_str().unwrap().to_string();
                let now = schedule::now();
                // Written alike, so they compare like the times themselves.
                if at < schedule::iso(now + 5 * 60) || at > schedule::iso(now + 90 * 86_400) {
                    return fail(
                        400,
                        "Waktu terbit harus 5 menit sampai 90 hari dari sekarang",
                    );
                }
                Some(at)
            }
            (None, None) => None,
        };
        world.finalize_publish.push(publish.clone());
        let job = Job {
            publish,
            number: body["number"].as_f64().unwrap(),
            group: body["groupId"].as_i64().unwrap(),
            keys: serde_json::from_value(body["stagingKeys"].clone()).unwrap(),
            reject: match &step {
                Finalize::Reject(pages) => pages.clone(),
                _ => Vec::new(),
            },
            result: None,
        };
        assert_eq!(
            job.keys.iter().collect::<HashSet<_>>().len(),
            job.keys.len()
        );
        if world.has(job.group, job.number) {
            return fail(409, "Chapter dari grup ini sudah ada");
        }
        world.jobs.push(job);
        let id = format!("job-{}", world.jobs.len() - 1);
        match step {
            Finalize::PublishThenFail => {
                world.run_jobs();
                fail(500, "lost")
            }
            Finalize::QueueThenFail => fail(502, "lost"),
            Finalize::PublishThenHang => {
                world.run_jobs();
                ok(200, json!({ "jobId": id }))
            }
            _ => ok(200, json!({ "jobId": id })),
        }
    };
    if hang {
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
    response
}

async fn job(State(world): State<Shared>, Path(id): Path<String>) -> Response {
    let mut world = world.lock().unwrap();
    if !world.job_stays_pending {
        world.run_jobs();
    }
    let index: usize = id.trim_start_matches("job-").parse().unwrap();
    let Some(job) = world.jobs.get(index) else {
        return fail(404, "not found");
    };
    let data = match &job.result {
        None => json!({"status": "PROCESSING"}),
        Some(Ok(())) => json!({"status": "DONE", "error": null}),
        Some(Err((error, pages))) => json!({
            "status": "FAILED", "error": error,
            "validationErrors": pages.iter()
                .map(|i| json!({"index": i, "key": "k", "code": "X", "message": "rusak"}))
                .collect::<Vec<_>>(),
        }),
    };
    ok(200, data)
}

async fn search(
    State(world): State<Shared>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let mut world = world.lock().unwrap();
    if world.wordpress && !authorized(&world, &headers) {
        return fail(401, "Unauthorized");
    }
    let text = query["search"].to_lowercase();
    world.searches.push(query["search"].clone());
    // Loose, like the real search: any word is enough.
    let found: Vec<Value> = world
        .manga
        .iter()
        .filter(|(_, title, alternative)| {
            let haystack = format!("{title} {alternative}").to_lowercase();
            text.split_whitespace().any(|word| haystack.contains(word))
        })
        .map(|(id, title, alternative)| {
            json!({"id": id, "title": title, "alternativeTitles": alternative})
        })
        .collect();
    ok(200, json!({ "data": found }))
}

/// The search of the desktop routes, which has the unreviewed titles too.
async fn titles(
    State(world): State<Shared>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let mut world = world.lock().unwrap();
    if world.old_server {
        return fail(404, "Not Found");
    }
    if !authorized(&world, &headers) {
        return fail(401, "Unauthorized");
    }
    let text = query["search"].to_lowercase();
    world.searches.push(query["search"].clone());
    let published = world.manga.iter().map(|m| (&m.0, &m.1, m.2.clone(), false));
    let waiting = world.unreviewed.iter();
    let waiting = waiting.map(|m| (&m.0, &m.1, Value::Null, true));
    let found: Vec<Value> = published
        .chain(waiting)
        .filter(|(_, title, alternative, _)| {
            let haystack = format!("{title} {alternative}").to_lowercase();
            text.split_whitespace().any(|word| haystack.contains(word))
        })
        .map(|(id, title, alternative, draft)| {
            json!({"id": id, "title": title, "alternativeTitles": alternative, "isDraft": draft})
        })
        .collect();
    ok(200, json!(found))
}

async fn title_access(State(world): State<Shared>, headers: HeaderMap) -> Response {
    let world = world.lock().unwrap();
    if world.old_server {
        return fail(404, "Not Found");
    }
    if !authorized(&world, &headers) {
        return fail(401, "Unauthorized");
    }
    let groups: Vec<Value> = world
        .leads
        .iter()
        .map(|(id, name)| json!({"id": id, "name": name}))
        .collect();
    ok(200, json!({"direct": world.direct, "groups": groups}))
}

async fn title_metadata(State(world): State<Shared>, headers: HeaderMap) -> Response {
    let world = world.lock().unwrap();
    if !authorized(&world, &headers) {
        return fail(401, "Unauthorized");
    }
    if world.anilist_down {
        return fail(502, "AniList sedang tidak bisa dihubungi.");
    }
    ok(200, json!(world.anilist))
}

async fn add_title(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    if !authorized(&world, &headers) {
        return fail(401, "Unauthorized");
    }
    world.added_titles.push(body.clone());
    if let Some((status, message)) = world.refuse_title {
        return fail(status, message);
    }
    let title = body["title"].as_str().unwrap().to_string();
    let id = format!("new-{}", world.added_titles.len());
    let draft = !world.direct;
    match draft {
        true => world.unreviewed.push((id.clone(), title.clone())),
        false => world.manga.push((id.clone(), title.clone(), Value::Null)),
    }
    if world.lose_title {
        return fail(502, "lost");
    }
    ok(
        201,
        json!({"id": id, "title": title, "alternativeTitles": [], "isDraft": draft, "hasCover": false}),
    )
}

async fn my_groups(State(world): State<Shared>, headers: HeaderMap) -> Response {
    let world = world.lock().unwrap();
    if !authorized(&world, &headers) {
        return fail(401, "Unauthorized");
    }
    let groups: Vec<Value> = world
        .groups
        .iter()
        .map(|(id, name)| {
            let mut group = json!({"id": id, "slug": "g", "name": name});
            if !world.not_member.is_empty() {
                let member = !world.not_member.contains(id);
                group["role"] = json!(member.then_some("MEMBER"));
            }
            group
        })
        .collect();
    ok(200, json!(groups))
}

fn user() -> Value {
    json!({"id": 1, "username": "budi", "displayName": "Budi"})
}

async fn me(State(world): State<Shared>, headers: HeaderMap) -> Response {
    let world = world.lock().unwrap();
    if !authorized(&world, &headers) {
        return fail(401, "Unauthorized");
    }
    let mut me = json!({"user": user(), "device": {"id": 1, "name": "PC"}});
    if let Some(view_as) = &world.view_as {
        me["viewAs"] = view_as.clone();
    }
    ok(200, me)
}

async fn logout(State(world): State<Shared>) -> Response {
    world.lock().unwrap().logouts += 1;
    ok(200, json!({}))
}

async fn login_start(State(world): State<Shared>, axum::Json(body): axum::Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    world.device_name = body["deviceName"].as_str().unwrap().to_string();
    ok(
        201,
        json!({
            "deviceCode": "device", "userCode": "ABCD-1234",
            "verifyUrl": format!("{}/verify", world.base),
            "expiresIn": 600, "interval": 1,
        }),
    )
}

async fn login_poll(State(world): State<Shared>) -> Response {
    let mut world = world.lock().unwrap();
    if !world.approved {
        return ok(200, json!({"status": "pending"}));
    }
    world.revoked = false;
    ok(
        200,
        json!({"status": "approved", "token": world.token, "user": user()}),
    )
}

async fn outage(State(world): State<Shared>, request: Request, next: Next) -> Response {
    if world.lock().unwrap().offline {
        return fail(503, "maintenance");
    }
    next.run(request).await
}

async fn version_gate(State(world): State<Shared>, request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    if let Some(token) = request.headers().get("authorization") {
        let mut world = world.lock().unwrap();
        world.strange_tokens += usize::from(*token != format!("Bearer {}", world.token));
    }
    if !path.starts_with("/storage/") && path != "/desktop/logout" {
        let mut world = world.lock().unwrap();
        world.requests.push(path.clone());
        if let Some((start, nth)) = world.outdated_from
            && path.starts_with(start)
            && world
                .requests
                .iter()
                .filter(|p| p.starts_with(start))
                .count()
                == nth
        {
            world.outdated = true;
            world.outdated_from = None;
        }
        if world.outdated {
            let mut body = json!({
                "status": 426, "message": "Aplikasi perlu diperbarui.",
                "data": null, "timestamp": "", "code": "APP_OUTDATED",
            });
            if let Some(version) = world.min_version {
                body["minVersion"] = json!(version);
            }
            return (StatusCode::UPGRADE_REQUIRED, axum::Json(body)).into_response();
        }
    }
    next.run(request).await
}

async fn info(State(world): State<Shared>) -> Response {
    let world = world.lock().unwrap();
    if !world.wordpress {
        return (StatusCode::BAD_REQUEST, "0").into_response();
    }
    ok(
        200,
        json!({
            "plugin": "1.0.0", "name": world.groups[0].1, "supported": !world.unsupported,
            "api": format!("{}/wp-admin/admin-ajax.php", world.base),
        }),
    )
}

/// The route is in the query there.
async fn through_wordpress(app: Router, mut request: Request) -> Response {
    let query: Query<HashMap<String, String>> = Query::try_from_uri(request.uri()).unwrap();
    assert_eq!(query["action"], "komikdex");
    let rest = request.uri().query().unwrap_or_default();
    let uri = format!("/{}?{rest}", query["route"]);
    *request.uri_mut() = uri.parse().unwrap();
    app.oneshot(request).await.unwrap()
}

/// A WordPress site with the plugin and its own account; its address.
#[allow(dead_code)]
pub async fn serve_wordpress() -> (Shared, String) {
    let (world, base) = serve().await;
    {
        let mut world = world.lock().unwrap();
        world.wordpress = true;
        world.token = "kdxd_situs".into();
        world.groups = vec![(1, "Situs Dua".into())];
        world.manga = vec![("77".into(), "Judul Manga".into(), Value::Null)];
    }
    (world, base)
}

pub async fn serve() -> (Shared, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let world = Shared::default();
    {
        let mut world = world.lock().unwrap();
        world.base = base.clone();
        world.token = "kdxd_test".into();
        world.min_version = Some("1.2.0");
        world.manga = vec![("m1".into(), "Judul Manga".into(), Value::Null)];
        world.groups = vec![(5, "Grup Lima".into())];
        world.leads = world.groups.clone();
    }
    let app = Router::new()
        .route("/uploads/rules", get(rules))
        .route("/chapters/by-manga/{id}", get(chapters))
        .route("/chapters/presigned-urls", post(presign))
        .route("/chapters/finalize", post(finalize))
        .route("/chapters/finalize-jobs/{id}", get(job))
        .route(
            "/storage/{*key}",
            put(store).post(store).get(library::download),
        )
        .route("/info", get(info))
        .route("/manga", get(search))
        .route("/desktop/titles", get(titles).post(add_title))
        .route("/desktop/titles/access", get(title_access))
        .route("/desktop/titles/metadata", get(title_metadata))
        .route("/groups/mine", get(my_groups))
        .route("/desktop/me", get(me))
        .route("/desktop/logout", post(logout))
        .route("/desktop/login/start", post(login_start))
        .route("/desktop/login/poll", post(login_poll))
        .merge(library::routes())
        .layer(middleware::from_fn_with_state(world.clone(), version_gate))
        .layer(middleware::from_fn_with_state(world.clone(), outage))
        .with_state(world.clone());
    let inner = app.clone();
    let app = app.route(
        "/wp-admin/admin-ajax.php",
        any(move |request| through_wordpress(inner, request)),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (world, base)
}
