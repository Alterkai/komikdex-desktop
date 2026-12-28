//! Shows the pages of one chapter, from the files of a folder or from the website.
//!
//! The window asks for the parts it shows, as tiles of [`TILE`] rows of a page
//! scaled to its width; only those are kept. Pages are decoded on a blocking
//! thread, one at a time, and everything stops when the window closes.

use std::collections::{HashMap, HashSet};
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::metadata::Orientation;
use image::{ImageDecoder, ImageReader};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::api::{Api, ChapterPages};
use crate::engine::{TILE, Thumb, ViewPage, ViewTile, ViewWant};
use crate::error::{Error, Result};
use crate::library::index;
use crate::library::preview::{self, Picture};
use crate::pages::{PageFile, list_pages};
use crate::process;
use crate::project::Inserts;
use crate::secret::Secret;
use crate::site;
use crate::upload;

/// Wider than this is not worth the memory on any screen.
const MAX_WIDTH: u32 = 2400;
/// Decoded pixels handed to the window at most.
const TILE_BUDGET: usize = 96 * 1024 * 1024;
/// The page decoded last is kept while it fits, so that scrolling through a long
/// strip does not decode it for every tile.
const KEPT: usize = 96 * 1024 * 1024;
const MAX_FILE: u64 = 200 * 1024 * 1024;

const UNREADABLE: &str = "Gambar ini tidak bisa dibaca. Filenya mungkin rusak.";
const NOT_STORED: &str = "File halaman ini tidak ada di penyimpanan situs.";
const NO_ADDRESS: &str = "Halaman ini tidak bisa diambil dari situs.";
const OFFLINE: &str = "Halaman belum terunduh. Cek internet, lalu gulir lagi ke sini.";
const TOO_BIG: &str = "Gambar ini terlalu besar untuk ditampilkan.";

/// Where the chapter comes from.
pub(crate) enum Source {
    /// A folder that is (about to be) uploaded.
    Folder(PathBuf, Option<Inserts>),
    /// A chapter of a website, with what the backup folder has of it.
    Chapter {
        api: Arc<Api>,
        id: String,
        backup: Option<PathBuf>,
    },
}

/// What the window is told.
#[derive(Debug)]
pub(crate) enum Update {
    Opened(Vec<ViewPage>),
    /// Nothing can be shown.
    Failed(Error),
    Page(usize, ViewPage),
    /// All that is kept now.
    Tiles(Vec<ViewTile>),
}

pub(crate) type Send = Arc<dyn Fn(Update) + std::marker::Send + Sync>;

enum Where {
    File(PathBuf),
    /// Not downloaded yet; `None` when the website has no address for it.
    Remote(Option<Secret>),
}

struct Page {
    name: String,
    /// The rows used of the picture, when that is not all of it.
    part: Option<(u32, Option<u32>)>,
    at: Where,
    view: ViewPage,
    /// It may work the next time.
    transient: bool,
}

