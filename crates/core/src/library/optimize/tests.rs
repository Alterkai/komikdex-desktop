use super::*;
use crate::test_images::{jpeg, png, webp, with_orientation};

fn run(data: &[u8], rules: &ImageRules) -> Converted {
    let budget = Budget::new(1 << 30);
    convert(data, rules, &budget, &CancellationToken::new()).unwrap()
}

/// A PNG far heavier than the same picture as WebP, however it is scaled.
fn noise(width: u32, height: u32) -> Vec<u8> {
    let mut rng = fastrand::Rng::with_seed(1);
    let image =
        image::RgbImage::from_fn(width, height, |_, _| image::Rgb([0; 3].map(|_| rng.u8(..))));
    crate::test_images::encode(image.into(), ImageFormat::Png)
}

fn dimensions(converted: Converted) -> (u32, u32) {
    let Converted::Smaller(data) = converted else {
        panic!("{converted:?}")
    };
    ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .unwrap()
        .into_dimensions()
        .unwrap()
}

#[test]
fn keeps_the_size_and_never_slices() {
    let rules = ImageRules::default();
    assert_eq!(dimensions(run(&png(400, 2000), &rules)), (400, 2000));
    assert_eq!(dimensions(run(&jpeg(600, 400), &rules)), (600, 400));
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
    assert!(matches!(run(&png(1, 17_000), &rules), Converted::NotWorth));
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
            scope.spawn(|| convert(&data, &rules, &budget, &cancel).unwrap());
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
