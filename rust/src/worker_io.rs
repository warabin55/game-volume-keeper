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
    input: Sender<(Settings, bool)>,
    output: Receiver<SaveResult>,
    worker: JoinHandle<()>,
    busy: bool,
}

impl ConfigWriter {
    pub(super) fn start(path: PathBuf) -> Result<Self, String> {
        Self::spawn(move |settings| config::save(&path, settings))
    }

    pub(super) fn spawn(
        mut save: impl FnMut(&Settings) -> SaveResult + Send + 'static,
    ) -> Result<Self, String> {
        let (input, requests) = mpsc::channel::<(Settings, bool)>();
        let (answers, output) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("gvk-config-writer".into())
            .spawn(move || {
                let mut previous_ok = false;
                while let Ok((settings, retry_only)) = requests.recv() {
                    let result = if retry_only && previous_ok {
                        Ok(())
                    } else {
                        save(&settings)
                    };
                    previous_ok = result.is_ok();
                    if answers.send(result).is_err() {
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
        self.input.send((settings.clone(), false)).map_err(|_| {
            crate::i18n::tr(
                "設定の保存処理が停止しました",
                "The settings writer stopped",
            )
            .to_owned()
        })?;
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
            Err(TryRecvError::Disconnected) => Err(crate::i18n::tr(
                "設定の保存処理が停止しました",
                "The settings writer stopped",
            )
            .into()),
        };
        self.busy = false;
        Some(result)
    }

    /// Queue the latest snapshot before other shutdown I/O. The writer serializes
    /// it behind any in-flight save, and reports the final snapshot's outcome.
    pub(super) fn enqueue_final(self, settings: &Settings, dirty: bool) -> FinalWrite {
        let Self {
            input,
            output,
            worker,
            busy,
        } = self;
        let mut responses = usize::from(busy);
        let submission = if dirty || busy {
            input
                .send((settings.clone(), !dirty))
                .map(|()| responses += 1)
                .map_err(|_| {
                    crate::i18n::tr(
                        "設定の保存処理が停止しました",
                        "The settings writer stopped",
                    )
                    .to_owned()
                })
        } else {
            Ok(())
        };
        FinalWrite {
            input,
            output,
            worker,
            responses,
            submission,
        }
    }

    #[cfg(test)]
    pub(super) fn finish(self) -> SaveResult {
        let Self {
            input,
            output,
            worker,
            busy,
        } = self;
        drop(input);
        worker.join().map_err(|_| {
            crate::i18n::tr(
                "設定の保存処理が停止しました",
                "The settings writer stopped",
            )
        })?;
        if busy {
            output.recv().map_err(|_| {
                crate::i18n::tr(
                    "設定の保存結果を取得できませんでした",
                    "Could not confirm that settings were saved",
                )
            })?
        } else {
            Ok(())
        }
    }
}

pub(super) struct FinalWrite {
    input: Sender<(Settings, bool)>,
    output: Receiver<SaveResult>,
    worker: JoinHandle<()>,
    responses: usize,
    submission: SaveResult,
}

impl FinalWrite {
    pub(super) fn finish(mut self, after_restore: Option<&Settings>) -> SaveResult {
        // The fresh mixer scan can discover games or observe an external volume
        // change. Serialize any such changes after the pre-restore snapshot.
        if let Some(settings) = after_restore {
            self.submission = self
                .input
                .send((settings.clone(), false))
                .map(|()| self.responses += 1)
                .map_err(|_| {
                    crate::i18n::tr(
                        "設定の保存処理が停止しました",
                        "The settings writer stopped",
                    )
                    .to_owned()
                });
        }
        drop(self.input);
        self.worker.join().map_err(|_| {
            crate::i18n::tr(
                "設定の保存処理が停止しました",
                "The settings writer stopped",
            )
            .to_owned()
        })?;
        self.submission?;
        let mut result = Ok(());
        for _ in 0..self.responses {
            result = self.output.recv().map_err(|_| {
                crate::i18n::tr(
                    "設定の保存結果を取得できませんでした",
                    "Could not confirm that settings were saved",
                )
                .to_owned()
            })?;
        }
        result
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

#[cfg(test)]
mod terminal_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn latest_snapshot_runs_while_caller_is_busy_restoring() {
        for (first, last, expected) in [
            (Err("first failed".to_owned()), Ok(()), Ok(())),
            (
                Ok(()),
                Err("last failed".to_owned()),
                Err("last failed".to_owned()),
            ),
        ] {
            let (observed_tx, observed_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let mut writer = ConfigWriter::spawn(move |settings| {
                observed_tx.send(settings.target_lufs).unwrap();
                release_rx.recv_timeout(Duration::from_secs(5)).unwrap()
            })
            .unwrap();
            let mut settings = Settings {
                target_lufs: -35.,
                ..Default::default()
            };
            assert!(writer.submit(&settings).unwrap());
            assert_eq!(
                observed_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                -35.
            );
            settings.target_lufs = -45.;
            let final_write = writer.enqueue_final(&settings, true);
            release_tx.send(first).unwrap();
            assert_eq!(
                observed_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                -45.
            );
            release_tx.send(last).unwrap();
            assert_eq!(final_write.finish(None), expected);
        }
    }

    #[test]
    fn clean_snapshot_retries_only_if_in_flight_save_failed() {
        for fail_first in [false, true] {
            let (observed_tx, observed_rx) = mpsc::channel();
            let mut count = 0;
            let mut writer = ConfigWriter::spawn(move |_| {
                count += 1;
                observed_tx.send(count).unwrap();
                if count == 1 && fail_first {
                    Err("initial failure".into())
                } else {
                    Ok(())
                }
            })
            .unwrap();
            let settings = Settings::default();
            assert!(writer.submit(&settings).unwrap());
            assert_eq!(writer.enqueue_final(&settings, false).finish(None), Ok(()));
            assert_eq!(observed_rx.iter().count(), if fail_first { 2 } else { 1 });
        }
    }
}
