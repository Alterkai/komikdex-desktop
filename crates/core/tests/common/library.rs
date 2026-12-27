//! The library routes of the stand-in server.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use super::{Shared, World, authorized, fail, ok};

#[derive(Debug, Clone)]
pub struct RemoteChapter {
    pub id: String,
    pub manga: String,
    pub number: f64,
    pub group: i64,
    /// In reading order; the files are in `World::objects`.
    pub pages: Vec<String>,
}

impl RemoteChapter {
    pub fn version(&self) -> String {
        let mut hasher = DefaultHasher::new();
        self.pages.hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }
}

/// The record of who holds what; only this computer reports to it here.
#[derive(Default)]
pub struct NetworkWorld {
    /// Chapter id to version, of this computer.
    pub reported: BTreeMap<String, String>,
    /// Bodies of every report.
    pub posts: Vec<Value>,
    pub deletes: usize,
    /// (manga id, copies) as answered.
    pub copies: Vec<(String, usize)>,
    /// Reports that go through before every further one fails.
    pub fails_after: Option<usize>,
    /// Reports that failed so.
    pub failed: usize,
    /// (chapter, images) an admin wants; `None` is a website without requests.
    pub wanted: Option<Vec<(String, usize)>>,
    /// What each look for them said this computer allows.
    pub looks: Vec<String>,
    /// (chapter, reason) of every refusal.
    pub refusals: Vec<(String, String)>,
}

/// Putting back files that are gone: missing are the pages whose entry has no object.
#[derive(Default)]
pub struct RepairWorld {
    /// Bodies of every repair.
    pub posts: Vec<Value>,
    /// Positions every repair is refused for.
    pub reject: Vec<usize>,
    /// The next repair finds that the chapter changed.
    pub changed: bool,
    /// Answers for a check are this slow.
    pub delay: Duration,
}

#[derive(Default)]
pub struct LibraryWorld {
    /// `None` is a website without these routes.
    pub repair: Option<RepairWorld>,
    /// `None` is a website without the backup network.
    pub network: Option<NetworkWorld>,
    pub chapters: Vec<RemoteChapter>,
    pub can_optimize: bool,
    /// The website has none of these routes yet.
    pub unsupported: bool,
    /// Every page request, by entry.
    pub downloads: Vec<String>,
    pub download_delay: Duration,
    /// Entries without an address.
    pub no_url: HashSet<String>,
    /// Entries answered with this many bytes missing, once.
    pub cut_short: HashSet<String>,
    /// Entries whose address has expired, once.
    pub expired: HashSet<String>,
    /// This many replacements find that a page changed meanwhile.
    pub conflicts: usize,
    /// Page positions the next replacement is refused for.
    pub reject: Vec<usize>,
    /// The next replacement is applied but the answer is lost.
    pub lose_answer: bool,
    /// Sizes of every accepted replacement request.
    pub batches: Vec<usize>,
    pub restores: Vec<String>,
    /// (chapter, new entries, old entry)
    replaced: Vec<(String, Vec<String>, String)>,
    uploads: HashMap<String, u64>,
}

#[allow(dead_code)] // Each test binary uses some of these.
impl World {
    pub fn add_chapter(&mut self, id: &str, number: f64, pages: Vec<(&str, Vec<u8>)>) {
        let entries = pages
            .into_iter()
            .map(|(name, data)| {
                let entry = format!("uploads/{id}/{name}");
                self.objects.insert(entry.clone(), data);
                entry
            })
            .collect();
        self.library.chapters.push(RemoteChapter {
            id: id.into(),
            manga: "m1".into(),
            number,
            group: 5,
            pages: entries,
        });
    }

    pub fn page_bytes(&self, chapter: &str) -> Vec<Vec<u8>> {
        let chapter = self.library.chapters.iter().find(|c| c.id == chapter);
        let pages = &chapter.unwrap().pages;
        pages.iter().map(|e| self.objects[e].clone()).collect()
    }
}

