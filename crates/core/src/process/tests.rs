use super::*;
use crate::no_events;
use crate::pages::list_pages;
use crate::rules::check_page;
use crate::test_images::*;
use std::fs;
use std::path::Path;

struct Run {
    input: tempfile::TempDir,
    output: tempfile::TempDir,
}

impl Run {
    fn new(files: &[(&str, Vec<u8>)]) -> Self {
        let input = tempfile::tempdir().unwrap();
        for (name, data) in files {
            fs::write(input.path().join(name), data).unwrap();
        }
        Self {
            input,
            output: tempfile::tempdir().unwrap(),
        }
    }

    fn go(&self, rules: &ImageRules) -> Result<Vec<OutputPage>> {
        let pages = list_pages(self.input.path())?.pages;
        process_pages(
            &pages,
            rules,
            self.output.path(),
            &ProcessOptions::default(),
            &CancellationToken::new(),
            &no_events(),
        )
    }

    fn run(&self) -> Result<Vec<OutputPage>> {
        self.go(&ImageRules::default())
    }
}

fn decode(path: &Path) -> image::DynamicImage {
    let data = fs::read(path).unwrap();
    image::load_from_memory_with_format(&data, image::ImageFormat::WebP).unwrap()
}

fn sizes(pages: &[OutputPage]) -> Vec<(u32, u32)> {
    pages.iter().map(|p| (p.width, p.height)).collect()
}

fn failures(result: Result<Vec<OutputPage>>) -> Vec<PageFailure> {
    match result {
        Err(Error::Pages(list)) => list,
        other => panic!("expected page failures, got {other:?}"),
    }
}

#[test]
fn converts_and_slices_in_source_order_and_every_output_is_valid() {
    let run = Run::new(&[("10.png", png(400, 1600)), ("2.jpg", jpeg(600, 800))]);
    let pages = run.run().unwrap();
    assert_eq!(
        sizes(&pages),
        [(600, 800), (400, 533), (400, 533), (400, 533), (400, 1)]
    );
    assert_eq!(pages[0].source, "2.jpg");
    assert_eq!(pages[4].source, "10.png");
    for page in &pages {
        let data = fs::read(&page.path).unwrap();
        assert_eq!(data.len() as u64, page.size);
        let decoded = decode(&page.path);
        assert_eq!(
            (decoded.width(), decoded.height()),
            (page.width, page.height)
        );
        let meta = PageMeta {
            bytes: page.size,
            format: Some(page.content_type),
            width: page.width,
            height: page.height,
        };
        assert!(check_page(&meta, &ImageRules::default(), true).is_empty());
    }
}

#[test]
fn format_comes_from_the_content() {
    let run = Run::new(&[("1.jpg", png(400, 400))]);
    let pages = run.run().unwrap();
    assert_eq!(pages[0].content_type, WEBP);
    decode(&pages[0].path);
}

#[test]
fn slices_keep_their_rows() {
    // Red above the cut, blue below it.
    let cut = 533;
    let image = image::RgbImage::from_fn(400, 1000, |_, y| {
        image::Rgb(if y < cut { [255, 0, 0] } else { [0, 0, 255] })
    });
    let run = Run::new(&[("1.png", encode(image.into(), image::ImageFormat::Png))]);
    let pages = run.run().unwrap();
    let top = decode(&pages[0].path).to_rgb8();
    let bottom = decode(&pages[1].path).to_rgb8();
    assert!(top.get_pixel(200, 500)[0] > 200);
    assert!(bottom.get_pixel(200, 30)[2] > 200);
}

#[test]
fn applies_exif_orientation() {
    // Stored 600x400 with the left half red; orientation 6 turns it upright.
    let image = image::RgbImage::from_fn(600, 400, |x, _| {
        image::Rgb(if x < 300 { [255, 0, 0] } else { [0, 0, 255] })
    });
    let data = with_orientation(encode(image.into(), image::ImageFormat::Jpeg), 6);
    let run = Run::new(&[("1.jpg", data)]);
    let pages = run.run().unwrap();
    assert_eq!(sizes(&pages), [(400, 600)]);
    let out = decode(&pages[0].path).to_rgb8();
    assert!(out.get_pixel(200, 100)[0] > 200);
    assert!(out.get_pixel(200, 500)[2] > 200);
}

#[test]
fn a_valid_webp_passes_through_byte_for_byte() {
    let data = webp(800, 1200);
    let run = Run::new(&[("1.webp", data.clone())]);
    let pages = run.run().unwrap();
    assert_eq!(fs::read(&pages[0].path).unwrap(), data);
}

#[test]
fn a_webp_that_needs_changes_is_encoded_again() {
    let run = Run::new(&[("1.webp", webp(400, 1000))]);
    let pages = run.run().unwrap();
    assert_eq!(sizes(&pages), [(400, 533), (400, 467)]);
}