/// The size of the upright picture, from its header alone.
pub(crate) fn measure(path: &Path) -> Option<(u32, u32)> {
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_FILE {
        return None;
    }
    let mut reader = ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .ok()?;
    reader.no_limits();
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    let turned = matches!(
        decoder.orientation().unwrap_or(Orientation::NoTransforms),
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    let size = if turned {
        (height, width)
    } else {
        (width, height)
    };
    (size.0 > 0 && size.1 > 0).then_some(size)
}

fn local(name: String, path: PathBuf) -> Page {
    let size = measure(&path);
    known(name, path, size)
}

fn known(name: String, path: PathBuf, size: Option<(u32, u32)>) -> Page {
    let problem = size.is_none().then(|| UNREADABLE.to_string());
    Page {
        view: ViewPage {
            name: name.clone(),
            size,
            problem,
        },
        name,
        part: None,
        at: Where::File(path),
        transient: false,
    }
}

fn remote(name: String, url: Option<Secret>) -> Page {
    let problem = url.is_none().then(|| NO_ADDRESS.to_string());
    Page {
        view: ViewPage {
            name: name.clone(),
            size: None,
            problem,
        },
        name,
        part: None,
        at: Where::Remote(url),
        transient: false,
    }
}

/// In the order in which they would be uploaded.
fn folder_pages(folder: &Path, inserts: Option<&Inserts>) -> Result<Vec<Page>> {
    let list = upload::sources(folder, inserts)?;
    let page = |file: PageFile| {
        let size = measure(&file.path).map(|size| file.used(size));
        Page {
            part: file.part,
            ..known(file.name, file.path, size)
        }
    };
    Ok(list.pages.into_iter().map(page).collect())
}

fn entry_name(entry: &str) -> String {
    entry.rsplit('/').next().unwrap_or(entry).to_string()
}

/// The backup of this chapter: its folder and what it lists.
struct Copy {
    dir: PathBuf,
    /// (entry, file, bytes)
    pages: Vec<(String, String, u64)>,
}

fn backup_copy(root: &Path, home: &str, id: &str) -> Option<Copy> {
    let index = index::scan(root).take(home);
    let found = index.chapter(id)?;
    let pages = found.manifest.pages.iter();
    Some(Copy {
        dir: found.dir.clone(),
        pages: pages
            .map(|p| (p.entry.clone(), p.file.clone(), p.bytes))
            .collect(),
    })
}

impl Copy {
    fn file(&self, entry: &str) -> Option<PathBuf> {
        let (_, file, bytes) = self.pages.iter().find(|p| p.0 == entry)?;
        let path = self.dir.join(file);
        std::fs::metadata(&path)
            .is_ok_and(|m| m.len() == *bytes)
            .then_some(path)
    }
}

/// The pages of the website, taken from the backup where it has the same ones.
fn chapter_pages(detail: ChapterPages, copy: Option<&Copy>) -> Vec<Page> {
    let pages = detail.pages.into_iter();
    pages
        .map(|page| {
            let name = entry_name(&page.entry);
            match copy.and_then(|copy| copy.file(&page.entry)) {
                Some(path) => local(name, path),
                None => remote(name, page.url),
            }
        })
        .collect()
}

async fn blocking<T: std::marker::Send + 'static>(
    work: impl FnOnce() -> T + std::marker::Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e)))
}

async fn resolve(source: &Source) -> Result<Vec<Page>> {
    match source {
        Source::Folder(folder, inserts) => {
            let (folder, inserts) = (folder.clone(), inserts.clone());
            blocking(move || folder_pages(&folder, inserts.as_ref())).await?
        }
        Source::Chapter { api, id, backup } => {
            let copy = match backup.clone() {
                Some(root) => {
                    let (home, id) = (site::home(api.base().as_str()), id.clone());
                    blocking(move || backup_copy(&root, &home, &id)).await?
                }
                None => None,
            };
            match api.library_chapter(id).await {
                Ok(detail) => blocking(move || chapter_pages(detail, copy.as_ref())).await,
                // Without the website, the copy here is what there is.
                Err(error) => match copy {
                    Some(copy) if crate::engine::is_offline(&error) => {
                        blocking(move || {
                            let pages = copy.pages.iter();
                            let pages =
                                pages.map(|(_, file, _)| local(file.clone(), copy.dir.join(file)));
                            pages.collect()
                        })
                        .await
                    }
                    _ => Err(error),
                },
            }
        }
    }
}

/// The width a page is shown at, never larger than it is.
pub fn shown_width(natural: u32, wanted: u32) -> u32 {
    natural.min(wanted.clamp(1, MAX_WIDTH))
}

/// The height of a page at that width.
pub fn shown_height((width, height): (u32, u32), shown: u32) -> u32 {
    let scaled = (u64::from(height) * u64::from(shown) + u64::from(width) / 2) / u64::from(width);
    u32::try_from(scaled).unwrap_or(u32::MAX).max(1)
}

/// The whole page at this width.
fn scaled(
    data: &[u8],
    part: Option<(u32, Option<u32>)>,
    wanted: u32,
) -> std::result::Result<Picture, &'static str> {
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|_| UNREADABLE)?;
    reader.no_limits();
    let decoder = reader.into_decoder().map_err(|_| UNREADABLE)?;
    if decoder.total_bytes() > process::MAX_DECODED_BYTES {
        return Err(TOO_BIG);
    }
    drop(decoder);
    let mut picture = preview::decode(data).ok_or(UNREADABLE)?;
    if let Some((from, to)) = part {
        let to = to.unwrap_or(picture.height).min(picture.height);
        let from = from.min(to);
        picture.pixels = picture.rows(from, to - from);
        picture.height = to - from;
    }
    let width = shown_width(picture.width, wanted);
    let height = shown_height((picture.width, picture.height), width);
    picture.resized((width, height)).ok_or(UNREADABLE)
}

/// Twice what the list shows, for sharp screens.
const THUMB: (u32, u32) = (72, 96);

