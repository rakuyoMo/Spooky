//! 远端常驻通道 v3 二进制帧编解码、体检分割器、完成帧过滤、流式口令脱敏与记录解析。

use std::borrow::Cow;
use std::fmt;
use std::ops::Range;

use crate::callback::redact_bytes;
use crate::process::ProcessTerminationStatus;
use crate::working_copy::is_valid_object_id;

use super::{RemoteCommandResult, RemoteFileRecord, SshError, SshErrorKind, SshOperationError};

/// 常驻通道 v3 协议版本号。
pub const SERVE_VERSION: u32 = 3;

/// 就绪帧能力位：支持对标准输出执行 raw deflate 压缩。
pub const COMPRESSION_CAPABILITY: u8 = 1;

/// 就绪帧能力位：支持按单请求标准输出滑动窗口流控。
pub const STDOUT_FLOW_CONTROL_CAPABILITY: u8 = 2;

/// 执行请求帧标志位：允许远端压缩该请求的标准输出。
pub const FLAG_COMPRESS_STDOUT: u8 = 1;

/// 执行请求帧标志位：启用流式标准输入写入与滑动窗口确认。
pub const FLAG_STREAM_STDIN: u8 = 2;

/// 执行请求帧标志位：启用单请求标准输出滑动窗口流控。
pub const FLAG_FLOW_CONTROL_STDOUT: u8 = 4;

/// 单帧未压缩标准输出或标准错误的最大负载字节数（64 KiB）。
pub const FRAME_CHUNK_LIMIT: usize = 64 * 1024;

/// 单帧压缩标准输出的最大负载字节数（65 KiB，预留压缩膨胀余量）。
pub const FRAME_COMPRESSED_CHUNK_LIMIT: usize = 65 * 1024;

/// 单个内联请求帧的默认大小上限（1 MiB）。
pub const FRAME_INLINE_REQUEST_LIMIT: usize = 1024 * 1024;

/// 单帧回调请求或应答的最大负载字节数（8 MiB）。
pub const FRAME_CALLBACK_LIMIT: usize = 8 * 1024 * 1024;

/// 远端流式标准输入滑动窗口容量（1 MiB）。
pub const STDIN_WINDOW_BYTES: usize = 1024 * 1024;

/// 远端单请求标准输出滑动窗口容量（2 MiB）。
pub const STDOUT_WINDOW_BYTES: usize = 2 * 1024 * 1024;

/// 每消费指定字节数的原始未压缩标准输出后向远端发回一次 `STDOUT_ACK`（512 KiB）。
pub const STDOUT_ACK_THRESHOLD: usize = 512 * 1024;

/// 帧头固定长度（4 字节大端负载长度 + 1 字节类型 + 4 字节大端标识）。
const FRAME_HEADER_BYTES: usize = 9;

/// 体检脚本宣告帧的总字节数（`\x1E` + 32 字节小写 hex + `\x1F`）。
const HEALTH_ANNOUNCEMENT_LEN: usize = 34;

/// 体检分隔帧在随机标记之后、`\x1F` 之前允许的最大负载长度。
const HEALTH_BODY_LIMIT: usize = 16;

/// 完成帧尾部延迟匹配保留的最大字节上限。
const OUTPUT_FILTER_TAIL_LIMIT: usize = 128;

/// 脱敏替换后写入输出流的占位字节切片。
const REDACTED_BYTES: &[u8] = b"[REDACTED]";

/// 解码远端常驻通道帧时遇到非法长度、未知类型或非法负载值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidFrame;

impl fmt::Display for InvalidFrame {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("invalid remote serve frame")
    }
}

impl std::error::Error for InvalidFrame {}

/// 常驻通道 v3 从远端（B → A）解码出的帧事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameEvent {
    /// 通道就绪通知，携带协议版本与远端能力位。
    Ready {
        /// 远端报告的协议版本号。
        version: u32,

        /// 远端能力标志位集合。
        capabilities: u8,
    },

    /// 某个请求的一段未压缩标准输出分片。
    Stdout {
        /// 请求标识。
        id: u32,

        /// 输出分片字节。
        data: Vec<u8>,
    },

    /// 某个请求的一段标准错误分片。
    Stderr {
        /// 请求标识。
        id: u32,

        /// 错误输出分片字节。
        data: Vec<u8>,
    },

    /// 某个请求的远端进程退出通知。
    Exit {
        /// 请求标识。
        id: u32,

        /// 退出码（被信号终止时为 `128 + signal`）。
        code: u8,
    },

    /// 某个请求的一段 raw deflate 压缩标准输出分片。
    StdoutCompressed {
        /// 请求标识。
        id: u32,

        /// 压缩数据分片字节。
        data: Vec<u8>,
    },

    /// 往返时延探测的立即应答。
    ProbeReply {
        /// 与发送端探测帧一致的探测标识。
        id: u32,
    },

    /// 流式标准输入写入子进程管道后的累计字节确认。
    StdinAck {
        /// 请求标识。
        id: u32,

        /// 本次确认已写入管道的字节数。
        bytes: u32,
    },

    /// 远端包装器经通道发回的一条完整 JSON 回调请求。
    CallbackRequest {
        /// 回调通道分配的非零回调标识。
        id: u32,

        /// 完整 JSON 负载字节（不含换行符）。
        payload: Vec<u8>,
    },

    /// 远端进程组取消子进程的确认结果。
    CancelResult {
        /// 取消请求的标识。
        id: u32,

        /// 是否已确认目标操作进程组退出。
        confirmed: bool,
    },
}

/// 编码 A → B 的 `EXEC_START` 请求帧（类型 1）。
pub fn encode_exec_start(
    req_id: u32,
    args: &[String],
    initial_stdin: &[u8],
    compress_stdout: bool,
    stream_stdin: bool,
    flow_control_stdout: bool,
) -> Vec<u8> {
    let flags = (if compress_stdout {
        FLAG_COMPRESS_STDOUT
    } else {
        0
    }) | (if stream_stdin { FLAG_STREAM_STDIN } else { 0 })
        | (if flow_control_stdout {
            FLAG_FLOW_CONTROL_STDOUT
        } else {
            0
        });

    let payload_len =
        1 + 4 + args.iter().map(|arg| 4 + arg.len()).sum::<usize>() + initial_stdin.len();

    let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES + payload_len);
    append_frame_header(&mut frame, payload_len, 1, req_id);
    frame.push(flags);
    frame.extend_from_slice(&(args.len() as u32).to_be_bytes());

    for arg in args {
        frame.extend_from_slice(&(arg.len() as u32).to_be_bytes());
        frame.extend_from_slice(arg.as_bytes());
    }

    frame.extend_from_slice(initial_stdin);
    frame
}

/// 计算 `encode_exec_start` 编码后的总字节数，用于判断是否适合内联走常驻通道。
pub fn exec_start_size(args: &[String], initial_stdin_len: usize) -> usize {
    FRAME_HEADER_BYTES
        + 1
        + 4
        + args.iter().map(|arg| 4 + arg.len()).sum::<usize>()
        + initial_stdin_len
}

