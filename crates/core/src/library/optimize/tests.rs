use super::*;
use crate::test_images::{jpeg, png, webp, with_orientation};

fn run(data: &[u8], rules: &ImageRules) -> Converted {
    let budget = Budget::new(1 << 30);
    convert(
        data,
        rules,
        &OptimizeSettings::default(),
        &budget,
        &CancellationToken::new(),
    )
    .unwrap()
}

/// A PNG far heavier than the same picture as WebP, however it is scaled.
fn noise(width: u32, height: u32) -> Vec<u8> {
    let mut rng = fastrand::Rng::with_seed(1);
    let image =
        image::RgbImage::from_fn(width, height, |_, _| image::Rgb([0; 3].map(|_| rng.u8(..))));
    crate::test_images::encode(image.into(), ImageFormat::Png)
}

fn dimensions(converted: Converted) -> (u32, u32) {
    let [size] = slices(converted)[..] else {
        panic!("cut")
    };
    size
}

fn slices(converted: Converted) -> Vec<(u32, u32)> {
    let Converted::Smaller(files) = converted else {
        panic!("{converted:?}")
    };
    let size = |file| {
        let reader = ImageReader::new(Cursor::new(file)).with_guessed_format();
        reader.unwrap().into_dimensions().unwrap()
    };
    files.into_iter().map(size).collect()
}

#[test]
fn keeps_the_size() {
    let rules = ImageRules::default();
    assert_eq!(dimensions(run(&png(400, 800), &rules)), (400, 800));
    assert_eq!(dimensions(run(&jpeg(600, 400), &rules)), (600, 400));
}

#[test]
fn a_long_strip_is_cut_as_uploads_are() {
    let rules = ImageRules::default();
    let strip = slices(run(&png(400, 2000), &rules));
    assert_eq!(strip, [(400, 533), (400, 533), (400, 533), (400, 401)]);
    // As tall as no single WebP can be.
    let long = slices(run(&png(300, 17_000), &rules));
    assert_eq!((long.len(), long[42]), (43, (300, 200)));
    // Scaled first, then cut.
    let narrow = with(|s| s.max_width = 1200);
    let scaled = slices(run_with(&noise(1600, 4000), &narrow));
    assert_eq!(scaled, [(1200, 1600), (1200, 1400)]);
}

#[test]
fn the_slices_are_the_strip() {
    let page = noise(300, 900);
    let lossless = with(|s| {
        s.format = OptimizeFormat::WebpLossless;
        s.quality = 100;
        s.min_saving = 0;
    });
    // Whether it saves anything does not matter here.
    let (budget, cancel) = (Budget::new(1 << 30), CancellationToken::new());
    let cut = shrink(&page, &ImageRules::default(), &lossless, &budget, &cancel).unwrap();
    let Converted::Smaller(files) = cut else {
        panic!("{cut:?}")
    };
    assert_eq!(files.len(), 3);
    let joined: Vec<u8> = files
        .iter()
        .flat_map(|f| image::load_from_memory(f).unwrap().into_rgb8().into_raw())
        .collect();
    let exact = image::load_from_memory(&page).unwrap().into_rgb8();
    assert!(joined == exact.into_raw());
}

#[test]
fn turns_the_picture_as_exif_says() {
    let rotated = with_orientation(jpeg(600, 400), 6);
    assert_eq!(
        dimensions(run(&rotated, &ImageRules::default())),
        (400, 600)
    );
}

#[test]
fn scales_only_what_is_wider_than_allowed() {
    assert_eq!(
        dimensions(run(&noise(3000, 1001), &ImageRules::default())),
        (2500, 834)
    );
}

#[test]
fn leaves_what_cannot_or_should_not_change() {
    let rules = ImageRules::default();
    assert!(matches!(run(&webp(400, 400), &rules), Converted::NotWorth));
    assert!(matches!(
        run(
            &png(17_000, 2),
            &ImageRules {
                max_width: 0.0,
                ..ImageRules::default()
            }
        ),
        Converted::NotWorth
    ));
    assert!(matches!(
        run(b"\x89PNG\r\n\x1a\nrusak", &rules),
        Converted::Unreadable
    ));
    let small_limit = ImageRules {
        max_bytes: crate::rules::PerBytes {
            compressed: 10,
            uncompressed: 10,
        },
        ..rules
    };
    assert!(matches!(
        run(&png(400, 400), &small_limit),
        Converted::NotWorth
    ));
}

