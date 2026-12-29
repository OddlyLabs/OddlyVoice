// Modified by OddlyLabs in 2026. See THIRD_PARTY_NOTICES.md for upstream provenance.
use crate::{Audio, AudioFrame};
use anyhow::{Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait};
mod framing;
#[cfg(test)]
use framing::to_i16;
pub use framing::{FRAME, Framer, level};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
#[cfg(test)]
use tokio::sync::mpsc;

#[cfg(target_os = "macos")]
mod core_audio;
#[cfg(any(test, target_os = "macos"))]
mod inventory;
#[cfg(target_os = "macos")]
pub use core_audio::{microphones, watch_microphones};

static MIC_WATCH_STOP: AtomicBool = AtomicBool::new(false);

/// 通知后台麦克风监听线程尽快退出
pub fn stop_watch_microphones() {
    MIC_WATCH_STOP.store(true, Ordering::Release);
}

#[cfg(not(target_os = "macos"))]
pub fn microphones() -> Vec<String> {
    let Ok(inputs) = cpal::default_host().input_devices() else {
        return vec![];
    };
    inputs.flat_map(|input| input.name()).collect()
}

// On macOS querying capabilities can activate Bluetooth. Check the label first.
#[cfg(any(test, target_os = "macos"))]
fn matching_input<T>(
    devices: impl IntoIterator<Item = T>,
    requested: &str,
    label: impl Fn(&T) -> Option<String>,
    mut ready: impl FnMut(&T) -> bool,
) -> Option<T> {
    devices
        .into_iter()
        .find(|candidate| label(candidate).is_some_and(|s| s == requested) && ready(candidate))
}

fn resolve_input(requested: &str) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if !requested.is_empty() {
        #[cfg(target_os = "macos")]
        let choice = host.devices().ok().and_then(|all| {
            matching_input(
                all,
                requested,
                |d| d.name().ok(),
                |d| {
                    d.supported_input_configs()
                        .is_ok_and(|mut cs| cs.any(|c| c.channels() != 0))
                },
            )
        });
        #[cfg(not(target_os = "macos"))]
        let choice = host
            .input_devices()
            .ok()
            .and_then(|mut inputs| inputs.find(|input| input.name().is_ok_and(|n| n == requested)));
        if let Some(device) = choice {
            return Ok(device);
        }
    }
    host.default_input_device()
        .ok_or_else(|| anyhow!("没有可用的麦克风"))
}

#[cfg(not(target_os = "macos"))]
fn microphone_notifier(publish: impl Fn(Vec<String>)) -> impl FnMut() {
    let mut last = None;
    move || {
        let primary = cpal::default_host()
            .default_input_device()
            .and_then(|mic| mic.name().ok());
        let observed = (primary, microphones());
        if last.as_ref() == Some(&observed) {
            return;
        }
        publish(observed.1.clone());
        last = Some(observed);
    }
}

