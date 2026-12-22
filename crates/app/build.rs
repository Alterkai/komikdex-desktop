use std::path::PathBuf;

fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("the window definition");

    println!("cargo:rerun-if-changed=assets/logo-512.png");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources();
    }
}

/// Puts the icon, version information and manifest into the exe.
fn windows_resources() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let icon = out.join("komikdex.ico");
    write_ico(&icon);

    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon(icon.to_str().expect("a UTF-8 build path"))
        .set("ProductName", "KomikDex Desktop")
        .set("FileDescription", "KomikDex Desktop")
        .set_manifest(MANIFEST);
    resource.compile().expect("Windows resources");
}

fn write_ico(path: &std::path::Path) {
    use image::codecs::ico::{IcoEncoder, IcoFrame};
    use image::imageops::FilterType;

    let logo = image::open("assets/logo-512.png")
        .expect("the logo")
        .to_rgba8();
    let frames: Vec<IcoFrame> = [16, 24, 32, 48, 64, 128, 256]
        .into_iter()
        .map(|size| {
            let scaled = image::imageops::resize(&logo, size, size, FilterType::Lanczos3);
            IcoFrame::as_png(scaled.as_raw(), size, size, image::ExtendedColorType::Rgba8)
                .expect("an icon frame")
        })
        .collect();
    let file = std::fs::File::create(path).expect("the icon file");
    IcoEncoder::new(file)
        .encode_images(&frames)
        .expect("the icon");
}

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
        processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>"#;