#[test]
fn pages_of_one_chapter_stay_within_the_memory_budget() {
    let data = png(500, 500);
    // Room for two decoded pages, not eight.
    let budget = Budget::new(2 * 500 * 500 * 4);
    let cancel = CancellationToken::new();
    let rules = ImageRules::default();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                convert(
                    &data,
                    &rules,
                    &OptimizeSettings::default(),
                    &budget,
                    &cancel,
                )
                .unwrap()
            });
        }
    });
    assert!(budget.peak() > 0 && budget.peak() <= 2 * 500 * 500 * 4);
}

#[test]
fn leaves_animated_pictures_alone() {
    let mut data = png(400, 400);
    assert!(matches!(
        run(&data, &ImageRules::default()),
        Converted::Smaller(_)
    ));
    // Right after the header chunk, which ends at byte 33.
    let animation = b"\0\0\0\x08acTL\0\0\0\x02\0\0\0\0\xf3\x8d\x93\x70";
    data.splice(33..33, animation.iter().copied());
    assert!(matches!(
        run(&data, &ImageRules::default()),
        Converted::NotWorth
    ));
}

fn with(change: impl FnOnce(&mut OptimizeSettings)) -> OptimizeSettings {
    let mut settings = OptimizeSettings {
        grays: 0,
        ..Default::default()
    };
    change(&mut settings);
    settings
}

fn run_with(data: &[u8], settings: &OptimizeSettings) -> Converted {
    let (budget, cancel) = (Budget::new(1 << 30), CancellationToken::new());
    convert(data, &ImageRules::default(), settings, &budget, &cancel).unwrap()
}

fn decoded(converted: Converted) -> image::RgbImage {
    let Converted::Smaller(files) = converted else {
        panic!("{converted:?}")
    };
    assert_eq!(files.len(), 1);
    image::load_from_memory(&files[0]).unwrap().into_rgb8()
}

#[test]
fn a_lower_quality_is_smaller() {
    let page = noise(600, 600);
    let size = |quality| match run_with(&page, &with(|s| s.quality = quality)) {
        Converted::Smaller(files) => files[0].len(),
        other => panic!("{other:?}"),
    };
    assert!(size(40) < size(82));
}

#[test]
fn lossless_changes_no_pixel_until_told_to() {
    let page = png(600, 400);
    let exact = image::load_from_memory(&page).unwrap().into_rgb8();
    let lossless = |quality| {
        with(|s| {
            s.format = OptimizeFormat::WebpLossless;
            s.quality = quality;
            s.min_saving = 0;
        })
    };
    assert_eq!(decoded(run_with(&page, &lossless(100))), exact);
    let page = noise(400, 400);
    let exact = image::load_from_memory(&page).unwrap().into_rgb8();
    let rounded = decoded(run_with(&page, &lossless(30)));
    assert_ne!(rounded, exact);
    let off = |(a, b): (&u8, &u8)| a.abs_diff(*b);
    assert!(rounded.iter().zip(exact.iter()).map(off).max().unwrap() <= 32);
}

#[test]
fn scales_to_the_chosen_width_only_when_wider() {
    let narrow = with(|s| s.max_width = 1200);
    assert_eq!(
        dimensions(run_with(&noise(1600, 2400), &narrow)),
        (1200, 1800)
    );
    assert_eq!(dimensions(run_with(&noise(800, 900), &narrow)), (800, 900));
    // Never past what the website allows.
    let wide = with(|s| s.max_width = 9000);
    assert_eq!(dimensions(run_with(&noise(3000, 300), &wide)), (2500, 250));
}

