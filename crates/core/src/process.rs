//! Turns source images into upload-ready WebP pages, like the web app's worker
//! with compression on.

mod budget;
mod priority;

use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

use fast_image_resize as fir;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use tokio_util::sync::CancellationToken;

use crate::error::{Error, PageFailure, Result};
use crate::events::{Event, Events};
use crate::pages::PageFile;
use crate::rules::{ImageRules, JPEG, PNG, PageMeta, WEBP, check_page, plan_page};
pub(crate) use budget::Budget;
pub(crate) use priority::LowPriority;

pub(crate) const MAX_INPUT_PIXELS: u64 = 400_000_000;
/// 400 megapixels at 4 bytes; more only comes from 16-bit pictures.
pub(crate) const MAX_DECODED_BYTES: u64 = MAX_INPUT_PIXELS * 4;
pub(crate) const WEBP_MAX_SIDE: u32 = 16_383;

#[derive(Debug, Clone)]
pub struct ProcessOptions {
    pub threads: usize,
    /// Cap on decoded bytes held at once.
    pub memory_budget: u64,
    /// WebP quality; the website's own when `None`.
    pub quality: Option<u8>,
}

impl Default for ProcessOptions {
    fn default() -> Self {
        Self {
            threads: num_cpus::get_physical().saturating_sub(1).clamp(1, 8),
            memory_budget: 512 * 1024 * 1024,
            quality: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OutputPage {
    /// Name of the source file this page was cut from.
    pub source: String,
    pub path: PathBuf,
    pub content_type: &'static str,
    pub size: u64,
    pub width: u32,
    pub height: u32,
}

/// Why one source file failed: the file itself, or something that stops the run.
pub(crate) enum Failure {
    Page(String),
    Fatal(Error),
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Self::Fatal(Error::Io(error))
    }
}

/// The qualities to encode a page at until it fits the size limit: the chosen
/// one, then lower ones, down to 68 or two steps below a choice near that.
fn quality_steps(quality: f64) -> impl Iterator<Item = f64> {
    const STEP: f64 = 7.0;
    let lowest = (quality - 2.0 * STEP).clamp(0.0, 68.0);
    std::iter::successors(Some(quality), move |&last| {
        (last > lowest).then(|| (last - STEP).max(lowest))
    })
}

struct Job<'a> {
    rules: &'a ImageRules,
    quality: f64,
    out_dir: &'a Path,
    budget: Budget,
    cancel: &'a CancellationToken,
}

/// Writes the pages of every source into `out_dir` and returns them in reading
/// order. Fails as a whole when any source fails.
pub fn process_pages(
    sources: &[PageFile],
    rules: &ImageRules,
    out_dir: &Path,
    options: &ProcessOptions,
    cancel: &CancellationToken,
    events: &Events,
) -> Result<Vec<OutputPage>> {
    let job = Job {
        rules,
        quality: options.quality.map_or(rules.webp_quality, f64::from),
        out_dir,
        budget: Budget::new(options.memory_budget),
        cancel,
    };
    let next = AtomicUsize::new(0);
    let done = Mutex::new(0);
    let stop = AtomicBool::new(false);
    let results = Mutex::new(Vec::new());

    std::thread::scope(|scope| {
        for _ in 0..options.threads.clamp(1, sources.len().max(1)) {
            scope.spawn(|| {
                while !stop.load(SeqCst) && !cancel.is_cancelled() {
                    let index = next.fetch_add(1, SeqCst);
                    let Some(source) = sources.get(index) else {
                        break;
                    };
                    let result = catch_unwind(AssertUnwindSafe(|| job.one(index, source)))
                        .unwrap_or_else(|_| {
                            Err(Failure::Page("Gagal memproses gambar ini.".into()))
                        });
                    if matches!(result, Err(Failure::Fatal(_))) {
                        stop.store(true, SeqCst);
                    }
                    lock(&results).push((index, result));
                    // Held while reporting so the counts arrive in order.
                    let mut done = lock(&done);
                    *done += 1;
                    events(Event::PageProcessed {
                        done: *done,
                        total: sources.len(),
                        file: source.name.clone(),
                    });
                }
            });
        }
    });

    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let mut results = results.into_inner().unwrap_or_else(|e| e.into_inner());
    results.sort_by_key(|(index, _)| *index);
    let mut pages = Vec::new();
    let mut failed = Vec::new();
    for (index, result) in results {
        match result {
            Ok(mut outputs) => pages.append(&mut outputs),
            Err(Failure::Page(reason)) => failed.push(PageFailure {
                file: sources[index].name.clone(),
                reason,
            }),
            Err(Failure::Fatal(error)) => return Err(error),
        }
    }
    if !failed.is_empty() {
        return Err(Error::Pages(failed));
    }
    Ok(pages)
}

/// Copies the pages of a backup as they are, when the website would take every
/// one without compression. `None` when some page has to be converted, or when
/// all of them are upload-ready anyway.
pub(crate) fn keep_pages(
    sources: &[PageFile],
    rules: &ImageRules,
    out_dir: &Path,
    cancel: &CancellationToken,
    events: &Events,
) -> Result<Option<Vec<OutputPage>>> {
    let mut checked = Vec::with_capacity(sources.len());
    let mut ready = true;
    for source in sources {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let Ok(data) = std::fs::read(&source.path) else {
            return Ok(None);
        };
        let format = image::guess_format(&data).ok();
        let (mime, extension) = match format {
            Some(ImageFormat::Jpeg) => (JPEG, "jpg"),
            Some(ImageFormat::Png) => (PNG, "png"),
            Some(ImageFormat::WebP) if !is_animated_webp(&data) => (WEBP, "webp"),
            _ => return Ok(None),
        };
        let Some(format) = format else {
            return Ok(None);
        };
        let mut reader = ImageReader::with_format(Cursor::new(data.as_slice()), format);
        reader.no_limits();
        let Ok(mut decoder) = reader.into_decoder() else {
            return Ok(None);
        };
        let (width, height) = decoder.dimensions();
        let meta = PageMeta {
            bytes: data.len() as u64,
            format: Some(mime),
            width,
            height,
        };
        let upright = decoder
            .orientation()
            .is_ok_and(|o| o == Orientation::NoTransforms);
        if !upright || !check_page(&meta, rules, false).is_empty() {
            return Ok(None);
        }
        ready &= check_page(&meta, rules, true).is_empty();
        checked.push((source, mime, extension, width, height));
    }
    if ready {
        return Ok(None);
    }
    let mut pages = Vec::with_capacity(checked.len());
    for (index, (source, content_type, extension, width, height)) in checked.into_iter().enumerate()
    {
        let path = out_dir.join(format!("{index:04}-000.{extension}"));
        let size = std::fs::copy(&source.path, &path)?;
        pages.push(OutputPage {
            source: source.name.clone(),
            path,
            content_type,
            size,
            width,
            height,
        });
        events(Event::PageProcessed {
            done: index + 1,
            total: sources.len(),
            file: source.name.clone(),
        });
    }
    Ok(Some(pages))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn unreadable<E>(_: E) -> Failure {
    Failure::Page(
        "File tidak bisa dibaca sebagai gambar (rusak atau format tidak didukung).".into(),
    )
}

impl Job<'_> {
    fn one(
        &self,
        index: usize,
        source: &PageFile,
    ) -> std::result::Result<Vec<OutputPage>, Failure> {
        let data = std::fs::read(&source.path).map_err(|_| {
            Failure::Page("File tidak bisa dibuka. Cek apakah masih ada di foldernya.".into())
        })?;
        let format = image::guess_format(&data).map_err(unreadable)?;
        let mime = match format {
            ImageFormat::Jpeg => JPEG,
            ImageFormat::Png => PNG,
            ImageFormat::WebP => WEBP,
            _ => return Err(unreadable(())),
        };
        if is_animated_webp(&data) {
            return Err(Failure::Page(
                "Gambar animasi tidak bisa dipakai. Simpan sebagai gambar biasa dulu.".into(),
            ));
        }

        let mut reader = ImageReader::with_format(Cursor::new(data.as_slice()), format);
        // The pixel check below replaces the decoder's own allocation limit.
        reader.no_limits();
        let mut decoder = reader.into_decoder().map_err(unreadable)?;
        let (raw_width, raw_height) = decoder.dimensions();
        let pixels = u64::from(raw_width) * u64::from(raw_height);
        if pixels > MAX_INPUT_PIXELS {
            return Err(Failure::Page(format!(
                "Gambar terlalu besar ({raw_width}×{raw_height}, lebih dari 400 megapiksel). Kecilkan dulu."
            )));
        }
        if decoder.total_bytes() > MAX_DECODED_BYTES {
            return Err(Failure::Page(
                "Gambar 16-bit ini terlalu besar. Simpan sebagai 8-bit atau kecilkan dulu.".into(),
            ));
        }
        let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        let turned = matches!(
            orientation,
            Orientation::Rotate90
                | Orientation::Rotate270
                | Orientation::Rotate90FlipH
                | Orientation::Rotate270FlipH
        );
        let (width, height) = if turned {
            (raw_height, raw_width)
        } else {
            (raw_width, raw_height)
        };
        let span = source.span(height);
        let (width, height) = source.used((width, height));
        let plan = plan_page(width, height, mime, data.len() as u64, self.rules, true)
            .map_err(Failure::Page)?;
        let passthrough =
            plan.passthrough && orientation == Orientation::NoTransforms && source.part.is_none();

        let has_alpha = decoder.color_type().has_alpha();
        let mut estimate = decoder.total_bytes().max(pixels * 4);
        if orientation != Orientation::NoTransforms {
            estimate += pixels * 4;
        }
        if (plan.width, plan.height) != (width, height) {
            let resized = u64::from(plan.width) * u64::from(plan.height) * 4;
            // Premultiplying alpha needs a second copy of the source.
            estimate += resized + if has_alpha { pixels * 4 } else { 0 };
        }
        let Some(_permit) = self.budget.acquire(estimate, self.cancel) else {
            return Err(Failure::Fatal(Error::Cancelled));
        };

        // Decoded even when passing through, so a damaged file is caught here.
        let mut image = DynamicImage::from_decoder(decoder).map_err(unreadable)?;
        // Asking for less than usual is asking for smaller files, WebP or not.
        let smaller = passthrough && self.quality < self.rules.webp_quality;
        if passthrough && !smaller {
            drop(image);
            let page = self.write(index, 0, source, plan.width, plan.height, &data)?;
            return Ok(vec![page]);
        }
        let original = smaller.then_some(data);
        image.apply_orientation(orientation);
        let (mut pixels, layout) = into_pixels(image);
        if source.part.is_some() {
            let row = width as usize * layout.bytes_per_pixel();
            pixels.truncate(span.1 as usize * row);
            pixels.drain(..span.0 as usize * row);
        }
        let pixels = if (plan.width, plan.height) == (width, height) {
            pixels
        } else {
            resize(pixels, layout, (width, height), (plan.width, plan.height))?
        };

        let stride = plan.width as usize * layout.bytes_per_pixel();
        let mut outputs = Vec::with_capacity(plan.rects.len());
        for (slice, rect) in plan.rects.iter().enumerate() {
            if self.cancel.is_cancelled() {
                return Err(Failure::Fatal(Error::Cancelled));
            }
            if plan.width > WEBP_MAX_SIDE || rect.height > WEBP_MAX_SIDE {
                return Err(Failure::Page(format!(
                    "Halaman lebih dari {WEBP_MAX_SIDE}px tidak bisa dijadikan webp."
                )));
            }
            let rows = &pixels[rect.top as usize * stride..][..rect.height as usize * stride];
            let encoder = webp::Encoder::new(rows, layout.webp(), plan.width, rect.height);
            let encoded = self.encode_to_fit(&encoder)?;
            let page = match &original {
                Some(data) if data.len() <= encoded.len() => data.as_slice(),
                _ => &encoded,
            };
            outputs.push(self.write(index, slice, source, plan.width, rect.height, page)?);
        }
        Ok(outputs)
    }

    /// At the chosen quality, or the first lower one that fits the size limit.
    fn encode_to_fit(
        &self,
        encoder: &webp::Encoder<'_>,
    ) -> std::result::Result<webp::WebPMemory, Failure> {
        let limit = self.rules.max_bytes.compressed;
        let mut size = 0;
        let mut tried = self.quality;
        for quality in quality_steps(self.quality) {
            if self.cancel.is_cancelled() {
                return Err(Failure::Fatal(Error::Cancelled));
            }
            let encoded = encoder
                .encode_simple(false, quality as f32)
                .map_err(|_| Failure::Page("Gagal mengubah gambar ke webp.".into()))?;
            if encoded.len() as u64 <= limit {
                return Ok(encoded);
            }
            (size, tried) = (encoded.len(), quality);
        }
        Err(Failure::Page(format!(
            "Ukuran {:.1} MB melebihi batas {:.1} MB, padahal kualitasnya sudah diturunkan ke {tried}. Kecilkan lebar gambarnya, lalu coba lagi.",
            size as f64 / 1e6,
            limit as f64 / 1e6,
        )))
    }

    fn write(
        &self,
        index: usize,
        slice: usize,
        source: &PageFile,
        width: u32,
        height: u32,
        data: &[u8],
    ) -> std::result::Result<OutputPage, Failure> {
        let meta = PageMeta {
            bytes: data.len() as u64,
            format: Some(WEBP),
            width,
            height,
        };
        if let Some(violation) = check_page(&meta, self.rules, true).first() {
            return Err(Failure::Page(violation.message.clone()));
        }
        let path = self.out_dir.join(format!("{index:04}-{slice:03}.webp"));
        std::fs::write(&path, data)?;
        Ok(OutputPage {
            source: source.name.clone(),
            path,
            content_type: WEBP,
            size: data.len() as u64,
            width,
            height,
        })
    }
}

fn is_animated_webp(data: &[u8]) -> bool {
    data.len() > 20 && &data[..4] == b"RIFF" && &data[8..16] == b"WEBPVP8X" && data[20] & 0x02 != 0
}

#[derive(Clone, Copy)]
pub(crate) enum Layout {
    Rgb,
    Rgba,
}

impl Layout {
    pub(crate) fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }

