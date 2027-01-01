//! One-shot OCR job: encodes the crop, runs `rustytext-ocr.exe` with parallel
//! pipe handling and a single cancel/timeout teardown path.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, ExtendedColorType, ImageEncoder, Rgb, RgbImage};
use rustytext_core::ocr::{
    fit_dimensions, map_lines, parse_response, Fit, Line, OcrErrorCode, MAX_OUTPUT_BYTES,
};

/// Wall-clock budget from mouse-up covering PNG encoding, process start and OCR.
pub const OCR_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Winrt,
    RapidOcr,
}

#[derive(Debug)]
pub enum JobOutcome {
    Ok {
        lines: Vec<Line>,
        width: u32,
        height: u32,
        language: String,
    },
    Err(OcrErrorCode),
}

pub struct JobHandle {
    cancel: Arc<AtomicBool>,
    slot: Arc<Mutex<Option<JobOutcome>>>,
    thread: Option<JoinHandle<()>>,
}

impl JobHandle {
    /// Signals cancellation and waits for the job thread to reap the helper.
    pub fn cancel_and_join(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    pub fn take_outcome(&self) -> Option<JobOutcome> {
        self.slot.lock().ok()?.take()
    }

    pub fn join(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for JobHandle {
    fn drop(&mut self) {
        self.cancel_and_join();
    }
}

/// Spawns the OCR job thread. The worker posts `notify_msg` to `notify_hwnd`
/// when the outcome is stored in the shared slot.
#[allow(clippy::too_many_arguments)]
pub fn spawn(
    exe: PathBuf,
    engine: Engine,
    pixels: Vec<u32>,
    width: u32,
    height: u32,
    max_dim: u32,
    started: Instant,
    notify_hwnd: isize,
    notify_msg: u32,
) -> JobHandle {
    let cancel = Arc::new(AtomicBool::new(false));
    let slot: Arc<Mutex<Option<JobOutcome>>> = Arc::new(Mutex::new(None));
    let cancel_thread = Arc::clone(&cancel);
    let slot_thread = Arc::clone(&slot);
    let thread = thread::Builder::new()
        .name("rustytext-ocr-job".into())
        .spawn(move || {
            let outcome = run_job(
                &exe,
                engine,
                &pixels,
                width,
                height,
                max_dim,
                started,
                &cancel_thread,
            );
            if let Ok(mut guard) = slot_thread.lock() {
                *guard = Some(outcome);
            }
            if notify_hwnd != 0 {
                use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
                unsafe {
                    let _ = PostMessageW(notify_hwnd as _, notify_msg, 0, 0);
                }
            }
        })
        .ok();
    JobHandle {
        cancel,
        slot,
        thread,
    }
}

fn encode_png(
    pixels: &[u32],
    width: u32,
    height: u32,
    fit: &Fit,
) -> Result<Vec<u8>, OcrErrorCode> {
    let mut rgb = RgbImage::new(width, height);
    if pixels.len() != width as usize * height as usize {
        return Err(OcrErrorCode::InvalidImage);
    }
    for (dst, pixel) in rgb.pixels_mut().zip(pixels.iter()) {
        let [b, g, r, _] = pixel.to_le_bytes();
        *dst = Rgb([r, g, b]);
    }
    let image = if fit.width != width || fit.height != height {
        DynamicImage::ImageRgb8(rgb).resize_exact(fit.width, fit.height, image::imageops::FilterType::Triangle)
    } else {
        DynamicImage::ImageRgb8(rgb)
    };
    let mut png = Vec::new();
    let encoder = PngEncoder::new_with_quality(
        &mut png,
        CompressionType::Fast,
        FilterType::NoFilter,
    );
    let (out_w, out_h) = (image.width(), image.height());
    encoder
        .write_image(image.as_bytes(), out_w, out_h, ExtendedColorType::Rgb8)
        .map_err(|_| OcrErrorCode::DecodeFailed)?;
    if png.len() > MAX_INPUT_BYTES {
        return Err(OcrErrorCode::ImageTooLarge);
    }
    Ok(png)
}

/// Statistical parameters of a crop, computed once and shared by every
/// preprocessing decision so candidates are chosen from the image itself.
#[derive(Clone, Copy, Debug)]
struct ImageStats {
    mean_luma: u32,
    dark_ratio: u32,
    warm_ratio: u32,
    low_contrast: bool,
}

fn channel_luma(r: u8, g: u8, b: u8) -> u32 {
    (u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29) / 256
}

fn is_warm_icon(r: u8, g: u8, b: u8) -> bool {
    r > 120 && r as i32 - b as i32 > 45 && g as i32 - b as i32 > 45
}

fn analyze_image(pixels: &[u32]) -> Option<ImageStats> {
    if pixels.is_empty() {
        return None;
    }
    let mut luma_sum = 0u64;
    let mut dark = 0u64;
    let mut warm = 0u64;
    let mut bins = [0u64; 16];
    for &pixel in pixels {
        let [b, g, r, _] = pixel.to_le_bytes();
        let luma = channel_luma(r, g, b);
        luma_sum += u64::from(luma);
        if luma < 70 {
            dark += 1;
        }
        if is_warm_icon(r, g, b) {
            warm += 1;
        }
        bins[(luma / 16) as usize] += 1;
    }
    let total = pixels.len() as u64;
    // 5th–95th percentile spread approximated from 16 luma bins.
    let mut acc = 0u64;
    let mut p5 = 0u32;
    for (index, count) in bins.iter().enumerate() {
        acc += count;
        if acc * 20 >= total {
            p5 = (index as u32) * 16;
            break;
        }
    }
    acc = 0;
    let mut p95 = 255u32;
    for (index, count) in bins.iter().enumerate() {
        acc += count;
        if acc * 20 >= total * 19 {
            p95 = ((index as u32) + 1) * 16;
            break;
        }
    }
    Some(ImageStats {
        mean_luma: (luma_sum / total) as u32,
        dark_ratio: ((dark * 100) / total) as u32,
        warm_ratio: ((warm * 1000) / total) as u32,
        low_contrast: p95.saturating_sub(p5) < 96,
    })
}

/// Dark-mode UI often pairs light text with a saturated yellow/orange icon,
/// which WinRT OCR misreads as "0"/"G" at larger scales. On dark crops only,
/// replace those saturated warm pixels with the surrounding dark background.
/// Light-background crops are returned unchanged (`None`).
fn suppress_colored_icons(pixels: &[u32], stats: ImageStats) -> Option<Vec<u32>> {
    if pixels.is_empty() || stats.mean_luma > 110 {
        return None;
    }
    let mut bg_sum = [0u64; 3];
    let mut bg_count = 0u64;
    for &pixel in pixels {
        let [b, g, r, _] = pixel.to_le_bytes();
        if channel_luma(r, g, b) < 70 {
            bg_sum[0] += u64::from(r);
            bg_sum[1] += u64::from(g);
            bg_sum[2] += u64::from(b);
            bg_count += 1;
        }
    }
    if bg_count == 0 {
        return None;
    }
    let bg_r = (bg_sum[0] / bg_count) as u8;
    let bg_g = (bg_sum[1] / bg_count) as u8;
    let bg_b = (bg_sum[2] / bg_count) as u8;
    let bg = u32::from_le_bytes([bg_b, bg_g, bg_r, 255]);
    let mut out = Vec::with_capacity(pixels.len());
    let mut changed = false;
    for &pixel in pixels {
        let [b, g, r, _] = pixel.to_le_bytes();
        if is_warm_icon(r, g, b) {
            out.push(bg);
            changed = true;
        } else {
            out.push(pixel);
        }
    }
    changed.then_some(out)
}

/// Linear contrast stretch around the mid-point for low-contrast crops.
/// Applied only when the luma spread is narrow, so normal screenshots stay
/// bit-identical.
fn stretch_contrast(pixels: &[u32], stats: ImageStats) -> Option<Vec<u32>> {
    if !stats.low_contrast || pixels.is_empty() {
        return None;
    }
    let factor = 1.6_f32;
    let mid = stats.mean_luma as f32;
    let mut out = Vec::with_capacity(pixels.len());
    for &pixel in pixels {
        let [b, g, r, _] = pixel.to_le_bytes();
        let stretch = |v: u8| -> u8 {
            ((v as f32 - mid) * factor + mid).round().clamp(0.0, 255.0) as u8
        };
        out.push(u32::from_le_bytes([stretch(b), stretch(g), stretch(r), 255]));
    }
    Some(out)
}

/// Preferred starting scale: small crops toward a 1250 px long edge, capped at 3x.
fn adaptive_factor(width: u32, height: u32, max_dim: u32) -> Result<f32, OcrErrorCode> {
    let base = fit_dimensions(width, height, max_dim)?;
    let long = base.width.max(base.height) as f32;
    Ok((1250.0 / long).clamp(1.0, 3.0))
}

/// Builds a `Fit` for an explicit upscale factor, clamped to `max_dim`.
/// `Fit.scale_x/scale_y` keeps word boxes mapped back to source-crop coords.
fn fit_for_factor(
    width: u32,
    height: u32,
    max_dim: u32,
    factor: f32,
) -> Result<Fit, OcrErrorCode> {
    let base = fit_dimensions(width, height, max_dim)?;
    let max_dim = max_dim.max(64);
    let target_w = (base.width as f32 * factor).round() as u32;
    let target_h = (base.height as f32 * factor).round() as u32;
    let (sent_w, sent_h) = if target_w.max(target_h) > max_dim {
        let scale = max_dim as f32 / target_w.max(target_h) as f32;
        (
            ((target_w as f32 * scale).round() as u32).max(1).min(max_dim),
            ((target_h as f32 * scale).round() as u32).max(1).min(max_dim),
        )
    } else {
        (target_w.max(1), target_h.max(1))
    };
    Ok(Fit {
        width: sent_w,
        height: sent_h,
        scale_x: width as f32 / sent_w as f32,
        scale_y: height as f32 / sent_h as f32,
    })
}

fn ocr_fit(width: u32, height: u32, max_dim: u32) -> Result<Fit, OcrErrorCode> {
    let factor = adaptive_factor(width, height, max_dim)?;
    fit_for_factor(width, height, max_dim, factor)
}

fn exit_code_error(status: std::process::ExitStatus) -> OcrErrorCode {
    match status.code() {
        Some(10) => OcrErrorCode::NoImage,
        Some(11) => OcrErrorCode::DecodeFailed,
        Some(12) => OcrErrorCode::NoOcrLanguage,
        Some(13) => OcrErrorCode::ImageTooLarge,
        Some(14) => OcrErrorCode::OcrFailed,
        Some(15) | Some(16) => OcrErrorCode::ProtocolError,
        Some(17) => OcrErrorCode::OutputTooLarge,
        _ => OcrErrorCode::OcrFailed,
    }
}

fn invoke_helper(
    exe: &PathBuf,
    png: &[u8],
    lang: Option<&str>,
    fit: &Fit,
    width: u32,
    height: u32,
    started: Instant,
    cancel: &AtomicBool,
) -> JobOutcome {
    if cancel.load(Ordering::SeqCst) {
        return JobOutcome::Err(OcrErrorCode::Cancelled);
    }
    if started.elapsed() > OCR_TIMEOUT {
        return JobOutcome::Err(OcrErrorCode::Timeout);
    }

    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut args = vec!["--protocol", "1", "--recognize"];
    if let Some(lang) = lang {
        args.extend_from_slice(&["--lang", lang]);
    }
    let child = Command::new(exe)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return JobOutcome::Err(OcrErrorCode::NotInstalled);
        }
        Err(_) => return JobOutcome::Err(OcrErrorCode::OcrFailed),
    };

    // Drain stdout on its own thread so a large result can never block the
    // helper's writes, and drain stderr so it cannot fill its pipe either.
    let overflow = Arc::new(AtomicBool::new(false));
    let overflow_thread = Arc::clone(&overflow);
    let stdout = child.stdout.take();
    let stdout_reader = thread::spawn(move || -> Vec<u8> {
        let Some(stdout) = stdout else {
            return Vec::new();
        };
        let mut data = Vec::new();
        let mut limited = stdout.take(MAX_OUTPUT_BYTES as u64 + 1);
        if limited.read_to_end(&mut data).is_err() {
            return data;
        }
        if data.len() > MAX_OUTPUT_BYTES {
            overflow_thread.store(true, Ordering::SeqCst);
            data.truncate(MAX_OUTPUT_BYTES);
        }
        data
    });
    let stderr = child.stderr.take();
    let stderr_reader = thread::spawn(move || {
        if let Some(stderr) = stderr {
            let mut sink = Vec::new();
            let _ = stderr.take(64 * 1024).read_to_end(&mut sink);
        }
    });

    // Write stdin on this job thread and close it immediately so the helper
    // sees EOF; a broken pipe means the helper exited early (read its status).
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(png);
    }

