//! Optional RapidOCR engine package (`.rtxext`, magic `RTXRPD01`) and store.
//!
//! Format: `RTXRPD01 | format u16 | protocol u16 | arch u16 | reserved u16 |
//! exe_len u32 | det_len u32 | rec_len u32 | dict_len u32 | exe | det | rec | dict`.
//! Everything is verified against the sha256 in `extensions-index.json` before
//! installation; the helper and its ONNX models are installed together.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use rustytext_core::ocr::{effective_max_dim, OcrErrorCode, PROTOCOL, PRODUCT_MAX_IMAGE_DIM};

pub const CATALOG_BASE: &str =
    "https://raw.githubusercontent.com/121forget/RustyText/refs/heads/main/extensions";
const MAX_CATALOG: usize = 256 * 1024;
const MAX_PACKAGE: usize = 96 * 1024 * 1024 + 64;
const MIN_EXE: usize = 64 * 1024;
const MAX_EXE: usize = 64 * 1024 * 1024;
const MAX_MODEL: usize = 48 * 1024 * 1024;
const MAX_DICT: usize = 128 * 1024;
const HEADER: usize = 32;
const MAGIC: &[u8; 8] = b"RTXRPD01";
const EXE: &str = "rustytext-rapidocr.exe";
const DET: &str = "models/det.onnx";
const REC: &str = "models/rec.onnx";
const DICT: &str = "models/ppocr_keys_v1.txt";
const FORMAT: u16 = 1;
pub const ENGINE_ID: &str = "rapidocr";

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
    pub packages: std::collections::BTreeMap<String, CatalogPackage>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CatalogPackage {
    pub file: String,
    pub sha256: String,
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
}

