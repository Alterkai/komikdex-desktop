//! Port of the frontend `rules.ts`; `compute_slice_rects` and `check_page` are
//! also what the server re-validates with, so keep all three in sync.

use serde::{Deserialize, Serialize};

pub const JPEG: &str = "image/jpeg";
pub const PNG: &str = "image/png";
pub const WEBP: &str = "image/webp";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PerFormat {
    pub compressed: Vec<String>,
    pub uncompressed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PerBytes {
    pub compressed: u64,
    pub uncompressed: u64,
}

/// `GET /uploads/rules`. Numbers are floats because the server reads them from env.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageRules {
    pub version: String,
    pub formats: PerFormat,
    pub max_bytes: PerBytes,
    pub max_aspect_ratio: f64,
    pub slice_height_ratio: f64,
    pub min_width: f64,
    pub max_width: f64,
    pub max_pixels: f64,
    pub webp_quality: f64,
}

/// The server defaults, for offline conversion. Uploads always fetch the live rules.
impl Default for ImageRules {
    fn default() -> Self {
        let list = |l: &[&str]| l.iter().map(|s| s.to_string()).collect();
        Self {
            version: "default".into(),
            formats: PerFormat {
                compressed: list(&[WEBP]),
                uncompressed: list(&[JPEG, PNG, WEBP]),
            },
            max_bytes: PerBytes {
                compressed: 3_000_000,
                uncompressed: 8_000_000,
            },
            max_aspect_ratio: 2.0,
            slice_height_ratio: 4.0 / 3.0,
            min_width: 300.0,
            max_width: 2500.0,
            max_pixels: 12_500_000.0,
            webp_quality: 82.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SliceRect {
    pub top: u32,
    pub height: u32,
}

pub fn compute_slice_rects(width: u32, height: u32, rules: &ImageRules) -> Vec<SliceRect> {
    let whole = vec![SliceRect { top: 0, height }];
    if f64::from(height) <= f64::from(width) * rules.max_aspect_ratio {
        return whole;
    }
    let max = (f64::from(width) * rules.slice_height_ratio).floor() as u32;
    if max == 0 {
        return whole;
    }
    (0..height)
        .step_by(max as usize)
        .map(|top| SliceRect {
            top,
            height: max.min(height - top),
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
pub struct PageMeta<'a> {
    pub bytes: u64,
    pub format: Option<&'a str>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViolationCode {
    Empty,
    TooLarge,
    BadFormat,
    InvalidDimensions,
    TooNarrow,
    TooWide,
    RatioExceeded,
    TooManyPixels,
}

#[derive(Debug, Clone)]
pub struct Violation {
    pub code: ViolationCode,
    pub message: String,
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

/// Thousands separated by dots, as `toLocaleString('id-ID')`.
fn id_number(value: f64) -> String {
    let digits = (value as u64).to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    out
}

pub fn check_page(meta: &PageMeta, rules: &ImageRules, compressed: bool) -> Vec<Violation> {
    let mut out = Vec::new();
    let mut add = |code, message| out.push(Violation { code, message });
    let (allowed, max_bytes) = if compressed {
        (&rules.formats.compressed, rules.max_bytes.compressed)
    } else {
        (&rules.formats.uncompressed, rules.max_bytes.uncompressed)
    };

    if meta.bytes == 0 {
        add(ViolationCode::Empty, "File kosong".to_string());
    } else if meta.bytes > max_bytes {
        add(
            ViolationCode::TooLarge,
            format!(
                "Ukuran {} melebihi batas {}",
                mb(meta.bytes),
                mb(max_bytes)
            ),
        );
    }

    if !meta.format.is_some_and(|f| allowed.iter().any(|a| a == f)) {
        add(
            ViolationCode::BadFormat,
            format!(
                "Format {} tidak diizinkan (harus {})",
                meta.format.unwrap_or("tidak dikenal"),
                allowed.join(", ")
            ),
        );
    }

    let (width, height) = (meta.width, meta.height);
    if width == 0 || height == 0 {
        add(
            ViolationCode::InvalidDimensions,
            "Dimensi gambar tidak terbaca".to_string(),
        );
        return out;
    }
    if f64::from(width) < rules.min_width {
        add(
            ViolationCode::TooNarrow,
            format!(
                "Lebar {width}px kurang dari minimum {}px",
                rules.min_width
            ),
        );
    }
    if f64::from(width) > rules.max_width {
        add(
            ViolationCode::TooWide,
            format!(
                "Lebar {width}px melebihi maksimum {}px",
                rules.max_width
            ),
        );
    }
    if f64::from(height) > f64::from(width) * rules.max_aspect_ratio {
        add(
            ViolationCode::RatioExceeded,
            format!(
                "Gambar terlalu panjang ({width}×{height}); tinggi maksimum {}× lebar, potong dulu",
                rules.max_aspect_ratio
            ),
        );
    }
    if u64::from(width) * u64::from(height) > rules.max_pixels as u64 {
        add(
            ViolationCode::TooManyPixels,
            format!(
                "{width}×{height} melebihi batas {} piksel",
                id_number(rules.max_pixels)
            ),
        );
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputType {
    Webp,
    Png,
    Jpeg,
}

impl OutputType {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Webp => WEBP,
            Self::Png => PNG,
            Self::Jpeg => JPEG,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Webp => "webp",
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }

    pub fn from_mime(mime: &str) -> Option<Self> {
        [Self::Webp, Self::Png, Self::Jpeg]
            .into_iter()
            .find(|t| t.mime() == mime)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PagePlan {
    /// Upload the original file as is.
    pub passthrough: bool,
    /// Size after any downscale.
    pub width: u32,
    pub height: u32,
    pub rects: Vec<SliceRect>,
    pub output_type: OutputType,
}

/// What to do with one source image; `Err` carries the reason shown to the user.
pub fn plan_page(
    width: u32,
    height: u32,
    mime: &str,
    size: u64,
    rules: &ImageRules,
    compress: bool,
) -> Result<PagePlan, String> {
    if f64::from(width) < rules.min_width {
        return Err(format!(
            "Lebar {width}px kurang dari minimum {}px",
            rules.min_width
        ));
    }
    let width_cap = rules
        .max_width
        .min((rules.max_pixels / rules.max_aspect_ratio).sqrt().floor());
    let (out_width, out_height) = if f64::from(width) > width_cap {
        let scale = width_cap / f64::from(width);
        let h = (f64::from(height) * scale).round().max(1.0);
        (width_cap as u32, h as u32)
    } else {
        (width, height)
    };
    let rects = compute_slice_rects(out_width, out_height, rules);

    let (formats, max_bytes) = if compress {
        (&rules.formats.compressed, rules.max_bytes.compressed)
    } else {
        (&rules.formats.uncompressed, rules.max_bytes.uncompressed)
    };
    let original = OutputType::from_mime(mime);
    let passthrough = out_width == width
        && rects.len() == 1
        && formats.iter().any(|f| f == mime)
        && original.is_some()
        && size > 0
        && size <= max_bytes;
    let output_type = match original {
        _ if compress => OutputType::Webp,
        Some(t) if passthrough => t,
        _ => OutputType::Png,
    };

    Ok(PagePlan {
        passthrough,
        width: out_width,
        height: out_height,
        rects,
        output_type,
    })
}

#[cfg(test)]
mod tests;
