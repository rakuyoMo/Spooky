#!/bin/bash

# 在保存 CI 本地缓存前清理 target 目录中跨提交累积的陈旧哈希产物，
# 仅依据文件名模式与 mtime 淘汰旧版本（不依赖 atime，兼容 noatime 文件系统）。
#
# 用法：
#   scripts/ci/prune-rust-target.sh <target 目录路径>

set -euo pipefail

if [[ $# -ne 1 || -z "$1" ]]; then
    echo "用法：scripts/ci/prune-rust-target.sh <target 目录路径>" >&2
    exit 1
fi

target_dir="$1"

if [[ ! -d "$target_dir" ]]; then
    exit 0
fi

if command -v mise >/dev/null 2>&1; then
    python_cmd=(mise exec -- python3)
else
    python_cmd=(python3)
fi

"${python_cmd[@]}" - "$target_dir" <<'PY'
from collections import defaultdict
import os
import re
import shutil
import sys

KEEP_HASHES = 2

DEPS_PATTERN = re.compile(r"^(.+)-([0-9a-f]{16})(\..+)?$")

# rustc 增量编译目录使用 base-36 哈希后缀（`[0-9a-z]+`），而非十六进制。
INCREMENTAL_PATTERN = re.compile(r"^(.+)-([0-9a-z]+)$")

BIN_EXTENSIONS = {None, ".exe", ".dSYM"}
LIB_EXTENSIONS = {".rlib", ".rmeta", ".d", ".o", ".a", ".dylib", ".so", ".dll"}


# 收集需要扫描的 profile 目录（<target>/debug、release 及各三元组子目录）。
def collect_profile_dirs(target_root):
    dirs = []
    seen = set()

    for name in ("debug", "release"):
        candidate = os.path.join(target_root, name)

        if os.path.isdir(candidate) and not os.path.islink(candidate):
            seen.add(candidate)
            dirs.append(candidate)

    try:
        entries = list(os.scandir(target_root))
    except OSError:
        return dirs

    for entry in entries:
        if entry.name in ("debug", "release", "tmp"):
            continue

        try:
            if not entry.is_dir(follow_symlinks=False):
                continue
        except OSError:
            continue

        for name in ("debug", "release"):
            candidate = os.path.join(entry.path, name)

            if candidate not in seen and os.path.isdir(candidate) and not os.path.islink(candidate):
                seen.add(candidate)
                dirs.append(candidate)

    return dirs


# 计算目录树内最新的 mtime 与总字节数，用于排序与释放空间统计。
def measure_tree(root_path):
    try:
        latest_mtime = os.lstat(root_path).st_mtime
    except OSError:
        return 0.0, 0

    total_bytes = 0

    for dirpath, _, filenames in os.walk(root_path, followlinks=False):
        try:
            dir_mtime = os.lstat(dirpath).st_mtime

            if dir_mtime > latest_mtime:
                latest_mtime = dir_mtime
        except OSError:
            pass

        for filename in filenames:
            filepath = os.path.join(dirpath, filename)

            try:
                st = os.lstat(filepath)
                total_bytes += st.st_size

                if st.st_mtime > latest_mtime:
                    latest_mtime = st.st_mtime
            except OSError:
                pass

    return latest_mtime, total_bytes


# 删除单个文件或目录树，并累加删除项数与释放字节数。
def remove_artifact(path, is_dir):
    if is_dir:
        _, size = measure_tree(path)

        try:
            shutil.rmtree(path)
            return 1, size
        except OSError:
            return 0, 0

    try:
        size = os.lstat(path).st_size
    except OSError:
        size = 0

    try:
        os.unlink(path)
        return 1, size
    except OSError:
        return 0, 0


# 按 (crate_stem, kind) 与 16 位哈希分组，清理 deps 中超过保留上限的旧产物。
def prune_deps_dir(deps_dir):
    if not os.path.isdir(deps_dir):
        return 0, 0

    try:
        entries = list(os.scandir(deps_dir))
    except OSError:
        return 0, 0

    groups = defaultdict(lambda: defaultdict(list))

    for entry in entries:
        match = DEPS_PATTERN.match(entry.name)

        if not match:
            continue

        crate_stem, hash_hex, ext = match.group(1), match.group(2), match.group(3)

        try:
            is_dir = entry.is_dir(follow_symlinks=False)
        except OSError:
            continue

        if is_dir:
            if ext != ".dSYM":
                continue

            kind = "bin"
            mtime, _ = measure_tree(entry.path)
        elif ext in BIN_EXTENSIONS:
            kind = "bin"

            try:
                mtime = os.lstat(entry.path).st_mtime
            except OSError:
                continue
        elif ext in LIB_EXTENSIONS:
            kind = "lib"

            try:
                mtime = os.lstat(entry.path).st_mtime
            except OSError:
                continue
        else:
            continue

        groups[(crate_stem, kind)][hash_hex].append((entry.path, is_dir, mtime))

    removed_count = 0
    freed_bytes = 0

    for hash_map in groups.values():
        if len(hash_map) <= KEEP_HASHES:
            continue

        ranked_hashes = sorted(
            hash_map.items(),
            key=lambda item: max(entry_mtime for _, _, entry_mtime in item[1]),
            reverse=True,
        )

        for _, items in ranked_hashes[KEEP_HASHES:]:
            for path, is_dir, _ in items:
                count, size = remove_artifact(path, is_dir)
                removed_count += count
                freed_bytes += size

    return removed_count, freed_bytes


# 按 crate_stem 分组，清理 incremental 中超过保留上限的旧增量目录。
def prune_incremental_dir(incremental_dir):
    if not os.path.isdir(incremental_dir):
        return 0, 0

    try:
        entries = list(os.scandir(incremental_dir))
    except OSError:
        return 0, 0

    groups = defaultdict(list)

    for entry in entries:
        match = INCREMENTAL_PATTERN.match(entry.name)

        if not match:
            continue

        try:
            if not entry.is_dir(follow_symlinks=False):
                continue
        except OSError:
            continue

        crate_stem = match.group(1)
        mtime, _ = measure_tree(entry.path)
        groups[crate_stem].append((mtime, entry.path))

    removed_count = 0
    freed_bytes = 0

    for dir_list in groups.values():
        if len(dir_list) <= KEEP_HASHES:
            continue

        dir_list.sort(key=lambda item: item[0], reverse=True)

        for _, path in dir_list[KEEP_HASHES:]:
            count, size = remove_artifact(path, True)
            removed_count += count
            freed_bytes += size

    return removed_count, freed_bytes


# 清理 target 目录下的所有陈旧产物与 tmp 临时目录。
def main():
    target_root = sys.argv[1]
    total_removed = 0
    total_freed = 0

    for profile_dir in collect_profile_dirs(target_root):
        count, size = prune_deps_dir(os.path.join(profile_dir, "deps"))
        total_removed += count
        total_freed += size

        count, size = prune_incremental_dir(os.path.join(profile_dir, "incremental"))
        total_removed += count
        total_freed += size

    tmp_dir = os.path.join(target_root, "tmp")

    if os.path.lexists(tmp_dir):
        is_dir = os.path.isdir(tmp_dir) and not os.path.islink(tmp_dir)
        count, size = remove_artifact(tmp_dir, is_dir)
        total_removed += count
        total_freed += size

    if total_removed > 0:
        freed_mib = total_freed / (1024 * 1024)
        print(f"已清理 Rust 缓存陈旧产物：{total_removed} 项，释放 {freed_mib:.1f} MiB")


if __name__ == "__main__":
    main()
PY
