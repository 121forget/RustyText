//! Pure OCR geometry, text assembly and protocol validation.
//!
//! Everything here is deterministic and independent of Windows/Microsoft
//! OCR so the layout rules can be unit-tested without a display or an
//! installed language pack.

use serde::{Deserialize, Serialize};

/// Product cap for the long edge sent to the OCR helper.
pub const PRODUCT_MAX_IMAGE_DIM: u32 = 2600;
/// Largest selection (in source pixels) the host will hand to OCR.
pub const MAX_IMAGE_PIXELS: u64 = 16_000_000;
/// Selections narrower or shorter than this are treated as accidental clicks.
pub const MIN_SELECTION_PX: i32 = 8;
/// Largest output JSON accepted from the helper.
pub const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
/// Bounds that keep a malformed helper from exhausting the host.
pub const MAX_LINES: usize = 5_000;
pub const MAX_WORDS: usize = 20_000;
pub const MAX_WORD_BYTES: usize = 256;
/// Protocol version spoken with `rustytext-ocr.exe`.
pub const PROTOCOL: u16 = 1;

/// A recognized word box in input-bitmap pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Word {
    #[serde(rename = "t")]
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Word {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn center_y(&self) -> f32 {
        self.y + self.h * 0.5
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub words: Vec<Word>,
}

impl Line {
    /// Union box of the line's words, or `None` when the line is empty.
    pub fn bounds(&self) -> Option<(f32, f32, f32, f32)> {
        let first = self.words.first()?;
        let (mut x0, mut y0, mut x1, mut y1) = (
            first.x,
            first.y,
            first.right(),
            first.bottom(),
        );
        for word in &self.words[1..] {
            x0 = x0.min(word.x);
            y0 = y0.min(word.y);
            x1 = x1.max(word.right());
            y1 = y1.max(word.bottom());
        }
        Some((x0, y0, x1 - x0, y1 - y0))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OcrResult {
    pub language: String,
    pub width: u32,
    pub height: u32,
    pub lines: Vec<Line>,
}

impl OcrResult {
    pub fn word_count(&self) -> usize {
        self.lines.iter().map(|line| line.words.len()).sum()
    }
}

/// Host-facing OCR failure codes. The helper reports a subset of them in its
/// JSON error body; the rest are synthesized by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OcrErrorCode {
    NoImage,
    DecodeFailed,
    NoOcrLanguage,
    ImageTooLarge,
    OcrFailed,
    Timeout,
    NotInstalled,
    ProtocolError,
    OutputTooLarge,
    InvalidImage,
    Cancelled,
}

impl OcrErrorCode {
    pub fn code(self) -> &'static str {
        match self {
            Self::NoImage => "no_image",
            Self::DecodeFailed => "decode_failed",
            Self::NoOcrLanguage => "no_ocr_language",
            Self::ImageTooLarge => "image_too_large",
            Self::OcrFailed => "ocr_failed",
            Self::Timeout => "timeout",
            Self::NotInstalled => "not_installed",
            Self::ProtocolError => "protocol_error",
            Self::OutputTooLarge => "output_too_large",
            Self::InvalidImage => "invalid_image",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_helper_code(code: &str) -> Self {
        match code {
            "no_image" => Self::NoImage,
            "decode_failed" => Self::DecodeFailed,
            "no_ocr_language" => Self::NoOcrLanguage,
            "image_too_large" => Self::ImageTooLarge,
            "ocr_failed" => Self::OcrFailed,
            "output_too_large" => Self::OutputTooLarge,
            _ => Self::ProtocolError,
        }
    }

    /// Short Chinese message shown in-place on the capture overlay.
    pub fn message(self) -> &'static str {
        match self {
            Self::NoImage => "没有可识别的图片",
            Self::DecodeFailed => "图片解码失败，请重新框选",
            Self::NoOcrLanguage => "未安装 OCR 语言包，请在系统设置中添加中文（简体）语言",
            Self::ImageTooLarge => "选区过大，请缩小选区后重试",
            Self::OcrFailed => "系统 OCR 引擎不可用",
            Self::Timeout => "识别超时，请重试",
            Self::NotInstalled => "截图取字扩展未安装",
            Self::ProtocolError => "OCR 组件返回了无法识别的结果",
            Self::OutputTooLarge => "OCR 结果过大，请缩小选区",
            Self::InvalidImage => "图片尺寸无效",
            Self::Cancelled => "已取消",
        }
    }
}

impl std::fmt::Display for OcrErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

/// Product cap combined with the runtime `MaxImageDimension` reported by the
/// helper. Unknown runtime values fall back to the product cap.
pub fn effective_max_dim(cached_runtime: Option<u32>) -> u32 {
    cached_runtime
        .unwrap_or(PRODUCT_MAX_IMAGE_DIM)
        .min(PRODUCT_MAX_IMAGE_DIM)
        .max(64)
}

/// Dimensions sent to the helper plus the independent x/y scales used to map
/// word boxes back to source pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub width: u32,
    pub height: u32,
    pub scale_x: f32,
    pub scale_y: f32,
}

/// Validates the selection size and computes the downscaled OCR input.
///
/// * Rejects empty images and selections above [`MAX_IMAGE_PIXELS`] **before**
///   any bitmap is allocated by the caller.
/// * Shrinks only; upsampling is a later settings feature and never changes
///   the mapping contract.
pub fn fit_dimensions(width: u32, height: u32, max_dim: u32) -> Result<Fit, OcrErrorCode> {
    if width == 0 || height == 0 {
        return Err(OcrErrorCode::InvalidImage);
    }
    if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return Err(OcrErrorCode::ImageTooLarge);
    }
    let max_dim = max_dim.max(64);
    let long = width.max(height);
    let (sent_w, sent_h) = if long > max_dim {
        let scale = f64::from(max_dim) / f64::from(long);
        let w = ((f64::from(width) * scale).round() as u32).max(1);
        let h = ((f64::from(height) * scale).round() as u32).max(1);
        (w.min(max_dim), h.min(max_dim))
    } else {
        (width, height)
    };
    Ok(Fit {
        width: sent_w,
        height: sent_h,
        scale_x: width as f32 / sent_w as f32,
        scale_y: height as f32 / sent_h as f32,
    })
}

