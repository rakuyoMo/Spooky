#!/bin/bash

# 自托管 Tart 临时 VM 的宿主机本地缓存工具：
# 借助 Tartelet 自动挂载的 `/Volumes/My Shared Files/cache`（映射宿主机 `~/.tart/cache`），
# 以原子写入的 `.tar.zst`（缺少 zstd 时回退 `.tar`）归档保存与恢复依赖和编译产物，
# 避免经由 VirtioFS 直接暴露大量符号链接或并发锁，同时省去 GitHub 云端缓存上传与下载耗时。
#
# 用法：
#   scripts/ci/local-cache.sh restore --bucket <桶名> --key <精确键> [--restore-prefix <前缀>] --base <基准目录> [--output-key <输出键名>]
#   scripts/ci/local-cache.sh save    --bucket <桶名> --key <精确键> --base <基准目录> [--keep <保留份数>] <相对路径>...

set -euo pipefail

readonly default_mount_dir="/Volumes/My Shared Files/cache"
readonly cache_root="${SPOOKY_LOCAL_CACHE_DIR:-$default_mount_dir/spooky-ci}"
active_tmp_file=""

# 异常中断退出时自动清理未完成的临时归档，避免残留半成品文件。
cleanup_tmp_file() {
    if [[ -n "$active_tmp_file" ]]; then
        rm -f "$active_tmp_file"
    fi
}
trap cleanup_tmp_file EXIT

if command -v zstd >/dev/null 2>&1; then
    readonly use_zstd=true
    readonly archive_ext=".tar.zst"
else
    readonly use_zstd=false
    readonly archive_ext=".tar"
fi

# 输出中文报错并退出。
fail() {
    echo "错误：$*" >&2
    exit 1
}

# 将缓存键或桶名规范化为安全文件名，禁止空值与路径穿越。
sanitize_name() {
    local raw="$1"
    local cleaned

    cleaned="$(printf '%s' "$raw" | tr -c 'A-Za-z0-9._-' '_')"

    if [[ -z "$cleaned" || "$cleaned" == "." || "$cleaned" == ".." ]]; then
        fail "非法的缓存名称 “${raw}”"
    fi

    printf '%s' "$cleaned"
}

# 校验宿主机缓存挂载目录可用并确保目标桶目录存在；不可用时返回非零由调用方降级为未命中。
ensure_bucket_dir() {
    local bucket="$1"
    local parent_dir

    parent_dir="$(dirname "$cache_root")"

    if [[ ! -d "$parent_dir" || ! -w "$parent_dir" ]]; then
        echo "宿主机本地缓存目录不可用（${parent_dir}），本次跳过本地缓存"
        return 1
    fi

    mkdir -p "$cache_root/$bucket"
}

# 将缓存命中标记写入 GITHUB_OUTPUT（如提供了输出键名且处于 Actions 环境）。
emit_hit_output() {
    local output_key="$1"
    local hit_value="$2"

    if [[ -n "$output_key" && -n "${GITHUB_OUTPUT:-}" ]]; then
        echo "${output_key}=${hit_value}" >> "$GITHUB_OUTPUT"
    fi
}

# 按修改时间倒序列出桶内匹配指定前缀的归档文件。
list_matching_archives() {
    local bucket_dir="$1"
    local prefix="$2"

    python3 - "$bucket_dir" "$prefix" "$archive_ext" <<'PY'
import os
import sys

bucket_dir, prefix, ext = sys.argv[1], sys.argv[2], sys.argv[3]
matches = []

try:
    entries = os.listdir(bucket_dir)
except OSError:
    sys.exit(0)

for name in entries:
    if name.startswith(".tmp.") or not name.endswith(ext):
        continue
    if prefix and not name.startswith(prefix):
        continue

    full_path = os.path.join(bucket_dir, name)

    try:
        mtime = os.path.getmtime(full_path)
    except OSError:
        continue

    matches.append((mtime, full_path))

matches.sort(key=lambda item: item[0], reverse=True)

for _, full_path in matches:
    print(full_path)
PY
}

