#!/bin/bash

set -euo pipefail

# 打印固定的配置项，便于比较不同 runner 可用的资源。
echo 'macOS runner 硬件与初始交换空间'
/usr/sbin/sysctl hw.model hw.logicalcpu hw.physicalcpu hw.memsize vm.swapusage || true

samples_reported=false
cmd_pid=""

# 构建完成后集中打印采样，避免插进命令的输出行。
report_samples() {
    if [[ "$samples_reported" == true ]]; then
        return 0
    fi

    samples_reported=true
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

# 收到 TERM / INT 时向被测命令所在的独立进程组转发信号并等待全部成员退出，再打印资源采样并按标准信号码退出。
handle_signal() {
    local signum="$1"
    local exit_code=$((128 + signum))

    trap - TERM INT EXIT

    if [[ -n "$cmd_pid" ]]; then
        kill -"$signum" -- -"$cmd_pid" 2>/dev/null || kill -"$signum" "$cmd_pid" 2>/dev/null || true
        wait "$cmd_pid" 2>/dev/null || true
        cmd_pid=""
    fi

    report_samples
    exit "$exit_code"
}

# Swift Build 的服务进程也会消耗资源，所以同时采样整台 runner。
sample_log="$(mktemp "${TMPDIR:-/tmp}/spooky-build-samples.XXXXXXXX")"
LC_ALL=C TZ=UTC /usr/bin/top -l 0 -s 15 -n 0 -c d > "$sample_log" &
sampler_pid=$!

# 显式捕获 TERM / INT 与 EXIT，确保被取消或异常终止时仍打印采样并彻底回收子进程。
trap 'handle_signal 15' TERM
trap 'handle_signal 2' INT
trap report_samples EXIT

# 将被测命令放入独立进程组（PGID == cmd_pid），确保收到信号时能整组转发并回收全部后代进程。
/usr/bin/perl -e 'setpgrp(0, 0); exec @ARGV or die $!' -- /usr/bin/time -lp "$@" &
cmd_pid=$!
cmd_status=0
wait "$cmd_pid" || cmd_status=$?
cmd_pid=""
exit "$cmd_status"
