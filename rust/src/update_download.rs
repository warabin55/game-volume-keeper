//! Rust releases only. No caller-supplied URLs, files, credentials or execution.
use semver::Version;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::Networking::WinHttp::*;

const REPO: &str = "warabin55/game-volume-keeper";
const LEGACY_PREFIX: &str = "rust-v";
const EXE: &str = "GameVolumeKeeper-Rust.exe";
const SUM: &str = "GameVolumeKeeper-Rust.exe.sha256";
const PLAIN_EXE: &str = "GameVolumeKeeper.exe";
const PLAIN_SUM: &str = "GameVolumeKeeper.exe.sha256";
const MAX_EXE: usize = 64 * 1024 * 1024;
const MAX_SUM: usize = 512;
const MAX_JSON: usize = 4 * 1024 * 1024;
type Result<T> = std::result::Result<T, String>;

#[derive(Debug, Clone)]
pub struct Release {
    tag: String,
    exe_name: &'static str,
    sum_name: &'static str,
    exe_size: usize,
    sum_size: usize,
    digest: Option<String>,
}
impl Release {
    pub fn version(&self) -> &str {
        self.tag
            .trim_start_matches(LEGACY_PREFIX)
            .trim_start_matches('v')
    }
    pub fn tag(&self) -> &str {
        &self.tag
    }
    pub fn url(&self) -> String {
        format!("https://github.com/{REPO}/releases/tag/{}", self.tag)
    }
    pub fn size(&self) -> usize {
        self.exe_size
    }
}
fn path(tag: &str, name: &str) -> String {
    format!("/{REPO}/releases/download/{tag}/{name}")
}
fn asset<'a>(assets: &'a [Value], tag: &str, name: &str, max: usize) -> Option<(&'a Value, usize)> {
    let mut matching = assets.iter().filter(|a| a["name"] == name);
    let a = matching.next()?;
    let size = usize::try_from(a["size"].as_u64()?).ok()?;
    if matching.next().is_some()
        || a["state"] != "uploaded"
        || !(1..=max).contains(&size)
        || a["browser_download_url"] != format!("https://github.com{}", path(tag, name))
    {
        return None;
    }
    Some((a, size))
}
fn parse(entry: &Value) -> Option<(Version, Release)> {
    let tag = entry["tag_name"].as_str()?;
    if tag.len() > 96 {
        return None;
    }
    let version = if let Some(legacy) = tag.strip_prefix(LEGACY_PREFIX) {
        Version::parse(legacy).ok()?
    } else {
        let plain = Version::parse(tag.strip_prefix('v')?).ok()?;
        if (plain.major, plain.minor, plain.patch) < (0, 3, 3) {
            return None; // Earlier plain tags belong to the Python channel.
        }
        plain
    };
    if !version.build.is_empty()
        || entry["draft"] != false
        || entry["prerelease"].as_bool()? == version.pre.is_empty()
        || entry["published_at"].as_str()?.trim().is_empty()
    {
        return None;
    }
    let assets = entry["assets"].as_array()?;
    let (exe_name, sum_name) =
        if tag.starts_with('v') && (version.major, version.minor, version.patch) >= (0, 3, 4) {
            (PLAIN_EXE, PLAIN_SUM)
        } else {
            (EXE, SUM)
        };
    let (exe, exe_size) = asset(assets, tag, exe_name, MAX_EXE)?;
    let (_, sum_size) = asset(assets, tag, sum_name, MAX_SUM)?;
    let digest = if exe["digest"].is_null() {
        None
    } else {
        let hex = exe["digest"].as_str()?.strip_prefix("sha256:")?;
        if !valid_hex(hex) {
            return None;
        }
        Some(hex.to_ascii_lowercase())
    };
    let release = Release {
        tag: tag.to_owned(),
        exe_name,
        sum_name,
        exe_size,
        sum_size,
        digest,
    };
    (entry["html_url"] == release.url()).then_some((version, release))
}
fn best(entries: &[Value], current: &Version) -> Option<Release> {
    entries
        .iter()
        .filter_map(parse)
        .filter(|(v, _)| {
            v.cmp_precedence(current).is_gt() && (!current.pre.is_empty() || v.pre.is_empty())
        })
        .max_by(|(a, _), (b, _)| a.cmp_precedence(b))
        .map(|(_, release)| release)
}

