//! Same cases as the backend `image-rules.spec.ts` and frontend `image-rules.test.ts`.
use super::*;
use serde::Deserialize;
use serde_json::Value;

/// Copied unchanged between the KomikDex repositories.
const SHARED: &str = include_str!("../../../../shared/rules.json");

fn shared(key: &str) -> Value {
    serde_json::from_str::<Value>(SHARED).unwrap()[key].take()
}

fn rules() -> ImageRules {
    ImageRules::default()
}

fn page(bytes: u64, format: Option<&str>, width: u32, height: u32) -> PageMeta<'_> {
    PageMeta {
        bytes,
        format,
        width,
        height,
    }
}

fn ok_page<'a>() -> PageMeta<'a> {
    page(500_000, Some(WEBP), 1000, 1500)
}

fn codes(meta: PageMeta, compressed: bool) -> Vec<ViolationCode> {
    check_page(&meta, &rules(), compressed)
        .into_iter()
        .map(|v| v.code)
        .collect()
}

fn rect(top: u32, height: u32) -> SliceRect {
    SliceRect { top, height }
}

#[test]
fn defaults_mirror_server_and_unknown_fields_are_ignored() {
    let json = r#"{"version":"abc","formats":{"compressed":["image/webp"],
        "uncompressed":["image/jpeg","image/png","image/webp"]},
        "maxBytes":{"compressed":3000000,"uncompressed":8000000},"maxAspectRatio":2,
        "sliceHeightRatio":1.3333333333333333,"minWidth":300,"maxWidth":2500,
        "maxPixels":12500000,"webpQuality":82,"commentImages":{"maxBytes":1},"new":true}"#;
    let parsed: ImageRules = serde_json::from_str(json).unwrap();
    assert_eq!(
        parsed,
        ImageRules {
            version: "abc".into(),
            ..rules()
        }
    );
}

#[test]
fn keeps_a_page_whole_up_to_exactly_the_ratio_limit() {
    assert_eq!(compute_slice_rects(1000, 2000, &rules()), [rect(0, 2000)]);
}

#[test]
fn slices_a_strip_just_over_the_limit() {
    assert_eq!(
        compute_slice_rects(1000, 2001, &rules()),
        [rect(0, 1333), rect(1333, 668)]
    );
}

#[test]
fn covers_a_long_strip_exactly() {
    let rects = compute_slice_rects(800, 30_000, &rules());
    let max = 1066;
    assert_eq!(rects.len(), 30_000usize.div_ceil(max));
    assert!(
        rects[..rects.len() - 1]
            .iter()
            .all(|r| r.height == max as u32)
    );
    assert_eq!(rects.iter().map(|r| r.height).sum::<u32>(), 30_000);
    assert!(
        rects
            .iter()
            .enumerate()
            .all(|(i, r)| r.top == (i * max) as u32)
    );
}

#[test]
fn never_produces_a_slice_over_the_ratio() {
    for (w, h) in [(720, 20_000), (1080, 2161), (1, 50)] {
        for r in compute_slice_rects(w, h, &rules()) {
            assert!(f64::from(r.height) / f64::from(w) <= 2.0);
        }
    }
}

#[test]
fn returns_the_whole_image_when_it_cannot_be_sliced() {
    assert_eq!(compute_slice_rects(0, 500, &rules()), [rect(0, 500)]);
}

#[test]
fn accepts_valid_pages() {
    assert!(codes(ok_page(), true).is_empty());
    assert!(codes(page(500_000, Some(WEBP), 1000, 2000), true).is_empty());
}

#[test]
fn rejects_a_too_tall_page() {
    assert_eq!(
        codes(page(500_000, Some(WEBP), 1000, 2001), true),
        [ViolationCode::RatioExceeded]
    );
}

