//! Versioned editor-jump bundle: fixed payload names, no archive extraction.
use super::{modify, EXE, PATTERN};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

const CATALOG_BASE: &str =
    "https://raw.githubusercontent.com/121forget/RustyText/refs/heads/main/extensions";
const MAX_CATALOG: usize = 128 * 1024;

#[derive(Clone, Debug, Deserialize)]
pub struct CatalogEntry {
    id: String,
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

fn parse_catalog(bytes: &[u8], architecture: &str) -> Result<Vec<CatalogEntry>, String> {
    let catalog: Catalog = serde_json::from_slice(bytes).map_err(|err| err.to_string())?;
    if catalog.schema_version != 1 {
        return Err("不支持此扩展索引格式。".into());
    }
    let mut entries = std::collections::BTreeMap::new();
    for value in catalog.extensions {
        let Ok(entry) = serde_json::from_value::<CatalogEntry>(value) else {
            continue;
        };
        let Ok(version) = semver::Version::parse(&entry.version) else {
            continue;
        };
        // The host currently implements only the editor-jump v1 extension protocol.
        if entry.id != "editor-jump"
            || version.major != 1
            || !version.pre.is_empty()
            || entry.name.trim().is_empty()
            || entry.name.chars().count() > 80
            || entry.description.chars().count() > 800
        {
            continue;
        }
        let Some(package) = entry.packages.get(architecture) else {
            continue;
        };
        if package.file != format!("rustytext-editor-jump-{version}-windows-{architecture}.rtxext")
            || package.sha256.len() != 64
            || !package.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            continue;
        }
        let existing = entries
            .entry(entry.id.clone())
            .or_insert_with(|| (version.clone(), entry.clone()));
        if version > existing.0 {
            *existing = (version, entry);
        }
    }
    Ok(entries.into_values().map(|(_, entry)| entry).collect())
}

pub async fn read_catalog() -> Result<(Vec<CatalogEntry>, Option<String>), String> {
    let (architecture, _) = PLATFORM.ok_or("当前 Windows 架构没有受支持的扩展包")?;
    let cache = crate::app_data_dir()
        .join("extensions")
        .join("rustytext-main-index-v1.json");
    let fetched =
        match fetch_bytes(format!("{CATALOG_BASE}/extensions-index.json"), MAX_CATALOG).await {
            Ok(bytes) => parse_catalog(&bytes, architecture).map(|entries| (bytes, entries)),
            Err(err) => Err(err),
        };
    match fetched {
        Ok((bytes, entries)) => {
            let saved = cache
                .parent()
                .map_or(Ok(()), fs::create_dir_all)
                .and_then(|()| fs::write(&cache, bytes));
            let warning = saved
                .err()
                .map(|err| format!("列表已读取，但无法保存缓存：{err}"));
            Ok((entries, warning))
        }
        Err(err) => {
            let cached = read_bounded(&cache, MAX_CATALOG)
                .ok()
                .and_then(|bytes| parse_catalog(&bytes, architecture).ok());
            cached
                .map(|entries| {
                    (
                        entries,
                        Some(format!("读取失败，正在显示上次的列表：{err}")),
                    )
                })
                .ok_or(err)
        }
    }
}

pub const VERSION: &str = "1.0.0";
pub const DOWNLOAD_PAGE: &str = "https://github.com/121forget/RustyText/tree/main/extensions";
const MAGIC: &[u8; 8] = b"RTXJUMP1";
pub(super) const MAX_EXE: usize = 24 * 1024 * 1024;
pub(super) const MAX_PATTERN: usize = 16 * 1024;
const HEADER: usize = 16;
const MAX_PACKAGE: usize = HEADER + MAX_EXE + MAX_PATTERN;

#[cfg(target_arch = "x86_64")]
const PLATFORM: Option<(&str, u16)> = Some(("x64", 0x8664));
#[cfg(target_arch = "aarch64")]
const PLATFORM: Option<(&str, u16)> = Some(("arm64", 0xaa64));
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const PLATFORM: Option<(&str, u16)> = None;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) fn read_bounded(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let mut data = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(invalid("扩展文件超过大小限制"));
    }
    Ok(data)
}

fn split(data: &[u8], machine: u16) -> io::Result<(&[u8], &[u8])> {
    if data.len() < HEADER || &data[..8] != MAGIC {
        return Err(invalid(
            "请选择有效的 RustyText 编辑器跳转扩展包（.rtxext）",
        ));
    }
    let exe_len = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
    let pattern_len = u32::from_le_bytes(data[12..16].try_into().unwrap()) as usize;
    if !(64..=MAX_EXE).contains(&exe_len)
        || !(1..=MAX_PATTERN).contains(&pattern_len)
        || data.len() != HEADER + exe_len + pattern_len
    {
        return Err(invalid("扩展包不完整或大小不正确"));
    }
    let (exe, pattern) = data[HEADER..].split_at(exe_len);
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
    Ok((exe, pattern))
}

fn install_bytes(data: &[u8]) -> io::Result<()> {
    let (_, machine) = PLATFORM.ok_or_else(|| invalid("当前 Windows 架构没有受支持的扩展包"))?;
    let (exe, pattern) = split(data, machine)?;
    modify(|store| store.write_payload(exe, pattern, true, false))
}

