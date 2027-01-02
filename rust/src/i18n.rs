//! 表示言語だけを共有し、設定ファイルにはユーザーの選択を保存する。
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LanguagePreference {
    #[default]
    Auto,
    Ja,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Ja,
    En,
}

pub fn resolve_from_lang_id(pref: LanguagePreference, id: u16) -> Language {
    match pref {
        LanguagePreference::Ja => Language::Ja,
        LanguagePreference::Auto if id & 0x03ff == 0x11 => Language::Ja,
        _ => Language::En,
    }
}

#[cfg(not(test))]
static ENGLISH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
// 並列テストで別の描画テストの言語を変えない。
#[cfg(test)]
thread_local! { static ENGLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

#[cfg(windows)]
pub fn apply(pref: LanguagePreference) {
    let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    let en = resolve_from_lang_id(pref, id) == Language::En;
    #[cfg(not(test))]
    ENGLISH.store(en, std::sync::atomic::Ordering::Relaxed);
    #[cfg(test)]
    ENGLISH.set(en);
}

pub fn english() -> bool {
    #[cfg(not(test))]
    {
        ENGLISH.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(test)]
    {
        ENGLISH.get()
    }
}

pub fn tr<'a>(ja: &'a str, en: &'a str) -> &'a str {
    if english() { en } else { ja }
}

// 両言語の書式と引数をコンパイル時に検査する。
macro_rules! tf {
    ($ja:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        if $crate::i18n::english() { format!($en $(, $arg)*) } else { format!($ja $(, $arg)*) }
    };
}
pub(crate) use tf;

// 計測中や履歴の状態はエンジン内で固定し、表示時に翻訳する。
// アプリ名やパスなどのユーザーデータは変換しない。
pub fn message(value: &str) -> &str {
    if !english() {
        return value;
    }
    match value {
        "再計測するには、ゲーム音量を0%より上げてください" => {
            "Raise game volume above 0% to remeasure"
        }
        "再計測できる対象ゲームの音声がありません" => {
            "No eligible game audio to remeasure"
        }
        "再計測できません（自動制御が停止中）" => {
            "Cannot remeasure while automatic control is paused"
        }
        "再生先の状態を確認できません。少し待ってやり直してください" => {
            "Cannot verify the output. Try again shortly."
        }
        "複数の再生先で音が出ています。再計測する再生先だけ残してください" => {
            "Multiple outputs active. Keep only the one you want to measure."
        }
        "目標音量に合わせて調整" => "Adjusted to target",
        "再計測を中止しました（目標音量が変更されました）" => {
            "Remeasurement canceled because the target changed"
        }
        "基準にするには、ゲーム音量を0%より上げてください" => {
            "Raise game volume above 0% to use it as the target"
        }
        "ドライブや共有のルートではなく、ゲーム用のフォルダーを指定してください" => {
            "Choose a game folder inside the drive or network share."
        }
        "この再生セッションは再計測中です" => "Already remeasuring this session",
        "再計測を予約しました。実行中の計測が終わり次第開始します" => {
            "Queued. Remeasurement starts after the current measurement."
        }
        "この再生セッションは再計測を予約済みです" => {
            "This session is already queued"
        }
        "再計測の予約がいっぱいです。完了後にやり直してください" => {
            "Queue full. Try again after measurement."
        }
        "予約した再計測を中止しました（音声セッションを確認できません）" => {
            "Queued measurement canceled. Session unavailable."
        }
        "現在はミュートを変更できません" => "Cannot change mute right now",
        "再生セッションを確認できません。選び直してください" => {
            "Session unavailable. Select it again."
        }
        "ミュート状態が変わったため操作しませんでした" => {
            "Mute state changed. Skipped."
        }
        "ミュートしました" => "Muted",
        "選んだ出力のミュートを一時解除しました" => {
            "Selected output temporarily unmuted"
        }
        "ミュートを解除しました" => "Unmuted",
        "ミュートを変更できませんでした" => "Could not change mute",
        "前面のゲームから再計測できる音声がありません" => {
            "No eligible audio from the active game"
        }
        "この再生セッションは終了しました" => "This audio session has ended",
        "再計測を取り消しました" => "Remeasurement canceled",
        "初回計測を取り消しました" => "Initial measurement canceled",
        "先にこの再生セッションを計測してください" => {
            "Measure this session first"
        }
        "音量を反映しませんでした（バイパスに切り替え）" => {
            "Bypass enabled. Volume unchanged."
        }
        "先にゲーム音を計測してください" => "Measure game audio first",
        "手動で設定" => "Set manually",
        "調整中の再生セッションを確認できません" => {
            "Cannot find the session being adjusted"
        }
        "再計測を中止しました（音声セッションが終了）" => {
            "Remeasurement canceled. Session ended."
        }
        "再計測中止（音声セッションが終了）" => "Session ended",
        "音量を反映できませんでした（音声セッションが終了）" => {
            "Session ended before volume could be applied"
        }
        "再計測を中止しました（Windows 音量ミキサーで変更）" => {
            "Remeasurement canceled. Windows mixer changed."
        }
        "音量を反映しませんでした（Windows 音量ミキサーで変更）" => {
            "Windows mixer changed. Volume left as is."
        }
        "Windows 音量ミキサーで変更" => "Changed in mixer",
        "調整前に戻して固定" => "Restored and locked",
        "音量を反映しませんでした（再生セッションの状態が変更されました）" => {
            "Session changed. Volume left as is."
        }
        "音量を反映できませんでした。再試行します" => {
            "Could not apply volume. Retrying."
        }
        "音量を反映できませんでした（反映待ちの時間切れ）" => {
            "Timed out applying volume"
        }
        "再計測を中止しました（バイパス中に制限時間に達しました）" => {
            "Remeasurement timed out during bypass"
        }
        "再計測を中止しました（制限時間内に音声を計測できませんでした）" => {
            "Remeasurement timed out waiting for audio"
        }
        "計測完了" => "Measured",
        "初回計測を中止しました（時間切れ）" => "Initial measurement timed out",
        "再計測を中止しました（同じゲームが複数の再生先を使用中）" => {
            "Remeasurement canceled. Game has multiple outputs."
        }
        "計測完了・音量を反映中" => "Measured · Applying",
        "再計測一時停止（バイパス中も制限時間は進みます）" => {
            "Paused (timer still running)"
        }
        "再計測待ち（音声待ち）" => "Waiting for audio",
        "この再生セッションを再計測中" => "Remeasuring session",
        "この再生セッションの音量を固定" => "Session volume locked",
        "Windows のミキサー設定を優先" => "Using mixer volume",
        "再計測待ち（音声取得を再試行）" => "Retrying capture",
        "再計測中" => "Remeasuring",
        "再計測完了（この再生セッションのみ）" => "Remeasured · Session only",
        "再計測完了（ゲームの記憶音量に保存）" => "Remeasured · Saved",
        "Windows 音量ミキサーが更新されたため変更を見送りました" => {
            "Windows mixer changed. Adjustment skipped."
        }
        "新しい音声サンプルを待っています" => "Waiting for new audio samples",
        "音声セッションの再生待ち" => "Waiting for playback",
        _ => value,
    }
}

#[test]
fn display_language_and_legacy_settings() {
    use LanguagePreference::*;
    for id in [0x0411, 0x0811, 0x0011] {
        assert_eq!(resolve_from_lang_id(Auto, id), Language::Ja);
        assert_eq!(resolve_from_lang_id(En, id), Language::En);
    }
    for id in [0x0409, 0x040c, 0] {
        assert_eq!(resolve_from_lang_id(Auto, id), Language::En);
        assert_eq!(resolve_from_lang_id(Ja, id), Language::Ja);
    }
    let legacy: crate::config::Settings = serde_json::from_str("{}").unwrap();
    assert_eq!(legacy.language, Auto);
    for (pref, code) in [(Auto, "auto"), (Ja, "ja"), (En, "en")] {
        assert_eq!(serde_json::to_value(pref).unwrap(), code);
        assert_eq!(
            serde_json::from_value::<LanguagePreference>(code.into()).unwrap(),
            pref
        );
    }
}