# 解压单个归档到目标基准目录；失败时自动清理损坏的归档文件。
extract_archive() {
    local archive_path="$1"
    local base_dir="$2"

    mkdir -p "$base_dir"

    if [[ "$use_zstd" == true ]]; then
        if zstd -dc -T0 "$archive_path" | tar -C "$base_dir" -xpf -; then
            return 0
        fi
    else
        if tar -C "$base_dir" -xpf "$archive_path"; then
            return 0
        fi
    fi

    echo "警告：本地缓存归档损坏或解压失败，已自动移除 $(basename "$archive_path")" >&2
    rm -f "$archive_path"
    return 1
}

# 淘汰桶内超出保留数量的最旧缓存（跳过近 60 秒内活跃文件），并顺手清理超时残留的临时文件。
prune_bucket() {
    local bucket_dir="$1"
    local keep_count="$2"

    python3 - "$bucket_dir" "$keep_count" "$archive_ext" <<'PY'
import os
import sys
import time

bucket_dir = sys.argv[1]
keep_count = max(1, int(sys.argv[2]))
ext = sys.argv[3]
now = time.time()
archives = []

try:
    entries = os.listdir(bucket_dir)
except OSError:
    sys.exit(0)

for name in entries:
    full_path = os.path.join(bucket_dir, name)

    try:
        mtime = os.path.getmtime(full_path)
    except OSError:
        continue

    # 清理超过 2 小时仍残留的未完成临时文件，防止中断任务占用磁盘。
    if name.startswith(".tmp."):
        if now - mtime > 7200:
            try:
                os.remove(full_path)
            except OSError:
                pass
        continue

    if name.endswith(ext):
        archives.append((mtime, full_path))

archives.sort(key=lambda item: item[0], reverse=True)

for mtime, full_path in archives[keep_count:]:
    if now - mtime < 60:
        continue

    try:
        os.remove(full_path)
    except OSError:
        pass
PY
}

# 读取文件体积的可读文本，便于在 CI 日志里核对缓存大小。
human_size() {
    du -sh "$1" 2>/dev/null | awk '{print $1}'
}

# 恢复缓存：先精确命中，未命中再按前缀回退最新归档。
cmd_restore() {
    local bucket=""
    local key=""
    local restore_prefix=""
    local base_dir=""
    local output_key="cache-hit"

    while [[ $# -gt 0 ]]; do
        case "$1" in
            --bucket)
                bucket="$2"
                shift 2
                ;;
            --key)
                key="$2"
                shift 2
                ;;
            --restore-prefix)
                restore_prefix="$2"
                shift 2
                ;;
            --base)
                base_dir="$2"
                shift 2
                ;;
            --output-key)
                output_key="$2"
                shift 2
                ;;
            *)
                fail "restore 未知参数：$1"
                ;;
        esac
    done

    if [[ -z "$bucket" || -z "$key" || -z "$base_dir" ]]; then
        fail "restore 缺少必填参数 --bucket、--key 或 --base"
    fi

    local safe_bucket
    local safe_key
    safe_bucket="$(sanitize_name "$bucket")"
    safe_key="$(sanitize_name "$key")"

    if ! ensure_bucket_dir "$safe_bucket"; then
        emit_hit_output "$output_key" "false"
        return 0
    fi

    local bucket_dir="$cache_root/$safe_bucket"
    local exact_file="$bucket_dir/${safe_key}${archive_ext}"
    local start_ts
    start_ts="$(date +%s)"

    # 1. 优先尝试精确命中。
    if [[ -f "$exact_file" ]]; then
        if extract_archive "$exact_file" "$base_dir"; then
            touch "$exact_file" 2>/dev/null || true
            local elapsed=$(( $(date +%s) - start_ts ))
            echo "本地缓存精确命中 [${safe_bucket}]：${safe_key}（$(human_size "$exact_file")，耗时 ${elapsed}s）"
            emit_hit_output "$output_key" "true"
            return 0
        fi
    fi

    # 2. 精确未命中时按前缀回退最近使用的一份归档。
    if [[ -n "$restore_prefix" ]]; then
        local safe_prefix
        safe_prefix="$(sanitize_name "$restore_prefix")"

        while IFS= read -r candidate; do
            [[ -n "$candidate" ]] || continue

            if extract_archive "$candidate" "$base_dir"; then
                touch "$candidate" 2>/dev/null || true
                local elapsed=$(( $(date +%s) - start_ts ))
                echo "本地缓存前缀命中 [${safe_bucket}]：$(basename "$candidate")（$(human_size "$candidate")，耗时 ${elapsed}s）"
                emit_hit_output "$output_key" "false"
                return 0
            fi
        done < <(list_matching_archives "$bucket_dir" "$safe_prefix")
    fi

    echo "本地缓存未命中 [${safe_bucket}]：${safe_key}"
    emit_hit_output "$output_key" "false"
}

