//! The chapter viewer and the list of the chapters of a manga.

use std::collections::HashMap;

use komikdex_core::engine::{LibraryEntry, ViewSource, ViewTile, ViewWant, Viewing};
use slint::{Rgb8Pixel, SharedPixelBuffer};

use super::*;
use crate::viewer::{self, Area, Position};
use crate::{ChapterRow, ViewItem, ViewPicture, Viewer};

#[derive(Default)]
pub(super) struct Looking {
    /// The window of the viewer is open.
    open: bool,
    /// Of the engine, once it told of it.
    round: u64,
    /// The last round seen before this one was asked for.
    before: u64,
    at: Position,
    area: Area,
    want: Option<ViewWant>,
    /// By (page, tile); the pixels they were made of are kept with them.
    images: HashMap<(usize, u32), (ViewTile, slint::Image)>,
    /// Keys of the rows of the chapter list, and what each shows.
    chapters: Vec<(String, ViewSource)>,
    /// Its manga, while the list is open.
    listing: Option<String>,
}

impl Looking {
    /// The viewer or a chapter list is up.
    pub(super) fn busy(&self) -> bool {
        self.open || self.listing.is_some()
    }
}

fn image(tile: &ViewTile) -> slint::Image {
    slint::Image::from_rgb8(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
        &tile.pixels,
        tile.width,
        tile.height,
    ))
}

fn number(number: f64) -> String {
    format!("{number}")
}

impl Controller {
    pub(super) fn bind_viewer(self: &Rc<Self>) {
        let global = self.window.global::<Viewer>();
        macro_rules! on {
            ($register:ident, |$this:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                global.$register(move |$($arg),*| {
                    if let Some($this) = weak.upgrade() {
                        $body;
                    }
                });
            }};
        }
        on!(on_scrolled, |this, by| this.look(|blocks, at, area| {
            viewer::scroll(blocks, at, by, area)
        }));
        on!(on_screens, |this, by| this.look(|blocks, at, area| {
            viewer::scroll(blocks, at, by * area.height, area)
        }));
        on!(on_step, |this, pages| this.look(|blocks, at, area| {
            let now = viewer::current(blocks, at, area);
            // Back first goes to the top of this page.
            let back = pages < 0 && at.page == now && at.part > 0.02;
            let to = now.saturating_add_signed(pages as isize + isize::from(back));
            viewer::jump(blocks, to)
        }));
        on!(on_ends, |this, last| this.look(|blocks, _, _| {
            viewer::jump(blocks, if last { blocks.len() } else { 0 })
        }));
        on!(on_seek, |this, to| this.look(|blocks, _, area| {
            let end = (viewer::total(blocks) - area.height).max(0.0);
            viewer::position(blocks, to * end)
        }));
        on!(on_close, |this| this.close_viewer());
        on!(on_preview_chapter, |this, key| this.preview_chapter(&key));
        let weak = Rc::downgrade(self);
        global.on_jump(move |text| {
            let Some(this) = weak.upgrade() else {
                return false;
            };
            let pages = {
                let local = this.local.borrow();
                local.snapshot.viewing.as_ref().map_or(0, |v| v.pages.len())
            };
            let Some(page) = viewer::typed_page(&text, pages) else {
                return false;
            };
            this.look(|blocks, _, _| viewer::jump(blocks, page));
            true
        });
        let weak = Rc::downgrade(self);
        global.on_resized(move |width, height| {
            if let Some(this) = weak.upgrade() {
                let scale = this.window.window().scale_factor();
                this.local.borrow_mut().looking.area = Area {
                    width,
                    height,
                    scale,
                };
                this.refresh_viewer();
            }
        });