fn check(world: &World, headers: &HeaderMap) -> Option<Response> {
    if !authorized(world, headers) {
        return Some(fail(401, "Unauthorized"));
    }
    world.library.unsupported.then(|| fail(404, "Not found"))
}

fn is_heavy(entry: &str) -> bool {
    [".jpg", ".jpeg", ".png"]
        .iter()
        .any(|end| entry.ends_with(end))
}

async fn library(State(world): State<Shared>, headers: HeaderMap) -> Response {
    let world = world.lock().unwrap();
    if let Some(refused) = check(&world, &headers) {
        return refused;
    }
    let mangas: Vec<Value> = world
        .manga
        .iter()
        .filter(|(id, ..)| world.library.chapters.iter().any(|c| &c.manga == id))
        .map(|(id, title, _)| json!({"id": id, "title": title}))
        .collect();
    let groups: Vec<Value> = world
        .groups
        .iter()
        .map(|(id, name)| json!({"id": id, "name": name}))
        .collect();
    let chapters: Vec<Value> = world
        .library
        .chapters
        .iter()
        .map(|c| {
            json!({
                "id": c.id, "mangaId": c.manga, "number": c.number,
                "title": format!("Ch. {}", c.number), "groupId": c.group,
                "pages": c.pages.len(),
                "heavyPages": c.pages.iter().filter(|p| is_heavy(p)).count(),
                "version": c.version(),
            })
        })
        .collect();
    ok(
        200,
        json!({
            "canOptimize": world.library.can_optimize,
            "mangas": mangas, "groups": groups, "chapters": chapters,
        }),
    )
}

async fn chapter(
    State(world): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let world = world.lock().unwrap();
    if let Some(refused) = check(&world, &headers) {
        return refused;
    }
    let Some(c) = world.library.chapters.iter().find(|c| c.id == id) else {
        return fail(404, "Chapter tidak ada");
    };
    let pages: Vec<Value> = c
        .pages
        .iter()
        .map(|entry| {
            let url = (!world.library.no_url.contains(entry))
                .then(|| format!("{}/storage/{entry}?X-Amz-Signature=s", world.base));
            json!({"entry": entry, "url": url})
        })
        .collect();
    ok(
        200,
        json!({
            "id": c.id, "mangaId": c.manga, "number": c.number,
            "title": format!("Ch. {}", c.number), "groupId": c.group,
            "version": c.version(), "pages": pages,
        }),
    )
}

pub async fn download(
    State(world): State<Shared>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    let delay = world.lock().unwrap().library.download_delay;
    tokio::time::sleep(delay).await;
    let mut world = world.lock().unwrap();
    world.token_leaked |= headers.contains_key("authorization");
    world.library.downloads.push(key.clone());
    if world.library.expired.remove(&key) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(data) = world.objects.get(&key).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if world.library.cut_short.remove(&key) {
        // Announces the whole file, then breaks off.
        let half = data[..data.len() / 2].to_vec();
        let chunks = [
            Ok::<_, std::io::Error>(half),
            Err(std::io::Error::other("cut")),
        ];
        return Response::builder()
            .header("content-length", data.len())
            .body(Body::from_stream(futures_util::stream::iter(chunks)))
            .unwrap();
    }
    data.into_response()
}

async fn presign(
    State(world): State<Shared>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    if let Some(refused) = check(&world, &headers) {
        return refused;
    }
    let sizes: Vec<u64> = serde_json::from_value(body["sizes"].clone()).unwrap();
    assert!((1..=200).contains(&sizes.len()), "{}", sizes.len());
    let urls: Vec<Value> = sizes
        .into_iter()
        .map(|size| {
            world.next_key += 1;
            let key = format!("staging/replacements/{}.webp", world.next_key);
            world.library.uploads.insert(key.clone(), size);
            world
                .presigned
                .insert(key.clone(), (size, "image/webp".into()));
            json!({"key": key, "url": format!("{}/storage/{key}?X-Amz-Signature=s", world.base)})
        })
        .collect();
    ok(201, json!(urls))
}

