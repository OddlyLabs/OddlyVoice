//! 提示音播放：内置 Kenney Interface Sounds (CC0) WAV，按需懒打开音频流、空闲自动释放（支持蓝牙/设备热插拔与低功耗待机）
use std::io::Cursor;
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

const WAV_GLASS: &[u8] = include_bytes!("../../../assets/sounds/glass.wav");
const WAV_POP: &[u8] = include_bytes!("../../../assets/sounds/pop.wav");
const WAV_ERROR: &[u8] = include_bytes!("../../../assets/sounds/error.wav");

/// 无提示音播放达到该时长后自动释放音频输出设备，便于系统切换默认音频设备并进入节能态
const IDLE_RELEASE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug)]
pub struct SoundOption {
    pub id: &'static str,
    pub name: &'static str,
}

const SOUNDS: &[SoundOption] = &[
    SoundOption {
        id: "Glass",
        name: "Glass（玻璃轻碰）",
    },
    SoundOption {
        id: "Pop",
        name: "Pop（轻弹气泡）",
    },
    SoundOption {
        id: "Basso",
        name: "Basso（低沉提示）",
    },
];

pub fn list_sounds() -> &'static [SoundOption] {
    SOUNDS
}

fn sound_bytes(id: &str) -> Option<&'static [u8]> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        None
    } else if trimmed.eq_ignore_ascii_case("glass") || trimmed.eq_ignore_ascii_case("tink") {
        Some(WAV_GLASS)
    } else if trimmed.eq_ignore_ascii_case("basso") || trimmed.eq_ignore_ascii_case("error") {
        Some(WAV_ERROR)
    } else {
        Some(WAV_POP)
    }
}

static SOUND_TX: OnceLock<mpsc::SyncSender<&'static [u8]>> = OnceLock::new();

fn sender() -> &'static mpsc::SyncSender<&'static [u8]> {
    SOUND_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<&'static [u8]>(4);
        let _ = std::thread::Builder::new()
            .name("oddlyvoice-sound".into())
            .spawn(move || {
                let mut active: Option<(rodio::OutputStream, rodio::OutputStreamHandle)> = None;
                loop {
                    let msg = if active.is_some() {
                        match rx.recv_timeout(IDLE_RELEASE) {
                            Ok(bytes) => Ok(bytes),
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                // 空闲超时：释放音频设备句柄，下次播放时按当前系统默认输出设备重新打开
                                active = None;
                                continue;
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    } else {
                        rx.recv().map_err(|_| ())
                    };
                    let Ok(bytes) = msg else { break };

                    if active.is_none() {
                        match rodio::OutputStream::try_default() {
                            Ok(pair) => active = Some(pair),
                            Err(e) => {
                                eprintln!("[sound] failed to open default audio output: {e}");
                                continue;
                            }
                        }
                    }
                    let play_ok = active.as_ref().is_some_and(|(_, handle)| {
                        let Ok(source) = rodio::Decoder::new_wav(Cursor::new(bytes)) else {
                            return true;
                        };
                        match rodio::Sink::try_new(handle) {
                            Ok(sink) => {
                                sink.set_volume(0.8);
                                sink.append(source);
                                sink.detach();
                                true
                            }
                            Err(_) => false,
                        }
                    });
                    if !play_ok {
                        // 设备断开或失效：丢弃旧流并立即尝试用新默认设备重试一次
                        active = None;
                        if let Ok((stream, handle)) = rodio::OutputStream::try_default() {
                            if let Ok(source) = rodio::Decoder::new_wav(Cursor::new(bytes))
                                && let Ok(sink) = rodio::Sink::try_new(&handle)
                            {
                                sink.set_volume(0.8);
                                sink.append(source);
                                sink.detach();
                            }
                            active = Some((stream, handle));
                        }
                    }
                }
            });
        tx
    })
}

pub fn play(id: &str) {
    if let Some(bytes) = sound_bytes(id) {
        let _ = sender().try_send(bytes);
    }
}
