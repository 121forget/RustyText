//! On-demand external script runtimes (T14).
//!
//! No runtime is bundled or started at application launch. Only when a
//! `script-<id>` action or `predicate-<id>` rule actually executes is the
//! corresponding external interpreter discovered (Node.js/Deno for JavaScript,
//! Python, `sh`, PowerShell) and spawned without a console window. Missing
//! runtimes are reported per language (`script_runtime_missing`); scripts never
//! run inside the hook thread and never leak selection text into logs.

use std::collections::HashMap;
use std::env;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rustytext_core::script::{
    self, ScriptError, ScriptInput, ScriptLanguage, MAX_SCRIPT_OUTPUT_BYTES, POWERSHELL_DATA_ENV,
    SCRIPT_TIMEOUT_MS,
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Diagnostic counters (no script code or output text).
#[derive(Default)]
pub struct ScriptStats {
    pub runs: AtomicU64,
    pub succeeded: AtomicU64,
    pub missing_runtime: AtomicU64,
    pub failures: AtomicU64,
    pub timeouts: AtomicU64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScriptStatsSnapshot {
    pub runs: u64,
    pub succeeded: u64,
    pub missing_runtime: u64,
    pub failures: u64,
    pub timeouts: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuntimeKind {
    Node,
    Deno,
    Python,
    Sh,
    PowerShell,
    Pwsh,
}

#[derive(Clone, Debug)]
struct ResolvedRuntime {
    program: PathBuf,
    kind: RuntimeKind,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CustomRuntimePaths {
    node: Option<PathBuf>,
    deno: Option<PathBuf>,
    python: Option<PathBuf>,
}

/// Discovers and runs external scripts.
pub struct ScriptRunner {
    /// `Some` restricts discovery to exactly these directories (tests); `None`
    /// uses `PATH` plus well-known install directories.
    restricted_dirs: Option<Vec<PathBuf>>,
    /// User-configured interpreter paths from `Settings.nodePath` etc. When a
    /// path is configured for a language it is used exclusively (no fallback
    /// to automatic discovery), so an invalid path reports a missing runtime.
    /// Behind a lock so a settings save can replace it without rebuilding the
    /// process-wide runner.
    custom: Mutex<CustomRuntimePaths>,
    /// Extra directories appended to the child `PATH` so scripts can call
    /// sibling tools installed outside the inherited PATH.
    extra_dirs: Vec<PathBuf>,
    timeout: Duration,
    max_output: usize,
    cache: Mutex<HashMap<ScriptLanguage, Option<ResolvedRuntime>>>,
    stats: ScriptStats,
}

impl Default for ScriptRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl ScriptRunner {
    pub fn new() -> Self {
        Self {
            restricted_dirs: None,
            custom: Mutex::new(CustomRuntimePaths::default()),
            extra_dirs: default_extra_dirs(),
            timeout: Duration::from_millis(SCRIPT_TIMEOUT_MS),
            max_output: MAX_SCRIPT_OUTPUT_BYTES,
            cache: Mutex::new(HashMap::new()),
            stats: ScriptStats::default(),
        }
    }

    /// Builds a runner honoring old settings keys `nodePath`/`denoPath`/
    /// `pythonPath` (empty values mean automatic discovery when a script runs).
    pub fn from_settings(settings: &rustytext_core::model::Settings) -> Self {
        let runner = Self::new();
        runner.apply_settings(settings);
        runner
    }

    /// Replaces the configured interpreter paths and drops the resolution
    /// cache, so the next script run uses the new paths.
    pub fn apply_settings(&self, settings: &rustytext_core::model::Settings) {
        let path = |value: &str| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
        };
        let next = CustomRuntimePaths {
            node: path(&settings.node_path),
            deno: path(&settings.deno_path),
            python: path(&settings.python_path),
        };
        *self.custom.lock().unwrap_or_else(|e| e.into_inner()) = next;
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Test helper: never discovers a runtime.
    #[cfg(test)]
    pub fn without_runtimes() -> Self {
        Self {
            restricted_dirs: Some(Vec::new()),
            custom: Mutex::new(CustomRuntimePaths::default()),
            extra_dirs: Vec::new(),
            timeout: Duration::from_millis(500),
            max_output: 4096,
            cache: Mutex::new(HashMap::new()),
            stats: ScriptStats::default(),
        }
    }

    #[cfg(test)]
    fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    #[cfg(test)]
    fn with_max_output(mut self, max_output: usize) -> Self {
        self.max_output = max_output;
        self
    }

    pub fn stats(&self) -> ScriptStatsSnapshot {
        ScriptStatsSnapshot {
            runs: self.stats.runs.load(Ordering::Relaxed),
            succeeded: self.stats.succeeded.load(Ordering::Relaxed),
            missing_runtime: self.stats.missing_runtime.load(Ordering::Relaxed),
            failures: self.stats.failures.load(Ordering::Relaxed),
            timeouts: self.stats.timeouts.load(Ordering::Relaxed),
        }
    }

    fn search_dirs(&self) -> Vec<PathBuf> {
        if let Some(dirs) = &self.restricted_dirs {
            return dirs.clone();
        }
        let mut dirs: Vec<PathBuf> = env::var_os("PATH")
            .map(|paths| {
                env::split_paths(&paths)
                    .filter(|p| !p.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        // IDE/agent hosts prepend their own managed Node.js/Python to PATH.
        // Those builds are tied to the host's startup shims and are not meant
        // to be used as the user's standalone script interpreter. Prefer the
        // standard system installations instead.
        dirs.retain(|p| {
            let s = p.to_string_lossy().to_ascii_lowercase();
            !s.contains(".workbuddy\\binaries\\node")
                && !s.contains("\\workbuddy\\versions\\")
                && !s.contains("\\sandbox-center-runtime-kit\\shim")
        });
        // Put well-known system interpreter directories ahead of remaining PATH
        // entries so a user-level install wins over incidental PATH injections.
        let mut preferred: Vec<PathBuf> = self
            .extra_dirs
            .iter()
            .filter(|p| {
                let s = p.to_string_lossy().to_ascii_lowercase();
                !s.contains("windowsapps")
            })
            .cloned()
            .collect();
        preferred.extend(dirs);
        preferred
    }

    fn child_path(&self) -> Option<std::ffi::OsString> {
        if self.restricted_dirs.is_some() {
            return None;
        }
        let mut dirs: Vec<PathBuf> = env::var_os("PATH")
            .map(|paths| env::split_paths(&paths).collect())
            .unwrap_or_default();
        dirs.extend(self.extra_dirs.iter().cloned());
        env::join_paths(dirs).ok()
    }

    fn resolve(&self, lang: ScriptLanguage) -> Option<ResolvedRuntime> {
        {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(found) = cache.get(&lang) {
                return found.clone();
            }
        }
        // Configured custom interpreter paths take precedence and are used
        // exclusively for their language (reference behavior).
        let custom = self
            .custom
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let custom_candidates: Vec<(&PathBuf, RuntimeKind)> = match lang {
            ScriptLanguage::Javascript => {
                let mut list = Vec::new();
                if let Some(path) = &custom.node {
                    list.push((path, RuntimeKind::Node));
                }
                if let Some(path) = &custom.deno {
                    list.push((path, RuntimeKind::Deno));
                }
                list
            }
            ScriptLanguage::Python => custom
                .python
                .as_ref()
                .map(|path| (path, RuntimeKind::Python))
                .into_iter()
                .collect(),
            ScriptLanguage::Shell | ScriptLanguage::Powershell => Vec::new(),
        };
        if !custom_candidates.is_empty() {
            let found = custom_candidates
                .into_iter()
                .find(|(path, _)| path.is_file())
                .map(|(path, kind)| ResolvedRuntime {
                    program: path.clone(),
                    kind,
                });
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.insert(lang, found.clone());
            return found;
        }
        let dirs = self.search_dirs();
        let mut found = None;
        'outer: for &(name, kind) in candidate_programs(lang) {
            for dir in &dirs {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    found = Some(ResolvedRuntime {
                        program: candidate,
                        kind,
                    });
                    break 'outer;
                }
            }
        }
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.insert(lang, found.clone());
        found
    }

    fn resolve_or_count(&self, lang: ScriptLanguage) -> Result<ResolvedRuntime, ScriptError> {
        match self.resolve(lang) {
            Some(runtime) => Ok(runtime),
            None => {
                self.stats.missing_runtime.fetch_add(1, Ordering::Relaxed);
                self.stats.failures.fetch_add(1, Ordering::Relaxed);
                Err(ScriptError::MissingRuntime(lang))
            }
        }
    }

    /// Runs a `script-<id>` action and returns its text output.
    pub fn run_action(
        &self,
        lang: ScriptLanguage,
        code: &str,
        input: &ScriptInput,
    ) -> Result<String, ScriptError> {
        self.stats.runs.fetch_add(1, Ordering::Relaxed);
        let runtime = self.resolve_or_count(lang)?;
        let data = input.to_json();
        let result = match lang {
            ScriptLanguage::Javascript => {
                let wrapped = script::wrap_js_action(&data, code);
                let script_file = write_temp_script(&wrapped, "js")?;
                let mut command = Command::new(&runtime.program);
                match runtime.kind {
                    RuntimeKind::Deno => {
                        command.arg("run").arg("--allow-all").arg(&script_file);
                    }
                    _ => {
                        command.arg(&script_file);
                    }
                }
                let result = self
                    .run_command(command, None, &input.selection)
                    .and_then(|stdout| {
                        script::parse_json_string_output(&String::from_utf8_lossy(&stdout))
                    });
                let _ = std::fs::remove_file(&script_file);
                result
            }
            ScriptLanguage::Python => {
                let wrapped = script::wrap_python(&data, code);
                let script_file = write_temp_script(&wrapped, "py")?;
                let mut command = Command::new(&runtime.program);
                command.arg(&script_file);
                #[cfg(windows)]
                command.env("PYTHONIOENCODING", "utf-8");
                let result = self
                    .run_command(command, None, &input.selection)
                    .and_then(|stdout| {
                        script::parse_json_string_output(&String::from_utf8_lossy(&stdout))
                    });
                let _ = std::fs::remove_file(&script_file);
                result
            }
            ScriptLanguage::Shell => {
                let shell_script = script::build_shell_script(&data, code);
                let command = Command::new(&runtime.program);
                self.run_command(command, Some(&shell_script), &input.selection)
                    .map(|stdout| script::parse_trimmed_output(&String::from_utf8_lossy(&stdout)))
            }
            ScriptLanguage::Powershell => {
                let wrapped = script::wrap_powershell(code);
                let encoded = script::encode_powershell_command(&wrapped);
                let mut command = Command::new(&runtime.program);
                command
                    .arg("-NoProfile")
                    .arg("-NonInteractive")
                    .arg("-EncodedCommand")
                    .arg(encoded)
                    .env(POWERSHELL_DATA_ENV, &data);
                self.run_command(command, None, &input.selection)
                    .map(|stdout| script::parse_trimmed_output(&String::from_utf8_lossy(&stdout)))
            }
        };
        match &result {
            Ok(_) => {
                self.stats.succeeded.fetch_add(1, Ordering::Relaxed);
            }
            Err(ScriptError::Timeout) => {
                self.stats.timeouts.fetch_add(1, Ordering::Relaxed);
                self.stats.failures.fetch_add(1, Ordering::Relaxed);
            }
            Err(ScriptError::MissingRuntime(_)) => {}
            Err(_) => {
                self.stats.failures.fetch_add(1, Ordering::Relaxed);
            }
        };
        result
    }

    /// Runs a `predicate-<id>` JavaScript condition (`matches(data)` must
    /// return a boolean). Predicates always use the external JavaScript
    /// runtime; missing runtimes report `MissingRuntime(Javascript)`.
    pub fn run_predicate(
        &self,
        code: &str,
        selection: &str,
        app_id: &str,
    ) -> Result<bool, ScriptError> {
        self.stats.runs.fetch_add(1, Ordering::Relaxed);
        let language = ScriptLanguage::Javascript;
        let runtime = self.resolve_or_count(language)?;
        let data = script::predicate_input_json(selection, app_id);
        let wrapped = script::wrap_js_predicate(&data, code);
        let script_file = write_temp_script(&wrapped, "js")?;
        let mut command = Command::new(&runtime.program);
        match runtime.kind {
            RuntimeKind::Deno => {
                command.arg("run").arg("--allow-all").arg(&script_file);
            }
            _ => {
                command.arg(&script_file);
            }
        }
        let result = self
            .run_command(command, None, selection)
            .and_then(|stdout| script::parse_predicate_output(&String::from_utf8_lossy(&stdout)));
        let _ = std::fs::remove_file(&script_file);
        match &result {
            Ok(_) => {
                self.stats.succeeded.fetch_add(1, Ordering::Relaxed);
            }
            Err(ScriptError::Timeout) => {
                self.stats.timeouts.fetch_add(1, Ordering::Relaxed);
                self.stats.failures.fetch_add(1, Ordering::Relaxed);
            }
            Err(ScriptError::MissingRuntime(_)) => {}
            Err(_) => {
                self.stats.failures.fetch_add(1, Ordering::Relaxed);
            }
        };
        result
    }

    fn run_command(
        &self,
        mut command: Command,
        stdin_data: Option<&str>,
        sensitive: &str,
    ) -> Result<Vec<u8>, ScriptError> {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        if stdin_data.is_some() {
            command.stdin(Stdio::piped());
        } else {
            command.stdin(Stdio::null());
        }
        if let Some(path) = self.child_path() {
            command.env("PATH", path);
        }
        // Host processes (IDEs, Electron wrappers) may inject interpreter
        // startup options such as NODE_OPTIONS --require shims. Those hooks
        // can make external script runtimes fail before user code starts.
        // Script actions should run in a clean interpreter environment.
        for key in [
            "NODE_OPTIONS",
            "ELECTRON_RUN_AS_NODE",
            "NODE_PATH",
            "PYTHONPATH",
            "PYTHONSTARTUP",
        ] {
            command.env_remove(key);
        }
        #[cfg(windows)]
        {
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|error| {
            crate::log_event(&format!(
                "script spawn failed program={} os_error={:?}",
                command.get_program().to_string_lossy(),
                error.raw_os_error()
            ));
            #[cfg(windows)]
            if error.raw_os_error()
                == Some(windows_sys::Win32::Foundation::ERROR_ACCESS_DISABLED_BY_POLICY as i32)
            {
                return ScriptError::BlockedByPolicy;
            }
            ScriptError::SpawnFailed
        })?;
        let stdout = child.stdout.take().ok_or(ScriptError::SpawnFailed)?;
        let stderr = child.stderr.take().ok_or(ScriptError::SpawnFailed)?;
        let max_output = self.max_output;
        let (tx, rx) = mpsc::channel::<(u8, Vec<u8>)>();
        let stdout_tx = tx.clone();
        let stdout_handle = thread::spawn(move || {
            let _ = stdout_tx.send((0, read_bounded(stdout, max_output)));
        });
        let stderr_handle = thread::spawn(move || {
            let _ = tx.send((1, read_bounded(stderr, 64 * 1024)));
        });
        if let Some(data) = stdin_data {
            if let Some(mut stdin) = child.stdin.take() {
                use std::io::Write;
                let _ = stdin.write_all(data.as_bytes());
            }
        } else {
            drop(child.stdin.take());
        }

        let started = Instant::now();
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {
                    if started.elapsed() >= self.timeout {
                        timed_out = true;
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut overflow = false;
        let deadline = Instant::now() + Duration::from_millis(1000);
        for _ in 0..2 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(remaining) {
                Ok((0, data)) => {
                    overflow = data.len() > max_output;
                    stdout = data;
                }
                Ok((1, data)) => stderr = data,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        // Reap the reader threads shortly; a script that spawned a lingering
        // child holding the pipes is abandoned without blocking shutdown.
        drop(stdout_handle);
        drop(stderr_handle);

        if timed_out {
            return Err(ScriptError::Timeout);
        }
        if overflow {
            return Err(ScriptError::OutputTooLarge);
        }
        match status {
            Some(status) if status.success() => Ok(stdout),
            other => {
                // Keep the detailed interpreter error in the local log only
                // (redacting the selection), so failures are diagnosable without
                // exposing selected text in the UI.
                let mut detail = String::from_utf8_lossy(&stderr).into_owned();
                if sensitive.len() >= 2 {
                    detail = detail.replace(sensitive, "[redacted]");
                }
                let detail: String = detail
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(300)
                    .collect();
                crate::log_event(&format!(
                    "script failed program={} status={:?} stderr={}",
                    command.get_program().to_string_lossy(),
                    other,
                    detail
                ));
                Err(ScriptError::Failed)
            }
        }
    }
}

/// Reads a stream fully, retaining at most `max + 1` bytes so callers can
/// detect overflow while the child is still drained (it cannot block on a
/// full pipe).
fn read_bounded<R: std::io::Read>(mut reader: R, max: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if kept.len() <= max {
                    let room = max + 1 - kept.len();
                    let take = room.min(n);
                    kept.extend_from_slice(&buf[..take]);
                }
            }
            Err(_) => break,
        }
    }
    kept
}

/// Writes a wrapped script to a short-lived temp file so interpreters receive
/// only a plain path argument. Passing large Unicode script bodies through
/// `node -e` / `python -c` is fragile on Windows (command-line quoting and
/// length limits), and can fail before the script even runs.
fn write_temp_script(code: &str, ext: &str) -> Result<PathBuf, ScriptError> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = env::temp_dir().join(format!(
        "rustytext-script-{}-{seq}.{ext}",
        std::process::id()
    ));
    std::fs::write(&path, code).map_err(|_| ScriptError::SpawnFailed)?;
    Ok(path)
}

fn candidate_programs(lang: ScriptLanguage) -> &'static [(&'static str, RuntimeKind)] {
    match lang {
        ScriptLanguage::Javascript => &[
            ("node.exe", RuntimeKind::Node),
            ("node", RuntimeKind::Node),
            ("deno.exe", RuntimeKind::Deno),
            ("deno", RuntimeKind::Deno),
        ],
        ScriptLanguage::Python => &[
            ("python.exe", RuntimeKind::Python),
            ("python", RuntimeKind::Python),
            ("python3.exe", RuntimeKind::Python),
            ("python3", RuntimeKind::Python),
        ],
        ScriptLanguage::Shell => &[("sh.exe", RuntimeKind::Sh), ("sh", RuntimeKind::Sh)],
        ScriptLanguage::Powershell => &[
            ("powershell.exe", RuntimeKind::PowerShell),
            ("powershell", RuntimeKind::PowerShell),
            ("pwsh.exe", RuntimeKind::Pwsh),
            ("pwsh", RuntimeKind::Pwsh),
        ],
    }
}

/// Directories from the reference executor (Node.js/Deno/Python install
/// locations, Windows PowerShell, common Git `sh` locations), built lazily
/// only when discovery runs.
fn default_extra_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(program_files) = env::var("ProgramFiles") {
        dirs.push(PathBuf::from(&program_files).join("nodejs"));
        dirs.push(PathBuf::from(&program_files).join("PowerShell").join("7"));
    }
    if let Ok(program_files_x86) = env::var("ProgramFiles(x86)") {
        dirs.push(PathBuf::from(&program_files_x86).join("nodejs"));
    }
    if let Ok(system_root) = env::var("SystemRoot") {
        dirs.push(
            PathBuf::from(&system_root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0"),
        );
    }
    if let Ok(local_app_data) = env::var("LOCALAPPDATA") {
        let local = PathBuf::from(&local_app_data);
        dirs.push(local.join("Programs").join("nodejs"));
        dirs.push(local.join("Microsoft").join("WindowsApps"));
        for version in [
            "Python314",
            "Python313",
            "Python312",
            "Python311",
            "Python310",
            "Python39",
        ] {
            dirs.push(local.join("Programs").join("Python").join(version));
            dirs.push(
                local
                    .join("Programs")
                    .join("Python")
                    .join(version)
                    .join("Scripts"),
            );
        }
        dirs.push(local.join("Programs").join("Git").join("bin"));
        dirs.push(local.join("Programs").join("Git").join("usr").join("bin"));
    }
    if let Ok(app_data) = env::var("APPDATA") {
        dirs.push(PathBuf::from(&app_data).join("npm"));
    }
    if let Ok(user_profile) = env::var("USERPROFILE") {
        dirs.push(PathBuf::from(&user_profile).join(".deno").join("bin"));
    }
    for version in [
        "Python314",
        "Python313",
        "Python312",
        "Python311",
        "Python310",
        "Python39",
    ] {
        dirs.push(PathBuf::from(format!("C:\\{version}")));
        dirs.push(PathBuf::from(format!("C:\\{version}\\Scripts")));
    }
    dirs.push(PathBuf::from("C:\\Program Files\\Git\\bin"));
    dirs.push(PathBuf::from("C:\\Program Files\\Git\\usr\\bin"));
    dirs.push(PathBuf::from("C:\\Program Files\\PowerShell\\7"));
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runner_or_skip(lang: ScriptLanguage) -> Option<ScriptRunner> {
        let runner = ScriptRunner::new();
        if runner.resolve(lang).is_none() {
            eprintln!("skipping: no {lang:?} runtime discovered in this environment");
            return None;
        }
        Some(runner)
    }

    #[test]
    fn missing_runtime_is_reported_without_spawning() {
        let runner = ScriptRunner::without_runtimes();
        let input = ScriptInput::new("d", "c", "s");
        for (lang, expected_name) in [
            (ScriptLanguage::Javascript, "Node.js"),
            (ScriptLanguage::Python, "Python"),
            (ScriptLanguage::Shell, "sh"),
            (ScriptLanguage::Powershell, "PowerShell"),
        ] {
            let err = runner.run_action(lang, "x", &input).unwrap_err();
            assert_eq!(
                err,
                ScriptError::MissingRuntime(lang),
                "expected missing runtime for {lang:?}"
            );
            assert_eq!(err.code(), "script_runtime_missing");
            assert!(err.to_string().contains(expected_name), "{err}");
        }
        let err = runner
            .run_predicate("function matches(){return true}", "s", "a")
            .unwrap_err();
        assert_eq!(err, ScriptError::MissingRuntime(ScriptLanguage::Javascript));
        let stats = runner.stats();
        assert_eq!(stats.missing_runtime, 5);
        assert_eq!(stats.runs, 5);
        assert_eq!(stats.succeeded, 0);
    }

    #[test]
    fn javascript_action_uses_reference_protocol() {
        let Some(runner) = runner_or_skip(ScriptLanguage::Javascript) else {
            return;
        };
        let input = ScriptInput::new("2026-12-19T00:00:00.000Z", "剪贴板", "选中文本");
        let out = runner
            .run_action(
                ScriptLanguage::Javascript,
                "function process(data) { console.log('debug-noise'); return '  first\\nlast\\n' + data.selection + '|' + data.clipboard + '|' + data.datetime; }",
                &input,
            )
            .expect("js run");
        assert_eq!(
            out,
            "  first\nlast\n选中文本|剪贴板|2026-12-19T00:00:00.000Z"
        );

        // Non-string results are JSON.stringify'd; undefined becomes "undefined".
        let object = runner
            .run_action(
                ScriptLanguage::Javascript,
                "function process(data) { return { n: 1, s: data.selection }; }",
                &input,
            )
            .unwrap();
        assert_eq!(object, "{\"n\":1,\"s\":\"选中文本\"}");
        let undefined = runner
            .run_action(
                ScriptLanguage::Javascript,
                "function process(data) { return undefined; }",
                &input,
            )
            .unwrap();
        assert_eq!(undefined, "undefined");

        // Compatibility extension: async process() is awaited.
        let async_out = runner
            .run_action(
                ScriptLanguage::Javascript,
                "async function process(data) { await Promise.resolve(); return 'async-' + data.selection; }",
                &input,
            )
            .unwrap();
        assert_eq!(async_out, "async-选中文本");

        // Script errors fail without exposing selection text in the error.
        let err = runner
            .run_action(
                ScriptLanguage::Javascript,
                "function process(data) { throw new Error('boom ' + data.selection); }",
                &input,
            )
            .unwrap_err();
        assert_eq!(err, ScriptError::Failed);
        assert!(!err.to_string().contains("选中"));
    }

    #[test]
    fn javascript_predicate_requires_boolean_and_receives_selection_and_app_id() {
        let Some(runner) = runner_or_skip(ScriptLanguage::Javascript) else {
            return;
        };
        let code = "function matches(data) { return data.selection === 'abc' && data.appId === 'C:\\\\Apps\\\\Note.exe'; }";
        assert!(runner
            .run_predicate(code, "abc", "C:\\Apps\\Note.exe")
            .unwrap());
        assert!(!runner
            .run_predicate(code, "abcd", "C:\\Apps\\Note.exe")
            .unwrap());
        let err = runner
            .run_predicate("function matches(){ return 'yes'; }", "x", "y")
            .unwrap_err();
        assert!(matches!(
            err,
            ScriptError::Failed | ScriptError::InvalidOutput
        ));
        let err = runner
            .run_predicate("function matches(){ throw new Error('x'); }", "x", "y")
            .unwrap_err();
        assert!(matches!(
            err,
            ScriptError::Failed | ScriptError::InvalidOutput
        ));
    }

    #[test]
    fn python_action_preserves_boundaries_and_serializes_non_strings() {
        let Some(runner) = runner_or_skip(ScriptLanguage::Python) else {
            return;
        };
        let input = ScriptInput::new("d", "clip", "中文\ntext");
        let out = runner
            .run_action(
                ScriptLanguage::Python,
                "def process(data):\n    print('debug-noise')\n    return '  你好\\n\\n' + data['selection']",
                &input,
            )
            .unwrap();
        assert_eq!(out, "  你好\n\n中文\ntext");
        let object = runner
            .run_action(
                ScriptLanguage::Python,
                "def process(data):\n    return {'selection': data['selection'], 'n': 2}",
                &input,
            )
            .unwrap();
        assert_eq!(object, "{\"selection\": \"中文\\ntext\", \"n\": 2}");
        let err = runner
            .run_action(
                ScriptLanguage::Python,
                "def process(data):\n    raise RuntimeError('boom ' + data['selection'])",
                &input,
            )
            .unwrap_err();
        assert_eq!(err, ScriptError::Failed);
    }

    #[test]
    fn powershell_action_receives_variables_and_trims_stdout() {
        let Some(runner) = runner_or_skip(ScriptLanguage::Powershell) else {
            return;
        };
        let input = ScriptInput::new("d", "clip", "选中");
        let out = runner
            .run_action(
                ScriptLanguage::Powershell,
                "Write-Output ('  ' + $selection + '|' + $clipboard + '  ')",
                &input,
            )
            .unwrap();
        assert_eq!(out, "选中|clip");
    }

    #[test]
    fn shell_action_quotes_selection_and_trims_stdout() {
        let Some(runner) = runner_or_skip(ScriptLanguage::Shell) else {
            return;
        };
        let input = ScriptInput::new("d", "clip", "it's ok");
        let out = runner
            .run_action(
                ScriptLanguage::Shell,
                "printf '  %s|%s  \\n' \"$selection\" \"$clipboard\"",
                &input,
            )
            .unwrap();
        assert_eq!(out, "it's ok|clip");
    }

    #[test]
    fn script_timeout_kills_process_and_reports_timeout() {
        let Some(runner) = runner_or_skip(ScriptLanguage::Javascript) else {
            return;
        };
        let runner = runner.with_timeout(Duration::from_millis(400));
        let input = ScriptInput::new("d", "c", "s");
        let started = Instant::now();
        let err = runner
            .run_action(
                ScriptLanguage::Javascript,
                "function process(data) { while (true) {} }",
                &input,
            )
            .unwrap_err();
        assert_eq!(err, ScriptError::Timeout);
        assert_eq!(runner.stats().timeouts, 1);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn script_output_over_limit_is_rejected() {
        let Some(runner) = runner_or_skip(ScriptLanguage::Javascript) else {
            return;
        };
        let runner = runner.with_max_output(100);
        let input = ScriptInput::new("d", "c", "s");
        let err = runner
            .run_action(
                ScriptLanguage::Javascript,
                "function process(data) { return 'x'.repeat(5000); }",
                &input,
            )
            .unwrap_err();
        assert_eq!(err, ScriptError::OutputTooLarge);
    }

    #[test]
    fn custom_runtime_paths_are_exclusive_and_missing_path_reports_missing() {
        let Some(discovered) = ScriptRunner::new().resolve(ScriptLanguage::Javascript) else {
            eprintln!("skipping: no JavaScript runtime discovered");
            return;
        };
        // Reuse the discovered interpreter through the settings override.
        let settings = rustytext_core::model::Settings {
            node_path: discovered.program.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let runner = ScriptRunner::from_settings(&settings);
        let input = ScriptInput::new("d", "c", "sel");
        let out = runner
            .run_action(
                ScriptLanguage::Javascript,
                "function process(data) { return data.selection + '-custom'; }",
                &input,
            )
            .unwrap();
        assert_eq!(out, "sel-custom");

        // A configured but missing path must not silently fall back to PATH.
        let broken = rustytext_core::model::Settings {
            node_path: "C:\\definitely-missing\\rustytext-node.exe".into(),
            ..Default::default()
        };
        let broken_runner = ScriptRunner::from_settings(&broken);
        let err = broken_runner
            .run_action(
                ScriptLanguage::Javascript,
                "function process() { return 'x'; }",
                &input,
            )
            .unwrap_err();
        assert_eq!(err, ScriptError::MissingRuntime(ScriptLanguage::Javascript));
    }

    #[test]
    fn applying_settings_replaces_custom_paths_and_clears_the_cache() {
        let runner = ScriptRunner::new();
        // A missing configured path is used exclusively and reports missing.
        let broken = rustytext_core::model::Settings {
            node_path: "C:\\definitely-missing\\rustytext-node.exe".into(),
            ..Default::default()
        };
        runner.apply_settings(&broken);
        assert!(runner.resolve(ScriptLanguage::Javascript).is_none());

        // Switching back to automatic discovery must not reuse the cached miss.
        runner.apply_settings(&rustytext_core::model::Settings::default());
        let resolved = runner.resolve(ScriptLanguage::Javascript);
        let discovered = ScriptRunner::new().resolve(ScriptLanguage::Javascript);
        assert_eq!(
            resolved.map(|runtime| runtime.program),
            discovered.map(|runtime| runtime.program)
        );
    }
}