#[test]
fn applies_per_mode_formats_and_byte_limits() {
    let jpeg = page(500_000, Some(JPEG), 1000, 1500);
    assert_eq!(codes(jpeg, true), [ViolationCode::BadFormat]);
    assert!(codes(jpeg, false).is_empty());
    for format in [None, Some("image/gif"), Some("image/avif")] {
        for compressed in [true, false] {
            assert_eq!(
                codes(page(500_000, format, 1000, 1500), compressed),
                [ViolationCode::BadFormat]
            );
        }
    }
    assert_eq!(
        codes(page(3_000_001, Some(WEBP), 1000, 1500), true),
        [ViolationCode::TooLarge]
    );
    assert!(codes(page(3_000_000, Some(WEBP), 1000, 1500), true).is_empty());
    assert!(codes(page(3_000_001, Some(PNG), 1000, 1500), false).is_empty());
    assert_eq!(
        codes(page(8_000_001, Some(PNG), 1000, 1500), false),
        [ViolationCode::TooLarge]
    );
}

#[test]
fn rejects_empty_files_and_bad_dimensions() {
    assert_eq!(
        codes(page(0, Some(WEBP), 1000, 1500), true),
        [ViolationCode::Empty]
    );
    for (w, h) in [(0, 1500), (1000, 0)] {
        assert_eq!(
            codes(page(500_000, Some(WEBP), w, h), true),
            [ViolationCode::InvalidDimensions]
        );
    }
}

#[test]
fn enforces_width_bounds_and_pixel_budget() {
    assert_eq!(
        codes(page(1, Some(WEBP), 299, 400), true),
        [ViolationCode::TooNarrow]
    );
    assert!(codes(page(1, Some(WEBP), 2501, 2500), true).contains(&ViolationCode::TooWide));
    let tight = ImageRules {
        max_pixels: 1_000_000.0,
        ..rules()
    };
    let found = check_page(&page(1, Some(WEBP), 1000, 1001), &tight, true);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].code, ViolationCode::TooManyPixels);
}

#[test]
fn reports_every_violation_with_a_message() {
    let found = check_page(&page(9_000_000, None, 4000, 9000), &rules(), true);
    assert_eq!(found.len(), 5);
    assert!(found.iter().all(|v| !v.message.is_empty()));
    assert!(found.iter().any(|v| v.message.contains("12.500.000")));
}

fn plan(w: u32, h: u32, mime: &str, size: u64, rules: &ImageRules, compress: bool) -> PagePlan {
    plan_page(w, h, mime, size, rules, compress).unwrap()
}

#[test]
fn passes_a_valid_webp_through() {
    let p = plan(1000, 1500, WEBP, 500_000, &rules(), true);
    assert_eq!(
        p,
        PagePlan {
            passthrough: true,
            width: 1000,
            height: 1500,
            rects: vec![rect(0, 1500)],
            output_type: OutputType::Webp
        }
    );
}

#[test]
fn reencodes_jpeg_and_oversized_webp() {
    let p = plan(1000, 1500, JPEG, 500_000, &rules(), true);
    assert!(!p.passthrough && p.rects.len() == 1 && p.output_type == OutputType::Webp);
    assert!(!plan(1000, 1500, WEBP, 3_000_001, &rules(), true).passthrough);
}

#[test]
fn slices_a_tall_strip() {
    let p = plan(1000, 4000, PNG, 500_000, &rules(), true);
    let heights: Vec<u32> = p.rects.iter().map(|r| r.height).collect();
    assert_eq!(heights, [1333, 1333, 1333, 1]);
}

#[test]
fn downscales_wide_pages_then_slices() {
    let p = plan(5000, 20_000, PNG, 500_000, &rules(), true);
    assert_eq!((p.passthrough, p.width, p.height), (false, 2500, 10_000));
    for r in &p.rects {
        assert!(f64::from(r.height) / f64::from(p.width) <= 2.0);
        assert!(u64::from(p.width) * u64::from(r.height) <= 12_500_000);
    }
}

#[test]
fn caps_width_to_the_pixel_budget() {
    let tight = ImageRules {
        max_pixels: 2_000_000.0,
        ..rules()
    };
    assert_eq!(plan(2400, 2400, PNG, 500_000, &tight, true).width, 1000);
}

