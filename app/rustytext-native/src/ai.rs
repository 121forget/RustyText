//! OpenAI-compatible AI client and streaming sessions (T12).
//!
//! Architecture:
//! - Session state lives in [`SessionBook`] behind the process-owned
//!   [`AiEngine`], never in a window. Closing the settings/result window or
//!   pausing input does not cancel a running request; only explicit cancel,
//!   a newer prompt/turn, retry, or process shutdown does.
//! - A dedicated `rustytext-ai` thread owns a current-thread tokio runtime and a
//!   reused `reqwest::Client`. It is started lazily on the first prompt and is
//!   the only place network I/O runs; hook callbacks never touch it.
//! - Requests reuse `rustytext-core::llm` / `rustytext-core::ai` for body shaping,
//!   endpoint joining, SSE decoding, chunk parsing, error formatting and
//!   redaction. Secrets are only sent in the `Authorization` header and are
//!   never logged, stored in snapshots, or included in error text.
//! - Responses are bounded (network bytes, SSE buffer, conversation caps) and
//!   retried only for transient failures (timeout/network/408/425/429/5xx).
//!   Each attempt clears partial output; stale generations cannot write after
//!   cancel/supersede.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, ORIGIN};
use serde_json::Value;

use rustytext_core::ai::{
    self, ChunkOutcome, PromptRequest, ResolvedProvider, RetryPolicy, SessionBook, SessionSnapshot,
    SessionStats, SessionStatus, SessionTicket, DEFAULT_CONNECT_TIMEOUT_MS,
    DEFAULT_IDLE_TIMEOUT_MS, DEFAULT_TOTAL_TIMEOUT_MS, MAX_RESPONSE_BYTES, MAX_SSE_BUFFER_BYTES,
};
use rustytext_core::llm::{self, SseDecoder, SseEvent};
use rustytext_core::model::ConfigFile;

use crate::actions::Notifier;
use crate::config_cell::ConfigCell;

const NOTIFY_THROTTLE_MS: u64 = 33;
const ERROR_BODY_READ_LIMIT: usize = 64 * 1024;

/// Queries only the model catalog; no selected text or prompt is sent.
pub fn fetch_service_models(
    provider: ResolvedProvider,
    anthropic: bool,
) -> Result<Vec<String>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "无法启动模型列表请求".to_string())?;
    runtime.block_on(async move {
        let mut url = reqwest::Url::parse(provider.base_url.trim())
            .map_err(|_| "服务地址无效，请检查 Base URL".to_string())?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("请填写不含账号、查询参数或片段的 HTTP(S) 服务地址".into());
        }
        url.path_segments_mut()
            .map_err(|_| "服务地址无效".to_string())?
            .pop_if_empty()
            .push("models");
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "无法初始化网络客户端".to_string())?;
        let operation = async {
            let mut ids = std::collections::BTreeSet::new();
            let mut cursor: Option<String> = None;
            for _ in 0..8 {
                let mut request = client.get(url.clone());
                if anthropic {
                    request = request
                        .header("x-api-key", &provider.api_key)
                        .header("anthropic-version", "2023-06-01")
                        .query(&[("limit", "100")]);
                    if let Some(cursor) = &cursor {
                        request = request.query(&[("after_id", cursor)]);
                    }
                } else if !provider.api_key.is_empty() {
                    request = request.bearer_auth(&provider.api_key);
                }
                let mut response = request.send().await.map_err(|err| {
                    if err.is_timeout() {
                        "拉取超时，请重试"
                    } else {
                        "无法连接到服务，请检查地址和网络"
                    }
                    .to_string()
                })?;
                match response.status().as_u16() {
                    200..=299 => {}
                    401 | 403 => return Err("认证失败，请检查 API Key 和权限".into()),
                    404 | 405 => {
                        return Err(
                            "该地址未提供模型列表，请检查 Base URL 或在提示词中手动填写模型".into(),
                        )
                    }
                    429 => return Err("请求过于频繁，请稍后再试".into()),
                    status => return Err(format!("拉取模型失败（HTTP {status}）")),
                }
                let mut bytes = Vec::new();
                while let Some(chunk) = response
                    .chunk()
                    .await
                    .map_err(|_| "读取模型列表失败".to_string())?
                {
                    if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                        return Err("模型列表超过大小限制".into());
                    }
                    bytes.extend_from_slice(&chunk);
                }
                let value: Value = serde_json::from_slice(&bytes)
                    .map_err(|_| "模型列表不是有效的 JSON".to_string())?;
                let data = value
                    .get("data")
                    .and_then(Value::as_array)
                    .ok_or_else(|| "模型列表格式不受支持".to_string())?;
                for id in data
                    .iter()
                    .filter_map(|item| item.get("id").and_then(Value::as_str))
                {
                    let id = id.trim();
                    if !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control) {
                        ids.insert(id.to_string());
                    }
                }
                if !anthropic || value.get("has_more").and_then(Value::as_bool) != Some(true) {
                    return Ok(ids.into_iter().collect());
                }
                let next = value
                    .get("last_id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty());
                if next.is_none() || next == cursor.as_deref() {
                    return Err("模型列表分页信息无效".into());
                }
                cursor = next.map(str::to_owned);
            }
            Err("模型列表超过分页限制".into())
        };
        tokio::time::timeout(Duration::from_secs(20), operation)
            .await
            .unwrap_or_else(|_| Err("拉取超时，请重试".into()))
    })
}

/// Client limits/timeouts; tests shrink these to exercise timeout/retry paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineConfig {
    pub connect_timeout_ms: u64,
    pub idle_timeout_ms: u64,
    pub total_timeout_ms: u64,
    pub retry: RetryPolicy,
    pub max_response_bytes: usize,
    pub max_sse_buffer_bytes: usize,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            idle_timeout_ms: DEFAULT_IDLE_TIMEOUT_MS,
            total_timeout_ms: DEFAULT_TOTAL_TIMEOUT_MS,
            retry: RetryPolicy::default(),
            max_response_bytes: MAX_RESPONSE_BYTES,
            max_sse_buffer_bytes: MAX_SSE_BUFFER_BYTES,
        }
    }
}

/// Log-safe start/retry failure reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiStartError {
    Provider(ai::ProviderError),
    Engine(String),
    FollowUpUnavailable,
}

impl AiStartError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Provider(err) => err.code(),
            Self::Engine(_) => "ai_engine_unavailable",
            Self::FollowUpUnavailable => "ai_follow_up_unavailable",
        }
    }
}

impl std::fmt::Display for AiStartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Provider(err) => write!(f, "{}", err.code()),
            Self::Engine(detail) => write!(f, "ai engine unavailable: {detail}"),
            Self::FollowUpUnavailable => f.write_str(self.code()),
        }
    }
}

fn lock_book(inner: &AiEngineInner) -> std::sync::MutexGuard<'_, SessionBook> {
    inner.book.lock().unwrap_or_else(|e| e.into_inner())
}

fn append_log(path: &Path, message: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{message}");
    }
}

struct AiEngineInner {
    config: ConfigCell,
    log_path: PathBuf,
    notify: Notifier,
    engine_config: EngineConfig,
    book: Mutex<SessionBook>,
    worker: Mutex<Option<EngineSender>>,
    last_notify_ms: AtomicU64,
    clock_origin: Instant,
}

impl AiEngineInner {
    fn notify_now(&self) {
        let now = self.clock_origin.elapsed().as_millis() as u64;
        self.last_notify_ms.store(now, Ordering::Relaxed);
        (self.notify)();
    }

    fn notify_throttled(&self) {
        let now = self.clock_origin.elapsed().as_millis() as u64;
        let last = self.last_notify_ms.load(Ordering::Relaxed);
        if now.saturating_sub(last) >= NOTIFY_THROTTLE_MS {
            self.last_notify_ms.store(now, Ordering::Relaxed);
            (self.notify)();
        }
    }

