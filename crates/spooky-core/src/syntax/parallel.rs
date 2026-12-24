//! 大文件精确推测状态收敛并行分块着色实现。

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

use crate::runtime::CancelToken;

use super::engine::{
    CHECKPOINT_INTERVAL, highlight_sequential, parse_single_line, plain_text_lines,
};
use super::style::SyntaxSpan;

/// 每个并行分块的目标行数规模。
const CHUNK_TARGET_LINES: usize = 512;

/// 切分点在目标行前后搜索局部最小嵌套深度的窗口半径。
const SPLIT_WINDOW_RADIUS: usize = 128;

/// 并行解析允许使用的最大工作线程数。
const MAX_PARALLEL_THREADS: usize = 10;

/// 全文位于容器内部时，探测外层容器种子状态最多扫描的前导行数。
const MAX_SEED_SCAN_LINES: usize = 128;

/// 单块并行推测执行产出的状态与行片段。
struct ChunkOutput {
    /// 该块起始采用的种子状态。
    seed_state: (ParseState, ScopeStack),

    /// 该块末尾产出的精确结束状态。
    end_state: (ParseState, ScopeStack),

    /// 每隔 `CHECKPOINT_INTERVAL` 行记录一次的状态检查点。
    checkpoints: Vec<(ParseState, ScopeStack)>,

    /// 块内每行的着色片段。
    lines_out: Vec<Vec<SyntaxSpan>>,

    /// 块内每行是否产生过 `invalid.illegal` 作用域。
    line_illegal: Vec<bool>,
}

/// 大文件精确推测状态收敛并行算法，保证输出与单线程顺序解析逐码元一致。
pub(crate) fn highlight_parallel(
    lines: &[&str],
    syntax_set: &SyntaxSet,
    syntax: &SyntaxReference,
    is_json: bool,
    cancel: &CancelToken,
) -> Option<Vec<Vec<SyntaxSpan>>> {
    let max_threads = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(4)
        .clamp(1, MAX_PARALLEL_THREADS);

    let num_chunks = (lines.len() / CHUNK_TARGET_LINES).max(2);
    let (start_depths, line_hints) = scan_nesting_depths(lines);
    let ranges = choose_split_ranges(lines.len(), &start_depths, &line_hints, num_chunks);

    if ranges.len() <= 1 {
        return highlight_sequential(lines, syntax_set, syntax, is_json, cancel);
    }

    let worker_count = max_threads.min(ranges.len());

    let min_split_depth = ranges[1..]
        .iter()
        .map(|&(start, _)| start_depths[start])
        .min()
        .unwrap_or(0);

    let root_seed = (ParseState::new(syntax), ScopeStack::new());
    let speculative_seed =
        build_speculative_seed(lines, &start_depths, min_split_depth, syntax_set, syntax);

    // 阶段 1：借用原文本切片无锁动态认领细粒度分块，消除大小核长尾等待
    let next_idx = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<ChunkOutput>>> =
        (0..ranges.len()).map(|_| Mutex::new(None)).collect();

    let worker_loop = || {
        loop {
            if cancel.is_cancelled() {
                break;
            }

            let idx = next_idx.fetch_add(1, Ordering::Relaxed);

            if idx >= ranges.len() {
                break;
            }

            let (start, end) = ranges[idx];
            let seed = if idx == 0 {
                root_seed.clone()
            } else {
                speculative_seed.clone()
            };

            let out = parse_chunk(&lines[start..end], syntax_set, seed, is_json, cancel);

            if let Ok(mut slot) = results[idx].lock() {
                *slot = out;
            }
        }
    };

    std::thread::scope(|scope| {
        for _ in 1..worker_count {
            scope.spawn(worker_loop);
        }

        worker_loop();
    });

    let mut chunks: Vec<ChunkOutput> = results
        .into_iter()
        .map(|slot| slot.into_inner().ok().flatten())
        .collect::<Option<Vec<_>>>()?;

    // 阶段 2：按块序校验结束状态与种子状态，不一致时沿检查点快速收敛修复
    let mut running_state = chunks[0].end_state.clone();

    for c in 1..chunks.len() {
        if cancel.is_cancelled() {
            return None;
        }

        if running_state == chunks[c].seed_state {
            running_state = chunks[c].end_state.clone();
            continue;
        }

        let (start, end) = ranges[c];
        let slice = &lines[start..end];

        for (local_idx, &line) in slice.iter().enumerate() {
            if local_idx > 0 && local_idx % CHECKPOINT_INTERVAL == 0 {
                if cancel.is_cancelled() {
                    return None;
                }

                let cp_idx = local_idx / CHECKPOINT_INTERVAL - 1;

                if running_state == chunks[c].checkpoints[cp_idx] {
                    running_state = chunks[c].end_state.clone();
                    break;
                }
            }

            let (spans, illegal) = parse_single_line(
                line,
                syntax_set,
                &mut running_state.0,
                &mut running_state.1,
                is_json,
            );

            chunks[c].lines_out[local_idx] = spans;
            chunks[c].line_illegal[local_idx] = illegal;
        }
    }

    if is_json
        && chunks
            .iter()
            .any(|chunk| chunk.line_illegal.iter().any(|&illegal| illegal))
    {
        return Some(plain_text_lines(lines));
    }

    let mut merged = Vec::with_capacity(lines.len());

    for mut chunk in chunks {
        merged.append(&mut chunk.lines_out);
    }

    Some(merged)
}

