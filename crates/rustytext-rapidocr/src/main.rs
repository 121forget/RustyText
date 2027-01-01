//! RapidOCR (PP-OCRv4 ONNX) helper speaking the RustyText OCR protocol v1.
//!
//! Reads a PNG from stdin and writes the same JSON schema as
//! `rustytext-ocr.exe`, so either engine can back the screenshot-to-text
//! session without changes to the delivery pipeline.

use std::env;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::OnceLock;

use image::{ImageFormat, ImageReader};
use rust_onnx_infer::core::DeviceType;
use rust_onnx_infer::engines::ocr::{DetLimitType, OcrPipeline};
use rust_onnx_infer::imaging::Image as InferImage;
use rustytext_core::ocr::{OcrErrorCode, MAX_OUTPUT_BYTES, PROTOCOL, PRODUCT_MAX_IMAGE_DIM};
use serde::Serialize;

const VERSION: &str = "0.6.1-rapidocr";
const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
const MIN_SCORE: f32 = 0.45;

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
    version: &'static str,
    arch: &'static str,
    max_dimension: u32,
    languages: Vec<&'static str>,
}

#[derive(Serialize)]
struct VersionResponse {
    ok: bool,
    protocol: u16,
    version: &'static str,
    arch: &'static str,
}

#[derive(Serialize)]
struct ErrorResponse {
    ok: bool,
    protocol: u16,
    code: &'static str,
    message: String,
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
        code: code.code(),
        message: code.message().to_string(),
    });
    ExitCode::from(exit)
}

fn model_paths() -> (PathBuf, PathBuf, PathBuf) {
    let dir = env::var_os("RUSTYTEXT_RAPIDOCR_MODELS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from("."))
                .join("models")
        });
    (
        dir.join("det.onnx"),
        dir.join("rec.onnx"),
        dir.join("ppocr_keys_v1.txt"),
    )
}

fn pipeline() -> Result<&'static OcrPipeline, OcrErrorCode> {
    static PIPELINE: OnceLock<Result<OcrPipeline, String>> = OnceLock::new();
    let result = PIPELINE.get_or_init(|| {
        let (det, rec, dict) = model_paths();
        let mut engine = OcrPipeline::new(&det, &rec, &dict, DeviceType::Cpu)
            .map_err(|err| err.to_string())?;
        // RapidOCR's default short-side limit preserves small glyphs.
        engine.detector.set_limit_type(DetLimitType::Min);
        engine.detector.set_limit_side_len(736);
        engine.detector.set_det_thresh(0.3);
        engine.detector.set_box_thresh(0.5);
        engine.detector.set_unclip_ratio(1.5);
        Ok(engine)
    });
    result.as_ref().map_err(|_| OcrErrorCode::OcrFailed)
}

/// Splits a recognized line into selectable word chunks and distributes the
/// line box across them by estimated glyph width.
fn split_words(text: &str, x1: f32, y1: f32, x2: f32, y2: f32) -> Vec<WordOut> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        let ascii_word = ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.';
        if !current.is_empty() && (ascii_word != current.chars().next().is_some_and(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')) {
            tokens.push(std::mem::take(&mut current));
        }
        current.push(ch);
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    let weights: Vec<f32> = tokens
        .iter()
        .map(|token| {
            token
                .chars()
                .map(|ch| if ch.is_ascii() { 0.55 } else { 1.0 })
                .sum::<f32>()
                .max(0.55)
        })
        .collect();
    let total: f32 = weights.iter().sum();
    let width = (x2 - x1).max(0.0);
    let height = (y2 - y1).max(0.0);
    let mut cursor = x1;
    tokens
        .into_iter()
        .zip(weights)
        .map(|(t, weight)| {
            let w = width * weight / total;
            let word = WordOut {
                t,
                x: cursor,
                y: y1,
                w,
                h: height,
            };
            cursor += w;
            word
        })
        .collect()
}