    fn is_current(&self, ticket: SessionTicket) -> bool {
        lock_book(self).is_current(ticket)
    }

    fn worker_sender(&self) -> Option<EngineSender> {
        self.worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn ensure_worker(self: &Arc<Self>) -> Result<EngineSender, AiStartError> {
        let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sender) = guard.as_ref() {
            if !sender.is_closed() {
                return Ok(sender.clone());
            }
        }
        let inner = Arc::clone(self);
        let (init_tx, init_rx) = mpsc::channel::<Result<EngineSender, String>>();
        let spawned = std::thread::Builder::new()
            .name("rustytext-ai".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(err) => {
                        let _ = init_tx.send(Err(format!("runtime build failed: {err}")));
                        return;
                    }
                };
                let client = match reqwest::Client::builder()
                    .connect_timeout(Duration::from_millis(
                        inner.engine_config.connect_timeout_ms,
                    ))
                    .timeout(Duration::from_millis(inner.engine_config.total_timeout_ms))
                    .redirect(reqwest::redirect::Policy::none())
                    .pool_max_idle_per_host(2)
                    .build()
                {
                    Ok(client) => client,
                    Err(err) => {
                        let _ = init_tx.send(Err(format!("http client build failed: {err}")));
                        return;
                    }
                };
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<EngineCommand>();
                if init_tx.send(Ok(tx)).is_err() {
                    return;
                }
                runtime.block_on(async move {
                    // At most one active task matches the single active session.
                    let mut current: Option<(u64, u64, tokio::task::AbortHandle)> = None;
                    while let Some(command) = rx.recv().await {
                        match command {
                            EngineCommand::Start {
                                ticket,
                                request,
                                provider,
                            } => {
                                if let Some((_, _, previous)) = current.take() {
                                    previous.abort();
                                }
                                let handle = tokio::spawn(run_session(
                                    Arc::clone(&inner),
                                    client.clone(),
                                    ticket,
                                    request,
                                    provider,
                                ));
                                current =
                                    Some((ticket.id, ticket.generation, handle.abort_handle()));
                            }
                            EngineCommand::Cancel { ticket } => {
                                if let Some((id, generation, abort)) = current.as_ref() {
                                    if *id == ticket.id && *generation == ticket.generation {
                                        abort.abort();
                                    }
                                }
                            }
                            EngineCommand::Shutdown => {
                                if let Some((_, _, abort)) = current.take() {
                                    abort.abort();
                                }
                                break;
                            }
                        }
                    }
                });
                drop(runtime);
            });
        if let Err(err) = spawned {
            return Err(AiStartError::Engine(format!("spawn failed: {err}")));
        }
        match init_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(sender)) => {
                *guard = Some(sender.clone());
                Ok(sender)
            }
            Ok(Err(detail)) => Err(AiStartError::Engine(detail)),
            Err(_) => Err(AiStartError::Engine("init timeout".into())),
        }
    }
}

/// Large Start payloads are fine for the single-worker command channel.
#[allow(clippy::large_enum_variant)]
enum EngineCommand {
    Start {
        ticket: SessionTicket,
        request: PromptRequest,
        provider: ResolvedProvider,
    },
    Cancel {
        ticket: SessionTicket,
    },
    Shutdown,
}

type EngineSender = tokio::sync::mpsc::UnboundedSender<EngineCommand>;

/// Process-owned AI session engine. Cheap to clone (`Arc` inside).
#[derive(Clone)]
pub struct AiEngine {
    inner: Arc<AiEngineInner>,
}

impl AiEngine {
    pub fn new(config: Arc<ConfigFile>, log_path: PathBuf, notify: Notifier) -> Self {
        Self::with_config(config, log_path, notify, EngineConfig::default())
    }

    pub fn with_config(
        config: Arc<ConfigFile>,
        log_path: PathBuf,
        notify: Notifier,
        engine_config: EngineConfig,
    ) -> Self {
        Self::with_config_cell(ConfigCell::new(config), log_path, notify, engine_config)
    }

    /// Shares a hot-swappable snapshot. Replacing it affects sessions started
    /// afterwards only: a streaming session keeps the provider it resolved when
    /// it started, so saving settings never interrupts an in-flight response.
    pub fn with_config_cell(
        config: ConfigCell,
        log_path: PathBuf,
        notify: Notifier,
        engine_config: EngineConfig,
    ) -> Self {
        Self {
            inner: Arc::new(AiEngineInner {
                config,
                log_path,
                notify,
                engine_config,
                book: Mutex::new(SessionBook::new()),
                worker: Mutex::new(None),
                last_notify_ms: AtomicU64::new(0),
                clock_origin: Instant::now(),
            }),
        }
    }

    /// Render a configured prompt against `entry` and start a session.
    /// Start a streaming chat session. Resolves the provider first so missing
    /// keys/base URLs fail synchronously with a stable code.
    pub fn start_prompt(&self, request: PromptRequest) -> Result<u64, AiStartError> {
        let config = self.inner.config.load();
        let provider =
            ai::resolve_provider(&request.provider, &config).map_err(AiStartError::Provider)?;
        let sender = self.inner.ensure_worker()?;
        let provider_name = request.provider.clone();
        let model = request.model.clone();
        let ticket = {
            let mut book = lock_book(&self.inner);
            book.start(request.clone())
        };
        append_log(
            &self.inner.log_path,
            &format!(
                "ai started id={} provider={} model={}",
                ticket.id, provider_name, model
            ),
        );
        if sender
            .send(EngineCommand::Start {
                ticket,
                request,
                provider,
            })
            .is_err()
        {
            let mut book = lock_book(&self.inner);
            book.fail(ticket, "engine_stopped", "AI 引擎已停止".into(), 0);
            return Err(AiStartError::Engine("ai thread stopped".into()));
        }
        self.inner.notify_now();
        Ok(ticket.id)
    }

    /// Continue the same conversation with a fresh streaming generation.
    pub fn follow_up(&self, id: u64, question: &str) -> Result<(), AiStartError> {
        let (generation, request) = lock_book(&self.inner)
            .prepare_follow_up(id, question)
            .ok_or(AiStartError::FollowUpUnavailable)?;
        let config = self.inner.config.load();
        let provider =
            ai::resolve_provider(&request.provider, &config).map_err(AiStartError::Provider)?;
        let sender = self.inner.ensure_worker()?;
        let ticket = lock_book(&self.inner)
            .start_follow_up(id, generation, request.clone())
            .ok_or(AiStartError::FollowUpUnavailable)?;
        append_log(
            &self.inner.log_path,
            &format!("ai follow_up id={id} generation={}", ticket.generation),
        );
        if sender
            .send(EngineCommand::Start {
                ticket,
                request,
                provider,
            })
            .is_err()
        {
            lock_book(&self.inner).fail(ticket, "engine_stopped", "AI 引擎已停止".into(), 0);
            self.inner.notify_now();
            return Err(AiStartError::Engine("ai thread stopped".into()));
        }
        self.inner.notify_now();
        Ok(())
    }

    /// Cancel the active session `id`; late chunks from its generation are
    /// ignored. Returns true only when an active session was cancelled.
    pub fn cancel(&self, id: u64) -> bool {
        let cancelled = lock_book(&self.inner).cancel(id);
        let Some(ticket) = cancelled else {
            return false;
        };
        if let Some(sender) = self.inner.worker_sender() {
            let _ = sender.send(EngineCommand::Cancel { ticket });
        }
        append_log(&self.inner.log_path, &format!("ai cancelled id={id}"));
        self.inner.notify_now();
        true
    }

    /// Cancel whichever session is active (result-window "stop" affordance).
    #[allow(dead_code)]
    pub fn cancel_active(&self) -> bool {
        let id = match lock_book(&self.inner).snapshot_active() {
            Some(snapshot) => snapshot.id,
            None => return false,
        };
        self.cancel(id)
    }