const RELEASE_PAGE_SIZE: usize = 100;
const MAX_RELEASE_PAGES: usize = 8;

fn best_across_pages(
    current: &Version,
    mut fetch: impl FnMut(usize) -> Result<Vec<Value>>,
) -> Result<Option<Release>> {
    let mut selected: Option<(Version, Release)> = None;
    for page in 1..=MAX_RELEASE_PAGES {
        let entries = fetch(page)?;
        if entries.len() > RELEASE_PAGE_SIZE {
            return Err(crate::i18n::tr(
                "GitHub のリリース件数が多すぎます",
                "GitHub returned too many releases on one page",
            )
            .into());
        }
        if let Some(release) = best(&entries, current) {
            let version = Version::parse(release.version()).map_err(|e| e.to_string())?;
            if selected
                .as_ref()
                .is_none_or(|(old, _)| version.cmp_precedence(old).is_gt())
            {
                selected = Some((version, release));
            }
        }
        if entries.len() < RELEASE_PAGE_SIZE {
            return Ok(selected.map(|(_, release)| release));
        }
    }
    Err(crate::i18n::tr(
        "GitHub リリースの検索がページ上限を超えました",
        "GitHub release search exceeded its page limit",
    )
    .into())
}

pub fn check() -> Result<Option<Release>> {
    crate::update::require_standalone()?;
    let current = Version::parse(env!("CARGO_PKG_VERSION")).map_err(|e| e.to_string())?;
    // /latest excludes prereleases and may point to another channel. Request numbered
    // pages on the fixed origin, never following server-provided pagination URLs.
    let deadline = Instant::now() + Duration::from_secs(30);
    best_across_pages(&current, |page| {
        let data = get(
            "api.github.com",
            &format!("/repos/{REPO}/releases?per_page={RELEASE_PAGE_SIZE}&page={page}"),
            MAX_JSON,
            false,
            deadline,
        )?;
        serde_json::from_slice(&data)
            .map_err(|e| crate::i18n::tf!("GitHub のリリース情報：{e}", "GitHub metadata: {e}"))
    })
}
fn valid_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn checksum_for(bytes: &[u8], exe_name: &str) -> Result<String> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        crate::i18n::tr(
            "チェックサムの文字コードが無効です",
            "Invalid checksum encoding",
        )
    })?;
    let line = text.trim_end_matches(['\r', '\n']);
    let (hash, rest) = line
        .split_at_checked(64)
        .ok_or(crate::i18n::tr("SHA-256 が短すぎます", "Short SHA-256"))?;
    if !valid_hex(hash)
        || !(rest.is_empty() || rest == format!("  {exe_name}") || rest == format!(" *{exe_name}"))
    {
        return Err(crate::i18n::tr(
            "SHA-256 またはファイル名が無効です",
            "Invalid SHA-256 or wrong filename",
        )
        .into());
    }
    Ok(hash.to_ascii_lowercase())
}

fn verify(bytes: &[u8], size: usize, expected: &str) -> Result<()> {
    if bytes.len() != size || !(1024..=MAX_EXE).contains(&size) || !bytes.starts_with(b"MZ") {
        return Err(crate::i18n::tr(
            "実行ファイルのサイズまたは形式が無効です",
            "Invalid executable size or signature",
        )
        .into());
    }
    if format!("{:x}", Sha256::digest(bytes)) != expected {
        return Err(crate::i18n::tr("SHA-256 が一致しません", "SHA-256 mismatch").into());
    }
    let offset = u32::from_le_bytes(bytes[60..64].try_into().unwrap()) as usize;
    let pe = bytes
        .get(offset..)
        .filter(|p| offset >= 64 && p.len() >= 264 && p.starts_with(b"PE\0\0\x64\x86"))
        .ok_or(crate::i18n::tr(
            "x64 実行ファイルが無効です",
            "Invalid x64 executable",
        ))?;
    if pe[24..26] != [0x0b, 0x02] || u16::from_le_bytes([pe[22], pe[23]]) & 0x2002 != 2 {
        return Err(crate::i18n::tr(
            "PE32+ の実行ファイルが必要です",
            "Expected a PE32+ executable, not a DLL",
        )
        .into());
    }
    Ok(())
}

