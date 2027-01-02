//! Rust settings have their own file. Unsupported legacy settings are not modified.
#[path = "discovery.rs"]
mod discovery;
#[cfg(windows)]
pub(crate) use discovery::{LauncherInventory, discover_launchers};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

// 有音時間を 100 ms 単位で保存する。
pub(crate) const DEFAULT_INITIAL_SAMPLE_COUNT: usize = 30 * 10;
pub(crate) const MIN_INITIAL_SAMPLE_COUNT: usize = 150;
pub(crate) const MAX_INITIAL_SAMPLE_COUNT: usize = 3000;

pub(crate) fn step_initial_sample_count(current: usize, increase: bool) -> usize {
    const STEP: usize = 150;
    let next = if increase {
        (current / STEP + 1) * STEP
    } else {
        (current.saturating_sub(1) / STEP) * STEP
    };
    next.clamp(MIN_INITIAL_SAMPLE_COUNT, MAX_INITIAL_SAMPLE_COUNT)
}

const DEFAULT_MIN_VOLUME: f32 = 0.005;
const MAX_MIN_VOLUME: f32 = 0.5;

fn is_default_min_volume(value: &f32) -> bool {
    *value == DEFAULT_MIN_VOLUME
}

// 照合は実行ファイル名かフルパスの完全一致（ワイルドカード非対応）のため、派生版は列挙する。
// 保存済みの `exclude_exes` はこの既定値で置き換えないため、既存の追加ルールは残る。
const DEFAULT_EXCLUDE_EXES: [&str; 18] = [
    // 通話
    "discord.exe",
    "discordptb.exe",
    "discordcanary.exe",
    "discordbotclient.exe",
    // 配信・録画
    "obs64.exe",
    "obs32.exe",
    "obs-browser-page.exe",
    "nvidia broadcast.exe",
    "nvidia overlay.exe",
    // Windows のシステム・音声ミキサー
    "audiodg.exe",
    "svchost.exe",
    "explorer.exe",
    "voicemeeter.exe",
    "voicemeeter_x64.exe",
    "voicemeeterpro.exe",
    "voicemeeterpro_x64.exe",
    "voicemeeter8.exe",
    "voicemeeter8x64.exe",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(default)]
    pub language: crate::i18n::LanguagePreference,
    pub target_lufs: f64,
    pub sample_count: usize,
    pub initial_sample_count: usize,
    #[serde(skip_serializing_if = "is_default_min_volume")]
    pub min_volume: f32,
    // Legacy rollback compatibility only; not used for mixer control.
    pub chat_factor: f32,
    pub bypass: bool,
    // Retain old values for config compatibility; runtime is down-only.
    pub allow_auto_volume_increase: bool,
    pub prefer_existing_mixer_volume: bool,
    pub games: BTreeMap<String, GameSettings>,
    pub exclude_exes: Vec<String>,
    pub game_dirs: Vec<String>,
    pub auto_detect_dirs: bool,
    #[serde(default)]
    pub apply_to_all_audio_apps: bool,
    #[serde(default)]
    pub all_audio_apps_prompted: bool,
    pub show_tooltips: bool,
    #[serde(rename = "hide_ignored_sessions", alias = "hide_ignored")]
    pub hide_ignored: bool,
    // Legacy rollback compatibility only; never registered.
    pub chat_mode_hotkey: String,
    pub remeasure_hotkey: String,
    pub tutorial_completed: bool,
    pub level_setup_completed: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: crate::i18n::LanguagePreference::Auto,
            target_lufs: -34.5,
            // 旧形式の互換用。初回計測と再計測には initial_sample_count を使う。
            sample_count: 60,
            initial_sample_count: DEFAULT_INITIAL_SAMPLE_COUNT,
            min_volume: DEFAULT_MIN_VOLUME,
            chat_factor: 10f32.powf(-12. / 20.),
            bypass: false,
            allow_auto_volume_increase: false,
            prefer_existing_mixer_volume: false,
            games: BTreeMap::new(),
            exclude_exes: DEFAULT_EXCLUDE_EXES.map(String::from).to_vec(),
            game_dirs: Vec::new(),
            auto_detect_dirs: true,
            apply_to_all_audio_apps: false,
            all_audio_apps_prompted: false,
            show_tooltips: true,
            hide_ignored: false,
            chat_mode_hotkey: "Ctrl+Alt+F10".into(),
            remeasure_hotkey: "Ctrl+Alt+F11".into(),
            tutorial_completed: false,
            level_setup_completed: false,
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameSettings {
    pub enabled: bool,
    pub mute_when_inactive: bool,
    pub fixed_volume: Option<f32>,
    pub manual_volume: Option<f32>,
    pub display_name: String,
    pub target_lufs: Option<f64>,
    pub measured_lufs: Option<f64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
// 全アプリ設定だけで追加した項目を、明示登録したゲームと区別する。
impl GameSettings {
    pub(crate) fn scope_only(&self) -> bool {
        self.extra
            .get("all_audio_apps_only")
            .and_then(Value::as_bool)
            == Some(true)
    }
    #[cfg(windows)]
    pub(crate) fn set_scope_only(&mut self, only: bool) {
        if only {
            self.extra.insert("all_audio_apps_only".into(), true.into());
        } else if self.scope_only() {
            self.extra.remove("all_audio_apps_only");
        }
    }
}

impl Default for GameSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            mute_when_inactive: false,
            fixed_volume: None,
            manual_volume: None,
            display_name: String::new(),
            target_lufs: None,
            measured_lufs: None,
            extra: BTreeMap::new(),
        }
    }
}