impl Store {
    fn open(root: PathBuf) -> Self {
        let mut store = Self {
            root,
            installed: None,
            max_dimension: None,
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
        if !self.exe().is_file()
            || !self.payload().join(DET).is_file()
            || !self.payload().join(REC).is_file()
            || !self.payload().join(DICT).is_file()
        {
            self.installed = None;
            self.max_dimension = None;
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
        fs::remove_file(self.exe())?;
        let _ = fs::remove_dir_all(self.root.join("payload.old"));
        let _ = fs::rename(self.payload(), self.root.join("payload.old"));
        let _ = fs::remove_dir_all(self.root.join("payload.old"));
        self.reload();
        Ok(())
    }

    fn write_probe(&mut self, probe: ProbeInfo) {
        if self.installed.is_none() {
            return;
        }
        let mut file = fs::read(self.payload().join("installed.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<InstalledFile>(&bytes).ok())
            .unwrap_or_default();
        file.probe = Some(probe);
        if let Ok(bytes) = serde_json::to_vec_pretty(&file) {
            let _ = fs::write(self.payload().join("installed.json"), bytes);
        }
        self.reload();
    }
}

fn store() -> &'static Mutex<Store> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    STORE.get_or_init(|| {
        Mutex::new(Store::open(
            crate::app_data_dir().join("extensions").join(ENGINE_ID),
        ))
    })
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn parse_catalog(bytes: &[u8], architecture: &str) -> Result<Vec<CatalogEntry>, String> {
    let catalog: Catalog = serde_json::from_slice(bytes).map_err(|err| err.to_string())?;
    if catalog.schema_version != 1 {
        return Err("不支持此扩展索引格式。".into());
    }
    let mut best: Option<(semver::Version, CatalogEntry)> = None;
    for value in catalog.extensions {
        let Ok(entry) = serde_json::from_value::<CatalogEntry>(value) else {
            continue;
        };
        if entry.id != ENGINE_ID {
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
        if package.file
            != format!("rustytext-rapidocr-{version}-windows-{architecture}.rtxext")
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

fn validate_pe(exe: &[u8], machine: u16) -> io::Result<()> {
    if exe.len() < 64 || !exe.starts_with(b"MZ") {
        return Err(invalid("扩展包没有有效的 Windows 程序"));
    }
    let pe = u32::from_le_bytes(exe[60..64].try_into().unwrap()) as usize;
    let Some(coff) = pe
        .checked_add(24)
        .and_then(|end| exe.get(pe..end))
        .filter(|coff| coff.starts_with(b"PE\0\0"))
    else {
        return Err(invalid("扩展包没有有效的 Windows 程序"));
    };
    let characteristics = u16::from_le_bytes([coff[22], coff[23]]);
    if u16::from_le_bytes([coff[4], coff[5]]) != machine || characteristics & 0x2002 != 0x0002 {
        return Err(invalid("扩展程序与当前 Windows 架构不兼容"));
    }
    Ok(())
}

/// Splits a verified `RTXRPD01` container into exe, det, rec and dict bytes.
pub fn split(data: &[u8]) -> io::Result<(&[u8], &[u8], &[u8], &[u8])> {
    let Some((_, machine, arch_tag)) = PLATFORM else {
        return Err(invalid("当前 Windows 架构没有受支持的扩展包"));
    };
    if data.len() < HEADER || &data[..8] != MAGIC {
        return Err(invalid("请选择有效的 RapidOCR 扩展包（.rtxext）"));
    }
    let format = u16::from_le_bytes([data[8], data[9]]);
    let protocol = u16::from_le_bytes([data[10], data[11]]);
    let arch = u16::from_le_bytes([data[12], data[13]]);
    let len = |offset: usize| -> usize { u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap()) as usize };
    let exe_len = len(16);
    let det_len = len(20);
    let rec_len = len(24);
    let dict_len = len(28);
    if format != FORMAT || protocol != PROTOCOL {
        return Err(invalid("扩展包与当前版本不兼容"));
    }
    if arch != arch_tag
        || !(MIN_EXE..=MAX_EXE).contains(&exe_len)
        || !(32 * 1024..=MAX_MODEL).contains(&det_len)
        || !(32 * 1024..=MAX_MODEL).contains(&rec_len)
        || !(8..=MAX_DICT).contains(&dict_len)
    {
        return Err(invalid("扩展包不完整或与当前架构不兼容"));
    }
    let total = exe_len
        .checked_add(det_len)
        .and_then(|n| n.checked_add(rec_len))
        .and_then(|n| n.checked_add(dict_len))
        .and_then(|n| n.checked_add(HEADER));
    if total != Some(data.len()) {
        return Err(invalid("扩展包长度校验失败"));
    }
    let mut cursor = HEADER;
    let exe = &data[cursor..cursor + exe_len];
    cursor += exe_len;
    let det = &data[cursor..cursor + det_len];
    cursor += det_len;
    let rec = &data[cursor..cursor + rec_len];
    cursor += rec_len;
    let dict = &data[cursor..cursor + dict_len];
    validate_pe(exe, machine)?;
    Ok((exe, det, rec, dict))
}

pub fn install_parts(
    exe: &[u8],
    det: &[u8],
    rec: &[u8],
    dict: &[u8],
    version: &str,
    sha256: &str,
) -> io::Result<()> {
    let mut store = store()
        .lock()
        .map_err(|_| io::Error::other("无法读取 RapidOCR 状态"))?;
    let parent = store.root.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    fs::create_dir_all(&store.root)?;
    let stage = parent.join(format!(".rapidocr-stage-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    let staged_payload = stage.join("payload");
    let staged_models = staged_payload.join("models");
    fs::create_dir_all(&staged_models)?;
    fs::write(staged_payload.join(EXE), exe)?;
    fs::write(staged_models.join("det.onnx"), det)?;
    fs::write(staged_models.join("rec.onnx"), rec)?;
    fs::write(staged_models.join("ppocr_keys_v1.txt"), dict)?;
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

pub fn install_package_bytes(data: &[u8], version: &str) -> io::Result<()> {
    let (exe, det, rec, dict) = split(data)?;
    install_parts(exe, det, rec, dict, version, &sha256_hex(data))
}

async fn fetch_bytes(url: String, limit: usize) -> Result<Vec<u8>, String> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .user_agent(concat!("RustyText/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(180))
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
    install_package_bytes(&bytes, &entry.version).map_err(|err| err.to_string())
}

pub fn installed() -> Option<Installed> {
    store().lock().ok()?.installed.clone()
}

pub fn exe_path() -> Option<PathBuf> {
    let store = store().lock().ok()?;
    store.installed.as_ref().filter(|info| info.enabled)?;
    Some(store.exe())
}

pub fn max_dimension() -> u32 {
    store()
        .lock()
        .ok()
        .map(|store| effective_max_dim(store.max_dimension))
        .unwrap_or(PRODUCT_MAX_IMAGE_DIM)
}

pub fn enable(enabled: bool) -> io::Result<()> {
    if !enabled {
        crate::ocr::cancel_active_and_wait();
        crate::ocr::rapid_worker::stop();
    }
    let result = store()
        .lock()
        .map_err(|_| io::Error::other("无法读取 RapidOCR 状态"))?
        .set_enabled(enabled);
    crate::ocr::refresh_shortcut_registration();
    result
}

pub fn uninstall() -> io::Result<()> {
    crate::ocr::cancel_active_and_wait();
    crate::ocr::rapid_worker::stop();
    let result = store()
        .lock()
        .map_err(|_| io::Error::other("无法读取 RapidOCR 状态"))?
        .uninstall();
    crate::ocr::refresh_shortcut_registration();
    result
}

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
    }
    let raw: RawProbe =
        serde_json::from_slice(&output.stdout).map_err(|_| OcrErrorCode::ProtocolError)?;
    if !raw.ok {
        return Err(OcrErrorCode::OcrFailed);
    }
    let info = ProbeInfo {
        version: raw.version.unwrap_or_default(),
        max_dimension: raw.max_dimension.unwrap_or(PRODUCT_MAX_IMAGE_DIM),
        languages: raw.languages.unwrap_or_default(),
    };
    if let Ok(mut store) = store().lock() {
        store.write_probe(info.clone());
    }
    Ok(info)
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
        let det = vec![1u8; 40 * 1024];
        let rec = vec![2u8; 40 * 1024];
        let dict = "blank\n字\n".as_bytes().to_vec();
        let mut data = MAGIC.to_vec();
        data.extend_from_slice(&FORMAT.to_le_bytes());
        data.extend_from_slice(&PROTOCOL.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        for len in [exe.len(), det.len(), rec.len(), dict.len()] {
            data.extend_from_slice(&(len as u32).to_le_bytes());
        }
        data.extend_from_slice(&exe);
        data.extend_from_slice(&det);
        data.extend_from_slice(&rec);
        data.extend_from_slice(&dict);
        data
    }

    #[test]
    fn validates_header_parts_and_pe() {
        let ok = bundle();
        let (exe, det, rec, dict) = split(&ok).unwrap();
        assert_eq!(exe.len(), MIN_EXE);
        assert_eq!(det.len(), 40 * 1024);
        assert_eq!(rec.len(), 40 * 1024);
        assert_eq!(dict, "blank\n字\n".as_bytes());
        assert!(split(&ok[..ok.len() - 1]).is_err());
        let mut bad_magic = ok.clone();
        bad_magic[0] = b'X';
        assert!(split(&bad_magic).is_err());
        let mut bad_protocol = ok.clone();
        bad_protocol[10..12].copy_from_slice(&2u16.to_le_bytes());
        assert!(split(&bad_protocol).is_err());
    }

    #[test]
    fn catalog_accepts_only_verified_rapidocr_packages() {
        let sha = "ab".repeat(32);
        let catalog = serde_json::json!({
            "schemaVersion": 1,
            "extensions": [
                {"id":"ocr","name":"截图取字","description":"x","version":"1.0.0",
                 "packages":{"x64":{"file":"rustytext-ocr-1.0.0-windows-x64.rtxext","sha256":sha}}},
                {"id":"rapidocr","name":"RapidOCR","description":"x","version":"1.0.0",
                 "packages":{"x64":{"file":"rustytext-rapidocr-1.0.0-windows-x64.rtxext","sha256":sha}}},
                {"id":"rapidocr","name":"RapidOCR","description":"x","version":"1.2.0",
                 "packages":{"x64":{"file":"../evil.rtxext","sha256":sha}}},
                {"id":"rapidocr","name":"RapidOCR","description":"x","version":"2.0.0",
                 "packages":{"x64":{"file":"rustytext-rapidocr-2.0.0-windows-x64.rtxext","sha256":sha}}}
            ]
        });
        let bytes = serde_json::to_vec(&catalog).unwrap();
        let entries = parse_catalog(&bytes, "x64").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].version, "1.0.0");
        assert!(parse_catalog(&bytes, "arm64").unwrap().is_empty());
    }
}