    let status = loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return JobOutcome::Err(OcrErrorCode::Cancelled);
        }
        if started.elapsed() > OCR_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return JobOutcome::Err(OcrErrorCode::Timeout);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return JobOutcome::Err(OcrErrorCode::OcrFailed);
            }
        }
    };
    let stdout = stdout_reader.join().unwrap_or_default();
    let _ = stderr_reader.join();
    if overflow.load(Ordering::SeqCst) {
        return JobOutcome::Err(OcrErrorCode::OutputTooLarge);
    }
    match parse_response(&stdout, fit.width, fit.height) {
        Ok(result) => JobOutcome::Ok {
            lines: map_lines(&result.lines, fit, width, height),
            width: result.width,
            height: result.height,
            language: result.language,
        },
        Err(code) => {
            if !status.success() {
                JobOutcome::Err(exit_code_error(status))
            } else {
                JobOutcome::Err(code)
            }
        }
    }
}

/// Favors coherent words over stray single-character ASCII guesses from icons.
fn result_quality(lines: &[Line]) -> i32 {
    lines
        .iter()
        .flat_map(|line| line.words.iter())
        .map(|word| {
            let chars = word.text.chars().count() as i32;
            if chars == 1 && word.text.is_ascii() {
                -1
            } else {
                chars
            }
        })
        .sum()
}

