//! 面向远端同步刷新流的 raw deflate 状态机解压器。

use std::fmt;

use flate2::{Decompress, FlushDecompress, Status};

use super::FoundationError;

/// 单次解压循环使用的 64 KiB 临时输出缓冲区大小。
const OUTPUT_BUFFER_SIZE: usize = 64 * 1024;

/// 单次 `inflate` 默认允许解出的最大明文字节数（1 MiB），防止高压缩比炸弹耗尽内存。
pub const DEFAULT_MAX_INFLATE_BYTES: usize = 1024 * 1024;

/// 跨分片维护压缩上下文的 raw deflate 解压器（无 zlib 头，对应 `-WindowBits => -15`）。
pub struct RawDeflateInflater {
    /// 底层 `flate2` 状态机，跨调用保留滑动窗口与比特缓冲。
    decompressor: Decompress,
}

impl RawDeflateInflater {
    /// 创建初始化完成的 raw deflate 解压器实例。
    pub fn new() -> Self {
        Self {
            decompressor: Decompress::new(false),
        }
    }

    /// 喂入一段同步刷新的压缩分片并解出当前已完整到达的明文字节（采用默认输出上限）。
    pub fn inflate(&mut self, input: &[u8]) -> Result<Vec<u8>, FoundationError> {
        self.inflate_with_limit(input, DEFAULT_MAX_INFLATE_BYTES)
    }

    /// 喂入一段同步刷新的压缩分片并解出明文字节；若单次输出超过 `max_output_bytes` 立即中止返回解压失败。
    pub fn inflate_with_limit(
        &mut self,
        input: &[u8],
        max_output_bytes: usize,
    ) -> Result<Vec<u8>, FoundationError> {
        if input.is_empty() {
            return Ok(Vec::new());
        }

        let mut buffer = vec![0u8; OUTPUT_BUFFER_SIZE];
        let mut output = Vec::new();
        let mut offset = 0usize;

        loop {
            let before_in = self.decompressor.total_in();
            let before_out = self.decompressor.total_out();

            let status = self
                .decompressor
                .decompress(&input[offset..], &mut buffer, FlushDecompress::Sync)
                .map_err(|_| FoundationError::DecompressionFailed)?;

            let consumed = usize::try_from(self.decompressor.total_in() - before_in)
                .map_err(|_| FoundationError::DecompressionFailed)?;
            let produced = usize::try_from(self.decompressor.total_out() - before_out)
                .map_err(|_| FoundationError::DecompressionFailed)?;

            offset += consumed;

            if produced > 0 {
                if output.len().saturating_add(produced) > max_output_bytes {
                    return Err(FoundationError::DecompressionFailed);
                }

                output.extend_from_slice(&buffer[..produced]);
            }

            match status {
                // 远端同步刷新流从不写结束块，遇到结束标记说明流状态已经错乱。
                Status::StreamEnd => return Err(FoundationError::DecompressionFailed),

                Status::BufError => {
                    if produced == buffer.len() {
                        continue;
                    }

                    if offset == input.len() {
                        break;
                    }

                    if consumed == 0 && produced == 0 {
                        return Err(FoundationError::DecompressionFailed);
                    }
                }

                Status::Ok => {
                    if offset < input.len() && consumed == 0 && produced == 0 {
                        return Err(FoundationError::DecompressionFailed);
                    }

                    if offset < input.len() || produced == buffer.len() {
                        continue;
                    }

                    break;
                }
            }
        }

        Ok(output)
    }
}

impl Default for RawDeflateInflater {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for RawDeflateInflater {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RawDeflateInflater")
            .field("total_in", &self.decompressor.total_in())
            .field("total_out", &self.decompressor.total_out())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use flate2::{Compress, Compression, FlushCompress};

    use super::*;

    /// 使用同步刷新方式生成多段连续 raw deflate 字节流，模拟远端传输分帧。
    fn compress_sync_frames(frames: &[&[u8]]) -> Vec<u8> {
        let mut compressor = Compress::new(Compression::default(), false);
        let mut compressed = Vec::new();

        for frame in frames {
            let mut offset = 0usize;
            let mut out = [0u8; 4096];

            loop {
                let before_in = compressor.total_in();
                let before_out = compressor.total_out();

                let status = compressor
                    .compress(&frame[offset..], &mut out, FlushCompress::Sync)
                    .expect("sync compression should succeed");

                let consumed = (compressor.total_in() - before_in) as usize;
                let produced = (compressor.total_out() - before_out) as usize;

                offset += consumed;
                compressed.extend_from_slice(&out[..produced]);

                if offset == frame.len() && produced < out.len() {
                    break;
                }

                if matches!(status, flate2::Status::BufError) && consumed == 0 && produced == 0 {
                    break;
                }
            }
        }

        compressed
    }