pub fn normalize_path(path: &str) -> String {
    let path = path.trim_ascii().replace('/', "\\").to_lowercase();
    if path.contains('\0') {
        return String::new();
    }
    let prefix = if path.starts_with("\\\\") {
        "\\\\"
    } else if path.starts_with('\\') {
        "\\"
    } else {
        ""
    };
    let mut parts = Vec::new();
    let root = if prefix == "\\\\" {
        2
    } else {
        usize::from(path.as_bytes().get(1) == Some(&b':'))
    };
    for part in path.split('\\') {
        match part {
            "" | "." => {}
            ".." if parts.len() > root && parts.last() != Some(&"..") => {
                parts.pop();
            }
            ".." if root > 0 || !prefix.is_empty() => {}
            _ => parts.push(part),
        }
    }
    let mut result = format!("{prefix}{}", parts.join("\\"));
    if result.ends_with(':') && path.contains('\\') {
        result.push('\\');
    }
    result
}

// ワーカーの初期化前に出す起動エラーにも設定言語を使う。検出・復旧・保存は行わない。
#[cfg(windows)]
pub fn startup_language() -> crate::i18n::LanguagePreference {
    #[derive(Deserialize)]
    struct Preference {
        language: crate::i18n::LanguagePreference,
    }
    fs::read_to_string(default_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Preference>(s.trim_start_matches('\u{feff}')).ok())
        .map(|p| p.language)
        .unwrap_or_default()
}

pub fn default_path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("AppData").join("Local"))
        })
        .unwrap_or_else(std::env::temp_dir)
        .join("GameVolumeKeeper-Rust")
        .join("config.json")
}

/// Use filesystem sharing, rather than a session-local mutex, for the
/// settings shared by every process using this directory.
#[cfg(windows)]
pub fn lock_directory(settings_path: &Path) -> Result<fs::File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = settings_path.parent().ok_or(crate::i18n::tr(
        "設定フォルダーがありません",
        "Missing configuration directory",
    ))?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // Leave the sentinel in place; the OS releases the handle even on a crash.
    // Denying delete sharing also prevents replacement of the held sentinel.
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(dir.join(".settings.lock"))
        .map_err(|e| {
            crate::i18n::tf!(
                "設定フォルダーをロックできません：{e}",
                "Could not lock the settings directory: {e}"
            )
        })
}

fn validate(mut s: Settings) -> Result<Settings, String> {
    if !s.target_lufs.is_finite() || !s.chat_factor.is_finite() || !s.min_volume.is_finite() {
        return Err(crate::i18n::tr("音量設定が無効です", "Invalid level").into());
    }
    s.target_lufs = s.target_lufs.clamp(-60., -1.);
    s.chat_factor = s.chat_factor.clamp(0., 1.);
    s.sample_count = s.sample_count.clamp(10, 36000);
    s.initial_sample_count = s
        .initial_sample_count
        .clamp(MIN_INITIAL_SAMPLE_COUNT, MAX_INITIAL_SAMPLE_COUNT);
    s.min_volume = s.min_volume.clamp(DEFAULT_MIN_VOLUME, MAX_MIN_VOLUME);
    s.game_dirs.retain(|v| !normalize_path(v).is_empty());
    s.exclude_exes
        .retain(|v| !v.trim_ascii().is_empty() && !v.contains('\0'));
    let games = std::mem::take(&mut s.games);
    for (key, mut g) in games {
        let key = normalize_path(&key);
        if key.is_empty() {
            return Err(crate::i18n::tr("ゲームのパスが無効です", "Invalid game path").into());
        }
        for v in [g.fixed_volume, g.manual_volume].into_iter().flatten() {
            if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                return Err(
                    crate::i18n::tr("ゲームの音量が無効です", "Invalid game volume").into(),
                );
            }
        }
        if let Some(target) = &mut g.target_lufs {
            if !target.is_finite() {
                return Err(
                    crate::i18n::tr("ゲームの目標音量が無効です", "Invalid game target").into(),
                );
            }
            *target = target.clamp(-60., -1.);
        }
        if g.scope_only() {
            g.enabled = s.apply_to_all_audio_apps;
        }
        if g.display_name.trim().is_empty() {
            g.display_name = key.rsplit('\\').next().unwrap_or_default().into();
        }
        if s.games.insert(key, g).is_some() {
            return Err(
                crate::i18n::tr("ゲームのパスが重複しています", "Duplicate game path").into(),
            );
        }
    }
    Ok(s)
}

