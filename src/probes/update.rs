use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const REPOSITORY_SLUG: &str = "Alpaca233114514/Wiesler";
pub const RELEASES_PAGE_URL: &str = "https://github.com/Alpaca233114514/Wiesler/releases";
const RELEASES_LATEST_API: &str =
    "https://api.github.com/repos/Alpaca233114514/Wiesler/releases/latest";
const RELEASES_LIST_API: &str =
    "https://api.github.com/repos/Alpaca233114514/Wiesler/releases?per_page=10";
const REPO_URL_PREFIX: &str = "https://github.com/Alpaca233114514/Wiesler/";
const GITHUB_API_VERSION: &str = "2022-11-28";
const MAX_RESPONSE_BYTES: usize = 262_144;
const MAX_NOTES_CHARS: usize = 1200;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    UpdateAvailable,
    UpToDate,
    AheadOfLatest,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub size: u64,
    pub download_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub latest_tag: String,
    pub status: UpdateStatus,
    pub prerelease: bool,
    pub release_name: Option<String>,
    pub release_url: String,
    pub published_at: Option<String>,
    pub notes: Option<String>,
    pub assets: Vec<ReleaseAsset>,
    pub checked_at: u64,
    pub via_proxy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Vec<PreReleaseId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreReleaseId {
    Numeric(u64),
    AlphaNumeric(String),
}

impl Ord for PreReleaseId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNumeric(_)) => Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreReleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(
                || match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                    // SemVer 2.0.0：同主次修订号下，正式版高于预发布版。 / Stable outranks pre-release.
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => self.prerelease.cmp(&other.prerelease),
                },
            )
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl SemVer {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let stripped = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        let without_build = stripped.split('+').next().unwrap_or("");
        let (core, pre_part) = match without_build.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (without_build, None),
        };
        let mut nums = core.split('.');
        let major = parse_numeric_part(nums.next())?;
        let minor = parse_numeric_part(nums.next())?;
        let patch = parse_numeric_part(nums.next())?;
        if nums.next().is_some() {
            return Err(format!("版本号格式无效：{raw}"));
        }
        let mut prerelease = Vec::new();
        if let Some(pre) = pre_part {
            if pre.is_empty() {
                return Err(format!("版本号预发布段为空：{raw}"));
            }
            for seg in pre.split('.') {
                if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                    return Err(format!("版本号预发布标识无效：{raw}"));
                }
                if seg.bytes().all(|b| b.is_ascii_digit()) {
                    let value = seg
                        .parse::<u64>()
                        .map_err(|_| format!("版本号预发布数字溢出：{raw}"))?;
                    prerelease.push(PreReleaseId::Numeric(value));
                } else {
                    prerelease.push(PreReleaseId::AlphaNumeric(seg.to_string()));
                }
            }
        }
        Ok(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }

    pub fn canonical(&self) -> String {
        let base = format!("{}.{}.{}", self.major, self.minor, self.patch);
        if self.prerelease.is_empty() {
            base
        } else {
            let pre = self
                .prerelease
                .iter()
                .map(|part| match part {
                    PreReleaseId::Numeric(n) => n.to_string(),
                    PreReleaseId::AlphaNumeric(s) => s.clone(),
                })
                .collect::<Vec<_>>()
                .join(".");
            format!("{base}-{pre}")
        }
    }
}

fn parse_numeric_part(part: Option<&str>) -> Result<u64, String> {
    let text = part.ok_or_else(|| "版本号缺少主次修订段".to_string())?;
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("版本号数字段无效：{text}"));
    }
    text.parse::<u64>()
        .map_err(|_| format!("版本号数字段溢出：{text}"))
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// 仅允许打开本仓库的 HTTPS Release/下载链接，防止异常响应诱导跳转或命令注入。
/// Restrict outbound URLs to HTTPS links under this repository to prevent open-redirect or injection.
pub fn validate_release_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
    {
        return Err("发布页链接包含非法字符".into());
    }
    if trimmed == RELEASES_PAGE_URL || trimmed.starts_with(REPO_URL_PREFIX) {
        Ok(trimmed.to_string())
    } else {
        Err("仅允许访问 Wiesler 官方 GitHub 发布页".into())
    }
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    browser_download_url: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

