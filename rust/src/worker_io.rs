//! Keep potentially slow filesystem I/O off the audio control loop.
use crate::config::{self, Settings};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread::{self, JoinHandle},
};

type SaveResult = Result<(), String>;

/// One save can be in flight. While it runs, the controller keeps its dirty flag
/// and submits its latest snapshot after the result is consumed.
pub(super) struct ConfigWriter {
    input: Sender<Settings>,
    output: Receiver<SaveResult>,
    worker: JoinHandle<()>,
    busy: bool,
}

impl ConfigWriter {
    pub(super) fn start(path: PathBuf) -> Result<Self, String> {
        Self::spawn(move |settings| config::save(&path, settings))
    }

    fn spawn(
        mut save: impl FnMut(&Settings) -> SaveResult + Send + 'static,
    ) -> Result<Self, String> {
        let (input, requests) = mpsc::channel::<Settings>();
        let (answers, output) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("gvk-config-writer".into())
            .spawn(move || {
                while let Ok(settings) = requests.recv() {
                    if answers.send(save(&settings)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            input,
            output,
            worker,
            busy: false,
        })
    }

    pub(super) fn submit(&mut self, settings: &Settings) -> Result<bool, String> {
        if self.busy {
            return Ok(false);
        }
        self.input
            .send(settings.clone())
            .map_err(|_| "設定の保存処理が停止しました".to_owned())?;
        self.busy = true;
        Ok(true)
    }

    pub(super) fn poll(&mut self) -> Option<SaveResult> {
        if !self.busy {
            return None;
        }
        let result = match self.output.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("設定の保存処理が停止しました".into()),
        };
        self.busy = false;
        Some(result)
    }

    /// Join before the caller writes the latest unsaved state synchronously.
    pub(super) fn finish(self) -> SaveResult {
        let Self {
            input,
            output,
            worker,
            busy,
        } = self;
        drop(input);
        worker.join().map_err(|_| "設定の保存処理が停止しました")?;
        if busy {
            output
                .recv()
                .map_err(|_| "設定の保存結果を取得できませんでした")?
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
pub(super) struct SteamDiscovery {
    worker: Option<JoinHandle<Vec<String>>>,
}

impl SteamDiscovery {
    pub(super) fn is_running(&self) -> bool {
        self.worker.is_some()
    }
    pub(super) fn request(&mut self) -> Result<(), String> {
        if self.worker.is_none() {
            self.worker = Some(
                thread::Builder::new()
                    .name("gvk-steam-discovery".into())
                    .spawn(config::discover_steam_game_dirs)
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(())
    }

    pub(super) fn poll(&mut self) -> Option<Result<Vec<String>, String>> {
        if !self.worker.as_ref()?.is_finished() {
            return None;
        }
        Some(
            self.worker
                .take()?
                .join()
                .map_err(|_| "Steam ライブラリの検索に失敗しました".into()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_one_snapshot_at_a_time_and_finishes_the_pending_save() {
        let (started_tx, started_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        let mut writer = ConfigWriter::spawn(move |settings| {
            started_tx.send(settings.target_lufs).unwrap();
            finish_rx.recv().unwrap()
        })
        .unwrap();
        let mut settings = Settings::default();
        assert!(writer.submit(&settings).unwrap());
        assert_eq!(started_rx.recv().unwrap(), settings.target_lufs);
        settings.target_lufs = -45.;
        assert!(!writer.submit(&settings).unwrap());
        assert!(writer.poll().is_none());
        finish_tx.send(Err("disk unavailable".into())).unwrap();
        assert_eq!(writer.finish(), Err("disk unavailable".into()));
        assert!(started_rx.try_recv().is_err());
    }
}