fn decode_settings(mut raw: Value) -> Result<Settings, String> {
    let defaults = raw.get("game_dirs").is_none();
    let legacy_setup_done = raw.get("level_setup_completed").is_none()
        && raw.get("tutorial_completed").and_then(Value::as_bool) == Some(true);
    // Older Rust versions retained this field as untyped metadata.
    if let Some(map) = raw.as_object_mut()
        && let Some(v) = map.remove("min_volume").as_ref().and_then(number)
    {
        map.insert(
            "min_volume".into(),
            Value::from(v.clamp(0.005, f64::from(MAX_MIN_VOLUME))),
        );
    }
    let mut s: Settings = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    if legacy_setup_done {
        s.level_setup_completed = true;
    }
    if defaults && s.auto_detect_dirs {
        s.game_dirs = discovery::default_dirs();
    }
    Ok(s)
}

fn parse(data: &str) -> Result<Settings, String> {
    if !data
        .trim_start_matches('\u{feff}')
        .trim_start()
        .starts_with('{')
    {
        return Err(crate::i18n::tr(
            "設定に JSON オブジェクトが必要です",
            "Expected settings object",
        )
        .into());
    }
    let raw = parse_unique_json(data)?;
    if ["ignore_exes", "measure_samples", "chat_mode_duck_db"]
        .iter()
        .any(|key| raw.get(*key).is_some())
        || raw
            .get("games")
            .and_then(Value::as_object)
            .is_some_and(|games| {
                games.values().any(|game| {
                    ["volume", "locked", "exe_path"]
                        .iter()
                        .any(|key| game.get(*key).is_some())
                })
            })
    {
        return Err(crate::i18n::tr(
            "未対応の設定形式です。既存の設定は上書きしません",
            "Unsupported settings format; existing settings are not overwritten",
        )
        .into());
    }
    let s = decode_settings(raw)?;
    validate(s)
}

fn backup_path(path: &Path) -> PathBuf {
    sidecar(path, ".bak")
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

pub fn load_read_only(path: &Path) -> Result<Settings, String> {
    read_settings(path, false)
}

pub fn load(path: &Path) -> Result<Settings, String> {
    read_settings(path, true)
}

fn read_settings(path: &Path, recover: bool) -> Result<Settings, String> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return decode_settings(serde_json::json!({}));
        }
        Err(e) => return Err(e.to_string()),
    };
    let (text, original, incomplete_utf8) = match std::str::from_utf8(&data) {
        Ok(text) => match parse(text) {
            Ok(settings) => return Ok(settings),
            Err(e) if !recover => return Err(e),
            Err(e) => (text, e, false),
        },
        Err(e) if recover && e.error_len().is_none() => (
            std::str::from_utf8(&data[..e.valid_up_to()]).expect("valid UTF-8 prefix"),
            e.to_string(),
            true,
        ),
        Err(e) => return Err(e.to_string()),
    };
    // Recover only an empty file or a truncated object. An incomplete UTF-8
    // tail must occur within a JSON string, not after an otherwise complete value.
    let text = text.trim_start_matches('\u{feff}').trim_start();
    if incomplete_utf8
        && !serde_json::from_str::<UniqueJson>(&format!("{text}x")).is_err_and(|e| e.is_eof())
    {
        return Err(original);
    }
    if !(text.is_empty() || text.starts_with('{'))
        || !serde_json::from_str::<UniqueJson>(text).is_err_and(|e| e.is_eof())
    {
        return Err(original);
    }
    let previous = fs::read_to_string(backup_path(path)).map_err(|e| {
        crate::i18n::tf!(
            "{original}。設定のバックアップを読めません：{e}",
            "{original}; cannot read settings backup: {e}"
        )
    })?;
    let raw = parse_unique_json(&previous)?;
    if !raw.get("target_lufs").is_some_and(Value::is_number)
        || !raw.get("games").is_some_and(Value::is_object)
        || !raw.get("exclude_exes").is_some_and(Value::is_array)
        || !raw.get("game_dirs").is_some_and(Value::is_array)
    {
        return Err(crate::i18n::tf!(
            "{original}。設定のバックアップが不完全です",
            "{original}; incomplete settings backup"
        ));
    }
    let recovered = parse(&previous)?;
    restore_settings(path, &data, previous.as_bytes(), |tmp, path| {
        fs::rename(tmp, path)
    })
    .map_err(|e| {
        crate::i18n::tf!(
            "{original}。設定を安全に復元できません：{e}",
            "{original}; cannot safely restore settings: {e}"
        )
    })?;
    Ok(recovered)
}

