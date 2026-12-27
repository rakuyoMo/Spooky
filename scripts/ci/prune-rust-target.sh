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

KEEP_HASHES = 3

DEPS_PATTERN = re.compile(r"^(.+)-([0-9a-f]{16})(\..+)?$")
UNIT_HASH_PATTERN = re.compile(r"^[0-9a-f]{16}$")
LEGACY_BUILD_PATTERN = re.compile(r"^(.+)-([0-9a-f]{16})$")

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


# 删除单个文件或目录树，并累加删除项数与释放字节数；已测得体积时直接复用，避免重复遍历目录树。
def remove_artifact(path, is_dir, known_size=None):
    if is_dir:
        if known_size is None:
            _, size = measure_tree(path)
        else:
            size = known_size

        try:
            shutil.rmtree(path)
            return 1, size
        except OSError:
            return 0, 0

    if known_size is None:
        try:
            size = os.lstat(path).st_size
        except OSError:
            size = 0
    else:
        size = known_size

    try:
        os.unlink(path)
        return 1, size
    except OSError:
        return 0, 0


# 按 (crate_stem, kind) 与 16 位哈希分组，仅在分组超过保留上限时测算时间与体积并淘汰旧产物。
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
        elif ext in BIN_EXTENSIONS:
            kind = "bin"
        elif ext in LIB_EXTENSIONS:
            kind = "lib"
        else:
            continue

        groups[(crate_stem, kind)][hash_hex].append((entry.path, is_dir))

    removed_count = 0
    freed_bytes = 0

    for hash_map in groups.values():
        if len(hash_map) <= KEEP_HASHES:
            continue

        measured_hashes = []

        for hash_hex, items in hash_map.items():
            measured_items = []
            max_mtime = 0.0

            for path, is_dir in items:
                if is_dir:
                    mtime, size = measure_tree(path)
                else:
                    try:
                        st = os.lstat(path)
                        mtime, size = st.st_mtime, st.st_size
                    except OSError:
                        continue

                if mtime > max_mtime:
                    max_mtime = mtime

                measured_items.append((path, is_dir, size))

            if measured_items:
                measured_hashes.append((max_mtime, hash_hex, measured_items))

        measured_hashes.sort(key=lambda item: item[0], reverse=True)

        for _, _, items in measured_hashes[KEEP_HASHES:]:
            for path, is_dir, size in items:
                count, freed = remove_artifact(path, is_dir, known_size=size)
                removed_count += count
                freed_bytes += freed

    return removed_count, freed_bytes


# 按 crate_stem 分组，仅在分组超过保留上限时测算目录树时间与体积并淘汰旧增量目录。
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
        groups[crate_stem].append(entry.path)

    removed_count = 0
    freed_bytes = 0

    for dir_list in groups.values():
        if len(dir_list) <= KEEP_HASHES:
            continue

        measured = [(measure_tree(path), path) for path in dir_list]
        measured.sort(key=lambda item: item[0][0], reverse=True)

        for (_, size), path in measured[KEEP_HASHES:]:
            count, freed = remove_artifact(path, True, known_size=size)
            removed_count += count
            freed_bytes += freed

    return removed_count, freed_bytes


# 判断路径是否为非软链接目录。
def is_real_dir(path):
    return os.path.isdir(path) and not os.path.islink(path)


# 从 fingerprint 目录文件名列表提取目标角色与具体 target 名称，优先取主标记文件，其次回退 dep-/output- 前缀。
def extract_unit_identity(fp_names):
    prefixes = (
        ("build-script-", "build-script"),
        ("test-", "test"),
        ("bin-", "bin"),
        ("lib-", "lib"),
        ("example-", "example"),
        ("bench-", "bench"),
    )
    sorted_names = sorted(fp_names)
    primary_names = [
        name
        for name in sorted_names
        if not name.endswith(".json")
        and name != "invoked.timestamp"
        and not name.startswith("dep-")
        and not name.startswith("output-")
    ]

    for prefix, candidate_role in prefixes:
        for name in primary_names:
            if name.startswith(prefix):
                return candidate_role, name[len(prefix):]

    fallback_names = [
        name[4:]
        for name in sorted_names
        if name.startswith("dep-") and not name.endswith(".json")
    ] + [
        name[7:]
        for name in sorted_names
        if name.startswith("output-") and not name.endswith(".json")
    ]

    for prefix, candidate_role in prefixes:
        for stripped in fallback_names:
            if stripped.startswith(prefix):
                return candidate_role, stripped[len(prefix):]

    return "other", ""


