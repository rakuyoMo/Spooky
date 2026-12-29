//! 自定义工具栏脚本流式 64 KiB 尾部输出缓冲，保证海量输出不爆内存且截断在合法 UTF-8 字符边界。

use std::collections::VecDeque;
use std::sync::Mutex;

use spooky_core::process::ProcessOutputSink;

/// 失败或完成后保留的合并输出尾部上限（64 KiB）。
pub(crate) const SCRIPT_OUTPUT_LIMIT: usize = 64 * 1024;

/// 内部可变状态：有界双端队列与是否发生过头部丢弃的标记。
struct TailBufferState {
    /// 保留最近至多 `limit` 字节的环形队列。
    bytes: VecDeque<u8>,

    /// 允许保留的最大字节数。
    limit: usize,

    /// 是否至少丢弃过 1 个头部字节（用于决定解码前是否需要跳过被截断的前导 UTF-8 续字节）。
    truncated: bool,
}

/// 线程安全的固定容量滑动尾部输出缓冲，实现了 `ProcessOutputSink` 供 `execute_local_process` 实时写入。
pub(crate) struct TailOutputBuffer {
    /// 受互斥锁保护的尾部字节队列。
    state: Mutex<TailBufferState>,
}

impl TailOutputBuffer {
    /// 使用默认 64 KiB 上限创建尾部输出缓冲。
    pub(crate) fn with_default_limit() -> Self {
        Self::new(SCRIPT_OUTPUT_LIMIT)
    }

    /// 使用指定字节上限创建尾部输出缓冲。
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(TailBufferState {
                bytes: VecDeque::new(),
                limit,
                truncated: false,
            }),
        }
    }

    /// 追加一段原始输出字节，超出上限时从头部丢弃最旧字节。
    pub(crate) fn push(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let limit = guard.limit;

        if limit == 0 {
            guard.truncated = true;
            return;
        }

        if data.len() >= limit {
            if !guard.bytes.is_empty() || data.len() > limit {
                guard.truncated = true;
            }

            guard.bytes.clear();
            guard.bytes.extend(&data[data.len() - limit..]);
            return;
        }

        let total = guard.bytes.len() + data.len();

        if total > limit {
            let overflow = total - limit;
            guard.bytes.drain(..overflow);
            guard.truncated = true;
        }

        guard.bytes.extend(data);
    }

    /// 将当前保留的尾部字节按合法 UTF-8 字符边界解码为字符串。
    pub(crate) fn to_utf8_string(&self) -> String {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let mut contiguous = Vec::with_capacity(guard.bytes.len());
        let (front, back) = guard.bytes.as_slices();
        contiguous.extend_from_slice(front);
        contiguous.extend_from_slice(back);

        decode_utf8_tail(&contiguous, guard.truncated)
    }
}

impl ProcessOutputSink for TailOutputBuffer {
    fn on_output(&self, data: &[u8], _is_error: bool) {
        self.push(data);
    }
}

/// 将尾部字节切片解码为 UTF-8 文本；若发生过头部截断，则最多跳过开头 3 个被截断残留的 UTF-8 续字节（`10xxxxxx`）。
fn decode_utf8_tail(bytes: &[u8], truncated: bool) -> String {
    let mut start = 0usize;

    if truncated {
        // 合法 UTF-8 字符最长 4 字节，左截断最多遗留 3 个续字节（`0x80..=0xBF`）；设上限避免吞掉连续非 UTF-8 字节。
        while start < bytes.len() && start < 3 && (bytes[start] & 0xC0) == 0x80 {
            start += 1;
        }
    }

    String::from_utf8_lossy(&bytes[start..]).into_owned()
}
