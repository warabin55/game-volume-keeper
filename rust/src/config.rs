//! Rust settings have their own file. Python files are read only on explicit import.
#[path = "discovery.rs"]
mod discovery;
pub use discovery::discover_steam_game_dirs;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub target_lufs: f64,
    pub sample_count: usize,
    pub chat_factor: f32,
    pub bypass: bool,
    pub games: BTreeMap<String, GameSettings>,
    pub exclude_exes: Vec<String>,
    pub game_dirs: Vec<String>,
    pub auto_detect_dirs: bool,
    pub show_tooltips: bool,
    #[serde(rename = "hide_ignored_sessions", alias = "hide_ignored")]
    pub hide_ignored: bool,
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
            target_lufs: -34.5,
            sample_count: 60,
            chat_factor: 10f32.powf(-12. / 20.),
            bypass: false,
            games: BTreeMap::new(),
            exclude_exes: [
                "discord.exe",
                "discordptb.exe",
                "discordcanary.exe",
                "discordbotclient.exe",
                "obs64.exe",
                "obs32.exe",
                "obs-browser-page.exe",
                "chrome.exe",
                "msedge.exe",
                "msedgewebview2.exe",
                "firefox.exe",
                "brave.exe",
                "vivaldi.exe",
                "opera.exe",
                "comet.exe",
                "spotify.exe",
                "itunes.exe",
                "musicbee.exe",
                "foobar2000.exe",
                "vlc.exe",
                "mpv.exe",
                "voicemeeter.exe",
                "voicemeeterpro.exe",
                "voicemeeter8.exe",
                "voicemeeter8x64.exe",
                "prismlens.exe",
                "prismlenscore.exe",
                "nvidia broadcast.exe",
                "nvidia overlay.exe",
                "steam.exe",
                "steamwebhelper.exe",
                "explorer.exe",
                "audiodg.exe",
                "svchost.exe",
                "system",
                "python.exe",
                "pythonw.exe",
                "claude.exe",
                "chatgpt.exe",
                "antigravity ide.exe",
                "code.exe",
                "vrcx.exe",
                "vrc friend connect.exe",
                "teamviewer.exe",
                "anydesk.exe",
                "parsecd.exe",
                "mstsc.exe",
                "lghub_agent.exe",
                "inzonehub.exe",
                "xsoverlay.exe",
                "vrserver.exe",
                "vrmonitor.exe",
                "service.exe",
                "googleplaygamesservices.exe",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            game_dirs: Vec::new(),
            auto_detect_dirs: true,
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
    let path = path.trim().replace('/', "\\").to_lowercase();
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

fn validate(mut s: Settings) -> Result<Settings, String> {
    if !s.target_lufs.is_finite() || !s.chat_factor.is_finite() {
        return Err("Invalid level".into());
    }
    s.target_lufs = s.target_lufs.clamp(-60., -1.);
    s.chat_factor = s.chat_factor.clamp(0., 1.);
    s.sample_count = s.sample_count.clamp(10, 36000);
    s.game_dirs.retain(|v| !normalize_path(v).is_empty());
    s.exclude_exes
        .retain(|v| !v.trim().is_empty() && !v.contains('\0'));
    let games = std::mem::take(&mut s.games);
    for (key, mut g) in games {
        let key = normalize_path(&key);
        if key.is_empty() {
            return Err("Invalid game path".into());
        }
        for v in [g.fixed_volume, g.manual_volume].into_iter().flatten() {
            if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                return Err("Invalid game volume".into());
            }
        }
        if let Some(target) = &mut g.target_lufs {
            if !target.is_finite() {
                return Err("Invalid game target".into());
            }
            *target = target.clamp(-60., -1.);
        }
        if g.display_name.trim().is_empty() {
            g.display_name = key.rsplit('\\').next().unwrap_or_default().into();
        }
        if s.games.insert(key, g).is_some() {
            return Err("Duplicate game path".into());
        }
    }
    Ok(s)
}

fn decode_settings(raw: Value) -> Result<Settings, String> {
    let defaults = raw.get("game_dirs").is_none();
    let mut s: Settings = serde_json::from_value(raw).map_err(|e| e.to_string())?;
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
        return Err("Expected settings object".into());
    }
    let raw = serde_json::from_str::<Value>(data.trim_start_matches('\u{feff}'))
        .map_err(|e| e.to_string())?;
    let s = decode_settings(raw)?;
    if ["ignore_exes", "measure_samples", "chat_mode_duck_db"]
        .iter()
        .any(|k| s.extra.contains_key(*k))
    {
        return Err("Python settings require explicit import".into());
    }
    validate(s)
}

pub fn load(path: &Path) -> Result<Settings, String> {
    match fs::read_to_string(path) {
        Ok(data) => parse(&data),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            decode_settings(serde_json::json!({}))
        }
        Err(e) => Err(e.to_string()),
    }
}

pub fn save(path: &Path, settings: &Settings) -> Result<(), String> {
    // Do not silently overwrite a damaged file after a failed load.
    if path.try_exists().map_err(|e| e.to_string())? {
        load(path)?;
    }
    persist(path, settings, true)
}