/// 编码 A → B 的 `ABORT` 放弃请求帧（类型 2）。
pub fn encode_abort(req_id: u32) -> Vec<u8> {
    let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES);
    append_frame_header(&mut frame, 0, 2, req_id);
    frame
}

/// 编码 A → B 的 `PROBE` 探测帧（类型 3）。
pub fn encode_probe(probe_id: u32) -> Vec<u8> {
    let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES);
    append_frame_header(&mut frame, 0, 3, probe_id);
    frame
}

/// 编码 A → B 的 `STDIN_DATA` 流式标准输入数据块帧（类型 4）。
pub fn encode_stdin_data(req_id: u32, chunk: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES + chunk.len());
    append_frame_header(&mut frame, chunk.len(), 4, req_id);
    frame.extend_from_slice(chunk);
    frame
}

/// 编码 A → B 的 `STDIN_EOF` 流式标准输入结束帧（类型 5）。
pub fn encode_stdin_eof(req_id: u32) -> Vec<u8> {
    let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES);
    append_frame_header(&mut frame, 0, 5, req_id);
    frame
}

/// 编码 A → B 的 `CANCEL` 远端进程组取消帧（类型 6）。
pub fn encode_cancel(cancel_id: u32, target_req_id: u32, grace_ms: u32, op_uuid: &str) -> Vec<u8> {
    let uuid_bytes = op_uuid.as_bytes();
    let payload_len = 8 + uuid_bytes.len();
    let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES + payload_len);

    append_frame_header(&mut frame, payload_len, 6, cancel_id);
    frame.extend_from_slice(&target_req_id.to_be_bytes());
    frame.extend_from_slice(&grace_ms.to_be_bytes());
    frame.extend_from_slice(uuid_bytes);
    frame
}

/// 编码 A → B 的 `CALLBACK_RESP` 回调应答帧（类型 7）。
pub fn encode_callback_response(callback_id: u32, json_bytes: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES + json_bytes.len());
    append_frame_header(&mut frame, json_bytes.len(), 7, callback_id);
    frame.extend_from_slice(json_bytes);
    frame
}

/// 编码 A → B 的 `STDOUT_ACK` 标准输出滑动窗口确认帧（类型 8）。
pub fn encode_stdout_ack(req_id: u32, bytes: u32) -> Vec<u8> {
    let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES + 4);
    append_frame_header(&mut frame, 4, 8, req_id);
    frame.extend_from_slice(&bytes.to_be_bytes());
    frame
}

/// 追加 9 字节公共帧头。
fn append_frame_header(buffer: &mut Vec<u8>, payload_len: usize, frame_type: u8, id: u32) {
    let wire_length = (5 + payload_len) as u32;
    buffer.extend_from_slice(&wire_length.to_be_bytes());
    buffer.push(frame_type);
    buffer.extend_from_slice(&id.to_be_bytes());
}

/// 逐块流式解码远端（B → A）v3 协议帧的状态机，支持任意分片边界并立即交付流式输出。
#[derive(Debug, Default)]
pub struct FrameDecoder {
    /// 正在累积的 9 字节帧头。
    header: Vec<u8>,

    /// 当前帧的类型号。
    frame_type: u8,

    /// 当前帧携带的标识（或 `Ready` 帧中的版本号）。
    identifier: u32,

    /// 当前帧尚未读取的剩余负载字节数。
    remaining: usize,

    /// 需要完整攒齐后一次交付的帧负载缓冲（如 `StdinAck` 与 `CallbackRequest`）。
    buffered_payload: Vec<u8>,

    /// 解码器是否已因协议违例进入不可恢复错误状态。
    failed: bool,
}

impl FrameDecoder {
    /// 创建全新的 v3 帧流式解码器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入一段原始字节流，按到达顺序切分并返回已产出的帧事件。
    pub fn decode(&mut self, data: &[u8]) -> Result<Vec<FrameEvent>, InvalidFrame> {
        if self.failed {
            return Err(InvalidFrame);
        }

        let mut events = Vec::new();
        let mut index = 0usize;

        while index < data.len() {
            if self.header.len() < FRAME_HEADER_BYTES {
                let take = (FRAME_HEADER_BYTES - self.header.len()).min(data.len() - index);
                self.header.extend_from_slice(&data[index..index + take]);
                index += take;

                if self.header.len() == FRAME_HEADER_BYTES
                    && let Err(err) = self.begin_frame(&mut events)
                {
                    self.failed = true;
                    return Err(err);
                }

                continue;
            }

            let take = self.remaining.min(data.len() - index);
            let segment = &data[index..index + take];
            index += take;
            self.remaining -= take;

            if let Err(err) = self.consume_segment(segment, &mut events) {
                self.failed = true;
                return Err(err);
            }

            if self.remaining == 0 {
                self.header.clear();
            }
        }

        Ok(events)
    }

    /// 解析 9 字节帧头并校验类型与负载长度范围，零负载帧在此处立即完成。
    fn begin_frame(&mut self, events: &mut Vec<FrameEvent>) -> Result<(), InvalidFrame> {
        let length = u32::from_be_bytes([
            self.header[0],
            self.header[1],
            self.header[2],
            self.header[3],
        ]) as usize;

        if length < 5 {
            return Err(InvalidFrame);
        }

        self.frame_type = self.header[4];
        self.identifier = u32::from_be_bytes([
            self.header[5],
            self.header[6],
            self.header[7],
            self.header[8],
        ]);
        self.remaining = length - 5;
        self.buffered_payload.clear();

        match self.frame_type {
            0 | 3 | 8 => {
                if self.remaining != 1 {
                    return Err(InvalidFrame);
                }
            }

            1 | 2 => {
                if self.remaining > FRAME_CHUNK_LIMIT {
                    return Err(InvalidFrame);
                }
            }

            4 => {
                if self.remaining > FRAME_COMPRESSED_CHUNK_LIMIT {
                    return Err(InvalidFrame);
                }
            }

            5 => {
                if self.remaining != 0 {
                    return Err(InvalidFrame);
                }

                events.push(FrameEvent::ProbeReply {
                    id: self.identifier,
                });
            }

            6 => {
                if self.remaining != 4 {
                    return Err(InvalidFrame);
                }
            }

            7 => {
                if self.remaining > FRAME_CALLBACK_LIMIT {
                    return Err(InvalidFrame);
                }

                if self.remaining == 0 {
                    events.push(FrameEvent::CallbackRequest {
                        id: self.identifier,
                        payload: Vec::new(),
                    });
                }
            }

            _ => return Err(InvalidFrame),
        }

        if self.remaining == 0 {
            self.header.clear();
        }

        Ok(())
    }