/// Maps a word box from helper-input pixels back to source pixels, clamped to
/// the source bounds so rounding at the right/bottom edge cannot overflow.
pub fn map_word(word: &Word, fit: &Fit, source_width: u32, source_height: u32) -> Word {
    let max_x = source_width as f32;
    let max_y = source_height as f32;
    let x = (word.x * fit.scale_x).clamp(0.0, max_x);
    let y = (word.y * fit.scale_y).clamp(0.0, max_y);
    let w = (word.w * fit.scale_x).max(0.0).min(max_x - x);
    let h = (word.h * fit.scale_y).max(0.0).min(max_y - y);
    Word {
        text: word.text.clone(),
        x,
        y,
        w,
        h,
    }
}

pub fn map_lines(lines: &[Line], fit: &Fit, width: u32, height: u32) -> Vec<Line> {
    lines
        .iter()
        .map(|line| Line {
            words: line
                .words
                .iter()
                .map(|word| map_word(word, fit, width, height))
                .collect(),
        })
        .filter(|line| !line.words.is_empty())
        .collect()
}

// ---------------------------------------------------------------------------
// Protocol validation
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct RawWord {
    #[serde(rename = "t")]
    t: String,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

#[derive(Deserialize)]
struct RawLine {
    words: Vec<RawWord>,
}

#[derive(Deserialize)]
struct RawResponse {
    ok: bool,
    #[serde(default)]
    protocol: Option<u16>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    lines: Option<Vec<RawLine>>,
}

/// Parses and validates one helper response. `expected_*` are the dimensions
/// the host actually sent (after [`fit_dimensions`]).
pub fn parse_response(
    bytes: &[u8],
    expected_width: u32,
    expected_height: u32,
) -> Result<OcrResult, OcrErrorCode> {
    if bytes.len() > MAX_OUTPUT_BYTES {
        return Err(OcrErrorCode::OutputTooLarge);
    }
    let raw: RawResponse = serde_json::from_slice(bytes).map_err(|_| OcrErrorCode::ProtocolError)?;
    if raw.protocol != Some(PROTOCOL) {
        return Err(OcrErrorCode::ProtocolError);
    }
    if !raw.ok {
        return Err(OcrErrorCode::from_helper_code(raw.code.as_deref().unwrap_or("")));
    }
    let (Some(width), Some(height)) = (raw.width, raw.height) else {
        return Err(OcrErrorCode::ProtocolError);
    };
    if width != expected_width || height != expected_height || width == 0 || height == 0 {
        return Err(OcrErrorCode::ProtocolError);
    }
    let language = raw
        .language
        .filter(|value| !value.is_empty() && value.len() <= 64)
        .ok_or(OcrErrorCode::ProtocolError)?;
    let raw_lines = raw.lines.ok_or(OcrErrorCode::ProtocolError)?;
    if raw_lines.len() > MAX_LINES {
        return Err(OcrErrorCode::ProtocolError);
    }
    let max_x = width as f32;
    let max_y = height as f32;
    let mut total = 0usize;
    let mut lines = Vec::with_capacity(raw_lines.len());
    for raw_line in raw_lines {
        let mut words = Vec::with_capacity(raw_line.words.len());
        for raw_word in raw_line.words {
            total += 1;
            if total > MAX_WORDS
                || raw_word.t.is_empty()
                || raw_word.t.len() > MAX_WORD_BYTES
                || !raw_word.x.is_finite()
                || !raw_word.y.is_finite()
                || !raw_word.w.is_finite()
                || !raw_word.h.is_finite()
                || raw_word.w < 0.0
                || raw_word.h < 0.0
                || raw_word.x < -2.0
                || raw_word.y < -2.0
                || raw_word.x > max_x + 2.0
                || raw_word.y > max_y + 2.0
                || raw_word.x + raw_word.w > max_x + 2.0
                || raw_word.y + raw_word.h > max_y + 2.0
            {
                return Err(OcrErrorCode::ProtocolError);
            }
            words.push(Word {
                text: raw_word.t,
                x: raw_word.x,
                y: raw_word.y,
                w: raw_word.w,
                h: raw_word.h,
            });
        }
        if !words.is_empty() {
            lines.push(Line { words });
        }
    }
    Ok(OcrResult {
        language,
        width,
        height,
        lines,
    })
}

// ---------------------------------------------------------------------------
// Text assembly
// ---------------------------------------------------------------------------

/// CJK scripts (Han, Kana, Hangul, full-width punctuation) that must not get
/// synthetic spaces inserted between adjacent OCR word boxes.
pub fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2E80..=0x2FFF
            | 0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3100..=0x312F
            | 0x3130..=0x318F
            | 0x31A0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FA1F
    )
}

