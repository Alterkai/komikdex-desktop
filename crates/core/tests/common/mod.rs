//! A stateful stand-in for the backend and its presigned storage.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use serde_json::{Value, json};

/// How the next finalize request behaves; `Normal` once the queue is empty.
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
    reject: Vec<usize>,
    result: Option<Result<(), (String, Vec<usize>)>>,
}

#[derive(Default)]
pub struct World {
    pub rules_version: u32,
    /// (group, number, page keys)
    pub chapters: Vec<(i64, f64, Vec<String>)>,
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
    jobs: Vec<Job>,
    presigned: HashMap<String, u64>,
    next_key: usize,
    pub base: String,
}

impl World {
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
            } else if self
                .chapters
                .iter()
                .any(|c| c.0 == job.group && c.1 == job.number)
            {
                Err(("Chapter dari grup ini sudah ada".to_string(), Vec::new()))
            } else if job.keys.iter().any(|k| !self.objects.contains_key(k)) {
                Err(("File staging hilang".to_string(), Vec::new()))
            } else {
                self.chapters
                    .push((job.group, job.number, job.keys.clone()));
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

fn authorized(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .is_some_and(|v| v == "Bearer kdxd_test")
}

async fn rules(State(world): State<Shared>, headers: HeaderMap) -> Response {
    if !authorized(&headers) {
        return fail(401, "Unauthorized");
    }
    let version = world.lock().unwrap().rules_version;
    let mut rules = json!(komikdex_core::rules::ImageRules::default());
    rules["version"] = json!(format!("v{version}"));
    ok(200, rules)
}

async fn chapters(State(world): State<Shared>) -> Response {
    let list: Vec<Value> = world
        .lock()
        .unwrap()
        .chapters
        .iter()
        .map(|c| json!({"id": "c", "number": c.1, "groupId": c.0, "group": {"id": c.0}}))
        .collect();
    ok(200, json!(list))
}

async fn presign(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    if !authorized(&headers) || world.presigns_before_401 == Some(0) {
        return fail(401, "Unauthorized");
    }
    if let Some(left) = &mut world.presigns_before_401 {
        *left -= 1;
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
            world.presigned.insert(key.clone(), size);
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
    let size = world.presigned.get(&key).copied();
    let length = headers
        .get("content-length")
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    if size != Some(body.len() as u64)
        || length != size
        || headers
            .get("content-type")
            .is_none_or(|v| v != "image/webp")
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
        if !authorized(&headers) {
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
        let job = Job {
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
        if world
            .chapters
            .iter()
            .any(|c| c.0 == job.group && c.1 == job.number)
        {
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

pub async fn serve() -> (Shared, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let world = Shared::default();
    world.lock().unwrap().base = base.clone();
    let app = Router::new()
        .route("/uploads/rules", get(rules))
        .route("/chapters/by-manga/{id}", get(chapters))
        .route("/chapters/presigned-urls", post(presign))
        .route("/chapters/finalize", post(finalize))
        .route("/chapters/finalize-jobs/{id}", get(job))
        .route("/storage/{*key}", put(store))
        .with_state(world.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (world, base)
}