fn refused(status: u16, body: Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

async fn replace(
    State(world): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    if let Some(refused) = check(&world, &headers) {
        return refused;
    }
    let pages = body["pages"].as_array().unwrap().clone();
    assert!((1..=50).contains(&pages.len()));
    let at = world.library.chapters.iter().position(|c| c.id == id);
    let at = at.unwrap();
    if world.library.conflicts > 0 {
        world.library.conflicts -= 1;
        return refused(
            409,
            json!({"message": "Halaman berubah", "code": "PAGES_CHANGED"}),
        );
    }
    if !world.library.reject.is_empty() {
        let errors: Vec<Value> = std::mem::take(&mut world.library.reject)
            .into_iter()
            .map(|index| json!({"index": index, "message": "Bukan webp"}))
            .collect();
        return refused(
            422,
            json!({"message": "Ditolak", "code": "BAD_PAGE", "errors": errors}),
        );
    }
    for page in &pages {
        let index = page["index"].as_u64().unwrap() as usize;
        let entry = page["entry"].as_str().unwrap();
        if world.library.chapters[at].pages[index] != entry {
            return refused(
                409,
                json!({"message": "Halaman berubah", "code": "PAGES_CHANGED"}),
            );
        }
        let keys = page["keys"].as_array().unwrap();
        assert!(!keys.is_empty());
        for key in keys {
            let key = key.as_str().unwrap();
            assert!(world.objects.contains_key(key), "not uploaded");
        }
    }
    // From the back, so that the other indexes still hold.
    for page in pages.iter().rev() {
        let index = page["index"].as_u64().unwrap() as usize;
        let keys: Vec<String> = serde_json::from_value(page["keys"].clone()).unwrap();
        let place = index..=index;
        let now = &mut world.library.chapters[at].pages;
        let old = now.splice(place, keys.clone()).collect::<String>();
        world.library.replaced.push((id.clone(), keys, old));
    }
    world.library.batches.push(pages.len());
    if std::mem::take(&mut world.library.lose_answer) {
        // As a gateway that lost the server's answer.
        return fail(502, "lost");
    }
    let version = world.library.chapters[at].version();
    ok(
        200,
        json!({"version": version, "restorableUntil": "2099-01-21T10:00:00.000Z"}),
    )
}

async fn restore(
    State(world): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let mut world = world.lock().unwrap();
    if let Some(refused) = check(&world, &headers) {
        return refused;
    }
    world.library.restores.push(id.clone());
    let at = world.library.chapters.iter().position(|c| c.id == id);
    let at = at.unwrap();
    let (mine, others): (Vec<_>, Vec<_>) = std::mem::take(&mut world.library.replaced)
        .into_iter()
        .partition(|r| r.0 == id);
    world.library.replaced = others;
    let restored = mine.len();
    for (_, keys, old) in mine {
        let now = &mut world.library.chapters[at].pages;
        let start = now.iter().position(|e| *e == keys[0]).unwrap();
        now.splice(start..start + keys.len(), [old]);
    }
    let version = world.library.chapters[at].version();
    ok(200, json!({"restored": restored, "version": version}))
}

async fn manga(State(world): State<Shared>, Path(id): Path<String>) -> Response {
    let world = world.lock().unwrap();
    match world.manga.iter().find(|m| m.0 == id) {
        Some((id, title, _)) => ok(
            200,
            json!({"id": id, "title": title, "author": "Penulis", "status": "ONGOING"}),
        ),
        None => fail(404, "Manga tidak ada"),
    }
}

fn network<'a>(
    world: &'a mut World,
    headers: &HeaderMap,
) -> Result<&'a mut NetworkWorld, Response> {
    if !authorized(world, headers) {
        return Err(fail(401, "Unauthorized"));
    }
    let network = world.library.network.as_mut();
    network.ok_or_else(|| fail(404, "Not found"))
}

