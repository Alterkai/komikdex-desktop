use std::io::Write;

use super::*;
use crate::project::read;

fn docx_of(body: &str) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("word/document.xml", options).unwrap();
    write!(
        zip,
        "<?xml version=\"1.0\"?><w:document><w:body>{body}</w:body></w:document>"
    )
    .unwrap();
    zip.finish().unwrap().into_inner()
}

#[test]
fn a_word_document_gives_a_line_per_paragraph() {
    let data = docx_of(
        "<w:p><w:pPr><w:tabs><w:tab w:val=\"left\"/></w:tabs></w:pPr><w:r><w:t xml:space=\"preserve\">Himmel: </w:t></w:r>\
         <w:r><w:t>Aku &amp; kamu &#x201C;janji&#8221;</w:t></w:r></w:p>\
         <w:p><w:r><w:t/><w:t>Satu</w:t><w:br/><w:t>Dua</w:t><w:delText>lama</w:delText></w:r></w:p>\
         <mc:AlternateContent><mc:Choice><w:p><w:t>Kotak</w:t></w:p></mc:Choice>\
         <mc:Fallback><w:p><w:t>Kotak</w:t></w:p></mc:Fallback></mc:AlternateContent>",
    );
    assert_eq!(
        docx(&data).unwrap(),
        "Himmel: Aku & kamu “janji”\nSatu\nDua\nKotak"
    );
    assert_eq!(docx(b"no zip"), None);
}

#[test]
fn text_is_read_however_windows_saved_it() {
    assert_eq!(plain("\u{feff}é".as_bytes()), "é");
    assert_eq!(plain(b"\xff\xfeA\0\xe9\0"), "Aé");
    assert_eq!(plain(b"\xfe\xff\0A"), "A");
    assert_eq!(plain(b"\x93caf\xe9\x94"), "“café”");
}

#[test]
fn every_word_has_to_be_there_and_one_line_with_all_comes_first() {
    let root = tempfile::tempdir().unwrap();
    let file = |path: &str, text: &[u8]| {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    file(
        "Frieren/TL/ch 1.txt",
        "Himmel datang.\r\nItu janjí kita, Himmel.".as_bytes(),
    );
    file("Frieren/TL/ch 2.txt", b"Himmel pergi.\nSebuah janji.");
    file(
        "Frieren/TL/ch 3.docx",
        &docx_of("<w:p><w:t>Fern</w:t></w:p>"),
    );
    file("Lain/TL/himmel janji 4.txt", b"kosong");
    file("Lain/TL/ch 5.doc", b"\0\0");
    let titles = read::read(root.path()).unwrap();
    let mut cache = Cache::new();
    let docs = index(&titles, &mut cache);
    assert_eq!((docs.len(), cache.len()), (5, 5));

    let (total, hits) = search(&docs, "HIMMEL janji", None);
    assert_eq!(total, 3);
    assert_eq!(
        (&*hits[0].chapter, &*hits[0].line),
        ("Chapter 1", "Itu janjí kita, Himmel.")
    );
    assert_eq!(hits[1].line, "Himmel pergi.");
    assert_eq!((&*hits[2].title, &*hits[2].line), ("Lain", ""));
    assert_eq!(search(&docs, "himmel janji", Some("Lain")).0, 1);
    assert_eq!(search(&docs, "fern", None).1[0].file, "ch 3.docx");
    assert_eq!(search(&docs, "", None).0, 5);
    let word = search(&docs, "lain 5", None).1;
    assert_eq!((&*word[0].file, &word[0].text), ("ch 5.doc", &None));

    // What did not change is not read again, what is gone is forgotten.
    let before = docs[1].content.clone();
    std::fs::remove_file(root.path().join("Frieren/TL/ch 3.docx")).unwrap();
    let docs = index(&read::read(root.path()).unwrap(), &mut cache);
    assert_eq!((docs.len(), cache.len()), (4, 4));
    assert!(docs.iter().any(|doc| Arc::ptr_eq(&doc.content, &before)));
}
