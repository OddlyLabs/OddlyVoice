use crate::{Audio, AudioFrame};
use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rubato::{FftFixedIn, Resampler};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[cfg(target_os = "macos")]
mod devices;
#[cfg(target_os = "macos")]
pub use devices::watch_microphones;

pub const FRAME: usize = 320;

static MIC_WATCH_STOP: AtomicBool = AtomicBool::new(false);

/// 通知后台麦克风监听线程尽快退出
pub fn stop_watch_microphones() {
    MIC_WATCH_STOP.store(true, Ordering::Release);
}

/// 任意采样率的单声道 f32 → 16kHz Int16，按 20ms 切帧
pub struct Framer {
    rs: Option<FftFixedIn<f32>>,
    inbuf: Vec<f32>,
    pending: Vec<i16>,
    pushed_any: bool,
}

impl Framer {
    pub fn new(rate: u32) -> Result<Self> {
        let rs = if rate == 16000 {
            None
        } else {
            let chunk = (rate / 100).max(1) as usize;
            Some(FftFixedIn::new(rate as usize, 16000, chunk, 1, 1)?)
        };
        Ok(Self {
            rs,
            inbuf: Vec::with_capacity(2048),
            pending: Vec::with_capacity(FRAME * 4),
            pushed_any: false,
        })
    }

    /// 零外层 Vec 分配的推帧接口：直接回调每一帧 20ms `AudioFrame`
    pub fn push_each(&mut self, mono: &[f32], mut on_frame: impl FnMut(AudioFrame)) {
        if !mono.is_empty() {
            self.pushed_any = true;
        }
        match &mut self.rs {
            None => self.pending.extend(mono.iter().map(|&s| to_i16(s))),
            Some(rs) => {
                self.inbuf.extend_from_slice(mono);
                let mut consumed = 0usize;
                loop {
                    let need = rs.input_frames_next();
                    if self.inbuf.len() - consumed < need {
                        break;
                    }
                    if let Ok(out) = rs.process(&[&self.inbuf[consumed..consumed + need]], None) {
                        self.pending.extend(out[0].iter().map(|&s| to_i16(s)));
                    }
                    consumed += need;
                }
                if consumed > 0 {
                    self.inbuf.drain(..consumed);
                }
            }
        }
        let mut offset = 0usize;
        while self.pending.len() - offset >= FRAME {
            let frame: AudioFrame = Arc::from(&self.pending[offset..offset + FRAME]);
            on_frame(frame);
            offset += FRAME;
        }
        if offset > 0 {
            self.pending.drain(..offset);
        }
    }

    /// 补齐重采样器尾帧（消除 44.1k/48kHz 末尾 10–20ms 截断）并冲刷不足一帧的尾巴
    pub fn flush(&mut self) -> Vec<AudioFrame> {
        if let Some(rs) = &mut self.rs
            && self.pushed_any
        {
            // 先把尚未凑齐的输入尾块补零送入重采样器，再追加 1 块静音把 FFT 内部延迟冲刷出来
            let extra_chunks = if self.inbuf.is_empty() { 1 } else { 2 };
            for _ in 0..extra_chunks {
                let need = rs.input_frames_next();
                if self.inbuf.len() < need {
                    self.inbuf.resize(need, 0.0);
                }
                if let Ok(out) = rs.process(&[&self.inbuf[..need]], None) {
                    self.pending.extend(out[0].iter().map(|&s| to_i16(s)));
                }
                self.inbuf.drain(..need);
            }
        }
        let mut out = Vec::new();
        let mut offset = 0usize;
        while self.pending.len() - offset >= FRAME {
            out.push(Arc::from(&self.pending[offset..offset + FRAME]));
            offset += FRAME;
        }
        if offset > 0 {
            self.pending.drain(..offset);
        }
        if !self.pending.is_empty() {
            let mut tail = std::mem::take(&mut self.pending);
            tail.resize(FRAME, 0);
            out.push(Arc::from(tail));
        }
        self.pushed_any = false;
        out
    }
}

fn to_i16(s: f32) -> i16 {
    (s.clamp(-1.0, 1.0) * 32767.0) as i16
}

/// RMS → dBFS，-50dB 以下视为静音，-10dB 封顶，归一到 0...1
pub fn level(frame: &[i16]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    let sum: f32 = frame.iter().map(|&s| (s as f32) * (s as f32)).sum();
    let rms = (sum / frame.len() as f32).sqrt() / 32768.0;
    let db = 20.0 * rms.max(1e-6).log10();
    ((db + 50.0) / 40.0).clamp(0.0, 1.0)
}

