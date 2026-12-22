//! Secure configuration persistence, Windows DPAPI credential protection and
//! native JSON file dialogs (T13).
//!
//! * `config.json` holds only non-secret settings (providers keep name/base URL,
//!   API keys are empty).
//! * `secrets.dat` is a sibling file containing a DPAPI-protected JSON
//!   [`SecretBundle`] bound to the current Windows user and an app-specific
//!   entropy value. Copying either file alone to another user/machine does not
//!   reveal keys.
//! * Legacy plaintext keys already present in `config.json` are migrated into
//!   `secrets.dat` on load; failures are surfaced instead of silently losing
//!   credentials.
//! * No secret value is ever logged or included in error strings.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::slice;

use rustytext_core::config::{load_config, save_config_atomic};
use rustytext_core::model::ConfigFile;
use rustytext_core::secrets::{
    apply_secrets, config_contains_plaintext_secrets, extract_secrets, redact_config, SecretBundle,
};

use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
    OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};

pub const SECRETS_FILE_NAME: &str = "secrets.dat";
const SECRETS_MAGIC: &[u8; 4] = b"TGN1";
const DPAPI_ENTROPY: &[u8] = b"top.xylitol.textgo.native:credentials:v1";

/// Sibling credential file for a config path.
pub fn secrets_path_for(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(SECRETS_FILE_NAME)
}

fn zeroize(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    }
}

fn dpapi_protect(plain: &[u8]) -> Result<Vec<u8>, String> {
    let input = blob(plain);
    let entropy = blob(DPAPI_ENTROPY);
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptProtectData(
            &input,
            null(),
            &entropy,
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(format!(
            "DPAPI 加密失败（系统错误 {}）",
            io::Error::last_os_error().raw_os_error().unwrap_or(0)
        ));
    }
    let result = if output.pbData.is_null() || output.cbData == 0 {
        Vec::new()
    } else {
        unsafe { slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec()
    };
    unsafe {
        LocalFree(output.pbData as HLOCAL);
    }
    if result.is_empty() {
        return Err("DPAPI 加密返回空数据".into());
    }
    Ok(result)
}

fn dpapi_unprotect(cipher: &[u8]) -> Result<Vec<u8>, String> {
    let input = blob(cipher);
    let entropy = blob(DPAPI_ENTROPY);
    let mut output = CRYPT_INTEGER_BLOB::default();
    let mut description: *mut u16 = null_mut();
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            &mut description,
            &entropy,
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if !description.is_null() {
        unsafe {
            LocalFree(description as HLOCAL);
        }
    }
    if ok == 0 {
        return Err(format!(
            "DPAPI 解密失败（系统错误 {}）；凭据文件可能属于其他用户或已损坏",
            io::Error::last_os_error().raw_os_error().unwrap_or(0)
        ));
    }
    let result = if output.pbData.is_null() || output.cbData == 0 {
        Vec::new()
    } else {
        unsafe { slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec()
    };
    unsafe {
        LocalFree(output.pbData as HLOCAL);
    }
    Ok(result)
}

fn temp_path_for(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "secrets.dat".into());
    name.push(format!(".tmp-{}", std::process::id()));
    path.with_file_name(name)
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("凭据目录创建失败：{e}"))?;
    }
    let temp = temp_path_for(path);
    let result = (|| -> io::Result<()> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|e| format!("凭据文件写入失败：{e}"))
}

/// Encrypt a secret bundle and write `secrets.dat` atomically. An empty bundle
/// removes the file so no stale credentials remain.
fn write_secret_bundle(secrets_path: &Path, bundle: &SecretBundle) -> Result<(), String> {
    if bundle.is_empty() {
        match fs::remove_file(secrets_path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(format!("凭据文件删除失败：{err}")),
        }
    }
    let mut plain = serde_json::to_vec(bundle).map_err(|e| format!("凭据序列化失败：{e}"))?;
    let cipher = match dpapi_protect(&plain) {
        Ok(cipher) => cipher,
        Err(err) => {
            zeroize(&mut plain);
            return Err(err);
        }
    };
    zeroize(&mut plain);
    let mut file_bytes = Vec::with_capacity(SECRETS_MAGIC.len() + cipher.len());
    file_bytes.extend_from_slice(SECRETS_MAGIC);
    file_bytes.extend_from_slice(&cipher);
    write_bytes_atomic(secrets_path, &file_bytes)
}