fn recognize_frame(engine: &OcrPipeline, input: &[u8]) -> Result<RecognizeResponse, OcrErrorCode> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(OcrErrorCode::ImageTooLarge);
    }
    let dynamic = ImageReader::with_format(io::Cursor::new(input), ImageFormat::Png)
        .decode()
        .map_err(|_| OcrErrorCode::DecodeFailed)?;
    let width = dynamic.width();
    let height = dynamic.height();
    if width == 0 || height == 0 {
        return Err(OcrErrorCode::InvalidImage);
    }
    let image = InferImage::from_dynamic(&dynamic);
    let results = engine
        .recognize(&image)
        .map_err(|_| OcrErrorCode::OcrFailed)?;
    let mut lines = Vec::new();
    for (region, line) in results {
        if line.text.trim().is_empty() || line.score < MIN_SCORE {
            continue;
        }
        let (x1, y1, x2, y2) = region.axis_aligned_bbox();
        let x1 = x1.clamp(0.0, width as f32);
        let y1 = y1.clamp(0.0, height as f32);
        let x2 = x2.clamp(x1, width as f32);
        let y2 = y2.clamp(y1, height as f32);
        let words = split_words(line.text.trim(), x1, y1, x2, y2);
        if !words.is_empty() {
            lines.push(LineOut { words });
        }
    }
    lines.sort_by(|a, b| {
        let ay = a.words[0].y;
        let by = b.words[0].y;
        ay.partial_cmp(&by)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.words[0]
                    .x
                    .partial_cmp(&b.words[0].x)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    Ok(RecognizeResponse {
        ok: true,
        protocol: PROTOCOL,
        language: "zh-Hans-CN+en-US".into(),
        width,
        height,
        lines,
    })
}

fn error_json(code: OcrErrorCode) -> String {
    serde_json::to_string(&ErrorResponse {
        ok: false,
        protocol: PROTOCOL,
        code: code.code(),
        message: code.message().to_string(),
    })
    .unwrap_or_else(|_| "{\"ok\":false}".into())
}

fn recognize() -> ExitCode {
    let mut input = Vec::new();
    if io::stdin()
        .take(MAX_INPUT_BYTES as u64 + 1)
        .read_to_end(&mut input)
        .is_err()
    {
        return fail(OcrErrorCode::NoImage, 10);
    }
    if input.len() > MAX_INPUT_BYTES {
        return fail(OcrErrorCode::ImageTooLarge, 13);
    }
    let engine = match pipeline() {
        Ok(engine) => engine,
        Err(code) => return fail(code, 14),
    };
    match recognize_frame(engine, &input) {
        Ok(response) if emit(&response) => ExitCode::SUCCESS,
        Ok(_) => fail(OcrErrorCode::OutputTooLarge, 17),
        Err(code) => fail(code, 13),
    }
}

/// Length-prefixed persistent mode: avoids re-initializing ONNX Runtime on
/// every screenshot. Each request is `u32 LE len | PNG`; each response is
/// `u32 LE len | JSON` (same protocol v1 payload as one-shot mode).
fn serve_persistent() -> ExitCode {
    let engine = match pipeline() {
        Ok(engine) => engine,
        Err(code) => return fail(code, 14),
    };
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    loop {
        let mut len_buf = [0u8; 4];
        match stdin.read_exact(&mut len_buf) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return ExitCode::SUCCESS,
            Err(_) => return ExitCode::from(10),
        }
        let len = u32::from_le_bytes(len_buf) as usize;
        if len > MAX_INPUT_BYTES {
            let _ = stdout.write_all(&(error_json(OcrErrorCode::ImageTooLarge).len() as u32).to_le_bytes());
            let _ = stdout.write_all(error_json(OcrErrorCode::ImageTooLarge).as_bytes());
            let _ = stdout.flush();
            continue;
        }
        let mut png = vec![0u8; len];
        if stdin.read_exact(&mut png).is_err() {
            return ExitCode::from(10);
        }
        let payload = match recognize_frame(engine, &png) {
            Ok(response) => serde_json::to_string(&response)
                .unwrap_or_else(|_| error_json(OcrErrorCode::OutputTooLarge)),
            Err(code) => error_json(code),
        };
        if payload.len() > MAX_OUTPUT_BYTES {
            let fallback = error_json(OcrErrorCode::OutputTooLarge);
            let _ = stdout.write_all(&(fallback.len() as u32).to_le_bytes());
            let _ = stdout.write_all(fallback.as_bytes());
        } else {
            let _ = stdout.write_all(&(payload.len() as u32).to_le_bytes());
            let _ = stdout.write_all(payload.as_bytes());
        }
        if stdout.flush().is_err() {
            return ExitCode::SUCCESS;
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    let mut do_recognize = false;
    let mut persistent = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--version" => {
                let _ = emit(&VersionResponse {
                    ok: true,
                    protocol: PROTOCOL,
                    version: VERSION,
                    arch: arch_name(),
                });
                return ExitCode::SUCCESS;
            }
            "--list-languages" => {
                let _ = emit(&LanguagesResponse {
                    ok: true,
                    protocol: PROTOCOL,
                    version: VERSION,
                    arch: arch_name(),
                    max_dimension: PRODUCT_MAX_IMAGE_DIM,
                    languages: vec!["zh-Hans-CN", "en-US"],
                });
                return ExitCode::SUCCESS;
            }
            "--persist" => persistent = true,
            "--recognize" => do_recognize = true,
            "--protocol" => index += 1,
            "--lang" => index += 1,
            _ => {}
        }
        index += 1;
    }
    if persistent {
        serve_persistent()
    } else if do_recognize {
        recognize()
    } else {
        eprintln!("usage: rustytext-rapidocr.exe --version | --list-languages | --recognize [--protocol 1] | --persist");
        ExitCode::from(2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_mixed_lines_into_selectable_words() {
        let words = split_words("打开 GPT 文件夹", 10.0, 20.0, 130.0, 40.0);
        let text: String = words.iter().map(|w| w.t.as_str()).collect();
        assert_eq!(text, "打开GPT文件夹");
        assert_eq!(words[0].x, 10.0);
        assert!((words.last().unwrap().x + words.last().unwrap().w - 130.0).abs() < 1e-3);
        assert!(words.iter().all(|w| w.y == 20.0 && w.h == 20.0));
    }
}