    #[test]
    fn empty_input_returns_empty_output() {
        let mut inflater = RawDeflateInflater::new();
        let output = inflater.inflate(&[]).expect("empty slice should succeed");
        assert!(output.is_empty());
    }

    #[test]
    fn inflates_sync_flushed_stream_across_arbitrary_small_chunks() {
        let part_a = b"status header\nchanged tracked file\n";
        let part_b = b"diff --git a/main.rs b/main.rs\n+println!(\"hello\");\n";

        let frame_a = compress_sync_frames(&[part_a]);
        let mut inflater = RawDeflateInflater::new();

        // 模拟按 3 字节与 7 字节任意拆分网络分片喂入解压器。
        let mut decoded_a = Vec::new();

        for chunk in frame_a.chunks(3) {
            let part = inflater
                .inflate(chunk)
                .expect("chunked frame A should inflate");
            decoded_a.extend_from_slice(&part);
        }

        assert_eq!(decoded_a, part_a);

        // 连续流使用同一解压器继续解出整块与分片后续帧，验证滑动窗口跨帧保留。
        let mut combined_compressor = Compress::new(Compression::default(), false);
        let mut stream = Vec::new();

        for payload in [part_a.as_slice(), part_b.as_slice()] {
            let mut offset = 0usize;
            let mut out = [0u8; 4096];

            loop {
                let before_in = combined_compressor.total_in();
                let before_out = combined_compressor.total_out();
                let _ = combined_compressor
                    .compress(&payload[offset..], &mut out, FlushCompress::Sync)
                    .expect("compress should succeed");

                let consumed = (combined_compressor.total_in() - before_in) as usize;
                let produced = (combined_compressor.total_out() - before_out) as usize;
                offset += consumed;
                stream.extend_from_slice(&out[..produced]);

                if offset == payload.len() && produced < out.len() {
                    break;
                }
            }
        }

        let mut stream_inflater = RawDeflateInflater::new();
        let mut decoded_stream = Vec::new();

        for chunk in stream.chunks(7) {
            let part = stream_inflater
                .inflate(chunk)
                .expect("small chunk should inflate");
            decoded_stream.extend_from_slice(&part);
        }

        let mut expected = Vec::new();
        expected.extend_from_slice(part_a);
        expected.extend_from_slice(part_b);
        assert_eq!(decoded_stream, expected);
    }

    #[test]
    fn inflates_high_ratio_payload_exceeding_64kib_buffer() {
        // 构造高度重复的 180 KiB 明文，验证单次解压跨越多次 64 KiB 缓冲区循环。
        let payload = vec![b'A'; 180 * 1024];
        let compressed = compress_sync_frames(&[&payload]);

        assert!(compressed.len() < 4 * 1024);

        let mut inflater = RawDeflateInflater::new();
        let decoded = inflater
            .inflate(&compressed)
            .expect("high-ratio payload should inflate");

        assert_eq!(decoded, payload);
    }

    #[test]
    fn rejects_corrupted_bytes_and_unexpected_stream_end() {
        let mut bad_inflater = RawDeflateInflater::new();
        let corrupted = vec![0xFFu8; 4096];
        assert_eq!(
            bad_inflater.inflate(&corrupted),
            Err(FoundationError::DecompressionFailed)
        );

        // 生成带有 `Finish` 结束块的合法 raw deflate 数据，验证会触发错误。
        let mut compressor = Compress::new(Compression::default(), false);
        let mut finished_stream = vec![0u8; 1024];
        let status = compressor
            .compress(b"hello world", &mut finished_stream, FlushCompress::Finish)
            .expect("finish compress should succeed");
        assert_eq!(status, flate2::Status::StreamEnd);
        finished_stream.truncate(compressor.total_out() as usize);

        let mut end_inflater = RawDeflateInflater::new();
        assert_eq!(
            end_inflater.inflate(&finished_stream),
            Err(FoundationError::DecompressionFailed)
        );
    }

    #[test]
    fn rejects_high_ratio_deflate_bomb_exceeding_output_limit() {
        // 构造极高压缩比的 32 MiB 零字节流，压缩后仅约数万字节，解压时必须触发输出上限保护。
        let payload = vec![0u8; 32 * 1024 * 1024];
        let compressed = compress_sync_frames(&[&payload]);

        assert!(compressed.len() < 64 * 1024);

        let mut inflater = RawDeflateInflater::new();

        match inflater.inflate(&compressed) {
            Err(FoundationError::DecompressionFailed) => {}

            Ok(bytes) => {
                panic!(
                    "deflate bomb exceeding safe output limit must be rejected, got Ok({} bytes)",
                    bytes.len()
                );
            }

            Err(other) => {
                panic!("expected DecompressionFailed for deflate bomb, got {other:?}");
            }
        }
    }
}
