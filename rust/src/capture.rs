//! Per-process WASAPI capture. Never fall back to a system output mix.
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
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
    pcm: Vec<f32>,
    gap: bool,
    mask: u32,
}

impl Queue {
    fn append(&mut self, samples: usize, data: Option<&[f32]>, gap: bool) {
        let limit = 2 * RATE as usize * self.mask.count_ones() as usize;
        if gap || self.pcm.len() + samples > limit {
            self.pcm.clear();
            self.gap = true;
        }
        if samples > limit {
            return;
        }
        match data {
            Some(pcm) => self.pcm.extend_from_slice(pcm),
            None => self.pcm.resize(self.pcm.len() + samples, 0.0),
        }
    }
}

pub struct Capture {
    stop: Arc<OwnedHandle>,
    queue: Arc<Mutex<Queue>>,
    worker: Option<thread::JoinHandle<Result<()>>>,
    mask: u32,
    gap: bool,
}

impl Capture {
    /// Opening a stream is asynchronous; activation failures surface through read().
    pub fn new(pid: u32) -> Result<Self> {
        if pid == 0 || pid == std::process::id() {
            return Err("Invalid game PID".into());
        }
        let stop = Arc::new(event(true)?);
        let queue = Arc::new(Mutex::new(Queue {
            mask: SURROUND,
            gap: true,
            ..Default::default()
        }));
        let signal = stop.clone();
        let output = queue.clone();
        let worker = thread::Builder::new()
            .name(format!("gvk-loopback-{pid}"))
            .spawn(move || run(pid, &signal, &output))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            stop,
            queue,
            worker: Some(worker),
            mask: SURROUND,
            gap: true,
        })
    }

    pub fn read(&mut self) -> Result<Vec<f32>> {
        if self.worker.as_ref().is_none_or(|w| w.is_finished()) {
            if let Some(worker) = self.worker.take() {
                worker.join().map_err(|_| "WASAPI worker panicked")??;
            }
            return Err("WASAPI worker stopped".into());
        }
        let mut queue = self.queue.lock().map_err(|_| "WASAPI queue unavailable")?;
        self.mask = queue.mask;
        self.gap |= std::mem::take(&mut queue.gap);
        Ok(std::mem::take(&mut queue.pcm))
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
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| "WASAPI process loopback activation timed out")?;
        let mut status = HRESULT(0);
        let mut client = None;
        op.GetActivateResult(&mut status, &mut client)
            .map_err(|e| e.to_string())?;
        status.ok().map_err(|e| format!("WASAPI activation: {e}"))?;
        client
            .ok_or("WASAPI returned no audio client")?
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
}
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
impl Stream {
    fn open(client: IAudioClient, mask: u32, signal: HANDLE) -> windows::core::Result<Self> {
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
            client.Start()?;
            Ok(Self {
                capture,
                client,
                channels: mask.count_ones() as usize,
            })
        }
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
                    Err("Invalid WASAPI PCM buffer")
                } else {
                    let pcm = if silent {
                        None
                    } else {
                        Some(std::slice::from_raw_parts(data.cast::<f32>(), samples))
                    };
                    queue
                        .lock()
                        .map_err(|_| "WASAPI queue unavailable")
                        .map(|mut q| q.append(samples, pcm, gap))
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
fn run(pid: u32, stop: &OwnedHandle, queue: &Mutex<Queue>) -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(|e| e.to_string())?;
    }
    let _apartment = Apartment;
    let signal = event(false)?;
    let handles = [raw(stop), raw(&signal)];
    let client = activate(pid)?;
    if unsafe { WaitForSingleObject(handles[0], 0) } == WAIT_OBJECT_0 {
        return Ok(());
    }
    let stream = match Stream::open(client, SURROUND, handles[1]) {
        Ok(stream) => stream,
        Err(first) => {
            let stream = Stream::open(activate(pid)?, STEREO, handles[1])
                .map_err(|e| format!("7.1: {first}; stereo: {e}"))?;
            queue.lock().map_err(|_| "WASAPI queue unavailable")?.mask = STEREO;
            stream
        }
    };
    loop {
        let ready = unsafe { WaitForMultipleObjects(&handles, false, 1000) };
        if ready == WAIT_OBJECT_0 {
            return Ok(());
        }
        if ready == WAIT_TIMEOUT {
            continue;
        }
        if ready.0 != WAIT_OBJECT_0.0 + 1 {
            return Err(format!("WASAPI event wait failed ({ready:?})"));
        }
        stream.drain(queue)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let client = activate(pid).unwrap();
        let stream = Stream::open(client, SURROUND, raw(&signal))
            .or_else(|_| Stream::open(activate(pid).unwrap(), STEREO, raw(&signal)))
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