fn has_single_ascii(lines: &[Line]) -> bool {
    lines.iter().flat_map(|line| line.words.iter()).any(|word| {
        word.text.chars().count() == 1 && word.text.is_ascii()
    })
}

/// A clean result has at least two coherent characters and no lone ASCII
/// fragment (WinRT OCR commonly misreads a folder icon as "0"/"G").
fn is_clean(lines: &[Line]) -> bool {
    !lines.is_empty()
        && !has_single_ascii(lines)
        && result_quality(lines) >= 2
}

/// One OCR candidate: scale, language hint, and preprocessed pixel variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Plan {
    factor_key: u32,
    lang: Option<&'static str>,
    variant: usize,
}

/// Derives preprocessing plans from measured image parameters. The common
/// case needs only 1–2 helper processes; deeper fallbacks run only when the
/// first wave produced no clean result.
fn build_plans(
    engine: Engine,
    width: u32,
    height: u32,
    max_dim: u32,
    stats: ImageStats,
    variants: usize,
) -> (Vec<Plan>, Vec<Plan>) {
    let dark_ui = stats.mean_luma <= 110 && stats.dark_ratio >= 40;
    let clean_variant = if variants > 1 { 1 } else { 0 };
    let enhanced_variant = if variants > 2 { 2 } else { clean_variant };
    let key = |factor: f32| -> u32 { (factor * 100.0).round() as u32 };
    let plan = |factor: f32, lang: Option<&'static str>, variant: usize| Plan {
        factor_key: key(factor),
        lang,
        variant: variant.min(variants.saturating_sub(1)),
    };
    let primary_factor = match adaptive_factor(width, height, max_dim) {
        Ok(factor) => factor,
        Err(_) => 1.0,
    };
    if engine == Engine::RapidOcr {
        // RapidOCR's DBNet uses short-side limit scaling and handles small
        // glyphs natively; original pixels are the fastest and most accurate
        // first pass, with a modest 2x fallback only when needed.
        return (
            vec![plan(1.0, None, clean_variant)],
            vec![plan(2.0, None, enhanced_variant)],
        );
    }
    if dark_ui {
        // Dark-mode UI labels: 2x with warm-icon suppression is the stable
        // sweet spot; two languages in parallel cover CJK and short Latin.
        let factor = if width.max(height) >= 900 {
            primary_factor
        } else {
            2.0
        };
        (
            vec![
                plan(factor, None, clean_variant),
                plan(factor, Some("en-US"), clean_variant),
            ],
            vec![
                plan(3.0, Some("en-US"), clean_variant),
                plan(2.0, None, 0),
                plan(primary_factor, None, 0),
            ],
        )
    } else {
        // Light-background text: a single adaptive pass covers most crops.
        (
            vec![plan(primary_factor, None, enhanced_variant)],
            vec![
                plan(2.0, Some("en-US"), enhanced_variant),
                plan(primary_factor, Some("en-US"), enhanced_variant),
                plan(3.0, None, enhanced_variant),
            ],
        )
    }
}

