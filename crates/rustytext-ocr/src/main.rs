//! `rustytext-ocr.exe`: one-shot OCR helper.
//!
//! Protocol (v1) is documented in `计划更新/OCR-插件扩展实现方案.md` §5.2:
//! stdin carries a PNG, stdout carries one line of JSON. Images and recognized
//! text never touch disk and never appear on stderr.

use std::io::{self, Read, Write};
use std::process::ExitCode;

use serde::Serialize;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::core::HSTRING;

use rustytext_core::ocr::{
    OcrErrorCode, PROTOCOL, PRODUCT_MAX_IMAGE_DIM, pick_language,
};

const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

// Exit codes are part of the protocol contract.
const EXIT_OK: u8 = 0;
const EXIT_BAD_ARGS: u8 = 15;
const EXIT_UNSUPPORTED_PROTOCOL: u8 = 16;
const EXIT_OUTPUT_TOO_LARGE: u8 = 17;

fn exit_for(code: OcrErrorCode) -> u8 {
    match code {
        OcrErrorCode::NoImage => 10,
        OcrErrorCode::DecodeFailed => 11,
        OcrErrorCode::NoOcrLanguage => 12,
        OcrErrorCode::ImageTooLarge => 13,
        OcrErrorCode::OcrFailed => 14,
        _ => 14,
    }
}

#[derive(Serialize)]
struct ErrorResponse {
    ok: bool,
    protocol: u16,
    code: String,
    message: String,
}

#[derive(Serialize)]
struct WordOut {
    t: String,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

#[derive(Serialize)]
struct LineOut {
    words: Vec<WordOut>,
}

#[derive(Serialize)]
struct RecognizeResponse {
    ok: bool,
    protocol: u16,
    language: String,
    width: u32,
    height: u32,
    lines: Vec<LineOut>,
}

#[derive(Serialize)]
struct LanguagesResponse {
    ok: bool,
    protocol: u16,
    version: String,
    arch: String,
    max_dimension: u32,
    languages: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user_profile: Option<String>,
}

#[derive(Serialize)]
struct VersionResponse {
    ok: bool,
    protocol: u16,
    version: String,
    arch: String,
}

fn arch_name() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "unknown"
    }
}

fn emit<T: Serialize>(value: &T) -> bool {
    let Ok(text) = serde_json::to_string(value) else {
        return false;
    };
    if text.len() > MAX_OUTPUT_BYTES {
        return false;
    }
    let mut out = io::stdout().lock();
    out.write_all(text.as_bytes()).is_ok()
        && out.write_all(b"\n").is_ok()
        && out.flush().is_ok()
}

fn fail(code: OcrErrorCode, exit: u8) -> ExitCode {
    let _ = emit(&ErrorResponse {
        ok: false,
        protocol: PROTOCOL,
        code: code.code().to_string(),
        message: code.message().to_string(),
    });
    ExitCode::from(exit)
}

fn language_tag(language: &Language) -> String {
    language
        .LanguageTag()
        .map(|tag| tag.to_string_lossy())
        .unwrap_or_default()
}

fn available_languages() -> Result<Vec<String>, OcrErrorCode> {
    let languages = OcrEngine::AvailableRecognizerLanguages().map_err(|_| OcrErrorCode::OcrFailed)?;
    let mut tags = Vec::new();
    let size = languages.Size().map_err(|_| OcrErrorCode::OcrFailed)?;
    for index in 0..size {
        let language = languages.GetAt(index).map_err(|_| OcrErrorCode::OcrFailed)?;
        let tag = language_tag(&language);
        if !tag.is_empty() {
            tags.push(tag);
        }
    }
    Ok(tags)
}

fn max_dimension() -> u32 {
    let runtime = OcrEngine::MaxImageDimension().unwrap_or(PRODUCT_MAX_IMAGE_DIM);
    rustytext_core::ocr::effective_max_dim(Some(runtime))
}

fn engine_for(requested: Option<&str>) -> Result<(OcrEngine, String), OcrErrorCode> {
    let available = available_languages()?;
    if available.is_empty() {
        return Err(OcrErrorCode::NoOcrLanguage);
    }
    let wants_auto = requested
        .map(|value| value.trim().is_empty() || value.eq_ignore_ascii_case("auto"))
        .unwrap_or(true);
    if !wants_auto {
        let tag = requested.expect("checked non-auto");
        let tag = pick_language(Some(tag), &available, None).ok_or(OcrErrorCode::NoOcrLanguage)?;
        let language = Language::CreateLanguage(&HSTRING::from(tag.as_str()))
            .map_err(|_| OcrErrorCode::NoOcrLanguage)?;
        let engine =
            OcrEngine::TryCreateFromLanguage(&language).map_err(|_| OcrErrorCode::NoOcrLanguage)?;
        let tag = engine
            .RecognizerLanguage()
            .map(|item| language_tag(&item))
            .unwrap_or(tag);
        return Ok((engine, tag));
    }
    if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() {
        let tag = engine
            .RecognizerLanguage()
            .map(|item| language_tag(&item))
            .unwrap_or_else(|_| "user-profile".to_string());
        return Ok((engine, tag));
    }
    let tag = pick_language(None, &available, None).ok_or(OcrErrorCode::NoOcrLanguage)?;
    let language = Language::CreateLanguage(&HSTRING::from(tag.as_str()))
        .map_err(|_| OcrErrorCode::NoOcrLanguage)?;
    let engine =
        OcrEngine::TryCreateFromLanguage(&language).map_err(|_| OcrErrorCode::NoOcrLanguage)?;
    Ok((engine, tag))
}