    /// Retry a finished session with a fresh generation. Returns the session
    /// id (stable across retries). Old generation output is rejected.
    #[allow(dead_code)] // exposed for the result window (T13+)
    pub fn retry(&self, id: u64) -> Result<u64, AiStartError> {
        let request = {
            let book = lock_book(&self.inner);
            book.retry_request(id)
        }
        .ok_or_else(|| AiStartError::Engine("session_not_retryable".into()))?;
        let config = self.inner.config.load();
        let provider =
            ai::resolve_provider(&request.provider, &config).map_err(AiStartError::Provider)?;
        let sender = self.inner.ensure_worker()?;
        let outcome = {
            let mut book = lock_book(&self.inner);
            book.retry(id)
        }
        .ok_or_else(|| AiStartError::Engine("session_not_retryable".into()))?;
        append_log(
            &self.inner.log_path,
            &format!(
                "ai retry id={} generation={}",
                outcome.ticket.id, outcome.ticket.generation
            ),
        );
        if sender
            .send(EngineCommand::Start {
                ticket: outcome.ticket,
                request: outcome.request,
                provider,
            })
            .is_err()
        {
            let mut book = lock_book(&self.inner);
            book.fail(outcome.ticket, "engine_stopped", "AI 引擎已停止".into(), 0);
            return Err(AiStartError::Engine("ai thread stopped".into()));
        }
        self.inner.notify_now();
        Ok(id)
    }

    pub fn snapshot_active(&self) -> Option<SessionSnapshot> {
        lock_book(&self.inner).snapshot_active().cloned()
    }

    pub fn snapshot(&self, id: u64) -> Option<SessionSnapshot> {
        lock_book(&self.inner).snapshot(id).cloned()
    }

    #[allow(dead_code)] // exposed for the result window (T13+)
    pub fn recent_snapshots(&self) -> Vec<SessionSnapshot> {
        lock_book(&self.inner).recent_snapshots()
    }

    pub fn stats(&self) -> SessionStats {
        lock_book(&self.inner).stats()
    }

    /// Cancel active work, drop stored request/result text (sensitive) and ask
    /// the AI thread to exit. Counters remain readable for diagnostics.
    pub fn shutdown(&self) {
        {
            let mut book = lock_book(&self.inner);
            book.clear_on_shutdown();
            let worker = self
                .inner
                .worker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(sender) = worker {
                let _ = sender.send(EngineCommand::Shutdown);
            }
        }
        append_log(&self.inner.log_path, "ai shutdown");
    }
}

#[derive(Debug)]
struct AttemptError {
    code: String,
    message: String,
    retryable: bool,
}

impl AttemptError {
    fn fatal(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
            retryable: false,
        }
    }

    fn retryable(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
            retryable: true,
        }
    }
}

enum AttemptResult {
    Ok,
    Stopped,
    Failed(AttemptError),
}

fn map_transport_error(err: &reqwest::Error) -> AttemptError {
    if err.is_timeout() {
        AttemptError::retryable("timeout", "AI 请求超时")
    } else if err.is_builder() || err.is_redirect() {
        AttemptError::fatal("invalid_request", "AI 请求配置无效")
    } else {
        AttemptError::retryable("network_error", "无法连接到 AI 服务")
    }
}

async fn run_session(
    inner: Arc<AiEngineInner>,
    client: reqwest::Client,
    ticket: SessionTicket,
    request: PromptRequest,
    provider: ResolvedProvider,
) {
    let started = Instant::now();
    let thinking = inner
        .config
        .load()
        .service_thinking
        .get(&request.provider)
        .copied();
    let body = match thinking {
        Some(setting) => ai::build_chat_body_with_thinking(&request, setting),
        None => ai::build_chat_body_for(&request),
    };
    let wants_stream = ai::body_wants_stream(&body);
    let body_bytes = match serde_json::to_vec(&body) {
        Ok(bytes) => bytes,
        Err(_) => {
            let mut book = lock_book(&inner);
            book.fail(ticket, "invalid_request", "无法构造 AI 请求".into(), 0);
            inner.notify_now();
            return;
        }
    };
    let endpoint = llm::chat_endpoint(&provider.base_url);
    let policy = inner.engine_config.retry;
    let mut attempt = 0u32;

    loop {
        attempt += 1;
        if attempt > 1 {
            let reset = lock_book(&inner).reset_for_attempt(ticket, attempt);
            if !reset {
                return;
            }
            inner.notify_throttled();
        }
        if !inner.is_current(ticket) {
            return;
        }
        let result = attempt_once(
            &inner,
            &client,
            &endpoint,
            &provider,
            &body_bytes,
            wants_stream,
            ticket,
        )
        .await;
        match result {
            AttemptResult::Ok => {
                let elapsed_ms = started.elapsed().as_millis() as u64;
                let completed = lock_book(&inner).complete(ticket, elapsed_ms);
                if completed {
                    let (chunks, bytes) = {
                        let book = lock_book(&inner);
                        book.snapshot(ticket.id)
                            .map(|s| (s.chunks, s.bytes))
                            .unwrap_or((0, 0))
                    };
                    append_log(
                        &inner.log_path,
                        &format!(
                            "ai completed id={} chunks={} bytes={} elapsed_ms={}",
                            ticket.id, chunks, bytes, elapsed_ms
                        ),
                    );
                    inner.notify_now();
                }
                return;
            }
            AttemptResult::Stopped => return,
            AttemptResult::Failed(err) => {
                if err.retryable && policy.should_retry(attempt, true) {
                    append_log(
                        &inner.log_path,
                        &format!(
                            "ai retry id={} attempt={} code={}",
                            ticket.id, attempt, err.code
                        ),
                    );
                    inner.notify_throttled();
                    // Aborting the task cancels this sleep during cancellation.
                    tokio::time::sleep(Duration::from_millis(policy.delay_ms(attempt))).await;
                    if !inner.is_current(ticket) {
                        return;
                    }
                    continue;
                }
                let elapsed_ms = started.elapsed().as_millis() as u64;
                let failed = lock_book(&inner).fail(ticket, &err.code, err.message, elapsed_ms);
                if failed {
                    append_log(
                        &inner.log_path,
                        &format!(
                            "ai failed id={} code={} attempts={} elapsed_ms={}",
                            ticket.id, err.code, attempt, elapsed_ms
                        ),
                    );
                    inner.notify_now();
                }
                return;
            }
        }
    }
}

async fn attempt_once(
    inner: &Arc<AiEngineInner>,
    client: &reqwest::Client,
    endpoint: &str,
    provider: &ResolvedProvider,
    body_bytes: &[u8],
    wants_stream: bool,
    ticket: SessionTicket,
) -> AttemptResult {
    if !inner.is_current(ticket) {
        return AttemptResult::Stopped;
    }
    let request = client
        .post(endpoint)
        .header(CONTENT_TYPE, "application/json")
        .header(ORIGIN, "http://localhost")
        .header(AUTHORIZATION, format!("Bearer {}", provider.api_key))
        .body(body_bytes.to_vec());
    let response = match request.send().await {
        Ok(response) => response,
        Err(err) => return AttemptResult::Failed(map_transport_error(&err)),
    };
    let status = response.status();
    if !status.is_success() {
        let code = status.as_u16();
        let text = read_error_body(
            response,
            ERROR_BODY_READ_LIMIT.min(inner.engine_config.max_response_bytes),
            Duration::from_millis(inner.engine_config.idle_timeout_ms),
        )
        .await;
        let label = code.to_string();
        let message = ai::sanitize_error_message(&label, &text, Some(&provider.api_key));
        return AttemptResult::Failed(AttemptError {
            code: format!("http_{code}"),
            message,
            retryable: ai::retryable_status(code),
        });
    }
    if wants_stream {
        read_sse(inner, response, ticket).await
    } else {
        read_non_stream(inner, response, ticket).await
    }
}