/// Called only after the user requests installation. The installer rechecks the staged copy.
pub fn download(release: &Release) -> Result<(Vec<u8>, String)> {
    crate::update::require_standalone()?;
    let deadline = Instant::now() + Duration::from_secs(120);
    let fetch = |name: &str, size: usize| -> Result<Vec<u8>> {
        let data = get(
            "github.com",
            &path(release.tag(), name),
            size,
            true,
            deadline,
        )?;
        if data.len() != size {
            return Err(crate::i18n::tr(
                "GitHub の配布ファイルが不完全です",
                "Incomplete GitHub asset",
            )
            .into());
        }
        Ok(data)
    };
    let hash = checksum_for(
        &fetch(release.sum_name, release.sum_size)?,
        release.exe_name,
    )?;
    if release.digest.as_ref().is_some_and(|d| d != &hash) {
        return Err(crate::i18n::tr(
            "GitHub のハッシュ値が一致しません",
            "GitHub digest mismatch",
        )
        .into());
    }
    let bytes = fetch(release.exe_name, release.size())?;
    verify(&bytes, release.size(), &hash)?;
    Ok((bytes, hash))
}

fn redirect(url: &str) -> Result<(&str, &str)> {
    let rest = url
        .strip_prefix("https://")
        .ok_or(crate::i18n::tr("HTTPS が必要です", "Expected HTTPS"))?;
    let (host, path) = rest.split_at(
        rest.find('/')
            .ok_or(crate::i18n::tr("パスがありません", "Missing path"))?,
    );
    if !matches!(
        host,
        "release-assets.githubusercontent.com" | "objects.githubusercontent.com"
    ) || !(path.starts_with("/github-production-release-asset/")
        || path.starts_with("/github-production-release-asset-"))
        || !path
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'\\' | b'#'))
    {
        return Err(crate::i18n::tr(
            "配布ファイルの転送先が想定外です",
            "Unexpected release redirect",
        )
        .into());
    }
    Ok((host, path))
}