/// Decodes the PNG into tightly packed BGRA8 bytes for `SoftwareBitmap`.
fn decode_png(bytes: &[u8], limit: u32) -> Result<(Vec<u8>, u32, u32), OcrErrorCode> {
    if bytes.is_empty() {
        return Err(OcrErrorCode::NoImage);
    }
    let decoded = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .map_err(|_| OcrErrorCode::DecodeFailed)?;
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return Err(OcrErrorCode::DecodeFailed);
    }
    if width.max(height) > limit {
        return Err(OcrErrorCode::ImageTooLarge);
    }
    let rgba = decoded.to_rgba8();
    let mut bgra = Vec::with_capacity(rgba.len());
    for pixel in rgba.pixels() {
        let [r, g, b, _] = pixel.0;
        bgra.extend_from_slice(&[b, g, r, 255]);
    }
    Ok((bgra, width, height))
}

fn recognize(lang: Option<&str>) -> Result<RecognizeResponse, (OcrErrorCode, u8)> {
    let mut input = Vec::new();
    let mut stdin = io::stdin().lock();
    stdin
        .by_ref()
        .take(MAX_INPUT_BYTES as u64 + 1)
        .read_to_end(&mut input)
        .map_err(|_| (OcrErrorCode::DecodeFailed, exit_for(OcrErrorCode::DecodeFailed)))?;
    if input.is_empty() {
        return Err((OcrErrorCode::NoImage, exit_for(OcrErrorCode::NoImage)));
    }
    if input.len() > MAX_INPUT_BYTES {
        return Err((
            OcrErrorCode::ImageTooLarge,
            exit_for(OcrErrorCode::ImageTooLarge),
        ));
    }
    let limit = max_dimension();
    let (bgra, width, height) = decode_png(&input, limit).map_err(|code| (code, exit_for(code)))?;

    let (engine, tag) =
        engine_for(lang).map_err(|code| (code, exit_for(code)))?;

    let buffer = CryptographicBuffer::CreateFromByteArray(&bgra)
        .map_err(|_| (OcrErrorCode::OcrFailed, exit_for(OcrErrorCode::OcrFailed)))?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
    )
    .map_err(|_| (OcrErrorCode::OcrFailed, exit_for(OcrErrorCode::OcrFailed)))?;

    let result = engine
        .RecognizeAsync(&bitmap)
        .and_then(|operation| operation.join())
        .map_err(|_| (OcrErrorCode::OcrFailed, exit_for(OcrErrorCode::OcrFailed)))?;

    let mut lines = Vec::new();
    let ocr_lines = result
        .Lines()
        .map_err(|_| (OcrErrorCode::OcrFailed, exit_for(OcrErrorCode::OcrFailed)))?;
    let line_count = ocr_lines
        .Size()
        .map_err(|_| (OcrErrorCode::OcrFailed, exit_for(OcrErrorCode::OcrFailed)))?;
    for line_index in 0..line_count {
        let line = ocr_lines
            .GetAt(line_index)
            .map_err(|_| (OcrErrorCode::OcrFailed, exit_for(OcrErrorCode::OcrFailed)))?;
        let words = line
            .Words()
            .map_err(|_| (OcrErrorCode::OcrFailed, exit_for(OcrErrorCode::OcrFailed)))?;
        let word_count = words
            .Size()
            .map_err(|_| (OcrErrorCode::OcrFailed, exit_for(OcrErrorCode::OcrFailed)))?;
        let mut out_words = Vec::with_capacity(word_count as usize);
        for word_index in 0..word_count {
            let word = words
                .GetAt(word_index)
                .map_err(|_| (OcrErrorCode::OcrFailed, exit_for(OcrErrorCode::OcrFailed)))?;
            let text = word
                .Text()
                .map(|value| value.to_string_lossy())
                .unwrap_or_default();
            if text.is_empty() || text.len() > rustytext_core::ocr::MAX_WORD_BYTES {
                continue;
            }
            let rect = word
                .BoundingRect()
                .map_err(|_| (OcrErrorCode::OcrFailed, exit_for(OcrErrorCode::OcrFailed)))?;
            // Clamp the engine's slightly noisy boxes into the image.
            let x = rect.X.max(0.0);
            let y = rect.Y.max(0.0);
            let w = rect.Width.max(0.0).min(width as f32 - x);
            let h = rect.Height.max(0.0).min(height as f32 - y);
            if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
                continue;
            }
            out_words.push(WordOut {
                t: text,
                x,
                y,
                w,
                h,
            });
        }
        if !out_words.is_empty() {
            lines.push(LineOut { words: out_words });
        }
    }
    Ok(RecognizeResponse {
        ok: true,
        protocol: PROTOCOL,
        language: tag,
        width,
        height,
        lines,
    })
}