fn clean_text(raw: Option<String>, max_chars: usize) -> Option<String> {
    let text = raw?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (count, ch) in trimmed.chars().enumerate() {
        if count >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    Some(out)
}

fn build_result(
    release: GithubRelease,
    current_raw: &str,
    checked_at: u64,
    via_proxy: bool,
) -> Result<UpdateCheckResult, String> {
    if release.draft {
        return Err("远端发布为草稿状态，已忽略".into());
    }
    let current = SemVer::parse(current_raw)?;
    let latest = SemVer::parse(&release.tag_name)?;
    let status = match latest.cmp(&current) {
        Ordering::Greater => UpdateStatus::UpdateAvailable,
        Ordering::Equal => UpdateStatus::UpToDate,
        Ordering::Less => UpdateStatus::AheadOfLatest,
    };
    let release_url =
        validate_release_url(&release.html_url).unwrap_or_else(|_| RELEASES_PAGE_URL.to_string());
    let assets = release
        .assets
        .into_iter()
        .filter_map(|asset| {
            let download_url = validate_release_url(&asset.browser_download_url).ok()?;
            let name = asset.name.trim().to_string();
            if name.is_empty() {
                return None;
            }
            Some(ReleaseAsset {
                name,
                size: asset.size,
                download_url,
            })
        })
        .collect();
    Ok(UpdateCheckResult {
        current_version: current.canonical(),
        latest_version: latest.canonical(),
        latest_tag: release.tag_name.trim().to_string(),
        status,
        prerelease: release.prerelease,
        release_name: clean_text(release.name, 160),
        release_url,
        published_at: clean_text(release.published_at, 64),
        notes: clean_text(release.body, MAX_NOTES_CHARS),
        assets,
        checked_at,
        via_proxy,
    })
}

pub fn parse_latest_release_json(
    bytes: &[u8],
    current_raw: &str,
    checked_at: u64,
    via_proxy: bool,
) -> Result<UpdateCheckResult, String> {
    let release: GithubRelease =
        serde_json::from_slice(bytes).map_err(|_| "GitHub 发布元数据解析失败".to_string())?;
    build_result(release, current_raw, checked_at, via_proxy)
}

pub fn parse_release_list_json(
    bytes: &[u8],
    current_raw: &str,
    include_prerelease: bool,
    checked_at: u64,
    via_proxy: bool,
) -> Result<UpdateCheckResult, String> {
    let releases: Vec<GithubRelease> =
        serde_json::from_slice(bytes).map_err(|_| "GitHub 发布列表解析失败".to_string())?;
    // 优先匹配指定通道；若全仓库尚无正式版，则退回展示最新非草稿预发布并保留 prerelease 标记。
    // Prefer the requested channel; if no stable release exists yet, surface latest non-draft pre-release explicitly.
    let candidate = releases
        .into_iter()
        .filter(|r| !r.draft)
        .filter(|r| include_prerelease || !r.prerelease)
        .max_by(
            |a, b| match (SemVer::parse(&a.tag_name), SemVer::parse(&b.tag_name)) {
                (Ok(va), Ok(vb)) => va.cmp(&vb),
                (Ok(_), Err(_)) => Ordering::Greater,
                (Err(_), Ok(_)) => Ordering::Less,
                (Err(_), Err(_)) => Ordering::Equal,
            },
        );
    let release = candidate.ok_or_else(|| "尚未发现已发布的版本".to_string())?;
    build_result(release, current_raw, checked_at, via_proxy)
}

fn curl_arguments(proxy: Option<&str>, url: &str) -> Vec<String> {
    let user_agent = format!("Wiesler/{}", current_version());
    [
        "-q",
        "--silent",
        "--show-error",
        "--connect-timeout",
        "6",
        "--max-time",
        "12",
        "--max-filesize",
        &MAX_RESPONSE_BYTES.to_string(),
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--proxy",
        proxy.unwrap_or(""),
        "--noproxy",
        if proxy.is_some() { "" } else { "*" },
        "-H",
        "Accept: application/vnd.github+json",
        "-H",
        &format!("X-GitHub-Api-Version: {GITHUB_API_VERSION}"),
        "-H",
        &format!("User-Agent: {user_agent}"),
        "-w",
        "\n%{http_code}",
        url,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn split_body_and_status(output: &[u8]) -> Result<(&[u8], u16), String> {
    let split_at = output
        .iter()
        .rposition(|&b| b == b'\n')
        .ok_or_else(|| "更新服务响应格式无效".to_string())?;
    let body = &output[..split_at];
    if body.len() > MAX_RESPONSE_BYTES {
        return Err("更新服务响应体超出安全上限".into());
    }
    let code_str = std::str::from_utf8(&output[split_at + 1..])
        .map_err(|_| "更新服务状态码无效".to_string())?
        .trim();
    let code = code_str
        .parse::<u16>()
        .map_err(|_| "更新服务状态码无效".to_string())?;
    Ok((body, code))
}

fn fetch_json(proxy: Option<&str>, url: &str) -> Result<(Vec<u8>, u16), String> {
    let mut command = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    // 禁用隐式 curlrc/环境代理并强制 HTTPS 与证书校验。 / Isolate proxy and enforce HTTPS + TLS validation.
    let output = command
        .args(curl_arguments(proxy, url))
        .output()
        .map_err(|_| "无法启动系统 curl".to_string())?;
    if !output.status.success() {
        return Err(match output.status.code() {
            Some(28) => "检查更新超时，请确认可访问 GitHub 或连接本地代理".into(),
            Some(35 | 60) => "检查更新 TLS 证书校验失败".into(),
            Some(6) => "GitHub 域名解析失败".into(),
            Some(7) => "无法连接到 GitHub 更新接口".into(),
            Some(63) => "更新服务响应体超出安全上限".into(),
            Some(code) => format!("检查更新网络请求失败（curl {code}）"),
            None => "检查更新被中断".into(),
        });
    }
    let (body, code) = split_body_and_status(&output.stdout)?;
    Ok((body.to_vec(), code))
}

fn check_via(proxy: Option<&str>, include_prerelease: bool) -> Result<UpdateCheckResult, String> {
    let checked_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let via_proxy = proxy.is_some();

    if include_prerelease {
        let (body, code) = fetch_json(proxy, RELEASES_LIST_API)?;
        return match code {
            200 => parse_release_list_json(&body, current_version(), true, checked_at, via_proxy),
            403 | 429 => Err("GitHub API 触发频率限制，请稍后再试".into()),
            404 => Err("仓库尚未发布任何版本".into()),
            _ => Err(format!("GitHub 更新接口返回 HTTP {code}")),
        };
    }

    let (body, code) = fetch_json(proxy, RELEASES_LATEST_API)?;
    match code {
        200 => parse_latest_release_json(&body, current_version(), checked_at, via_proxy),
        404 => {
            // 仓库仅有预发布版本时 /releases/latest 返回 404，自动检查发布列表并诚实标注预发布。
            // Fall back to release list when no stable release exists yet, keeping prerelease=true explicit.
            let (list_body, list_code) = fetch_json(proxy, RELEASES_LIST_API)?;
            match list_code {
                200 => parse_release_list_json(
                    &list_body,
                    current_version(),
                    true,
                    checked_at,
                    via_proxy,
                ),
                403 | 429 => Err("GitHub API 触发频率限制，请稍后再试".into()),
                404 => Err("仓库尚未发布任何版本".into()),
                _ => Err(format!("GitHub 更新接口返回 HTTP {list_code}")),
            }
        }
        403 | 429 => Err("GitHub API 触发频率限制，请稍后再试".into()),
        _ => Err(format!("GitHub 更新接口返回 HTTP {code}")),
    }
}

/// 检查 GitHub Releases 最新版本。若提供本机代理，默认先按系统直连，失败时自动回退经代理探测。
/// Check GitHub Releases; tries system route first and falls back to the local proxy when provided.
pub fn check(proxy: Option<&str>, include_prerelease: bool) -> Result<UpdateCheckResult, String> {
    if let Some(proxy_url) = proxy {
        crate::config::ControllerConfig::new(proxy_url, None, Duration::from_secs(1))
            .map_err(|_| "更新检查仅支持本机回环 HTTP 代理".to_string())?;
    }
    match check_via(None, include_prerelease) {
        Ok(result) => Ok(result),
        Err(direct_err) => {
            if let Some(proxy_url) = proxy {
                check_via(Some(proxy_url), include_prerelease).map_err(|proxy_err| {
                    format!("直连失败（{direct_err}），代理亦失败（{proxy_err}）")
                })
            } else {
                Err(direct_err)
            }
        }
    }
}

/// 仅经指定显式代理（或仅直连）检查更新，供 CLI 显式 `--proxy` 场景使用。
/// Check updates strictly via the specified route (direct if None, proxy if Some).
pub fn check_strict(
    proxy: Option<&str>,
    include_prerelease: bool,
) -> Result<UpdateCheckResult, String> {
    if let Some(proxy_url) = proxy {
        crate::config::ControllerConfig::new(proxy_url, None, Duration::from_secs(1))
            .map_err(|_| "更新检查仅支持本机回环 HTTP 代理".to_string())?;
    }
    check_via(proxy, include_prerelease)
}

/// 使用系统默认浏览器打开经白名单校验的官方发布页，避免通过 shell 拼接命令。
/// Open a validated repository release URL in the system default browser without invoking a shell.
pub fn open_release_url(url: &str) -> Result<(), String> {
    let safe_url = validate_release_url(url)?;
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        let operation: Vec<u16> = "open\0".encode_utf16().collect();
        let target: Vec<u16> = safe_url.encode_utf16().chain(Some(0)).collect();
        // ShellExecuteW 返回值 > 32 表示成功拉起默认关联应用。 / Return value > 32 signals success.
        let code = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            ) as isize
        };
        if code <= 32 {
            return Err("无法调用系统浏览器打开链接".into());
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let status = Command::new("open")
            .arg(&safe_url)
            .status()
            .map_err(|_| "无法启动系统浏览器".to_string())?;
        if !status.success() {
            return Err("打开链接失败".into());
        }
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let status = Command::new("xdg-open")
            .arg(&safe_url)
            .status()
            .map_err(|_| "无法启动系统浏览器".to_string())?;
        if !status.success() {
            return Err("打开链接失败".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering_follows_semver2_rules() {
        let v = |s| SemVer::parse(s).unwrap();
        assert!(v("v0.2.0") > v("0.1.1"));
        assert!(v("0.1.10") > v("0.1.2"));
        assert!(v("0.2.0") > v("0.2.0-rc.1"));
        assert!(v("0.2.0-rc.10") > v("0.2.0-rc.2"));
        assert!(v("0.2.0-beta.1") > v("0.2.0-alpha.9"));
        assert!(v("0.2.0-alpha.1") > v("0.2.0-alpha"));
        assert_eq!(v("v0.1.1+build.42"), v("0.1.1"));
        assert!(SemVer::parse("not-a-version").is_err());
        assert!(SemVer::parse("1.2").is_err());
        assert!(SemVer::parse("1.2.3.4").is_err());
        assert!(SemVer::parse("1.2.3-").is_err());
    }

    #[test]
    fn parses_latest_release_and_filters_unsafe_urls() {
        let json = br###"{
            "tag_name": "v0.2.0",
            "name": "Wiesler v0.2.0",
            "html_url": "https://github.com/Alpaca233114514/Wiesler/releases/tag/v0.2.0",
            "published_at": "2026-11-28T10:00:00Z",
            "body": "## Changes\n- Basic update check",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "Wiesler-v0.2.0-windows-x64.zip",
                    "size": 123456,
                    "browser_download_url": "https://github.com/Alpaca233114514/Wiesler/releases/download/v0.2.0/Wiesler-v0.2.0-windows-x64.zip"
                },
                {
                    "name": "evil.exe",
                    "size": 100,
                    "browser_download_url": "https://evil.example/payload.exe"
                }
            ]
        }"###;
        let result = parse_latest_release_json(json, "0.1.1", 1000, false).unwrap();
        assert_eq!(result.status, UpdateStatus::UpdateAvailable);
        assert_eq!(result.current_version, "0.1.1");
        assert_eq!(result.latest_version, "0.2.0");
        assert_eq!(result.latest_tag, "v0.2.0");
        assert!(!result.prerelease);
        assert_eq!(result.assets.len(), 1);
        assert_eq!(result.assets[0].name, "Wiesler-v0.2.0-windows-x64.zip");

        let up_to_date = parse_latest_release_json(json, "0.2.0", 1000, false).unwrap();
        assert_eq!(up_to_date.status, UpdateStatus::UpToDate);

        let ahead = parse_latest_release_json(json, "0.3.0", 1000, false).unwrap();
        assert_eq!(ahead.status, UpdateStatus::AheadOfLatest);
    }

    #[test]
    fn release_list_skips_drafts_and_respects_prerelease_flag() {
        let json = br#"[
            {
                "tag_name": "v0.3.0",
                "html_url": "https://github.com/Alpaca233114514/Wiesler/releases/tag/v0.3.0",
                "draft": true,
                "prerelease": false
            },
            {
                "tag_name": "v0.2.0-rc.1",
                "html_url": "https://github.com/Alpaca233114514/Wiesler/releases/tag/v0.2.0-rc.1",
                "draft": false,
                "prerelease": true
            },
            {
                "tag_name": "v0.1.1",
                "html_url": "https://github.com/Alpaca233114514/Wiesler/releases/tag/v0.1.1",
                "draft": false,
                "prerelease": false
            }
        ]"#;
        let stable = parse_release_list_json(json, "0.1.1", false, 1000, false).unwrap();
        assert_eq!(stable.latest_version, "0.1.1");
        assert_eq!(stable.status, UpdateStatus::UpToDate);
        assert!(!stable.prerelease);

        let pre = parse_release_list_json(json, "0.1.1", true, 1000, true).unwrap();
        assert_eq!(pre.latest_version, "0.2.0-rc.1");
        assert_eq!(pre.status, UpdateStatus::UpdateAvailable);
        assert!(pre.prerelease);
        assert!(pre.via_proxy);
    }

    #[test]
    fn curl_arguments_enforce_https_and_reject_remote_proxies() {
        let args = curl_arguments(None, RELEASES_LATEST_API);
        assert!(args.windows(2).any(|w| w == ["--proto", "=https"]));
        assert!(args.windows(2).any(|w| w == ["--proto-redir", "=https"]));
        assert!(args.windows(2).any(|w| w == ["--noproxy", "*"]));
        assert!(
            !args
                .iter()
                .any(|a| a == "-k" || a == "--insecure" || a == "-L" || a == "--location")
        );
        assert!(check(Some("http://example.com:7890"), false).is_err());
    }

    #[test]
    fn release_url_validation_restricts_to_official_repo() {
        assert!(validate_release_url(RELEASES_PAGE_URL).is_ok());
        assert!(
            validate_release_url("https://github.com/Alpaca233114514/Wiesler/releases/tag/v0.2.0")
                .is_ok()
        );
        assert!(validate_release_url("https://example.com/Wiesler").is_err());
        assert!(validate_release_url("javascript:alert(1)").is_err());
        assert!(
            validate_release_url("https://github.com/Alpaca233114514/Wiesler/releases\"&calc")
                .is_err()
        );
    }
}
