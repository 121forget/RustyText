//! OCR component package (`.rtxext`, magic `RTXOCR01`) and on-demand store.
//!
//! Format: `RTXOCR01 | format u16 | protocol u16 | arch u16 | reserved u16 |
//! exe_len u32 | exe`. Installs are catalog-only (HTTPS + sha256 from the
//! index); there is deliberately no local-file picker for this component.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use rustytext_core::ocr::{effective_max_dim, OcrErrorCode, PROTOCOL, PRODUCT_MAX_IMAGE_DIM};

const CATALOG_BASE: &str =
    "https://raw.githubusercontent.com/121forget/RustyText/refs/heads/main/extensions";
const MAX_CATALOG: usize = 128 * 1024;
const MAX_PACKAGE: usize = 16 * 1024 * 1024 + 64;
const MIN_EXE: usize = 64 * 1024;
const MAX_EXE: usize = 16 * 1024 * 1024;
const HEADER: usize = 20;
const MAGIC: &[u8; 8] = b"RTXOCR01";
const EXE: &str = "rustytext-ocr.exe";
const FORMAT: u16 = 1;

#[cfg(target_arch = "x86_64")]
const PLATFORM: Option<(&str, u16, u16)> = Some(("x64", 0x8664, 1));
#[cfg(target_arch = "aarch64")]
const PLATFORM: Option<(&str, u16, u16)> = Some(("arm64", 0xaa64, 2));
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const PLATFORM: Option<(&str, u16, u16)> = None;

#[derive(Clone, Debug, Deserialize)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    packages: std::collections::BTreeMap<String, CatalogPackage>,
}