/// Windows 端采用 WASAPI `IMMNotificationClient` 事件驱动监听音频设备热插拔与默认设备切换，
/// 彻底消除每 5 秒轮询唤醒 CPU 的空载功耗；回调注册失败时优雅降级为低频可取消轮询。
#[cfg(windows)]
pub fn watch_microphones(on_change: impl Fn(Vec<String>) + Send + 'static) {
    use std::sync::mpsc as std_mpsc;
    use std::time::Duration;
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::Media::Audio::{
        DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
        IMMNotificationClient_Impl, MMDeviceEnumerator,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };
    use windows_core::{PCWSTR, implement};

    #[implement(IMMNotificationClient)]
    struct MicNotify {
        tx: std_mpsc::SyncSender<()>,
    }

    impl IMMNotificationClient_Impl for MicNotify_Impl {
        fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows_core::Result<()> {
            let _ = self.tx.try_send(());
            Ok(())
        }
        fn OnDeviceAdded(&self, _: &PCWSTR) -> windows_core::Result<()> {
            let _ = self.tx.try_send(());
            Ok(())
        }
        fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows_core::Result<()> {
            let _ = self.tx.try_send(());
            Ok(())
        }
        fn OnDefaultDeviceChanged(
            &self,
            _: EDataFlow,
            _: ERole,
            _: &PCWSTR,
        ) -> windows_core::Result<()> {
            let _ = self.tx.try_send(());
            Ok(())
        }
        fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows_core::Result<()> {
            Ok(())
        }
    }

    MIC_WATCH_STOP.store(false, Ordering::Release);
    let _ = std::thread::Builder::new()
        .name("oddlyvoice-mic-watch".into())
        .spawn(move || {
            let (tx, rx) = std_mpsc::sync_channel::<()>(1);
            let mut emit_if_changed = microphone_notifier(on_change);

            unsafe {
                let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                let need_uninit = hr.is_ok();
                let enumerator: Option<IMMDeviceEnumerator> =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok();
                let client: Option<IMMNotificationClient> = enumerator.as_ref().and_then(|en| {
                    // 保留发送端，让注册失败时的定时轮询仍能运行。
                    let cb: IMMNotificationClient = MicNotify { tx: tx.clone() }.into();
                    en.RegisterEndpointNotificationCallback(&cb)
                        .ok()
                        .map(|()| cb)
                });
                let wait_dur = if client.is_some() {
                    Duration::from_secs(30)
                } else {
                    Duration::from_secs(5)
                };

                emit_if_changed();
                while !MIC_WATCH_STOP.load(Ordering::Acquire) {
                    match rx.recv_timeout(wait_dur) {
                        Ok(()) => {
                            // 合并短时间内连续触发的多个设备状态通知
                            std::thread::sleep(Duration::from_millis(120));
                            while rx.try_recv().is_ok() {}
                            if MIC_WATCH_STOP.load(Ordering::Acquire) {
                                break;
                            }
                            emit_if_changed();
                        }
                        Err(std_mpsc::RecvTimeoutError::Timeout) => {
                            if client.is_none() && !MIC_WATCH_STOP.load(Ordering::Acquire) {
                                emit_if_changed();
                            }
                        }
                        Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }

                if let (Some(en), Some(cb)) = (enumerator.as_ref(), client.as_ref()) {
                    let _ = en.UnregisterEndpointNotificationCallback(cb);
                }
                drop(client);
                drop(enumerator);
                if need_uninit {
                    CoUninitialize();
                }
            }
        });
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn watch_microphones(on_change: impl Fn(Vec<String>) + Send + 'static) {
    MIC_WATCH_STOP.store(false, Ordering::Release);
    std::thread::Builder::new()
        .name("oddlyvoice-mic-watch".into())
        .spawn(move || {
            let mut emit_if_changed = microphone_notifier(on_change);
            while !MIC_WATCH_STOP.load(Ordering::Acquire) {
                emit_if_changed();
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
        })
        .ok();
}

/// 判断设备名是否属于蓝牙通话/免提通道（常驻打开会迫使耳机切入 HFP/SCO 低音质模式）
pub fn is_bluetooth_mic_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    const KEYWORDS: &[&str] = &[
        "hands-free",
        "handsfree",
        "ag audio",
        "bthhfenum",
        "bluetooth",
        "hfp",
        "airpods",
        "freebuds",
        "galaxy buds",
        "pixel buds",
        "wh-1000",
        "wf-1000",
        "beats",
        "蓝牙",
        "免提",
    ];
    KEYWORDS.iter().any(|kw| lower.contains(kw))
}

type LevelFn = Box<dyn Fn(f32) + Send>;

enum Sink {
    /// 热备/预采环形缓冲：仅在内存中滚动保留最近 N 帧 20ms 音频，不唤醒 UI 也不发送给 ASR
    Ring {
        buf: VecDeque<AudioFrame>,
        max_frames: usize,
    },
    /// 正式录音态：20ms 帧实时送给 ASR，每 40ms 上报一次峰值电平给 UI
    Live {
        tx: crate::AudioSender,
        on_level: LevelFn,
        level_peak: f32,
        level_frames: u8,
    },
    Closed,
}

struct Shared {
    framer: Framer,
    sink: Sink,
    last_callback: Option<Instant>,
}

impl Shared {
    fn new(framer: Framer, sink: Sink) -> Self {
        Self {
            framer,
            sink,
            last_callback: None,
        }
    }

    fn feed(&mut self, mono: &[f32]) {
        self.last_callback = Some(Instant::now());
        let sink = &mut self.sink;
        self.framer.push_each(mono, |f| match sink {
            Sink::Ring { buf, max_frames } => {
                if *max_frames == 0 {
                    buf.clear();
                    return;
                }
                while buf.len() >= *max_frames {
                    buf.pop_front();
                }
                buf.push_back(f);
            }
            Sink::Live {
                tx,
                on_level,
                level_peak,
                level_frames,
            } => {
                // 每 2 帧（40ms / 25Hz）上报一次峰值电平给 UI，保留峰值同时减少 50% 主线程重绘唤醒；
                // 识别音频帧仍按完整 20ms 实时零延迟发送给各 ASR 引擎。
                *level_peak = level_peak.max(level(&f));
                *level_frames = level_frames.wrapping_add(1);
                if *level_frames >= 2 {
                    on_level(*level_peak);
                    *level_peak = 0.0;
                    *level_frames = 0;
                }
                let _ = tx.send(f);
            }
            Sink::Closed => {}
        });
    }

    fn set_ring_capacity(&mut self, max_frames: usize) {
        if let Sink::Ring {
            buf,
            max_frames: cap,
        } = &mut self.sink
        {
            *cap = max_frames;
            while buf.len() > max_frames {
                buf.pop_front();
            }
        }
    }

    /// 原子冲刷环形预录帧到实时通道并切换至 `Sink::Live`，确保预录与实时采集无缝衔接
    fn attach_live(&mut self, tx: crate::AudioSender, on_level: LevelFn) -> usize {
        let mut flushed = 0usize;
        if let Sink::Ring { buf, .. } = &mut self.sink {
            flushed = buf.len();
            while let Some(frame) = buf.pop_front() {
                let _ = tx.send(frame);
            }
        }
        self.sink = Sink::Live {
            tx,
            on_level,
            level_peak: 0.0,
            level_frames: 0,
        };
        flushed
    }

    fn flush_sink(&mut self) {
        let tail_frames = self.framer.flush();
        if let Sink::Live { tx, .. } = &self.sink {
            for f in tail_frames {
                let _ = tx.send(f);
            }
        }
    }

    /// 补齐当前录音尾帧、关闭实时通道（向 ASR 发送 EOF），并将同一条音频流切回空环形缓冲继续热备
    fn detach_to_ring(&mut self, max_frames: usize) {
        self.flush_sink();
        self.sink = Sink::Ring {
            buf: VecDeque::with_capacity(max_frames),
            max_frames,
        };
    }

    fn close_sink(&mut self) {
        self.flush_sink();
        self.sink = Sink::Closed;
    }
}

mod capture;

struct AliveGuard(Arc<AtomicBool>);

impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// 麦克风采集；cpal Stream 不能跨线程，放在专用线程里持有
pub struct Recorder {
    requested_mic: String,
    device_name: String,
    bluetooth: bool,
    alive: Arc<AtomicBool>,
    started_at: Instant,
    worker: Option<CaptureWorker>,
    shared: Arc<Mutex<Shared>>,
}

struct CaptureWorker {
    shutdown: std::sync::mpsc::Sender<()>,
    join: std::thread::JoinHandle<()>,
}

impl Recorder {
    /// Resolve the preferred input before opening its stream.
    pub fn start(
        mic: Option<&str>,
        on_level: impl Fn(f32) + Send + 'static,
    ) -> Result<(Self, Audio)> {
        let (tx, rx, _) = crate::audio_channel();
        let rec = Self::start_with_sender(mic, tx, on_level)?;
        Ok((rec, rx))
    }

    /// 使用调用方预先创建的帧通道启动采集，便于上层与网络建连并行执行，消除串行等待
    pub fn start_with_sender(
        mic: Option<&str>,
        tx: crate::AudioSender,
        on_level: impl Fn(f32) + Send + 'static,
    ) -> Result<Self> {
        Self::start_inner(
            mic,
            Sink::Live {
                tx,
                on_level: Box::new(on_level),
                level_peak: 0.0,
                level_frames: 0,
            },
            false,
        )?
        .ok_or_else(|| anyhow!("没有可用的麦克风"))
    }

    /// 以环形预录模式打开麦克风（用于按键按下瞬间的临时预采，不跳过蓝牙设备）
    pub fn start_ring(mic: Option<&str>, max_frames: usize) -> Result<Self> {
        Self::start_inner(
            mic,
            Sink::Ring {
                buf: VecDeque::with_capacity(max_frames),
                max_frames,
            },
            false,
        )?
        .ok_or_else(|| anyhow!("没有可用的麦克风"))
    }

    /// 以常驻热备环形预录模式打开麦克风；若解析到蓝牙免提设备则返回 `Ok(None)`，避免强切 HFP 影响音质
    pub fn start_ring_non_bluetooth(mic: Option<&str>, max_frames: usize) -> Result<Option<Self>> {
        Self::start_inner(
            mic,
            Sink::Ring {
                buf: VecDeque::with_capacity(max_frames),
                max_frames,
            },
            true,
        )
    }

    fn start_inner(mic: Option<&str>, sink: Sink, skip_bluetooth: bool) -> Result<Option<Self>> {
        let requested_mic = String::from(mic.unwrap_or_default());
        let device = resolve_input(&requested_mic)?;
        let device_name = device.name().unwrap_or_default();
        let bluetooth = is_bluetooth_mic_name(&device_name);
        if skip_bluetooth && bluetooth {
            return Ok(None);
        }
        let config = device
            .default_input_config()
            .map_err(|e| anyhow!("麦克风打开失败：{e}"))?;
        if config.channels() == 0 {
            return Err(anyhow!("麦克风输入通道尚未就绪"));
        }
        let shared = Arc::new(Mutex::new(Shared::new(
            Framer::new(config.sample_rate().0)?,
            sink,
        )));
        let alive = Arc::new(AtomicBool::new(true));
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let stop_tx_err = stop_tx.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let sh = shared.clone();
        let alive_thread = alive.clone();
        let thread = std::thread::Builder::new()
            .name("oddlyvoice-audio-cap".into())
            .spawn(move || {
                let _alive_guard = AliveGuard(alive_thread.clone());
                let failure = move |error| {
                    alive_thread.store(false, Ordering::Release);
                    let _ = stop_tx_err.send(());
                    eprintln!("录音流中断 {error}");
                };
                let stream = match capture::open(device, config, sh, failure) {
                    Ok(active) => active,
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                        return;
                    }
                };
                if ready_tx.send(Ok(())).is_ok() {
                    let _ = stop_rx.recv();
                }
                drop(stream);
            })
            .map_err(|e| anyhow!("无法创建音频采集线程：{e}"))?;
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|err| match err {
                std::sync::mpsc::RecvTimeoutError::Timeout => anyhow!("麦克风启动超时"),
                std::sync::mpsc::RecvTimeoutError::Disconnected => anyhow!("麦克风线程异常退出"),
            })??;
        Ok(Some(Self {
            requested_mic,
            device_name,
            bluetooth,
            alive,
            started_at: Instant::now(),
            worker: Some(CaptureWorker {
                shutdown: stop_tx,
                join: thread,
            }),
            shared,
        }))
    }

    pub fn requested_mic(&self) -> &str {
        &self.requested_mic
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    pub fn is_bluetooth(&self) -> bool {
        self.bluetooth
    }

    /// 检查采集线程存活且回调未静默假死（兼容系统休眠唤醒后 WASAPI 流失效检测）
    pub fn is_healthy(&self, max_stale: Duration) -> bool {
        if !self.alive.load(Ordering::Acquire) {
            return false;
        }
        let sh = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        match sh.last_callback {
            Some(t) => t.elapsed() < max_stale,
            None => self.started_at.elapsed() < max_stale,
        }
    }

    /// 调整环形预录缓冲容量（仅在 `Ring` 模式下生效）
    pub fn set_ring_capacity(&self, max_frames: usize) {
        let mut sh = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        sh.set_ring_capacity(max_frames);
    }

    /// 零延迟将热备/预采流切换为正式录音流：冲刷已缓冲预录帧并开始实时推流
    pub fn attach_live(
        &self,
        tx: crate::AudioSender,
        on_level: impl Fn(f32) + Send + 'static,
    ) -> Result<usize> {
        if !self.alive.load(Ordering::Acquire) {
            return Err(anyhow!("麦克风热备流已失效"));
        }
        let mut sh = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if !self.alive.load(Ordering::Acquire) {
            return Err(anyhow!("麦克风热备流已失效"));
        }
        Ok(sh.attach_live(tx, Box::new(on_level)))
    }

    /// 结束当前录音段（冲刷尾帧并关闭 ASR 帧流），但保留底层音频流切回空环形热备状态
    pub fn detach_to_ring(&self, max_frames: usize) {
        let mut sh = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        sh.detach_to_ring(max_frames);
    }

    /// 停止采集，补齐重采样尾帧并关闭帧流
    pub fn stop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        self.alive.store(false, Ordering::Release);
        let _ = worker.shutdown.send(());
        if worker.join.join().is_err() {
            eprintln!("音频采集线程异常退出");
        }
        self.shared
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .close_sink();
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_handles_empty_slice() {
        assert_eq!(level(&[]), 0.0);
        assert_eq!(level(&[0; 320]), 0.0);
        assert!(level(&[16000; 320]) > 0.8);
    }

    #[test]
    fn framer_48k_flushes_tail_without_dropping_short_utterance() {
        let mut framer = Framer::new(48_000).unwrap();
        let mut frames = Vec::new();
        // 推送 15ms 的 48kHz 音频（720 样本，小于 1 个 20ms 16kHz 帧）
        let samples = vec![0.25f32; 720];
        framer.push_each(&samples, |f| frames.push(f));
        frames.extend(framer.flush());
        assert!(
            !frames.is_empty(),
            "flush should emit resampled tail frames"
        );
        assert!(frames.iter().all(|f| f.len() == FRAME));
    }

    #[test]
    fn live_audio_queue_is_bounded_and_reports_overflow() {
        let (tx, rx, mut overflow) = crate::audio_channel();
        let one: AudioFrame = Arc::from([7i16; FRAME]);
        for _ in 0..crate::AUDIO_QUEUE_FRAMES {
            assert!(tx.send(one.clone()));
        }
        assert!(!tx.send(one.clone()));
        assert!(overflow.occurred());
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            tokio::time::timeout(Duration::from_millis(20), overflow.wait())
                .await
                .unwrap();
        });
        assert!(
            !tx.send(one),
            "overflowed streams stay closed until the next recording"
        );
        assert_eq!(rx.len(), crate::AUDIO_QUEUE_FRAMES);
    }

    #[test]
    fn ring_preroll_flushes_in_order_and_detaches_cleanly_for_reuse() {
        let mut shared = Shared::new(
            Framer::new(16_000).unwrap(),
            Sink::Ring {
                buf: VecDeque::with_capacity(3),
                max_frames: 3,
            },
        );
        // 推入 5 个可区分的 20ms 帧（值分别为 0.1..0.5），容量为 3 应只保留最新 3 帧（0.3, 0.4, 0.5）
        for step in 1..=5 {
            let sample = step as f32 * 0.1;
            shared.feed(&vec![sample; FRAME]);
        }
        assert!(shared.last_callback.is_some());

        // 扩容到 5 后再推 1 帧（0.6），应保留 4 帧（0.3, 0.4, 0.5, 0.6）
        shared.set_ring_capacity(5);
        shared.feed(&vec![0.6f32; FRAME]);

        // 缩容到 3，应截断最旧的 0.3，剩余 0.4, 0.5, 0.6
        shared.set_ring_capacity(3);

        let (tx1, mut rx1, _) = crate::audio_channel();
        let levels = Arc::new(Mutex::new(Vec::new()));
        let lv = levels.clone();
        let flushed = shared.attach_live(tx1, Box::new(move |v| lv.lock().unwrap().push(v)));
        assert_eq!(flushed, 3);
        // 预录帧冲刷不应触发旧电平回调，避免干扰静音停录
        assert!(levels.lock().unwrap().is_empty());

        // 接管后再推入 2 帧实时音频（0.7, 0.8）
        shared.feed(&vec![0.7f32; FRAME]);
        shared.feed(&vec![0.8f32; FRAME]);
        assert_eq!(levels.lock().unwrap().len(), 1);

        // 切回空环形缓冲：应冲刷尾帧并关闭第一段通道（EOF）
        shared.detach_to_ring(2);
        let mut received = Vec::new();
        while let Ok(frame) = rx1.try_recv() {
            received.push(frame[0]);
        }
        assert!(
            matches!(rx1.try_recv(), Err(mpsc::error::TryRecvError::Disconnected)),
            "first channel must be closed cleanly on detach_to_ring"
        );
        let expected: Vec<i16> = [0.4f32, 0.5, 0.6, 0.7, 0.8]
            .into_iter()
            .map(to_i16)
            .collect();
        assert_eq!(received, expected);

        // 切回环形缓冲后立即再接管，绝不能泄漏第一段旧音频
        let (tx2, mut rx2, _) = crate::audio_channel();
        assert_eq!(shared.attach_live(tx2, Box::new(|_| {})), 0);
        shared.feed(&vec![0.9f32; FRAME]);
        let frame2 = rx2.try_recv().unwrap();
        assert_eq!(frame2[0], to_i16(0.9));
    }

    #[test]
    fn frame_boundaries_are_independent_of_callback_size_and_flush_is_idempotent() {
        for rate in [
            8_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 96_000,
        ] {
            let data: Vec<_> = (0..rate / 9 + 1)
                .map(|i| (i % 37) as f32 / 20.0 - 0.9)
                .collect();
            let render = |stride| {
                let mut f = Framer::new(rate).unwrap();
                let mut frames = Vec::new();
                for chunk in data.chunks(stride) {
                    f.push_each(chunk, |frame| frames.push(frame));
                }
                frames.extend(f.flush());
                assert!(f.flush().is_empty());
                assert!(frames.iter().all(|frame| frame.len() == FRAME));
                frames
            };
            let reference = render(data.len());
            assert!(!reference.is_empty());
            for stride in [1, 17, 319, 320, 321, 480, 1024] {
                assert!(reference == render(stride), "rate={rate}, stride={stride}");
            }
        }
    }

    #[test]
    fn clean_eof_and_overflow_remain_distinct_after_drain() {
        for n in [
            0,
            1,
            crate::AUDIO_QUEUE_FRAMES - 1,
            crate::AUDIO_QUEUE_FRAMES,
            crate::AUDIO_QUEUE_FRAMES + 1,
        ] {
            let (tx, mut rx, overflow) = crate::audio_channel();
            for i in 0..n {
                assert_eq!(
                    tx.send(Arc::from([i as i16; FRAME])),
                    i < crate::AUDIO_QUEUE_FRAMES
                );
            }
            for i in 0..n.min(crate::AUDIO_QUEUE_FRAMES) {
                assert_eq!(rx.try_recv().unwrap()[0], i as i16);
            }
            let full = n > crate::AUDIO_QUEUE_FRAMES;
            assert_eq!(overflow.occurred(), full);
            assert_eq!(tx.clone().send(Arc::from([0; FRAME])), !full);
            drop(tx);
            assert_eq!(overflow.occurred(), full);
        }
    }

    #[test]
    fn bluetooth_mic_detection_skips_hfp_but_keeps_builtin_and_usb() {
        assert!(is_bluetooth_mic_name(
            "耳机 (AirPods Pro Hands-Free AG Audio)"
        ));
        assert!(is_bluetooth_mic_name("Headset (WH-1000XM5 Hands-Free)"));
        assert!(is_bluetooth_mic_name("FreeBuds Pro 3 免提"));
        assert!(is_bluetooth_mic_name("蓝牙免提音频"));

        assert!(!is_bluetooth_mic_name("麦克风阵列 (Realtek(R) Audio)"));
        assert!(!is_bluetooth_mic_name(
            "麦克风阵列 (适用于数字麦克风的英特尔® 智音技术)"
        ));
        assert!(!is_bluetooth_mic_name(
            "Microphone Array (Intel® Smart Sound Technology for Digital Microphones)"
        ));
        assert!(!is_bluetooth_mic_name("Microphone (HyperX SoloCast)"));
        assert!(!is_bluetooth_mic_name("MacBook Pro Microphone"));
    }
}

#[cfg(test)]
mod input_selection {
    #[test]
    fn only_probe_matching_labels_until_one_is_ready() {
        let mut visited = vec![];
        for (name, expected) in [("usb", Some(2)), ("unknown", None), ("offline", None)] {
            visited.clear();
            let selected = super::matching_input(
                ["offline", "usb", "usb", "usb"].into_iter().enumerate(),
                name,
                |(_, s)| Some(s.to_string()),
                |(i, _)| {
                    visited.push(*i);
                    *i >= 2
                },
            );
            assert_eq!(selected.map(|pair| pair.0), expected);
            match name {
                "usb" => assert_eq!(visited, [1, 2]),
                "offline" => assert_eq!(visited, [0]),
                _ => assert!(visited.is_empty()),
            }
        }
    }
}