async fn backups(State(world): State<Shared>, headers: HeaderMap) -> Response {
    let mut world = world.lock().unwrap();
    let network = match network(&mut world, &headers) {
        Ok(network) => network,
        Err(refused) => return refused,
    };
    let copies: Vec<Value> = network
        .copies
        .iter()
        .map(|(manga, copies)| json!({"mangaId": manga, "chapters": 1, "copies": copies}))
        .collect();
    let at = (!network.reported.is_empty()).then_some("2026-12-26T07:05:00.000Z");
    let reported = network.reported.len();
    ok(
        200,
        json!({"reported": reported, "reportedAt": at, "network": copies}),
    )
}

async fn report(
    State(world): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    let network = match network(&mut world, &headers) {
        Ok(network) => network,
        Err(refused) => return refused,
    };
    if network
        .fails_after
        .is_some_and(|most| network.posts.len() >= most)
    {
        network.failed += 1;
        // Not one that is tried again: one failure ends the report.
        return fail(400, "no");
    }
    let saved = body["saved"].as_array().unwrap();
    let removed = body["removed"].as_array().unwrap();
    assert!(saved.len() <= 1000 && removed.len() <= 1000);
    if body["full"] == json!(true) {
        network.reported.clear();
    }
    for chapter in saved {
        let text = |key: &str| chapter[key].as_str().unwrap().to_string();
        network.reported.insert(text("id"), text("version"));
    }
    for id in removed {
        network.reported.remove(id.as_str().unwrap());
    }
    let count = saved.len();
    network.posts.push(body);
    ok(200, json!({"saved": count}))
}

async fn requests(
    State(world): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    let objects: std::collections::HashSet<String> = world.objects.keys().cloned().collect();
    let chapters = world.library.chapters.clone();
    let network = match network(&mut world, &headers) {
        Ok(network) => network,
        Err(refused) => return refused,
    };
    let Some(wanted) = &network.wanted else {
        return fail(404, "Not found");
    };
    // What was put back is asked for no more.
    let open = wanted.iter().filter(|(id, _)| {
        let chapter = chapters.iter().find(|c| c.id == *id);
        chapter.is_none_or(|c| c.pages.iter().any(|page| !objects.contains(page)))
    });
    let found: Vec<Value> = open
        .map(|(id, images)| json!({"id": id, "mangaTitle": "Satu", "number": 1, "images": images}))
        .collect();
    network
        .looks
        .push(body["sends"].as_str().unwrap().to_string());
    let found = if body["sends"] == "NEVER" {
        Vec::new()
    } else {
        found
    };
    ok(200, json!({"chapters": found}))
}

async fn refuse(
    State(world): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    let network = match network(&mut world, &headers) {
        Ok(network) => network,
        Err(refused) => return refused,
    };
    for id in body["chapterIds"].as_array().unwrap() {
        let (id, reason) = (id.as_str().unwrap(), body["reason"].as_str().unwrap());
        network.refusals.push((id.into(), reason.into()));
        if let Some(wanted) = &mut network.wanted {
            wanted.retain(|(wanted, _)| wanted != id);
        }
    }
    ok(200, json!({"refused": 1}))
}

async fn forget(State(world): State<Shared>, headers: HeaderMap) -> Response {
    let mut world = world.lock().unwrap();
    let network = match network(&mut world, &headers) {
        Ok(network) => network,
        Err(refused) => return refused,
    };
    let removed = network.reported.len();
    network.reported.clear();
    network.deletes += 1;
    ok(200, json!({"removed": removed}))
}

fn kind_of(entry: &str) -> &'static str {
    match entry.rsplit('.').next() {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        _ => "image/jpeg",
    }
}

/// The chapter, where the website has these routes.
fn repaired<'a>(
    world: &'a World,
    headers: &HeaderMap,
    id: &str,
) -> Result<&'a RemoteChapter, Response> {
    if !authorized(world, headers) {
        return Err(fail(401, "Unauthorized"));
    }
    let chapter = world.library.chapters.iter().find(|c| c.id == id);
    match chapter.filter(|_| world.library.repair.is_some()) {
        Some(chapter) => Ok(chapter),
        None => Err(fail(404, "Not found")),
    }
}

