//! 系统原生语音识别引擎（Windows SAPI 5 / macOS Speech.framework）
//!
//! 直接消费 OddlyVoice 统一的 16kHz / 16-bit / mono PCM 音频流，不与主录音器争抢麦克风，
//! 因此天然支持单渠道实时流式识别与多渠道并行对比识别，且无需外网域名或第三方 API Key。

use crate::{Audio, Partial};
use anyhow::Result;

/// 本机已安装的系统语音识别语言
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemSpeechLanguage {
    pub tag: String,
    pub name: String,
}

/// 查询本机已安装的系统语音识别语言列表
pub fn installed_languages() -> Vec<SystemSpeechLanguage> {
    #[cfg(windows)]
    {
        win_imp::installed_languages()
    }
    #[cfg(target_os = "macos")]
    {
        mac_imp::installed_languages()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
fn system_cmd_exe() -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    std::path::PathBuf::from(root)
        .join("System32")
        .join("cmd.exe")
}

/// 打开操作系统自带的语音识别与语言包下载设置页
pub fn open_system_speech_settings() {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new(system_cmd_exe())
            .args(["/C", "start", "", "ms-settings:speech"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.keyboard?Dictation")
            .spawn();
    }
}

/// 打开操作系统语音识别隐私/授权设置页
pub fn open_system_speech_privacy() {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new(system_cmd_exe())
            .args(["/C", "start", "", "ms-settings:privacy-speech"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg(
                "x-apple.systempreferences:com.apple.preference.security?Privacy_SpeechRecognition",
            )
            .spawn();
    }
}

pub async fn run(audio: Audio, partial: Partial, language: &str) -> Result<String> {
    #[cfg(windows)]
    {
        win_imp::run(audio, partial, language).await
    }
    #[cfg(target_os = "macos")]
    {
        mac_imp::run(audio, partial, language).await
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (audio, partial, language);
        anyhow::bail!("当前操作系统暂不支持系统自带语音识别（仅支持 Windows / macOS）")
    }
}

/// 探测系统原生语音识别引擎是否就绪（供「测试连接」按钮使用）
pub async fn probe(language: &str) -> Result<String> {
    #[cfg(windows)]
    {
        win_imp::probe(language).await
    }
    #[cfg(target_os = "macos")]
    {
        mac_imp::probe(language).await
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = language;
        anyhow::bail!("当前操作系统暂不支持系统自带语音识别（仅支持 Windows / macOS）")
    }
}

/// 将常见 BCP-47 语言标签映射为 Windows LCID 十六进制字符串（供 SAPI 5 `Language=` 属性筛选）
pub(crate) fn language_tag_to_lcid_hex(tag: &str) -> Option<String> {
    let norm = tag.trim().to_ascii_lowercase().replace('_', "-");
    if norm.is_empty() {
        return None;
    }
    let known = match norm.as_str() {
        "zh" | "zh-cn" | "zh-hans" | "zh-hans-cn" | "zh-sg" => Some("804"),
        "zh-tw" | "zh-hant" | "zh-hant-tw" => Some("404"),
        "zh-hk" | "zh-hant-hk" => Some("C04"),
        "en" | "en-us" => Some("409"),
        "en-gb" => Some("809"),
        "en-au" => Some("C09"),
        "en-ca" => Some("1009"),
        "ja" | "ja-jp" => Some("411"),
        "ko" | "ko-kr" => Some("412"),
        "fr" | "fr-fr" => Some("40C"),
        "de" | "de-de" => Some("407"),
        "es" | "es-es" => Some("C0A"),
        "es-mx" => Some("80A"),
        "ru" | "ru-ru" => Some("419"),
        _ => None,
    };
    if let Some(hex) = known {
        return Some(hex.to_string());
    }
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::LocaleNameToLCID;
        let wide: Vec<u16> = norm.encode_utf16().chain(std::iter::once(0)).collect();
        let lcid = unsafe { LocaleNameToLCID(windows_core::PCWSTR(wide.as_ptr()), 0) };
        if lcid != 0 && lcid != 0x1000 {
            return Some(format!("{lcid:X}"));
        }
    }
    None
}

#[cfg(windows)]
mod win_imp {
    use super::language_tag_to_lcid_hex;
    use crate::ws::AbortOnDrop;
    use crate::{Audio, AudioFrame, Partial};
    use anyhow::{Context, Result, anyhow, bail};
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{E_NOTIMPL, S_FALSE, S_OK};
    use windows::Win32::Media::Audio::{WAVE_FORMAT_PCM, WAVEFORMATEX};
    use windows::Win32::Media::Speech::{
        ISpObjectTokenCategory, ISpPhrase, ISpRecoResult, ISpRecognizer, ISpStream,
        SPCAT_RECOGNIZERS, SPEI_END_SR_STREAM, SPEI_HYPOTHESIS, SPEI_RECOGNITION, SPEI_RESERVED1,
        SPEI_RESERVED2, SPET_LPARAM_IS_OBJECT, SPET_LPARAM_IS_STRING, SPET_LPARAM_IS_TOKEN,
        SPEVENT, SPEVENTENUM, SPLO_STATIC, SPRS_ACTIVE, SPRS_INACTIVE, SPRST_ACTIVE,
        SPRST_INACTIVE, SpInprocRecognizer, SpObjectTokenCategory, SpStream,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize, ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG,
        STGC, STREAM_SEEK, STREAM_SEEK_CUR,
    };
    use windows_core::{GUID, HRESULT, IUnknown, Interface, PCWSTR, PWSTR, implement};

    /// SAPI 5 `SPDFID_WaveFormatEx` ({C31ADBAE-527F-4ff5-A230-F62BB61FF70C})
    const SPDFID_WAVEFORMATEX: GUID = GUID::from_u128(0xc31adbae_527f_4ff5_a230_f62bb61ff70c);
    const SP_GETWHOLEPHRASE: u32 = u32::MAX;

    #[inline]
    const fn spfei(ev: SPEVENTENUM) -> u64 {
        (1u64 << (ev.0 as u32))
            | (1u64 << (SPEI_RESERVED1.0 as u32))
            | (1u64 << (SPEI_RESERVED2.0 as u32))
    }

    /// 严格配对的 COM 守卫：仅当 `CoInitializeEx` 返回 `S_OK` / `S_FALSE`（`hr.is_ok()`）时才调用 `CoUninitialize`；
    /// 遇 `RPC_E_CHANGED_MODE` 绝不调用 `CoUninitialize`，防止破坏 Tokio 阻塞线程池的 COM 引用计数。
    struct ComGuard(bool);
    impl ComGuard {
        unsafe fn init_sta() -> Result<Self> {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if hr.is_err() && hr != windows::Win32::Foundation::RPC_E_CHANGED_MODE {
                return Err(anyhow!("初始化 COM 失败：{hr:?}"));
            }
            Ok(Self(hr.is_ok()))
        }
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    // 松手时最后一个音节可能紧贴 EOF。只给 SAPI 补 180 ms 数字静音，无需等待计时器。
    const END_SILENCE_BYTES: usize = 180 * 32;

    struct PcmReaderState {
        rx: mpsc::Receiver<AudioFrame>,
        buf: VecDeque<u8>,
        eof: bool,
    }

    /// 将实时 PCM16 帧流包装为 COM `IStream`，供 SAPI 5 `SpStream` 边录边读。
    /// `pos` 独立使用 `AtomicU64`，确保 `Seek`/`Stat` 永远不会与阻塞在 `rx.recv()` 上的 `Read` 产生死锁。
    #[implement(IStream)]
    struct PcmStream {
        reader: Mutex<PcmReaderState>,
        pos: AtomicU64,
        eof_flag: Arc<AtomicBool>,
        cancel_flag: Arc<AtomicBool>,
    }

    impl PcmStream {
        fn new(
            rx: mpsc::Receiver<AudioFrame>,
            eof_flag: Arc<AtomicBool>,
            cancel_flag: Arc<AtomicBool>,
        ) -> Self {
            Self {
                reader: Mutex::new(PcmReaderState {
                    rx,
                    buf: VecDeque::with_capacity(6400),
                    eof: false,
                }),
                pos: AtomicU64::new(0),
                eof_flag,
                cancel_flag,
            }
        }
    }

    impl ISequentialStream_Impl for PcmStream_Impl {
        fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
            if pv.is_null() {
                return windows::Win32::Foundation::E_POINTER;
            }
            let want = cb as usize;
            if want == 0 {
                if !pcbread.is_null() {
                    unsafe { *pcbread = 0 };
                }
                return S_OK;
            }
            let Ok(mut st) = self.reader.lock() else {
                if !pcbread.is_null() {
                    unsafe { *pcbread = 0 };
                }
                return S_FALSE;
            };
            // SAPI 把短读视为流结束。一次 Read 往往需要拼接多个 20ms 的录音帧。
            while st.buf.len() < want && !st.eof {
                if self.cancel_flag.load(Ordering::Acquire) {
                    st.eof = true;
                    self.eof_flag.store(true, Ordering::Release);
                    break;
                }
                match st.rx.recv_timeout(Duration::from_millis(80)) {
                    Ok(frame) => {
                        st.buf.extend(frame.iter().flat_map(|s| s.to_le_bytes()));
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        if (!st.buf.is_empty() || self.pos.load(Ordering::Relaxed) != 0)
                            && !self.cancel_flag.load(Ordering::Acquire)
                        {
                            st.buf.extend(std::iter::repeat_n(0, END_SILENCE_BYTES));
                        }
                        st.eof = true;
                        self.eof_flag.store(true, Ordering::Release);
                    }
                }
            }
            let n = want.min(st.buf.len());
            let dst = unsafe { std::slice::from_raw_parts_mut(pv as *mut u8, n) };
            let (a, b) = st.buf.as_slices();
            let first = n.min(a.len());
            dst[..first].copy_from_slice(&a[..first]);
            dst[first..].copy_from_slice(&b[..n - first]);
            st.buf.drain(..n);
            self.pos.fetch_add(n as u64, Ordering::Relaxed);
            if !pcbread.is_null() {
                unsafe { *pcbread = n as u32 };
            }
            if n < want && st.eof { S_FALSE } else { S_OK }
        }

        fn Write(&self, _pv: *const c_void, _cb: u32, _pcbwritten: *mut u32) -> HRESULT {
            E_NOTIMPL
        }
    }

    impl IStream_Impl for PcmStream_Impl {
        fn Seek(
            &self,
            dlibmove: i64,
            dworigin: STREAM_SEEK,
            plibnewposition: *mut u64,
        ) -> windows_core::Result<()> {
            if dworigin == STREAM_SEEK_CUR && dlibmove == 0 {
                let pos = self.pos.load(Ordering::Relaxed);
                if !plibnewposition.is_null() {
                    unsafe { *plibnewposition = pos };
                }
                Ok(())
            } else {
                Err(windows_core::Error::from(E_NOTIMPL))
            }
        }

        fn SetSize(&self, _libnewsize: u64) -> windows_core::Result<()> {
            Err(windows_core::Error::from(E_NOTIMPL))
        }

        fn CopyTo(
            &self,
            _pstm: windows_core::Ref<IStream>,
            _cb: u64,
            _pcbread: *mut u64,
            _pcbwritten: *mut u64,
        ) -> windows_core::Result<()> {
            Err(windows_core::Error::from(E_NOTIMPL))
        }

        fn Commit(&self, _grfcommitflags: &STGC) -> windows_core::Result<()> {
            Ok(())
        }

        fn Revert(&self) -> windows_core::Result<()> {
            Err(windows_core::Error::from(E_NOTIMPL))
        }

        fn LockRegion(
            &self,
            _liboffset: u64,
            _cb: u64,
            _dwlocktype: &LOCKTYPE,
        ) -> windows_core::Result<()> {
            Err(windows_core::Error::from(E_NOTIMPL))
        }

        fn UnlockRegion(
            &self,
            _liboffset: u64,
            _cb: u64,
            _dwlocktype: u32,
        ) -> windows_core::Result<()> {
            Err(windows_core::Error::from(E_NOTIMPL))
        }

        fn Stat(&self, _stat: *mut STATSTG, _flags: &STATFLAG) -> windows_core::Result<()> {
            // 实时流事先没有总长度，已消费的字节数只能用作当前位置。
            Err(windows_core::Error::from(E_NOTIMPL))
        }

        fn Clone(&self) -> windows_core::Result<IStream> {
            Err(windows_core::Error::from(E_NOTIMPL))
        }
    }

    unsafe fn select_recognizer_for_language(
        recognizer: &ISpRecognizer,
        language: &str,
    ) -> Result<()> {
        let lcid_hex = language_tag_to_lcid_hex(language)
            .ok_or_else(|| anyhow!("无法识别语音语言「{language}」，请从已安装语言中选择或留空"))?;
        unsafe {
            let cat: ISpObjectTokenCategory =
                CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_ALL)
                    .context("创建 SAPI 识别器类别失败")?;
            cat.SetId(SPCAT_RECOGNIZERS, false)
                .context("打开 SAPI 识别器注册表类别失败")?;
            let req_attr = format!("Language={lcid_hex}");
            let wide: Vec<u16> = req_attr.encode_utf16().chain(std::iter::once(0)).collect();
            let tokens = cat
                .EnumTokens(PCWSTR(wide.as_ptr()), PCWSTR::null())
                .with_context(|| format!("枚举语言「{language}」的系统语音识别器失败"))?;
            let mut count = 0u32;
            tokens.GetCount(&mut count)?;
            if count == 0 {
                bail!(
                    "Windows 未安装「{language}」离线语音识别包，请在「系统设置 → 时间和语言 → 语音」中安装对应语言包，或留空以使用系统默认语音"
                );
            }
            let token = tokens.Item(0)?;
            recognizer
                .SetRecognizer(&token)
                .with_context(|| format!("切换 Windows 语音识别语言至「{language}」失败"))?;
        }
        Ok(())
    }

    /// 释放未被业务消费的 SAPI `SPEVENT` 内附 COM 对象或 CoTaskMem 字符串，防止句柄泄漏
    unsafe fn clear_event(ev: &SPEVENT) {
        let el_param_type = (ev._bitfield >> 16) & 0xFFFF;
        if ev.lParam.0 == 0 {
            return;
        }
        if el_param_type == SPET_LPARAM_IS_OBJECT.0 || el_param_type == SPET_LPARAM_IS_TOKEN.0 {
            unsafe {
                let _ = IUnknown::from_raw(ev.lParam.0 as *mut c_void);
            }
        } else if el_param_type == SPET_LPARAM_IS_STRING.0 {
            unsafe {
                CoTaskMemFree(Some(ev.lParam.0 as *const c_void));
            }
        }
    }

    unsafe fn extract_event_text(ev: &SPEVENT) -> Option<String> {
        let el_param_type = (ev._bitfield >> 16) & 0xFFFF;
        if el_param_type != SPET_LPARAM_IS_OBJECT.0 || ev.lParam.0 == 0 {
            unsafe { clear_event(ev) };
            return None;
        }
        unsafe {
            let result = ISpRecoResult::from_raw(ev.lParam.0 as *mut c_void);
            let phrase: &ISpPhrase = &result;
            let mut pwstr = PWSTR::null();
            if phrase
                .GetText(0, SP_GETWHOLEPHRASE, true, &mut pwstr, None)
                .is_ok()
                && !pwstr.is_null()
            {
                let text = pwstr.to_string().ok();
                CoTaskMemFree(Some(pwstr.0 as *const c_void));
                return text.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            }
        }
        None
    }

    pub fn installed_languages() -> Vec<super::SystemSpeechLanguage> {
        let mut out = Vec::new();
        unsafe {
            let Ok(_com) = ComGuard::init_sta() else {
                return out;
            };
            let cat: windows_core::Result<ISpObjectTokenCategory> =
                CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_ALL);
            if let Ok(cat) = cat
                && cat.SetId(SPCAT_RECOGNIZERS, false).is_ok()
                && let Ok(tokens) = cat.EnumTokens(PCWSTR::null(), PCWSTR::null())
            {
                let mut count = 0u32;
                if tokens.GetCount(&mut count).is_ok() {
                    for i in 0..count {
                        let Ok(tok) = tokens.Item(i) else { continue };
                        let Ok(attrs) = tok.OpenKey(windows_core::w!("Attributes")) else {
                            continue;
                        };
                        let Ok(lang_pw) = attrs.GetStringValue(windows_core::w!("Language")) else {
                            continue;
                        };
                        let lang_str = lang_pw.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(lang_pw.0 as *const c_void));
                        let primary_hex = lang_str
                            .split(';')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .to_ascii_uppercase();
                        if let Some((tag, name)) = lcid_hex_to_language(&primary_hex)
                            && !out
                                .iter()
                                .any(|x: &super::SystemSpeechLanguage| x.tag == tag)
                        {
                            out.push(super::SystemSpeechLanguage {
                                tag: tag.to_string(),
                                name: name.to_string(),
                            });
                        }
                    }
                }
            }
        }
        out
    }

    fn lcid_hex_to_language(hex: &str) -> Option<(&'static str, &'static str)> {
        match hex.trim_start_matches('0') {
            "804" => Some(("zh-CN", "中文（简体）")),
            "404" => Some(("zh-TW", "中文（繁体）")),
            "C04" => Some(("zh-HK", "中文（香港）")),
            "409" => Some(("en-US", "英语（美国）")),
            "809" => Some(("en-GB", "英语（英国）")),
            "C09" => Some(("en-AU", "英语（澳大利亚）")),
            "1009" => Some(("en-CA", "英语（加拿大）")),
            "411" => Some(("ja-JP", "日语")),
            "412" => Some(("ko-KR", "韩语")),
            "40C" => Some(("fr-FR", "法语")),
            "407" => Some(("de-DE", "德语")),
            "C0A" | "40A" => Some(("es-ES", "西班牙语")),
            "80A" => Some(("es-MX", "西班牙语（墨西哥）")),
            "419" => Some(("ru-RU", "俄语")),
            _ => None,
        }
    }

    pub async fn probe(language: &str) -> Result<String> {
        // 与实际听写走同一个输入、词典和事件通道，不打开麦克风。分帧发送以检测提前 EOF。
        let (tx, rx) = tokio::sync::mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
        for _ in 0..10 {
            tx.try_send(Arc::<[i16]>::from([0; 320])).unwrap();
        }
        drop(tx);
        tokio::time::timeout(Duration::from_secs(8), run(rx, Box::new(|_| {}), language))
            .await
            .context("测试 Windows 离线听写超时，请检查系统语音包")??;
        let lang = match language.trim() {
            "" => "系统默认语言",
            tag => tag,
        };
        Ok(format!("Windows SAPI 5 离线听写已就绪（{lang}）"))
    }

    struct CancelOnDrop(Arc<AtomicBool>);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    pub async fn run(mut audio: Audio, partial: Partial, language: &str) -> Result<String> {
        let (sync_tx, sync_rx) = mpsc::sync_channel::<AudioFrame>(crate::AUDIO_QUEUE_FRAMES);
        let overflow = Arc::new(AtomicBool::new(false));
        let failed = overflow.clone();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let _cancel_guard = CancelOnDrop(cancel_flag.clone());

        let _forwarder = AbortOnDrop::new(tokio::spawn(async move {
            while let Some(frame) = audio.recv().await {
                if let Err(err) = sync_tx.try_send(frame) {
                    if matches!(err, mpsc::TrySendError::Full(_)) {
                        failed.store(true, Ordering::Release);
                    }
                    break;
                }
            }
        }));

        let lang = language.trim().to_string();
        let result = tokio::task::spawn_blocking(move || {
            run_sapi_blocking(sync_rx, partial, &lang, cancel_flag)
        })
        .await
        .map_err(|e| anyhow!("Windows 语音识别线程异常：{e}"))?;
        if overflow.load(Ordering::Acquire) {
            return Err(anyhow!("系统语音识别积压，音频不完整"));
        }
        result
    }

    fn run_sapi_blocking(
        rx: mpsc::Receiver<AudioFrame>,
        partial: Partial,
        language: &str,
        cancel_flag: Arc<AtomicBool>,
    ) -> Result<String> {
        unsafe {
            let _com_guard = ComGuard::init_sta()?;

            let recognizer: ISpRecognizer = CoCreateInstance(&SpInprocRecognizer, None, CLSCTX_ALL)
                .context(
                    "无法初始化 Windows 系统语音识别（SAPI 5），请确认系统已安装语音识别组件",
                )?;

            if !language.is_empty() {
                select_recognizer_for_language(&recognizer, language)?;
            }

            let eof_flag = Arc::new(AtomicBool::new(false));
            let base_stream: IStream =
                PcmStream::new(rx, eof_flag.clone(), cancel_flag.clone()).into();
            let sp_stream: ISpStream =
                CoCreateInstance(&SpStream, None, CLSCTX_ALL).context("创建 SAPI 音频流失败")?;
            let wfex = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 1,
                nSamplesPerSec: 16_000,
                nAvgBytesPerSec: 32_000,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            sp_stream
                .SetBaseStream(&base_stream, &SPDFID_WAVEFORMATEX, &wfex)
                .context("绑定 16kHz PCM 音频流至 SAPI 失败")?;
            recognizer
                .SetInput(&sp_stream, true)
                .context("设置 SAPI 音频输入源失败")?;

            let ctx = recognizer
                .CreateRecoContext()
                .context("创建 SAPI 识别上下文失败")?;
            ctx.SetNotifyWin32Event()
                .context("注册 SAPI 事件通知失败")?;
            let interest =
                spfei(SPEI_HYPOTHESIS) | spfei(SPEI_RECOGNITION) | spfei(SPEI_END_SR_STREAM);
            ctx.SetInterest(interest, interest)
                .context("设置 SAPI 事件过滤失败")?;

            let grammar = ctx.CreateGrammar(1).context("创建 SAPI 听写语法失败")?;
            grammar
                .LoadDictation(PCWSTR::null(), SPLO_STATIC)
                .context("加载 Windows 离线听写词典失败（请确认已安装对应语言语音包）")?;
            grammar
                .SetDictationState(SPRS_ACTIVE)
                .context("激活 SAPI 听写语法失败")?;
            recognizer
                .SetRecoState(SPRST_ACTIVE)
                .context("启动 Windows 系统语音识别失败")?;

            let mut committed = String::new();
            let mut latest_hyp = String::new();
            let mut eof_since: Option<Instant> = None;
            let mut ended = false;

            while !ended && !cancel_flag.load(Ordering::Acquire) {
                let _ = ctx.WaitForNotifyEvent(100);
                loop {
                    let mut ev = SPEVENT::default();
                    let mut fetched = 0u32;
                    ctx.GetEvents(1, &mut ev, &mut fetched)
                        .context("读取 SAPI 事件失败")?;
                    if fetched == 0 {
                        break;
                    }
                    let event_id = ev._bitfield & 0xFFFF;
                    if event_id == SPEI_HYPOTHESIS.0 {
                        if let Some(hyp) = extract_event_text(&ev) {
                            latest_hyp = hyp;
                            let preview = format!("{committed}{latest_hyp}");
                            partial(&preview);
                        }
                    } else if event_id == SPEI_RECOGNITION.0 {
                        if let Some(seg) = extract_event_text(&ev) {
                            committed.push_str(&seg);
                            latest_hyp.clear();
                            partial(&committed);
                        }
                    } else if event_id == SPEI_END_SR_STREAM.0 {
                        clear_event(&ev);
                        ended = true;
                        break;
                    } else {
                        clear_event(&ev);
                    }
                }
                if eof_flag.load(Ordering::Acquire) {
                    let since = *eof_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > Duration::from_secs(5) {
                        break;
                    }
                }
            }

            let _ = grammar.SetDictationState(SPRS_INACTIVE);
            let _ = recognizer.SetRecoState(SPRST_INACTIVE);

            if !cancel_flag.load(Ordering::Acquire) {
                if !eof_flag.load(Ordering::Acquire) {
                    bail!("Windows 听写在录音结束前停止，请检查所选语音识别包");
                }
                if !ended && committed.is_empty() && latest_hyp.is_empty() {
                    bail!("等待 Windows 听写结果超时");
                }
            }
            let out = if committed.is_empty() {
                latest_hyp
            } else {
                committed
            };
            Ok(out.trim().to_string())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn sapi_reads_across_frames_until_real_eof() {
            let (tx, rx) = mpsc::channel();
            let eof = Arc::new(AtomicBool::new(false));
            let stream: IStream = PcmStream::new(rx, eof.clone(), Arc::default()).into();
            let samples: Vec<i16> = (-800..800).collect();
            for frame in samples.chunks(320) {
                tx.send(Arc::from(frame)).unwrap();
            }
            drop(tx);
            let mut bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
            bytes.extend(std::iter::repeat_n(0, END_SILENCE_BYTES));
            let mut buffer = [0u8; 3040];
            for (offset, count, status) in [
                (0, 3040, S_OK),
                (3040, 3040, S_OK),
                (6080, 2880, S_FALSE),
                (8960, 0, S_FALSE),
            ] {
                let mut n = 0;
                let hr = unsafe {
                    stream.Read(
                        buffer.as_mut_ptr().cast(),
                        buffer.len() as u32,
                        Some(&mut n),
                    )
                };
                assert_eq!(hr, status);
                assert_eq!(n as usize, count);
                assert_eq!(buffer[..count], bytes[offset..offset + count]);
                assert_eq!(eof.load(Ordering::Acquire), offset != 0);
            }
        }

        #[test]
        fn sapi_does_not_pad_empty_or_cancelled_input() {
            for cancelled in [false, true] {
                let (tx, rx) = mpsc::channel();
                if cancelled {
                    tx.send(Arc::from([1i16; 320])).unwrap();
                }
                drop(tx);
                let stream: IStream =
                    PcmStream::new(rx, Arc::default(), Arc::new(AtomicBool::new(cancelled))).into();
                let mut buf = [0u8; 640];
                let mut n = 1;
                let status = unsafe { stream.Read(buf.as_mut_ptr().cast(), 640, Some(&mut n)) };
                assert_eq!(status, S_FALSE);
                assert_eq!(n, 0);
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod mac_imp {
    use crate::ws::AbortOnDrop;
    use crate::{Audio, AudioFrame, Partial};
    use anyhow::{Result, anyhow, bail};
    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::{NSError, NSLocale, NSString};
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    #[link(name = "Speech", kind = "framework")]
    extern "C" {}
    #[link(name = "AVFoundation", kind = "framework")]
    extern "C" {}

    const AUTH_NOT_DETERMINED: isize = 0;
    const AUTH_DENIED: isize = 1;
    const AUTH_RESTRICTED: isize = 2;
    const AUTH_AUTHORIZED: isize = 3;
    const AV_AUDIO_PCM_FORMAT_INT16: usize = 3;

    fn ensure_authorized_blocking() -> Result<()> {
        autoreleasepool(|_| {
            let cls = AnyClass::get(c"SFSpeechRecognizer")
                .ok_or_else(|| anyhow!("无法加载 macOS Speech.framework"))?;
            let status: isize = unsafe { msg_send![cls, authorizationStatus] };
            match status {
                AUTH_AUTHORIZED => Ok(()),
                AUTH_DENIED => bail!(
                    "macOS 语音识别权限已被拒绝，请在「系统设置 → 隐私与安全性 → 语音识别」中允许 OddlyVoice"
                ),
                AUTH_RESTRICTED => bail!("当前 macOS 设备限制了系统语音识别功能"),
                AUTH_NOT_DETERMINED => {
                    let (tx, rx) = mpsc::channel::<isize>();
                    let tx = Arc::new(Mutex::new(Some(tx)));
                    let block = RcBlock::new(move |new_status: isize| {
                        if let Ok(mut g) = tx.lock()
                            && let Some(s) = g.take()
                        {
                            let _ = s.send(new_status);
                        }
                    });
                    unsafe {
                        let _: () = msg_send![cls, requestAuthorization: &*block];
                    }
                    match rx.recv_timeout(Duration::from_secs(30)) {
                        Ok(AUTH_AUTHORIZED) => Ok(()),
                        Ok(_) => bail!(
                            "未获得 macOS 语音识别授权，请在「系统设置 → 隐私与安全性 → 语音识别」中允许 OddlyVoice"
                        ),
                        Err(_) => bail!("等待 macOS 语音识别授权超时"),
                    }
                }
                _ => bail!("未知的 macOS 语音识别权限状态（{status}）"),
            }
        })
    }

    pub fn installed_languages() -> Vec<super::SystemSpeechLanguage> {
        vec![
            super::SystemSpeechLanguage {
                tag: "zh-CN".into(),
                name: "中文（简体）".into(),
            },
            super::SystemSpeechLanguage {
                tag: "zh-TW".into(),
                name: "中文（繁体）".into(),
            },
            super::SystemSpeechLanguage {
                tag: "en-US".into(),
                name: "英语（美国）".into(),
            },
            super::SystemSpeechLanguage {
                tag: "ja-JP".into(),
                name: "日语".into(),
            },
            super::SystemSpeechLanguage {
                tag: "ko-KR".into(),
                name: "韩语".into(),
            },
        ]
    }

    pub async fn probe(language: &str) -> Result<String> {
        let lang = language.trim().to_string();
        tokio::task::spawn_blocking(move || {
            ensure_authorized_blocking()?;
            autoreleasepool(|_| {
                let rec_cls = AnyClass::get(c"SFSpeechRecognizer")
                    .ok_or_else(|| anyhow!("无法加载 SFSpeechRecognizer"))?;
                let recognizer: Option<Retained<AnyObject>> = unsafe {
                    let alloc: *mut AnyObject = msg_send![rec_cls, alloc];
                    if lang.is_empty() {
                        msg_send![alloc, init]
                    } else {
                        let ns_lang = NSString::from_str(&lang);
                        let locale = NSLocale::localeWithLocaleIdentifier(&ns_lang);
                        msg_send![alloc, initWithLocale: &*locale]
                    }
                };
                let recognizer = recognizer
                    .ok_or_else(|| anyhow!("macOS 不支持语言「{lang}」的系统语音识别"))?;
                let available: Bool = unsafe { msg_send![&*recognizer, isAvailable] };
                if !available.as_bool() {
                    bail!("macOS 系统语音识别当前不可用，请检查系统听写设置或网络连接");
                }
                if lang.is_empty() {
                    Ok("macOS 系统语音识别就绪（跟随系统默认语言）".into())
                } else {
                    Ok(format!("macOS 系统语音识别就绪（语言：{lang}）"))
                }
            })
        })
        .await
        .map_err(|e| anyhow!("macOS 语音探测线程异常：{e}"))?
    }

    struct CancelOnDrop(Arc<AtomicBool>);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    /// 将 `!Send` 的 Objective-C `SFSpeechRecognizer` / `SFSpeechRecognitionTask` 完全隔离在 `spawn_blocking`
    /// 线程内执行，确保 `Engine::run` 返回的 Future 严格满足 `Send` 约束且取消时必定调用 `[task cancel]`。
    pub async fn run(mut audio: Audio, partial: Partial, language: &str) -> Result<String> {
        let (sync_tx, sync_rx) = mpsc::sync_channel::<AudioFrame>(crate::AUDIO_QUEUE_FRAMES);
        let overflow = Arc::new(AtomicBool::new(false));
        let failed = overflow.clone();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let _cancel_guard = CancelOnDrop(cancel_flag.clone());
        let _forwarder = AbortOnDrop::new(tokio::spawn(async move {
            while let Some(frame) = audio.recv().await {
                if let Err(err) = sync_tx.try_send(frame) {
                    if matches!(err, mpsc::TrySendError::Full(_)) {
                        failed.store(true, Ordering::Release);
                    }
                    break;
                }
            }
        }));

        let lang = language.trim().to_string();
        let result = tokio::task::spawn_blocking(move || {
            run_speech_blocking(sync_rx, partial, &lang, cancel_flag)
        })
        .await
        .map_err(|e| anyhow!("macOS 语音识别线程异常：{e}"))?;
        if overflow.load(Ordering::Acquire) {
            return Err(anyhow!("系统语音识别积压，音频不完整"));
        }
        result
    }

    fn run_speech_blocking(
        rx: mpsc::Receiver<AudioFrame>,
        partial: Partial,
        language: &str,
        cancel_flag: Arc<AtomicBool>,
    ) -> Result<String> {
        ensure_authorized_blocking()?;
        autoreleasepool(|_| {
            let rec_cls = AnyClass::get(c"SFSpeechRecognizer")
                .ok_or_else(|| anyhow!("无法加载 SFSpeechRecognizer"))?;
            let recognizer: Option<Retained<AnyObject>> = unsafe {
                let alloc: *mut AnyObject = msg_send![rec_cls, alloc];
                if language.is_empty() {
                    msg_send![alloc, init]
                } else {
                    let ns_lang = NSString::from_str(language);
                    let locale = NSLocale::localeWithLocaleIdentifier(&ns_lang);
                    msg_send![alloc, initWithLocale: &*locale]
                }
            };
            let recognizer = recognizer
                .ok_or_else(|| anyhow!("macOS 不支持语言「{language}」的系统语音识别"))?;
            let available: Bool = unsafe { msg_send![&*recognizer, isAvailable] };
            if !available.as_bool() {
                bail!("macOS 系统语音识别当前不可用，请检查系统听写设置或网络连接");
            }

            let req_cls = AnyClass::get(c"SFSpeechAudioBufferRecognitionRequest")
                .ok_or_else(|| anyhow!("无法加载 SFSpeechAudioBufferRecognitionRequest"))?;
            let request: Retained<AnyObject> = unsafe {
                let alloc: *mut AnyObject = msg_send![req_cls, alloc];
                let obj: Option<Retained<AnyObject>> = msg_send![alloc, init];
                obj.ok_or_else(|| anyhow!("创建 SFSpeechAudioBufferRecognitionRequest 失败"))?
            };
            unsafe {
                let _: () = msg_send![&*request, setShouldReportPartialResults: Bool::YES];
            }

            let fmt_cls =
                AnyClass::get(c"AVAudioFormat").ok_or_else(|| anyhow!("无法加载 AVAudioFormat"))?;
            let format: Retained<AnyObject> = unsafe {
                let alloc: *mut AnyObject = msg_send![fmt_cls, alloc];
                let obj: Option<Retained<AnyObject>> = msg_send![
                    alloc,
                    initWithCommonFormat: AV_AUDIO_PCM_FORMAT_INT16,
                    sampleRate: 16_000.0_f64,
                    channels: 1_u32,
                    interleaved: Bool::YES
                ];
                obj.ok_or_else(|| anyhow!("创建 16kHz AVAudioFormat 失败"))?
            };

            let (done_tx, done_rx) = mpsc::channel::<Result<String>>();
            let done_tx = Arc::new(Mutex::new(Some(done_tx)));
            let partial = Arc::new(partial);
            let latest = Arc::new(Mutex::new(String::new()));

            let done_tx_cb = done_tx.clone();
            let partial_cb = partial.clone();
            let latest_cb = latest.clone();
            let result_block =
                RcBlock::new(move |result_ptr: *mut AnyObject, err_ptr: *mut NSError| {
                    if !result_ptr.is_null() {
                        let text: Option<String> = unsafe {
                            let best: *mut AnyObject = msg_send![result_ptr, bestTranscription];
                            if best.is_null() {
                                None
                            } else {
                                let s: *mut NSString = msg_send![best, formattedString];
                                (!s.is_null()).then(|| (*s).to_string())
                            }
                        };
                        if let Some(t) = text {
                            if let Ok(mut g) = latest_cb.lock() {
                                *g = t.clone();
                            }
                            (partial_cb)(&t);
                        }
                        let is_final: Bool = unsafe { msg_send![result_ptr, isFinal] };
                        if is_final.as_bool() {
                            if let Ok(mut g) = done_tx_cb.lock()
                                && let Some(tx) = g.take()
                            {
                                let out = latest_cb.lock().map(|s| s.clone()).unwrap_or_default();
                                let _ = tx.send(Ok(out));
                            }
                            return;
                        }
                    }
                    if !err_ptr.is_null() {
                        let msg = unsafe { (*err_ptr).localizedDescription().to_string() };
                        if let Ok(mut g) = done_tx_cb.lock()
                            && let Some(tx) = g.take()
                        {
                            let fallback = latest_cb.lock().map(|s| s.clone()).unwrap_or_default();
                            if !fallback.trim().is_empty() {
                                let _ = tx.send(Ok(fallback));
                            } else {
                                let _ = tx.send(Err(anyhow!("macOS 语音识别失败：{msg}")));
                            }
                        }
                    }
                });

            let task: Option<Retained<AnyObject>> = unsafe {
                msg_send![
                    &*recognizer,
                    recognitionTaskWithRequest: &*request,
                    resultHandler: &*result_block
                ]
            };
            let task = task.ok_or_else(|| anyhow!("启动 macOS 语音识别任务失败"))?;

            let buf_cls = AnyClass::get(c"AVAudioPCMBuffer")
                .ok_or_else(|| anyhow!("无法加载 AVAudioPCMBuffer"))?;
            loop {
                if cancel_flag.load(Ordering::Acquire) {
                    unsafe {
                        let _: () = msg_send![&*task, cancel];
                    }
                    return Ok(String::new());
                }
                match rx.recv_timeout(Duration::from_millis(80)) {
                    Ok(frame) => {
                        if frame.is_empty() {
                            continue;
                        }
                        autoreleasepool(|_| {
                            let n = frame.len() as u32;
                            unsafe {
                                let alloc: *mut AnyObject = msg_send![buf_cls, alloc];
                                let pcm_buf: Option<Retained<AnyObject>> = msg_send![
                                    alloc,
                                    initWithPCMFormat: &*format,
                                    frameCapacity: n
                                ];
                                if let Some(pcm_buf) = pcm_buf {
                                    let _: () = msg_send![&*pcm_buf, setFrameLength: n];
                                    let data_ptr: *const *mut i16 =
                                        msg_send![&*pcm_buf, int16ChannelData];
                                    if let Some(ch0) = NonNull::new(data_ptr as *mut *mut i16)
                                        .and_then(|p| NonNull::new(*p.as_ptr()))
                                    {
                                        std::ptr::copy_nonoverlapping(
                                            frame.as_ptr(),
                                            ch0.as_ptr(),
                                            frame.len(),
                                        );
                                        let _: () =
                                            msg_send![&*request, appendAudioPCMBuffer: &*pcm_buf];
                                    }
                                }
                            }
                        });
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            unsafe {
                let _: () = msg_send![&*request, endAudio];
            }

            let deadline = std::time::Instant::now() + Duration::from_secs(8);
            let res = loop {
                if cancel_flag.load(Ordering::Acquire) {
                    break Ok(String::new());
                }
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                if rem.is_zero() {
                    let out = latest.lock().map(|s| s.clone()).unwrap_or_default();
                    break Ok(out);
                }
                match done_rx.recv_timeout(rem.min(Duration::from_millis(100))) {
                    Ok(r) => break r,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        let out = latest.lock().map(|s| s.clone()).unwrap_or_default();
                        break Ok(out);
                    }
                }
            };
            unsafe {
                let _: () = msg_send![&*task, cancel];
            }
            res.map(|s| s.trim().to_string())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn maps_common_language_tags_to_lcid_hex() {
        assert_eq!(language_tag_to_lcid_hex("zh-CN").as_deref(), Some("804"));
        assert_eq!(language_tag_to_lcid_hex("zh").as_deref(), Some("804"));
        assert_eq!(language_tag_to_lcid_hex("en-US").as_deref(), Some("409"));
        assert_eq!(language_tag_to_lcid_hex("en").as_deref(), Some("409"));
        assert_eq!(language_tag_to_lcid_hex("").as_deref(), None);
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "需中文听写引擎，ODDLY_TEST_WAV 指向包含「天气」和「语音识别」的中文 WAV"]
    async fn windows_sapi_recognizes_speech() {
        use std::{
            sync::OnceLock,
            time::{Duration, Instant},
        };

        let mut wav = hound::WavReader::open(std::env::var("ODDLY_TEST_WAV").unwrap()).unwrap();
        assert_eq!(wav.spec().sample_rate, 16_000);
        assert_eq!(wav.spec().channels, 1);
        assert_eq!(wav.spec().bits_per_sample, 16);
        let audio: Vec<i16> = wav.samples::<i16>().map(Result::unwrap).collect();
        for lang in ["", "zh-CN"] {
            let (tx, rx) = tokio::sync::mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
            let first = Arc::new(OnceLock::new());
            let preview = first.clone();
            let recognize = run(
                rx,
                Box::new(move |t| {
                    if !t.trim().is_empty() {
                        preview.get_or_init(Instant::now);
                    }
                }),
                lang,
            );
            let start = Instant::now();
            let feed = async {
                // 按音频时间轴送入有界队列，避免每帧的定时器偏差累积。
                let mut samples = 0;
                for part in audio.chunks(crate::audio::FRAME) {
                    samples += part.len();
                    let at = start + Duration::from_secs_f64(samples as f64 / 16_000.0);
                    tokio::time::sleep_until(at.into()).await;
                    if tx.send(Arc::from(part)).await.is_err() {
                        return Err("音频通道提前关闭");
                    }
                }
                // 不延长输入来等预览，否则会人为缩短 EOF 到定稿的时间。
                let stop = Instant::now();
                drop(tx);
                Ok(stop)
            };
            let budget = Duration::from_secs_f64(audio.len() as f64 / 16_000.0 + 12.0);
            let (text, fed) = tokio::time::timeout(budget, async { tokio::join!(recognize, feed) })
                .await
                .unwrap();
            let done = Instant::now();
            let text = text.unwrap();
            let stop = fed.unwrap();
            let preview = *first.get().expect("未收到实时回调");
            assert!(preview <= stop, "未能在 EOF 前收到实时回调");
            let language = if lang.is_empty() { "default" } else { lang };
            eprintln!(
                "SAPI {language} paced preview_ms={} feed_ms={} eof_to_final_ms={} total_ms={}",
                (preview - start).as_millis(),
                (stop - start).as_millis(),
                (done - stop).as_millis(),
                (done - start).as_millis()
            );
            assert!(
                text.contains("天气") && text.contains("语音识别"),
                "{language} 未命中预期关键词"
            );
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_sapi_probe_rejects_unknown_language() {
        assert!(probe("not@a-language").await.is_err());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_sapi5_probe_and_stream_smoke_test() {
        let info = probe("")
            .await
            .expect("SAPI 5 default recognizer should be available");
        assert!(info.contains("Windows SAPI 5"));

        let (tx, rx) = tokio::sync::mpsc::channel(crate::AUDIO_QUEUE_FRAMES);
        for _ in 0..25 {
            tx.try_send(Arc::from(vec![0i16; 320])).unwrap();
        }
        drop(tx);

        let text = run(rx, Box::new(|_| {}), "")
            .await
            .expect("SAPI 5 stream recognition should complete cleanly on EOF");
        assert!(text.is_empty(), "静音不应识别出文本");
    }
}
