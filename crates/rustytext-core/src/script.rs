//! External script protocol compatibility layer (T14).
//!
//! Mirrors the reference wrappers in `src/lib/evaluator.ts` and
//! `src-tauri/src/commands/executor.rs`:
//! - Action scripts expose `process(data)`; JavaScript/Python results are
//!   emitted as a JSON-encoded string so leading/trailing whitespace and
//!   newlines are preserved exactly (reference `__text` boundaries).
//! - Predicates expose `matches(data)` and must return a boolean.
//! - Shell scripts receive variable assignments prepended to the code and
//!   return trimmed stdout; PowerShell gets variables via the
//!   `TEXTGO_POWERSHELL_DATA` JSON environment variable and `-EncodedCommand`
//!   (UTF-16LE base64).
//!
//! This module contains only pure logic (wrappers, output decoding, base64,
//! runtime candidate descriptions). Process discovery/spawning/timeout lives in
//! the application layer; missing runtimes are reported per language.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::model::ScriptLang;

/// Environment variable used to pass JSON input to PowerShell scripts.
pub const POWERSHELL_DATA_ENV: &str = "TEXTGO_POWERSHELL_DATA";
/// Default per-script timeout (milliseconds).
pub const SCRIPT_TIMEOUT_MS: u64 = 10_000;
/// Maximum stdout bytes kept from one script run.
pub const MAX_SCRIPT_OUTPUT_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScriptLanguage {
    Javascript,
    Python,
    Shell,
    Powershell,
}

impl ScriptLanguage {
    /// Maps the optional `ScriptLang` model field to a supported language.
    /// A missing or unsupported language is reported explicitly.
    pub fn from_model(lang: Option<ScriptLang>) -> Result<Self, ScriptError> {
        match lang {
            Some(ScriptLang::Javascript) => Ok(Self::Javascript),
            Some(ScriptLang::Python) => Ok(Self::Python),
            Some(ScriptLang::Shell) => Ok(Self::Shell),
            Some(ScriptLang::Powershell) => Ok(Self::Powershell),
            None => Err(ScriptError::UnsupportedLanguage("<missing>".into())),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Javascript => "javascript",
            Self::Python => "python",
            Self::Shell => "shell",
            Self::Powershell => "powershell",
        }
    }

    /// User-facing description of the runtimes that can satisfy this language
    /// (used in missing-runtime messages; no user text or paths leak).
    pub fn runtime_requirement(self) -> &'static str {
        match self {
            Self::Javascript => "Node.js 或 Deno",
            Self::Python => "Python 3",
            Self::Shell => "sh",
            Self::Powershell => "PowerShell",
        }
    }
}

/// Log-safe script failure. None of the variants embed selection text, script
/// source or captured stdout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptError {
    UnsupportedLanguage(String),
    MissingRuntime(ScriptLanguage),
    SpawnFailed,
    Failed,
    /// Interpreter was terminated before user code started (exit code 5 with
    /// no stderr), typically by endpoint security / application control.
    BlockedByPolicy,
    Timeout,
    OutputTooLarge,
    InvalidOutput,
}

impl ScriptError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedLanguage(_) => "script_unsupported_language",
            Self::MissingRuntime(_) => "script_runtime_missing",
            Self::SpawnFailed => "script_spawn_failed",
            Self::Failed => "script_failed",
            Self::BlockedByPolicy => "script_blocked",
            Self::Timeout => "script_timeout",
            Self::OutputTooLarge => "script_output_too_large",
            Self::InvalidOutput => "script_invalid_output",
        }
    }
}

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedLanguage(name) => write!(f, "{}: {name}", self.code()),
            Self::MissingRuntime(lang) => {
                write!(f, "{}: {}", self.code(), lang.runtime_requirement())
            }
            _ => f.write_str(self.code()),
        }
    }
}

impl std::error::Error for ScriptError {}

/// Input object passed to action scripts (`process(data)`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ScriptInput {
    pub datetime: String,
    pub clipboard: String,
    pub selection: String,
}

impl ScriptInput {
    pub fn new(
        datetime: impl Into<String>,
        clipboard: impl Into<String>,
        selection: impl Into<String>,
    ) -> Self {
        Self {
            datetime: datetime.into(),
            clipboard: clipboard.into(),
            selection: selection.into(),
        }
    }

    /// JSON object with `datetime`, `clipboard`, `selection` in reference
    /// order (key order is not semantically relevant).
    pub fn to_json(&self) -> String {
        let mut map = serde_json::Map::new();
        map.insert("datetime".into(), Value::String(self.datetime.clone()));
        map.insert("clipboard".into(), Value::String(self.clipboard.clone()));
        map.insert("selection".into(), Value::String(self.selection.clone()));
        Value::Object(map).to_string()
    }
}

/// JSON input passed to JavaScript predicates `matches(data)`.
pub fn predicate_input_json(selection: &str, app_id: &str) -> String {
    let mut map = serde_json::Map::new();
    map.insert("selection".into(), Value::String(selection.to_string()));
    map.insert("appId".into(), Value::String(app_id.to_string()));
    Value::Object(map).to_string()
}

