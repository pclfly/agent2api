//! 本地新增：Bedrock / Vertex 的响应翻译机（上游 SSE/EventStream → Chat 帧）。
//!
//! 由官方 `forward/translate.rs` 以 `#[path]` 挂载成子模块；`TranslateMachine`
//! 只保留一个 `Custom(Machine)` 变体，本地两种协议的 push/finish/is_finished
//! 全在这里，上游改动自己的协议臂时不会与它们相邻。

use bytes::Bytes;

use crate::server::core::protocol::bedrock_outbound::ChatFromBedrockStream;
use crate::server::core::protocol::vertex_outbound::ChatFromVertexStream;

use super::super::OutboundKind;

/// 本地新增协议的翻译机（与上游各翻译器同一套 push/finish/is_finished 接口）。
pub(super) enum Machine {
    Bedrock(ChatFromBedrockStream),
    Vertex(ChatFromVertexStream),
}

impl Machine {
    pub(super) fn bedrock(model: &str) -> Self {
        Self::Bedrock(ChatFromBedrockStream::new(model))
    }

    pub(super) fn vertex(model: &str) -> Self {
        Self::Vertex(ChatFromVertexStream::new(model))
    }

    pub(super) fn push(&mut self, chunk: &[u8]) -> Vec<Bytes> {
        match self {
            Self::Bedrock(stream) => stream.push(chunk),
            Self::Vertex(stream) => stream.push(chunk),
        }
    }

    pub(super) fn finish(&mut self) -> Vec<Bytes> {
        match self {
            Self::Bedrock(stream) => stream.finish(),
            Self::Vertex(stream) => stream.finish(),
        }
    }

    pub(super) fn is_finished(&self) -> bool {
        match self {
            Self::Bedrock(stream) => stream.is_finished(),
            Self::Vertex(stream) => stream.is_finished(),
        }
    }
}

/// 测试夹具用的一条该协议的 `text_delta` 事件。
///
/// Vertex 与 Gemini 同为 SSE + candidates 载荷；Bedrock 是二进制 EventStream
/// 帧，这套 SSE 文本夹具不适用（帧级夹具在 `custom/protocol/bedrock_outbound.rs`）。
#[cfg(test)]
pub(super) fn delta_event(kind: OutboundKind, text: &str) -> String {
    match kind {
        OutboundKind::Vertex => format!(
            "data: {{\"candidates\":[{{\"content\":{{\"role\":\"model\",\"parts\":[{{\"text\":\"{text}\"}}]}},\"index\":0}}]}}\n\n"
        ),
        OutboundKind::Bedrock => {
            unreachable!("Bedrock 流为二进制帧，不走 SSE 文本夹具")
        }
        _ => String::new(),
    }
}
