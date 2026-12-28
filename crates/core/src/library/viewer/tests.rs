use super::*;
use crate::test_images::{jpeg, png, with_orientation};

#[test]
fn pages_are_listed_in_the_order_of_an_upload_with_their_sizes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("10.png"), png(40, 20)).unwrap();
    std::fs::write(dir.path().join("2.jpg"), with_orientation(jpeg(30, 10), 6)).unwrap();
    std::fs::write(dir.path().join("3.png"), b"rusak").unwrap();
    let pages = folder_pages(dir.path(), None).unwrap();
    let names: Vec<_> = pages.iter().map(|p| p.view.name.as_str()).collect();
    assert_eq!(names, ["2.jpg", "3.png", "10.png"]);
    assert_eq!(pages[0].view.size, Some((10, 30)), "turned upright");
    assert_eq!(pages[1].view.problem.as_deref(), Some(UNREADABLE));
    let part = scaled(&png(100, 50), Some((10, Some(30))), 900).unwrap();
    assert_eq!(
        (part.width, part.height, part.pixels.len()),
        (100, 20, 6000)
    );
    assert_eq!(pages[2].view.size, Some((40, 20)));
}

#[test]
fn a_page_is_scaled_to_the_width_and_never_enlarged() {
    let picture = scaled(&png(800, 2400), None, 200).unwrap();
    assert_eq!((picture.width, picture.height), (200, 600));
    let picture = scaled(&png(100, 50), None, 900).unwrap();
    assert_eq!((picture.width, picture.height), (100, 50));
    assert_eq!(scaled(b"rusak", None, 100).err(), Some(UNREADABLE));
    assert_eq!(shown_height((3, 100_000), 1), 33_333);
}

#[test]
fn a_long_strip_is_cut_into_tiles() {
    let picture = scaled(&png(100, 2500), None, 100).unwrap();
    let heights: Vec<_> = (0..4)
        .map(|i| cut(&picture, 0, i).map(|t| t.height))
        .collect();
    assert_eq!(heights, [Some(1024), Some(1024), Some(452), None]);
    let last = cut(&picture, 0, 2).unwrap();
    assert_eq!(last.pixels.len(), 100 * 452 * 3);
}