    /// 处理当前帧的一段负载切片，按帧类型执行流式直出或整帧缓冲。
    fn consume_segment(
        &mut self,
        segment: &[u8],
        events: &mut Vec<FrameEvent>,
    ) -> Result<(), InvalidFrame> {
        match self.frame_type {
            0 => {
                events.push(FrameEvent::Ready {
                    version: self.identifier,
                    capabilities: segment[0],
                });
            }

            1 => {
                events.push(FrameEvent::Stdout {
                    id: self.identifier,
                    data: segment.to_vec(),
                });
            }

            2 => {
                events.push(FrameEvent::Stderr {
                    id: self.identifier,
                    data: segment.to_vec(),
                });
            }

            3 => {
                events.push(FrameEvent::Exit {
                    id: self.identifier,
                    code: segment[0],
                });
            }

            4 => {
                events.push(FrameEvent::StdoutCompressed {
                    id: self.identifier,
                    data: segment.to_vec(),
                });
            }

            6 => {
                self.buffered_payload.extend_from_slice(segment);

                if self.remaining == 0 {
                    let bytes = u32::from_be_bytes([
                        self.buffered_payload[0],
                        self.buffered_payload[1],
                        self.buffered_payload[2],
                        self.buffered_payload[3],
                    ]);
                    self.buffered_payload.clear();

                    events.push(FrameEvent::StdinAck {
                        id: self.identifier,
                        bytes,
                    });
                }
            }

            7 => {
                self.buffered_payload.extend_from_slice(segment);

                if self.remaining == 0 {
                    let payload = std::mem::take(&mut self.buffered_payload);

                    events.push(FrameEvent::CallbackRequest {
                        id: self.identifier,
                        payload,
                    });
                }
            }

            8 => {
                let confirmed = match segment[0] {
                    0 => false,
                    1 => true,
                    _ => return Err(InvalidFrame),
                };

                events.push(FrameEvent::CancelResult {
                    id: self.identifier,
                    confirmed,
                });
            }

            _ => return Err(InvalidFrame),
        }

        Ok(())
    }
}

/// 体检输出中切出的一帧完整步骤结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthSplitterFrame {
    /// 该步骤产生的输出字节。
    pub output: Vec<u8>,

    /// 分隔帧携带的退出码。
    pub code: i32,

    /// 分隔帧结束后的流字节偏移。
    pub end: usize,
}

/// 单次向 `HealthSplitter` 喂入数据块后得到的切分结果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HealthSplitterScan {
    /// 按接收顺序释放出的原始字节（不含转入通道标记及之后的数据）。
    pub released: Vec<u8>,

    /// 本次数据块内完整切出的步骤分隔帧列表。
    pub frames: Vec<HealthSplitterFrame>,

    /// 若读到 `:channel` 标记，则携带其后全部属于常驻通道的字节。
    pub channel: Option<Vec<u8>>,
}

/// 体检前导分隔帧流式切割器：识别 `\x1E<32位hex>\x1F` 宣告、`\x1E<marker>:<code>\x1F` 分隔帧与 `:channel` 切换标记。
#[derive(Debug, Default)]
pub struct HealthSplitter {
    /// 宣告中解析出的 32 字节小写十六进制标记。
    marker: Option<Vec<u8>>,

    /// 宣告或分隔帧格式损坏时置为 `true`，之后不再切分。
    is_malformed: bool,

    /// 宣告末尾在整条输出流中的字节偏移。
    announcement_end: usize,

    /// 当前步骤尚未遇到结束分隔帧的累积输出。
    output: Vec<u8>,

    /// 尚未消费完毕的待扫描缓冲区。
    pending: Vec<u8>,

    /// 已通过 `release` 交付的总字节数。
    offset: usize,
}

impl HealthSplitter {
    /// 创建全新的体检前导切割器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 返回宣告中的 32 字节随机标记；尚未读到宣告时为 `None`。
    pub fn marker(&self) -> Option<&[u8]> {
        self.marker.as_deref()
    }

    /// 返回是否因宣告或分隔帧格式错误而终止切分。
    pub fn is_malformed(&self) -> bool {
        self.is_malformed
    }

    /// 返回宣告帧末尾在流中的字节偏移。
    pub fn announcement_end(&self) -> usize {
        self.announcement_end
    }

    /// 喂入一段体检流字节，切分其中的步骤分隔帧并检测通道切换标记。
    pub fn receive(&mut self, data: &[u8]) -> HealthSplitterScan {
        let mut scan = HealthSplitterScan::default();
        let mut cursor = 0usize;
        self.pending.extend_from_slice(data);

        while scan.channel.is_none() && self.advance(&mut cursor, &mut scan) {}

        if scan.channel.is_none() {
            self.pending.drain(..cursor);
        } else {
            self.pending.clear();
        }

        scan
    }

    /// 读取结束时交付仍留在缓冲区中的尾部未决字节。
    pub fn finish(&mut self) -> Vec<u8> {
        self.offset += self.pending.len();
        std::mem::take(&mut self.pending)
    }

    /// 从当前游标继续推进一次切分，返回是否应继续扫描剩余数据。
    fn advance(&mut self, cursor: &mut usize, scan: &mut HealthSplitterScan) -> bool {
        if self.is_malformed {
            self.release(self.pending.len(), cursor, scan, false);
            return false;
        }

        if let Some(marker) = self.marker.clone() {
            self.find_frame(&marker, cursor, scan)
        } else {
            self.find_announcement(cursor, scan)
        }
    }

    /// 查找首个 `\x1E` 并校验紧随其后的 32 个小写十六进制字符与 `\x1F`。
    fn find_announcement(&mut self, cursor: &mut usize, scan: &mut HealthSplitterScan) -> bool {
        let Some(rel_start) = self.pending[*cursor..]
            .iter()
            .position(|&byte| byte == 0x1E)
        else {
            self.release(self.pending.len(), cursor, scan, false);
            return false;
        };

        let start = *cursor + rel_start;
        self.release(start, cursor, scan, false);

        if self.pending.len() - start < HEALTH_ANNOUNCEMENT_LEN {
            return false;
        }

        let candidate = &self.pending[start + 1..start + HEALTH_ANNOUNCEMENT_LEN - 1];
        let is_hex = candidate
            .iter()
            .all(|&byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));

        if !is_hex || self.pending[start + HEALTH_ANNOUNCEMENT_LEN - 1] != 0x1F {
            self.is_malformed = true;
            return true;
        }