#[derive(Clone, Debug, Deserialize)]
struct CatalogPackage {
    file: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    schema_version: u32,
    extensions: Vec<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProbeInfo {
    pub version: String,
    pub max_dimension: u32,
    pub languages: Vec<String>,
    pub user_profile: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct InstalledFile {
    #[serde(default)]
    version: String,
    #[serde(default)]
    sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    probe: Option<ProbeInfo>,
}

#[derive(Clone, Debug)]
pub struct Installed {
    pub enabled: bool,
    pub version: String,
}

struct Store {
    root: PathBuf,
    installed: Option<Installed>,
    max_dimension: Option<u32>,
    languages: Vec<String>,
    user_profile: Option<String>,
}

impl Store {
    fn open(root: PathBuf) -> Self {
        let mut store = Self {
            root,
            installed: None,
            max_dimension: None,
            languages: Vec::new(),
            user_profile: None,
        };
        store.reload();
        store
    }

    fn payload(&self) -> PathBuf {
        self.root.join("payload")
    }

    fn exe(&self) -> PathBuf {
        self.payload().join(EXE)
    }

    fn reload(&mut self) {
        let exe = self.exe();
        if !exe.is_file() {
            self.installed = None;
            self.max_dimension = None;
            self.languages.clear();
            self.user_profile = None;
            return;
        }
        let file = fs::read(self.payload().join("installed.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<InstalledFile>(&bytes).ok())
            .unwrap_or_default();
        self.installed = Some(Installed {
            enabled: !self.payload().join("disabled").exists(),
            version: file.version,
        });
        self.max_dimension = file.probe.as_ref().map(|probe| probe.max_dimension);
        self.languages = file.probe.as_ref().map(|p| p.languages.clone()).unwrap_or_default();
        self.user_profile = file.probe.and_then(|probe| probe.user_profile);
    }

    fn set_enabled(&mut self, enabled: bool) -> io::Result<()> {
        if self.installed.is_none() {
            return Err(io::ErrorKind::NotFound.into());
        }
        let marker = self.payload().join("disabled");
        if enabled {
            match fs::remove_file(&marker) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        } else {
            fs::write(&marker, [])?;
        }
        self.reload();
        Ok(())
    }

    fn uninstall(&mut self) -> io::Result<()> {
        if self.installed.is_none() {
            return Err(io::ErrorKind::NotFound.into());
        }
        let payload = self.payload();
        // Delete the executable first: if it is locked, leave the installed
        // state and remaining files untouched.
        fs::remove_file(payload.join(EXE))?;
        let _ = fs::remove_file(payload.join("disabled"));
        let _ = fs::remove_file(payload.join("installed.json"));
        let _ = fs::remove_dir(&payload);
        self.reload();
        Ok(())
    }

    fn write_probe(&mut self, probe: ProbeInfo) {
        if self.installed.is_none() {
            return;
        }
        let mut file = self.read_installed_file();
        file.probe = Some(probe);
        self.write_installed_file(&file);
        self.reload();
    }

    fn read_installed_file(&self) -> InstalledFile {
        fs::read(self.payload().join("installed.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn write_installed_file(&self, file: &InstalledFile) {
        if let Ok(bytes) = serde_json::to_vec_pretty(file) {
            let _ = fs::write(self.payload().join("installed.json"), bytes);
        }
    }
}

fn store() -> &'static Mutex<Store> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    STORE.get_or_init(|| {
        Mutex::new(Store::open(
            crate::app_data_dir().join("extensions").join("ocr"),
        ))
    })
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn parse_catalog(bytes: &[u8], architecture: &str) -> Result<Vec<CatalogEntry>, String> {
    let catalog: Catalog = serde_json::from_slice(bytes).map_err(|err| err.to_string())?;
    if catalog.schema_version != 1 {
        return Err("不支持此扩展索引格式。".into());
    }
    let mut best: Option<(semver::Version, CatalogEntry)> = None;
    for value in catalog.extensions {
        let Ok(entry) = serde_json::from_value::<CatalogEntry>(value) else {
            continue;
        };
        if entry.id != "ocr" {
            continue;
        }
        let Ok(version) = semver::Version::parse(&entry.version) else {
            continue;
        };
        if version.major != 1 || !version.pre.is_empty() {
            continue;
        }
        let Some(package) = entry.packages.get(architecture) else {
            continue;
        };
        if package.file != format!("rustytext-ocr-{version}-windows-{architecture}.rtxext")
            || package.sha256.len() != 64
            || !package.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            continue;
        }
        if best.as_ref().is_none_or(|(current, _)| version > *current) {
            best = Some((version, entry));
        }
    }
    Ok(best.map(|(_, entry)| vec![entry]).unwrap_or_default())
}

/// Validates the `RTXOCR01` container and returns the embedded executable.
fn split(data: &[u8]) -> io::Result<&[u8]> {
    let Some((_, machine, arch_tag)) = PLATFORM else {
        return Err(invalid("当前 Windows 架构没有受支持的扩展包"));
    };
    if data.len() < HEADER || &data[..8] != MAGIC {
        return Err(invalid("请选择有效的截图取字扩展包（.rtxext）"));
    }
    let format = u16::from_le_bytes([data[8], data[9]]);
    let protocol = u16::from_le_bytes([data[10], data[11]]);
    let arch = u16::from_le_bytes([data[12], data[13]]);
    let exe_len = u32::from_le_bytes(data[16..20].try_into().unwrap()) as usize;
    if format != FORMAT {
        return Err(invalid("不支持此扩展包格式"));
    }
    if protocol != PROTOCOL {
        return Err(invalid("扩展包与当前版本不兼容"));
    }
    if arch != arch_tag || !(MIN_EXE..=MAX_EXE).contains(&exe_len) || data.len() != HEADER + exe_len {
        return Err(invalid("扩展包不完整或与当前架构不兼容"));
    }
    let exe = &data[HEADER..];
    let pe = u32::from_le_bytes(exe[60..64].try_into().unwrap()) as usize;
    let signature = pe.checked_add(24).and_then(|end| exe.get(pe..end));
    let Some(coff) = signature.filter(|coff| exe.starts_with(b"MZ") && coff.starts_with(b"PE\0\0"))
    else {
        return Err(invalid("扩展包没有有效的 Windows 程序"));
    };
    let characteristics = u16::from_le_bytes([coff[22], coff[23]]);
    if u16::from_le_bytes([coff[4], coff[5]]) != machine || characteristics & 0x2002 != 0x0002 {
        return Err(invalid("扩展程序与当前 Windows 架构不兼容"));
    }
    Ok(exe)
}

fn install_bytes(data: &[u8], version: &str, sha256: &str) -> io::Result<()> {
    let exe = split(data)?;
    let mut store = store()
        .lock()
        .map_err(|_| io::Error::other("无法读取扩展状态"))?;
    let parent = store.root.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    fs::create_dir_all(&store.root)?;
    let stage = parent.join(format!(".ocr-stage-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    let staged_payload = stage.join("payload");
    fs::create_dir_all(&staged_payload)?;
    fs::write(staged_payload.join(EXE), exe)?;
    let was_disabled = store.installed.as_ref().is_some_and(|info| !info.enabled);
    if was_disabled {
        fs::write(staged_payload.join("disabled"), [])?;
    }
    let info = InstalledFile {
        version: version.to_string(),
        sha256: sha256.to_string(),
        probe: None,
    };
    fs::write(
        staged_payload.join("installed.json"),
        serde_json::to_vec_pretty(&info).unwrap_or_default(),
    )?;

    let payload = store.payload();
    let backup = store.root.join("payload.old");
    let had_existing = payload.exists();
    if had_existing {
        let _ = fs::remove_dir_all(&backup);
        if let Err(err) = fs::rename(&payload, &backup) {
            let _ = fs::remove_dir_all(&stage);
            return Err(err);
        }
    }
    if let Err(err) = fs::rename(&staged_payload, &payload) {
        if had_existing {
            let _ = fs::rename(&backup, &payload);
        }
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }
    let _ = fs::remove_dir_all(&stage);
    let _ = fs::remove_dir_all(&backup);
    store.reload();
    Ok(())
}

async fn fetch_bytes(url: String, limit: usize) -> Result<Vec<u8>, String> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .user_agent(concat!("RustyText/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(90))
        .build()
        .map_err(|err| err.to_string())?;
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|err| err.to_string())?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("GitHub 上未找到文件（404）。".into());
    }
    response
        .error_for_status_ref()
        .map_err(|err| err.to_string())?;
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err("仓库文件超过大小限制。".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|err| err.to_string())? {
        if chunk.len() > limit - bytes.len() {
            return Err("仓库文件超过大小限制。".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub async fn read_catalog() -> Result<Vec<CatalogEntry>, String> {
    let (architecture, _, _) = PLATFORM.ok_or("当前 Windows 架构没有受支持的扩展包")?;
    let bytes = fetch_bytes(format!("{CATALOG_BASE}/extensions-index.json"), MAX_CATALOG).await?;
    parse_catalog(&bytes, architecture)
}

pub async fn download_and_install(entry: CatalogEntry) -> Result<(), String> {
    let (architecture, _, _) = PLATFORM.ok_or("当前 Windows 架构没有受支持的扩展包")?;
    let package = entry
        .packages
        .get(architecture)
        .ok_or("当前架构没有扩展包")?;
    let bytes = fetch_bytes(format!("{CATALOG_BASE}/{}", package.file), MAX_PACKAGE).await?;
    if !sha256_hex(&bytes).eq_ignore_ascii_case(&package.sha256) {
        return Err("扩展包校验失败，请重新读取列表后重试。".into());
    }
    install_bytes(&bytes, &entry.version, &package.sha256).map_err(|err| err.to_string())
}

/// Installs from already-fetched bytes (used by tests and the release script).
#[allow(dead_code)]
pub fn install_package_bytes(data: &[u8], version: &str) -> io::Result<()> {
    install_bytes(data, version, &sha256_hex(data))
}

pub fn installed() -> Option<Installed> {
    store().lock().ok()?.installed.clone()
}

pub fn active() -> bool {
    installed().is_some_and(|info| info.enabled)
}

/// Path to the helper when installed and enabled.
pub fn exe_path() -> Option<PathBuf> {
    let store = store().lock().ok()?;
    store.installed.as_ref().filter(|info| info.enabled)?;
    Some(store.exe())
}

/// Cached runtime `MaxImageDimension` from the last successful probe.
pub fn max_dimension() -> u32 {
    store()
        .lock()
        .ok()
        .map(|store| effective_max_dim(store.max_dimension))
        .unwrap_or(PRODUCT_MAX_IMAGE_DIM)
}

pub fn language_summary() -> (Vec<String>, Option<String>) {
    match store().lock() {
        Ok(store) => (store.languages.clone(), store.user_profile.clone()),
        Err(_) => (Vec::new(), None),
    }
}

fn set_enabled(enabled: bool) -> io::Result<()> {
    let mut store = store()
        .lock()
        .map_err(|_| io::Error::other("无法读取扩展状态"))?;
    store.set_enabled(enabled)
}

pub fn uninstall() -> io::Result<()> {
    crate::ocr::cancel_active_and_wait();
    let mut store = store()
        .lock()
        .map_err(|_| io::Error::other("无法读取扩展状态"))?;
    store.uninstall()
}

pub fn enable(enabled: bool) -> io::Result<()> {
    if !enabled {
        crate::ocr::cancel_active_and_wait();
    }
    let result = set_enabled(enabled);
    crate::ocr::refresh_shortcut_registration();
    result
}

/// Runs `--list-languages` once and caches the runtime limit and language list.
pub fn probe() -> Result<ProbeInfo, OcrErrorCode> {
    let exe = store()
        .lock()
        .ok()
        .filter(|store| store.installed.is_some())
        .map(|store| store.exe())
        .ok_or(OcrErrorCode::NotInstalled)?;
    let output = std::process::Command::new(&exe)
        .arg("--list-languages")
        .output()
        .map_err(|_| OcrErrorCode::NotInstalled)?;
    if !output.status.success() {
        return Err(OcrErrorCode::OcrFailed);
    }
    #[derive(Deserialize)]
    struct RawProbe {
        ok: bool,
        version: Option<String>,
        max_dimension: Option<u32>,
        languages: Option<Vec<String>>,
        user_profile: Option<String>,
    }
    let raw: RawProbe =
        serde_json::from_slice(&output.stdout).map_err(|_| OcrErrorCode::ProtocolError)?;
    if !raw.ok {
        return Err(OcrErrorCode::OcrFailed);
    }
    let probe = ProbeInfo {
        version: raw.version.unwrap_or_default(),
        max_dimension: raw.max_dimension.unwrap_or(PRODUCT_MAX_IMAGE_DIM),
        languages: raw.languages.unwrap_or_default(),
        user_profile: raw.user_profile,
    };
    if let Ok(mut store) = store().lock() {
        store.write_probe(probe.clone());
    }
    Ok(probe)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_exe() -> Vec<u8> {
        let mut exe = vec![0u8; MIN_EXE];
        exe[..2].copy_from_slice(b"MZ");
        exe[60] = 64;
        exe[64..68].copy_from_slice(b"PE\0\0");
        exe[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        exe[86] = 2;
        exe
    }

    fn bundle() -> Vec<u8> {
        let exe = fake_exe();
        let mut data = MAGIC.to_vec();
        data.extend_from_slice(&FORMAT.to_le_bytes());
        data.extend_from_slice(&PROTOCOL.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&(exe.len() as u32).to_le_bytes());
        data.extend_from_slice(&exe);
        data
    }

    #[test]
    fn validates_header_length_arch_and_pe() {
        let ok = bundle();
        assert!(split(&ok).is_ok());
        assert!(split(&ok[..ok.len() - 1]).is_err());
        let mut bad_magic = ok.clone();
        bad_magic[0] = b'X';
        assert!(split(&bad_magic).is_err());
        let mut bad_protocol = ok.clone();
        bad_protocol[10..12].copy_from_slice(&2u16.to_le_bytes());
        assert!(split(&bad_protocol).is_err());
        let mut bad_arch = ok.clone();
        bad_arch[12..14].copy_from_slice(&9u16.to_le_bytes());
        assert!(split(&bad_arch).is_err());
        let mut bad_pe = ok.clone();
        bad_pe[HEADER + 64] = b'X';
        assert!(split(&bad_pe).is_err());
    }

    #[test]
    fn catalog_accepts_only_verified_ocr_packages() {
        let sha = "ab".repeat(32);
        let catalog = serde_json::json!({
            "schemaVersion": 1,
            "extensions": [
                {"id":"editor-jump","name":"跳到编辑器","description":"x","version":"1.0.0",
                 "packages":{"x64":{"file":"rustytext-editor-jump-1.0.0-windows-x64.rtxext","sha256":sha}}},
                {"id":"ocr","name":"截图取字","description":"x","version":"1.0.0",
                 "packages":{"x64":{"file":"rustytext-ocr-1.0.0-windows-x64.rtxext","sha256":sha}}},
                {"id":"ocr","name":"截图取字","description":"x","version":"1.2.0",
                 "packages":{"x64":{"file":"rustytext-ocr-1.2.0-windows-x64.rtxext","sha256":sha}}},
                {"id":"ocr","name":"截图取字","description":"x","version":"1.3.0",
                 "packages":{"x64":{"file":"../evil.rtxext","sha256":sha}}},
                {"id":"ocr","name":"截图取字","description":"x","version":"2.0.0",
                 "packages":{"x64":{"file":"rustytext-ocr-2.0.0-windows-x64.rtxext","sha256":sha}}}
            ]
        });
        let bytes = serde_json::to_vec(&catalog).unwrap();
        let entries = parse_catalog(&bytes, "x64").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].version, "1.2.0");
        assert!(parse_catalog(&bytes, "arm64").unwrap().is_empty());
    }
}
