use std::time::Duration;

use reqwest::StatusCode;
use semver::Version;
use serde::Deserialize;

pub(super) const REPOSITORY_URL: &str = "https://github.com/121forget/RustyText";
/// 动作库网站地址（关于页跳转链接），留空时关于页按钮禁用。
pub(super) const WEBSITE_URL: &str = "https://rustytext.pages.dev/";
pub(super) const RELEASES_URL: &str = "https://github.com/121forget/RustyText/releases/latest";
const RELEASE_API: &str = "https://api.github.com/repos/121forget/RustyText/releases/latest";

pub(super) enum UpdateCheck {
    Idle,
    Checking,
    Finished(Result<Option<Version>, String>),
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

pub(super) fn check_latest_release(current: &str) -> Result<Option<Version>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "无法启动更新检查。".to_string())?;

    runtime.block_on(async {
        let client = reqwest::Client::builder()
            .user_agent(concat!("RustyText/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "无法初始化更新检查。".to_string())?;
        let response = client
            .get(RELEASE_API)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .send()
            .await
            .map_err(|err| {
                if err.is_timeout() {
                    "更新检查超时，请重试。"
                } else {
                    "无法连接 GitHub，请检查网络后重试。"
                }
                .to_string()
            })?;

        match response.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND => {
                return Err(
                    "暂时无法读取 GitHub 发布信息。仓库可能为私有，或尚未发布正式版。".into(),
                );
            }
            StatusCode::TOO_MANY_REQUESTS => {
                return Err("GitHub 请求过于频繁，请稍后重试。".into());
            }
            StatusCode::FORBIDDEN
                if response
                    .headers()
                    .get("x-ratelimit-remaining")
                    .is_some_and(|value| value == "0") =>
            {
                return Err("GitHub 请求过于频繁，请稍后重试。".into());
            }
            status => {
                return Err(format!(
                    "无法读取 GitHub 发布信息（HTTP {}）。",
                    status.as_u16()
                ))
            }
        }

        let release: Release = response.json().await.map_err(|err| {
            if err.is_timeout() {
                "更新检查超时，请重试。"
            } else {
                "GitHub 发布信息格式无效。"
            }
            .to_string()
        })?;
        newer_version(current, &release.tag_name)
    })
}

fn newer_version(current: &str, tag: &str) -> Result<Option<Version>, String> {
    let current = Version::parse(current).map_err(|_| "当前版本号格式无效。".to_string())?;
    let latest = Version::parse(tag.strip_prefix('v').unwrap_or(tag))
        .map_err(|_| "GitHub 发布标签不是有效的版本号。".to_string())?;
    Ok((latest.pre.is_empty() && latest.cmp_precedence(&current).is_gt()).then_some(latest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_release_tags_by_semver_precedence() {
        assert!(newer_version("0.9.0", "v0.10.0").unwrap().is_some());
        assert!(newer_version("1.0.0-rc.1", "1.0.0").unwrap().is_some());
        assert!(newer_version("1.0.0", "v1.0.0+build.4").unwrap().is_none());
        assert!(newer_version("1.0.0", "v0.9.0").unwrap().is_none());
        assert!(newer_version("1.0.0", "v2.0.0-beta.1").unwrap().is_none());
        assert!(newer_version("1.0.0", "nightly").is_err());
    }
}