/// Whether a space must be inserted between two consecutive OCR words on the
/// same line.
pub fn needs_space(prev: &Word, next: &Word, line_height: f32) -> bool {
    let gap = next.x - prev.right();
    if line_height > 0.0 && gap >= 0.8 * line_height {
        return true;
    }
    // The engine sometimes splits single digits/characters ("1" + "23",
    // pinyin runs); merge those back unless the gap is a real word gap.
    // Multi-character latin words always join with a space when a boundary is
    // hit, matching normal text spacing.
    let tight = line_height > 0.0
        && gap < 0.35 * line_height
        && (prev.text.chars().count() == 1 || next.text.chars().count() == 1);
    let prev_char = prev.text.chars().last();
    let next_char = next.text.chars().next();
    match (prev_char, next_char) {
        (Some(a), Some(b)) if is_cjk(a) || is_cjk(b) => false,
        (Some(_), Some(_)) => !tight,
        _ => false,
    }
}

/// Joins one line's words using [`needs_space`]; the line height is taken
/// from the tallest word so the gap threshold follows the actual text size.
pub fn join_line(words: &[Word]) -> String {
    let mut out = String::new();
    let mut prev: Option<&Word> = None;
    for word in words {
        if let Some(previous) = prev {
            let line_height = previous.h.max(word.h);
            if needs_space(previous, word, line_height) {
                out.push(' ');
            }
        }
        out.push_str(&word.text);
        prev = Some(word);
    }
    out
}