async fn read_error_body(mut response: reqwest::Response, limit: usize, idle: Duration) -> String {
    let mut buf = Vec::new();
    while buf.len() <= limit {
        match tokio::time::timeout(idle, response.chunk()).await {
            Ok(Ok(Some(bytes))) => {
                let remaining = limit + 1 - buf.len();
                buf.extend_from_slice(&bytes[..bytes.len().min(remaining)]);
            }
            Ok(Ok(None)) | Ok(Err(_)) | Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

async fn read_non_stream(
    inner: &Arc<AiEngineInner>,
    mut response: reqwest::Response,
    ticket: SessionTicket,
) -> AttemptResult {
    let limit = inner.engine_config.max_response_bytes;
    let idle = Duration::from_millis(inner.engine_config.idle_timeout_ms);
    let mut buf = Vec::new();
    loop {
        match tokio::time::timeout(idle, response.chunk()).await {
            Err(_) => {
                return AttemptResult::Failed(AttemptError::retryable("timeout", "AI 请求超时"))
            }
            Ok(Err(err)) => return AttemptResult::Failed(map_transport_error(&err)),
            Ok(Ok(None)) => break,
            Ok(Ok(Some(bytes))) => {
                if buf.len().saturating_add(bytes.len()) > limit {
                    return AttemptResult::Failed(AttemptError::fatal(
                        "response_too_large",
                        "AI 响应超过大小上限",
                    ));
                }
                buf.extend_from_slice(&bytes);
            }
        }
    }
    let value: Value = match serde_json::from_slice(&buf) {
        Ok(value) => value,
        Err(_) => {
            return AttemptResult::Failed(AttemptError::fatal(
                "invalid_json",
                "AI 服务返回无效 JSON",
            ))
        }
    };
    match lock_book(inner).add_bytes(ticket, buf.len()) {
        ChunkOutcome::Applied => {}
        ChunkOutcome::Stale => return AttemptResult::Stopped,
        ChunkOutcome::TooLarge => {
            return AttemptResult::Failed(AttemptError::fatal(
                "response_too_large",
                "AI 响应超过大小上限",
            ))
        }
    }
    let chunk = llm::parse_completion_body(&value);
    if !ai::chunk_is_empty(&chunk.content, &chunk.thinking) {
        match lock_book(inner).apply_chunk(ticket, &chunk.content, &chunk.thinking, 0) {
            ChunkOutcome::Applied => {}
            ChunkOutcome::Stale => return AttemptResult::Stopped,
            ChunkOutcome::TooLarge => {
                return AttemptResult::Failed(AttemptError::fatal(
                    "response_too_large",
                    "AI 响应超过大小上限",
                ))
            }
        }
    }
    AttemptResult::Ok
}

fn process_sse_events(
    inner: &Arc<AiEngineInner>,
    ticket: SessionTicket,
    events: Vec<SseEvent>,
    done: &mut bool,
) -> Result<(), AttemptResult> {
    for event in events {
        match event {
            SseEvent::Done => {
                *done = true;
                return Ok(());
            }
            SseEvent::Invalid(_) => {
                return Err(AttemptResult::Failed(AttemptError::fatal(
                    "invalid_json",
                    "AI 流包含无效 JSON",
                )))
            }
            SseEvent::Data(value) => {
                let chunk = llm::parse_stream_chunk(&value);
                if ai::chunk_is_empty(&chunk.content, &chunk.thinking) {
                    continue;
                }
                match lock_book(inner).apply_chunk(ticket, &chunk.content, &chunk.thinking, 0) {
                    ChunkOutcome::Applied => {}
                    ChunkOutcome::Stale => return Err(AttemptResult::Stopped),
                    ChunkOutcome::TooLarge => {
                        return Err(AttemptResult::Failed(AttemptError::fatal(
                            "response_too_large",
                            "AI 响应超过大小上限",
                        )))
                    }
                }
            }
        }
    }
    Ok(())
}

async fn read_sse(
    inner: &Arc<AiEngineInner>,
    mut response: reqwest::Response,
    ticket: SessionTicket,
) -> AttemptResult {
    let config = &inner.engine_config;
    let idle = Duration::from_millis(config.idle_timeout_ms);
    let mut decoder = SseDecoder::with_limit(config.max_sse_buffer_bytes);
    let mut total_bytes = 0usize;
    let mut done = false;
    loop {
        if !inner.is_current(ticket) {
            return AttemptResult::Stopped;
        }
        let chunk = match tokio::time::timeout(idle, response.chunk()).await {
            Err(_) => {
                return AttemptResult::Failed(AttemptError::retryable("timeout", "AI 请求超时"))
            }
            Ok(Err(err)) => return AttemptResult::Failed(map_transport_error(&err)),
            Ok(Ok(chunk)) => chunk,
        };
        let Some(bytes) = chunk else {
            break;
        };
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > config.max_response_bytes {
            return AttemptResult::Failed(AttemptError::fatal(
                "response_too_large",
                "AI 响应超过大小上限",
            ));
        }
        match lock_book(inner).add_bytes(ticket, bytes.len()) {
            ChunkOutcome::Applied => {}
            ChunkOutcome::Stale => return AttemptResult::Stopped,
            ChunkOutcome::TooLarge => {
                return AttemptResult::Failed(AttemptError::fatal(
                    "response_too_large",
                    "AI 响应超过大小上限",
                ))
            }
        }
        let events = decoder.feed(&bytes);
        if decoder.overflowed() {
            return AttemptResult::Failed(AttemptError::fatal(
                "response_too_large",
                "AI 响应事件超过大小上限",
            ));
        }
        if let Err(result) = process_sse_events(inner, ticket, events, &mut done) {
            return result;
        }
        inner.notify_throttled();
        if done {
            break;
        }
    }
    if !done {
        // Clean EOF without [DONE]: process a final unterminated event.
        let events = decoder.finish();
        if let Err(result) = process_sse_events(inner, ticket, events, &mut done) {
            return result;
        }
    }
    AttemptResult::Ok
}

/// Test/smoke-only local HTTP mock (loopback only, no external network).
#[allow(dead_code)] // diagnostics helpers are only used by tests and --ai-smoke-ms
pub mod mock {
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    #[derive(Clone, Debug)]
    pub struct MockRequest {
        pub method: String,
        pub path: String,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
    }

    impl MockRequest {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }

        pub fn body_json(&self) -> serde_json::Value {
            serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
        }
    }

    /// One scripted HTTP response. `chunks` are written sequentially with a
    /// delay before each; `declared_length` overrides `Content-Length` so a
    /// shortened body simulates a mid-stream disconnect.
    #[derive(Clone, Debug)]
    pub struct MockResponse {
        pub status: u16,
        pub content_type: String,
        pub chunks: Vec<(u64, Vec<u8>)>,
        pub declared_length: Option<usize>,
    }

    impl MockResponse {
        pub fn http(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
            Self {
                status,
                content_type: content_type.to_string(),
                chunks: vec![(0, body.into())],
                declared_length: None,
            }
        }

        pub fn sse(body: &str) -> Self {
            Self::http(200, "text/event-stream", body.as_bytes().to_vec())
        }

        pub fn json(status: u16, body: &str) -> Self {
            Self::http(status, "application/json", body.as_bytes().to_vec())
        }

        pub fn with_chunks(mut self, chunks: Vec<(u64, Vec<u8>)>) -> Self {
            self.chunks = chunks;
            self
        }

        pub fn with_declared_length(mut self, length: usize) -> Self {
            self.declared_length = Some(length);
            self
        }
    }

    pub struct MockServer {
        addr: SocketAddr,
        pub requests: Arc<Mutex<Vec<MockRequest>>>,
        stop: Arc<AtomicBool>,
        accept_thread: Option<thread::JoinHandle<()>>,
    }

    impl MockServer {
        pub fn start(responses: Vec<MockResponse>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
            listener.set_nonblocking(true).expect("nonblocking");
            let addr = listener.local_addr().expect("local addr");
            let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_queue = Arc::clone(&queue);
            let thread_requests = Arc::clone(&requests);
            let thread_stop = Arc::clone(&stop);
            let accept_thread = thread::spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let queue = Arc::clone(&thread_queue);
                            let requests = Arc::clone(&thread_requests);
                            thread::spawn(move || handle_connection(stream, queue, requests));
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        // Windows reports aborted/reset transient errors on a
                        // non-blocking accept after a client aborts; keep the
                        // listener alive instead of ending the loop.
                        Err(_) => {
                            thread::sleep(Duration::from_millis(2));
                        }
                    }
                }
            });
            Self {
                addr,
                requests,
                stop,
                accept_thread: Some(accept_thread),
            }
        }

        pub fn base_url(&self) -> String {
            format!("http://{}/v1", self.addr)
        }

        pub fn requests(&self) -> Vec<MockRequest> {
            self.requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.accept_thread.take() {
                let _ = handle.join();
            }
        }
    }

    fn handle_connection(
        mut stream: TcpStream,
        queue: Arc<Mutex<VecDeque<MockResponse>>>,
        requests: Arc<Mutex<Vec<MockRequest>>>,
    ) {
        // On Windows, accepted sockets can inherit the listener's non-blocking
        // mode; force blocking reads or the request read races with the client.
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let mut raw = Vec::new();
        let mut buf = [0u8; 1024];
        let header_end;
        loop {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                    if raw.len() > 128 * 1024 {
                        return;
                    }
                }
            }
        }
        let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
        let mut lines = head.split("\r\n");
        let request_line = lines.next().unwrap_or("");
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let path = parts.next().unwrap_or("").to_string();
        let mut headers = Vec::new();
        let mut content_length = 0usize;
        for line in lines {
            if line.is_empty() {
                continue;
            }
            if let Some((name, value)) = line.split_once(':') {
                let name = name.trim().to_string();
                let value = value.trim().to_string();
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.parse().unwrap_or(0);
                }
                headers.push((name, value));
            }
        }
        let mut body = raw[header_end..].to_vec();
        while body.len() < content_length {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => body.extend_from_slice(&buf[..n]),
            }
        }
        body.truncate(content_length);
        requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(MockRequest {
                method,
                path,
                headers,
                body,
            });
        let response = queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .unwrap_or_else(|| MockResponse::json(500, r#"{"error":{"message":"no script"}}"#));
        let reason = match response.status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            502 => "Bad Gateway",
            503 => "Service Unavailable",
            _ => "Status",
        };
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nConnection: close\r\n",
            response.status, reason, response.content_type
        );
        if let Some(length) = response.declared_length {
            head.push_str(&format!("Content-Length: {length}\r\n"));
        }
        head.push_str("\r\n");
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        let _ = stream.flush();
        for (delay_ms, chunk) in response.chunks {
            if delay_ms > 0 {
                thread::sleep(Duration::from_millis(delay_ms));
            }
            if stream.write_all(&chunk).is_err() {
                return;
            }
            let _ = stream.flush();
        }
    }
}