#[test]
fn downscales_wide_pages() {
    let run = Run::new(&[("1.png", png(3000, 1500))]);
    let pages = run.run().unwrap();
    assert_eq!(sizes(&pages), [(2500, 1250)]);
    assert_eq!(decode(&pages[0].path).width(), 2500);
}

#[test]
fn keeps_transparency_only_where_there_is_some() {
    let see_through = image::RgbaImage::from_pixel(3000, 600, image::Rgba([10, 200, 10, 0]));
    let opaque = image::RgbaImage::from_pixel(400, 400, image::Rgba([10, 200, 10, 255]));
    let run = Run::new(&[
        ("1.png", encode(see_through.into(), image::ImageFormat::Png)),
        ("2.png", encode(opaque.into(), image::ImageFormat::Png)),
    ]);
    let pages = run.run().unwrap();
    assert!(decode(&pages[0].path).color().has_alpha());
    assert!(!decode(&pages[1].path).color().has_alpha());
}

#[test]
fn accepts_grayscale_and_16_bit() {
    let gray = image::GrayImage::from_pixel(400, 400, image::Luma([120]));
    let deep = image::ImageBuffer::from_pixel(400, 400, image::Rgb([30_000u16, 100, 100]));
    let run = Run::new(&[
        ("1.png", encode(gray.into(), image::ImageFormat::Png)),
        (
            "2.png",
            encode(
                image::DynamicImage::ImageRgb16(deep),
                image::ImageFormat::Png,
            ),
        ),
    ]);
    assert_eq!(run.run().unwrap().len(), 2);
}

#[test]
fn reports_every_bad_file_by_name() {
    let run = Run::new(&[
        ("1.jpg", jpeg(600, 800)),
        ("2.jpg", b"not an image".to_vec()),
        ("3.png", png(200, 400)),
        ("4.png", huge_png_header(30_000, 30_000, 8)),
        ("5.webp", animated_webp()),
        ("6.png", png(400, 400)[..60].to_vec()),
        ("7.png", huge_png_header(20_000, 20_000, 16)),
    ]);
    let failed = failures(run.run());
    let files: Vec<&str> = failed.iter().map(|f| f.file.as_str()).collect();
    assert_eq!(
        files,
        ["2.jpg", "3.png", "4.png", "5.webp", "6.png", "7.png"]
    );
    assert!(failed[1].reason.contains("300px"));
    assert!(failed[2].reason.contains("megapiksel"));
    assert!(failed[3].reason.contains("animasi"));
    assert!(failed[5].reason.contains("16-bit"));
}

#[test]
fn an_output_over_the_byte_limit_is_a_failure() {
    let mut rules = ImageRules::default();
    rules.max_bytes.compressed = 100;
    let failed = failures(Run::new(&[("1.jpg", jpeg(600, 800))]).go(&rules));
    assert!(failed[0].reason.contains("melebihi batas"), "{failed:?}");
}

#[test]
fn a_tiny_memory_budget_still_finishes() {
    let files: Vec<(String, Vec<u8>)> = (0..6)
        .map(|i| (format!("{i}.png"), png(400, 400)))
        .collect();
    let run = Run::new(
        &files
            .iter()
            .map(|(n, d)| (n.as_str(), d.clone()))
            .collect::<Vec<_>>(),
    );
    let pages = list_pages(run.input.path()).unwrap().pages;
    let options = ProcessOptions {
        threads: 4,
        memory_budget: 1,
    };
    let done = process_pages(
        &pages,
        &ImageRules::default(),
        run.output.path(),
        &options,
        &CancellationToken::new(),
        &no_events(),
    )
    .unwrap();
    assert_eq!(done.len(), 6);
}

#[test]
fn cancel_stops_the_run() {
    let run = Run::new(&[("1.jpg", jpeg(600, 800)), ("2.jpg", jpeg(600, 800))]);
    let pages = list_pages(run.input.path()).unwrap().pages;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = process_pages(
        &pages,
        &ImageRules::default(),
        run.output.path(),
        &ProcessOptions::default(),
        &cancel,
        &no_events(),
    );
    assert!(matches!(result, Err(Error::Cancelled)));
}

#[test]
fn an_unwritable_output_directory_is_an_io_error() {
    let run = Run::new(&[("1.jpg", jpeg(600, 800))]);
    let pages = list_pages(run.input.path()).unwrap().pages;
    let result = process_pages(
        &pages,
        &ImageRules::default(),
        &run.output.path().join("missing"),
        &ProcessOptions::default(),
        &CancellationToken::new(),
        &no_events(),
    );
    assert!(matches!(result, Err(Error::Io(_))));
}