        self.marker = Some(candidate.to_vec());
        self.release(start + HEALTH_ANNOUNCEMENT_LEN, cursor, scan, false);
        self.announcement_end = self.offset;
        true
    }

    /// 查找下一个 `\x1E<marker>` 分隔帧或 `:channel` 切换标记。
    fn find_frame(
        &mut self,
        marker: &[u8],
        cursor: &mut usize,
        scan: &mut HealthSplitterScan,
    ) -> bool {
        let mut opening = Vec::with_capacity(1 + marker.len());
        opening.push(0x1E);
        opening.extend_from_slice(marker);

        let Some(rel_head) = find_subslice(&self.pending[*cursor..], &opening) else {
            // 末尾少于开口标记长度的字节可能跨越块边界，暂留到下一块再判断。
            let kept = self
                .pending
                .len()
                .saturating_sub(opening.len() - 1)
                .max(*cursor);
            self.release(kept, cursor, scan, true);
            return false;
        };

        let head_start = *cursor + rel_head;
        let head_end = head_start + opening.len();
        self.release(head_start, cursor, scan, true);

        let window_end = self.pending.len().min(head_end + HEALTH_BODY_LIMIT);
        let window = &self.pending[head_end..window_end];

        let Some(rel_tail) = window.iter().position(|&byte| byte == 0x1F) else {
            self.is_malformed = window.len() == HEALTH_BODY_LIMIT;
            return self.is_malformed;
        };

        let tail = head_end + rel_tail;
        let body = &self.pending[head_end..tail];

        if body == b":channel" {
            scan.channel = Some(self.pending[tail + 1..].to_vec());
            return false;
        }

        let code = if body.first() == Some(&b':') {
            std::str::from_utf8(&body[1..])
                .ok()
                .and_then(|text| text.parse::<i32>().ok())
        } else {
            None
        };

        let Some(code) = code else {
            self.is_malformed = true;
            return true;
        };

        let frame_output = std::mem::take(&mut self.output);
        self.release(tail + 1, cursor, scan, false);

        scan.frames.push(HealthSplitterFrame {
            output: frame_output,
            code,
            end: self.offset,
        });
        true
    }

    /// 释放 `cursor..end` 区间字节，并在 `as_output` 为真时记入当前步骤输出。
    fn release(
        &mut self,
        end: usize,
        cursor: &mut usize,
        scan: &mut HealthSplitterScan,
        as_output: bool,
    ) {
        if end <= *cursor {
            return;
        }

        let bytes = &self.pending[*cursor..end];
        scan.released.extend_from_slice(bytes);

        if as_output {
            self.output.extend_from_slice(bytes);
        }

        self.offset += end - *cursor;
        *cursor = end;
    }
}

/// 远端包装器完成帧过滤器：在 stderr 流式输出期间延迟匹配尾部完成帧，结束时剥离并恢复退出状态。
#[derive(Debug)]
pub struct OutputFilter {
    /// 匹配的唯一标记前缀（`\x1ESPOOKY:<op_uuid>:`）。
    marker: Vec<u8>,

    /// 暂存在尾部、可能属于完成帧前缀的字节缓冲。
    tail: Vec<u8>,

    /// 已经向实时订阅者发出过的 stderr 字节总数。
    emitted: usize,
}

impl OutputFilter {
    /// 为指定操作 UUID 构造完成帧过滤器。
    pub fn new(operation: &str) -> Self {
        Self {
            marker: format!("\x1eSPOOKY:{operation}:").into_bytes(),
            tail: Vec::new(),
            emitted: 0,
        }
    }

    /// 接收一段 stderr 数据分片，立即返回可安全展示给用户的前段字节。
    pub fn receive_stderr(&mut self, data: &[u8]) -> Vec<u8> {
        self.tail.extend_from_slice(data);

        let retained = match find_subslice_rev(&self.tail, &self.marker) {
            Some(pos) if self.tail.len() - pos <= OUTPUT_FILTER_TAIL_LIMIT => self.tail.len() - pos,

            _ => longest_suffix_prefix(&self.tail, &self.marker),
        };

        if self.tail.len() <= retained {
            return Vec::new();
        }

        let release_len = self.tail.len() - retained;
        let chunk: Vec<u8> = self.tail.drain(..release_len).collect();
        self.emitted += chunk.len();
        chunk
    }

    /// 取出当前滞留在尾部缓冲中的全部字节（常用于缺失完成帧时的异常收尾）。
    pub fn drain_tail(&mut self) -> Vec<u8> {
        let drained = std::mem::take(&mut self.tail);
        self.emitted += drained.len();
        drained
    }

    /// 校验并剥离原始 `stderr` 末尾的完成帧，返回清洗后的结果与尚未实时推送的剩余 stderr 字节。
    pub fn completed(
        &mut self,
        raw: RemoteCommandResult,
    ) -> Result<(RemoteCommandResult, Vec<u8>), SshOperationError> {
        let marker_pos = if raw.stderr.last() == Some(&0x1F) {
            find_subslice_rev(&raw.stderr, &self.marker)
        } else {
            None
        };

        let Some(pos) = marker_pos else {
            if raw.exit_code() == Some(255) {
                return Err(SshOperationError::Connection(SshError::with_result(
                    SshErrorKind::Unavailable,
                    raw,
                )));
            }

            return Err(SshOperationError::Connection(SshError::with_result(
                SshErrorKind::ProtocolFailure,
                raw,
            )));
        };

        let fields_bytes = &raw.stderr[pos + self.marker.len()..raw.stderr.len() - 1];
        let fields_text = String::from_utf8_lossy(fields_bytes);
        let fields: Vec<&str> = fields_text.split(':').collect();

        if fields.len() != 3 {
            return Err(SshOperationError::Connection(SshError::with_result(
                SshErrorKind::ProtocolFailure,
                raw,
            )));
        }

        let Ok(code) = fields[0].parse::<i32>() else {
            return Err(SshOperationError::Connection(SshError::with_result(
                SshErrorKind::ProtocolFailure,
                raw,
            )));
        };

        let Ok(signal) = fields[1].parse::<i32>() else {
            return Err(SshOperationError::Connection(SshError::with_result(
                SshErrorKind::ProtocolFailure,
                raw,
            )));
        };

        let is_cancelled = match fields[2] {
            "0" => false,
            "1" => true,
            _ => {
                return Err(SshOperationError::Connection(SshError::with_result(
                    SshErrorKind::ProtocolFailure,
                    raw,
                )));
            }
        };

        if !(0..=255).contains(&code) || !(0..=127).contains(&signal) {
            return Err(SshOperationError::Connection(SshError::with_result(
                SshErrorKind::ProtocolFailure,
                raw,
            )));
        }

        let clean_stderr = raw.stderr[..pos].to_vec();
        let trailing_stderr = if clean_stderr.len() > self.emitted {
            clean_stderr[self.emitted..].to_vec()
        } else {
            Vec::new()
        };

        self.tail.clear();
        self.emitted = clean_stderr.len();

        let termination = Some(if signal == 0 {
            ProcessTerminationStatus::Exited(code)
        } else {
            ProcessTerminationStatus::Signaled(signal)
        });

        let cleaned = RemoteCommandResult {
            arguments: raw.arguments,
            stdout: raw.stdout,
            stderr: clean_stderr,
            termination,
            is_cancelled,
        };

        if cleaned.is_cancelled {
            return Err(SshOperationError::Cancelled(cleaned));
        }

        Ok((cleaned, trailing_stderr))
    }
}

/// 从参数列表的 URL 凭据片段提取原始密码及百分号解码后的密码字节集合。
pub fn extract_url_passwords(arguments: &[String]) -> Vec<Vec<u8>> {
    let mut passwords = Vec::new();

    for argument in arguments {
        let bytes = argument.as_bytes();

        for range in url_password_ranges(bytes) {
            let raw_bytes = &bytes[range];
            passwords.push(raw_bytes.to_vec());

            // Git 实际认证与错误回显可能使用百分号解码后的口令原文。
            if let Some(decoded) = percent_decode_utf8(raw_bytes)
                && decoded != raw_bytes
            {
                passwords.push(decoded);
            }
        }
    }

    passwords
}

