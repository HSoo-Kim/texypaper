use crate::{
    contracts::*,
    state::{AppState, atomic_json},
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const MAX_RESPONSE: u64 = 65536;
const MAX_INSTALLER: u64 = 1 << 30;
const SUMMARY_MARKER: &str = "<!-- texypaper-update-summary";
const SUMMARY_ITEMS: usize = 3;
const SUMMARY_CHARS: usize = 120;
/// Automatic checks reuse the cached answer for an hour, so a new release shows up the same day without a Settings visit.
const CHECK_INTERVAL_SECS: u64 = 60 * 60;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub kind: String,
    pub current_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// At most three short bullets per locale (`ko`, `en`), or `notes` taken from the release body.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summaries: Option<BTreeMap<String, Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer: Option<Installer>,
    /// Recomputed for every response: true only for an NSIS installation with a verifiable GitHub installer.
    #[serde(default)]
    pub can_install: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Installer {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}
/// A downloaded installer whose size, GitHub SHA-256 digest, product name and version were checked.
pub struct PreparedUpdate {
    pub version: String,
    pub path: PathBuf,
}
impl UpdateStatus {
    fn new(kind: &str) -> Self {
        Self {
            kind: kind.into(),
            current_version: CURRENT.into(),
            latest_version: None,
            release_url: None,
            notes: None,
            summaries: None,
            installer: None,
            can_install: false,
            checked_at: None,
            error: None,
        }
    }
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn validate_url(input: &str) -> AppResult<reqwest::Url> {
    let url = reqwest::Url::parse(input).map_err(|_| {
        AppError::new(
            "UPDATE_URL_INVALID",
            "Use an HTTPS release feed or GitHub repository URL",
        )
    })?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(AppError::new(
            "UPDATE_URL_INVALID",
            "Update URLs must use HTTPS without credentials, query or fragment",
        ));
    }
    Ok(url)
}
pub fn validate_settings(settings: &Value) -> AppResult<()> {
    if let Some(updates) = settings.get("updates") {
        let value = updates
            .as_object()
            .ok_or_else(|| AppError::new("INVALID_SETTINGS", "updates must be an object"))?;
        if value.get("enabled").is_some_and(|v| !v.is_boolean()) {
            return Err(AppError::new(
                "INVALID_SETTINGS",
                "updates.enabled must be boolean",
            ));
        }
        if let Some(feed) = value.get("feedUrl") {
            let feed = feed
                .as_str()
                .ok_or_else(|| AppError::new("UPDATE_URL_INVALID", "feedUrl must be a string"))?;
            if !feed.trim().is_empty() {
                validate_url(feed.trim())?;
            }
        }
    }
    Ok(())
}
fn configuration(state: &AppState) -> AppResult<(bool, String)> {
    let settings = state
        .settings
        .lock()
        .map_err(|_| AppError::new("STATE_ERROR", "Settings lock poisoned"))?;
    let enabled = settings
        .pointer("/updates/enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let feed = settings
        .pointer("/updates/feedUrl")
        .and_then(Value::as_str)
        .unwrap_or(option_env!("TEXYPAPER_UPDATE_FEED_URL").unwrap_or(""))
        .trim()
        .to_owned();
    Ok((enabled, feed))
}
fn cached(state: &AppState, feed: &str) -> AppResult<Option<UpdateStatus>> {
    match fs::read(state.data_dir.join("updates.json")) {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes)?;
            if value.get("feedUrl").and_then(Value::as_str) != Some(feed) {
                return Ok(None);
            }
            let mut status: UpdateStatus =
                serde_json::from_value(value.get("status").cloned().ok_or_else(|| {
                    AppError::new("UPDATE_CACHE_INVALID", "Missing update status")
                })?)?;
            status.current_version = CURRENT.into();
            if status
                .latest_version
                .as_deref()
                .is_some_and(|v| !is_newer(v, CURRENT))
            {
                status.kind = "current".into();
            }
            Ok(Some(status))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
/// The running executable, when it belongs to a per-user NSIS installation that its installer can replace.
/// Portable copies and development builds have no `uninstall.exe` beside them and only link to the release.
fn install_target() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let directory = executable.parent()?;
    (executable
        .file_name()?
        .eq_ignore_ascii_case("texypaper.exe")
        && directory.join("uninstall.exe").is_file())
    .then_some(executable)
}
fn finish(mut status: UpdateStatus) -> UpdateStatus {
    status.can_install =
        status.kind == "available" && status.installer.is_some() && install_target().is_some();
    status
}
pub fn status(state: &AppState) -> AppResult<UpdateStatus> {
    let (enabled, feed) = configuration(state)?;
    if !enabled {
        return Ok(UpdateStatus::new("disabled"));
    }
    if feed.is_empty() {
        return Ok(UpdateStatus::new("unconfigured"));
    }
    Ok(finish(
        cached(state, &feed)?.unwrap_or_else(|| UpdateStatus::new("idle")),
    ))
}
/// The release endpoint, plus `owner/repository` for GitHub's latest-release API.
fn endpoint(feed: &str) -> AppResult<(reqwest::Url, Option<String>)> {
    let url = validate_url(feed)?;
    if url.host_str() == Some("github.com") {
        let parts: Vec<_> = url.path().trim_matches('/').split('/').collect();
        if parts.len() != 2
            || parts.iter().any(|part| {
                part.is_empty()
                    || !part
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
            })
        {
            return Err(AppError::new(
                "UPDATE_URL_INVALID",
                "Use https://github.com/owner/repository",
            ));
        }
        let repository = format!("{}/{}", parts[0], parts[1]);
        let api = reqwest::Url::parse(&format!(
            "https://api.github.com/repos/{repository}/releases/latest"
        ))
        .map_err(|e| AppError::new("UPDATE_URL_INVALID", e.to_string()))?;
        return Ok((api, Some(repository)));
    }
    let repository = match (
        url.host_str(),
        url.path()
            .trim_matches('/')
            .split('/')
            .collect::<Vec<_>>()
            .as_slice(),
    ) {
        (Some("api.github.com"), ["repos", owner, repository, "releases", "latest"]) => {
            Some(format!("{owner}/{repository}"))
        }
        _ => None,
    };
    Ok((url, repository))
}
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (
        semver::Version::parse(latest.trim_start_matches('v')),
        semver::Version::parse(current),
    ) {
        (Ok(latest), Ok(current)) => latest.pre.is_empty() && latest > current,
        _ => false,
    }
}
fn summary_item(text: &str) -> Option<String> {
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[([^\]]+)\]\([^)]*\)").expect("valid link pattern"));
    let text = LINK.replace_all(text, "$1");
    let text = text
        .replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    if text.is_empty() {
        None
    } else if text.chars().count() > SUMMARY_CHARS {
        let cut: String = text.chars().take(SUMMARY_CHARS - 1).collect();
        Some(format!("{}…", cut.trim_end()))
    } else {
        Some(text)
    }
}
/// Short bullets for the update notice. A release may carry its own per-locale summary in a hidden
/// `<!-- texypaper-update-summary {"ko":[...],"en":[...]} -->` comment; otherwise the first top-level
/// Markdown bullets of the release notes are used. Either way at most three are kept.
fn summaries(body: &str) -> Option<BTreeMap<String, Vec<String>>> {
    if let Some(start) = body.find(SUMMARY_MARKER) {
        let rest = &body[start + SUMMARY_MARKER.len()..];
        if let Some(end) = rest.find("-->")
            && let Ok(marked) =
                serde_json::from_str::<BTreeMap<String, Vec<String>>>(rest[..end].trim())
        {
            let marked: BTreeMap<_, _> = marked
                .into_iter()
                .filter(|(locale, _)| matches!(locale.as_str(), "ko" | "en"))
                .map(|(locale, items)| {
                    let items: Vec<_> = items
                        .iter()
                        .filter_map(|item| summary_item(item))
                        .take(SUMMARY_ITEMS)
                        .collect();
                    (locale, items)
                })
                .filter(|(_, items)| !items.is_empty())
                .collect();
            if !marked.is_empty() {
                return Some(marked);
            }
        }
    }
    let mut notes = Vec::new();
    let mut comment = false;
    for line in body.lines() {
        let trimmed = line.trim_start();
        if comment {
            comment = !line.contains("-->");
            continue;
        }
        if trimmed.starts_with("<!--") {
            comment = !trimmed.contains("-->");
            continue;
        }
        if line.len() != trimmed.len() {
            continue;
        }
        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .and_then(summary_item)
        {
            notes.push(item);
            if notes.len() == SUMMARY_ITEMS {
                break;
            }
        }
    }
    (!notes.is_empty()).then(|| BTreeMap::from([("notes".to_owned(), notes)]))
}
/// The release's Windows installer, accepted only from the same repository with GitHub's SHA-256 digest.
fn installer(release: &Value, repository: &str, version: &str) -> Option<Installer> {
    let name = format!("TexyPaper_{version}_x64-setup.exe");
    let asset = release
        .get("assets")?
        .as_array()?
        .iter()
        .find(|asset| asset.get("name").and_then(Value::as_str) == Some(name.as_str()))?;
    let url = asset.get("browser_download_url")?.as_str()?;
    let prefix = format!("https://github.com/{repository}/releases/download/").to_ascii_lowercase();
    if !url.to_ascii_lowercase().starts_with(&prefix)
        || !url.ends_with(&format!("/{name}"))
        || validate_url(url).is_err()
    {
        return None;
    }
    let sha256 = asset.get("digest")?.as_str()?.strip_prefix("sha256:")?;
    if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let size = asset
        .get("size")?
        .as_u64()
        .filter(|size| (1..=MAX_INSTALLER).contains(size))?;
    Some(Installer {
        name,
        url: url.to_owned(),
        sha256: sha256.to_ascii_lowercase(),
        size,
    })
}
fn decode_release(value: Value, repository: Option<&str>) -> AppResult<UpdateStatus> {
    let github = repository.is_some();
    if github
        && (value.get("draft").and_then(Value::as_bool) == Some(true)
            || value.get("prerelease").and_then(Value::as_bool) == Some(true))
    {
        return Err(AppError::new(
            "UPDATE_RELEASE_INVALID",
            "Only stable published releases are accepted",
        ));
    }
    let version = value
        .get(if github { "tag_name" } else { "version" })
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::new("UPDATE_RELEASE_INVALID", "Release version missing"))?
        .trim_start_matches('v');
    semver::Version::parse(version).map_err(|_| {
        AppError::new(
            "UPDATE_RELEASE_INVALID",
            "Release version is not semantic versioning",
        )
    })?;
    let url = value
        .get(if github { "html_url" } else { "url" })
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::new("UPDATE_RELEASE_INVALID", "Release page URL missing"))?;
    validate_url(url)?;
    let body = value
        .get(if github { "body" } else { "notes" })
        .and_then(Value::as_str);
    Ok(UpdateStatus {
        kind: if is_newer(version, CURRENT) {
            "available"
        } else {
            "current"
        }
        .into(),
        current_version: CURRENT.into(),
        latest_version: Some(version.to_owned()),
        release_url: Some(url.to_owned()),
        notes: body.map(|text| text.chars().take(2000).collect()),
        summaries: body.and_then(summaries),
        installer: repository.and_then(|repository| installer(&value, repository, version)),
        can_install: false,
        checked_at: Some(now()),
        error: None,
    })
}
pub fn check(state: &AppState, force: bool) -> AppResult<UpdateStatus> {
    let _guard = state
        .update_lock
        .try_lock()
        .map_err(|_| AppError::new("UPDATE_BUSY", "An update check is already running"))?;
    let (enabled, feed) = configuration(state)?;
    if !enabled {
        return Ok(UpdateStatus::new("disabled"));
    }
    if feed.is_empty() {
        return Ok(UpdateStatus::new("unconfigured"));
    }
    let previous = cached(state, &feed)?;
    if !force
        && let Some(status) = &previous
        && status
            .checked_at
            .is_some_and(|time| now().saturating_sub(time) < CHECK_INTERVAL_SECS)
    {
        return Ok(finish(status.clone()));
    }
    let attempt = (|| {
        let (url, repository) = endpoint(&feed)?;
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(format!("TexyPaper/{CURRENT}"))
            .build()
            .map_err(|e| AppError::new("UPDATE_NETWORK", e.to_string()))?;
        let response = client
            .get(url)
            .header("Accept", "application/json")
            .send()
            .map_err(|e| AppError::new("UPDATE_NETWORK", e.to_string()))?;
        if !response.status().is_success() {
            return Err(AppError::new(
                "UPDATE_HTTP",
                format!("Release service returned HTTP {}", response.status()),
            ));
        }
        if response.content_length().is_some_and(|n| n > MAX_RESPONSE) {
            return Err(AppError::new(
                "UPDATE_RESPONSE_TOO_LARGE",
                "Release response exceeds 64 KiB",
            ));
        }
        let mut bytes = Vec::new();
        response.take(MAX_RESPONSE + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_RESPONSE {
            return Err(AppError::new(
                "UPDATE_RESPONSE_TOO_LARGE",
                "Release response exceeds 64 KiB",
            ));
        }
        decode_release(serde_json::from_slice(&bytes)?, repository.as_deref())
    })();
    let result = match attempt {
        Ok(status) => status,
        Err(error) => {
            let mut status = previous
                .filter(|s| s.kind == "available")
                .unwrap_or_else(|| UpdateStatus::new("error"));
            status.error = Some(format!("{}: {}", error.code, error.message));
            status.checked_at = Some(now());
            status
        }
    };
    atomic_json(
        &state.data_dir.join("updates.json"),
        &json!({"version":1,"feedUrl":feed,"status":result}),
    )?;
    Ok(finish(result))
}

/// Downloads only stay on GitHub's release hosts, including the signed asset redirect.
fn download_host_allowed(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url
            .host_str()
            .is_some_and(|host| host == "github.com" || host.ends_with(".githubusercontent.com"))
}
fn fetch(
    installer: &Installer,
    partial: &Path,
    cancel: &AtomicBool,
    report: &dyn Fn(u64, u64),
) -> AppResult<()> {
    let network = |error: reqwest::Error| AppError::new("UPDATE_NETWORK", error.to_string());
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30 * 60))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 || !download_host_allowed(attempt.url()) {
                attempt.error("The installer download left GitHub's release hosts")
            } else {
                attempt.follow()
            }
        }))
        .user_agent(format!("TexyPaper/{CURRENT}"))
        .build()
        .map_err(network)?;
    let mut response = client
        .get(&installer.url)
        .header("Accept", "application/octet-stream")
        .send()
        .map_err(network)?;
    if !response.status().is_success() {
        return Err(AppError::new(
            "UPDATE_HTTP",
            format!("Installer download returned HTTP {}", response.status()),
        ));
    }
    let size_error = || {
        AppError::new(
            "UPDATE_VERIFY_FAILED",
            "The downloaded installer size does not match the release",
        )
    };
    if response
        .content_length()
        .is_some_and(|length| length != installer.size)
    {
        return Err(size_error());
    }
    let mut file = fs::File::create(partial)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let (mut received, mut reported) = (0u64, 0u64);
    report(0, installer.size);
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(AppError::new(
                "UPDATE_CANCELLED",
                "The update download was cancelled",
            ));
        }
        let count = response.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        received += count as u64;
        if received > installer.size {
            return Err(size_error());
        }
        hasher.update(&buffer[..count]);
        file.write_all(&buffer[..count])?;
        if received - reported >= installer.size / 100 || received == installer.size {
            reported = received;
            report(received, installer.size);
        }
    }
    file.sync_all()?;
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if received != installer.size {
        return Err(size_error());
    }
    if digest != installer.sha256 {
        return Err(AppError::new(
            "UPDATE_VERIFY_FAILED",
            "The downloaded installer failed its SHA-256 check",
        ));
    }
    Ok(())
}
/// Product name and `major.minor.patch` product version from the installer's version resource.
#[cfg(windows)]
fn installer_identity(path: &Path) -> AppResult<(String, String)> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::Storage::FileSystem::{
            GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
        },
        core::PCWSTR,
    };
    let invalid = || {
        AppError::new(
            "UPDATE_VERIFY_FAILED",
            "The installer has no readable TexyPaper version information",
        )
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let size = unsafe { GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None) };
    if size == 0 {
        return Err(invalid());
    }
    // A u32 buffer keeps the DWORD-aligned resource structures aligned in memory.
    let mut block = vec![0u32; (size as usize).div_ceil(4)];
    unsafe { GetFileVersionInfoW(PCWSTR(wide.as_ptr()), None, size, block.as_mut_ptr().cast()) }
        .map_err(|_| invalid())?;
    let query = |name: &str| -> Option<(*const core::ffi::c_void, u32)> {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let (mut pointer, mut length) = (std::ptr::null_mut(), 0u32);
        let found = unsafe {
            VerQueryValueW(
                block.as_ptr().cast(),
                PCWSTR(name.as_ptr()),
                &mut pointer,
                &mut length,
            )
        }
        .as_bool();
        (found && !pointer.is_null() && length > 0).then_some((pointer.cast_const(), length))
    };
    let (fixed, length) = query("\\").ok_or_else(invalid)?;
    if (length as usize) < size_of::<VS_FIXEDFILEINFO>() {
        return Err(invalid());
    }
    let fixed = unsafe { std::ptr::read_unaligned(fixed.cast::<VS_FIXEDFILEINFO>()) };
    if fixed.dwSignature != 0xFEEF_04BD {
        return Err(invalid());
    }
    let version = format!(
        "{}.{}.{}",
        fixed.dwProductVersionMS >> 16,
        fixed.dwProductVersionMS & 0xffff,
        fixed.dwProductVersionLS >> 16
    );
    let (translations, length) = query("\\VarFileInfo\\Translation").ok_or_else(invalid)?;
    for index in 0..length as usize / 4 {
        let [language, codepage] =
            unsafe { std::ptr::read_unaligned(translations.cast::<[u16; 2]>().add(index)) };
        if let Some((text, characters)) = query(&format!(
            "\\StringFileInfo\\{language:04x}{codepage:04x}\\ProductName"
        )) {
            let units =
                unsafe { std::slice::from_raw_parts(text.cast::<u16>(), characters as usize) };
            let product = String::from_utf16_lossy(units);
            return Ok((product.trim_end_matches('\0').to_owned(), version));
        }
    }
    Err(invalid())
}
#[cfg(not(windows))]
fn installer_identity(_path: &Path) -> AppResult<(String, String)> {
    Err(AppError::new(
        "UPDATE_UNSUPPORTED",
        "In-app installation is only available on Windows",
    ))
}
fn verify_installer(path: &Path, version: &str) -> AppResult<()> {
    let (product, found) = installer_identity(path)?;
    if product != "TexyPaper" || found != version {
        return Err(AppError::new(
            "UPDATE_VERIFY_FAILED",
            format!("The installer is {product} {found}, not TexyPaper {version}"),
        ));
    }
    Ok(())
}
/// Downloads and verifies the cached release's installer. Nothing is executed here; the installer
/// only runs after the frontend's normal save/stop guard, through `app_quit`.
pub fn download(state: &AppState, report: impl Fn(u64, u64)) -> AppResult<Value> {
    let mut prepared = state
        .update_download
        .try_lock()
        .map_err(|_| AppError::new("UPDATE_BUSY", "The update is already downloading"))?;
    let (enabled, feed) = configuration(state)?;
    let status = if enabled && !feed.is_empty() {
        cached(state, &feed)?.map(finish)
    } else {
        None
    };
    let Some(UpdateStatus {
        can_install: true,
        latest_version: Some(version),
        installer: Some(installer),
        ..
    }) = status
    else {
        return Err(AppError::new(
            "UPDATE_NOT_INSTALLABLE",
            "No verifiable installer is available for this installation",
        ));
    };
    if let Some(ready) = prepared.as_ref()
        && ready.version == version
        && ready.path.is_file()
    {
        return Ok(json!({"version": version}));
    }
    *prepared = None;
    state.update_cancel.store(false, Ordering::Release);
    let directory = state.data_dir.join("updates");
    fs::create_dir_all(&directory)?;
    let target = directory.join(&installer.name);
    let partial = directory.join(format!("{}.part", installer.name));
    let result = fetch(&installer, &partial, &state.update_cancel, &report)
        .and_then(|()| verify_installer(&partial, &version))
        .and_then(|()| fs::rename(&partial, &target).map_err(AppError::from));
    if let Err(error) = result {
        let _ = fs::remove_file(&partial);
        return Err(error);
    }
    *prepared = Some(PreparedUpdate {
        version: version.clone(),
        path: target,
    });
    Ok(json!({"version": version}))
}
/// Downloaded installers are removed on the next start; one still running is left for the start after.
pub fn remove_downloads(data_dir: &Path) {
    let _ = fs::remove_dir_all(data_dir.join("updates"));
}

