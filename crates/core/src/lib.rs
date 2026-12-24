pub mod audio;
pub mod jev;
pub mod llm;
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
pub type Audio = mpsc::UnboundedReceiver<AudioFrame>;
pub type Partial = Box<dyn Fn(&str) + Send + Sync>;

#[async_trait::async_trait]
pub trait Engine: Send + Sync {
    /// 消费音频帧，中间结果通过 partial 回调推送，返回最终识别文本
    async fn run(&self, audio: Audio, partial: Partial) -> Result<String>;
    /// 预先建连或预热，缩短首包延迟
    async fn prewarm(&self) {}
}