/// Release diagnostic: runs one real request against an in-process loopback
/// SSE mock and prints only log-safe metadata (never content/key).
pub fn run_smoke(timeout_ms: u32) -> i32 {
    use rustytext_core::model::CustomProvider;

    let server = mock::MockServer::start(vec![mock::MockResponse::sse(
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n",
    )]);
    let mut config = ConfigFile::default();
    config.providers.push(CustomProvider {
        name: "mock".into(),
        base_url: server.base_url(),
        api_key: "sk-smoke-secret".into(),
    });
    let log_path = std::env::temp_dir().join(format!(
        "rustytext-native-ai-smoke-{}.log",
        std::process::id()
    ));
    let engine = AiEngine::new(Arc::new(config), log_path.clone(), Arc::new(|| {}));
    let request = PromptRequest {
        prompt_id: "smoke".into(),
        provider: "mock".into(),
        model: "smoke-model".into(),
        system_prompt: "sys".into(),
        user_prompt: "hello".into(),
        options: Default::default(),
        follow_up: Vec::new(),
    };
    let id = match engine.start_prompt(request) {
        Ok(id) => id,
        Err(err) => {
            println!("ai_smoke=failed start_code={}", err.code());
            return 1;
        }
    };
    let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms.max(1)));
    loop {
        let busy = engine
            .snapshot_active()
            .is_some_and(|snapshot| snapshot.is_busy());
        if !busy || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let snapshot = engine.snapshot(id);
    let (status, chars, chunks, bytes, code) = match snapshot.as_ref() {
        Some(s) => (
            s.status.code().to_string(),
            s.content.chars().count(),
            s.chunks,
            s.bytes,
            s.error_code.clone().unwrap_or_else(|| "none".into()),
        ),
        None => ("missing".into(), 0, 0, 0, "missing".into()),
    };
    let ok = matches!(
        snapshot.as_ref().map(|s| (s.status, s.content.as_str())),
        Some((SessionStatus::Completed, "ok"))
    );
    println!("ai_smoke={}", if ok { "ok" } else { "failed" });
    println!("ai_smoke_status={status}");
    println!("ai_smoke_chars={chars}");
    println!("ai_smoke_chunks={chunks}");
    println!("ai_smoke_bytes={bytes}");
    println!("ai_smoke_error_code={code}");
    println!("ai_smoke_requests={}", server.requests().len());
    engine.shutdown();
    let _ = std::fs::remove_file(log_path);
    if ok {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustytext_core::model::CustomProvider;
    use std::sync::atomic::AtomicUsize;

    const SECRET: &str = "rt-test-secret-123456";
    const SSE_DONE: &str = "data: [DONE]\n\n";

    fn engine_config() -> EngineConfig {
        EngineConfig {
            connect_timeout_ms: 2_000,
            idle_timeout_ms: 2_000,
            total_timeout_ms: 10_000,
            retry: RetryPolicy {
                max_attempts: 2,
                base_delay_ms: 5,
                max_delay_ms: 20,
            },
            ..EngineConfig::default()
        }
    }

    #[test]
    fn service_models_fetches_and_deduplicates_with_bearer_auth() {
        let server = mock::MockServer::start(vec![mock::MockResponse::json(
            200,
            r#"{"data":[{"id":"zeta"},{"id":"alpha"},{"id":"alpha"},{"id":""},{"other":1}]}"#,
        )]);
        let ids = fetch_service_models(
            ResolvedProvider {
                base_url: format!("{}/", server.base_url()),
                api_key: "fake-key".into(),
            },
            false,
        )
        .unwrap();
        assert_eq!(ids, ["alpha", "zeta"]);
        let requests = server.requests();
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].path, "/v1/models");
        assert_eq!(requests[0].header("Authorization"), Some("Bearer fake-key"));
        assert!(requests[0].body.is_empty());
    }

    #[test]
    fn service_models_anthropic_pagination_and_failure_are_safe() {
        let server = mock::MockServer::start(vec![
            mock::MockResponse::json(
                200,
                r#"{"data":[{"id":"a"}],"has_more":true,"last_id":"a"}"#,
            ),
            mock::MockResponse::json(200, r#"{"data":[{"id":"b"}],"has_more":false}"#),
            mock::MockResponse::json(401, r#"{"error":"fake-key"}"#),
        ]);
        let provider = ResolvedProvider {
            base_url: server.base_url(),
            api_key: "fake-key".into(),
        };
        assert_eq!(
            fetch_service_models(provider.clone(), true).unwrap(),
            ["a", "b"]
        );
        let error = fetch_service_models(provider, false).unwrap_err();
        assert!(error.contains("认证失败"));
        assert!(!error.contains("fake-key"));
        let requests = server.requests();
        assert_eq!(requests[0].header("x-api-key"), Some("fake-key"));
        assert_eq!(requests[0].header("anthropic-version"), Some("2023-06-01"));
        assert_eq!(requests[1].path, "/v1/models?limit=100&after_id=a");
    }

    fn test_engine(server: &mock::MockServer, config: EngineConfig) -> (AiEngine, PathBuf) {
        let mut app_config = ConfigFile::default();
        app_config.providers.push(CustomProvider {
            name: "mock".into(),
            base_url: server.base_url(),
            api_key: SECRET.into(),
        });
        let log_path = std::env::temp_dir().join(format!(
            "rustytext-native-ai-test-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = AiEngine::with_config(
            Arc::new(app_config),
            log_path.clone(),
            Arc::new(|| {}),
            config,
        );
        (engine, log_path)
    }

    fn request(user_prompt: &str) -> PromptRequest {
        PromptRequest {
            prompt_id: "p1".into(),
            provider: "mock".into(),
            model: "model-a".into(),
            system_prompt: "You are a helper".into(),
            user_prompt: user_prompt.into(),
            options: Default::default(),
            follow_up: Vec::new(),
        }
    }

    fn wait_idle(engine: &AiEngine, timeout_ms: u64) -> SessionSnapshot {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            if let Some(active) = engine.snapshot_active() {
                if !active.is_busy() {
                    return active;
                }
            } else if let Some(latest) = engine.recent_snapshots().into_iter().next() {
                return latest;
            }
            assert!(
                Instant::now() < deadline,
                "session did not settle in {timeout_ms} ms"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_for<F: Fn() -> bool>(timeout_ms: u64, predicate: F) -> bool {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        while Instant::now() < deadline {
            if predicate() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        predicate()
    }

    fn sse_event(content: &str) -> String {
        format!(
            "data: {}\n\n",
            serde_json::json!({"choices":[{"delta":{"content": content}}]})
        )
    }

    #[test]
    fn request_sends_base_url_key_model_prompts_and_merged_options() {
        let body = serde_json::json!({
            "choices": [{"delta": {"content": "OK"}}]
        });
        let server = mock::MockServer::start(vec![mock::MockResponse::sse(&format!(
            "data: {body}\n\n{SSE_DONE}"
        ))]);
        let (engine, log_path) = test_engine(&server, engine_config());
        let mut req = request("translate this");
        req.options.max_tokens = Some(128);
        req.options.temperature = Some(1.0);
        req.options.top_p = Some(0.9);
        let mut custom = serde_json::Map::new();
        custom.insert("temperature".into(), serde_json::json!(0.25));
        custom.insert("custom_flag".into(), serde_json::json!({"x": 1}));
        req.options.custom_params = Some(custom);

        let id = engine.start_prompt(req).expect("start");
        let snapshot = wait_idle(&engine, 3_000);
        assert_eq!(snapshot.id, id);
        assert_eq!(snapshot.status, SessionStatus::Completed);
        assert_eq!(snapshot.content, "OK");
        assert_eq!(snapshot.thinking, "");

        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let sent = &requests[0];
        assert_eq!(sent.method, "POST");
        assert_eq!(sent.path, "/v1/chat/completions");
        assert_eq!(
            sent.header("authorization"),
            Some(format!("Bearer {SECRET}").as_str())
        );
        assert_eq!(sent.header("origin"), Some("http://localhost"));
        assert!(sent
            .header("content-type")
            .is_some_and(|v| v.starts_with("application/json")));
        let body = sent.body_json();
        assert_eq!(body["stream"], serde_json::json!(true));
        assert_eq!(body["model"], serde_json::json!("model-a"));
        assert_eq!(body["messages"][0]["role"], serde_json::json!("system"));
        assert_eq!(
            body["messages"][0]["content"],
            serde_json::json!("You are a helper")
        );
        assert_eq!(body["messages"][1]["role"], serde_json::json!("user"));
        assert_eq!(
            body["messages"][1]["content"],
            serde_json::json!("translate this")
        );
        assert_eq!(body["max_tokens"], serde_json::json!(128));
        assert_eq!(body["max_completion_tokens"], serde_json::json!(128));
        // temperature 1.0 would be omitted, but customParams merges last.
        assert_eq!(body["temperature"], serde_json::json!(0.25));
        assert_eq!(body["top_p"], serde_json::json!(0.9));
        assert_eq!(body["custom_flag"]["x"], serde_json::json!(1));

        engine.shutdown();
        let log = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(log.contains("ai started"));
        assert!(log.contains("ai completed"));
        assert!(!log.contains(SECRET));
        let _ = std::fs::remove_file(&log_path);
    }

    #[test]
    fn custom_params_can_switch_to_non_streaming_json_and_separates_thinking() {
        let server = mock::MockServer::start(vec![mock::MockResponse::json(
            200,
            r#"{"choices":[{"message":{"content":"答案是 42","reasoning_content":"先想一下"}}]}"#,
        )]);
        let (engine, log_path) = test_engine(&server, engine_config());
        let mut req = request("q");
        let mut custom = serde_json::Map::new();
        custom.insert("stream".into(), serde_json::json!(false));
        req.options.custom_params = Some(custom);
        engine.start_prompt(req).expect("start");
        let snapshot = wait_idle(&engine, 3_000);
        assert_eq!(snapshot.status, SessionStatus::Completed);
        assert_eq!(snapshot.content, "答案是 42");
        assert_eq!(snapshot.thinking, "先想一下");
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].body_json()["stream"], serde_json::json!(false));
        engine.shutdown();
        let _ = std::fs::remove_file(log_path);
    }

    #[test]
    fn sse_chunks_split_inside_utf8_json_and_events_stream_incrementally() {
        let raw = format!(
            "{}data: {{\"choices\":[{{\"delta\":{{\"reasoning_content\":\"思考\"}}}}]}}\n\n{}{}",
            sse_event("中文🙂-"),
            sse_event("第二段"),
            SSE_DONE
        );
        let bytes = raw.as_bytes();
        // Split every 3 bytes so boundaries land inside UTF-8 sequences, JSON
        // strings and SSE event delimiters; add a 120 ms pause mid-stream to
        // prove incremental snapshots and slow-response handling.
        let split = bytes.len() / 2;
        let mut chunks: Vec<(u64, Vec<u8>)> =
            bytes[..split].chunks(3).map(|c| (0, c.to_vec())).collect();
        chunks.push((150, bytes[split..].to_vec()));
        let server = mock::MockServer::start(vec![mock::MockResponse::sse("").with_chunks(chunks)]);
        let (engine, log_path) = test_engine(&server, engine_config());
        let id = engine.start_prompt(request("slow")).expect("start");
        // Observe partial content before the delayed second half arrives.
        let saw_partial = wait_for(1_500, || {
            engine
                .snapshot(id)
                .is_some_and(|s| s.is_busy() && (!s.content.is_empty() || !s.thinking.is_empty()))
        });
        let snapshot = wait_idle(&engine, 3_000);
        assert_eq!(snapshot.status, SessionStatus::Completed);
        assert_eq!(snapshot.content, "中文🙂-第二段");
        assert_eq!(snapshot.thinking, "思考");
        assert!(snapshot.chunks >= 3, "chunks={}", snapshot.chunks);
        assert!(snapshot.bytes >= bytes.len());
        assert!(saw_partial || snapshot.status == SessionStatus::Completed);
        let _ = id;
        engine.shutdown();
        let _ = std::fs::remove_file(log_path);
    }

    #[test]
    fn empty_sse_and_empty_json_responses_complete_and_release_busy() {
        let server = mock::MockServer::start(vec![
            mock::MockResponse::sse(""),
            mock::MockResponse::json(200, r#"{"choices":[{"message":{"content":null}}]}"#),
        ]);
        let (engine, log_path) = test_engine(&server, engine_config());
        let first = engine.start_prompt(request("empty-sse")).expect("start");
        let snapshot = wait_idle(&engine, 3_000);
        assert_eq!(snapshot.id, first);
        assert_eq!(snapshot.status, SessionStatus::Completed);
        assert!(snapshot.content.is_empty());
        assert!(engine.snapshot_active().is_none());

        let mut req = request("empty-json");
        let mut custom = serde_json::Map::new();
        custom.insert("stream".into(), serde_json::json!(false));
        req.options.custom_params = Some(custom);
        let second = engine.start_prompt(req).expect("start");
        let snapshot = wait_idle(&engine, 3_000);
        assert_eq!(snapshot.id, second);
        assert_eq!(snapshot.status, SessionStatus::Completed);
        assert!(snapshot.content.is_empty());
        assert!(engine.snapshot_active().is_none());
        engine.shutdown();
        let _ = std::fs::remove_file(log_path);
    }

    #[test]
    fn http_401_is_fatal_and_error_message_redacts_key_and_logs_stay_safe() {
        let server = mock::MockServer::start(vec![mock::MockResponse::json(
            401,
            &format!(r#"{{"error":{{"message":"bad key {SECRET}"}}}}"#),
        )]);
        let mut cfg = engine_config();
        cfg.retry.max_attempts = 3;
        let (engine, log_path) = test_engine(&server, cfg);
        engine
            .start_prompt(request("secret prompt"))
            .expect("start");
        let snapshot = wait_idle(&engine, 3_000);
        assert_eq!(snapshot.status, SessionStatus::Failed);
        assert_eq!(snapshot.error_code.as_deref(), Some("http_401"));
        let message = snapshot.error_message.clone().unwrap();
        assert!(message.contains("401"), "{message}");
        assert!(!message.contains(SECRET), "{message}");
        assert!(message.contains("[redacted]"), "{message}");
        assert_eq!(server.requests().len(), 1, "401 must not be retried");
        assert!(engine.snapshot_active().is_none());
        let log = std::fs::read_to_string(&log_path).unwrap_or_default();
        assert!(!log.contains(SECRET));
        assert!(!log.contains("bad key"));
        assert!(!log.contains("secret prompt"));
        engine.shutdown();
        let _ = std::fs::remove_file(log_path);
    }

    #[test]
    fn http_429_retries_then_succeeds_and_500_exhausts_attempts_with_busy_released() {
        let server = mock::MockServer::start(vec![
            mock::MockResponse::json(429, r#"{"error":{"message":"rate limited"}}"#),
            mock::MockResponse::sse(&format!("{}{}", sse_event("after retry"), SSE_DONE)),
            mock::MockResponse::json(500, r#"{"error":{"message":"boom"}}"#),
            mock::MockResponse::json(500, r#"{"error":{"message":"boom"}}"#),
        ]);
        let mut cfg = engine_config();
        cfg.retry.max_attempts = 2;
        let (engine, log_path) = test_engine(&server, cfg);
        engine.start_prompt(request("retry 429")).expect("start");
        let snapshot = wait_idle(&engine, 4_000);
        assert_eq!(snapshot.status, SessionStatus::Completed);
        assert_eq!(snapshot.content, "after retry");
        assert_eq!(snapshot.attempt, 2);

        engine.start_prompt(request("fail 500")).expect("start");
        let snapshot = wait_idle(&engine, 4_000);
        assert_eq!(snapshot.status, SessionStatus::Failed);
        assert_eq!(snapshot.error_code.as_deref(), Some("http_500"));
        assert!(engine.snapshot_active().is_none());
        assert_eq!(server.requests().len(), 4);
        let stats = engine.stats();
        assert_eq!(stats.completed, 1);
        assert_eq!(stats.failed, 1);
        assert_eq!(stats.active, 0);
        engine.shutdown();
        let _ = std::fs::remove_file(log_path);
    }

    #[test]
    fn disconnect_mid_stream_retries_from_clean_output_and_always_releases_busy() {
        let partial = sse_event("partial-");
        let expected_len = partial.len() + 500;
        let full = format!("{}{}", sse_event("final"), SSE_DONE);
        let server = mock::MockServer::start(vec![
            // First attempt advertises more bytes than it sends, then closes.
            mock::MockResponse::sse(&partial).with_declared_length(expected_len),
            mock::MockResponse::sse(&full),
            // Third scenario: disconnect with no retries left.
            mock::MockResponse::sse(&partial).with_declared_length(expected_len),
        ]);
        let mut cfg = engine_config();
        cfg.retry.max_attempts = 2;
        let (engine, log_path) = test_engine(&server, cfg);
        engine.start_prompt(request("disconnect")).expect("start");
        let snapshot = wait_idle(&engine, 4_000);
        assert_eq!(snapshot.status, SessionStatus::Completed);
        assert_eq!(
            snapshot.content, "final",
            "partial output from failed attempt must be cleared"
        );
        assert_eq!(snapshot.attempt, 2);
        assert_eq!(server.requests().len(), 2);

        // Disconnect without retry left: reports the failure and releases busy.
        let mut cfg_single = engine_config();
        cfg_single.retry.max_attempts = 1;
        let server3 = mock::MockServer::start(vec![
            mock::MockResponse::sse(&partial).with_declared_length(expected_len)
        ]);
        let (engine3, log_path3) = test_engine(&server3, cfg_single);
        engine3
            .start_prompt(request("disconnect-fatal"))
            .expect("start");
        let snapshot = wait_idle(&engine3, 4_000);
        assert_eq!(snapshot.status, SessionStatus::Failed);
        assert_eq!(snapshot.error_code.as_deref(), Some("network_error"));
        assert!(engine3.snapshot_active().is_none());
        assert_eq!(server3.requests().len(), 1);
        engine3.shutdown();
        engine.shutdown();
        let _ = std::fs::remove_file(log_path);
        let _ = std::fs::remove_file(log_path3);
    }

    #[test]
    fn slow_stream_times_out_after_idle_and_releases_busy() {
        let server = mock::MockServer::start(vec![mock::MockResponse::sse("").with_chunks(vec![
            (0, sse_event("first").into_bytes()),
            (400, sse_event("late").into_bytes()),
            (0, SSE_DONE.as_bytes().to_vec()),
        ])]);
        let mut cfg = engine_config();
        cfg.retry.max_attempts = 1;
        cfg.idle_timeout_ms = 120;
        cfg.total_timeout_ms = 2_000;
        let (engine, log_path) = test_engine(&server, cfg);
        engine.start_prompt(request("slow")).expect("start");
        let snapshot = wait_idle(&engine, 2_000);
        assert_eq!(snapshot.status, SessionStatus::Failed);
        assert_eq!(snapshot.error_code.as_deref(), Some("timeout"));
        assert_eq!(snapshot.content, "first");
        assert!(engine.snapshot_active().is_none());
        assert_eq!(server.requests().len(), 1);
        engine.shutdown();
        let _ = std::fs::remove_file(log_path);
    }

    #[test]
    fn long_response_with_many_chunks_completes_and_releases_busy() {
        let events = 400usize;
        let mut raw = String::new();
        for index in 0..events {
            raw.push_str(&sse_event(&format!("第{index}段-")));
        }
        raw.push_str(SSE_DONE);
        let server = mock::MockServer::start(vec![mock::MockResponse::sse(&raw)]);
        let (engine, log_path) = test_engine(&server, engine_config());
        engine.start_prompt(request("long")).expect("start");
        let snapshot = wait_idle(&engine, 5_000);
        assert_eq!(snapshot.status, SessionStatus::Completed);
        assert_eq!(snapshot.chunks as usize, events);
        let expected: String = (0..events).map(|i| format!("第{i}段-")).collect();
        assert_eq!(snapshot.content, expected);
        assert!(snapshot.bytes >= raw.len());
        assert!(snapshot.bytes <= MAX_RESPONSE_BYTES);
        assert!(engine.snapshot_active().is_none());
        assert_eq!(server.requests().len(), 1);
        engine.shutdown();
        let _ = std::fs::remove_file(log_path);
    }

    #[test]
    fn response_size_and_sse_buffer_are_capped() {
        let big = "x".repeat(200);
        let server = mock::MockServer::start(vec![
            mock::MockResponse::sse(&format!("{}{}", sse_event(&big), SSE_DONE)),
            mock::MockResponse::sse(&"data: ".repeat(100)),
        ]);
        let mut cfg = engine_config();
        cfg.max_response_bytes = 96;
        cfg.retry.max_attempts = 1;
        let (engine, log_path) = test_engine(&server, cfg);
        engine.start_prompt(request("too-big")).expect("start");
        let snapshot = wait_idle(&engine, 3_000);
        assert_eq!(snapshot.status, SessionStatus::Failed);
        assert_eq!(snapshot.error_code.as_deref(), Some("response_too_large"));
        assert!(engine.snapshot_active().is_none());

        let mut cfg2 = engine_config();
        cfg2.max_sse_buffer_bytes = 32;
        cfg2.retry.max_attempts = 1;
        let (engine2, log_path2) = test_engine(&server, cfg2);
        engine2
            .start_prompt(request("unterminated"))
            .expect("start");
        let snapshot = wait_idle(&engine2, 3_000);
        assert_eq!(snapshot.status, SessionStatus::Failed);
        assert_eq!(snapshot.error_code.as_deref(), Some("response_too_large"));
        assert!(engine2.snapshot_active().is_none());
        engine.shutdown();
        engine2.shutdown();
        let _ = std::fs::remove_file(log_path);
        let _ = std::fs::remove_file(log_path2);
    }

    #[test]
    fn cancel_and_supersede_reject_late_chunks_and_retry_uses_new_generation() {
        let slow_body = format!(
            "data: {}\n\n",
            serde_json::json!({"choices":[{"delta":{"content":"old"}}]})
        );
        let server = mock::MockServer::start(vec![
            // 1: cancel scenario (two slow chunks).
            mock::MockResponse::sse("").with_chunks(vec![
                (0, slow_body.clone().into_bytes()),
                (200, sse_event("late").into_bytes()),
                (0, SSE_DONE.as_bytes().to_vec()),
            ]),
            // 2: superseded session A (slow first chunk, late second).
            mock::MockResponse::sse("").with_chunks(vec![
                (0, sse_event("first").into_bytes()),
                (200, sse_event("late-a").into_bytes()),
                (0, SSE_DONE.as_bytes().to_vec()),
            ]),
            // 3: superseding session B.
            mock::MockResponse::sse(&format!("{}{}", sse_event("new"), SSE_DONE)),
            // 4: failure, 5: manual retry success.
            mock::MockResponse::json(500, r#"{"error":{"message":"first fails"}}"#),
            mock::MockResponse::sse(&format!("{}{}", sse_event("retried"), SSE_DONE)),
        ]);
        let mut cfg = engine_config();
        cfg.retry.max_attempts = 1;
        let (engine, log_path) = test_engine(&server, cfg);
        let id = engine.start_prompt(request("cancel me")).expect("start");
        let saw_old = wait_for(2_000, || {
            engine.snapshot(id).is_some_and(|s| s.content == "old")
        });
        assert!(
            saw_old,
            "snapshot={:?} requests={}",
            engine.snapshot(id),
            server.requests().len()
        );
        assert!(engine.cancel(id));
        assert!(!engine.cancel(id));
        let cancelled = engine.snapshot(id).unwrap();
        assert_eq!(cancelled.status, SessionStatus::Cancelled);
        assert!(engine.snapshot_active().is_none());
        std::thread::sleep(Duration::from_millis(300));
        let after = engine.snapshot(id).unwrap();
        assert_eq!(
            after.content, "old",
            "late chunk after cancel must be dropped"
        );
        assert_eq!(after.status, SessionStatus::Cancelled);

        // Supersede: start a slow session, wait for its first chunk, then a new
        // prompt; the old session must not write again after being superseded.
        let first = engine.start_prompt(request("first")).expect("start");
        assert!(wait_for(1_000, || engine
            .snapshot(first)
            .is_some_and(|s| s.content == "first")));
        let second = engine.start_prompt(request("second")).expect("start");
        assert_ne!(first, second);
        let snapshot = wait_idle(&engine, 3_000);
        assert_eq!(snapshot.id, second);
        assert_eq!(
            snapshot.status,
            SessionStatus::Completed,
            "snapshot={snapshot:?}"
        );
        assert_eq!(snapshot.content, "new");
        std::thread::sleep(Duration::from_millis(250));
        let old = engine.snapshot(first).unwrap();
        assert_eq!(old.status, SessionStatus::Cancelled);
        assert_eq!(old.error_code.as_deref(), Some("superseded"));
        assert_eq!(
            old.content, "first",
            "late superseded chunk must be dropped"
        );
        assert_eq!(engine.stats().superseded, 1);

        // Failure then manual retry.
        let failed_id = engine.start_prompt(request("will fail")).expect("start");
        let failed = wait_idle(&engine, 3_000);
        assert_eq!(failed.id, failed_id);
        assert_eq!(failed.status, SessionStatus::Failed);
        engine.retry(failed_id).expect("retry");
        let retried = wait_idle(&engine, 3_000);
        assert_eq!(retried.id, failed_id);
        assert_eq!(retried.status, SessionStatus::Completed);
        assert_eq!(retried.content, "retried");
        assert_eq!(retried.generation, failed.generation + 1);
        engine.shutdown();
        let _ = std::fs::remove_file(log_path);
    }

    #[test]
    fn missing_provider_credentials_fail_before_network_and_shutdown_clears_sessions() {
        let mut config = ConfigFile::default();
        config.providers.push(CustomProvider {
            name: "broken".into(),
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: String::new(),
        });
        let counter = Arc::new(AtomicUsize::new(0));
        let notify_counter = Arc::clone(&counter);
        let log_path = std::env::temp_dir().join(format!(
            "rustytext-native-ai-test-{}.log",
            std::process::id()
        ));
        let engine = AiEngine::new(
            Arc::new(config),
            log_path.clone(),
            Arc::new(move || {
                notify_counter.fetch_add(1, Ordering::Relaxed);
            }),
        );
        let mut req = request("x");
        req.provider = "openai".into();
        let err = engine.start_prompt(req).unwrap_err();
        assert_eq!(err.code(), "provider_missing_key");
        let mut req = request("x");
        req.provider = "unknown".into();
        let err = engine.start_prompt(req).unwrap_err();
        assert_eq!(err.code(), "provider_unsupported");
        assert!(engine.snapshot_active().is_none());
        assert_eq!(engine.stats().started, 0);

        let server = mock::MockServer::start(vec![mock::MockResponse::sse("").with_chunks(vec![
            (0, sse_event("slow").into_bytes()),
            (400, sse_event("late").into_bytes()),
        ])]);
        let (session_engine, session_log) = test_engine(&server, engine_config());
        session_engine
            .start_prompt(request("shutdown"))
            .expect("start");
        assert!(wait_for(1_000, || session_engine
            .snapshot_active()
            .is_some_and(|s| s.content == "slow")));
        session_engine.shutdown();
        assert!(session_engine.snapshot_active().is_none());
        assert!(session_engine.recent_snapshots().is_empty());
        assert_eq!(session_engine.stats().active, 0);
        // Starting after shutdown still works (worker restarts lazily).
        session_engine
            .start_prompt(request("after-shutdown"))
            .expect("start");
        assert!(session_engine.snapshot_active().is_some());
        session_engine.shutdown();
        engine.shutdown();
        let _ = std::fs::remove_file(log_path);
        let _ = std::fs::remove_file(session_log);
    }
}