        let actions = self.window.global::<Actions>();
        macro_rules! act {
            ($register:ident, |$this:ident, $arg:ident| $body:expr) => {{
                let weak = Rc::downgrade(self);
                actions.$register(move |$arg| {
                    if let Some($this) = weak.upgrade() {
                        $body;
                    }
                });
            }};
        }
        act!(on_preview_draft, |this, key| this.preview_draft(&key));
        act!(on_preview_queued, |this, key| this.preview_queued(&key));
        act!(on_show_chapters, |this, key| this.show_chapters(&key));
    }

    fn open_viewer(&self, source: ViewSource) {
        {
            let local = &mut *self.local.borrow_mut();
            let shown = local.snapshot.viewing.as_ref().map_or(0, |v| v.round);
            local.looking.before = shown.max(local.looking.round);
            local.looking.round = 0;
            local.looking.open = true;
            local.looking.at = Position::default();
            local.looking.want = None;
            local.looking.images.clear();
        }
        let global = self.window.global::<Viewer>();
        let title = match &source {
            ViewSource::Folder { title, .. } | ViewSource::Chapter { title, .. } => title,
        };
        global.set_title(title.into());
        global.set_busy(true);
        global.set_error(SharedString::default());
        global.set_counter(SharedString::default());
        global.set_items(ModelRc::default());
        global.set_pictures(ModelRc::default());
        global.set_part(1.0);
        self.send(Command::OpenViewer(source));
        self.window.invoke_open_viewer();
    }

    fn close_viewer(&self) {
        let listed = {
            let local = &mut *self.local.borrow_mut();
            local.looking.open = false;
            local.looking.images.clear();
            local.looking.listing.is_some()
        };
        let global = self.window.global::<Viewer>();
        global.set_items(ModelRc::default());
        global.set_pictures(ModelRc::default());
        self.send(Command::CloseViewer);
        // Back to where it was opened from.
        if listed {
            self.window.invoke_open_chapters();
        }
    }

    fn preview_draft(&self, key: &str) {
        let found = parse_chapter_key(key).and_then(|id| {
            let local = self.local.borrow();
            let draft = local.snapshot.drafts.iter().find(|d| d.id == id)?;
            let number = match draft.number.as_str() {
                "" => String::new(),
                number => format!(" chapter {number}"),
            };
            let title = format!("{}{number}", draft.guessed_series);
            let title = match title.trim() {
                "" => draft.folder.display().to_string(),
                title => title.to_string(),
            };
            Some(ViewSource::Folder {
                folder: draft.folder.clone(),
                title,
            })
        });
        if let Some(source) = found {
            self.local.borrow_mut().looking.listing = None;
            self.open_viewer(source);
        }
    }

    fn preview_queued(&self, key: &str) {
        let found = {
            let local = self.local.borrow();
            let ids = view::queued_behind(&local.snapshot, key);
            let mut queue = local.snapshot.queue.iter();
            queue
                .find(|c| ids.contains(&c.id))
                .map(|c| ViewSource::Folder {
                    folder: c.folder.clone(),
                    title: format!("{} chapter {}", c.manga.title, c.number),
                })
        };
        if let Some(source) = found {
            self.local.borrow_mut().looking.listing = None;
            self.open_viewer(source);
        }
    }

    fn show_chapters(&self, key: &str) {
        self.local.borrow_mut().looking.listing = Some(key.to_string());
        self.refresh_chapters();
        self.window.invoke_open_chapters();
    }

    fn refresh_chapters(&self) {
        let local = &mut *self.local.borrow_mut();
        let Some(key) = local.looking.listing.clone() else {
            return;
        };
        let Some(manga) = library::manga_key(&key) else {
            return;
        };
        let lib = &local.snapshot.library;
        let title = lib
            .mangas
            .iter()
            .find(|m| m.site == manga.site && m.id == manga.id)
            .map_or_else(|| manga.id.clone(), |m| m.title.clone());
        let chapters = lib
            .chapters
            .iter()
            .filter(|c| c.site == manga.site && c.manga == manga.id);
        let mut sources = Vec::new();
        let rows: Vec<ChapterRow> = chapters
            .map(|chapter: &LibraryEntry| {
                let name = format!("Chapter {}", number(chapter.number));
                let mut note = vec![format!("{} halaman", chapter.pages)];
                if !chapter.group.is_empty() {
                    note.insert(0, chapter.group.clone());
                }
                if chapter.backed_up {
                    note.push("tersimpan".into());
                }
                sources.push((
                    chapter.id.clone(),
                    ViewSource::Chapter {
                        site: chapter.site,
                        id: chapter.id.clone(),
                        title: format!("{title} chapter {}", number(chapter.number)),
                    },
                ));
                ChapterRow {
                    key: chapter.id.as_str().into(),
                    title: name.into(),
                    note: note.join(", ").into(),
                    saved: chapter.backed_up,
                }
            })
            .collect();
        local.looking.chapters = sources;
        let global = self.window.global::<Viewer>();
        global.set_chapters_title(title.into());
        global.set_chapters(ModelRc::new(VecModel::from(rows)));
    }

    fn preview_chapter(&self, key: &str) {
        let found = {
            let local = self.local.borrow();
            let chapters = &local.looking.chapters;
            chapters.iter().find(|c| c.0 == key).map(|c| c.1.clone())
        };
        if let Some(source) = found {
            self.window.invoke_close_chapters();
            self.open_viewer(source);
        }
    }

    /// Forgets all of it, such as after signing out.
    pub(super) fn forget_looking(&self) {
        let open = {
            let local = &mut *self.local.borrow_mut();
            let open = local.looking.open;
            local.looking = Looking {
                area: local.looking.area,
                round: local.looking.round,
                ..Looking::default()
            };
            open
        };
        if open {
            self.send(Command::CloseViewer);
        }
    }

    /// Moves to another place in the chapter.
    fn look(&self, to: impl FnOnce(&[viewer::Block], Position, Area) -> Position) {
        {
            let local = &mut *self.local.borrow_mut();
            let Some(viewing) = &local.snapshot.viewing else {
                return;
            };
            let area = local.looking.area;
            let blocks = viewer::blocks(&viewing.pages, area);
            if blocks.is_empty() {
                return;
            }
            local.looking.at = to(&blocks, local.looking.at, area);
        }
        self.refresh_viewer();
    }

    /// Writes the viewer into the window and asks for what it needs.
    pub(super) fn refresh_viewer(&self) {
        self.refresh_chapters();
        let want = {
            let local = &mut *self.local.borrow_mut();
            let looking = &mut local.looking;
            let Some(viewing) = local.snapshot.viewing.as_ref() else {
                return;
            };
            // One from before this was asked for is not of this chapter.
            if !looking.open || viewing.round <= looking.before {
                return;
            }
            looking.round = viewing.round;
            show(&self.window.global::<Viewer>(), looking, viewing)
        };
        if let Some(want) = want {
            self.send(Command::ViewPages(want));
        }
    }
}