fn read_secret_bundle(secrets_path: &Path) -> Result<SecretBundle, String> {
    match fs::read(secrets_path) {
        Ok(bytes) => {
            if bytes.len() < SECRETS_MAGIC.len() || &bytes[..SECRETS_MAGIC.len()] != SECRETS_MAGIC {
                return Err("凭据文件格式无效（缺少 TGN1 标识）".into());
            }
            let mut plain = dpapi_unprotect(&bytes[SECRETS_MAGIC.len()..])?;
            let parsed = serde_json::from_slice::<SecretBundle>(&plain)
                .map_err(|e| format!("凭据载荷解析失败：{e}"));
            zeroize(&mut plain);
            parsed
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(SecretBundle::default()),
        Err(err) => Err(format!("凭据文件读取失败：{err}")),
    }
}

/// Save configuration with credentials protected:
/// 1. Write/remove `secrets.dat` (DPAPI, atomic).
/// 2. Write redacted `config.json` (atomic; no plaintext API keys).
pub fn save_config_secure(config_path: &Path, config: &ConfigFile) -> Result<(), String> {
    let secrets_path = secrets_path_for(config_path);
    let bundle = extract_secrets(config);
    write_secret_bundle(&secrets_path, &bundle)?;
    let redacted = redact_config(config);
    save_config_atomic(config_path, &redacted)
}

/// Load configuration and merge decrypted credentials. Plaintext secrets left
/// by older builds are migrated into `secrets.dat` and removed from
/// `config.json` on the first successful load.
pub fn load_config_secure(config_path: &Path) -> Result<ConfigFile, String> {
    let mut config = load_config(config_path)?;
    let had_plaintext = config_contains_plaintext_secrets(&config);
    let bundle = read_secret_bundle(&secrets_path_for(config_path))?;
    apply_secrets(&mut config, &bundle);
    if had_plaintext {
        save_config_secure(config_path, &config).map_err(|e| format!("迁移明文凭据失败：{e}"))?;
    }
    Ok(config)
}

/// True when `config.json` currently contains plaintext credentials (used by
/// diagnostics without printing any value).
pub fn config_file_has_plaintext_secrets(config_path: &Path) -> bool {
    load_config(config_path)
        .map(|config| config_contains_plaintext_secrets(&config))
        .unwrap_or(false)
}

fn wide_null(text: &str) -> Vec<u16> {
    OsStr::new(text)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn file_filter(parts: &[&str]) -> Vec<u16> {
    let mut filter = Vec::new();
    for part in parts {
        filter.extend(OsStr::new(part).encode_wide());
        filter.push(0);
    }
    filter.push(0);
    filter
}

const JSON_FILTER: &[&str] = &["JSON 配置 (*.json)", "*.json", "所有文件 (*.*)", "*.*"];
const ICON_FILTER: &[&str] = &[
    "图标文件 (*.ico)",
    "*.ico",
    "所有文件 (*.*)",
    "*.*",
];
const ACTION_ICON_FILTER: &[&str] = &[
    "按钮图标 (*.svg;*.png;*.ico)",
    "*.svg;*.png;*.ico",
    "所有文件 (*.*)",
    "*.*",
];

unsafe fn open_file_dialog(
    title: &str,
    default_name: Option<&str>,
    save: bool,
    filter_parts: &[&str],
    default_ext: &str,
) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 32768];
    if let Some(name) = default_name {
        for (slot, unit) in buffer.iter_mut().zip(name.encode_utf16()) {
            *slot = unit;
        }
    }
    let filter = file_filter(filter_parts);
    let title_wide = wide_null(title);
    let ext_wide = wide_null(default_ext);
    let mut ofn: OPENFILENAMEW = std::mem::zeroed();
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = null_mut();
    ofn.lpstrFilter = filter.as_ptr();
    ofn.nFilterIndex = 1;
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.lpstrTitle = title_wide.as_ptr();
    ofn.lpstrDefExt = ext_wide.as_ptr();
    let base_flags = OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    ofn.Flags = if save {
        base_flags | OFN_OVERWRITEPROMPT
    } else {
        base_flags | OFN_FILEMUSTEXIST
    };
    let ok = unsafe {
        if save {
            GetSaveFileNameW(&mut ofn)
        } else {
            GetOpenFileNameW(&mut ofn)
        }
    };
    if ok == 0 {
        return None;
    }
    let len = buffer.iter().position(|unit| *unit == 0).unwrap_or(0);
    if len == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
}

