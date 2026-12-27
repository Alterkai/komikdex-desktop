//! The chapter viewer and the list of the chapters of a manga.

use std::collections::HashMap;

use komikdex_core::engine::{LibraryEntry, ViewSource, ViewTile, ViewWant, Viewing};

use super::*;
use crate::viewer::{self, Area, Position, grid};
use crate::{ChapterRow, GridItem, ViewItem, ViewPicture, Viewer};

#[derive(Default)]
pub(super) struct Looking {
    /// The window of the viewer is open.
    open: bool,
    /// Of the engine, once it told of it.
    round: u64,
    /// The last round seen before this one was asked for.
    before: u64,
    /// All pages small, instead of one below the other.
    grid: bool,
    /// How far the grid is scrolled.
    down: f32,
    /// The page of the grid that the keyboard is at.
    picked: usize,
    /// Small pictures by page, kept while looking at one of them.
    small: HashMap<usize, slint::Image>,
    /// The pages on screen when the last ones were asked for.
    asked: Option<(std::ops::Range<usize>, u32)>,
    cells: Rc<VecModel<GridItem>>,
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
    viewer::image(&tile.pixels, tile.width, tile.height)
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
        on!(on_scrolled, |this, by| {
            if !this.slide(|down, _| down + by) {
                this.look(|blocks, at, area| viewer::scroll(blocks, at, by, area));
            }
        });
        on!(on_screens, |this, by| {
            if !this.slide(|down, area| down + by * area.height) {
                this.look(|blocks, at, area| viewer::scroll(blocks, at, by * area.height, area));
            }
        });
        on!(on_pick, |this, columns, rows| this.step_grid(columns, rows));
        on!(on_open_picked, |this| {
            let picked = this.local.borrow().looking.picked;
            this.show_page(picked)
        });
        on!(on_open_page, |this, page| {
            this.show_page(usize::try_from(page).unwrap_or(0))
        });
        on!(on_show_grid, |this| this.show_grid());
        on!(on_step, |this, pages| this.look(|blocks, at, area| {
            let now = viewer::current(blocks, at, area);
            // Back first goes to the top of this page.
            let back = pages < 0 && at.page == now && at.part > 0.02;
            let to = now.saturating_add_signed(pages as isize + isize::from(back));
            viewer::jump(blocks, to)
        }));
        on!(on_ends, |this, last| {
            if !this.slide(|_, _| if last { f32::MAX } else { 0.0 }) {
                this.look(|blocks, _, _| viewer::jump(blocks, if last { blocks.len() } else { 0 }));
            }
        });
        on!(on_seek, |this, to| {
            let pages = this.page_count();
            if !this.slide(|_, area| to * (grid::total(pages, area) - area.height)) {
                this.look(|blocks, _, area| {
                    let end = (viewer::total(blocks) - area.height).max(0.0);
                    viewer::position(blocks, to * end)
                });
            }
        });
        on!(on_close, |this| this.close_viewer());
        on!(on_preview_chapter, |this, key| this.preview_chapter(&key));
        let weak = Rc::downgrade(self);
        global.on_jump(move |text| {
            let Some(this) = weak.upgrade() else {
                return false;
            };
            let Some(page) = viewer::typed_page(&text, this.page_count()) else {
                return false;
            };
            this.show_page(page);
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
            local.looking.grid = true;
            local.looking.down = 0.0;
            local.looking.picked = 0;
            local.looking.small.clear();
            local.looking.asked = None;
            local.looking.cells = Rc::default();
        }
        let global = self.window.global::<Viewer>();
        global.set_grid(true);
        global.set_cells(ModelRc::from(self.local.borrow().looking.cells.clone()));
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
            local.looking.small.clear();
            local.looking.cells = Rc::default();
            local.looking.listing.is_some()
        };
        let global = self.window.global::<Viewer>();
        global.set_items(ModelRc::default());
        global.set_pictures(ModelRc::default());
        global.set_cells(ModelRc::default());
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

    fn page_count(&self) -> usize {
        let local = self.local.borrow();
        local.snapshot.viewing.as_ref().map_or(0, |v| v.pages.len())
    }

    /// Scrolls the grid. Returns whether that is what is shown.
    fn slide(&self, to: impl FnOnce(f32, Area) -> f32) -> bool {
        let pages = self.page_count();
        {
            let looking = &mut self.local.borrow_mut().looking;
            if !looking.grid {
                return false;
            }
            looking.down = grid::clamp(to(looking.down, looking.area), pages, looking.area);
        }
        self.refresh_viewer();
        true
    }