# 识别 Cargo 1.100.1 编译单元目录的细分类别（含具体 target 名称），确保构建、测试、检查与构建脚本互不挤占保留名额。
def classify_build_unit(unit_dir):
    run_dir = os.path.join(unit_dir, "run")

    if is_real_dir(run_dir):
        return "run-build-script"

    fp_dir = os.path.join(unit_dir, "fingerprint")
    fp_names = []

    if is_real_dir(fp_dir):
        try:
            fp_names = [entry.name for entry in os.scandir(fp_dir)]
        except OSError:
            fp_names = []

    if any(name.startswith("run-build-script-") for name in fp_names):
        return "run-build-script"

    role, target_name = extract_unit_identity(fp_names)

    if role == "other":
        return "other"

    if role == "build-script":
        return f"build-script:{target_name}" if target_name else "build-script"

    out_dir = os.path.join(unit_dir, "out")
    has_codegen = False

    if is_real_dir(out_dir):
        try:
            for entry in os.scandir(out_dir):
                if not entry.name.endswith(".rmeta") and not entry.name.endswith(".d"):
                    has_codegen = True
                    break
        except OSError:
            pass

    suffix = "codegen" if has_codegen else "meta"
    unit_key = f"{role}:{target_name}" if target_name else role
    return f"{unit_key}-{suffix}"


# 按 (crate_name, unit_category) 清理 Cargo 1.100.1 二级单元目录，并兼容旧版 Cargo 一级 build 目录。
def prune_build_dir(build_dir):
    if not is_real_dir(build_dir):
        return 0, 0

    try:
        entries = list(os.scandir(build_dir))
    except OSError:
        return 0, 0

    unit_groups = defaultdict(list)
    legacy_groups = defaultdict(list)
    crate_dirs = []

    for entry in entries:
        try:
            if not entry.is_dir(follow_symlinks=False):
                continue
        except OSError:
            continue

        unit_candidates = []

        try:
            sub_entries = list(os.scandir(entry.path))
        except OSError:
            sub_entries = []

        for sub in sub_entries:
            if not UNIT_HASH_PATTERN.match(sub.name):
                continue

            try:
                if not sub.is_dir(follow_symlinks=False):
                    continue
            except OSError:
                continue

            has_unit_marker = any(
                is_real_dir(os.path.join(sub.path, marker))
                for marker in ("fingerprint", "out", "run")
            )

            if has_unit_marker:
                unit_candidates.append(sub.path)

        if unit_candidates:
            crate_dirs.append(entry.path)

            for unit_path in unit_candidates:
                category = classify_build_unit(unit_path)
                unit_groups[(entry.name, category)].append(unit_path)

            continue

        legacy_match = LEGACY_BUILD_PATTERN.match(entry.name)

        if not legacy_match:
            continue

        has_out = is_real_dir(os.path.join(entry.path, "out"))
        has_legacy_marker = (
            has_out
            or os.path.lexists(os.path.join(entry.path, "invoked.timestamp"))
            or os.path.lexists(os.path.join(entry.path, "root-output"))
        )

        if not has_legacy_marker:
            continue

        crate_stem = legacy_match.group(1)
        legacy_kind = "legacy-run" if has_out else "legacy-bin"
        legacy_groups[(crate_stem, legacy_kind)].append(entry.path)

    removed_count = 0
    freed_bytes = 0

    for groups in (unit_groups, legacy_groups):
        for dir_list in groups.values():
            if len(dir_list) <= KEEP_HASHES:
                continue

            measured = [(measure_tree(path), path) for path in dir_list]
            measured.sort(key=lambda item: item[0][0], reverse=True)

            for (_, size), path in measured[KEEP_HASHES:]:
                count, freed = remove_artifact(path, True, known_size=size)
                removed_count += count
                freed_bytes += freed

    # 顺带清理已完全清空的 crate 一级目录。
    for crate_dir in crate_dirs:
        try:
            if os.path.isdir(crate_dir) and not os.listdir(crate_dir):
                os.rmdir(crate_dir)
        except OSError:
            pass

    return removed_count, freed_bytes


# 清理 target 目录下的所有陈旧产物与 tmp 临时目录。
def main():
    target_root = sys.argv[1]
    total_removed = 0
    total_freed = 0

    for profile_dir in collect_profile_dirs(target_root):
        count, size = prune_build_dir(os.path.join(profile_dir, "build"))
        total_removed += count
        total_freed += size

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