/// Native "open JSON" dialog. Returns `None` when the user cancels.
pub fn pick_open_json(title: &str) -> Option<PathBuf> {
    unsafe { open_file_dialog(title, None, false, JSON_FILTER, "json") }
}

/// Native "save JSON" dialog. Returns `None` when the user cancels.
pub fn pick_save_json(title: &str, default_name: &str) -> Option<PathBuf> {
    unsafe { open_file_dialog(title, Some(default_name), true, JSON_FILTER, "json") }
}

/// Native "open icon" dialog. Returns `None` when the user cancels.
pub fn pick_open_icon(title: &str) -> Option<PathBuf> {
    unsafe { open_file_dialog(title, None, false, ICON_FILTER, "ico") }
}

/// Native "open action icon" dialog (SVG/PNG/ICO). Returns `None` on cancel.
pub fn pick_open_action_icon(title: &str) -> Option<PathBuf> {
    unsafe { open_file_dialog(title, None, false, ACTION_ICON_FILTER, "svg") }
}

/// Read a UTF-8 JSON document chosen by the user. Error strings omit contents.
pub fn read_text_file(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("读取文件失败：{e}"))?;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err("文件过大（上限 8 MiB）".into());
    }
    String::from_utf8(bytes).map_err(|_| "文件不是有效的 UTF-8 文本".to_string())
}

/// Write a UTF-8 JSON document atomically to a user-chosen path.
pub fn write_text_file(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("目录创建失败：{e}"))?;
        }
    }
    let temp = temp_path_for(path);
    let result = (|| -> io::Result<()> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(text.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|e| format!("写入文件失败：{e}"))
}