fn persist(path: &Path, settings: &Settings, replace: bool) -> Result<(), String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().ok_or("Missing configuration directory")?;
    let bytes =
        serde_json::to_vec_pretty(&validate(settings.clone())?).map_err(|e| e.to_string())?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let tmp = parent.join(format!(
        ".gvk-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut f = fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
    let result = (|| {
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        // Both operations publish the complete file in one step. Hard-link creation
        // fails if a racing import or application has created the destination.
        if replace {
            fs::rename(&tmp, path)
        } else {
            fs::hard_link(&tmp, path)
        }
    })();
    if !replace || result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| e.to_string())
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
}

fn migrate(data: &str) -> Result<Settings, String> {
    let mut raw: Value =
        serde_json::from_str(data.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())?;
    let map = raw
        .as_object_mut()
        .ok_or("Expected Python settings object")?;
    if ![
        "games",
        "measure_samples",
        "ignore_exes",
        "chat_mode_duck_db",
    ]
    .iter()
    .any(|k| map.contains_key(*k))
    {
        return Err("Not a GameVolumeKeeper settings file".into());
    }
    if let Some(v) = map.remove("measure_samples").as_ref().and_then(number) {
        map.insert(
            "sample_count".into(),
            Value::from(v.clamp(10., 36000.) as usize),
        );
    }
    if let Some(v) = map.remove("chat_mode_duck_db").as_ref().and_then(number) {
        map.insert(
            "chat_factor".into(),
            Value::from(10f64.powf(v.clamp(-36., -1.) / 20.)),
        );
    }
    if let Some(v) = map.remove("ignore_exes") {
        map.insert("exclude_exes".into(), v);
    }
    if let Some(v) = map.remove("target_lufs").as_ref().and_then(number) {
        map.insert("target_lufs".into(), Value::from(v));
    }
    let games = map.remove("games").unwrap_or_else(|| serde_json::json!({}));
    let mut s = decode_settings(raw)?;
    for (key, v) in games.as_object().ok_or("Invalid Python games")? {
        if !v.is_object() {
            continue;
        }
        let path = normalize_path(
            v["exe_path"]
                .as_str()
                .filter(|p| !p.trim().is_empty())
                .unwrap_or(key),
        );
        if path.is_empty() {
            continue;
        }
        let mut fields = v.clone();
        fields["measured_lufs"] = Value::Null;
        let mut g: GameSettings = serde_json::from_value(fields).map_err(|e| e.to_string())?;
        let volume = number(&v["volume"]).map(|n| n.clamp(0.005, 1.) as f32);
        g.measured_lufs = volume.and_then(|_| number(&v["measured_lufs"]));
        g.manual_volume = None;
        g.fixed_volume = None;
        if v["locked"] == true {
            g.manual_volume = volume;
        } else if g.measured_lufs.is_some() {
            g.fixed_volume = volume;
        }
        for field in ["locked", "volume", "exe_path"] {
            g.extra.remove(field);
        }
        if s.games.insert(path, g).is_some() {
            return Err("Duplicate Python game path".into());
        }
    }
    validate(s)
}

pub fn import_python(from: &Path, to: &Path) -> Result<(), String> {
    if to.try_exists().map_err(|e| e.to_string())? {
        return Err("Destination already exists".into());
    }
    let data = fs::read_to_string(from).map_err(|e| e.to_string())?;
    persist(to, &migrate(&data)?, false)
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn migrate_display_options() {
        let s = migrate(
            r#"{"games":{},"game_dirs":[],"show_tooltips":false,"hide_ignored_sessions":true}"#,
        )
        .unwrap();
        assert!(!s.show_tooltips);
        assert!(s.hide_ignored);
        assert_eq!(parse(&serde_json::to_string(&s).unwrap()).unwrap(), s);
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
    fn python_volume_ownership() {
        let s=migrate(r#"{"measure_samples":42,"ignore_exes":["a"],"target_lufs":-70,"chat_mode_duck_db":-20,"future":8,"games":{"A":{"volume":0.3,"locked":true,"future":7},"B":{"volume":0.4,"measured_lufs":-17},"C":{"volume":"NaN","locked":true},"D":{"volume":1.0}}}"#).unwrap();
        assert_eq!(s.target_lufs, -60.);
        assert_eq!(s.sample_count, 42);
        assert_eq!(s.chat_factor, 0.1);
        assert_eq!(s.exclude_exes, ["a"]);
        assert_eq!(s.games["a"].manual_volume, Some(0.3));
        assert_eq!(s.games["b"].fixed_volume, Some(0.4));
        assert_eq!(s.games["c"].manual_volume, None);
        assert_eq!(s.games["d"].fixed_volume, None);
        let again = parse(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(again.extra["future"], 8);
        assert_eq!(again.games["a"].extra["future"], 7);
    }
    #[test]
    fn isolated_migration_and_corruption_guard() {
        let dir = std::env::temp_dir().join(format!(
            "gvk-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let source = dir.join("python.json");
        let dest = dir.join("rust.json");
        let data = r#"{"games":{}}"#;
        fs::write(&source, data).unwrap();
        import_python(&source, &dest).unwrap();
        assert!(import_python(&source, &dest).is_err());
        assert_eq!(fs::read_to_string(&source).unwrap(), data);
        let mut s = load(&dest).unwrap();
        s.bypass = true;
        save(&dest, &s).unwrap();
        assert!(load(&dest).unwrap().bypass);
        fs::write(&dest, "[").unwrap();
        assert!(load(&dest).is_err());
        assert!(save(&dest, &s).is_err());
        assert_eq!(fs::read_to_string(&dest).unwrap(), "[");
        fs::remove_file(source).unwrap();
        fs::remove_file(dest).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