fn list_languages() -> LanguagesResponse {
    let languages = available_languages().unwrap_or_default();
    let user_profile = if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() {
        engine
            .RecognizerLanguage()
            .ok()
            .map(|language| language_tag(&language))
    } else {
        None
    };
    LanguagesResponse {
        ok: true,
        protocol: PROTOCOL,
        version: env!("CARGO_PKG_VERSION").to_string(),
        arch: arch_name().to_string(),
        max_dimension: max_dimension(),
        languages,
        user_profile,
    }
}

enum Mode {
    Recognize { lang: Option<String> },
    ListLanguages,
    Version,
}

fn parse_args() -> Result<Mode, (OcrErrorCode, u8)> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Err((OcrErrorCode::ProtocolError, EXIT_BAD_ARGS));
    }
    let mut mode: Option<Mode> = None;
    let mut protocol: Option<u16> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--protocol" => {
                let value = args
                    .get(index + 1)
                    .and_then(|text| text.parse::<u16>().ok())
                    .ok_or((OcrErrorCode::ProtocolError, EXIT_BAD_ARGS))?;
                protocol = Some(value);
                index += 2;
            }
            "--recognize" => {
                mode = Some(Mode::Recognize { lang: None });
                index += 1;
            }
            "--lang" => {
                let value = args
                    .get(index + 1)
                    .cloned()
                    .ok_or((OcrErrorCode::ProtocolError, EXIT_BAD_ARGS))?;
                match mode.as_mut() {
                    Some(Mode::Recognize { lang }) => *lang = Some(value),
                    _ => return Err((OcrErrorCode::ProtocolError, EXIT_BAD_ARGS)),
                }
                index += 2;
            }
            "--list-languages" => {
                mode = Some(Mode::ListLanguages);
                index += 1;
            }
            "--version" => {
                mode = Some(Mode::Version);
                index += 1;
            }
            _ => return Err((OcrErrorCode::ProtocolError, EXIT_BAD_ARGS)),
        }
    }
    let mode = mode.ok_or((OcrErrorCode::ProtocolError, EXIT_BAD_ARGS))?;
    if let Some(value) = protocol {
        if value != PROTOCOL {
            return Err((OcrErrorCode::ProtocolError, EXIT_UNSUPPORTED_PROTOCOL));
        }
    }
    Ok(mode)
}

fn main() -> ExitCode {
    // SAFETY: called once on the main thread before any WinRT object is used.
    let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if init.is_err() {
        return fail(OcrErrorCode::OcrFailed, exit_for(OcrErrorCode::OcrFailed));
    }
    let mode = match parse_args() {
        Ok(mode) => mode,
        Err((code, exit)) => return fail(code, exit),
    };
    match mode {
        Mode::Version => {
            let response = VersionResponse {
                ok: true,
                protocol: PROTOCOL,
                version: env!("CARGO_PKG_VERSION").to_string(),
                arch: arch_name().to_string(),
            };
            if emit(&response) {
                ExitCode::from(EXIT_OK)
            } else {
                ExitCode::from(EXIT_OUTPUT_TOO_LARGE)
            }
        }
        Mode::ListLanguages => {
            let response = list_languages();
            if emit(&response) {
                ExitCode::from(EXIT_OK)
            } else {
                ExitCode::from(EXIT_OUTPUT_TOO_LARGE)
            }
        }
        Mode::Recognize { lang } => match recognize(lang.as_deref()) {
            Ok(response) => {
                if emit(&response) {
                    ExitCode::from(EXIT_OK)
                } else {
                    let _ = emit(&ErrorResponse {
                        ok: false,
                        protocol: PROTOCOL,
                        code: OcrErrorCode::OutputTooLarge.code().to_string(),
                        message: OcrErrorCode::OutputTooLarge.message().to_string(),
                    });
                    ExitCode::from(EXIT_OUTPUT_TOO_LARGE)
                }
            }
            Err((code, exit)) => fail(code, exit),
        },
    }
}