/// 将单个命令参数内所有 URL 密码片段不可逆地替换为 `[REDACTED]`。
pub fn redact_url_passwords_in_arg(argument: &str) -> String {
    let bytes = argument.as_bytes();
    let ranges = url_password_ranges(bytes);

    if ranges.is_empty() {
        return argument.to_owned();
    }

    let mut output = Vec::with_capacity(bytes.len());
    let mut position = 0usize;

    for range in ranges {
        output.extend_from_slice(&bytes[position..range.start]);
        output.extend_from_slice(REDACTED_BYTES);
        position = range.end;
    }

    output.extend_from_slice(&bytes[position..]);
    String::from_utf8_lossy(&output).into_owned()
}

/// 跨数据块流式口令脱敏器：在没有敏感口令时走零拷贝快速路径，有敏感口令时保留跨块前缀边界。
#[derive(Debug, Default)]
pub struct OutputRedactor {
    /// 构造时从命令参数 URL 提取的原始与解码密码列表。
    url_passwords: Vec<Vec<u8>>,

    /// 标准输出跨块前缀滞留缓冲。
    stdout_buf: Vec<u8>,

    /// 标准错误跨块前缀滞留缓冲。
    stderr_buf: Vec<u8>,
}

impl OutputRedactor {
    /// 使用命令原始参数列表初始化脱敏器，提前抽取其中的 URL 密码。
    pub fn new(arguments: &[String]) -> Self {
        Self {
            url_passwords: extract_url_passwords(arguments),
            stdout_buf: Vec::new(),
            stderr_buf: Vec::new(),
        }
    }

    /// 处理一段标准输出分片，无敏感值且无滞留缓冲时直接零拷贝借用返回。
    pub fn push_stdout<'a>(
        &mut self,
        data: &'a [u8],
        dynamic_secrets: &[Vec<u8>],
    ) -> Cow<'a, [u8]> {
        Self::push_stream(
            &self.url_passwords,
            &mut self.stdout_buf,
            data,
            dynamic_secrets,
        )
    }

    /// 处理一段标准错误分片，无敏感值且无滞留缓冲时直接零拷贝借用返回。
    pub fn push_stderr<'a>(
        &mut self,
        data: &'a [u8],
        dynamic_secrets: &[Vec<u8>],
    ) -> Cow<'a, [u8]> {
        Self::push_stream(
            &self.url_passwords,
            &mut self.stderr_buf,
            data,
            dynamic_secrets,
        )
    }

    /// 命令结束后排空两条管道滞留的尾部字节并完成最终脱敏。
    pub fn finish(&mut self, dynamic_secrets: &[Vec<u8>]) -> (Vec<u8>, Vec<u8>) {
        let secrets = self.combined_secrets(dynamic_secrets);
        let stdout = consume_buffer(&mut self.stdout_buf, &secrets, true);
        let stderr = consume_buffer(&mut self.stderr_buf, &secrets, true);
        (stdout, stderr)
    }

    /// 使用静态 URL 密码与动态回调口令脱敏单个字节切片；无敏感值时直接返回原字节拷贝。
    pub fn redact_bytes_with(&self, data: &[u8], dynamic_secrets: &[Vec<u8>]) -> Vec<u8> {
        let secrets = self.combined_secrets(dynamic_secrets);

        if secrets.is_empty() {
            return data.to_vec();
        }

        redact_bytes(data, &secrets)
    }

    /// 对命令最终收集到的结果对象执行完整脱敏替换。
    pub fn redact_result(
        &self,
        mut result: RemoteCommandResult,
        dynamic_secrets: &[Vec<u8>],
    ) -> RemoteCommandResult {
        let secrets = self.combined_secrets(dynamic_secrets);

        if secrets.is_empty() {
            return result;
        }

        result.stdout = redact_bytes(&result.stdout, &secrets);
        result.stderr = redact_bytes(&result.stderr, &secrets);
        result
    }

    /// 执行单路输出流的快速路径判定或跨块前缀滞留脱敏。
    fn push_stream<'a>(
        url_passwords: &[Vec<u8>],
        buffer: &mut Vec<u8>,
        data: &'a [u8],
        dynamic_secrets: &[Vec<u8>],
    ) -> Cow<'a, [u8]> {
        let has_secrets = url_passwords.iter().any(|secret| !secret.is_empty())
            || dynamic_secrets.iter().any(|secret| !secret.is_empty());

        if !has_secrets {
            if buffer.is_empty() {
                return Cow::Borrowed(data);
            }

            let mut flushed = std::mem::take(buffer);
            flushed.extend_from_slice(data);
            return Cow::Owned(flushed);
        }

        let mut secrets = Vec::with_capacity(url_passwords.len() + dynamic_secrets.len());
        secrets.extend(
            url_passwords
                .iter()
                .filter(|secret| !secret.is_empty())
                .cloned(),
        );
        secrets.extend(
            dynamic_secrets
                .iter()
                .filter(|secret| !secret.is_empty())
                .cloned(),
        );
        secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        secrets.dedup();

        buffer.extend_from_slice(data);
        Cow::Owned(consume_buffer(buffer, &secrets, false))
    }

    /// 合并静态 URL 密码与动态回调口令，按长度降序排列并去重。
    fn combined_secrets(&self, dynamic_secrets: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let mut secrets = Vec::with_capacity(self.url_passwords.len() + dynamic_secrets.len());
        secrets.extend(
            self.url_passwords
                .iter()
                .filter(|secret| !secret.is_empty())
                .cloned(),
        );
        secrets.extend(
            dynamic_secrets
                .iter()
                .filter(|secret| !secret.is_empty())
                .cloned(),
        );
        secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        secrets.dedup();
        secrets
    }
}

/// 解析远端包装器 `read` 子命令输出的多条二进制文件记录。
pub fn parse_file_records(output: &[u8], expected_count: usize) -> Option<Vec<RemoteFileRecord>> {
    let mut records = Vec::with_capacity(expected_count);
    let mut index = 0usize;

    while records.len() < expected_count && index < output.len() {
        let kind = output[index];
        index += 1;

        if kind == 0 {
            records.push(RemoteFileRecord::Missing);
            continue;
        }

        if !matches!(kind, 1 | 2) || output.len() - index < 16 {
            return None;
        }

        let modified_unix_secs = u64::from_be_bytes(output[index..index + 8].try_into().ok()?);
        let size = u64::from_be_bytes(output[index + 8..index + 16].try_into().ok()?);
        index += 16;

        if kind == 2 {
            records.push(RemoteFileRecord::Oversized { modified_unix_secs });
            continue;
        }

        let remaining = output.len() - index;

        if size > remaining as u64 {
            return None;
        }

        let size_usize = usize::try_from(size).ok()?;
        let end = index + size_usize;
        records.push(RemoteFileRecord::Content {
            data: output[index..end].to_vec(),
            modified_unix_secs,
        });
        index = end;
    }

    if records.len() == expected_count && index == output.len() {
        Some(records)
    } else {
        None
    }
}