/// Returns what to ask for, when that changed.
fn show(global: &Viewer<'_>, looking: &mut Looking, viewing: &Viewing) -> Option<ViewWant> {
    let area = looking.area;
    global.set_title(viewing.title.as_str().into());
    global.set_busy(viewing.busy);
    global.set_error(viewing.error.clone().unwrap_or_default().into());
    let pages = &viewing.pages;
    let blocks = viewer::blocks(pages, area);
    let at = looking.at;
    let visible = viewer::visible(&blocks, at, area);
    let shown = |page: usize| viewing.tiles.iter().any(|t| t.page == page);
    let items: Vec<ViewItem> = visible
        .iter()
        .map(|&(index, y)| {
            let (page, block) = (&pages[index], blocks[index]);
            ViewItem {
                label: format!("{}. {}", index + 1, page.name).into(),
                y,
                width: block.width,
                image_height: block.image,
                problem: page.problem.clone().unwrap_or_default().into(),
                waiting: page.problem.is_none() && !shown(index),
            }
        })
        .collect();
    looking.images.retain(|key, (tile, _)| {
        viewing
            .tiles
            .iter()
            .any(|t| (t.page, t.tile) == *key && *t == *tile)
    });
    let mut pictures = Vec::new();
    for tile in viewing.tiles.iter() {
        let Some(&(_, y)) = visible.iter().find(|(page, _)| *page == tile.page) else {
            continue;
        };
        let block = blocks[tile.page];
        let Some(natural) = pages[tile.page].size else {
            continue;
        };
        let per = block.width / tile.width as f32;
        // Tiles of an earlier width would not fit.
        let full = komikdex_core::engine::shown_height(natural, tile.width) as f32;
        let top = y + viewer::HEADING + (tile.tile * komikdex_core::engine::TILE) as f32 * per;
        let height = (tile.height as f32 * per).min(block.image.max(full * per));
        if top + height < 0.0 || top > area.height {
            continue;
        }
        let (_, source) = looking
            .images
            .entry((tile.page, tile.tile))
            .or_insert_with(|| (tile.clone(), image(tile)));
        pictures.push(ViewPicture {
            y: top,
            width: block.width,
            height,
            source: source.clone(),
        });
    }
    let total = viewer::total(&blocks);
    let end = (total - area.height).max(1.0);
    global.set_at((viewer::offset(&blocks, at) / end).min(1.0));
    global.set_part(if total > area.height {
        area.height / total
    } else {
        1.0
    });
    global.set_counter(viewer::counter(viewer::current(&blocks, at, area), pages.len()).into());
    global.set_items(ModelRc::new(VecModel::from(items)));
    global.set_pictures(ModelRc::new(VecModel::from(pictures)));
    if pages.is_empty() || area.width <= 0.0 {
        return None;
    }
    let want = viewer::wants(pages, &blocks, at, area);
    (looking.want.as_ref() != Some(&want)).then(|| {
        looking.want = Some(want.clone());
        want
    })
}