pub struct InstallLaunch {
    installer: PathBuf,
    executable: PathBuf,
    arguments: Vec<String>,
}
/// Resolves everything the post-exit installer needs before quitting starts, so a missing download
/// fails while the app is still fully open.
pub fn prepare_launch(state: &AppState) -> AppResult<InstallLaunch> {
    let prepared = state
        .update_download
        .try_lock()
        .map_err(|_| AppError::new("UPDATE_BUSY", "The update is still downloading"))?;
    let installer = prepared
        .as_ref()
        .filter(|ready| ready.path.is_file())
        .map(|ready| ready.path.clone())
        .ok_or_else(|| {
            AppError::new(
                "UPDATE_NOT_READY",
                "Download and verify the update before restarting",
            )
        })?;
    let executable = install_target().ok_or_else(|| {
        AppError::new(
            "UPDATE_NOT_INSTALLABLE",
            "This copy of TexyPaper was not installed by its installer",
        )
    })?;
    Ok(InstallLaunch {
        installer,
        executable,
        arguments: relaunch_arguments(std::env::args().skip(1)),
    })
}
/// Only an explicit profile carries over to the restarted app; `--open` already ran once.
fn relaunch_arguments(mut arguments: impl Iterator<Item = String>) -> Vec<String> {
    let mut kept = Vec::new();
    while let Some(argument) = arguments.next() {
        if argument == "--data-dir"
            && let Some(directory) = arguments.next()
        {
            kept.extend([argument, directory]);
        }
    }
    kept
}
fn powershell_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}
/// Quotes one argument for the Windows command line the way `CommandLineToArgvW` splits it.
fn windows_argument(text: &str) -> String {
    if !text.is_empty() && !text.contains([' ', '\t', '"']) {
        return text.to_owned();
    }
    let mut quoted = String::from('"');
    let mut backslashes = 0;
    for character in text.chars() {
        match character {
            '\\' => backslashes += 1,
            '"' => {
                quoted.push_str(&"\\".repeat(backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.push_str(&"\\".repeat(backslashes));
                quoted.push(character);
                backslashes = 0;
            }
        }
    }
    quoted.push_str(&"\\".repeat(backslashes * 2));
    quoted.push('"');
    quoted
}
/// Waits for this process to exit, runs the silent per-user installer, then starts the installed app
/// again (also after a failed install, so the user is never left without a running editor).
fn helper_script(process: u32, launch: &InstallLaunch) -> String {
    let arguments = if launch.arguments.is_empty() {
        String::new()
    } else {
        let line = launch
            .arguments
            .iter()
            .map(|argument| windows_argument(argument))
            .collect::<Vec<_>>()
            .join(" ");
        format!(" -ArgumentList {}", powershell_literal(&line))
    };
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         try {{ Wait-Process -Id {process} -Timeout 120 }} catch {{}}\n\
         try {{ Start-Process -FilePath {} -ArgumentList '/S' -WindowStyle Hidden -Wait }} catch {{}}\n\
         Start-Process -FilePath {}{arguments}\n",
        powershell_literal(&launch.installer.to_string_lossy()),
        powershell_literal(&launch.executable.to_string_lossy()),
    )
}
#[cfg(windows)]
pub fn launch(launch: &InstallLaunch) -> AppResult<()> {
    use base64::Engine;
    use std::os::windows::process::CommandExt;
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // The quitting app owns the foreground; keep that right open so the hidden helper's restarted
    // window can come to the front instead of opening behind other windows.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    let script: Vec<u8> = helper_script(std::process::id(), launch)
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    std::process::Command::new(root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-EncodedCommand",
            &base64::engine::general_purpose::STANDARD.encode(script),
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(drop)
        .map_err(|error| AppError::new("UPDATE_LAUNCH_FAILED", error.to_string()))
}
#[cfg(not(windows))]
pub fn launch(_launch: &InstallLaunch) -> AppResult<()> {
    Err(AppError::new(
        "UPDATE_UNSUPPORTED",
        "In-app installation is only available on Windows",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    const REPOSITORY: &str = "HSoo-Kim/texypaper";
    fn asset(name: &str, url: &str, digest: &str) -> Value {
        json!({"name":name,"browser_download_url":url,"digest":digest,"size":1024})
    }
    #[test]
    fn release_order_does_not_offer_prereleases_or_older_versions() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("1.0.0-beta.1", "0.1.0"));
        assert!(!is_newer("latest", "0.1.0"));
    }
    #[test]
    fn release_links_reject_active_schemes_and_embedded_credentials() {
        for url in [
            "javascript:alert(1)",
            "http://example.com/latest.json",
            "https://user:secret@example.com/latest.json",
            "https://example.com/feed?token=secret",
        ] {
            assert!(validate_url(url).is_err());
        }
        assert!(validate_url("https://example.com/releases/0.2.0").is_ok());
    }
    #[test]
    fn release_metadata_requires_published_stable_identity() {
        assert!(
            decode_release(
                json!({"tag_name":"v1.0.0","html_url":"https://example.com/release","draft":true}),
                Some(REPOSITORY)
            )
            .is_err()
        );
        assert!(decode_release(json!({"tag_name":"v1.0.0-beta.1","html_url":"https://example.com/release","prerelease":true}),Some(REPOSITORY)).is_err());
        assert!(
            decode_release(
                json!({"version":"latest","url":"https://example.com/release"}),
                None
            )
            .is_err()
        );
        assert!(decode_release(json!({"version":"1.0.0"}), None).is_err());
    }
    #[test]
    fn both_github_feed_forms_identify_the_release_repository() {
        assert_eq!(
            endpoint("https://github.com/HSoo-Kim/texypaper")
                .unwrap()
                .1
                .as_deref(),
            Some(REPOSITORY)
        );
        assert_eq!(
            endpoint("https://api.github.com/repos/HSoo-Kim/texypaper/releases/latest")
                .unwrap()
                .1
                .as_deref(),
            Some(REPOSITORY)
        );
        assert_eq!(endpoint("https://example.com/latest.json").unwrap().1, None);
    }
    #[test]
    fn installer_is_taken_only_from_the_same_repository_with_a_sha256_digest() {
        let name = "TexyPaper_1.2.3_x64-setup.exe";
        let url = format!("https://github.com/HSoo-Kim/texypaper/releases/download/v1.2.3/{name}");
        let digest = format!("sha256:{}", "AB".repeat(32));
        let release = |assets: Value| json!({"assets": assets});
        assert_eq!(
            installer(
                &release(json!([
                    asset("TexyPaper_1.2.3_windows_x64_portable.zip", &url, &digest),
                    asset(name, &url, &digest)
                ])),
                REPOSITORY,
                "1.2.3"
            ),
            Some(Installer {
                name: name.into(),
                url: url.clone(),
                sha256: "ab".repeat(32),
                size: 1024
            })
        );
        for rejected in [
            asset(
                name,
                &format!("https://github.com/someone/texypaper/releases/download/v1.2.3/{name}"),
                &digest,
            ),
            asset(
                name,
                &format!("https://example.com/HSoo-Kim/texypaper/releases/download/v1.2.3/{name}"),
                &digest,
            ),
            asset(name, &url, "sha1:0123"),
            asset(name, &url, "sha256:abc"),
            asset("TexyPaper_1.2.2_x64-setup.exe", &url, &digest),
        ] {
            assert_eq!(
                installer(&release(json!([rejected])), REPOSITORY, "1.2.3"),
                None
            );
        }
        assert_eq!(installer(&json!({}), REPOSITORY, "1.2.3"), None);
    }
    #[test]
    fn redirects_stay_on_github_release_hosts() {
        for allowed in [
            "https://github.com/HSoo-Kim/texypaper/releases/download/v1/a.exe",
            "https://release-assets.githubusercontent.com/github-production-release-asset/1?sig=x",
            "https://objects.githubusercontent.com/a",
        ] {
            assert!(
                download_host_allowed(&reqwest::Url::parse(allowed).unwrap()),
                "{allowed}"
            );
        }
        for rejected in [
            "http://objects.githubusercontent.com/a",
            "https://githubusercontent.com.example.com/a",
            "https://user@objects.githubusercontent.com/a",
            "https://example.com/a.exe",
        ] {
            assert!(
                !download_host_allowed(&reqwest::Url::parse(rejected).unwrap()),
                "{rejected}"
            );
        }
    }
    #[test]
    fn marked_summary_keeps_three_short_items_per_locale() {
        let body = "## Changes\n\n- **Long** notes bullet\n\n<!-- texypaper-update-summary\n{\"ko\":[\"하나\",\"**둘**\",\"셋\",\"넷\"],\"en\":[\"One [link](https://example.com)\"],\"ja\":[\"一\"]}\n-->\n";
        let summary = summaries(body).unwrap();
        assert_eq!(
            summary.get("ko").unwrap(),
            &vec!["하나".to_owned(), "둘".into(), "셋".into()]
        );
        assert_eq!(summary.get("en").unwrap(), &vec!["One link".to_owned()]);
        assert!(!summary.contains_key("ja") && !summary.contains_key("notes"));
        let long = summary_item(&"가".repeat(200)).unwrap();
        assert_eq!(long.chars().count(), SUMMARY_CHARS);
        assert!(long.ends_with('…'));
    }
    #[test]
    fn release_notes_bullets_are_the_fallback_summary() {
        let body = "## 주요 변경\n\n- **빠른 반영**: `상주` 엔진\n  - nested detail\n* 위치 표시\n<!-- texypaper-update-summary\nnot json\n-->\n- 세 번째\n- 네 번째\n";
        assert_eq!(
            summaries(body).unwrap().get("notes").unwrap(),
            &vec![
                "빠른 반영: 상주 엔진".to_owned(),
                "위치 표시".into(),
                "세 번째".into()
            ]
        );
        assert_eq!(summaries("No bullets here."), None);
    }
    #[test]
    fn restart_keeps_only_an_explicit_profile() {
        let arguments = [
            "--open",
            "C:\\paper",
            "--data-dir",
            "C:\\Users\\O'Brien\\Texy Data",
        ]
        .map(String::from);
        assert_eq!(
            relaunch_arguments(arguments.into_iter()),
            vec![
                "--data-dir".to_owned(),
                "C:\\Users\\O'Brien\\Texy Data".into()
            ]
        );
        assert!(relaunch_arguments(["--open".to_owned(), "x".into()].into_iter()).is_empty());
    }
    #[test]
    fn helper_script_quotes_paths_and_arguments() {
        assert_eq!(windows_argument("C:\\plain"), "C:\\plain");
        assert_eq!(
            windows_argument("C:\\with space\\"),
            "\"C:\\with space\\\\\""
        );
        assert_eq!(windows_argument("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(windows_argument(""), "\"\"");
        let script = helper_script(
            42,
            &InstallLaunch {
                installer: PathBuf::from(
                    "C:\\Users\\O'Brien\\updates\\TexyPaper_1.0.0_x64-setup.exe",
                ),
                executable: PathBuf::from(
                    "C:\\Users\\O'Brien\\AppData\\Local\\TexyPaper\\texypaper.exe",
                ),
                arguments: vec!["--data-dir".into(), "C:\\Texy Data".into()],
            },
        );
        assert!(script.contains("Wait-Process -Id 42 -Timeout 120"));
        assert!(script.contains("-FilePath 'C:\\Users\\O''Brien\\updates\\TexyPaper_1.0.0_x64-setup.exe' -ArgumentList '/S'"));
        assert!(script.ends_with("-FilePath 'C:\\Users\\O''Brien\\AppData\\Local\\TexyPaper\\texypaper.exe' -ArgumentList '--data-dir \"C:\\Texy Data\"'\n"));
    }
}
