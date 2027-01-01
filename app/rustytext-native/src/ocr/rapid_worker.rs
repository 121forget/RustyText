//! Persistent RapidOCR helper worker.
//!
//! Keeping `rustytext-rapidocr.exe --persist` alive avoids re-initializing
//! ONNX Runtime on every screenshot. Requests are length-prefixed PNG frames;
//! responses are length-prefixed protocol-v1 JSON frames. Any timeout, cancel
//! or broken pipe tears the worker down so the next recognition starts clean.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use rustytext_core::ocr::{map_lines, parse_response, Fit, OcrErrorCode, MAX_OUTPUT_BYTES};

use super::job::{JobOutcome, OCR_TIMEOUT};

struct Worker {
    exe: PathBuf,
    child: Child,
    stdin: ChildStdin,
    stdout: Option<ChildStdout>,
}

impl Worker {
    fn spawn(exe: &PathBuf) -> Option<Self> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut child = Command::new(exe)
            .arg("--persist")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .ok()?;
        let stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        Some(Self {
            exe: exe.clone(),
            child,
            stdin,
            stdout: Some(stdout),
        })
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.stdout = None;
    }
}

fn slot() -> &'static Mutex<Option<Worker>> {
    static WORKER: OnceLock<Mutex<Option<Worker>>> = OnceLock::new();
    WORKER.get_or_init(|| Mutex::new(None))
}

/// Terminates the persistent worker (called on uninstall, disable and exit).
pub fn stop() {
    if let Ok(mut guard) = slot().lock() {
        if let Some(mut worker) = guard.take() {
            worker.kill();
        }
    }
}

fn read_frame(stdout: &mut ChildStdout) -> Result<Vec<u8>, OcrErrorCode> {
    let mut len_buf = [0u8; 4];
    stdout
        .read_exact(&mut len_buf)
        .map_err(|_| OcrErrorCode::OcrFailed)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_OUTPUT_BYTES + 1 {
        return Err(OcrErrorCode::OutputTooLarge);
    }
    let mut data = vec![0u8; len];
    stdout
        .read_exact(&mut data)
        .map_err(|_| OcrErrorCode::OcrFailed)?;
    Ok(data)
}

pub fn recognize(
    exe: &PathBuf,
    png: &[u8],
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
    let Ok(mut guard) = slot().lock() else {
        return JobOutcome::Err(OcrErrorCode::OcrFailed);
    };
    let stale = guard.as_ref().is_some_and(|worker| worker.exe != *exe);
    if stale {
        if let Some(mut worker) = guard.take() {
            worker.kill();
        }
    }
    if guard.is_none() {
        match Worker::spawn(exe) {
            Some(worker) => *guard = Some(worker),
            None => return JobOutcome::Err(OcrErrorCode::NotInstalled),
        }
    }
    let worker = guard.as_mut().expect("worker just initialized");
    let frame = (png.len() as u32).to_le_bytes();
    if worker.stdin.write_all(&frame).is_err()
        || worker.stdin.write_all(png).is_err()
        || worker.stdin.flush().is_err()
    {
        worker.kill();
        *guard = None;
        return JobOutcome::Err(OcrErrorCode::OcrFailed);
    }
    let Some(mut stdout) = worker.stdout.take() else {
        worker.kill();
        *guard = None;
        return JobOutcome::Err(OcrErrorCode::OcrFailed);
    };
    // Read on a dedicated thread so the main job thread can enforce the
    // remaining deadline even if the helper stalls mid-frame.
    let (tx, rx) = mpsc::channel();
    let reader = thread::Builder::new()
        .name("rustytext-rapid-read".into())
        .spawn(move || {
            let outcome = read_frame(&mut stdout);
            let _ = tx.send((outcome, stdout));
        });
    let Ok(reader) = reader else {
        worker.kill();
        *guard = None;
        return JobOutcome::Err(OcrErrorCode::OcrFailed);
    };
    let remaining = OCR_TIMEOUT.saturating_sub(started.elapsed());
    let outcome = match rx.recv_timeout(remaining.max(Duration::from_millis(1))) {
        Ok((result, stdout)) => {
            worker.stdout = Some(stdout);
            let _ = reader.join();
            result
        }
        Err(_) => {
            worker.kill();
            *guard = None;
            let _ = reader.join();
            if cancel.load(Ordering::SeqCst) {
                return JobOutcome::Err(OcrErrorCode::Cancelled);
            }
            return JobOutcome::Err(OcrErrorCode::Timeout);
        }
    };
    let data = match outcome {
        Ok(data) => data,
        Err(code) => {
            worker.kill();
            *guard = None;
            return JobOutcome::Err(code);
        }
    };
    match parse_response(&data, fit.width, fit.height) {
        Ok(result) => JobOutcome::Ok {
            lines: map_lines(&result.lines, fit, width, height),
            width: result.width,
            height: result.height,
            language: result.language,
        },
        Err(OcrErrorCode::OcrFailed) => {
            // The helper reported a failure exit code through its JSON envelope.
            worker.kill();
            *guard = None;
            JobOutcome::Err(OcrErrorCode::OcrFailed)
        }
        Err(code) => JobOutcome::Err(code),
    }
}
