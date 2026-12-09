#!/bin/bash

set -euo pipefail

# 打印固定的配置项，便于比较不同 runner 可用的资源。
echo 'macOS runner 硬件与初始交换空间'
/usr/sbin/sysctl hw.model hw.logicalcpu hw.physicalcpu hw.memsize vm.swapusage || true

# 构建完成后集中打印采样，避免插进命令的输出行。
report_samples() {
    kill "$sampler_pid" 2>/dev/null || true
    wait "$sampler_pid" 2>/dev/null || true

    # 跳过首条基线，磁盘读写量对应相邻两次采样之间的区间。
    echo '::group::runner 资源采样（UTC，每 15 秒）'
    /usr/bin/awk '
        /^[0-9]+\// { timestamp = $0; samples++ }
        /^Load Avg:/ { load = $0 }
        /^CPU usage:/ { cpu = $0 }
        /^PhysMem:/ { memory = $0 }
        /^VM:/ { vm = $0 }
        /^Disks:/ && samples > 1 {
            printf "[runner %s UTC] %s | %s | %s | %s | %s\n", timestamp, load, cpu, memory, vm, $0
        }
    ' "$sample_log" || true
    echo '::endgroup::'
    rm -f -- "$sample_log" || true
}

# Swift Build 的服务进程也会消耗资源，所以同时采样整台 runner。
sample_log="$(mktemp "${TMPDIR:-/tmp}/spooky-build-samples.XXXXXXXX")"
LC_ALL=C TZ=UTC /usr/bin/top -l 0 -s 15 -n 0 -c d > "$sample_log" &
sampler_pid=$!

# 构建成功或失败都停止采样，并保留实际命令的退出码。
trap report_samples EXIT
/usr/bin/time -lp "$@"