/// The first page of a folder that can be read, small. Of a long strip it is the
/// part with most detail, as those often begin with nothing.
pub(crate) fn thumbnail(folder: &Path) -> Option<Thumb> {
    let _priority = process::LowPriority::new();
    let pages = list_pages(folder).ok()?.pages;
    let mut readable = pages.iter().take(3).filter(|p| p.size <= MAX_FILE);
    readable.find_map(|page| small(&page.path))
}

/// A picture as small as a list shows it.
pub(crate) fn small(path: &Path) -> Option<Thumb> {
    let picture = preview::decode(&std::fs::read(path).ok()?)?;
    let small = picture.covering(THUMB)?;
    let strip = small.height > THUMB.1 * 2;
    let at = match strip {
        true => small.busiest(THUMB),
        false => ((small.width - THUMB.0) / 2, 0),
    };
    Some(Thumb {
        width: THUMB.0,
        height: THUMB.1,
        pixels: Arc::new(small.part(at, THUMB)),
    })
}

fn cut(picture: &Picture, page: usize, tile: u32) -> Option<ViewTile> {
    let top = tile.checked_mul(TILE)?;
    if top >= picture.height {
        return None;
    }
    let height = TILE.min(picture.height - top);
    Some(ViewTile {
        page,
        tile,
        width: picture.width,
        height,
        pixels: Arc::new(picture.rows(top, height)),
    })
}

struct Viewer {
    pages: Vec<Page>,
    source: Source,
    work: PathBuf,
    send: Send,
    /// By (page, tile), of the width in `width`.
    tiles: HashMap<(usize, u32), ViewTile>,
    width: u32,
    /// The page decoded last.
    kept: Option<(usize, Arc<Picture>)>,
    /// Addresses were asked for again after they expired.
    refreshed: bool,
}

impl Viewer {
    fn tell(&self, page: usize) {
        let view = self.pages[page].view.clone();
        (self.send)(Update::Page(page, view));
    }

    fn fail(&mut self, page: usize, why: &str, transient: bool) {
        self.pages[page].view.problem = Some(why.to_string());
        self.pages[page].transient = transient;
        self.tell(page);
    }

    fn tell_tiles(&self) {
        let mut tiles: Vec<ViewTile> = self.tiles.values().cloned().collect();
        tiles.sort_by_key(|t| (t.page, t.tile));
        (self.send)(Update::Tiles(tiles));
    }

    /// Asks the website for the addresses again; they are good for an hour.
    async fn refresh(&mut self) {
        let Source::Chapter { api, id, .. } = &self.source else {
            return;
        };
        let Ok(detail) = api.library_chapter(id).await else {
            return;
        };
        for page in &mut self.pages {
            if let Where::Remote(url) = &mut page.at
                && let Some(new) = detail
                    .pages
                    .iter()
                    .find(|p| entry_name(&p.entry) == page.name)
            {
                url.clone_from(&new.url);
            }
        }
    }

    /// Makes sure the page is a file here, and knows its size.
    async fn fetch(&mut self, index: usize) -> Result<()> {
        loop {
            let Where::Remote(url) = &self.pages[index].at else {
                return Ok(());
            };
            let (Some(url), Source::Chapter { api, .. }) = (url.clone(), &self.source) else {
                return Ok(());
            };
            let to = self.work.join(format!("{index}"));
            std::fs::create_dir_all(&self.work)?;
            match api.get_page(&url, &to).await {
                Ok(_) => {
                    let path = to.clone();
                    let size = blocking(move || measure(&path)).await?;
                    let page = &mut self.pages[index];
                    page.at = Where::File(to);
                    page.view.size = size;
                    page.view.problem = size.is_none().then(|| UNREADABLE.to_string());
                    self.tell(index);
                    return Ok(());
                }
                Err(Error::Storage(403)) if !self.refreshed => {
                    self.refreshed = true;
                    self.refresh().await;
                }
                Err(error) => {
                    let _ = std::fs::remove_file(&to);
                    let (why, transient) = match error {
                        Error::Storage(404) => (NOT_STORED, false),
                        ref error if crate::engine::is_offline(error) => (OFFLINE, true),
                        Error::Io(_) => return Err(error),
                        _ => (NO_ADDRESS, true),
                    };
                    self.fail(index, why, transient);
                    return Ok(());
                }
            }
        }
    }

