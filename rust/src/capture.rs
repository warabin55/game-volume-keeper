//! Per-process WASAPI capture. Never fall back to a system output mix.
use std::{
    collections::HashSet,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{Arc, LazyLock, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::Audio::*,
        System::{
            Com::{
                BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
                StructuredStorage::PROPVARIANT,
            },
            Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject},
            Variant::VT_BLOB,
        },
    },
    core::{GUID, HRESULT, Interface, Ref, implement},
};

const RATE: u32 = 48_000;
const SURROUND: u32 = 0x63f;
const STEREO: u32 = 3;
type Result<T> = std::result::Result<T, String>;

#[derive(Default)]
struct Queue {
    received: Option<Instant>,
    pcm: Vec<f32>,
    gap: bool,
    mask: u32,
}

impl Queue {
    fn set_mask(&mut self, mask: u32) {
        if self.mask != mask {
            self.pcm.clear();
            self.mask = mask;
            self.gap = true;
        }
    }

    // The consumer supplies its empty buffer from the preceding read so that
    // capture can accumulate the next packets without copying the current batch.
    fn swap_pending(&mut self, pcm: &mut Vec<f32>) -> (u32, bool) {
        debug_assert!(pcm.is_empty());
        if !self.pcm.is_empty() {
            std::mem::swap(&mut self.pcm, pcm);
        }
        (self.mask, std::mem::take(&mut self.gap))
    }

    fn append(&mut self, samples: usize, data: Option<&[f32]>, gap: bool) {
        let limit = 2 * RATE as usize * self.mask.count_ones() as usize;
        if gap || self.pcm.len() + samples > limit {
            self.pcm.clear();
            self.gap = true;
        }
        if samples > limit {
            return;
        }
        let required = self.pcm.len() + samples;
        if required > self.pcm.capacity() {
            let capacity = (self.pcm.capacity() * 2).max(required).min(limit);
            self.pcm.reserve_exact(capacity - self.pcm.len());
        }
        match data {
            Some(pcm) => self.pcm.extend_from_slice(pcm),
            None => self.pcm.resize(self.pcm.len() + samples, 0.0),
        }
    }
}

/// Keep a PID reserved until its previous worker has left the driver,
/// including after cancellation. If Windows reused the PID in the meantime,
/// defer the new process as well: never overlap the two generations.
#[derive(Default)]
struct Workers(Mutex<HashSet<u32>>);

struct Reservation {
    pool: &'static Workers,
    pid: u32,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.pool
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.pid);
    }
}

impl Workers {
    fn spawn<W: FnOnce() -> Result<()> + Send + 'static>(
        &'static self,
        pid: u32,
        setup: impl FnOnce() -> Result<W>,
    ) -> Result<Option<thread::JoinHandle<Result<()>>>> {
        if !self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(pid) {
            return Ok(None);
        }
        let reservation = Reservation { pool: self, pid };
        let work = setup()?;
        thread::Builder::new()
            .name(format!("gvk-loopback-{pid}"))
            .spawn(move || {
                let _reservation = reservation;
                work()
            })
            .map(Some)
            .map_err(|e| e.to_string())
    }
}

static WORKERS: LazyLock<Workers> = LazyLock::new(Workers::default);

pub struct Capture {
    stop: Arc<OwnedHandle>,
    queue: Arc<Mutex<Queue>>,
    worker: Option<thread::JoinHandle<Result<()>>>,
    mask: u32,
    gap: bool,
}

impl Capture {
    /// Opening a stream is asynchronous; activation failures surface through read().
    pub fn new(pid: u32) -> Result<Option<Self>> {
        if pid == 0 || pid == std::process::id() {
            return Err(
                crate::i18n::tr("ゲームのプロセス ID が無効です", "Invalid game PID").into(),
            );
        }
        let mut resources = None;
        let Some(worker) = WORKERS.spawn(pid, || {
            let stop = Arc::new(event(true)?);
            let queue = Arc::new(Mutex::new(Queue {
                mask: SURROUND,
                gap: true,
                ..Default::default()
            }));
            let signal = stop.clone();
            let output = queue.clone();
            resources = Some((stop, queue));
            Ok(move || run(pid, &signal, &output))
        })?
        else {
            return Ok(None);
        };
        let (stop, queue) = resources.expect("setup ran before spawn");
        Ok(Some(Self {
            stop,
            queue,
            worker: Some(worker),
            mask: SURROUND,
            gap: true,
        }))
    }

