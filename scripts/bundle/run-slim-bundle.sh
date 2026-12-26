#!/bin/bash

# 按源码与编译器版本摘要缓存编译后的 `slim-bundle` 二进制，消除每次 `swift` 脚本解释执行的冷启动开销。

set -euo pipefail

# 从脚本位置定位仓库根目录，工具源路径与编译缓存都以它为基准。
project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
src_file="$project_root/scripts/bundle/slim-bundle.swift"
tools_dir="$project_root/.build/tools"
tool_bin="$tools_dir/slim-bundle"
tool_stamp="$tools_dir/slim-bundle.stamp"

# 合并计算源码内容与当前 Swift 编译器版本的 SHA-256 摘要，任一变化即触发重建。
expected_hash="$(
    {
        xcrun swiftc --version | head -n 1
        cat "$src_file"
    } | shasum -a 256 | awk '{print $1}'
)"

# 缓存命中时直接替换当前进程执行，避免额外的子进程开销。
if [[ -x "$tool_bin" && -f "$tool_stamp" && "$(cat "$tool_stamp")" == "$expected_hash" ]]; then
    exec "$tool_bin" "$@"
fi

mkdir -p "$tools_dir"
tmp_bin="$tools_dir/slim-bundle.tmp.$$"

# 编译失败时清理临时二进制，防止残留半成品文件。
cleanup() {
    rm -f "$tmp_bin"
}
trap cleanup EXIT

xcrun swiftc -O "$src_file" -o "$tmp_bin"
mv -f "$tmp_bin" "$tool_bin"
printf '%s' "$expected_hash" > "$tool_stamp"
trap - EXIT

exec "$tool_bin" "$@"