/// 解析 `git for-each-ref --format=%(refname)%00%(objectname)` 输出的引用与对象哈希映射列表。
pub fn parse_remote_references(output: &[u8]) -> Result<Vec<(String, String)>, SshError> {
    let mut references = Vec::new();

    for line in output.split(|&byte| byte == b'\n') {
        if line.is_empty() {
            continue;
        }

        let mut parts = line.split(|&byte| byte == 0);
        let Some(ref_bytes) = parts.next() else {
            return Err(SshError::with_diagnostic(
                SshErrorKind::ProtocolFailure,
                "malformed for-each-ref output",
            ));
        };
        let Some(oid_bytes) = parts.next() else {
            return Err(SshError::with_diagnostic(
                SshErrorKind::ProtocolFailure,
                "malformed for-each-ref output",
            ));
        };

        if parts.next().is_some() || ref_bytes.is_empty() {
            return Err(SshError::with_diagnostic(
                SshErrorKind::ProtocolFailure,
                "malformed for-each-ref output",
            ));
        }

        let Ok(oid_str) = std::str::from_utf8(oid_bytes) else {
            return Err(SshError::with_diagnostic(
                SshErrorKind::ProtocolFailure,
                "malformed for-each-ref output",
            ));
        };

        if !is_valid_object_id(oid_str) {
            return Err(SshError::with_diagnostic(
                SshErrorKind::ProtocolFailure,
                "malformed for-each-ref output",
            ));
        }

        let ref_name = String::from_utf8_lossy(ref_bytes).into_owned();
        references.push((ref_name, oid_str.to_owned()));
    }

    Ok(references)
}

/// 消费脱敏缓冲区：替换所有已完整出现的敏感值，并在非最终阶段保留可能跨块的最长敏感前缀。
fn consume_buffer(buffer: &mut Vec<u8>, secrets: &[Vec<u8>], is_final: bool) -> Vec<u8> {
    if secrets.is_empty() {
        return std::mem::take(buffer);
    }

    let mut result = Vec::with_capacity(buffer.len());

    while !buffer.is_empty() {
        let earliest = secrets
            .iter()
            .filter_map(|secret| find_subslice(buffer, secret).map(|pos| (pos, secret.len())))
            .min_by(|left, right| left.0.cmp(&right.0).then_with(|| right.1.cmp(&left.1)));

        if let Some((pos, len)) = earliest {
            result.extend_from_slice(&buffer[..pos]);
            result.extend_from_slice(REDACTED_BYTES);
            buffer.drain(..pos + len);
            continue;
        }

        let mut retained = 0usize;

        if !is_final {
            for secret in secrets {
                let maximum = buffer.len().min(secret.len().saturating_sub(1));

                if maximum <= retained {
                    continue;
                }

                for len in (retained + 1..=maximum).rev() {
                    if buffer.ends_with(&secret[..len]) {
                        retained = len;
                        break;
                    }
                }
            }
        }

        let emit_len = buffer.len() - retained;
        result.extend_from_slice(&buffer[..emit_len]);
        buffer.drain(..emit_len);
        break;
    }

    result
}

/// 提取 `scheme://user:password@host` 中所有密码片段的字节索引范围。
fn url_password_ranges(bytes: &[u8]) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut position = 0usize;

    while let Some(rel_scheme) = find_subslice(&bytes[position..], b"://") {
        let start = position + rel_scheme + 3;
        let end = bytes[start..]
            .iter()
            .position(|&byte| matches!(byte, b'/' | b'?' | b'#' | b' ' | b'\t' | b'\n'))
            .map(|offset| start + offset)
            .unwrap_or(bytes.len());

        let authority = &bytes[start..end];

        if let Some(rel_at) = authority.iter().rposition(|&byte| byte == b'@')
            && let Some(rel_colon) = authority[..rel_at].iter().position(|&byte| byte == b':')
            && rel_colon + 1 < rel_at
        {
            ranges.push(start + rel_colon + 1..start + rel_at);
        }

        position = end;
    }

    ranges
}

/// 对 URL 密码执行严格 `%XX` 百分号解码并校验合法 UTF-8，语义对齐 Swift `removingPercentEncoding`。
fn percent_decode_utf8(bytes: &[u8]) -> Option<Vec<u8>> {
    if !bytes.contains(&b'%') {
        return None;
    }

    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0usize;

    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }

            let high = hex_nibble(bytes[index + 1])?;
            let low = hex_nibble(bytes[index + 2])?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }

    std::str::from_utf8(&decoded).ok()?;
    Some(decoded)
}

/// 将单个 ASCII 十六进制字符转换为 4 位数值。
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 在字节切片中从左到右查找子切片首次出现的偏移。
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }

    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// 在字节切片中从右到左查找子切片最后一次出现的偏移。
fn find_subslice_rev(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(haystack.len());
    }

    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}