#[test]
fn the_saving_asked_for_decides() {
    let rules = ImageRules::default();
    let worth = |after, percent| {
        let settings = with(|s| s.min_saving = percent);
        is_worth(1000, &[vec![0; after]], &rules, &settings)
    };
    assert!(worth(750, 25) && !worth(751, 25));
    assert!(worth(900, 10) && !worth(700, 40));
    assert!(worth(999, 0) && !worth(1000, 0));
    // A strip that is cut only has to be smaller.
    let cut = |last| is_worth(1000, &[vec![0; 500], vec![0; last]], &rules, &with(|_| ()));
    assert!(cut(499) && !cut(500));
}

#[test]
fn takes_the_tint_out_of_gray_pages_only() {
    let page = |mark: bool| {
        let image = image::RgbImage::from_fn(300, 300, |x, y| match (mark, x < 30 && y < 30) {
            (true, true) => image::Rgb([220, 30, 30]),
            _ => image::Rgb([(x % 200) as u8 + 20, (x % 200) as u8 + 10, (x % 200) as u8]),
        });
        image.into_raw()
    };
    let mut tinted = page(false);
    assert!(remove_tint(&mut tinted, 3));
    assert!(tinted.chunks(3).all(|p| p[0] == p[1] && p[1] == p[2]));
    let mut colored = page(true);
    assert!(!remove_tint(&mut colored, 3));
    assert_eq!(colored, page(true));
}

/// Dots on a shaded page, as rough as a JPEG leaves them.
fn screentone(tint: [u8; 3]) -> Vec<u8> {
    let mut rng = fastrand::Rng::with_seed(3);
    let page = image::RgbImage::from_fn(600, 800, |x, y| {
        let dot = (x % 8).abs_diff(4) + (y % 8).abs_diff(4) < 1 + y / 200;
        let shade = if dot { 20 } else { 235 } + rng.u8(..8);
        image::Rgb(tint.map(|t| shade.saturating_sub(t)))
    });
    crate::test_images::encode(page.into(), ImageFormat::Png)
}

#[test]
fn fewer_grays_make_a_black_and_white_page_smaller() {
    let page = screentone([0, 4, 10]);
    let usual = run_with(&page, &with(|_| ()));
    let reduced = run_with(&page, &with(|s| s.grays = 16));
    let size = |converted: &Converted| match converted {
        Converted::Smaller(files) => files[0].len(),
        other => panic!("{other:?}"),
    };
    assert!(size(&reduced) * 2 < size(&usual));
    let shades: HashSet<[u8; 3]> = decoded(reduced).pixels().map(|p| p.0).collect();
    assert!(shades.len() <= 16);
    assert!(
        shades
            .iter()
            .all(|[r, g, b]| r == g && g == b && r % 17 == 0)
    );
}

#[test]
fn coloured_pages_keep_their_colours() {
    let page = screentone([0, 60, 120]);
    let plain = decoded(run_with(&page, &with(|_| ())));
    assert_eq!(decoded(run_with(&page, &with(|s| s.grays = 8))), plain);
}

#[test]
fn black_and_white_stay_as_they_are_when_grays_go() {
    for grays in [2, 8, 16, 32, 256] {
        let mut pixels = [[0; 3], [255; 3], [100; 3]].concat();
        reduce_grays(&mut pixels, 3, grays);
        assert_eq!((pixels[0], pixels[3]), (0, 255), "{grays}");
        assert!(pixels[6].abs_diff(100) <= (128 / (grays - 1) + 1) as u8 || grays == 2);
    }
}

#[tokio::test]
async fn the_pace_changes_while_pages_are_converted() {
    let pace = Pace::with(2, 6, false);
    let free = || pace.converting.available_permits();
    assert_eq!(free(), 2);
    pace.set_all(true);
    pace.set_all(true);
    assert_eq!(free(), 6);
    let busy = pace.converting.clone().acquire_many_owned(5).await.unwrap();
    pace.set_all(false);
    tokio::task::yield_now().await;
    drop(busy);
    tokio::task::yield_now().await;
    assert_eq!(free(), 2);
    assert_eq!(Pace::with(8, 4, true).converting.available_permits(), 8);
}