    fn step_grid(&self, columns: i32, rows: i32) {
        let pages = self.page_count();
        {
            let looking = &mut self.local.borrow_mut().looking;
            let area = looking.area;
            looking.picked = grid::step(looking.picked, columns, rows, pages, area);
            looking.down = grid::reveal(looking.picked, looking.down, pages, area);
        }
        self.refresh_viewer();
    }

    /// Shows this page large, with the others above and below it.
    fn show_page(&self, page: usize) {
        if page >= self.page_count() {
            return;
        }
        {
            let looking = &mut self.local.borrow_mut().looking;
            looking.grid = false;
            looking.want = None;
        }
        self.window.global::<Viewer>().set_grid(false);
        self.look(|blocks, _, _| viewer::jump(blocks, page));
    }

    /// Back to all pages, at the one that was read.
    fn show_grid(&self) {
        {
            let local = &mut *self.local.borrow_mut();
            let Some(viewing) = &local.snapshot.viewing else {
                return;
            };
            let looking = &mut local.looking;
            let area = looking.area;
            let blocks = viewer::blocks(&viewing.pages, area);
            looking.picked = viewer::current(&blocks, looking.at, area);
            looking.down = grid::reveal(looking.picked, looking.down, blocks.len(), area);
            looking.grid = true;
            looking.asked = None;
            looking.images.clear();
        }
        let global = self.window.global::<Viewer>();
        global.set_grid(true);
        global.set_items(ModelRc::default());
        global.set_pictures(ModelRc::default());
        self.refresh_viewer();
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
            let global = self.window.global::<Viewer>();
            match looking.grid {
                true => show_small(&global, looking, viewing),
                false => show(&global, looking, viewing),
            }
        };
        if let Some(want) = want {
            self.send(Command::ViewPages(want));
        }
    }
}

/// The grid; returns what to ask for, when other pages came on screen.
fn show_small(global: &Viewer<'_>, looking: &mut Looking, viewing: &Viewing) -> Option<ViewWant> {
    let area = looking.area;
    let pages = &viewing.pages;
    global.set_title(viewing.title.as_str().into());
    global.set_busy(viewing.busy);
    global.set_error(viewing.error.clone().unwrap_or_default().into());
    global.set_counter(viewer::page_count(pages.len()).into());
    if pages.is_empty() || area.width <= 0.0 {
        return None;
    }
    let pixels = grid::pixels(area);
    for tile in viewing.tiles.iter().filter(|t| t.tile == 0) {
        let page = &pages[tile.page];
        // One of the large pages is still there after coming back.
        let fits = page
            .size
            .is_some_and(|size| tile.width == komikdex_core::engine::shown_width(size.0, pixels));
        if fits && !looking.small.contains_key(&tile.page) {
            // Of a long strip only the top shows.
            let (width, height) = grid::fitted(page);
            let rows = (tile.width as f32 * height / width).ceil() as u32;
            let rows = rows.clamp(1, tile.height);
            let part = &tile.pixels[..(tile.width * rows * 3) as usize];
            let image = viewer::image(part, tile.width, rows);
            looking.small.insert(tile.page, image);
        }
    }
    looking.down = grid::clamp(looking.down, pages.len(), area);
    let shown = grid::visible(looking.down, pages.len(), area);
    let cells = shown.clone().map(|index| {
        let page = &pages[index];
        let (x, y) = grid::place(index, area);
        let (width, height) = grid::fitted(page);
        let picture = looking.small.get(&index);
        GridItem {
            key: format!("{index}").into(),
            page: index as i32,
            name: page.name.as_str().into(),
            x,
            y: y - looking.down,
            picture_width: width,
            picture_height: height,
            problem: page.problem.clone().unwrap_or_default().into(),
            ready: picture.is_some(),
            picture: picture.cloned().unwrap_or_default(),
            picked: index == looking.picked,
        }
    });
    sync::sync(&*looking.cells, cells.collect(), |cell| &cell.key);
    let total = grid::total(pages.len(), area);
    global.set_at((looking.down / (total - area.height).max(1.0)).min(1.0));
    global.set_part((area.height / total).min(1.0));

    let asked = Some((shown, pixels));
    (looking.asked != asked).then(|| {
        looking.asked = asked;
        let small = &looking.small;
        grid::wants(pages, looking.down, area, |page| small.contains_key(&page))
    })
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
