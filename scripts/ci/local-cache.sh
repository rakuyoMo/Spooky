#!/bin/bash

# 自托管 Tart 临时 VM 的宿主机本地缓存工具：
# 借助 Tartelet 自动挂载的 `/Volumes/My Shared Files/cache`（映射宿主机 `~/.tart/cache`），
# 以原子写入的 `.tar.zst`（缺少 zstd 时回退 `.tar`）归档保存与恢复依赖和编译产物，
# 避免经由 VirtioFS 直接暴露大量符号链接或并发锁，同时省去 GitHub 云端缓存上传与下载耗时。
#
# 归档统一使用 64 位 SHA-256 哈希命名并配 `.key` 伴随文件记录原始键，彻底规避 POSIX 255 字节文件名上限。
#
# 用法：
#   scripts/ci/local-cache.sh restore --bucket <桶名> --key <精确键> [--restore-prefix <前缀>] --base <基准目录> [--output-key <输出键名>]
#   scripts/ci/local-cache.sh save    --bucket <桶名> --key <精确键> --base <基准目录> [--keep <保留份数>] <相对路径>...

set -euo pipefail

readonly default_mount_dir="/Volumes/My Shared Files/cache"
readonly cache_root="${SPOOKY_LOCAL_CACHE_DIR:-$default_mount_dir/spooky-ci}"
active_tmp_files=()
active_tmp_dirs=()

# 异常中断退出时自动清理未完成的临时文件与解压暂存目录，避免残留半成品。
cleanup_tmp_files() {
    local file
    local dir

    for file in "${active_tmp_files[@]+"${active_tmp_files[@]}"}"; do
        if [[ -n "$file" ]]; then
            rm -f "$file"
        fi
    done

    for dir in "${active_tmp_dirs[@]+"${active_tmp_dirs[@]}"}"; do
        if [[ -n "$dir" && -d "$dir" ]]; then
            chmod -R u+w "$dir" 2>/dev/null || true
            rm -rf "$dir"
        fi
    done
}
trap cleanup_tmp_files EXIT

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

# 将桶名规范化为安全目录名，禁止空值与路径穿越。
sanitize_bucket() {
    local raw="$1"
    local cleaned

    cleaned="$(printf '%s' "$raw" | tr -c 'A-Za-z0-9._-' '_')"

    if [[ -z "$cleaned" || "$cleaned" == "." || "$cleaned" == ".." ]]; then
        fail "非法的缓存桶名 “${raw}”"
    fi

    printf '%s' "$cleaned"
}

# 计算任意长度缓存键的固定 64 位十六进制 SHA-256 哈希，确保文件名永不超 255 字节。
hash_key() {
    printf '%s' "$1" | shasum -a 256 | awk '{print $1}'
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

# 按修改时间倒序列出桶内 `.key` 匹配指定前缀的归档文件，每行输出 `<归档路径>\t<原始键>`。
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

    stem = name[: -len(ext)]
    archive_path = os.path.join(bucket_dir, name)
    key_path = os.path.join(bucket_dir, f"{stem}.key")

    try:
        with open(key_path, "r", encoding="utf-8") as file:
            stored_key = file.read().strip()

        mtime = os.path.getmtime(archive_path)
    except OSError:
        continue

    if prefix and not stored_key.startswith(prefix):
        continue

    matches.append((mtime, archive_path, stored_key))

matches.sort(key=lambda item: item[0], reverse=True)

for _, archive_path, stored_key in matches:
    print(f"{archive_path}\t{stored_key}")
PY
}