fn restore_settings(
    path: &Path,
    original: &[u8],
    recovered: &[u8],
    rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), String> {
    #[cfg(windows)]
    let original_file = fs::File::open(path).map_err(|e| e.to_string())?;
    publish_checked(
        path,
        recovered,
        true,
        &NEXT,
        || {
            let verify = || {
                let changed = || {
                    std::io::Error::other(crate::i18n::tr(
                        "復元中に設定が変更されました",
                        "Settings changed during recovery",
                    ))
                };
                if fs::read(path)? != original {
                    return Err(changed());
                }
                #[cfg(windows)]
                if file_identity(&original_file)? != file_identity(&fs::File::open(path)?)? {
                    return Err(changed());
                }
                Ok(())
            };
            verify()?;
            // Evidence is a separate, complete snapshot, not another name for
            // the live file. A failed replacement cannot poison future attempts.
            for n in 0..1000 {
                let suffix = if n == 0 {
                    ".corrupt".to_owned()
                } else {
                    format!(".corrupt.{n}")
                };
                let evidence = sidecar(path, &suffix);
                match fs::read(&evidence) {
                    Ok(bytes) if bytes == original => break,
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        publish(&evidence, original, false, &NEXT)
                            .map_err(std::io::Error::other)?;
                        break;
                    }
                    Err(e) => return Err(e),
                }
                if n == 999 {
                    return Err(std::io::Error::other(crate::i18n::tr(
                        "復元用の設定ファイルが多すぎます",
                        "Too many settings recovery snapshots",
                    )));
                }
            }
            verify()?;
            #[cfg(windows)]
            drop(original_file);
            Ok(())
        },
        rename,
    )
}

#[cfg(windows)]
fn file_identity(file: &fs::File) -> std::io::Result<(u32, u32, u32)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the borrowed File handle is live and info is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

static NEXT: AtomicU64 = AtomicU64::new(0);

pub fn save(path: &Path, settings: &Settings) -> Result<(), String> {
    let next = encode(settings)?;
    let backup = backup_path(path);
    match fs::read_to_string(path) {
        Ok(data) => {
            // Strict validation only: a save must never trigger recovery.
            let current = parse(&data)?;
            if data.as_bytes() == next {
                return Ok(());
            }
            publish(&backup, &encode(&current)?, true, &NEXT)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Don't let a stale backup survive a deliberate settings reset.
            if backup.try_exists().map_err(|e| e.to_string())? {
                publish(&backup, &next, true, &NEXT)?;
            }
            return publish(path, &next, false, &NEXT);
        }
        Err(e) => return Err(e.to_string()),
    }
    publish(path, &next, true, &NEXT)
}

fn encode(settings: &Settings) -> Result<Vec<u8>, String> {
    serde_json::to_vec_pretty(&validate(settings.clone())?).map_err(|e| e.to_string())
}

#[cfg(test)]
fn persist_numbered(
    path: &Path,
    settings: &Settings,
    replace: bool,
    next: &AtomicU64,
) -> Result<(), String> {
    publish(path, &encode(settings)?, replace, next)
}

fn publish(path: &Path, bytes: &[u8], replace: bool, next: &AtomicU64) -> Result<(), String> {
    publish_checked(
        path,
        bytes,
        replace,
        next,
        || Ok(()),
        |tmp, path| fs::rename(tmp, path),
    )
}

fn publish_checked(
    path: &Path,
    bytes: &[u8],
    replace: bool,
    next: &AtomicU64,
    before_commit: impl FnOnce() -> std::io::Result<()>,
    rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), String> {
    let parent = path.parent().ok_or(crate::i18n::tr(
        "設定フォルダーがありません",
        "Missing configuration directory",
    ))?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let (tmp, mut f) = open_settings_temp(parent, next).map_err(|e| e.to_string())?;
    let result = (|| {
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        before_commit()?;
        // Both operations publish the complete file in one step. Hard-link creation
        // fails if a racing import or application has created the destination.
        if replace {
            rename(&tmp, path)
        } else {
            fs::hard_link(&tmp, path)
        }
    })();
    if !replace || result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| e.to_string())
}