    pub fn read_into(&mut self, pcm: &mut Vec<f32>) -> Result<Option<Instant>> {
        pcm.clear();
        if self.worker.as_ref().is_none_or(|w| w.is_finished()) {
            if let Some(worker) = self.worker.take() {
                worker.join().map_err(|_| {
                    crate::i18n::tr("WASAPI 処理が異常終了しました", "WASAPI worker panicked")
                })??;
            }
            return Err(
                crate::i18n::tr("WASAPI 処理が停止しました", "WASAPI worker stopped").into(),
            );
        }
        let mut queue = self.queue.lock().map_err(|_| {
            crate::i18n::tr("WASAPI キューを使用できません", "WASAPI queue unavailable")
        })?;
        let (mask, gap) = queue.swap_pending(pcm);
        self.mask = mask;
        self.gap |= gap;
        Ok(queue.received.take().filter(|_| !pcm.is_empty()))
    }
    pub fn sample_rate(&self) -> u32 {
        RATE
    }
    pub fn channels(&self) -> u16 {
        self.mask.count_ones() as u16
    }
    pub fn channel_mask(&self) -> u32 {
        self.mask
    }
    pub fn take_gap(&mut self) -> bool {
        std::mem::take(&mut self.gap)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // The worker owns its own handle reference during asynchronous teardown.
        // Never hold up the UI or mixer thread waiting for an audio driver.
        unsafe {
            let _ = SetEvent(raw(&self.stop));
        }
    }
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}
fn event(manual: bool) -> Result<OwnedHandle> {
    unsafe {
        let h = CreateEventW(None, manual, false, None).map_err(|e| e.to_string())?;
        Ok(OwnedHandle::from_raw_handle(h.0))
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Ready(mpsc::Sender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Ready_Impl {
    fn ActivateCompleted(
        &self,
        _: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        // Windows owns a COM reference; a late completion after timeout is harmless.
        let _ = self.0.send(());
        Ok(())
    }
}

fn activate(pid: u32) -> Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Ready(tx).into();
    // PROPVARIANT borrows the activation data, copied by Windows at invocation.
    // Do not PropVariantClear this stack-backed VT_BLOB.
    unsafe {
        let mut variant = std::mem::ManuallyDrop::new(PROPVARIANT::default());
        let body = &mut *variant.Anonymous.Anonymous;
        body.vt = VT_BLOB;
        body.Anonymous.blob = BLOB {
            cbSize: std::mem::size_of_val(&params) as u32,
            pBlobData: std::ptr::from_mut(&mut params).cast(),
        };
        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*variant),
            &handler,
        )
        .map_err(|e| format!("ActivateAudioInterfaceAsync: {e}"))?;
        rx.recv_timeout(Duration::from_secs(2)).map_err(|_| {
            crate::i18n::tr(
                "WASAPI ループバックの起動がタイムアウトしました",
                "WASAPI process loopback activation timed out",
            )
        })?;
        let mut status = HRESULT(0);
        let mut client = None;
        op.GetActivateResult(&mut status, &mut client)
            .map_err(|e| e.to_string())?;
        status
            .ok()
            .map_err(|e| crate::i18n::tf!("WASAPI 起動：{e}", "WASAPI activation: {e}"))?;
        client
            .ok_or(crate::i18n::tr(
                "WASAPI 音声クライアントを取得できません",
                "WASAPI returned no audio client",
            ))?
            .cast()
            .map_err(|e| e.to_string())
    }
}