fn run_wave(
    exe: &PathBuf,
    plans: &[Plan],
    variants: &[Vec<u32>],
    width: u32,
    height: u32,
    max_dim: u32,
    started: Instant,
    cancel: &AtomicBool,
    wave_cancel: &Arc<AtomicBool>,
    encoded: &mut Vec<(usize, u32, u32, Vec<u8>)>,
    best: &mut Option<JobOutcome>,
    fatal: &mut Option<JobOutcome>,
) -> bool {
    let mut jobs: Vec<thread::JoinHandle<()>> = Vec::new();
    let (tx, rx) = std::sync::mpsc::channel::<JobOutcome>();
    for &plan in plans {
        let fit = match fit_for_factor(width, height, max_dim, plan.factor_key as f32 / 100.0) {
            Ok(fit) => fit,
            Err(_) => continue,
        };
        let png = match encoded.iter().find(|(v, w, h, _)| {
            *v == plan.variant && *w == fit.width && *h == fit.height
        }) {
            Some((_, _, _, data)) => data.clone(),
            None => {
                let data = match encode_png(&variants[plan.variant], width, height, &fit) {
                    Ok(data) => data,
                    Err(code) => {
                        wave_cancel.store(true, Ordering::SeqCst);
                        for handle in jobs {
                            let _ = handle.join();
                        }
                        if fatal.is_none() {
                            *fatal = Some(JobOutcome::Err(code));
                        }
                        return false;
                    }
                };
                encoded.push((plan.variant, fit.width, fit.height, data.clone()));
                data
            }
        };
        let exe = exe.clone();
        let local_cancel = Arc::clone(wave_cancel);
        let tx = tx.clone();
        let handle = thread::Builder::new().name("rustytext-ocr-pass".into()).spawn(move || {
            let outcome = invoke_helper(
                &exe,
                &png,
                plan.lang,
                &fit,
                width,
                height,
                started,
                &local_cancel,
            );
            let _ = tx.send(outcome);
        });
        if let Ok(handle) = handle {
            jobs.push(handle);
        }
    }
    drop(tx);
    let mut clean = false;
    let remaining = jobs.len();
    let mut received = 0;
    while received < remaining {
        if cancel.load(Ordering::SeqCst) || started.elapsed() > OCR_TIMEOUT {
            wave_cancel.store(true, Ordering::SeqCst);
            break;
        }
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(outcome) => {
                received += 1;
                if matches!(
                    outcome,
                    JobOutcome::Err(
                        OcrErrorCode::Timeout
                            | OcrErrorCode::Cancelled
                            | OcrErrorCode::NotInstalled
                    )
                ) {
                    if fatal.is_none() {
                        *fatal = Some(outcome);
                    }
                    continue;
                }
                let better = match (&best, &outcome) {
                    (None, _) => true,
                    (Some(JobOutcome::Ok { lines: a, .. }), JobOutcome::Ok { lines: b, .. }) => {
                        result_quality(b) > result_quality(a)
                    }
                    (Some(JobOutcome::Err(_)), JobOutcome::Ok { .. }) => true,
                    _ => false,
                };
                if better {
                    *best = Some(outcome);
                }
                if let Some(JobOutcome::Ok { lines, .. }) = &best {
                    if is_clean(lines) {
                        clean = true;
                        wave_cancel.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    wave_cancel.store(true, Ordering::SeqCst);
    for handle in jobs {
        let _ = handle.join();
    }
    clean
}

/// RapidOCR's DBNet handles small glyphs natively; use the persistent worker
/// at 1x first and only escalate to a 2x preprocessed pass when the first
/// result is empty or visibly fragmented.
fn run_rapid(
    exe: &PathBuf,
    variants: &[Vec<u32>],
    width: u32,
    height: u32,
    max_dim: u32,
    started: Instant,
    cancel: &AtomicBool,
) -> JobOutcome {
    let mut best: Option<JobOutcome> = None;
    for (factor, variant) in [(1.0, 0), (2.0, variants.len().saturating_sub(1))] {
        if cancel.load(Ordering::SeqCst) || started.elapsed() > OCR_TIMEOUT {
            break;
        }
        let fit = match fit_for_factor(width, height, max_dim, factor) {
            Ok(fit) => fit,
            Err(code) => return best.unwrap_or(JobOutcome::Err(code)),
        };
        let png = match encode_png(&variants[variant], width, height, &fit) {
            Ok(png) => png,
            Err(code) => return best.unwrap_or(JobOutcome::Err(code)),
        };
        let outcome = super::rapid_worker::recognize(
            exe,
            &png,
            &fit,
            width,
            height,
            started,
            cancel,
        );
        if matches!(
            outcome,
            JobOutcome::Err(
                OcrErrorCode::Timeout
                    | OcrErrorCode::Cancelled
                    | OcrErrorCode::NotInstalled
            )
        ) {
            return best.unwrap_or(outcome);
        }
        let better = match (&best, &outcome) {
            (None, _) => true,
            (Some(JobOutcome::Ok { lines: a, .. }), JobOutcome::Ok { lines: b, .. }) => {
                result_quality(b) > result_quality(a)
            }
            (Some(JobOutcome::Err(_)), JobOutcome::Ok { .. }) => true,
            _ => false,
        };
        if better {
            best = Some(outcome);
        }
        if let Some(JobOutcome::Ok { lines, .. }) = &best {
            if is_clean(lines) {
                break;
            }
        }
    }
    best.unwrap_or(JobOutcome::Err(OcrErrorCode::OcrFailed))
}

/// Adapts image parameters (luma, contrast, warm-icon ratio) to a small
/// candidate set, preferring one fast pass and escalating only when needed.
/// Each pass maps its word boxes back to the source crop coordinates.
fn run_job(
    exe: &PathBuf,
    engine: Engine,
    pixels: &[u32],
    width: u32,
    height: u32,
    max_dim: u32,
    started: Instant,
    cancel: &AtomicBool,
) -> JobOutcome {
    if cancel.load(Ordering::SeqCst) {
        return JobOutcome::Err(OcrErrorCode::Cancelled);
    }
    let stats = match analyze_image(pixels) {
        Some(stats) => stats,
        None => return JobOutcome::Err(OcrErrorCode::InvalidImage),
    };
    let mut variants = vec![pixels.to_vec()];
    if let Some(clean) = suppress_colored_icons(pixels, stats) {
        variants.push(clean);
    }
    if let Some(stretched) = stretch_contrast(&variants[variants.len() - 1], stats) {
        variants.push(stretched);
    }
    if engine == Engine::RapidOcr {
        return run_rapid(exe, &variants, width, height, max_dim, started, cancel);
    }
    let (primary, fallback) = build_plans(engine, width, height, max_dim, stats, variants.len());
    let wave_cancel = Arc::new(AtomicBool::new(false));
    let mut encoded = Vec::new();
    let mut best = None;
    let mut fatal = None;
    let mut clean = run_wave(
        exe,
        &primary,
        &variants,
        width,
        height,
        max_dim,
        started,
        cancel,
        &wave_cancel,
        &mut encoded,
        &mut best,
        &mut fatal,
    );
    if !clean && !cancel.load(Ordering::SeqCst) && started.elapsed() <= OCR_TIMEOUT {
        wave_cancel.store(false, Ordering::SeqCst);
        let mut seen: Vec<Plan> = primary.clone();
        let mut remaining_plans: Vec<Plan> = Vec::new();
        for plan in fallback {
            if !seen.contains(&plan) {
                seen.push(plan);
                remaining_plans.push(plan);
            }
        }
        clean = run_wave(
            exe,
            &remaining_plans,
            &variants,
            width,
            height,
            max_dim,
            started,
            cancel,
            &wave_cancel,
            &mut encoded,
            &mut best,
            &mut fatal,
        );
    }
    if cancel.load(Ordering::SeqCst) {
        return JobOutcome::Err(OcrErrorCode::Cancelled);
    }
    let _ = clean;
    best.or(fatal).unwrap_or(JobOutcome::Err(OcrErrorCode::OcrFailed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustytext_core::ocr::Word;

    #[test]
    fn ocr_fit_upscales_small_crops_and_maps_words_back_to_source() {
        let fit = ocr_fit(315, 83, 2600).unwrap();
        assert_eq!((fit.width, fit.height), (945, 249));
        assert!((fit.scale_x - 1.0 / 3.0).abs() < 1e-4);
        assert!((fit.scale_y - 1.0 / 3.0).abs() < 1e-4);
        let line = Line {
            words: vec![Word {
                text: "字".into(),
                x: 100.0,
                y: 32.0,
                w: 40.0,
                h: 19.0,
            }],
        };
        let mapped = map_lines(&[line], &fit, 315, 83);
        assert!((mapped[0].words[0].x - 100.0 / 3.0).abs() < 1e-3);
        assert!((mapped[0].words[0].y - 32.0 / 3.0).abs() < 1e-3);
        assert!((mapped[0].words[0].w - 40.0 / 3.0).abs() < 1e-3);
        assert!((mapped[0].words[0].h - 19.0 / 3.0).abs() < 1e-3);
    }

    #[test]
    fn ocr_fit_targets_1250_long_edge_and_never_exceeds_max_dimension() {
        let fit = ocr_fit(398, 221, 2600).unwrap();
        assert_eq!((fit.width, fit.height), (1194, 663));
        let fit = ocr_fit(900, 600, 2600).unwrap();
        assert_eq!(fit.width, 1250);
        let fit = ocr_fit(1400, 800, 2600).unwrap();
        assert_eq!((fit.width, fit.height), (1400, 800));
        let fit = ocr_fit(3000, 2000, 2600).unwrap();
        assert!(fit.width <= 2600 && fit.height <= 2600);
        assert!(fit.scale_x > 0.0 && fit.scale_y > 0.0);
    }

    #[test]
    fn clean_result_prefers_coherent_words_over_icon_fragments() {
        let word = |text: &str| Word {
            text: text.into(),
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 10.0,
        };
        let fragmented = vec![Line {
            words: vec![word("0"), word("毕"), word("设")],
        }];
        let clean = vec![Line {
            words: vec![word("毕"), word("设")],
        }];
        assert!(!is_clean(&fragmented));
        assert!(is_clean(&clean));
        assert!(result_quality(&clean) > result_quality(&fragmented));

        let latin = vec![Line {
            words: vec![word("0"), word("G"), word("PT")],
        }];
        assert!(!is_clean(&latin));
        assert!(is_clean(&[Line {
            words: vec![word("GPT")],
        }]));
        assert!(!is_clean(&[]));
    }

    #[test]
    fn icon_suppression_only_applies_to_dark_crops_with_warm_icons() {
        let dark = u32::from_le_bytes([40, 30, 20, 255]);
        let yellow = u32::from_le_bytes([30, 200, 245, 255]);
        let white = u32::from_le_bytes([255, 255, 255, 255]);
        let pixels = vec![dark, yellow, white, dark, dark, dark, dark, dark];
        let stats = analyze_image(&pixels).unwrap();
        let cleaned = suppress_colored_icons(&pixels, stats).expect("dark crop");
        assert_ne!(cleaned[1], yellow);
        assert_eq!(cleaned[1], cleaned[0]);
        assert_eq!(cleaned[2], white);

        // A light-background crop must stay untouched.
        let light = vec![white, yellow, white, white];
        let light_stats = analyze_image(&light).unwrap();
        assert!(suppress_colored_icons(&light, light_stats).is_none());
    }

    #[test]
    fn adaptive_plans_scale_with_image_statistics() {
        let dark = ImageStats {
            mean_luma: 40,
            dark_ratio: 80,
            warm_ratio: 10,
            low_contrast: false,
        };
        let (primary, fallback) = build_plans(Engine::Winrt, 398, 221, 2600, dark, 2);
        assert_eq!(primary.len(), 2);
        assert_eq!(primary[0].factor_key, 200);
        assert_eq!(primary[0].variant, 1);
        assert_eq!(primary[1].lang, Some("en-US"));
        assert!(!fallback.is_empty());

        let light = ImageStats {
            mean_luma: 235,
            dark_ratio: 5,
            warm_ratio: 0,
            low_contrast: false,
        };
        let (primary, fallback) = build_plans(Engine::Winrt, 900, 600, 2600, light, 1);
        assert_eq!(primary.len(), 1);
        assert_eq!(primary[0].factor_key, 139);
        assert!(!fallback.is_empty());

        let (primary, fallback) = build_plans(Engine::RapidOcr, 398, 221, 2600, dark, 2);
        assert_eq!(primary.len(), 1);
        assert_eq!(primary[0].factor_key, 100);
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].factor_key, 200);
    }
}