pub fn microphones() -> Vec<String> {
    #[cfg(target_os = "macos")]
    return devices::microphones();

    #[cfg(not(target_os = "macos"))]
    cpal::default_host()
        .input_devices()
        .map(|it| it.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

#[cfg(target_os = "macos")]
fn named_input<D>(
    devices: impl Iterator<Item = D>,
    name: &str,
    device_name: impl Fn(&D) -> Option<String>,
    has_input: impl Fn(&D) -> bool,
) -> Option<D> {
    devices
        .filter(|d| device_name(d).as_deref() == Some(name))
        .find(has_input)
}

fn selected_device(host: &cpal::Host, name: &str) -> Option<cpal::Device> {
    #[cfg(target_os = "macos")]
    {
        // cpal 检查输入配置会建 AudioUnit，先匹配名称，避免触碰其他蓝牙设备。
        named_input(
            host.devices().ok()?,
            name,
            |d| d.name().ok(),
            |d| {
                d.supported_input_configs()
                    .map(|mut configs| configs.any(|c| c.channels() > 0))
                    .unwrap_or(false)
            },
        )
    }
    #[cfg(not(target_os = "macos"))]
    host.input_devices()
        .ok()?
        .find(|d| d.name().ok().as_deref() == Some(name))
}

/// Windows 端采用 WASAPI `IMMNotificationClient` 事件驱动监听音频设备热插拔与默认设备切换，
/// 彻底消除每 5 秒轮询唤醒 CPU 的空载功耗；回调注册失败时优雅降级为低频可取消轮询。
#[cfg(windows)]
pub fn watch_microphones(on_change: impl Fn(Vec<String>) + Send + 'static) {
    use std::sync::mpsc as std_mpsc;
    use std::time::Duration;
    use windows::Win32::Media::Audio::{
        EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
        MMDeviceEnumerator, DEVICE_STATE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows_core::{implement, PCWSTR};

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
            let mut previous: Option<(Vec<String>, Option<String>)> = None;
            let mut emit_if_changed = || {
                let current = (
                    microphones(),
                    cpal::default_host()
                        .default_input_device()
                        .and_then(|d| d.name().ok()),
                );
                if previous.as_ref() != Some(&current) {
                    on_change(current.0.clone());
                    previous = Some(current);
                }
            };

            unsafe {
                let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                let need_uninit = hr.is_ok();
                let enumerator: Option<IMMDeviceEnumerator> =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok();
                let client: Option<IMMNotificationClient> = enumerator.as_ref().and_then(|en| {
                    let cb: IMMNotificationClient = MicNotify { tx }.into();
                    en.RegisterEndpointNotificationCallback(&cb).ok().map(|()| cb)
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
            let mut previous = None;
            while !MIC_WATCH_STOP.load(Ordering::Acquire) {
                let current = (
                    microphones(),
                    cpal::default_host()
                        .default_input_device()
                        .and_then(|d| d.name().ok()),
                );
                if previous.as_ref() != Some(&current) {
                    on_change(current.0.clone());
                    previous = Some(current);
                }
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
        tx: mpsc::UnboundedSender<AudioFrame>,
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
    fn attach_live(&mut self, tx: mpsc::UnboundedSender<AudioFrame>, on_level: LevelFn) -> usize {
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

    /// 补齐当前录音尾帧、关闭实时通道（向 ASR 发送 EOF），并将同一条音频流切回空环形缓冲继续热备
    fn detach_to_ring(&mut self, max_frames: usize) {
        let tail_frames = self.framer.flush();
        if let Sink::Live { tx, .. } = &self.sink {
            for f in tail_frames {
                let _ = tx.send(f);
            }
        }
        self.sink = Sink::Ring {
            buf: VecDeque::with_capacity(max_frames),
            max_frames,
        };
    }

    fn close_sink(&mut self) {
        let tail_frames = self.framer.flush();
        if let Sink::Live { tx, .. } = &self.sink {
            for f in tail_frames {
                let _ = tx.send(f);
            }
        }
        self.sink = Sink::Closed;
    }
}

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
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    shared: Arc<Mutex<Shared>>,
}

impl Recorder {
    /// mic 为设备名，找不到时回落系统默认
    pub fn start(mic: Option<&str>, on_level: impl Fn(f32) + Send + 'static) -> Result<(Self, Audio)> {
        let (tx, rx) = mpsc::unbounded_channel();
        let rec = Self::start_with_sender(mic, tx, on_level)?;
        Ok((rec, rx))
    }

    /// 使用调用方预先创建的帧通道启动采集，便于上层与网络建连并行执行，消除串行等待
    pub fn start_with_sender(
        mic: Option<&str>,
        tx: mpsc::UnboundedSender<AudioFrame>,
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
        let requested_mic = mic.unwrap_or_default().to_string();
        let host = cpal::default_host();
        let device = mic
            .filter(|m| !m.is_empty())
            // 同名蓝牙输出/输入可能是不同 ID；实际采集仍只匹配已就绪的输入设备。
            .and_then(|m| selected_device(&host, m))
            .or_else(|| host.default_input_device())
            .ok_or_else(|| anyhow!("没有可用的麦克风"))?;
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
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let sh = shared.clone();
        let alive_thread = alive.clone();
        let thread = std::thread::Builder::new()
            .name("oddlyvoice-audio-cap".into())
            .spawn(move || {
                let _alive_guard = AliveGuard(alive_thread.clone());
                let channels = config.channels() as usize;
                let stream_cfg: cpal::StreamConfig = config.clone().into();
                let alive_err = alive_thread.clone();
                let err_fn = move |e| {
                    alive_err.store(false, Ordering::Release);
                    eprintln!("audio stream error: {e}");
                };
                macro_rules! build {
                    ($t:ty, $conv:expr) => {{
                        let sh = sh.clone();
                        // 复用单声道缓冲，消除实时 WASAPI 回调线程每 10ms 一次的堆内存分配
                        let mut mono: Vec<f32> = Vec::with_capacity(1024);
                        let inv_ch = 1.0 / channels as f32;
                        device.build_input_stream(
                            &stream_cfg,
                            move |data: &[$t], _: &_| {
                                mono.clear();
                                if channels == 1 {
                                    mono.extend(data.iter().map(|&s| $conv(s)));
                                } else {
                                    mono.extend(data.chunks(channels).map(|c| {
                                        c.iter().map(|&s| $conv(s)).sum::<f32>() * inv_ch
                                    }));
                                }
                                if let Ok(mut guard) = sh.lock() {
                                    guard.feed(&mono);
                                }
                            },
                            err_fn,
                            None,
                        )
                    }};
                }
                let stream = match config.sample_format() {
                    cpal::SampleFormat::F32 => build!(f32, |s: f32| s),
                    cpal::SampleFormat::I16 => build!(i16, |s: i16| s as f32 / 32768.0),
                    cpal::SampleFormat::I32 => build!(i32, |s: i32| s as f32 / 2147483648.0),
                    cpal::SampleFormat::U16 => build!(u16, |s: u16| (s as f32 - 32768.0) / 32768.0),
                    f => {
                        let _ = ready_tx.send(Err(anyhow!("不支持的音频格式 {f:?}")));
                        return;
                    }
                };
                let stream = match stream
                    .map_err(|e| anyhow!("麦克风打开失败：{e}"))
                    .and_then(|s| {
                        s.play().map_err(|e| anyhow!("麦克风启动失败：{e}"))?;
                        Ok(s)
                    }) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                let _ = stop_rx.recv();
                drop(stream);
            })
            .map_err(|e| anyhow!("无法创建音频采集线程：{e}"))?;
        ready_rx.recv().map_err(|_| anyhow!("麦克风线程异常退出"))??;
        Ok(Some(Self {
            requested_mic,
            device_name,
            bluetooth,
            alive,
            started_at: Instant::now(),
            stop: Some(stop_tx),
            thread: Some(thread),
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
        tx: mpsc::UnboundedSender<AudioFrame>,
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
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.alive.store(false, Ordering::Release);
        let mut sh = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        sh.close_sink();
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop();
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
        assert!(!frames.is_empty(), "flush should emit resampled tail frames");
        assert!(frames.iter().all(|f| f.len() == FRAME));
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

        let (tx1, mut rx1) = mpsc::unbounded_channel();
        let levels = Arc::new(Mutex::new(Vec::new()));
        let lv = levels.clone();
        let flushed = shared.attach_live(
            tx1,
            Box::new(move |v| lv.lock().unwrap().push(v)),
        );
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
        let (tx2, mut rx2) = mpsc::unbounded_channel();
        assert_eq!(shared.attach_live(tx2, Box::new(|_| {})), 0);
        shared.feed(&vec![0.9f32; FRAME]);
        let frame2 = rx2.try_recv().unwrap();
        assert_eq!(frame2[0], to_i16(0.9));
    }

    #[test]
    fn bluetooth_mic_detection_skips_hfp_but_keeps_builtin_and_usb() {
        assert!(is_bluetooth_mic_name("耳机 (AirPods Pro Hands-Free AG Audio)"));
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

#[cfg(all(test, target_os = "macos"))]
mod selection_tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn name_is_matched_before_input_probe_and_same_name_output_is_skipped() {
        let devices = [
            ("Other headset", 1),
            ("Selected headset", 0),
            ("Selected headset", 1),
        ];
        let probed = RefCell::new(Vec::new());
        let selected = named_input(
            devices.into_iter(),
            "Selected headset",
            |d| Some(d.0.into()),
            |d| {
                probed.borrow_mut().push(*d);
                d.1 > 0
            },
        );
        assert_eq!(selected, Some(("Selected headset", 1)));
        assert_eq!(*probed.borrow(), devices[1..]);
    }

    #[test]
    fn missing_or_zero_channel_input_falls_back_to_default() {
        for devices in [
            vec![],
            vec![("Selected headset", 0)],
            vec![("Other headset", 1)],
        ] {
            let selected = named_input(
                devices.into_iter(),
                "Selected headset",
                |d| Some(d.0.into()),
                |d| d.1 > 0,
            );
            assert_eq!(selected.or(Some(("Default", 1))), Some(("Default", 1)));
        }
    }
}