/// Assembles the text for an inclusive document-order word range. Returns
/// `None` when either endpoint is outside the OCR result.
pub fn selection_text(
    lines: &[Line],
    start: (usize, usize),
    end: (usize, usize),
) -> Option<String> {
    let (start, end) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    if start.0 >= lines.len() || end.0 >= lines.len() {
        return None;
    }
    if start.1 >= lines[start.0].words.len() || end.1 >= lines[end.0].words.len() {
        return None;
    }
    let mut parts = Vec::with_capacity(end.0 - start.0 + 1);
    for line_index in start.0..=end.0 {
        let words = &lines[line_index].words;
        let (from, to) = if start.0 == end.0 {
            (start.1, end.1)
        } else if line_index == start.0 {
            (start.1, words.len() - 1)
        } else if line_index == end.0 {
            (0, end.1)
        } else {
            (0, words.len() - 1)
        };
        if from > to || to >= words.len() {
            continue;
        }
        let text = join_line(&words[from..=to]);
        if !text.is_empty() {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

// ---------------------------------------------------------------------------
// Language selection
// ---------------------------------------------------------------------------

fn matches_prefix(available: &str, wanted: &str) -> bool {
    available.eq_ignore_ascii_case(wanted)
        || available
            .get(..wanted.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(wanted))
            && available.as_bytes().get(wanted.len()) == Some(&b'-')
}

fn pick_from(available: &[String], wanted: &str) -> Option<String> {
    available
        .iter()
        .find(|item| matches_prefix(item, wanted))
        .cloned()
}

/// Selects the OCR language tag from the engine's available list.
///
/// Order: explicit requested language → user profile language → preferred
/// CJK/English tags → first available language. An empty list returns `None`
/// (`no_ocr_language`).
pub fn pick_language(
    requested: Option<&str>,
    available: &[String],
    user_profile: Option<&str>,
) -> Option<String> {
    if available.is_empty() {
        return None;
    }
    if let Some(requested) = requested
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("auto"))
    {
        if let Some(hit) = pick_from(available, requested) {
            return Some(hit);
        }
    }
    if let Some(profile) = user_profile.map(str::trim).filter(|value| !value.is_empty()) {
        if let Some(hit) = pick_from(available, profile) {
            return Some(hit);
        }
    }
    for preferred in ["zh-Hans", "zh-Hant", "ja", "ko", "en-US", "en"] {
        if let Some(hit) = pick_from(available, preferred) {
            return Some(hit);
        }
    }
    available.first().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, x: f32, y: f32, w: f32, h: f32) -> Word {
        Word {
            text: text.into(),
            x,
            y,
            w,
            h,
        }
    }

    #[test]
    fn fit_dimensions_shrinks_long_edge_and_maps_scales_independently() {
        let fit = fit_dimensions(3000, 1000, 2600).unwrap();
        assert_eq!((fit.width, fit.height), (2600, 867));
        assert!((fit.scale_x - 3000.0 / 2600.0).abs() < 1e-4);
        assert!((fit.scale_y - 1000.0 / 867.0).abs() < 1e-4);
        let mapped = map_word(&word("字", 100.0, 100.0, 50.0, 20.0), &fit, 3000, 1000);
        assert!((mapped.x - 100.0 * fit.scale_x).abs() < 0.01);
        assert!((mapped.y - 100.0 * fit.scale_y).abs() < 0.01);
        // Right/bottom edge clamps instead of overflowing.
        let edge = map_word(&word("x", 2590.0, 860.0, 100.0, 50.0), &fit, 3000, 1000);
        assert!(edge.x + edge.w <= 3000.001);
        assert!(edge.y + edge.h <= 1000.001);

        let small = fit_dimensions(640, 480, 2600).unwrap();
        assert_eq!((small.width, small.height), (640, 480));
        assert_eq!((small.scale_x, small.scale_y), (1.0, 1.0));
    }

    #[test]
    fn fit_dimensions_rejects_empty_and_oversized_before_allocating() {
        assert_eq!(
            fit_dimensions(0, 10, 2600).unwrap_err(),
            OcrErrorCode::InvalidImage
        );
        assert_eq!(
            fit_dimensions(5000, 5000, 10000).unwrap_err(),
            OcrErrorCode::ImageTooLarge
        );
        assert_eq!(
            fit_dimensions(16_000_000, 2, 2600).unwrap_err(),
            OcrErrorCode::ImageTooLarge
        );
    }

    #[test]
    fn effective_max_dim_never_exceeds_product_cap() {
        assert_eq!(effective_max_dim(None), 2600);
        assert_eq!(effective_max_dim(Some(10_000)), 2600);
        assert_eq!(effective_max_dim(Some(1200)), 1200);
        assert_eq!(effective_max_dim(Some(10)), 64);
    }

    #[test]
    fn join_line_keeps_cjk_together_and_spaces_latin() {
        let cjk = vec![word("设置", 0.0, 0.0, 40.0, 20.0), word("界面", 41.0, 0.0, 40.0, 20.0)];
        assert_eq!(join_line(&cjk), "设置界面");
        let mixed = vec![word("OCR", 0.0, 0.0, 30.0, 20.0), word("识别", 32.0, 0.0, 40.0, 20.0)];
        assert_eq!(join_line(&mixed), "OCR识别");
        let latin = vec![word("hello", 0.0, 0.0, 40.0, 20.0), word("world", 46.0, 0.0, 44.0, 20.0)];
        assert_eq!(join_line(&latin), "hello world");
        // Engine-split digits separated by a tight gap stay a single token.
        let digits = vec![word("1", 0.0, 0.0, 12.0, 32.0), word("23", 22.0, 0.0, 42.0, 33.0)];
        assert_eq!(join_line(&digits), "123");
        // A gap wider than 0.8 line height inserts a space even for CJK.
        let wide = vec![word("设置", 0.0, 0.0, 40.0, 20.0), word("界面", 60.0, 0.0, 40.0, 20.0)];
        assert_eq!(join_line(&wide), "设置 界面");
    }

    #[test]
    fn selection_text_handles_ranges_across_lines_and_reversed_endpoints() {
        let lines = vec![
            Line {
                words: vec![word("第一", 0.0, 0.0, 20.0, 10.0), word("行", 22.0, 0.0, 10.0, 10.0), word("尾", 34.0, 0.0, 10.0, 10.0)],
            },
            Line {
                words: vec![word("abc", 0.0, 20.0, 30.0, 10.0), word("def", 34.0, 20.0, 30.0, 10.0)],
            },
            Line {
                words: vec![word("end", 0.0, 40.0, 30.0, 10.0)],
            },
        ];
        assert_eq!(
            selection_text(&lines, (0, 1), (1, 0)).as_deref(),
            Some("行尾\nabc")
        );
        assert_eq!(
            selection_text(&lines, (0, 0), (2, 0)).as_deref(),
            Some("第一行尾\nabc def\nend")
        );
        assert_eq!(selection_text(&lines, (0, 2), (0, 0)).as_deref(), Some("第一行尾"));
        assert!(selection_text(&lines, (0, 3), (0, 3)).is_none());
        assert!(selection_text(&lines, (3, 0), (3, 0)).is_none());
    }

    #[test]
    fn pick_language_prefers_explicit_then_profile_then_known_tags() {
        let available: Vec<String> = ["fr-FR", "zh-Hant-TW", "zh-Hans-CN", "en-US"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            pick_language(Some("en-US"), &available, Some("fr-FR")).as_deref(),
            Some("en-US")
        );
        assert_eq!(
            pick_language(Some("auto"), &available, Some("fr-FR")).as_deref(),
            Some("fr-FR")
        );
        assert_eq!(
            pick_language(None, &available, None).as_deref(),
            Some("zh-Hans-CN")
        );
        assert_eq!(
            pick_language(Some("de-DE"), &available, None).as_deref(),
            Some("zh-Hans-CN")
        );
        assert_eq!(
            pick_language(Some("zh-Hant"), &available, None).as_deref(),
            Some("zh-Hant-TW")
        );
        let only_fr: Vec<String> = vec!["fr-FR".into()];
        assert_eq!(pick_language(None, &only_fr, None).as_deref(), Some("fr-FR"));
        assert_eq!(pick_language(None, &[], None), None);
    }

    #[test]
    fn parse_response_validates_protocol_dimensions_and_bounds() {
        let ok = br#"{"ok":true,"protocol":1,"language":"zh-Hans-CN","width":100,"height":50,
            "lines":[{"words":[{"t":"a","x":1,"y":2,"w":10,"h":8}]}]}"#;
        let parsed = parse_response(ok, 100, 50).unwrap();
        assert_eq!(parsed.word_count(), 1);
        assert_eq!(parsed.language, "zh-Hans-CN");

        assert_eq!(
            parse_response(ok, 100, 51).unwrap_err(),
            OcrErrorCode::ProtocolError
        );
        let wrong_protocol = br#"{"ok":true,"protocol":2,"language":"en","width":100,"height":50,"lines":[]}"#;
        assert_eq!(
            parse_response(wrong_protocol, 100, 50).unwrap_err(),
            OcrErrorCode::ProtocolError
        );
        let outside = br#"{"ok":true,"protocol":1,"language":"en","width":100,"height":50,
            "lines":[{"words":[{"t":"a","x":95,"y":2,"w":10,"h":8}]}]}"#;
        assert_eq!(
            parse_response(outside, 100, 50).unwrap_err(),
            OcrErrorCode::ProtocolError
        );
        let nan = br#"{"ok":true,"protocol":1,"language":"en","width":100,"height":50,
            "lines":[{"words":[{"t":"a","x":"NaN","y":2,"w":10,"h":8}]}]}"#;
        assert_eq!(
            parse_response(nan, 100, 50).unwrap_err(),
            OcrErrorCode::ProtocolError
        );
        let error = br#"{"ok":false,"protocol":1,"code":"no_ocr_language"}"#;
        assert_eq!(
            parse_response(error, 100, 50).unwrap_err(),
            OcrErrorCode::NoOcrLanguage
        );
        let empty = br#"{"ok":true,"protocol":1,"language":"en","width":100,"height":50,"lines":[]}"#;
        assert_eq!(parse_response(empty, 100, 50).unwrap().word_count(), 0);
        let blank_word = br#"{"ok":true,"protocol":1,"language":"en","width":100,"height":50,
            "lines":[{"words":[{"t":"","x":1,"y":2,"w":10,"h":8}]}]}"#;
        assert_eq!(
            parse_response(blank_word, 100, 50).unwrap_err(),
            OcrErrorCode::ProtocolError
        );
    }
}
