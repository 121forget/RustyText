//! `rustytext://` deep-link parsing, cross-process forwarding payload and
//! action-package download for browser "install in app" links.
//!
//! Downloading never applies a package on its own: the fetched JSON is only
//! handed to the settings import preview, where the user must confirm.

use std::time::Duration;

use reqwest::StatusCode;

const SCHEME_PREFIX: &str = "rustytext://";
const MAX_URL_LEN: usize = 2048;
const MAX_PACKAGE_BYTES: usize = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepLink {
    OpenSettings,
    Install { url: String },
}

impl DeepLink {
    pub fn to_uri(&self) -> String {
        match self {
            DeepLink::OpenSettings => "rustytext://open".to_string(),
            DeepLink::Install { url } => {
                format!("{SCHEME_PREFIX}install?url={}", percent_encode(url))
            }
        }
    }
}

pub fn from_args(args: &[String]) -> Option<Result<DeepLink, String>> {
    args.iter()
        .find(|arg| is_deep_link_arg(arg))
        .map(|arg| parse_url(arg))
}

pub fn is_deep_link_arg(arg: &str) -> bool {
    arg.get(..SCHEME_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(SCHEME_PREFIX))
}

pub fn parse_url(raw: &str) -> Result<DeepLink, String> {
    if !is_deep_link_arg(raw) {
        return Err("不是 rustytext:// 链接".into());
    }
    let rest = &raw[SCHEME_PREFIX.len()..];
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let action = path.trim_end_matches('/').to_ascii_lowercase();
    match action.as_str() {
        "" | "open" => Ok(DeepLink::OpenSettings),
        "install" => {
            let encoded = query
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .find(|(key, _)| *key == "url")
                .map(|(_, value)| value)
                .ok_or_else(|| "rustytext://install 缺少 url 参数".to_string())?;
            let url = percent_decode(encoded)?;
            validate_download_url(&url)?;
            Ok(DeepLink::Install { url })
        }
        other => Err(format!("不支持的 rustytext:// 操作：{other}")),
    }
}

pub fn validate_download_url(url: &str) -> Result<(), String> {
    if url.len() > MAX_URL_LEN {
        return Err("下载链接过长".into());
    }
    let parsed =
        reqwest::Url::parse(url).map_err(|_| "下载链接不是有效的 URL".to_string())?;
    let host = parsed.host_str().unwrap_or("");
    let loopback = host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost");
    match parsed.scheme() {
        "https" => {}
        "http" if loopback => {}
        _ => return Err("动作包下载链接必须使用 HTTPS（本机回环地址可用 HTTP）".into()),
    }
    if host.is_empty() || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("下载链接包含不允许的主机或账号信息".into());
    }
    Ok(())
}

pub fn fetch_package_text(url_str: &str) -> Result<String, String> {
    validate_download_url(url_str)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "无法启动下载运行时".to_string())?;
    runtime.block_on(fetch_text(url_str))
}

async fn fetch_text(url_str: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("RustyText/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 3
                || validate_download_url(attempt.url().as_str()).is_err()
            {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(|_| "无法初始化下载客户端".to_string())?;

    let mut response = client
        .get(url_str)
        .header(reqwest::header::ACCEPT, "application/json,*/*")
        .send()
        .await
        .map_err(|err| {
            if err.is_timeout() {
                "下载超时，请检查网络后重试".to_string()
            } else {
                format!("无法连接下载地址：{err}")
            }
        })?;

    if response.status() != StatusCode::OK {
        return Err(format!("下载失败：HTTP {}", response.status().as_u16()));
    }
    if response
        .content_length()
        .is_some_and(|len| len > MAX_PACKAGE_BYTES as u64)
    {
        return Err("动作包体积超过 512 KB 上限".into());
    }

    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| format!("读取下载内容失败：{err}"))?
    {
        if bytes.len() + chunk.len() > MAX_PACKAGE_BYTES {
            return Err("动作包体积超过 512 KB 上限".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| "动作包不是有效的 UTF-8 JSON".to_string())
}

fn percent_decode(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("链接参数转义不完整".into());
            }
            let hi = hex_val(bytes[i + 1]).ok_or_else(|| "链接参数含无效转义".to_string())?;
            let lo = hex_val(bytes[i + 2]).ok_or_else(|| "链接参数含无效转义".to_string())?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "链接参数不是有效的 UTF-8".into())
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{byte:02X}"));
            }
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_and_empty_paths_open_settings() {
        for raw in ["rustytext://", "rustytext://open", "rustytext://open/", "RUSTYTEXT://OPEN"] {
            assert_eq!(parse_url(raw), Ok(DeepLink::OpenSettings), "{raw}");
        }
    }

    #[test]
    fn install_url_roundtrips_encoded_package_url() {
        let pkg = "http://127.0.0.1:4173/packages/url-codec.json?from=a+b&lang=%E4%B8%AD";
        let deep = DeepLink::Install { url: pkg.to_string() };
        let uri = deep.to_uri();
        assert!(uri.starts_with("rustytext://install?url="));
        assert_eq!(parse_url(&uri), Ok(deep));
        let expected = parse_url(&uri);
        assert_eq!(from_args(&["--ignored".into(), uri]), Some(expected));
    }

    #[test]
    fn rejects_non_https_and_malformed_links() {
        assert!(parse_url("https://example.com/pkg.json").is_err());
        assert!(parse_url("rustytext://install").is_err());
        assert!(parse_url("rustytext://install?url=not-a-url").is_err());
        assert!(parse_url("rustytext://install?url=http%3A%2F%2Fevil.example%2Fa.json").is_err());
        assert!(parse_url("rustytext://install?url=file%3A%2F%2FC%3A%2FWindows%2Fnotepad.exe").is_err());
        assert!(parse_url("rustytext://unknown").is_err());
        assert_eq!(parse_url("not-a-link"), Err("不是 rustytext:// 链接".into()));
    }

    #[test]
    fn allows_localhost_http_for_local_testing() {
        let deep = parse_url("rustytext://install?url=http%3A%2F%2Flocalhost%3A4173%2Fa.json");
        assert!(matches!(deep, Ok(DeepLink::Install { .. })));
    }
}