struct Handle(*mut c_void);
impl Handle {
    fn new(ptr: *mut c_void) -> Result<Self> {
        if ptr.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(Self(ptr))
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}
fn ok(value: i32) -> Result<()> {
    if value == 0 {
        Err(std::io::Error::last_os_error().to_string())
    } else {
        Ok(())
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

// Synchronous WinHTTP, used on an updater worker only. TLS validation stays at system
// defaults. Disable implicit redirects so every request uses a pinned HTTPS origin.
fn get(
    host: &str,
    path: &str,
    limit: usize,
    allow_redirect: bool,
    deadline: Instant,
) -> Result<Vec<u8>> {
    if Instant::now() >= deadline {
        return Err(
            crate::i18n::tr("GitHub との通信がタイムアウトしました", "GitHub timeout").into(),
        );
    }
    unsafe {
        let session = Handle::new(WinHttpOpen(
            wide("GameVolumeKeeper-Rust").as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        let remaining_ms = || {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                Err(
                    crate::i18n::tr("GitHub との通信がタイムアウトしました", "GitHub timeout")
                        .to_string(),
                )
            } else {
                Ok(remaining.as_millis().clamp(1, i32::MAX as u128) as i32)
            }
        };
        let ms = remaining_ms()?;
        ok(WinHttpSetTimeouts(
            session.0,
            ms.min(5000),
            ms.min(7000),
            ms.min(10000),
            ms.min(15000),
        ))?;
        let connection = Handle::new(WinHttpConnect(session.0, wide(host).as_ptr(), 443, 0))?;
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            wide("GET").as_ptr(),
            wide(path).as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        let flags =
            WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_AUTHENTICATION | WINHTTP_DISABLE_COOKIES;
        ok(WinHttpSetOption(
            request.0,
            WINHTTP_OPTION_DISABLE_FEATURE,
            std::ptr::from_ref(&flags).cast(),
            4,
        ))?;
        ok(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
        let ms = remaining_ms()?;
        ok(WinHttpSetTimeouts(
            request.0,
            ms.min(5000),
            ms.min(7000),
            ms.min(10000),
            ms.min(15000),
        ))?;
        ok(WinHttpReceiveResponse(request.0, null_mut()))?;
        let mut status = 0u32;
        let mut len = 4;
        ok(WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            std::ptr::from_mut(&mut status).cast(),
            &mut len,
            null_mut(),
        ))?;
        if allow_redirect && matches!(status, 301 | 302 | 303 | 307 | 308) {
            let mut location = [0u16; 8192];
            len = std::mem::size_of_val(&location) as u32;
            ok(WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_LOCATION,
                null(),
                location.as_mut_ptr().cast(),
                &mut len,
                null_mut(),
            ))?;
            let url = String::from_utf16(&location[..len as usize / 2]).map_err(|_| {
                crate::i18n::tr("GitHub の転送先が無効です", "Invalid GitHub redirect")
            })?;
            let (host, path) = redirect(&url)?;
            return get(host, path, limit, false, deadline);
        }
        if status != 200 {
            return Err(format!("GitHub HTTP {status}"));
        }
        let mut body = Vec::with_capacity(limit.min(65536));
        let mut chunk = [0u8; 16384];
        loop {
            let ms = remaining_ms()?;
            ok(WinHttpSetTimeouts(
                request.0,
                ms.min(5000),
                ms.min(7000),
                ms.min(10000),
                ms.min(15000),
            ))?;
            let mut count = 0;
            ok(WinHttpReadData(
                request.0,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut count,
            ))?;
            remaining_ms()?;
            if count == 0 {
                break;
            }
            if body.len() + count as usize > limit {
                return Err(crate::i18n::tr(
                    "GitHub の応答が大きすぎます",
                    "GitHub response too large",
                )
                .into());
            }
            body.extend_from_slice(&chunk[..count as usize]);
        }
        if body.is_empty() {
            return Err(crate::i18n::tr("GitHub の応答が空です", "Empty GitHub response").into());
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn checksum(bytes: &[u8]) -> Result<String> {
        checksum_for(bytes, EXE)
    }

    #[test]
    fn future_release_requires_plain_asset_pair() {
        let mut latest = entry("v0.3.5");
        assert!(parse(&latest).is_none());
        for (index, name) in [(0, PLAIN_EXE), (1, PLAIN_SUM)] {
            latest["assets"][index]["name"] = json!(name);
            latest["assets"][index]["browser_download_url"] =
                json!(format!("https://github.com{}", path("v0.3.5", name)));
        }
        let current = Version::new(0, 3, 4);
        let release = best(std::slice::from_ref(&latest), &current).unwrap();
        assert_eq!((release.exe_name, release.sum_name), (PLAIN_EXE, PLAIN_SUM));
        let hash = "a".repeat(64);
        assert!(checksum_for(format!("{hash}  {PLAIN_EXE}").as_bytes(), PLAIN_EXE).is_ok());
        assert!(checksum_for(format!("{hash}  {EXE}").as_bytes(), PLAIN_EXE).is_err());
        latest["assets"][1]["name"] = json!(SUM);
        assert!(parse(&latest).is_none());
    }

    fn entry(tag: &str) -> Value {
        let make = |name: &str, size: usize| json!({"name":name,"state":"uploaded","size":size,"browser_download_url":format!("https://github.com{}",path(tag,name))});
        json!({"tag_name":tag,"draft":false,"prerelease":tag.contains("-alpha."),"published_at":"2026-12-15T00:00:00Z","html_url":format!("https://github.com/{REPO}/releases/tag/{tag}"),"assets":[make(EXE,123456),make(SUM,64)]})
    }
    #[test]
    fn release_search_checks_subsequent_pages_and_keeps_highest_precedence() {
        let current = Version::parse("0.3.0-alpha.1").unwrap();
        for early in [false, true] {
            let mut visited = Vec::new();
            let chosen = best_across_pages(&current, |page| {
                visited.push(page);
                Ok(match page {
                    1 => {
                        let mut page = vec![entry("v0.2.5"); RELEASE_PAGE_SIZE];
                        if early {
                            page[47] = entry("rust-v0.3.0-alpha.2");
                        }
                        page
                    }
                    2 => vec![entry("rust-v0.3.0-alpha.10"), entry("rust-v0.3.0-alpha.3")],
                    _ => panic!("unexpected page"),
                })
            })
            .unwrap();
            assert_eq!(
                chosen.as_ref().map(Release::version),
                Some("0.3.0-alpha.10")
            );
            assert_eq!(visited, [1, 2]);
        }
    }

    #[test]
    fn release_search_never_claims_success_after_partial_traversal() {
        let current = Version::parse("0.3.0-alpha.1").unwrap();
        let failure = best_across_pages(&current, |page| {
            if page == 1 {
                Ok(vec![entry("rust-v0.3.0-alpha.2"); RELEASE_PAGE_SIZE])
            } else {
                Err("fixture request failed".into())
            }
        });
        assert_eq!(failure.unwrap_err(), "fixture request failed");
        let mut count = 0;
        let failure = best_across_pages(&current, |_| {
            count += 1;
            Ok(vec![entry("v0.2.5"); RELEASE_PAGE_SIZE])
        });
        assert!(
            failure
                .unwrap_err()
                .contains(crate::i18n::tr("ページ上限", "page limit"))
        );
        assert_eq!(count, MAX_RELEASE_PAGES);
        assert!(
            best_across_pages(&current, |page| {
                assert_eq!(page, 1);
                Ok(vec![])
            })
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn newer_rust_channel_only() {
        let now = Version::parse("0.3.0-alpha.1").unwrap();
        let releases = [
            entry("v0.2.5"),
            entry("rust-v0.3.0-alpha.10"),
            entry("rust-v0.3.0-alpha.2"),
        ];
        assert_eq!(best(&releases, &now).unwrap().version(), "0.3.0-alpha.10");
        assert!(best(&releases, &Version::parse("0.2.0").unwrap()).is_none());
        assert!(best(&[entry("rust-v0.3.0-alpha.1")], &now).is_none());
        for tag in [
            "v0.3.2",
            "rust-v1.2",
            "rust-v1.0.0/../",
            "rust-v1.0.0+build",
            "rust-v01.0.0",
        ] {
            assert!(parse(&entry(tag)).is_none());
        }
    }
    #[test]
    fn bridge_accepts_plain_tags_without_reopening_python_channel() {
        let mut python = entry("v0.3.3");
        python["assets"][0]["name"] = json!("GameVolumeKeeper.exe");
        let releases = [
            entry("rust-v0.3.2"),
            entry("v0.3.2"),
            entry("v0.3.3-alpha.1"),
            entry("v0.3.3"),
            entry("v0.3.4-alpha.1"),
        ];
        assert!(
            parse(&python).is_none(),
            "A plain tag alone is not sufficient"
        );
        // Simulate the old client's tag filter during the bridge release.
        let bridge = best(&[releases[0].clone()], &Version::new(0, 3, 1)).unwrap();
        assert_eq!(bridge.tag(), "rust-v0.3.2");
        let next = best(&releases, &Version::new(0, 3, 2)).unwrap();
        assert_eq!(next.tag(), "v0.3.3");
        assert_eq!(next.version(), "0.3.3");
        assert_eq!(
            best(
                &[entry("v0.3.3-alpha.1")],
                &Version::parse("0.3.3-alpha.0").unwrap()
            )
            .unwrap()
            .tag(),
            "v0.3.3-alpha.1"
        );
        assert!(best(&releases, &Version::new(0, 3, 3)).is_none());
        for tag in [bridge.tag(), next.tag()] {
            let hash = "a".repeat(64);
            let mut valid = entry(tag);
            valid["assets"][0]["digest"] = json!(format!("sha256:{hash}"));
            let release = parse(&valid).unwrap().1;
            assert_eq!(
                release.url(),
                format!("https://github.com/{REPO}/releases/tag/{tag}")
            );
            assert_eq!(release.digest.as_deref(), Some(hash.as_str()));
            assert_eq!(
                checksum(format!("{hash}  {EXE}\n").as_bytes()).unwrap(),
                hash
            );
            assert!(checksum(format!("{hash}  GameVolumeKeeper.exe\n").as_bytes()).is_err());
            valid["assets"][1]["browser_download_url"] =
                json!(format!("https://github.com{}", path("rust-v0.3.0", SUM)));
            assert!(parse(&valid).is_none());
        }
    }

    #[test]
    fn channel_flag_must_match_semver() {
        let stable = Version::parse("0.2.0").unwrap();
        let alpha = Version::parse("0.3.0-alpha.1").unwrap();
        let mut preview = entry("rust-v0.3.0-alpha.2");
        let mut release = entry("rust-v0.3.0");
        assert!(best(std::slice::from_ref(&preview), &alpha).is_some());
        assert!(best(std::slice::from_ref(&preview), &stable).is_none());
        assert!(best(std::slice::from_ref(&release), &stable).is_some());
        assert!(best(std::slice::from_ref(&release), &alpha).is_some());
        preview["prerelease"] = json!(false);
        release["prerelease"] = json!(true);
        let inconsistent = [preview, release];
        assert!(best(&inconsistent, &stable).is_none());
        assert!(best(&inconsistent, &alpha).is_none());
        for flag in [Value::Null, json!("false"), json!(0)] {
            let mut item = entry("rust-v0.3.0");
            item["prerelease"] = flag;
            assert!(parse(&item).is_none());
        }
    }
    #[test]
    fn malformed_releases() {
        let base = entry("rust-v1.0.0");
        for (key, value) in [
            ("draft", json!(true)),
            ("published_at", Value::Null),
            ("assets", json!([])),
            ("html_url", json!("https://github.com/example")),
        ] {
            let mut v = base.clone();
            v[key] = value;
            assert!(parse(&v).is_none());
        }
        for (key, value) in [
            ("size", json!(0)),
            ("size", json!(MAX_EXE + 1)),
            ("state", json!("new")),
            ("name", json!("GameVolumeKeeper.exe")),
            ("browser_download_url", json!("https://evil.invalid/a")),
            ("digest", json!("oops")),
        ] {
            let mut v = base.clone();
            v["assets"][0][key] = value;
            assert!(parse(&v).is_none());
        }
        let mut v = base.clone();
        v["assets"]
            .as_array_mut()
            .unwrap()
            .push(base["assets"][1].clone());
        assert!(parse(&v).is_none());
    }
    #[test]
    fn checksum_and_executable() {
        let mut body = vec![0; 1024];
        body[..2].copy_from_slice(b"MZ");
        body[60] = 128;
        body[128..134].copy_from_slice(b"PE\0\0\x64\x86");
        body[150] = 2;
        body[152..154].copy_from_slice(&[11, 2]);
        let hash = format!("{:x}", Sha256::digest(&body));
        assert_eq!(
            checksum(format!("{}  {EXE}\r\n", hash.to_ascii_uppercase()).as_bytes()).unwrap(),
            hash
        );
        assert!(checksum(format!("{hash}  GameVolumeKeeper.exe").as_bytes()).is_err());
        assert!(checksum(format!("{hash}\n{hash}").as_bytes()).is_err());
        assert!(checksum(b"").is_err());
        verify(&body, body.len(), &hash).unwrap();
        body[999] = 1;
        assert!(verify(&body, body.len(), &hash).is_err());
        body[151] = 0x20;
        assert!(verify(&body, body.len(), &format!("{:x}", Sha256::digest(&body))).is_err());
    }
    #[test]
    fn redirect_allowlist() {
        let good = "https://release-assets.githubusercontent.com/github-production-release-asset/1/2?sig=x";
        assert!(redirect(good).is_ok());
        for bad in [
            "http://release-assets.githubusercontent.com/github-production-release-asset/1",
            "https://release-assets.githubusercontent.com@evil.invalid/github-production-release-asset/1",
            "https://github.com/foo",
            "https://objects.githubusercontent.com/foo",
            "https://release-assets.githubusercontent.com/github-production-release-asset/1\r\nX:y",
        ] {
            assert!(redirect(bad).is_err());
        }
    }

    #[test]
    #[ignore = "read-only live GitHub API probe, requires internet"]
    fn check_live() {
        eprintln!("Rust candidate: {:?}", check().unwrap().map(|r| r.tag));
    }
}