/// 构造后续分块使用的推测种子状态。
fn build_speculative_seed(
    lines: &[&str],
    start_depths: &[u32],
    min_split_depth: u32,
    syntax_set: &SyntaxSet,
    syntax: &SyntaxReference,
) -> (ParseState, ScopeStack) {
    let mut state = ParseState::new(syntax);
    let mut stack = ScopeStack::new();

    if min_split_depth == 0 {
        let _ = parse_single_line("", syntax_set, &mut state, &mut stack, false);
        return (state, stack);
    }

    let scan_limit = lines.len().min(MAX_SEED_SCAN_LINES);

    for (idx, &line) in lines.iter().take(scan_limit).enumerate() {
        if start_depths[idx] == min_split_depth {
            return (state, stack);
        }

        let _ = parse_single_line(line, syntax_set, &mut state, &mut stack, false);
    }

    (state, stack)
}

/// 在单个分块内执行推测解析并每隔 `CHECKPOINT_INTERVAL` 行保存一次状态检查点。
fn parse_chunk(
    chunk_lines: &[&str],
    syntax_set: &SyntaxSet,
    seed: (ParseState, ScopeStack),
    is_json: bool,
    cancel: &CancelToken,
) -> Option<ChunkOutput> {
    let seed_state = seed.clone();
    let (mut state, mut stack) = seed;
    let mut lines_out = Vec::with_capacity(chunk_lines.len());
    let mut line_illegal = Vec::with_capacity(chunk_lines.len());
    let mut checkpoints = Vec::with_capacity(chunk_lines.len() / CHECKPOINT_INTERVAL);

    for (local_idx, &line) in chunk_lines.iter().enumerate() {
        if local_idx > 0 && local_idx % CHECKPOINT_INTERVAL == 0 {
            if cancel.is_cancelled() {
                return None;
            }

            checkpoints.push((state.clone(), stack.clone()));
        }

        let (spans, illegal) = parse_single_line(line, syntax_set, &mut state, &mut stack, is_json);

        lines_out.push(spans);
        line_illegal.push(illegal);
    }

    Some(ChunkOutput {
        seed_state,
        end_state: (state, stack),
        checkpoints,
        lines_out,
        line_illegal,
    })
}

/// 轻量扫描每行起始处的 `{`/`[` 近似嵌套深度与切分提示等级。
fn scan_nesting_depths(lines: &[&str]) -> (Vec<u32>, Vec<u8>) {
    let mut depths = Vec::with_capacity(lines.len());
    let mut hints = Vec::with_capacity(lines.len());
    let mut depth = 0u32;

    for &line in lines {
        depths.push(depth);

        let clean = line.trim_end_matches('\r');
        let hint = if clean.trim().is_empty() {
            0
        } else if !clean.starts_with([' ', '\t', '}']) {
            1
        } else {
            2
        };
        hints.push(hint);

        let bytes = clean.as_bytes();
        let mut i = 0usize;
        let mut in_double_quote = false;
        let mut escaped = false;

        while i < bytes.len() {
            let b = bytes[i];

            if in_double_quote {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_double_quote = false;
                }

                i += 1;
                continue;
            }

            if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                break;
            }

            if b == b'#' && bytes.get(i + 1) == Some(&b' ') {
                break;
            }

            match b {
                b'"' => in_double_quote = true,
                b'{' | b'[' => depth = depth.saturating_add(1),
                b'}' | b']' => depth = depth.saturating_sub(1),
                _ => {}
            }

            i += 1;
        }
    }

    (depths, hints)
}

/// 在目标分界点前后窗口内选择局部最小深度与更优的切分边界。
fn choose_split_ranges(
    total_lines: usize,
    start_depths: &[u32],
    line_hints: &[u8],
    num_chunks: usize,
) -> Vec<(usize, usize)> {
    let mut splits = Vec::with_capacity(num_chunks + 1);
    splits.push(0);

    for c in 1..num_chunks {
        let prev = *splits.last().unwrap_or(&0);
        let remaining_chunks = num_chunks - c;
        let max_allowed = total_lines.saturating_sub(remaining_chunks);
        let min_allowed = prev + 1;

        if min_allowed >= max_allowed {
            break;
        }

        let target = ((total_lines * c) / num_chunks).clamp(min_allowed, max_allowed);
        let win_start = target.saturating_sub(SPLIT_WINDOW_RADIUS).max(min_allowed);
        let win_end = (target + SPLIT_WINDOW_RADIUS).min(max_allowed);

        let best = (win_start..=win_end)
            .min_by_key(|&idx| (start_depths[idx], line_hints[idx], idx.abs_diff(target)))
            .unwrap_or(target);

        splits.push(best);
    }

    splits.push(total_lines);

    splits
        .windows(2)
        .filter_map(|pair| (pair[0] < pair[1]).then_some((pair[0], pair[1])))
        .collect()
}
