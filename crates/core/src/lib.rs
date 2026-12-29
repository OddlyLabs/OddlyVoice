pub mod audio;
pub mod jev;
pub mod llm;
pub mod local_finalize;
pub mod plugin;
pub mod selector;
pub mod system_speech;
pub mod util;
pub mod ws;

use anyhow::Result;
use std::sync::Arc;
use tokio::sync::mpsc;

/// 共享的 16kHz / mono / Int16 20ms（320 样本）音频帧，多渠道扇出零拷贝
pub type AudioFrame = Arc<[i16]>;
/// 音频帧流，发送端关闭即表示松手停录
pub type Audio = mpsc::Receiver<AudioFrame>;
/// 20 ms × 100 帧。每个实时消费者最多缓存两秒，不阻塞麦克风回调。
pub const AUDIO_QUEUE_FRAMES: usize = 100;

#[derive(Clone)]
pub struct AudioSender {
    tx: mpsc::Sender<AudioFrame>,
    overflow: tokio::sync::watch::Sender<bool>,
}

#[derive(Clone)]
pub struct AudioOverflow(tokio::sync::watch::Receiver<bool>);

pub fn audio_channel() -> (AudioSender, Audio, AudioOverflow) {
    let (tx, rx) = mpsc::channel(AUDIO_QUEUE_FRAMES);
    let (overflow, signal) = tokio::sync::watch::channel(false);
    (AudioSender { tx, overflow }, rx, AudioOverflow(signal))
}

impl AudioSender {
    pub fn send(&self, frame: AudioFrame) -> bool {
        if *self.overflow.borrow() {
            return false;
        }
        match self.tx.try_send(frame) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Closed(_)) => false,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.overflow.send_replace(true);
                false
            }
        }
    }
}

impl AudioOverflow {
    /// 正常 EOF 仍需等待引擎收尾，只有溢出才抢先终止识别。
    pub async fn wait(&mut self) {
        if self.0.wait_for(|&full| full).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    pub fn occurred(&self) -> bool {
        *self.0.borrow()
    }
}

pub type Partial = Box<dyn Fn(&str) + Send + Sync>;

#[async_trait::async_trait]
pub trait Engine: Send + Sync {
    /// 消费音频帧，中间结果通过 partial 回调推送，返回最终识别文本
    async fn run(&self, audio: Audio, partial: Partial) -> Result<String>;
    /// 预先建连或预热，缩短首包延迟
    async fn prewarm(&self) {}
}