#[test]
fn uncompressed_keeps_originals_or_emits_png() {
    let keep = plan(1000, 1500, JPEG, 500_000, &rules(), false);
    assert!(keep.passthrough && keep.output_type == OutputType::Jpeg);
    let cut = plan(1000, 4000, JPEG, 500_000, &rules(), false);
    assert!(!cut.passthrough && cut.output_type == OutputType::Png);
}

#[test]
fn refuses_narrow_pages() {
    let err = plan_page(200, 400, WEBP, 500_000, &rules(), true).unwrap_err();
    assert!(err.contains("300px"));
}

#[test]
fn every_planned_output_passes_check_page() {
    let rules = rules();
    let sizes = [
        300, 301, 719, 800, 1000, 1080, 2400, 2500, 2501, 3333, 5000, 9999,
    ];
    let heights = [1, 300, 1500, 2160, 2161, 3334, 5001, 15_000, 30_000, 65_535];
    for w in sizes {
        for h in heights {
            let p = plan(w, h, PNG, 1_000, &rules, true);
            assert_eq!(p.rects.iter().map(|r| r.height).sum::<u32>(), p.height);
            for r in &p.rects {
                let meta = page(1_000, Some(p.output_type.mime()), p.width, r.height);
                // Downscaling very short strips can legitimately round to 1px high.
                let found = check_page(&meta, &rules, true);
                assert!(found.is_empty(), "{w}x{h} -> {r:?}: {found:?}");
            }
        }
    }
}

#[test]
fn defaults_match_the_shared_file() {
    let mut expected = shared("imageRules");
    // Names the defaults themselves; not a rule.
    expected["version"] = "default".into();
    let expected: ImageRules = serde_json::from_value(expected).unwrap();
    assert_eq!(
        rules(),
        expected,
        "ImageRules::default() vs shared/rules.json"
    );
}

#[test]
fn shared_slice_cases() {
    #[derive(Deserialize)]
    struct Case {
        width: u32,
        height: u32,
        expected: Vec<Rect>,
    }
    #[derive(Deserialize)]
    struct Rect {
        top: u32,
        height: u32,
    }
    let cases: Vec<Case> = serde_json::from_value(shared("sliceCases")).unwrap();
    assert!(!cases.is_empty());
    let failed: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            let got = compute_slice_rects(case.width, case.height, &rules());
            let want: Vec<SliceRect> = case
                .expected
                .iter()
                .map(|r| rect(r.top, r.height))
                .collect();
            (got != want)
                .then(|| format!("{}x{}: got {got:?}, want {want:?}", case.width, case.height))
        })
        .collect();
    assert!(failed.is_empty(), "sliceCases:\n{}", failed.join("\n"));
}

#[test]
fn shared_page_cases() {
    #[derive(Deserialize)]
    struct Case {
        name: String,
        bytes: u64,
        format: Option<String>,
        width: u32,
        height: u32,
        compressed: bool,
        expected: Vec<String>,
    }
    let cases: Vec<Case> = serde_json::from_value(shared("pageCases")).unwrap();
    assert!(!cases.is_empty());
    let failed: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            let meta = page(case.bytes, case.format.as_deref(), case.width, case.height);
            let got: Vec<&str> = codes(meta, case.compressed)
                .into_iter()
                .map(shared_code)
                .collect();
            (got != case.expected)
                .then(|| format!("{:?}: got {got:?}, want {:?}", case.name, case.expected))
        })
        .collect();
    assert!(failed.is_empty(), "pageCases:\n{}", failed.join("\n"));
}

/// How the shared file spells a code.
fn shared_code(code: ViolationCode) -> &'static str {
    match code {
        ViolationCode::Empty => "EMPTY",
        ViolationCode::TooLarge => "TOO_LARGE",
        ViolationCode::BadFormat => "BAD_FORMAT",
        ViolationCode::InvalidDimensions => "INVALID_DIMENSIONS",
        ViolationCode::TooNarrow => "TOO_NARROW",
        ViolationCode::TooWide => "TOO_WIDE",
        ViolationCode::RatioExceeded => "RATIO_EXCEEDED",
        ViolationCode::TooManyPixels => "TOO_MANY_PIXELS",
    }
}