    pub(crate) fn webp(self) -> webp::PixelLayout {
        match self {
            Self::Rgb => webp::PixelLayout::Rgb,
            Self::Rgba => webp::PixelLayout::Rgba,
        }
    }
}

/// 8-bit RGB, or RGBA only when some pixel is actually see-through.
pub(crate) fn into_pixels(image: DynamicImage) -> (Vec<u8>, Layout) {
    if !image.color().has_alpha() {
        return (image.into_rgb8().into_raw(), Layout::Rgb);
    }
    let rgba = image.into_rgba8();
    if rgba.pixels().all(|p| p[3] == u8::MAX) {
        let rgb = DynamicImage::ImageRgba8(rgba).into_rgb8();
        (rgb.into_raw(), Layout::Rgb)
    } else {
        (rgba.into_raw(), Layout::Rgba)
    }
}

pub(crate) fn resize(
    pixels: Vec<u8>,
    layout: Layout,
    from: (u32, u32),
    to: (u32, u32),
) -> std::result::Result<Vec<u8>, Failure> {
    let failed = |_| Failure::Page("Gagal mengecilkan gambar.".to_string());
    let kind = match layout {
        Layout::Rgb => fir::PixelType::U8x3,
        Layout::Rgba => fir::PixelType::U8x4,
    };
    let source = fir::images::Image::from_vec_u8(from.0, from.1, pixels, kind)
        .map_err(|e| failed(e.to_string()))?;
    let mut target = fir::images::Image::new(to.0, to.1, kind);
    // Alpha is premultiplied around the convolution by default.
    let options = fir::ResizeOptions::new()
        .resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::Lanczos3));
    fir::Resizer::new()
        .resize(&source, &mut target, &options)
        .map_err(|e| failed(e.to_string()))?;
    Ok(target.into_vec())
}

#[cfg(test)]
mod tests;
