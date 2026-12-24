//! 紧凑 Little-Endian 平面缓冲区编解码，用于在 Rust 与宿主间零 JSON 开销传递着色片段。

use super::style::{SyntaxSpan, SyntaxStyle};

/// 将逐行着色片段编码为紧凑 Little-Endian 二进制缓冲区；空结果返回 0 字节。
pub fn encode_syntax_lines(lines: &[Vec<SyntaxSpan>]) -> Vec<u8> {
    if lines.is_empty() {
        return Vec::new();
    }

    let line_count = lines.len();
    let total_spans: usize = lines.iter().map(Vec::len).sum();
    let capacity = 8 + line_count * 4 + total_spans * 8;
    let mut bytes = Vec::with_capacity(capacity);

    let line_count_u32 = u32::try_from(line_count).unwrap_or(u32::MAX);
    let total_spans_u32 = u32::try_from(total_spans).unwrap_or(u32::MAX);

    bytes.extend_from_slice(&line_count_u32.to_le_bytes());
    bytes.extend_from_slice(&total_spans_u32.to_le_bytes());

    // 先连续写入每行的片段数索引表
    for line in lines {
        let count = u32::try_from(line.len()).unwrap_or(u32::MAX);
        bytes.extend_from_slice(&count.to_le_bytes());
    }

    // 再顺序写入固定 8 字节对齐的片段载荷
    for line in lines {
        for span in line {
            let tag = span.style.map_or(0, SyntaxStyle::to_tag);
            bytes.extend_from_slice(&span.length.to_le_bytes());
            bytes.push(tag);
            bytes.extend_from_slice(&[0u8; 3]);
        }
    }

    bytes
}

/// 将紧凑平面缓冲区解码为逐行片段；空缓冲或格式损坏时返回 `None`。
pub fn decode_syntax_lines(bytes: &[u8]) -> Option<Vec<Vec<SyntaxSpan>>> {
    if bytes.is_empty() {
        return Some(Vec::new());
    }

    if bytes.len() < 8 {
        return None;
    }

    let line_count = u32::from_le_bytes(bytes[0..4].try_into().ok()?) as usize;
    let total_spans = u32::from_le_bytes(bytes[4..8].try_into().ok()?) as usize;
    let spans_offset = 8usize.checked_add(line_count.checked_mul(4)?)?;
    let expected_len = spans_offset.checked_add(total_spans.checked_mul(8)?)?;

    if bytes.len() != expected_len {
        return None;
    }

    let mut lines = Vec::with_capacity(line_count);
    let mut cursor = spans_offset;
    let mut counted_spans = 0usize;

    for i in 0..line_count {
        let count_start = 8 + i * 4;
        let span_count =
            u32::from_le_bytes(bytes[count_start..count_start + 4].try_into().ok()?) as usize;
        counted_spans = counted_spans.checked_add(span_count)?;

        if counted_spans > total_spans {
            return None;
        }

        let mut line = Vec::with_capacity(span_count);

        for _ in 0..span_count {
            let length = u32::from_le_bytes(bytes[cursor..cursor + 4].try_into().ok()?);
            let tag = bytes[cursor + 4];
            let style = if tag == 0 {
                None
            } else {
                Some(SyntaxStyle::from_tag(tag)?)
            };

            line.push(SyntaxSpan { length, style });
            cursor += 8;
        }

        lines.push(line);
    }

    if counted_spans != total_spans {
        return None;
    }

    Some(lines)
}