/// Wraps a JavaScript action script. The reference wrapper is extended to
/// await promise results (`Promise.resolve().then(() => process(data))`) so
/// async scripts work under Node/Deno while sync scripts behave identically.
pub fn wrap_js_action(data_json: &str, code: &str) -> String {
    format!(
        "const __emit = console.log.bind(console);\n\
console.log = console.error.bind(console);\n\
const data = {data_json};\n\
{code}\n\
Promise.resolve()\n\
  .then(() => process(data))\n\
  .then((result) => {{\n\
    const __text = typeof result === 'string' ? result : JSON.stringify(result);\n\
    __emit(JSON.stringify(__text === undefined ? 'undefined' : __text));\n\
  }})\n\
  .catch((error) => {{\n\
    console.error(error && error.stack ? error.stack : String(error));\n\
    globalThis.process && (globalThis.process.exitCode = 1);\n\
    throw error;\n\
  }});\n"
    )
}

/// Wraps a JavaScript predicate script. Output is exactly `true` or `false`
/// on stdout; non-boolean results and script errors fail the run.
pub fn wrap_js_predicate(data_json: &str, code: &str) -> String {
    format!(
        "const __emit = console.log.bind(console);\n\
console.log = console.error.bind(console);\n\
const data = {data_json};\n\
{code}\n\
Promise.resolve()\n\
  .then(() => matches(data))\n\
  .then((result) => {{\n\
    if (typeof result !== 'boolean') {{\n\
      console.error('Predicates must return true or false');\n\
      globalThis.process && (globalThis.process.exitCode = 3);\n\
      return;\n\
    }}\n\
    __emit(result ? 'true' : 'false');\n\
  }})\n\
  .catch((error) => {{\n\
    console.error(error && error.stack ? error.stack : String(error));\n\
    globalThis.process && (globalThis.process.exitCode = 2);\n\
  }});\n"
    )
}

/// Python action wrapper (`execute_python` in the reference executor).
pub fn wrap_python(data_json: &str, code: &str) -> String {
    format!(
        "\nimport json\nimport sys\n__write = sys.stdout.write\n__flush = sys.stdout.flush\nsys.stdout = sys.stderr\ndata = {data_json}\n{code}\nresult = process(data)\n__text = result if isinstance(result, str) else json.dumps(result, ensure_ascii=False)\n__write(json.dumps(__text, ensure_ascii=False))\n__flush()\n"
    )
}

/// Builds the shell script with single-quoted variable assignments from the
/// JSON input object (reference `execute_shell`).
pub fn build_shell_script(data_json: &str, code: &str) -> String {
    let mut variables = String::new();
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(data_json) {
        let ordered: BTreeMap<_, _> = obj.into_iter().collect();
        for (key, value) in ordered {
            let value = match value {
                Value::String(s) => s.replace('\'', "'\\''"),
                other => other.to_string(),
            };
            variables.push_str(&format!("{key}='{value}'\n"));
        }
    }
    format!("{variables}{code}")
}

/// PowerShell preamble that materializes `$data` variables from the JSON
/// environment variable (reference `execute_powershell`).
pub fn powershell_preamble() -> String {
    format!(
        "\n[Console]::OutputEncoding = [System.Text.Encoding]::UTF8\n$OutputEncoding = [System.Text.Encoding]::UTF8\n$__jsonData = [Environment]::GetEnvironmentVariable('{POWERSHELL_DATA_ENV}')\nif ($__jsonData) {{\n    $__data = ConvertFrom-Json -InputObject $__jsonData\n    if ($__data) {{\n        foreach ($__prop in $__data.PSObject.Properties) {{\n            Set-Variable -Name $__prop.Name -Value $__prop.Value\n        }}\n    }}\n}}\n"
    )
}

/// Full PowerShell code passed to `-EncodedCommand`.
pub fn wrap_powershell(code: &str) -> String {
    format!("{}{}", powershell_preamble(), code)
}

/// Standard base64 (RFC 4648, with padding) without an extra dependency.
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// UTF-16LE + base64 encoding expected by `powershell -EncodedCommand`.
pub fn encode_powershell_command(code: &str) -> String {
    let utf16: Vec<u8> = code.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    base64_encode(&utf16)
}

fn parse_quoted_stdout(stdout: &str, error: ScriptError) -> Result<String, ScriptError> {
    serde_json::from_str::<String>(stdout.trim_matches(|c: char| c.is_whitespace()))
        .map_err(|_| error)
}

/// Decodes JavaScript/Python action stdout (JSON string emitted by the wrapper).
pub fn parse_json_string_output(stdout: &str) -> Result<String, ScriptError> {
    parse_quoted_stdout(stdout, ScriptError::InvalidOutput)
}

/// Decodes the predicate wrapper output (`true` / `false`).
pub fn parse_predicate_output(stdout: &str) -> Result<bool, ScriptError> {
    match stdout.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(ScriptError::InvalidOutput),
    }
}

