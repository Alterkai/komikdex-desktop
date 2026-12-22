use std::path::Path;
use std::process::{Command, Output};

fn kdx(data: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kdx"))
        .args(args)
        .env("KDX_DATA_DIR", data)
        .env_remove("KDX_API")
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn proses_converts_a_folder_offline() {
    let dir = tempfile::tempdir().unwrap();
    let (input, output) = (dir.path().join("in"), dir.path().join("out"));
    std::fs::create_dir(&input).unwrap();
    image::RgbImage::new(400, 1000)
        .save(input.join("1.png"))
        .unwrap();
    let out = kdx(
        dir.path(),
        &[
            "proses",
            input.to_str().unwrap(),
            "--keluar",
            output.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(output.join("001.webp").exists() && output.join("002.webp").exists());
    assert!(text(&out.stdout).contains("400×533"));
}

#[test]
fn proses_refuses_to_write_into_the_source_folder() {
    let dir = tempfile::tempdir().unwrap();
    image::RgbImage::new(400, 400)
        .save(dir.path().join("1.png"))
        .unwrap();
    let path = dir.path().to_str().unwrap();
    let out = kdx(dir.path(), &["proses", path, "--keluar", path]);
    assert!(!out.status.success());
}

#[test]
fn commands_that_need_an_account_say_how_to_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["status"][..],
        &["grup"],
        &["upload", ".", "--manga", "m", "--nomor", "1"],
    ] {
        let out = kdx(dir.path(), args);
        assert!(!out.status.success());
        assert!(text(&out.stderr).contains("kdx masuk"), "{args:?}");
    }
}

#[test]
fn a_plain_http_server_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let out = kdx(dir.path(), &["--api", "http://example.com", "status"]);
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("https"));
}

/// Answers every request as to a version that is no longer supported.
fn too_old_server() -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let body = r#"{"status":426,"message":"x","code":"APP_OUTDATED","minVersion":"9.0.0"}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 426 Upgrade Required\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    base
}

#[test]
fn an_old_version_is_told_to_update() {
    let dir = tempfile::tempdir().unwrap();
    let out = kdx(dir.path(), &["--api", &too_old_server(), "cari", "judul"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("Pasang versi terbaru"));
}