async fn missing(
    State(world): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let delay = world
        .lock()
        .unwrap()
        .library
        .repair
        .as_ref()
        .map(|r| r.delay);
    tokio::time::sleep(delay.unwrap_or_default()).await;
    let world = world.lock().unwrap();
    let chapter = match repaired(&world, &headers, &id) {
        Ok(chapter) => chapter,
        Err(refused) => return refused,
    };
    let missing: Vec<Value> = chapter
        .pages
        .iter()
        .enumerate()
        .filter(|(_, entry)| !world.objects.contains_key(*entry))
        .map(|(index, entry)| json!({"index": index, "type": kind_of(entry)}))
        .collect();
    ok(
        200,
        json!({"version": chapter.version(), "missing": missing}),
    )
}

async fn presign_repair(
    State(world): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    let pages = match repaired(&world, &headers, &id) {
        Ok(chapter) => chapter.pages.clone(),
        Err(refused) => return refused,
    };
    let files = body["files"].as_array().unwrap().clone();
    assert!((1..=200).contains(&files.len()), "{}", files.len());
    let urls: Vec<Value> = files
        .iter()
        .map(|file| {
            let index = file["index"].as_u64().unwrap() as usize;
            let size = file["size"].as_u64().unwrap();
            world.next_key += 1;
            let key = format!("staging/repair/{}", world.next_key);
            let kind = kind_of(&pages[index]).to_string();
            world.presigned.insert(key.clone(), (size, kind));
            let url = format!("{}/storage/{key}?X-Amz-Signature=s", world.base);
            json!({"index": index, "key": key, "url": url})
        })
        .collect();
    ok(201, json!(urls))
}

async fn repair(
    State(world): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut world = world.lock().unwrap();
    let (entries, version) = match repaired(&world, &headers, &id) {
        Ok(chapter) => (chapter.pages.clone(), chapter.version()),
        Err(refused) => return refused,
    };
    let repair = world.library.repair.as_mut().unwrap();
    repair.posts.push(body.clone());
    let changed = std::mem::take(&mut repair.changed);
    let reject = repair.reject.clone();
    if changed || body["version"] != json!(version) {
        return refused(409, json!({"code": "PAGES_CHANGED", "message": "berubah"}));
    }
    let pages = body["pages"].as_array().unwrap();
    assert!((1..=50).contains(&pages.len()), "{}", pages.len());
    let errors: Vec<Value> = reject
        .iter()
        .map(|index| json!({"index": index, "message": "file ditolak"}))
        .collect();
    if !errors.is_empty() {
        let body = json!({"code": "BAD_PAGE", "message": "ditolak", "errors": errors});
        return refused(422, body);
    }
    for page in pages {
        let index = page["index"].as_u64().unwrap() as usize;
        let data = world.objects.remove(page["key"].as_str().unwrap());
        world.objects.insert(entries[index].clone(), data.unwrap());
    }
    ok(200, json!({"repaired": pages.len()}))
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/manga/{id}", get(manga))
        .route("/desktop/library", get(library))
        .route("/desktop/library/chapters/{id}/missing", get(missing))
        .route(
            "/desktop/library/chapters/{id}/repair/presign",
            post(presign_repair),
        )
        .route("/desktop/library/chapters/{id}/repair", post(repair))
        .route("/desktop/backups", get(backups).post(report).delete(forget))
        .route("/desktop/backups/requests", post(requests))
        .route("/desktop/backups/requests/refuse", post(refuse))
        .route("/desktop/library/chapters/{id}", get(chapter))
        .route(
            "/desktop/library/chapters/{id}/replacements/presign",
            post(presign),
        )
        .route("/desktop/library/chapters/{id}/replacements", post(replace))
        .route(
            "/desktop/library/chapters/{id}/restore-images",
            post(restore),
        )
}