/// Decodes trimmed shell/PowerShell stdout (Rust `str::trim` semantics).
pub fn parse_trimmed_output(stdout: &str) -> String {
    stdout.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ScriptLang;

    #[test]
    fn language_mapping_and_error_codes_are_stable() {
        assert_eq!(
            ScriptLanguage::from_model(Some(ScriptLang::Javascript)),
            Ok(ScriptLanguage::Javascript)
        );
        assert_eq!(
            ScriptLanguage::from_model(Some(ScriptLang::Python)),
            Ok(ScriptLanguage::Python)
        );
        assert_eq!(
            ScriptLanguage::from_model(Some(ScriptLang::Shell)),
            Ok(ScriptLanguage::Shell)
        );
        assert_eq!(
            ScriptLanguage::from_model(Some(ScriptLang::Powershell)),
            Ok(ScriptLanguage::Powershell)
        );
        assert_eq!(
            ScriptLanguage::from_model(None),
            Err(ScriptError::UnsupportedLanguage("<missing>".into()))
        );
        let missing = ScriptError::MissingRuntime(ScriptLanguage::Javascript);
        assert_eq!(missing.code(), "script_runtime_missing");
        assert!(missing.to_string().contains("Node.js"));
        assert_eq!(ScriptError::Timeout.code(), "script_timeout");
        assert_eq!(
            ScriptError::OutputTooLarge.code(),
            "script_output_too_large"
        );
        assert_eq!(ScriptError::InvalidOutput.code(), "script_invalid_output");
        assert_eq!(ScriptError::SpawnFailed.code(), "script_spawn_failed");
    }

    #[test]
    fn script_input_json_contains_reference_fields() {
        let input = ScriptInput::new("2026-12-19T00:00:00.000Z", "clip", "选中");
        let value: Value = serde_json::from_str(&input.to_json()).unwrap();
        assert_eq!(value["datetime"], "2026-12-19T00:00:00.000Z");
        assert_eq!(value["clipboard"], "clip");
        assert_eq!(value["selection"], "选中");
        assert_eq!(value.as_object().unwrap().len(), 3);
        let pred: Value = serde_json::from_str(&predicate_input_json("s", "C:\\a.exe")).unwrap();
        assert_eq!(pred["selection"], "s");
        assert_eq!(pred["appId"], "C:\\a.exe");
    }

    #[test]
    fn wrappers_embed_data_and_entry_points() {
        let data = ScriptInput::new("d", "c", "s").to_json();
        let js = wrap_js_action(&data, "function process(data){ return data.selection; }");
        assert!(js.contains("const data = {"));
        assert!(js.contains("process(data)"));
        assert!(js.contains("JSON.stringify"));
        assert!(js.contains("'undefined'"));
        let pred = wrap_js_predicate(&data, "function matches(data){ return true; }");
        assert!(pred.contains("matches(data)"));
        assert!(pred.contains("typeof result !== 'boolean'"));
        let py = wrap_python(&data, "def process(data):\n    return data['selection']");
        assert!(py.contains("sys.stdout = sys.stderr"));
        assert!(py.contains("result = process(data)"));
        assert!(py.contains("json.dumps(__text, ensure_ascii=False)"));
        assert!(!py.contains("PYTHONIOENCODING"));
    }

    #[test]
    fn shell_script_quotes_variables_and_handles_non_strings() {
        let data = serde_json::json!({
            "selection": "it's a \"test\"",
            "clipboard": "",
            "n": 5
        })
        .to_string();
        let script = build_shell_script(&data, "printf '%s' \"$selection\"");
        assert!(script.contains("selection='it'\\''s a \"test\"'\n"));
        assert!(script.contains("clipboard=''\n"));
        assert!(script.contains("n='5'\n"));
        assert!(script.ends_with("printf '%s' \"$selection\""));
    }

    #[test]
    fn powershell_wrapper_encodes_utf16le_base64() {
        let code = wrap_powershell("Write-Output $selection");
        assert!(code.contains("TEXTGO_POWERSHELL_DATA"));
        assert!(code.contains("ConvertFrom-Json"));
        let encoded = encode_powershell_command("hi");
        // "hi" in UTF-16LE: 68 00 69 00 -> base64 "aABpAA=="
        assert_eq!(encoded, "aABpAA==");
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0xFF, 0xFE, 0xFD]), "//79");
    }

    #[test]
    fn stdout_decoders_preserve_boundaries() {
        // JSON string output keeps leading/trailing spaces and newlines.
        let emitted = serde_json::to_string("  first\nlast\n").unwrap() + "\n";
        assert_eq!(
            parse_json_string_output(&emitted).unwrap(),
            "  first\nlast\n"
        );
        assert_eq!(
            parse_json_string_output("\"undefined\"").unwrap(),
            "undefined"
        );
        assert_eq!(
            parse_json_string_output("\"{\\\"a\\\":1}\"").unwrap(),
            "{\"a\":1}"
        );
        assert_eq!(
            parse_json_string_output("not json"),
            Err(ScriptError::InvalidOutput)
        );
        assert_eq!(parse_predicate_output(" true \n"), Ok(true));
        assert_eq!(parse_predicate_output("false"), Ok(false));
        assert_eq!(parse_predicate_output("1"), Err(ScriptError::InvalidOutput));
        assert_eq!(parse_trimmed_output("  out\n"), "out");
    }
}