fn format(mask: u32) -> WAVEFORMATEXTENSIBLE {
    let channels = mask.count_ones() as u16;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: 0xfffe,
            nChannels: channels,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 4 * u32::from(channels),
            nBlockAlign: channels * 4,
            wBitsPerSample: 32,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: 32,
        },
        dwChannelMask: mask,
        SubFormat: GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71),
    }
}

struct Stream {
    capture: IAudioCaptureClient,
    client: IAudioClient,
    channels: usize,
    started: bool,
}
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            if self.started {
                let _ = self.client.Stop();
            }
        }
    }
}
impl Stream {
    fn prepare(client: IAudioClient, mask: u32, signal: HANDLE) -> windows::core::Result<Self> {
        let fmt = format(mask);
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                0,
                0,
                &fmt.Format,
                None,
            )?;
            let capture = client.GetService::<IAudioCaptureClient>()?;
            client.SetEventHandle(signal)?;
            Ok(Self {
                capture,
                client,
                channels: mask.count_ones() as usize,
                started: false,
            })
        }
    }
    fn start(&mut self) -> windows::core::Result<()> {
        unsafe { self.client.Start()? };
        self.started = true;
        Ok(())
    }
    fn drain(&self, queue: &Mutex<Queue>) -> Result<()> {
        // Bound each pass so the stop event cannot be starved by an active driver.
        for _ in 0..128 {
            unsafe {
                if self
                    .capture
                    .GetNextPacketSize()
                    .map_err(|e| e.to_string())?
                    == 0
                {
                    break;
                }
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                // Timestamp on the producer, not when the engine drains its
                // queue. This bounds our queue latency, not WASAPI's backlog.
                let received = Instant::now();
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(|e| e.to_string())?;
                if frames == 0 {
                    break;
                }
                let samples = frames as usize * self.channels;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let gap = flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
                // Shared WASAPI float frames remain valid until ReleaseBuffer.
                let result = if !silent && (data.is_null() || !data.cast::<f32>().is_aligned()) {
                    Err(crate::i18n::tr(
                        "WASAPI PCM バッファが無効です",
                        "Invalid WASAPI PCM buffer",
                    ))
                } else {
                    let pcm = if silent {
                        None
                    } else {
                        Some(std::slice::from_raw_parts(data.cast::<f32>(), samples))
                    };
                    queue
                        .lock()
                        .map_err(|_| {
                            crate::i18n::tr(
                                "WASAPI キューを使用できません",
                                "WASAPI queue unavailable",
                            )
                        })
                        .map(|mut q| {
                            q.append(samples, pcm, gap);
                            q.received = Some(received);
                        })
                };
                self.capture
                    .ReleaseBuffer(frames)
                    .map_err(|e| e.to_string())?;
                result?;
            }
        }
        Ok(())
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}
/// Check cancellation at the boundaries of driver calls, which themselves
/// cannot be interrupted. In particular, do not retry a failed open after stop.
fn open_stream<C, S>(
    stopped: impl Fn() -> bool,
    mut activate: impl FnMut() -> Result<C>,
    mut prepare: impl FnMut(C, u32) -> Result<S>,
    mut start: impl FnMut(&mut S) -> Result<()>,
) -> Result<Option<(S, u32)>> {
    let mut first = None;
    for mask in [SURROUND, STEREO] {
        if stopped() {
            return Ok(None);
        }
        let client = activate();
        if stopped() {
            return Ok(None);
        }
        let prepared = prepare(client?, mask);
        if stopped() {
            return Ok(None);
        }
        let result = prepared.and_then(|mut stream| {
            start(&mut stream)?;
            Ok(stream)
        });
        if stopped() {
            return Ok(None);
        }
        match result {
            Ok(stream) => return Ok(Some((stream, mask))),
            Err(e) if mask == SURROUND => first = Some(e),
            Err(e) => {
                return Err(crate::i18n::tf!(
                    "7.1：{}、ステレオ：{e}",
                    "7.1: {}; stereo: {e}",
                    first.unwrap()
                ));
            }
        }
    }
    unreachable!()
}
fn run(pid: u32, stop: &OwnedHandle, queue: &Mutex<Queue>) -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(|e| e.to_string())?;
    }
    let _apartment = Apartment;
    let signal = event(false)?;
    let handles = [raw(stop), raw(&signal)];
    let stopped = || unsafe { WaitForSingleObject(handles[0], 0) } == WAIT_OBJECT_0;
    let Some((stream, mask)) = open_stream(
        stopped,
        || activate(pid),
        |client, mask| Stream::prepare(client, mask, handles[1]).map_err(|e| e.to_string()),
        |stream| stream.start().map_err(|e| e.to_string()),
    )?
    else {
        return Ok(());
    };
    if mask == STEREO {
        queue
            .lock()
            .map_err(|_| {
                crate::i18n::tr("WASAPI キューを使用できません", "WASAPI queue unavailable")
            })?
            .set_mask(STEREO);
    }
    loop {
        let ready = unsafe { WaitForMultipleObjects(&handles, false, 1000) };
        if ready == WAIT_OBJECT_0 {
            return Ok(());
        }
        if ready == WAIT_TIMEOUT {
            // Check for device invalidation even if audio stops signaling.
            // No queued packets is normal for an idle process.
            stream.drain(queue)?;
            continue;
        }
        if ready.0 != WAIT_OBJECT_0.0 + 1 {
            return Err(crate::i18n::tf!(
                "WASAPI イベントの待機に失敗しました（{ready:?}）",
                "WASAPI event wait failed ({ready:?})"
            ));
        }
        stream.drain(queue)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_does_not_retry_or_start_capture() {
        use std::cell::Cell;
        for cancel_at in [0, 1, 2] {
            let stopped = Cell::new(false);
            let activations = Cell::new(0);
            let starts = Cell::new(0);
            let opened = open_stream(
                || stopped.get(),
                || {
                    activations.set(activations.get() + 1);
                    stopped.set(cancel_at == 2 && activations.get() == 2);
                    Ok(())
                },
                |(), mask| {
                    if mask == SURROUND {
                        if cancel_at == 1 {
                            stopped.set(true);
                        }
                        Err("unsupported surround".into())
                    } else {
                        Ok(())
                    }
                },
                |()| {
                    starts.set(starts.get() + 1);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(activations.get(), if cancel_at == 1 { 1 } else { 2 });
            assert_eq!(starts.get(), usize::from(cancel_at == 0));
            assert_eq!(opened, (cancel_at == 0).then_some(((), STEREO)));
        }
    }
    #[test]
    fn formats_match_python() {
        for (mask, channels) in [(SURROUND, 8), (STEREO, 2)] {
            let fmt = format(mask);
            assert_eq!(std::mem::size_of_val(&fmt), 40);
            let f = fmt.Format;
            assert_eq!(
                (
                    f.nChannels,
                    f.nBlockAlign,
                    f.nSamplesPerSec,
                    f.wBitsPerSample,
                    fmt.dwChannelMask
                ),
                (channels, channels * 4, 48000, 32, mask)
            );
        }
    }
    #[test]
    fn stereo_fallback_reports_gap_after_initial_empty_read() {
        let mut q = Queue {
            mask: SURROUND,
            gap: true,
            ..Default::default()
        };
        let mut samples = Vec::new();
        assert_eq!(q.swap_pending(&mut samples), (SURROUND, true));
        assert!(samples.is_empty());

        q.append(8, Some(&[0.75; 8]), false);
        q.set_mask(STEREO);
        q.append(38_400, None, false);
        let (mask, gap) = q.swap_pending(&mut samples);
        assert_eq!((mask, gap), (STEREO, true));
        assert_eq!(samples.len(), 38_400);
        assert!(samples.iter().all(|&sample| sample == 0.0));
        let mut meter = crate::dsp::LoudnessMeter::new(RATE, 2, mask).unwrap();
        assert_eq!(meter.feed(&samples).len(), 1);
        samples.clear();
        assert_eq!(q.swap_pending(&mut samples), (STEREO, false));
        assert!(samples.is_empty());
    }

    #[test]
    fn repeated_reads_reuse_two_buffers_without_mixing_batches() {
        let mut q = Queue {
            mask: STEREO,
            ..Default::default()
        };
        let mut samples = Vec::new();
        let mut warmed = Vec::new();
        for n in 1..=6 {
            q.append(2, Some(&[n as f32, -0.25]), false);
            q.append(2, None, false);
            assert_eq!(q.swap_pending(&mut samples), (STEREO, false));
            assert_eq!(samples, [n as f32, -0.25, 0.0, 0.0]);
            let storage = (samples.as_ptr(), samples.capacity());
            if n <= 2 {
                warmed.push(storage);
            } else {
                assert_eq!(storage, warmed[(n - 1) % 2]);
            }
            samples.clear();
            assert_eq!(q.swap_pending(&mut samples), (STEREO, false));
            assert!(samples.is_empty());
            assert_eq!((samples.as_ptr(), samples.capacity()), storage);
        }
        assert_ne!(warmed[0].0, warmed[1].0);
    }

    #[test]
    fn discontinuity_silence_and_latency_limit() {
        let mut q = Queue {
            mask: STEREO,
            ..Default::default()
        };
        q.append(2, Some(&[-0.5, 0.25]), false);
        q.append(2, None, false);
        assert_eq!(q.pcm, [-0.5, 0.25, 0.0, 0.0]);
        q.append(2, None, true);
        assert!(std::mem::take(&mut q.gap));
        assert_eq!(q.pcm, [0.0, 0.0]);
        q.append(192_000, None, false);
        assert!(q.gap);
        assert_eq!(q.pcm.len(), 192_000);
        assert!(q.pcm.capacity() <= 192_000);
    }
    #[test]
    fn never_capture_system_or_self() {
        assert!(Capture::new(0).is_err());
        assert!(Capture::new(std::process::id()).is_err());
    }

    #[test]
    #[ignore = "requires a Windows host with process loopback support"]
    fn silent_stream_smoke() {
        // Exercise only this silent test harness, never a user's open application.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        }
        let _apartment = Apartment;
        let signal = event(false).unwrap();
        let pid = std::process::id();
        let (stream, _) = open_stream(
            || false,
            || activate(pid),
            |client, mask| Stream::prepare(client, mask, raw(&signal)).map_err(|e| e.to_string()),
            |stream| stream.start().map_err(|e| e.to_string()),
        )
        .unwrap()
        .unwrap();
        let queue = Mutex::new(Queue {
            mask: if stream.channels == 8 {
                SURROUND
            } else {
                STEREO
            },
            ..Default::default()
        });
        let _ = unsafe { WaitForSingleObject(raw(&signal), 200) };
        stream.drain(&queue).unwrap();
        eprintln!(
            "WASAPI process loopback opened: {} channels",
            stream.channels
        );
    }
}

#[cfg(test)]
mod worker_lifetime_tests {
    use super::*;

    #[test]
    fn cancelled_worker_holds_only_its_pid_until_driver_returns() {
        static POOL: LazyLock<Workers> = LazyLock::new(Workers::default);
        let (cancel, cancelled) = mpsc::channel();
        let (wait, stopped) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let worker = POOL
            .spawn(41, || {
                Ok(move || {
                    cancelled.recv_timeout(Duration::from_secs(2)).unwrap();
                    wait.send(()).unwrap();
                    released.recv_timeout(Duration::from_secs(2)).unwrap();
                    Ok(())
                })
            })
            .unwrap()
            .unwrap();
        cancel.send(()).unwrap();
        stopped.recv_timeout(Duration::from_secs(2)).unwrap();
        for _ in 0..32 {
            assert!(POOL.spawn(41, || Ok(|| Ok(()))).unwrap().is_none());
        }
        POOL.spawn(42, || Ok(|| Ok(())))
            .unwrap()
            .unwrap()
            .join()
            .unwrap()
            .unwrap();
        release.send(()).unwrap();
        worker.join().unwrap().unwrap();
        POOL.spawn(41, || Ok(|| Ok(())))
            .unwrap()
            .unwrap()
            .join()
            .unwrap()
            .unwrap();
    }
}