pub fn install_file(path: &Path) -> io::Result<()> {
    // The local picker also accepts untrusted, declarative packages. A magic
    // header cannot authenticate a binary; only the published local build is
    // allowed here. The online path uses the trusted repository index instead.
    const PUBLISHED_X64_SHA256: &str =
        "94846fa34b8546a69c24cbe7a57f113d51940bd128f14d575c28c2549947842f";
    let bytes = read_bounded(path, MAX_PACKAGE)?;
    if !PLATFORM.is_some_and(|(arch, _)| arch == "x64")
        || sha256_hex(&bytes) != PUBLISHED_X64_SHA256
    {
        return Err(invalid(
            "本地安装仅接受已验证的官方编辑器跳转扩展包；请从「可安装」重新下载。",
        ));
    }
    install_bytes(&bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub async fn download_and_install(entry: CatalogEntry) -> Result<(), String> {
    let (architecture, _) = PLATFORM.ok_or("当前 Windows 架构没有受支持的扩展包")?;
    let package = entry
        .packages
        .get(architecture)
        .ok_or("当前架构没有扩展包")?;
    let bytes = fetch_bytes(format!("{CATALOG_BASE}/{}", package.file), MAX_PACKAGE).await?;
    if !sha256_hex(&bytes).eq_ignore_ascii_case(&package.sha256) {
        return Err("扩展包校验失败，请重新读取列表后重试。".into());
    }
    install_bytes(&bytes).map_err(|err| err.to_string())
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

pub(super) struct Stage(Option<PathBuf>);

impl Stage {
    pub(super) fn new(parent: &Path) -> io::Result<Self> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static SERIAL: AtomicU32 = AtomicU32::new(0);
        for _ in 0..32 {
            let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(
                ".editor-jump-stage-{}-{serial}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(Some(path))),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
                Err(err) => return Err(err),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    pub(super) fn path(&self) -> &Path {
        self.0.as_deref().expect("active staging directory")
    }

    pub(super) fn commit(&mut self, dest: &Path) -> io::Result<()> {
        fs::rename(self.path(), dest)?;
        self.0 = None;
        Ok(())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Some(root) = self.0.take() {
            let nested = root.join("payload");
            for dir in [&nested, &root] {
                for name in [EXE, PATTERN, "disabled"] {
                    let _ = fs::remove_file(dir.join(name));
                }
                let _ = fs::remove_dir(dir);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_keeps_latest_compatible_package_for_each_known_extension() {
        let entry = |id: &str, version: &str, architecture: &str, file: String| {
            serde_json::json!({
                "id": id,
                "name": "跳到编辑器",
                "description": "文件位置跳转",
                "version": version,
                "packages": { (architecture): { "file": file, "sha256": "ab".repeat(32) } }
            })
        };
        let bundle = |version: &str, architecture: &str| {
            format!("rustytext-editor-jump-{version}-windows-{architecture}.rtxext")
        };
        let catalog = serde_json::json!({
            "schemaVersion": 1,
            "extensions": [
                null,
                entry("editor-jump", "1.0.0", "x64", bundle("1.0.0", "x64")),
                entry("editor-jump", "1.2.0", "x64", bundle("1.2.0", "x64")),
                entry("editor-jump", "1.1.0", "x64", bundle("1.1.0", "x64")),
                entry("editor-jump", "1.3.0", "arm64", bundle("1.3.0", "arm64")),
                entry("editor-jump", "1.4.0", "x64", "../bundle.rtxext".into()),
                entry("editor-jump", "2.0.0", "x64", bundle("2.0.0", "x64")),
                entry("other", "1.9.0", "x64", bundle("1.9.0", "x64"))
            ]
        });
        let bytes = serde_json::to_vec(&catalog).unwrap();
        let x64 = parse_catalog(&bytes, "x64").unwrap();
        assert_eq!(x64.len(), 1);
        assert_eq!(x64[0].version, "1.2.0");
        let arm64 = parse_catalog(&bytes, "arm64").unwrap();
        assert_eq!(arm64.len(), 1);
        assert_eq!(arm64[0].version, "1.3.0");
        assert!(parse_catalog(br#"{"schemaVersion":2,"extensions":[]}"#, "x64").is_err());
    }

    #[test]
    fn validates_package_length_format_and_architecture() {
        let mut exe = [0; 88];
        exe[..2].copy_from_slice(b"MZ");
        exe[60] = 64;
        exe[64..68].copy_from_slice(b"PE\0\0");
        exe[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        exe[86] = 2;
        let mut bundle = MAGIC.to_vec();
        bundle.extend_from_slice(&(exe.len() as u32).to_le_bytes());
        bundle.extend_from_slice(&1u32.to_le_bytes());
        bundle.extend_from_slice(&exe);
        bundle.push(b'a');
        assert_eq!(
            split(&bundle, 0x8664).unwrap(),
            (exe.as_slice(), b"a".as_slice())
        );
        assert!(split(&bundle, 0xaa64).is_err());
        assert!(split(&bundle[..bundle.len() - 1], 0x8664).is_err());
        bundle[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(split(&bundle, 0x8664).is_err());
    }
}