# 将已完整解压的暂存目录树以同卷重命名合并安装到目标基准目录；任一步失败或被信号中断时按操作日志逆序回滚，避免残留半成品或丢失原文件。
install_extracted_tree() {
    local src_dir="$1"
    local dst_dir="$2"
    local backup_dir="$3"

    python3 - "$src_dir" "$dst_dir" "$backup_dir" <<'PY'
import os
import signal
import stat
import sys

src_root, dst_root, backup_root = sys.argv[1], sys.argv[2], sys.argv[3]
journal = []
backup_counter = 0


def handle_termination(signum, _frame):
    raise SystemExit(128 + signum)


signal.signal(signal.SIGTERM, handle_termination)
signal.signal(signal.SIGINT, handle_termination)


def rollback():
    for entry in reversed(journal):
        kind = entry[0]

        try:
            if kind == "rmdir":
                os.makedirs(entry[1], exist_ok=True)
            elif kind == "moved_new":
                _, dst_path, src_path = entry
                if os.path.lexists(dst_path):
                    os.rename(dst_path, src_path)
            elif kind == "backed_up":
                _, dst_path, backup_path = entry
                if os.path.lexists(backup_path) and not os.path.lexists(dst_path):
                    os.rename(backup_path, dst_path)
            elif kind == "replaced":
                _, dst_path, src_path, backup_path = entry
                if os.path.lexists(dst_path):
                    os.rename(dst_path, src_path)
                if os.path.lexists(backup_path):
                    os.rename(backup_path, dst_path)
        except OSError as err:
            print(f"警告：回滚本地缓存条目失败（{entry[1]}）：{err}", file=sys.stderr)


def install_tree(src, dst):
    global backup_counter

    for entry in os.scandir(src):
        target = os.path.join(dst, entry.name)

        if not os.path.lexists(target):
            os.rename(entry.path, target)
            journal.append(("moved_new", target, entry.path))
            continue

        if (
            entry.is_dir(follow_symlinks=False)
            and os.path.isdir(target)
            and not os.path.islink(target)
        ):
            try:
                st = os.lstat(entry.path)
                if not stat.S_ISLNK(st.st_mode):
                    os.chmod(entry.path, st.st_mode | stat.S_IWUSR | stat.S_IXUSR)
            except OSError:
                pass

            install_tree(entry.path, target)
            os.rmdir(entry.path)
            journal.append(("rmdir", entry.path))
        else:
            backup_path = os.path.join(backup_root, f"item-{backup_counter}")
            backup_counter += 1

            os.rename(target, backup_path)
            journal.append(("backed_up", target, backup_path))

            os.rename(entry.path, target)
            journal[-1] = ("replaced", target, entry.path, backup_path)


try:
    install_tree(src_root, dst_root)
except BaseException as err:
    rollback()

    if isinstance(err, Exception):
        print(f"警告：本地缓存安装失败并已回滚：{err}", file=sys.stderr)
        sys.exit(1)

    raise
PY
}

# 在目标目录同卷隔离暂存目录完整解压归档，验证成功后再带回滚保护安装到目标目录；失败时清理暂存与备份目录，不污染目标目录。
extract_archive() {
    local archive_path="$1"
    local base_dir="$2"
    local display_key="$3"
    local staging_dir
    local backup_dir
    local extracted=false

    mkdir -p "$base_dir"
    staging_dir="$(mktemp -d "$base_dir/.spooky-cache-stage.XXXXXX")"
    backup_dir="$(mktemp -d "$base_dir/.spooky-cache-backup.XXXXXX")"
    active_tmp_dirs+=("$staging_dir" "$backup_dir")

    if [[ "$use_zstd" == true ]]; then
        if zstd -dc -T0 "$archive_path" | tar -C "$staging_dir" -xpf -; then
            extracted=true
        fi
    else
        if tar -C "$staging_dir" -xpf "$archive_path"; then
            extracted=true
        fi
    fi

    if [[ "$extracted" != true ]]; then
        chmod -R u+w "$staging_dir" "$backup_dir" 2>/dev/null || true
        rm -rf "$staging_dir" "$backup_dir"
        echo "警告：本地缓存归档损坏或解压失败，已自动移除 ${display_key}" >&2
        rm -f "$archive_path" "${archive_path%"$archive_ext"}.key"
        return 1
    fi

    if ! install_extracted_tree "$staging_dir" "$base_dir" "$backup_dir"; then
        chmod -R u+w "$staging_dir" "$backup_dir" 2>/dev/null || true
        rm -rf "$staging_dir" "$backup_dir"
        echo "警告：本地缓存安装到目标目录失败，已回滚并放弃恢复 ${display_key}" >&2
        return 1
    fi

    chmod -R u+w "$staging_dir" "$backup_dir" 2>/dev/null || true
    rm -rf "$staging_dir" "$backup_dir"
    return 0
}

# 淘汰桶内超出保留数量的最旧缓存（跳过近 60 秒内活跃文件），并清理孤立 `.key` 与超时残留临时文件。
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
archive_stems = set()
key_files = []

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
        stem = name[: -len(ext)]
        archive_stems.add(stem)
        archives.append((mtime, stem, full_path))
    elif name.endswith(".key"):
        key_files.append((mtime, name[:-4], full_path))

archives.sort(key=lambda item: item[0], reverse=True)

for mtime, stem, full_path in archives[keep_count:]:
    if now - mtime < 60:
        continue

    archive_stems.discard(stem)

    for target in (full_path, os.path.join(bucket_dir, f"{stem}.key")):
        try:
            os.remove(target)
        except OSError:
            pass