/// Release diagnostic for T13: runs secure save/load (DPAPI + redacted
/// config.json), a simulated restart, legacy import report/apply and redacted
/// vs explicit-secret export against a temporary directory. Prints only safe
/// boolean/count metadata (never keys or config text).
pub fn run_config_smoke() -> i32 {
    use rustytext_core::config::{export_config_json, validate_config, CURRENT_SCHEMA_VERSION};
    use rustytext_core::import::import_detailed;
    use rustytext_core::model::{ChatOptions, CustomProvider, Prompt, Rule, Searcher, Shortcut};

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "rustytext-native-config-smoke-{}-{unique}",
        std::process::id()
    ));
    if let Err(err) = fs::create_dir_all(&dir) {
        println!("config_smoke=failed detail=temp_dir:{err}");
        return 1;
    }
    let path = dir.join("config.json");
    let secrets_file = secrets_path_for(&path);

    let mut config = ConfigFile {
        schema_version: CURRENT_SCHEMA_VERSION,
        openai_api_key: "rt-smoke-openai-secret".into(),
        ..ConfigFile::default()
    };
    config.providers.push(CustomProvider {
        name: "mock".into(),
        base_url: "http://127.0.0.1:11434/v1".into(),
        api_key: "rt-smoke-custom-secret".into(),
    });
    config.prompts.push(Prompt {
        id: "p1".into(),
        provider: "mock".into(),
        model: "smoke-model".into(),
        prompt: "{{selection}}".into(),
        options: ChatOptions {
            system_prompt: Some("sys".into()),
            ..Default::default()
        },
        ..Default::default()
    });
    config.searchers.push(Searcher {
        id: "s1".into(),
        url: "https://example.com/?q={{selection}}".into(),
        ..Default::default()
    });
    config.shortcuts.insert(
        "MouseClick+MouseMove".into(),
        Shortcut {
            rules: vec![
                Rule {
                    id: "copy".into(),
                    shortcut: "MouseClick+MouseMove".into(),
                    case: "numbers".into(),
                    action: "copy".into(),
                    ..Default::default()
                },
                Rule {
                    id: "ask".into(),
                    shortcut: "MouseClick+MouseMove".into(),
                    case: "url".into(),
                    action: "prompt-p1".into(),
                    ..Default::default()
                },
                Rule {
                    id: "search".into(),
                    shortcut: "MouseClick+MouseMove".into(),
                    case: "email".into(),
                    action: "searcher-s1".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
    );

    let saved = save_config_secure(&path, &config).is_ok();
    let config_text = fs::read_to_string(&path).unwrap_or_default();
    let plaintext_absent = !config_text.contains("rt-smoke-openai-secret")
        && !config_text.contains("rt-smoke-custom-secret");
    let secrets_encrypted = secrets_file.exists()
        && fs::read(&secrets_file)
            .map(|bytes| {
                !bytes.windows(22).any(|w| w == b"rt-smoke-openai-secret")
                    && !bytes.windows(22).any(|w| w == b"rt-smoke-custom-secret")
            })
            .unwrap_or(false);
    let dpapi_roundtrip = dpapi_protect(b"smoke-secret")
        .and_then(|cipher| dpapi_unprotect(&cipher))
        .map(|plain| plain == b"smoke-secret")
        .unwrap_or(false);

    let reloaded = load_config_secure(&path).ok();
    let restart_ok = reloaded.as_ref().is_some_and(|loaded| {
        loaded.openai_api_key == "rt-smoke-openai-secret"
            && loaded
                .providers
                .first()
                .is_some_and(|p| p.api_key == "rt-smoke-custom-secret")
            && loaded.prompts.len() == 1
            && loaded.shortcuts["MouseClick+MouseMove"].rules.len() == 3
    });

    // Export: default redacted, explicit include keeps keys.
    let export_redacted_ok = export_config_json(&config, false)
        .map(|text| {
            !text.contains("rt-smoke-openai-secret")
                && !text.contains("rt-smoke-custom-secret")
                && text.contains("http://127.0.0.1:11434/v1")
        })
        .unwrap_or(false);
    let export_with_secrets_ok = export_config_json(&config, true)
        .map(|text| {
            text.contains("rt-smoke-openai-secret") && text.contains("rt-smoke-custom-secret")
        })
        .unwrap_or(false);

    // Legacy import with supported, converted and unsupported items; applied
    // with the same secure persistence path as the settings window.
    let legacy = serde_json::json!({
        "appName": "TextGO",
        "appVersion": "1.1.0",
        "osType": "windows",
        "settings": {
            "shortcuts": {
                "MouseClick+MouseMove": {
                    "mode": "toolbar",
                    "rules": [
                        {"id": "c1", "shortcut": "MouseClick+MouseMove", "case": "numbers", "action": "copy"},
                        {"id": "s1", "shortcut": "MouseClick+MouseMove", "case": "numbers", "action": "script-x"},
                        {"id": "q1", "shortcut": "MouseClick+MouseMove", "case": "url", "action": "copy", "outputMode": "replace"}
                    ]
                }
            },
            "prompts": [{"id": "p1", "provider": "openai", "model": "gpt-4o-mini", "prompt": "{{selection}}"}],
            "scripts": [{"id": "x", "lang": "javascript", "script": "return 1"}],
            "openaiApiKey": "sk-imported-secret",
            "toolbarMaxActions": 99,
            "blacklist": ["C:\\App\\x.exe", "https://example.org/*"],
            "toolbarOpacity": 80
        }
    })
    .to_string();
    let import_report = import_detailed(&legacy).ok();
    let (import_supported, import_converted, import_unsupported, rules_retained) = import_report
        .as_ref()
        .map(|report| {
            let (s, c, u) = report.counts();
            let rules = report
                .config
                .shortcuts
                .get("MouseClick+MouseMove")
                .map(|section| section.rules.len())
                .unwrap_or(0);
            (s, c, u, rules)
        })
        .unwrap_or((0, 0, 0, 0));
    let import_ok = import_report.as_ref().is_some_and(|report| {
        report.applicable
            && rules_retained == 3
            && import_unsupported >= 3
            && import_converted >= 2
            && report.config.settings.toolbar_action_count == 12
            && report.config.settings.toolbar_opacity == 80
            && !report.config.extra.contains_key("toolbarOpacity")
    });

    let apply_import_ok = if let Some(report) = &import_report {
        save_config_secure(&path, &report.config).is_ok()
            && load_config_secure(&path)
                .map(|loaded| {
                    loaded.shortcuts["MouseClick+MouseMove"].rules.len() == 3
                        && loaded.openai_api_key == "sk-imported-secret"
                        && !fs::read_to_string(&path)
                            .unwrap_or_default()
                            .contains("sk-imported-secret")
                })
                .unwrap_or(false)
    } else {
        false
    };
    let validation_ok = validate_config(&config).is_empty();

    let pass = saved
        && plaintext_absent
        && secrets_encrypted
        && dpapi_roundtrip
        && restart_ok
        && export_redacted_ok
        && export_with_secrets_ok
        && import_ok
        && apply_import_ok
        && validation_ok;

    println!("config_smoke={}", if pass { "ok" } else { "failed" });
    println!("atomic_save={}", if saved { "ok" } else { "failed" });
    println!(
        "dpapi_roundtrip={}",
        if dpapi_roundtrip { "ok" } else { "failed" }
    );
    println!("plaintext_absent={}", plaintext_absent);
    println!("secrets_file_encrypted={}", secrets_encrypted);
    println!("restart_load={}", if restart_ok { "ok" } else { "failed" });
    println!("export_redacted={}", export_redacted_ok);
    println!("export_with_secrets_explicit={}", export_with_secrets_ok);
    println!("import_format=legacy-export");
    println!("import_supported={import_supported}");
    println!("import_converted={import_converted}");
    println!("import_unsupported={import_unsupported}");
    println!("import_rules_retained={rules_retained}");
    println!("import_report_ok={}", import_ok && validation_ok);
    println!("import_applied_secure={}", apply_import_ok);

    let _ = fs::remove_dir_all(&dir);
    if pass {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    use rustytext_core::model::{CustomProvider, Prompt, Rule, Shortcut};

    fn temp_dir(tag: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rustytext-native-credentials-{tag}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_config() -> ConfigFile {
        let mut config = ConfigFile {
            schema_version: 1,
            openai_api_key: "rt-openai-test-secret".into(),
            openrouter_api_key: "rt-openrouter-test-secret".into(),
            ..ConfigFile::default()
        };
        config.providers.push(CustomProvider {
            name: "local".into(),
            base_url: "http://127.0.0.1:11434/v1".into(),
            api_key: "sk-local-test-secret".into(),
        });
        config.prompts.push(Prompt {
            id: "p1".into(),
            provider: "openai".into(),
            model: "gpt-test".into(),
            prompt: "{{selection}}".into(),
            ..Default::default()
        });
        config.shortcuts.insert(
            "MouseClick+MouseMove".into(),
            Shortcut {
                rules: vec![Rule {
                    id: "r1".into(),
                    shortcut: "MouseClick+MouseMove".into(),
                    case: "numbers".into(),
                    action: "copy".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        config
    }

    #[test]
    fn dpapi_roundtrip_hides_plaintext_and_rejects_tampering() {
        let plain = b"rt-dpapi-roundtrip-secret";
        let cipher = dpapi_protect(plain).expect("DPAPI should be available on Windows");
        assert!(!cipher.windows(plain.len()).any(|window| window == plain));
        let decrypted = dpapi_unprotect(&cipher).expect("decrypt");
        assert_eq!(decrypted, plain);

        let mut tampered = cipher.clone();
        tampered[0] ^= 0xff;
        assert!(dpapi_unprotect(&tampered).is_err());
        assert!(dpapi_unprotect(b"not-dpapi").is_err());
    }

    #[test]
    fn secure_save_keeps_secrets_out_of_config_and_restart_loads_them() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("config.json");
        let config = sample_config();
        save_config_secure(&path, &config).unwrap();

        let config_text = fs::read_to_string(&path).unwrap();
        for secret in [
            "rt-openai-test-secret",
            "rt-openrouter-test-secret",
            "sk-local-test-secret",
        ] {
            assert!(
                !config_text.contains(secret),
                "plaintext secret in config.json"
            );
        }
        assert!(config_text.contains("http://127.0.0.1:11434/v1"));
        assert!(config_text.contains("\"schemaVersion\": 1"));
        let secrets_path = secrets_path_for(&path);
        assert!(secrets_path.exists());
        let secret_bytes = fs::read(&secrets_path).unwrap();
        assert!(secret_bytes.starts_with(SECRETS_MAGIC));
        for secret in [
            "rt-openai-test-secret",
            "rt-openrouter-test-secret",
            "sk-local-test-secret",
        ] {
            assert!(!secret_bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes()));
        }
        assert!(!config_file_has_plaintext_secrets(&path));

        // Simulate an app restart: fresh load from disk merges DPAPI keys.
        let loaded = load_config_secure(&path).unwrap();
        assert_eq!(loaded.openai_api_key, "rt-openai-test-secret");
        assert_eq!(loaded.openrouter_api_key, "rt-openrouter-test-secret");
        assert_eq!(loaded.providers[0].api_key, "sk-local-test-secret");
        assert_eq!(loaded.prompts.len(), 1);
        assert_eq!(loaded.shortcuts["MouseClick+MouseMove"].rules.len(), 1);

        // Editing a key and saving again replaces the bundle; deleting all
        // keys removes secrets.dat and leaves no stale credential.
        let mut edited = loaded.clone();
        edited.openai_api_key = "sk-openai-new-secret".into();
        save_config_secure(&path, &edited).unwrap();
        let loaded2 = load_config_secure(&path).unwrap();
        assert_eq!(loaded2.openai_api_key, "sk-openai-new-secret");
        assert!(!fs::read_to_string(&path)
            .unwrap()
            .contains("sk-openai-new-secret"));
        let mut no_secrets = loaded2;
        no_secrets.openai_api_key.clear();
        no_secrets.openrouter_api_key.clear();
        no_secrets.providers[0].api_key.clear();
        save_config_secure(&path, &no_secrets).unwrap();
        assert!(!secrets_path.exists());
        let loaded3 = load_config_secure(&path).unwrap();
        assert!(loaded3.openai_api_key.is_empty());
        assert!(loaded3.providers[0].api_key.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_plaintext_config_is_migrated_on_load() {
        let dir = temp_dir("migrate");
        let path = dir.join("config.json");
        let config = sample_config();
        // Old build wrote full config (including keys) with plain JSON.
        rustytext_core::config::save_config_atomic(&path, &config).unwrap();
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("rt-openai-test-secret"));

        let migrated = load_config_secure(&path).unwrap();
        assert_eq!(migrated.openai_api_key, "rt-openai-test-secret");
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("rt-openai-test-secret"));
        assert!(!text.contains("sk-local-test-secret"));
        assert!(secrets_path_for(&path).exists());
        // Second load uses the encrypted bundle only.
        let again = load_config_secure(&path).unwrap();
        assert_eq!(again.providers[0].api_key, "sk-local-test-secret");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupted_secret_file_is_reported_without_losing_config() {
        let dir = temp_dir("corrupt");
        let path = dir.join("config.json");
        let config = sample_config();
        save_config_secure(&path, &config).unwrap();
        fs::write(secrets_path_for(&path), b"garbage").unwrap();
        let err = load_config_secure(&path).unwrap_err();
        assert!(err.contains("TGN1") || err.contains("凭据"), "err={err}");
        // Config document itself is still intact and redacted.
        let raw = load_config(&path).unwrap();
        assert_eq!(raw.prompts.len(), 1);
        assert!(raw.openai_api_key.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_file_write_is_atomic_and_roundtrips() {
        let dir = temp_dir("files");
        let path = dir.join("export.json");
        let text = "{\"schemaVersion\":1}";
        write_text_file(&path, text).unwrap();
        assert_eq!(read_text_file(&path).unwrap().trim(), text);
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            1,
            "temp file must not remain"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