/// 计算 `haystack` 尾部与 `needle` 头部重合的最大长度。
fn longest_suffix_prefix(haystack: &[u8], needle: &[u8]) -> usize {
    let limit = haystack.len().min(needle.len());

    for len in (1..=limit).rev() {
        if haystack.ends_with(&needle[..len]) {
            return len;
        }
    }

    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造带 9 字节头部的测试用远端帧。
    fn make_server_frame(frame_type: u8, id: u32, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES + payload.len());
        append_frame_header(&mut frame, payload.len(), frame_type, id);
        frame.extend_from_slice(payload);
        frame
    }

    #[test]
    fn client_frame_encoders_produce_exact_v3_wire_layout() {
        let exec = encode_exec_start(
            7,
            &["status".to_owned(), "-z".to_owned()],
            b"in",
            true,
            true,
            true,
        );
        assert_eq!(
            exec.len(),
            exec_start_size(&["status".to_owned(), "-z".to_owned()], 2)
        );
        assert_eq!(
            u32::from_be_bytes(exec[0..4].try_into().unwrap()) as usize,
            exec.len() - 4
        );
        assert_eq!(exec[4], 1);
        assert_eq!(u32::from_be_bytes(exec[5..9].try_into().unwrap()), 7);
        assert_eq!(
            exec[9],
            FLAG_COMPRESS_STDOUT | FLAG_STREAM_STDIN | FLAG_FLOW_CONTROL_STDOUT
        );
        assert_eq!(u32::from_be_bytes(exec[10..14].try_into().unwrap()), 2);

        let exec_without_fc =
            encode_exec_start(8, &["status".to_owned()], b"", false, false, false);
        assert_eq!(exec_without_fc[9], 0);

        let abort = encode_abort(9);
        assert_eq!(abort, [0, 0, 0, 5, 2, 0, 0, 0, 9]);

        let probe = encode_probe(11);
        assert_eq!(probe, [0, 0, 0, 5, 3, 0, 0, 0, 11]);

        let stdin_data = encode_stdin_data(12, b"abc");
        assert_eq!(stdin_data, [0, 0, 0, 8, 4, 0, 0, 0, 12, b'a', b'b', b'c']);

        let stdin_eof = encode_stdin_eof(12);
        assert_eq!(stdin_eof, [0, 0, 0, 5, 5, 0, 0, 0, 12]);

        let uuid = "123e4567-e89b-12d3-a456-426614174000";
        let cancel = encode_cancel(20, 12, 2_000, uuid);
        assert_eq!(cancel[4], 6);
        assert_eq!(u32::from_be_bytes(cancel[5..9].try_into().unwrap()), 20);
        assert_eq!(u32::from_be_bytes(cancel[9..13].try_into().unwrap()), 12);
        assert_eq!(
            u32::from_be_bytes(cancel[13..17].try_into().unwrap()),
            2_000
        );
        assert_eq!(&cancel[17..], uuid.as_bytes());

        let cb_resp = encode_callback_response(3, b"{\"ok\":true}");
        assert_eq!(cb_resp[4], 7);
        assert_eq!(u32::from_be_bytes(cb_resp[5..9].try_into().unwrap()), 3);
        assert_eq!(&cb_resp[9..], b"{\"ok\":true}");

        let stdout_ack = encode_stdout_ack(15, 524_288);
        assert_eq!(stdout_ack[0..4], 9u32.to_be_bytes());
        assert_eq!(stdout_ack[4], 8);
        assert_eq!(stdout_ack[5..9], 15u32.to_be_bytes());
        assert_eq!(stdout_ack[9..13], 524_288u32.to_be_bytes());
    }

    #[test]
    fn frame_decoder_handles_byte_by_byte_splits_and_all_v3_types() {
        let mut wire = Vec::new();
        wire.extend(make_server_frame(
            0,
            SERVE_VERSION,
            &[COMPRESSION_CAPABILITY],
        ));
        wire.extend(make_server_frame(1, 1, b"hello"));
        wire.extend(make_server_frame(2, 1, b"warn"));
        wire.extend(make_server_frame(4, 1, b"deflate"));
        wire.extend(make_server_frame(5, 99, &[]));
        wire.extend(make_server_frame(6, 1, &262_144u32.to_be_bytes()));
        wire.extend(make_server_frame(7, 42, b"{\"kind\":\"askpass\"}"));
        wire.extend(make_server_frame(8, 77, &[1]));
        wire.extend(make_server_frame(3, 1, &[0]));

        let mut decoder = FrameDecoder::new();
        let mut decoded = Vec::new();

        for byte in wire {
            decoded.extend(decoder.decode(&[byte]).unwrap());
        }

        assert_eq!(
            decoded,
            vec![
                FrameEvent::Ready {
                    version: 3,
                    capabilities: 1,
                },
                FrameEvent::Stdout {
                    id: 1,
                    data: b"h".to_vec(),
                },
                FrameEvent::Stdout {
                    id: 1,
                    data: b"e".to_vec(),
                },
                FrameEvent::Stdout {
                    id: 1,
                    data: b"l".to_vec(),
                },
                FrameEvent::Stdout {
                    id: 1,
                    data: b"l".to_vec(),
                },
                FrameEvent::Stdout {
                    id: 1,
                    data: b"o".to_vec(),
                },
                FrameEvent::Stderr {
                    id: 1,
                    data: b"w".to_vec(),
                },
                FrameEvent::Stderr {
                    id: 1,
                    data: b"a".to_vec(),
                },
                FrameEvent::Stderr {
                    id: 1,
                    data: b"r".to_vec(),
                },
                FrameEvent::Stderr {
                    id: 1,
                    data: b"n".to_vec(),
                },
                FrameEvent::StdoutCompressed {
                    id: 1,
                    data: b"d".to_vec(),
                },
                FrameEvent::StdoutCompressed {
                    id: 1,
                    data: b"e".to_vec(),
                },
                FrameEvent::StdoutCompressed {
                    id: 1,
                    data: b"f".to_vec(),
                },
                FrameEvent::StdoutCompressed {
                    id: 1,
                    data: b"l".to_vec(),
                },
                FrameEvent::StdoutCompressed {
                    id: 1,
                    data: b"a".to_vec(),
                },
                FrameEvent::StdoutCompressed {
                    id: 1,
                    data: b"t".to_vec(),
                },
                FrameEvent::StdoutCompressed {
                    id: 1,
                    data: b"e".to_vec(),
                },
                FrameEvent::ProbeReply { id: 99 },
                FrameEvent::StdinAck {
                    id: 1,
                    bytes: 262_144,
                },
                FrameEvent::CallbackRequest {
                    id: 42,
                    payload: b"{\"kind\":\"askpass\"}".to_vec(),
                },
                FrameEvent::CancelResult {
                    id: 77,
                    confirmed: true,
                },
                FrameEvent::Exit { id: 1, code: 0 },
            ]
        );
    }

    #[test]
    fn frame_decoder_rejects_malformed_frames() {
        // 长度小于 5 非法。
        let mut short = FrameDecoder::new();
        assert_eq!(
            short.decode(&[0, 0, 0, 4, 0, 0, 0, 0, 3]),
            Err(InvalidFrame)
        );

        // 未知帧类型 9 非法。
        let mut unknown = FrameDecoder::new();
        assert_eq!(
            unknown.decode(&make_server_frame(9, 1, &[])),
            Err(InvalidFrame)
        );

        // CancelResult 非 0/1 字节非法。
        let mut bad_cancel = FrameDecoder::new();
        assert_eq!(
            bad_cancel.decode(&make_server_frame(8, 1, &[2])),
            Err(InvalidFrame)
        );

        // Ready 负载长度不为 1 非法。
        let mut bad_ready = FrameDecoder::new();
        assert_eq!(
            bad_ready.decode(&make_server_frame(0, 3, &[1, 2])),
            Err(InvalidFrame)
        );

        // CallbackRequest 超过 8 MiB 非法。
        let mut bad_cb = FrameDecoder::new();
        let too_large = (5 + FRAME_CALLBACK_LIMIT + 1) as u32;
        let mut header = Vec::new();
        header.extend_from_slice(&too_large.to_be_bytes());
        header.push(7);
        header.extend_from_slice(&1u32.to_be_bytes());
        assert_eq!(bad_cb.decode(&header), Err(InvalidFrame));
    }

    #[test]
    fn health_splitter_chunked_equals_single_shot_and_switches_channel() {
        let marker = "0123456789abcdef0123456789abcdef";
        let mut stream = Vec::new();
        stream.extend_from_slice(b"MOTD banner\n");
        stream.extend_from_slice(format!("\x1E{marker}\x1F").as_bytes());
        stream.extend_from_slice(b"step1-out");
        stream.extend_from_slice(format!("\x1E{marker}:0\x1F").as_bytes());
        stream.extend_from_slice(b"step2-err");
        stream.extend_from_slice(format!("\x1E{marker}:2\x1F").as_bytes());
        stream.extend_from_slice(format!("\x1E{marker}:channel\x1F").as_bytes());
        stream.extend_from_slice(b"FRAME_BYTES");

        let mut single = HealthSplitter::new();
        let single_scan = single.receive(&stream);

        let mut chunked = HealthSplitter::new();
        let mut all_frames = Vec::new();
        let mut all_released = Vec::new();
        let mut channel_tail = None;

        for byte in &stream {
            let scan = chunked.receive(&[*byte]);
            all_released.extend_from_slice(&scan.released);
            all_frames.extend(scan.frames);

            if let Some(ch) = scan.channel {
                channel_tail = Some(ch);
            }
        }

        // 逐字节喂入时 `:channel` 之后的字节会随后续接收继续到达。
        assert_eq!(single_scan.frames.len(), 2);
        assert_eq!(all_frames, single_scan.frames);
        assert_eq!(all_frames[0].output, b"step1-out");
        assert_eq!(all_frames[0].code, 0);
        assert_eq!(all_frames[1].output, b"step2-err");
        assert_eq!(all_frames[1].code, 2);
        assert_eq!(single_scan.channel, Some(b"FRAME_BYTES".to_vec()));
        assert_eq!(channel_tail, Some(Vec::new()));
        assert_eq!(chunked.marker(), Some(marker.as_bytes()));
        assert!(!chunked.is_malformed());
        assert_eq!(chunked.announcement_end(), single.announcement_end());
    }

    #[test]
    fn output_filter_delays_marker_strips_completion_frame_and_handles_errors() {
        let op = "123e4567-e89b-12d3-a456-426614174000";
        let mut filter = OutputFilter::new(op);

        let full_stderr = format!("remote: Counting objects: 100%\n\x1eSPOOKY:{op}:0:0:0\x1f");
        let mut streamed = Vec::new();

        for chunk in full_stderr.as_bytes().chunks(3) {
            streamed.extend(filter.receive_stderr(chunk));
        }

        let raw = RemoteCommandResult::new(
            vec!["fetch".to_owned()],
            b"ok".to_vec(),
            full_stderr.into_bytes(),
            Some(ProcessTerminationStatus::Exited(0)),
            false,
        );

        let (cleaned, trailing) = filter.completed(raw).unwrap();
        streamed.extend(trailing);

        assert_eq!(streamed, b"remote: Counting objects: 100%\n");
        assert_eq!(cleaned.stderr, b"remote: Counting objects: 100%\n");
        assert_eq!(cleaned.exit_code(), Some(0));

        // 已建连通道中途断线（缺帧且退出码为 255）一律归为 Unavailable，避免被命令 stderr 误判为认证失败。
        let mut missing_255 = OutputFilter::new(op);
        let raw_255 = RemoteCommandResult::new(
            vec!["fetch".to_owned()],
            Vec::new(),
            b"Permission denied (publickey).".to_vec(),
            Some(ProcessTerminationStatus::Exited(255)),
            false,
        );

        let err_255 = missing_255.completed(raw_255).unwrap_err();
        assert!(matches!(
            err_255,
            SshOperationError::Connection(SshError {
                kind: SshErrorKind::Unavailable,
                ..
            })
        ));

        // 缺帧且退出码非 255 时归为 ProtocolFailure。
        let mut missing_1 = OutputFilter::new(op);
        let raw_1 = RemoteCommandResult::new(
            vec!["fetch".to_owned()],
            Vec::new(),
            b"unexpected eof".to_vec(),
            Some(ProcessTerminationStatus::Exited(1)),
            false,
        );

        let err_1 = missing_1.completed(raw_1).unwrap_err();
        assert!(matches!(
            err_1,
            SshOperationError::Connection(SshError {
                kind: SshErrorKind::ProtocolFailure,
                ..
            })
        ));
    }

    #[test]
    fn output_redactor_handles_chunk_boundaries_url_percent_decoding_and_fast_path() {
        let args = vec![
            "clone".to_owned(),
            "https://alice:pa%40ss%3A1@example.com/repo.git".to_owned(),
        ];

        assert_eq!(
            redact_url_passwords_in_arg(&args[1]),
            "https://alice:[REDACTED]@example.com/repo.git"
        );

        let extracted = extract_url_passwords(&args);
        assert_eq!(
            extracted,
            vec![b"pa%40ss%3A1".to_vec(), b"pa@ss:1".to_vec()]
        );

        let mut redactor = OutputRedactor::new(&args);
        let dynamic = vec![b"dynamic-secret!".to_vec()];
        let input = b"url=https://alice:pa@ss:1@example.com secret=dynamic-secret! tail";
        let mut out = Vec::new();

        for chunk in input.chunks(2) {
            out.extend_from_slice(&redactor.push_stdout(chunk, &dynamic));
        }

        let (stdout_rest, _) = redactor.finish(&dynamic);
        out.extend_from_slice(&stdout_rest);

        assert_eq!(
            String::from_utf8(out).unwrap(),
            "url=https://alice:[REDACTED]@example.com secret=[REDACTED] tail"
        );

        // 无任何敏感口令时走零拷贝借用快速路径。
        let mut fast = OutputRedactor::new(&["status".to_owned()]);
        let sample = b"clean output";
        let borrowed = fast.push_stdout(sample, &[]);
        assert!(matches!(borrowed, Cow::Borrowed(_)));
        assert_eq!(borrowed.as_ref(), sample);
    }

    #[test]
    fn parse_file_records_decodes_missing_content_and_oversized() {
        let mut payload = Vec::new();
        payload.push(0);
        payload.push(1);
        payload.extend_from_slice(&1_700_000_001u64.to_be_bytes());
        payload.extend_from_slice(&5u64.to_be_bytes());
        payload.extend_from_slice(b"hello");
        payload.push(2);
        payload.extend_from_slice(&1_700_000_002u64.to_be_bytes());
        payload.extend_from_slice(&99_999_999u64.to_be_bytes());

        let parsed = parse_file_records(&payload, 3).unwrap();
        assert_eq!(
            parsed,
            vec![
                RemoteFileRecord::Missing,
                RemoteFileRecord::Content {
                    data: b"hello".to_vec(),
                    modified_unix_secs: 1_700_000_001,
                },
                RemoteFileRecord::Oversized {
                    modified_unix_secs: 1_700_000_002,
                },
            ]
        );

        assert_eq!(parse_file_records(&payload, 2), None);
        assert_eq!(parse_file_records(&[9], 1), None);
    }

    #[test]
    fn parse_remote_references_validates_nul_and_object_ids() {
        let input = b"refs/remotes/origin/main\x000123456789abcdef0123456789abcdef01234567\n";
        let parsed = parse_remote_references(input).unwrap();
        assert_eq!(
            parsed,
            vec![(
                "refs/remotes/origin/main".to_owned(),
                "0123456789abcdef0123456789abcdef01234567".to_owned(),
            )]
        );

        assert!(parse_remote_references(b"refs/heads/main\0not-hex\n").is_err());
        assert!(parse_remote_references(b"missing-nul\n").is_err());
    }
}