# 保存缓存：精确键已存在时仅刷新 LRU 时间戳；否则以临时文件原子归档落盘并淘汰旧副本。
cmd_save() {
    local bucket=""
    local key=""
    local base_dir=""
    local keep_count="3"
    local paths=()

    while [[ $# -gt 0 ]]; do
        case "$1" in
            --bucket)
                bucket="$2"
                shift 2
                ;;
            --key)
                key="$2"
                shift 2
                ;;
            --base)
                base_dir="$2"
                shift 2
                ;;
            --keep)
                keep_count="$2"
                shift 2
                ;;
            --)
                shift
                paths+=("$@")
                break
                ;;
            -*)
                fail "save 未知参数：$1"
                ;;
            *)
                paths+=("$1")
                shift
                ;;
        esac
    done

    if [[ -z "$bucket" || -z "$key" || -z "$base_dir" || ${#paths[@]} -eq 0 ]]; then
        fail "save 缺少必填参数 --bucket、--key、--base 或路径列表"
    fi

    local safe_bucket
    local safe_key
    safe_bucket="$(sanitize_name "$bucket")"
    safe_key="$(sanitize_name "$key")"

    if ! ensure_bucket_dir "$safe_bucket"; then
        return 0
    fi

    local bucket_dir="$cache_root/$safe_bucket"
    local target_file="$bucket_dir/${safe_key}${archive_ext}"

    # 精确键已存在时不重复打包，仅刷新 LRU 访问时间。
    if [[ -f "$target_file" ]]; then
        touch "$target_file" 2>/dev/null || true
        echo "本地缓存已存在，跳过写入 [${safe_bucket}]：${safe_key}（$(human_size "$target_file")）"
        prune_bucket "$bucket_dir" "$keep_count"
        return 0
    fi

    local existing_paths=()
    local rel_path

    for rel_path in "${paths[@]}"; do
        if [[ -e "$base_dir/$rel_path" ]]; then
            existing_paths+=("$rel_path")
        fi
    done

    if [[ ${#existing_paths[@]} -eq 0 ]]; then
        echo "本地缓存源路径均不存在，跳过写入 [${safe_bucket}]：${safe_key}"
        return 0
    fi

    active_tmp_file="$bucket_dir/.tmp.${safe_key}.$$.${RANDOM}${archive_ext}"

    local start_ts
    start_ts="$(date +%s)"

    if [[ "$use_zstd" == true ]]; then
        tar -C "$base_dir" -cf - "${existing_paths[@]}" | zstd -1 -T0 -q -o "$active_tmp_file"
    else
        tar -C "$base_dir" -cf "$active_tmp_file" "${existing_paths[@]}"
    fi

    # 同文件系统原子替换，防止并发读取到半成品归档。
    mv -f "$active_tmp_file" "$target_file"
    active_tmp_file=""

    local elapsed=$(( $(date +%s) - start_ts ))
    echo "本地缓存已保存 [${safe_bucket}]：${safe_key}（$(human_size "$target_file")，耗时 ${elapsed}s）"

    prune_bucket "$bucket_dir" "$keep_count"
}

if [[ $# -lt 1 ]]; then
    fail "用法：scripts/ci/local-cache.sh <restore|save> ..."
fi

subcommand="$1"
shift

case "$subcommand" in
    restore)
        cmd_restore "$@"
        ;;
    save)
        cmd_save "$@"
        ;;
    *)
        fail "不支持的子命令 “${subcommand}”，请使用 restore 或 save"
        ;;
esac