for mtime, stem, full_path in key_files:
    if stem not in archive_stems and now - mtime >= 60:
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

# 恢复缓存：先按 SHA-256 精确命中，未命中再按 `.key` 前缀回退最新归档。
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
    local key_hash
    safe_bucket="$(sanitize_bucket "$bucket")"
    key_hash="$(hash_key "$key")"

    if ! ensure_bucket_dir "$safe_bucket"; then
        emit_hit_output "$output_key" "false"
        return 0
    fi

    local bucket_dir="$cache_root/$safe_bucket"
    local exact_file="$bucket_dir/${key_hash}${archive_ext}"
    local start_ts
    start_ts="$(date +%s)"

    # 1. 优先尝试精确命中。
    if [[ -f "$exact_file" ]]; then
        if extract_archive "$exact_file" "$base_dir" "$key"; then
            touch "$exact_file" 2>/dev/null || true
            local elapsed=$(( $(date +%s) - start_ts ))
            echo "本地缓存精确命中 [${safe_bucket}]：${key}（$(human_size "$exact_file")，耗时 ${elapsed}s）"
            emit_hit_output "$output_key" "true"
            return 0
        fi
    fi

    # 2. 精确未命中时按原始键前缀回退最近使用的一份归档。
    if [[ -n "$restore_prefix" ]]; then
        local candidate
        local stored_key

        while IFS=$'\t' read -r candidate stored_key; do
            [[ -n "$candidate" ]] || continue

            if extract_archive "$candidate" "$base_dir" "$stored_key"; then
                touch "$candidate" 2>/dev/null || true
                local elapsed=$(( $(date +%s) - start_ts ))
                echo "本地缓存前缀命中 [${safe_bucket}]：${stored_key}（$(human_size "$candidate")，耗时 ${elapsed}s）"
                emit_hit_output "$output_key" "false"
                return 0
            fi
        done < <(list_matching_archives "$bucket_dir" "$restore_prefix")
    fi

    echo "本地缓存未命中 [${safe_bucket}]：${key}"
    emit_hit_output "$output_key" "false"
}

# 保存缓存：精确键已存在时仅刷新 LRU 时间戳；否则先原子写入 `.key` 再原子落盘归档并淘汰旧副本。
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
    local key_hash
    safe_bucket="$(sanitize_bucket "$bucket")"
    key_hash="$(hash_key "$key")"

    if ! ensure_bucket_dir "$safe_bucket"; then
        return 0
    fi

    local bucket_dir="$cache_root/$safe_bucket"
    local target_file="$bucket_dir/${key_hash}${archive_ext}"
    local key_file="$bucket_dir/${key_hash}.key"

    # 精确键已存在时不重复打包，仅刷新 LRU 访问时间并补齐伴随键文件。
    if [[ -f "$target_file" ]]; then
        if [[ ! -f "$key_file" ]]; then
            printf '%s\n' "$key" > "$key_file" 2>/dev/null || true
        fi

        touch "$target_file" 2>/dev/null || true
        echo "本地缓存已存在，跳过写入 [${safe_bucket}]：${key}（$(human_size "$target_file")）"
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
        echo "本地缓存源路径均不存在，跳过写入 [${safe_bucket}]：${key}"
        return 0
    fi

    local tmp_key="$bucket_dir/.tmp.${key_hash}.$$.${RANDOM}.key"
    local tmp_archive="$bucket_dir/.tmp.${key_hash}.$$.${RANDOM}${archive_ext}"
    active_tmp_files=("$tmp_key" "$tmp_archive")

    local start_ts
    start_ts="$(date +%s)"

    printf '%s\n' "$key" > "$tmp_key"

    if [[ "$use_zstd" == true ]]; then
        tar -C "$base_dir" -cf - "${existing_paths[@]}" | zstd -1 -T0 -q -o "$tmp_archive"
    else
        tar -C "$base_dir" -cf "$tmp_archive" "${existing_paths[@]}"
    fi

    # 先原子落盘 `.key`，再原子替换归档，保证读侧看到归档时原始键已完整就绪。
    mv -f "$tmp_key" "$key_file"
    mv -f "$tmp_archive" "$target_file"
    active_tmp_files=()

    local elapsed=$(( $(date +%s) - start_ts ))
    echo "本地缓存已保存 [${safe_bucket}]：${key}（$(human_size "$target_file")，耗时 ${elapsed}s）"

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