    /// Cuts the wanted tiles of one page. Returns whether anything changed.
    async fn page(&mut self, index: usize, wanted: &[u32], budget: usize) -> Result<bool> {
        if self.pages[index].view.problem.is_some() {
            return Ok(false);
        }
        self.fetch(index).await?;
        let page = &self.pages[index];
        let (Some(natural), Where::File(path), None) =
            (page.view.size, &page.at, &page.view.problem)
        else {
            return Ok(false);
        };
        let width = shown_width(natural.0, self.width);
        let height = shown_height(natural, width);
        let fits = |tile: &u32| {
            tile.checked_mul(TILE).is_some_and(|top| top < height)
                && !self.tiles.contains_key(&(index, *tile))
        };
        let missing: Vec<u32> = wanted.iter().copied().filter(fits).collect();
        if missing.is_empty() {
            return Ok(false);
        }
        let kept = self
            .kept
            .as_ref()
            .filter(|(at, p)| *at == index && p.width == width);
        let picture = match kept {
            Some((_, picture)) => picture.clone(),
            None => {
                self.kept = None;
                let (path, part, wanted) = (path.clone(), page.part, self.width);
                let made = blocking(move || {
                    let _priority = process::LowPriority::new();
                    let data = std::fs::read(path).map_err(|_| UNREADABLE)?;
                    scaled(&data, part, wanted)
                })
                .await?;
                match made {
                    Ok(picture) => Arc::new(picture),
                    Err(why) => {
                        self.fail(index, why, false);
                        return Ok(false);
                    }
                }
            }
        };
        let mut used: usize = self.tiles.values().map(|t| t.pixels.len()).sum();
        let mut made = false;
        for tile in missing {
            let Some(tile) = cut(&picture, index, tile) else {
                continue;
            };
            used += tile.pixels.len();
            if used > budget {
                break;
            }
            self.tiles.insert((index, tile.tile), tile);
            made = true;
        }
        if picture.pixels.len() <= KEPT {
            self.kept = Some((index, picture));
        }
        Ok(made)
    }

    async fn show(&mut self, want: &ViewWant, changed: &watch::Receiver<ViewWant>) -> Result<()> {
        if want.width != self.width {
            self.width = want.width;
            self.tiles.clear();
            self.kept = None;
        }
        let wanted: HashSet<(usize, u32)> = want.tiles.iter().copied().collect();
        let before = self.tiles.len();
        self.tiles.retain(|key, _| wanted.contains(key));
        if self.tiles.len() != before {
            self.tell_tiles();
        }
        // Those that failed for now are tried again, as the person moved.
        for &(index, _) in &want.tiles {
            if let Some(page) = self.pages.get_mut(index)
                && std::mem::take(&mut page.transient)
            {
                page.view.problem = None;
                self.tell(index);
            }
        }
        let mut order: Vec<(usize, Vec<u32>)> = Vec::new();
        for &(page, tile) in &want.tiles {
            match order.iter_mut().find(|(index, _)| *index == page) {
                Some((_, tiles)) => tiles.push(tile),
                None => order.push((page, vec![tile])),
            }
        }
        for (index, tiles) in order {
            // What is wanted by now goes first.
            if changed.has_changed().unwrap_or(true) {
                break;
            }
            if index < self.pages.len() && self.page(index, &tiles, TILE_BUDGET).await? {
                self.tell_tiles();
            }
        }
        Ok(())
    }
}

/// Runs until cancelled. `work` holds downloads and is removed at the end.
pub(crate) async fn run(
    source: Source,
    work: PathBuf,
    mut want: watch::Receiver<ViewWant>,
    send: Send,
    cancel: CancellationToken,
) {
    let all = async {
        let pages = resolve(&source).await?;
        send(Update::Opened(
            pages.iter().map(|p| p.view.clone()).collect(),
        ));
        let mut viewer = Viewer {
            pages,
            source,
            work: work.clone(),
            send: send.clone(),
            tiles: HashMap::new(),
            width: 0,
            kept: None,
            refreshed: false,
        };
        loop {
            let now = want.borrow_and_update().clone();
            if now.width > 0 {
                viewer.show(&now, &want).await?;
            }
            if want.changed().await.is_err() {
                return Ok::<_, Error>(());
            }
            viewer.refreshed = false;
        }
    };
    if let Some(Err(error)) = cancel.run_until_cancelled(all).await {
        send(Update::Failed(error));
    }
    let _ = std::fs::remove_dir_all(&work);
}

#[cfg(test)]
mod tests;