fn open_settings_temp(parent: &Path, next: &AtomicU64) -> std::io::Result<(PathBuf, fs::File)> {
    const MAX_ATTEMPTS: usize = 32;
    for attempt in 1..=MAX_ATTEMPTS {
        let tmp = parent.join(format!(
            ".gvk-{}-{}.tmp",
            std::process::id(),
            next.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::File::create_new(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            // A previous process can leave files behind after a crash and
            // Windows can later reuse its PID. Never touch the existing file.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < MAX_ATTEMPTS => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!("at least one attempt and the last always returns")
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
}

/// Preserve JSON values (including unknown fields), but never silently collapse
/// duplicate properties before validating or migrating the document.
struct UniqueJson(Value);

impl<'de> Deserialize<'de> for UniqueJson {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = UniqueJson;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON value without duplicate properties")
            }

            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<UniqueJson, E> {
                Ok(UniqueJson(Value::from(v)))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<UniqueJson, E> {
                Ok(UniqueJson(Value::from(v)))
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<UniqueJson, E> {
                Ok(UniqueJson(Value::from(v)))
            }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<UniqueJson, E> {
                Ok(UniqueJson(Value::from(v)))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<UniqueJson, E> {
                Ok(UniqueJson(Value::from(v)))
            }
            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<UniqueJson, E> {
                Ok(UniqueJson(Value::from(v)))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<UniqueJson, E> {
                Ok(UniqueJson(Value::Null))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<UniqueJson, A::Error> {
                let mut values = Vec::new();
                while let Some(UniqueJson(value)) = seq.next_element()? {
                    values.push(value);
                }
                Ok(UniqueJson(Value::Array(values)))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<UniqueJson, A::Error> {
                let mut values = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if values.contains_key(&key) {
                        return Err(serde::de::Error::custom(crate::i18n::tr(
                            "JSON のプロパティが重複しています",
                            "duplicate JSON property",
                        )));
                    }
                    let UniqueJson(value) = map.next_value()?;
                    values.insert(key, value);
                }
                Ok(UniqueJson(Value::Object(values)))
            }
        }
        input.deserialize_any(Visitor)
    }
}

fn parse_unique_json(data: &str) -> Result<Value, String> {
    serde_json::from_str::<UniqueJson>(data.trim_start_matches('\u{feff}'))
        .map(|UniqueJson(value)| value)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
fn reserve_test_dir(candidates: impl IntoIterator<Item = PathBuf>) -> PathBuf {
    candidates
        .into_iter()
        .find(|dir| match fs::create_dir(dir) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(e) => panic!("fixture directory: {e}"),
        })
        .expect("could not reserve fixture directory")
}

#[cfg(test)]
pub(crate) fn fixture_dir(prefix: &str) -> PathBuf {
    let parent = std::env::temp_dir();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let pid = std::process::id();
    reserve_test_dir(
        (0..128).map(|attempt| parent.join(format!("{prefix}-{pid}-{nonce}-{attempt}"))),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn initial_duration_defaults_round_trips_and_clamps_independently() {
        assert_eq!(Settings::default().initial_sample_count, 300);
        for count in [600, 601, 1200] {
            let json = format!(r#"{{"initial_sample_count":{count}}}"#);
            let saved = validate(serde_json::from_str(&json).unwrap()).unwrap();
            assert_eq!(saved.initial_sample_count, count);
        }
        let old: Settings = serde_json::from_str(r#"{"sample_count":225}"#).unwrap();
        assert_eq!(old.initial_sample_count, DEFAULT_INITIAL_SAMPLE_COUNT);
        assert_eq!(old.sample_count, 225);
        let mut modified = old;
        modified.initial_sample_count = 900;
        let reloaded: Settings =
            serde_json::from_slice(&serde_json::to_vec(&modified).unwrap()).unwrap();
        assert_eq!(validate(reloaded).unwrap(), modified);
        modified.initial_sample_count = usize::MAX;
        assert_eq!(
            validate(modified.clone()).unwrap().initial_sample_count,
            MAX_INITIAL_SAMPLE_COUNT
        );
        modified.initial_sample_count = 0;
        let normalized = validate(modified).unwrap();
        assert_eq!(normalized.initial_sample_count, MIN_INITIAL_SAMPLE_COUNT);
        assert_eq!(normalized.sample_count, 225);
    }

    use super::*;

    #[test]
    fn occupied_fixture_does_not_block_next_candidate() {
        let root = fixture_dir("gvk-fixture-reservation");
        let occupied = root.join("occupied");
        let next = root.join("next");
        fs::create_dir(&occupied).unwrap();
        fs::write(occupied.join("sentinel"), b"preserve").unwrap();
        let actual = reserve_test_dir([occupied.clone(), next.clone()]);
        assert_eq!(actual, next);
        assert_eq!(fs::read(occupied.join("sentinel")).unwrap(), b"preserve");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_chat_settings_round_trip() {
        let dir = fixture_dir("gvk-legacy-chat");
        let path = dir.join("config.json");
        fs::write(
            &path,
            r#"{
            "game_dirs": [],
            "chat_factor": 0.125,
            "chat_mode_hotkey": "Ctrl+Shift+F8",
            "remeasure_hotkey": "Ctrl+Shift+F9",
            "games": {"c:\\games\\example.exe": {
                "manual_volume": 0.375,
                "target_lufs": -41.5,
                "mute_when_inactive": true
            }}
        }"#,
        )
        .unwrap();
        let settings = load(&path).unwrap();
        assert_eq!(settings.chat_factor, 0.125);
        assert_eq!(settings.chat_mode_hotkey, "Ctrl+Shift+F8");
        assert_eq!(settings.remeasure_hotkey, "Ctrl+Shift+F9");
        let game = &settings.games[r"c:\games\example.exe"];
        assert_eq!(game.manual_volume, Some(0.375));
        assert_eq!(game.target_lufs, Some(-41.5));
        assert!(game.mute_when_inactive);
        save(&path, &settings).unwrap();
        assert_eq!(load(&path).unwrap(), settings);
        fs::remove_file(backup_path(&path)).unwrap();
        fs::remove_file(&path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn truncated_settings_restore_one_generation_and_preserve_original() {
        let dir = fixture_dir("gvk-recovery");
        let path = dir.join("config.json");
        let old = Settings {
            target_lufs: -42.,
            ..Settings::default()
        };
        save(&path, &old).unwrap();
        save(&path, &Settings::default()).unwrap();
        let damaged = r#"{"target_lufs":"#;
        fs::write(&path, damaged).unwrap();
        assert!(save(&path, &old).is_err());
        assert!(load_read_only(&path).is_err());
        assert!(!sidecar(&path, ".corrupt").exists());
        assert_eq!(load(&path).unwrap(), old);
        assert_eq!(load(&path).unwrap(), old);
        fs::write(&path, "").unwrap();
        assert_eq!(load(&path).unwrap(), old);
        assert_eq!(
            fs::read_to_string(sidecar(&path, ".corrupt")).unwrap(),
            damaged
        );
        assert_eq!(fs::read(sidecar(&path, ".corrupt.1")).unwrap(), b"");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recovery_can_retry_after_failed_replace_without_losing_evidence() {
        let dir = fixture_dir("gvk-recovery-retry");
        let path = dir.join("config.json");
        let evidence = sidecar(&path, ".corrupt");
        let restored = encode(&Settings::default()).unwrap();
        fs::write(&path, "{").unwrap();
        assert!(
            restore_settings(&path, b"{", &restored, |_, _| {
                Err(std::io::Error::other("injected replacement failure"))
            })
            .is_err()
        );
        fs::write(&path, b"{  ").unwrap();
        assert_eq!(fs::read(&evidence).unwrap(), b"{");
        restore_settings(&path, b"{  ", &restored, |tmp, path| fs::rename(tmp, path)).unwrap();
        assert_eq!(fs::read(&evidence).unwrap(), b"{");
        assert_eq!(fs::read(sidecar(&path, ".corrupt.1")).unwrap(), b"{  ");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recovery_accepts_incomplete_final_utf8_only_inside_string() {
        let dir = fixture_dir("gvk-recovery-utf8");
        let path = dir.join("config.json");
        let expected = Settings::default();
        fs::write(backup_path(&path), encode(&expected).unwrap()).unwrap();
        for invalid in [b"{\xff".as_slice(), b"{}\xe3", b"{\xe3"] {
            fs::write(&path, invalid).unwrap();
            assert!(load(&path).is_err());
            assert_eq!(fs::read(&path).unwrap(), invalid);
        }
        let truncated = b"{\"name\":\"\xe3\x81";
        fs::write(&path, truncated).unwrap();
        assert!(load_read_only(&path).is_err());
        assert_eq!(load(&path).unwrap(), expected);
        assert_eq!(fs::read(sidecar(&path, ".corrupt")).unwrap(), truncated);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recovery_never_masks_invalid_schema_or_resurrects_deleted_settings() {
        let dir = fixture_dir("gvk-no-recovery");
        let path = dir.join("config.json");
        let old = Settings {
            target_lufs: -42.,
            ..Settings::default()
        };
        fs::write(backup_path(&path), encode(&old).unwrap()).unwrap();
        assert_ne!(load(&path).unwrap().target_lufs, old.target_lufs);
        assert!(!path.exists());
        for text in [
            r#"{"target_lufs":"future"}"#,
            r#"{"ignore_exes":[]}"#,
            r#"{"games":{},"games":{}}"#,
        ] {
            fs::write(&path, text).unwrap();
            assert!(load(&path).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
        fs::write(&path, "{").unwrap();
        for bad in ["{}", "{"] {
            fs::write(backup_path(&path), bad).unwrap();
            assert!(load(&path).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), "{");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn persistence_skips_existing_temporary_name() {
        for replace in [false, true] {
            let dir = std::env::temp_dir().join(format!(
                "gvk-tmp-collision-{}-{}-{replace}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&dir).unwrap();
            let dst = dir.join("config.json");
            let stale = dir.join(format!(".gvk-{}-0.tmp", std::process::id()));
            fs::write(&stale, b"previous process").unwrap();
            let settings = Settings {
                game_dirs: vec![],
                target_lufs: -42.0,
                ..Settings::default()
            };
            let result = persist_numbered(&dst, &settings, replace, &AtomicU64::new(0));
            let preserved = fs::read(&stale).unwrap();
            let published = dst.is_file().then(|| load(&dst).unwrap().target_lufs);
            fs::remove_dir_all(dir).unwrap();
            assert_eq!(preserved, b"previous process");
            assert!(
                result.is_ok(),
                "first persistence attempt failed: {result:?}"
            );
            assert_eq!(published, Some(-42.0));
        }
    }
    #[test]
    fn legacy_rust_volume_floor_is_typed_and_round_trips() {
        let s = parse(r#"{"min_volume":"0.2","future_field":42}"#).unwrap();
        assert_eq!(s.min_volume, 0.2);
        assert_eq!(s.extra["future_field"], 42);
        assert!(!s.extra.contains_key("min_volume"));
        let encoded = serde_json::to_string(&s).unwrap();
        assert_eq!(parse(&encoded).unwrap(), s);
        assert_eq!(parse(r#"{"min_volume":0.9}"#).unwrap().min_volume, 0.5);
        assert_eq!(parse(r#"{"min_volume":"0.2"}"#).unwrap().min_volume, 0.2);
        assert_eq!(
            parse(r#"{"games":{},"min_volume":"invalid"}"#)
                .unwrap()
                .min_volume,
            DEFAULT_MIN_VOLUME
        );
        let defaults = serde_json::to_value(Settings::default()).unwrap();
        assert!(defaults.get("min_volume").is_none());
    }
    #[test]
    fn respect_explicit_or_disabled_dirs() {
        assert!(parse(r#"{"game_dirs":[]}"#).unwrap().game_dirs.is_empty());
        assert!(
            parse(r#"{"auto_detect_dirs":false}"#)
                .unwrap()
                .game_dirs
                .is_empty()
        );
        assert_eq!(
            parse(r#"{"game_dirs":["C:/Games"]}"#).unwrap().game_dirs,
            ["C:/Games"]
        );
    }
    #[test]
    fn audio_scope_is_opt_in_and_preserves_unknown_fields() {
        let mut s = parse(r#"{"game_dirs":[],"future":{"option":7}}"#).unwrap();
        assert!(!s.apply_to_all_audio_apps && !s.all_audio_apps_prompted);
        let old = parse(
            r#"{"game_dirs":[],"games":{"app.exe":{"all_audio_apps_only":true,"unknown":42}}}"#,
        )
        .unwrap();
        assert!(!old.games["app.exe"].enabled);
        assert_eq!(old.games["app.exe"].extra["unknown"], 42);
        s.all_audio_apps_prompted = true;
        for all in [false, true] {
            s.apply_to_all_audio_apps = all;
            let loaded = parse(&serde_json::to_string(&s).unwrap()).unwrap();
            assert_eq!(loaded.extra["future"]["option"], 7);
            assert_eq!(loaded, s);
        }
    }

    #[test]
    fn rust_display_options_round_trip() {
        let s = parse(
            r#"{"games":{},"game_dirs":[],"show_tooltips":false,"hide_ignored_sessions":true}"#,
        )
        .unwrap();
        assert!(!s.show_tooltips);
        assert!(s.hide_ignored);
        assert_eq!(parse(&serde_json::to_string(&s).unwrap()).unwrap(), s);
    }

    #[test]
    fn rust_onboarding_preserves_explicit_flags_and_legacy_setup() {
        assert!(!parse(r#"{"game_dirs":[]}"#).unwrap().level_setup_completed);
        assert!(
            parse(r#"{"game_dirs":[],"tutorial_completed":true}"#)
                .unwrap()
                .level_setup_completed
        );
        assert!(
            !parse(r#"{"game_dirs":[],"tutorial_completed":true,"level_setup_completed":false}"#)
                .unwrap()
                .level_setup_completed
        );
    }

    #[test]
    fn windows_paths() {
        assert_eq!(
            normalize_path(r" C:/Games//./A/../x.EXE "),
            r"c:\games\x.exe"
        );
        assert_eq!(normalize_path(r"\\NAS\games\..\x"), r"\\nas\games\x");
    }
    #[test]
    #[cfg(windows)]
    fn directory_lock_blocks_independent_handles_until_released() {
        let dir = fixture_dir("gvk-lock-test");
        let path = dir.join("config.json");
        let lock = lock_directory(&path).unwrap();
        assert!(lock_directory(&dir.join(".").join("config.json")).is_err());
        assert!(!path.exists());
        drop(lock);
        drop(lock_directory(&path).unwrap());
        fs::remove_file(dir.join(".settings.lock")).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn rejects_duplicate_json_properties_and_preserves_unknown_values() {
        for invalid in [
            r#"{"target_lufs":-34,"target_lufs":-40}"#,
            r#"{"games":{"a.exe":{"manual_volume":0.2},"a.exe":{"enabled":false}}}"#,
            r#"{"games":{"a.exe":{"enabled":true,"enabled":false}}}"#,
            r#"{"future":[{"x":true,"\u0078":null}]}"#,
        ] {
            assert!(parse(invalid).unwrap_err().contains(crate::i18n::tr(
                "JSON のプロパティが重複しています",
                "duplicate JSON property"
            )));
        }
        let value =
            serde_json::json!({"objects": [{"x":true}, {"x":null}], "items": ["text", -1, 3, 2.5]});
        let s = parse(&serde_json::json!({"future": &value}).to_string()).unwrap();
        assert_eq!(s.extra["future"], value);
    }

    #[test]
    fn default_exclusions_are_the_minimal_general_set() {
        let rules = Settings::default().exclude_exes;
        for name in [
            "discord.exe",
            "discordptb.exe",
            "discordcanary.exe",
            "discordbotclient.exe",
            "obs64.exe",
            "obs32.exe",
            "obs-browser-page.exe",
            "nvidia broadcast.exe",
            "nvidia overlay.exe",
            "audiodg.exe",
            "svchost.exe",
            "explorer.exe",
            "voicemeeter.exe",
            "voicemeeter_x64.exe",
            "voicemeeterpro.exe",
            "voicemeeterpro_x64.exe",
            "voicemeeter8.exe",
            "voicemeeter8x64.exe",
        ] {
            assert!(rules.iter().any(|r| r == name), "{name}");
        }
        assert_eq!(rules.len(), 18);
        for name in [
            "claude.exe",
            "chatgpt.exe",
            "antigravity ide.exe",
            "code.exe",
            "python.exe",
            "pythonw.exe",
            "vrcx.exe",
            "vrc friend connect.exe",
            "comet.exe",
            "prismlens.exe",
            "prismlenscore.exe",
            "lghub_agent.exe",
            "inzonehub.exe",
            "teamviewer.exe",
            "parsecd.exe",
            "chrome.exe",
            "spotify.exe",
            "steam.exe",
        ] {
            assert!(!rules.iter().any(|r| r == name), "{name}");
        }
    }

    #[test]
    fn saved_exclusions_survive_reload_without_default_replacement() {
        let dir = fixture_dir("gvk-saved-exclusions");
        let dest = dir.join("config.json");
        // 旧版の既定値と、利用者が追加した名前・フルパスを混在させる。
        let saved = [
            "chrome.exe",
            "claude.exe",
            "my tool.exe",
            r"C:\Apps\Custom.exe",
        ];
        fs::write(
            &dest,
            serde_json::json!({"exclude_exes": saved, "game_dirs": []}).to_string(),
        )
        .unwrap();
        let loaded = load(&dest).unwrap();
        assert_eq!(loaded.exclude_exes, saved);
        save(&dest, &loaded).unwrap();
        assert_eq!(load(&dest).unwrap().exclude_exes, saved);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unsupported_and_corrupt_settings_are_not_overwritten() {
        let dir = fixture_dir("gvk-unsupported-settings");
        let dest = dir.join("config.json");
        let s = Settings::default();
        for unsupported in [
            r#"{"games":{"a.exe":{"volume":0.2,"locked":true}}}"#,
            r#"{"games":{"a.exe":{"fixed_volume":0.4,"locked":null}}}"#,
            r#"{"measure_samples":60,"games":{}}"#,
        ] {
            fs::write(&dest, unsupported).unwrap();
            assert!(load(&dest).unwrap_err().contains(crate::i18n::tr(
                "未対応の設定形式",
                "Unsupported settings format"
            )));
            assert!(save(&dest, &s).unwrap_err().contains(crate::i18n::tr(
                "未対応の設定形式",
                "Unsupported settings format"
            )));
            assert_eq!(fs::read_to_string(&dest).unwrap(), unsupported);
            assert!(!backup_path(&dest).exists());
        }
        let duplicate_rust = r#"{"bypass":true,"bypass":false}"#;
        fs::write(&dest, duplicate_rust).unwrap();
        assert!(save(&dest, &s).unwrap_err().contains(crate::i18n::tr(
            "JSON のプロパティが重複しています",
            "duplicate JSON property"
        )));
        assert_eq!(fs::read(&dest).unwrap(), duplicate_rust.as_bytes());
        fs::write(&dest, "[").unwrap();
        assert!(load(&dest).is_err());
        assert!(save(&dest, &s).is_err());
        assert_eq!(fs::read_to_string(&dest).unwrap(), "[");
        fs::remove_dir_all(dir).unwrap();
    }
}
