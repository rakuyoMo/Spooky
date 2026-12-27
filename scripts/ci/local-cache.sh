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

readonly script_path="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")"
readonly default_mount_dir="/Volumes/My Shared Files/cache"
readonly cache_root="${SPOOKY_LOCAL_CACHE_DIR:-$default_mount_dir/spooky-ci}"
active_tmp_files=()
active_tmp_dirs=()
active_child_pid=""

if command -v mise >/dev/null 2>&1; then
    python_cmd=(mise exec -- python3)
else
    python_cmd=(python3)
fi

if command -v zstd >/dev/null 2>&1; then
    readonly use_zstd=true
    readonly archive_ext=".tar.zst"
else
    readonly use_zstd=false
    readonly archive_ext=".tar"
fi

# 公共 Python 辅助库：由安全删除、跨父目录只读目录移动、WAL 读取、逆序回滚与恢复标记复用，确保各路径语义一致。
readonly cache_py_common='
import json
import os
import shutil
import stat
import sys


def make_writable_no_follow(path):
    try:
        st = os.lstat(path)
    except OSError:
        return

    if stat.S_ISLNK(st.st_mode):
        return

    if stat.S_ISDIR(st.st_mode):
        desired = st.st_mode | stat.S_IRUSR | stat.S_IWUSR | stat.S_IXUSR
    else:
        desired = st.st_mode | stat.S_IWUSR

    if desired != st.st_mode:
        try:
            os.chmod(path, desired)
        except OSError:
            pass


def safe_rmtree(root_path):
    if not os.path.lexists(root_path):
        return

    if os.path.islink(root_path) or not os.path.isdir(root_path):
        os.unlink(root_path)
        return

    make_writable_no_follow(root_path)

    for dirpath, dirnames, filenames in os.walk(root_path, topdown=True, followlinks=False):
        make_writable_no_follow(dirpath)

        for dname in dirnames:
            dpath = os.path.join(dirpath, dname)

            if not os.path.islink(dpath):
                make_writable_no_follow(dpath)

        for fname in filenames:
            fpath = os.path.join(dirpath, fname)

            if not os.path.islink(fpath):
                make_writable_no_follow(fpath)

    def handle_remove_readonly(func, path, exc_info):
        if not os.path.islink(path):
            make_writable_no_follow(path)
            func(path)
        else:
            raise exc_info[1]

    shutil.rmtree(root_path, onerror=handle_remove_readonly)


def remove_entry_safely(path):
    if not os.path.lexists(path):
        return

    if os.path.islink(path) or not os.path.isdir(path):
        os.unlink(path)
    else:
        safe_rmtree(path)


def rename_entry_across_parents(src, dst):
    st = os.lstat(src)

    if not stat.S_ISDIR(st.st_mode):
        os.rename(src, dst)
        return

    orig_mode = stat.S_IMODE(st.st_mode)
    needs_writable = (orig_mode & stat.S_IWUSR) == 0

    if needs_writable:
        os.chmod(src, orig_mode | stat.S_IWUSR)

    try:
        os.rename(src, dst)
    except OSError:
        if needs_writable:
            try:
                os.chmod(src, orig_mode)
            except OSError:
                pass

        raise

    if needs_writable:
        os.chmod(dst, orig_mode)


def load_journal(journal_path):
    entries = []

    with open(journal_path, "r", encoding="utf-8") as file:
        lines = file.readlines()

    for idx, raw_line in enumerate(lines):
        stripped = raw_line.strip()

        if not stripped:
            continue

        try:
            entries.append(json.loads(stripped))
        except json.JSONDecodeError as err:
            is_last_incomplete = idx == len(lines) - 1 and not raw_line.endswith("\n")

            if is_last_incomplete:
                break

            raise ValueError(f"WAL 日志第 {idx + 1} 行解析失败：{err}")

    return entries


def move_back_to_stage(target, src):
    if not os.path.lexists(target):
        return

    parent_src = os.path.dirname(src)
    os.makedirs(parent_src, exist_ok=True)
    make_writable_no_follow(parent_src)

    if os.path.lexists(src):
        remove_entry_safely(target)
    else:
        rename_entry_across_parents(target, src)


def rollback_one_entry(entry):
    op = entry.get("op")
    target = entry.get("target")
    src = entry.get("src")

    if op == "move_new":
        move_back_to_stage(target, src)
        return None

    if op == "replace":
        backup = entry.get("backup")

        if os.path.lexists(backup):
            move_back_to_stage(target, src)
            rename_entry_across_parents(backup, target)

        return None

    return f"未知 WAL 操作类型 “{op}”：{target}"


def rollback_entries(entries):
    errors = []

    for entry in reversed(entries):
        try:
            err_msg = rollback_one_entry(entry)

            if err_msg is not None:
                errors.append(err_msg)
        except OSError as err:
            op = entry.get("op")
            target = entry.get("target")
            errors.append(f"{op}（{target}）：{err}")

    return errors


def mark_preserve_recovery(txn_dir, errors):
    preserve_path = os.path.join(txn_dir, "PRESERVE_RECOVERY")

    try:
        with open(preserve_path, "w", encoding="utf-8") as file:
            for err in errors:
                file.write(err + "\n")

            file.flush()
            os.fsync(file.fileno())
    except OSError as mark_err:
        print(f"错误：写入 PRESERVE_RECOVERY 标记失败（{preserve_path}）：{mark_err}", file=sys.stderr)
'

# 拼接公共 Python 辅助库与业务脚本并执行。
run_python_common() {
    local body="$1"
    shift

    "${python_cmd[@]}" -c "${cache_py_common}"$'\n'"${body}" "$@"
}

# 使用不跟随软链接的方式安全删除目录树（绝不沿软链接修改外部权限）。
safe_remove_dirs() {
    if [[ $# -eq 0 ]]; then
        return 0
    fi

    local py_script='
for target_dir in sys.argv[1:]:
    if target_dir:
        try:
            safe_rmtree(target_dir)
        except OSError:
            pass
'

    run_python_common "$py_script" "$@"
}

# 异常中断退出时自动清理未完成的临时文件与解压暂存目录；若事务目录含恢复标记或未提交日志则严禁删除。
cleanup_tmp_files() {
    local file
    local dir
    local dirs_to_remove=()

    for file in "${active_tmp_files[@]+"${active_tmp_files[@]}"}"; do
        if [[ -n "$file" ]]; then
            rm -f "$file"
        fi
    done

    for dir in "${active_tmp_dirs[@]+"${active_tmp_dirs[@]}"}"; do
        if [[ -n "$dir" && -d "$dir" ]]; then
            if [[ -e "$dir/PRESERVE_RECOVERY" \
                || -L "$dir/PRESERVE_RECOVERY" \
                || -e "$dir/journal.jsonl" \
                || -L "$dir/journal.jsonl" ]]; then
                continue
            fi

            dirs_to_remove+=("$dir")
        fi
    done

    if [[ ${#dirs_to_remove[@]} -gt 0 ]]; then
        safe_remove_dirs "${dirs_to_remove[@]}" || true
    fi
}

# 终止当前运行中的可中断子进程组，防止全局信号清理被打包或解压过程阻塞。
terminate_active_child() {
    local signum="${1:-15}"

    if [[ -n "$active_child_pid" ]]; then
        kill -"$signum" "$active_child_pid" 2>/dev/null || true
        wait "$active_child_pid" 2>/dev/null || true
        active_child_pid=""
    fi
}

# 全局信号处理：非安装阶段收到 TERM / INT 时立即终止子进程、清理临时现场并按标准信号码退出。
handle_global_signal() {
    local signum="$1"
    local exit_code=$((128 + signum))

    trap - TERM INT EXIT
    terminate_active_child "$signum"
    cleanup_tmp_files
    exit "$exit_code"
}

# 注册全局信号捕获；进入在线安装阶段时会临时切换为子进程信号转发模式，退出后恢复。
install_global_signal_traps() {
    trap 'handle_global_signal 15' TERM
    trap 'handle_global_signal 2' INT
}

trap cleanup_tmp_files EXIT
install_global_signal_traps

# 在独立会话组内运行单条命令或两段管道（以 `--` 分隔），支持立即响应外层 TERM / INT 终止整条链路。
run_interruptible() {
    local runner_script='
import os
import signal
import subprocess
import sys

args = sys.argv[1:]
procs = []
interrupted_sig = None


def forward(signum, _frame):
    global interrupted_sig

    if interrupted_sig is None:
        interrupted_sig = signum

    for proc in procs:
        try:
            os.killpg(proc.pid, signum)
        except OSError:
            pass


signal.signal(signal.SIGTERM, forward)
signal.signal(signal.SIGINT, forward)

if "--" in args:
    sep = args.index("--")
    p1 = subprocess.Popen(args[:sep], stdout=subprocess.PIPE, start_new_session=True)
    procs.append(p1)

    if interrupted_sig is not None:
        forward(interrupted_sig, None)

    p2 = subprocess.Popen(args[sep + 1 :], stdin=p1.stdout, start_new_session=True)
    procs.append(p2)
    p1.stdout.close()

    if interrupted_sig is not None:
        forward(interrupted_sig, None)

    rc2 = p2.wait()
    rc1 = p1.wait()

    if interrupted_sig is not None:
        sys.exit(128 + interrupted_sig)

    sys.exit(rc2 if rc2 != 0 else rc1)

p = subprocess.Popen(args, start_new_session=True)
procs.append(p)

if interrupted_sig is not None:
    forward(interrupted_sig, None)

rc = p.wait()

if interrupted_sig is not None:
    sys.exit(128 + interrupted_sig)

sys.exit(rc)
'

    local rc=0

    "${python_cmd[@]}" -c "$runner_script" "$@" &
    active_child_pid=$!
    wait "$active_child_pid" || rc=$?
    active_child_pid=""
    return "$rc"
}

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

# 在操作基准目录前对规范路径对应的外部锁文件加排他锁，并原进程 exec 进入已加锁分支，避免污染工作树。
acquire_base_lock_and_reexec() {
    local locked_subcmd="$1"
    local base_dir="$2"
    shift 2

    local lock_script='
import fcntl
import hashlib
import os
import sys

base_dir = sys.argv[1]
target_script = sys.argv[2]
subcmd = sys.argv[3]
rest_args = sys.argv[4:]

tmp_root = os.environ.get("TMPDIR") or "/tmp"
canonical = os.path.realpath(base_dir)
digest = hashlib.sha256(canonical.encode("utf-8")).hexdigest()
lock_path = os.path.join(tmp_root, f"spooky-local-cache-lock-{digest}.lock")

os.makedirs(tmp_root, exist_ok=True)
fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o644)
fcntl.flock(fd, fcntl.LOCK_EX)
os.set_inheritable(fd, True)

os.execv("/bin/bash", ["/bin/bash", target_script, subcmd, *rest_args])
'

    exec "${python_cmd[@]}" -c "$lock_script" "$base_dir" "$script_path" "$locked_subcmd" "$@"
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

    mkdir -p "$cache_root/$bucket" || return 1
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

    "${python_cmd[@]}" - "$bucket_dir" "$prefix" "$archive_ext" <<'PY'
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

# 持锁启动时扫描基准目录下遗留的 `.spooky-cache-txn.*` 事务目录，对含 WAL 日志的异常中断现场执行幂等回滚。
recover_pending_transactions() {
    local base_dir="$1"

    if [[ ! -d "$base_dir" ]]; then
        return 0
    fi

    local recovery_script='
def recover_one_txn(txn_dir):
    journal_path = os.path.join(txn_dir, "journal.jsonl")
    preserve_path = os.path.join(txn_dir, "PRESERVE_RECOVERY")

    if not os.path.lexists(journal_path) and not os.path.lexists(preserve_path):
        try:
            safe_rmtree(txn_dir)
        except OSError as err:
            print(f"错误：清理未提交的残留事务目录失败（{txn_dir}）：{err}", file=sys.stderr)
            sys.exit(2)

        return

    if not os.path.lexists(journal_path) and os.path.lexists(preserve_path):
        print(
            f"错误：发现缺少 journal.jsonl 的保留恢复目录，请人工核查：{txn_dir}",
            file=sys.stderr,
        )
        sys.exit(2)

    try:
        entries = load_journal(journal_path)
    except (OSError, ValueError) as err:
        mark_preserve_recovery(txn_dir, [str(err)])
        print(
            f"错误：读取残留缓存恢复日志失败，已保留恢复目录（含 backup/ 与 journal.jsonl）：{txn_dir}",
            file=sys.stderr,
        )
        print(f"  原因：{err}", file=sys.stderr)
        sys.exit(2)

    errors = rollback_entries(entries)

    if errors:
        mark_preserve_recovery(txn_dir, errors)
        print(
            f"错误：自动恢复上次中断的本地缓存事务失败，已保留恢复目录（含 backup/ 与 journal.jsonl）：{txn_dir}",
            file=sys.stderr,
        )

        for err in errors:
            print(f"  原因：{err}", file=sys.stderr)

        sys.exit(2)

    try:
        if os.path.lexists(preserve_path):
            os.unlink(preserve_path)

        os.unlink(journal_path)
        safe_rmtree(txn_dir)
    except OSError as err:
        mark_preserve_recovery(txn_dir, [f"清理已恢复事务目录失败：{err}"])
        print(
            f"错误：清理已恢复缓存事务目录失败，已保留恢复目录：{txn_dir}（{err}）",
            file=sys.stderr,
        )
        sys.exit(2)

    print(f"注意：已自动恢复上次中断的本地缓存事务并清理现场：{txn_dir}", file=sys.stderr)


def main():
    base_dir = sys.argv[1]

    try:
        txn_candidates = sorted(
            entry.path
            for entry in os.scandir(base_dir)
            if entry.name.startswith(".spooky-cache-txn.") and entry.is_dir(follow_symlinks=False)
        )
    except OSError as err:
        print(f"错误：扫描残留缓存事务目录失败（{base_dir}）：{err}", file=sys.stderr)
        sys.exit(2)

    for txn_dir in txn_candidates:
        recover_one_txn(txn_dir)


main()
'

    run_python_common "$recovery_script" "$base_dir" || return $?
}

# 校验已解压到暂存目录的内容不含 `..` 路径穿越或 `.spooky-cache-txn.*` 保留前缀。
validate_staged_tree() {
    local stage_dir="$1"

    local validate_script='
import os
import sys

stage_dir = sys.argv[1]
canonical_stage = os.path.realpath(stage_dir)

for dirpath, dirnames, filenames in os.walk(stage_dir, topdown=True, followlinks=False):
    real_dir = os.path.realpath(dirpath)

    if real_dir != canonical_stage and not real_dir.startswith(canonical_stage + os.sep):
        print(f"错误：暂存目录路径越界：{dirpath}", file=sys.stderr)
        sys.exit(1)

    for name in dirnames + filenames:
        if name == ".." or name.startswith(".spooky-cache-txn."):
            print(f"错误：归档包含非法路径或保留前缀 “{name}”", file=sys.stderr)
            sys.exit(1)
'

    "${python_cmd[@]}" -c "$validate_script" "$stage_dir" || return $?
}

# 只读流式校验归档文件是否自身损坏（不触碰本地解压落盘路径）。
verify_archive_stream() {
    local archive_path="$1"

    if [[ "$use_zstd" == true ]]; then
        run_interruptible zstd -dc "$archive_path" -- tar -tf - >/dev/null 2>&1
    else
        run_interruptible tar -tf "$archive_path" >/dev/null 2>&1
    fi
}

# 将已完整解压的暂存目录树以同卷重命名合并安装到目标基准目录；任一步失败或被信号中断时按 WAL 日志逆序幂等回滚。
install_extracted_tree() {
    local txn_dir="$1"
    local dst_dir="$2"

    local installer_script='
import errno
import signal

txn_dir = sys.argv[1]
dst_root = sys.argv[2]
src_root = os.path.join(txn_dir, "stage")
backup_root = os.path.join(txn_dir, "backup")
journal_path = os.path.join(txn_dir, "journal.jsonl")

pending_signal = None
journal_entries = []
journal_file = None
backup_counter = 0


class SignalInterrupted(Exception):
    def __init__(self, signum):
        self.signum = signum
        super().__init__(f"收到中断信号 {signum}")


def handle_signal(signum, _frame):
    global pending_signal

    if pending_signal is None:
        pending_signal = signum


signal.signal(signal.SIGTERM, handle_signal)
signal.signal(signal.SIGINT, handle_signal)


def check_signal():
    if pending_signal is not None:
        raise SignalInterrupted(pending_signal)


def target_exists(path):
    try:
        os.lstat(path)
        return True
    except OSError as err:
        if err.errno in (errno.ENOENT, errno.ENOTDIR):
            return False

        raise


def append_journal(record):
    global journal_file

    if journal_file is None:
        journal_file = open(journal_path, "a", encoding="utf-8")

    journal_file.write(json.dumps(record, ensure_ascii=False) + "\n")
    journal_file.flush()
    os.fsync(journal_file.fileno())
    journal_entries.append(record)


def close_journal():
    global journal_file

    if journal_file is not None:
        try:
            journal_file.close()
        except OSError:
            pass

        journal_file = None


def commit_transaction():
    close_journal()

    if os.path.lexists(journal_path):
        os.unlink(journal_path)


def cleanup_committed_or_rolled_back():
    commit_transaction()
    safe_rmtree(txn_dir)


def prepare_staged_dir_for_merge(path):
    try:
        st = os.lstat(path)

        if not stat.S_ISLNK(st.st_mode):
            desired_mode = st.st_mode | stat.S_IWUSR | stat.S_IXUSR

            if desired_mode != st.st_mode:
                os.chmod(path, desired_mode)
    except OSError:
        pass


def install_tree(src, dst):
    global backup_counter

    for entry in os.scandir(src):
        check_signal()
        target = os.path.join(dst, entry.name)

        if not target_exists(target):
            append_journal({"op": "move_new", "target": target, "src": entry.path})
            check_signal()
            rename_entry_across_parents(entry.path, target)
            check_signal()
            continue

        if (
            entry.is_dir(follow_symlinks=False)
            and os.path.isdir(target)
            and not os.path.islink(target)
        ):
            prepare_staged_dir_for_merge(entry.path)
            install_tree(entry.path, target)
        else:
            backup_path = os.path.join(backup_root, f"item-{backup_counter}")
            backup_counter += 1

            append_journal(
                {
                    "op": "replace",
                    "target": target,
                    "src": entry.path,
                    "backup": backup_path,
                }
            )
            check_signal()
            rename_entry_across_parents(target, backup_path)
            check_signal()
            rename_entry_across_parents(entry.path, target)
            check_signal()


def finish_with_rollback(reason_prefix, exit_code):
    rollback_errors = rollback_entries(journal_entries)
    close_journal()

    if rollback_errors:
        mark_preserve_recovery(txn_dir, rollback_errors)
        print(
            f"错误：{reason_prefix}且回滚失败，已保留恢复目录（含 backup/ 与 journal.jsonl）：{txn_dir}",
            file=sys.stderr,
        )

        for rb_err in rollback_errors:
            print(f"  回滚错误：{rb_err}", file=sys.stderr)

        sys.exit(2)

    try:
        cleanup_committed_or_rolled_back()
    except OSError as clean_err:
        mark_preserve_recovery(txn_dir, [f"清理已回滚事务目录失败：{clean_err}"])
        print(
            f"错误：{reason_prefix}回滚后清理事务目录失败，已保留恢复目录：{txn_dir}（{clean_err}）",
            file=sys.stderr,
        )
        sys.exit(2)

    sys.exit(exit_code)


try:
    install_tree(src_root, dst_root)
    commit_transaction()
except SignalInterrupted as sig_err:
    finish_with_rollback(f"收到信号 {sig_err.signum} ", 128 + sig_err.signum)
except Exception as err:
    print(f"警告：本地缓存安装失败并回滚：{err}", file=sys.stderr)
    finish_with_rollback("本地缓存安装失败", 1)

# journal.jsonl 已删除，事务已正式提交；后续目录清理失败绝不触发回滚，仅打印警告后正常退出。
try:
    safe_rmtree(txn_dir)
except OSError as clean_err:
    print(
        f"警告：本地缓存已提交，但清理临时事务目录失败（{txn_dir}）：{clean_err}",
        file=sys.stderr,
    )

sys.exit(0)
'

    local forward_sig=""
    local install_pid=""
    local install_rc=0
    local combined_installer="${cache_py_common}"$'\n'"${installer_script}"

    trap 'forward_sig=TERM; [[ -n "${install_pid:-}" ]] && kill -TERM "$install_pid" 2>/dev/null || true' TERM
    trap 'forward_sig=INT; [[ -n "${install_pid:-}" ]] && kill -INT "$install_pid" 2>/dev/null || true' INT

    "${python_cmd[@]}" -c "$combined_installer" "$txn_dir" "$dst_dir" &
    install_pid=$!

    if [[ -n "$forward_sig" ]]; then
        kill -"$forward_sig" "$install_pid" 2>/dev/null || true
    fi

    while true; do
        install_rc=0
        wait "$install_pid" || install_rc=$?

        if kill -0 "$install_pid" 2>/dev/null; then
            continue
        fi

        break
    done

    install_global_signal_traps

    if [[ "$install_rc" -eq 2 ]]; then
        return 2
    fi

    if [[ "$forward_sig" == "TERM" ]]; then
        return 143
    fi

    if [[ "$forward_sig" == "INT" ]]; then
        return 130
    fi

    return "$install_rc"
}

# 在目标目录同卷单一事务目录完整解压归档，校验通过后再带 WAL 回滚保护安装到目标目录。
extract_archive() {
    local archive_path="$1"
    local base_dir="$2"
    local display_key="$3"
    local txn_dir=""
    local stage_dir=""
    local backup_dir=""
    local extract_ok=false

    if ! mkdir -p "$base_dir"; then
        echo "警告：无法创建目标基准目录（${base_dir}），放弃恢复 ${display_key}" >&2
        return 1
    fi

    txn_dir="$(mktemp -d "$base_dir/.spooky-cache-txn.XXXXXX" 2>/dev/null)" || txn_dir=""

    if [[ -z "$txn_dir" || ! -d "$txn_dir" ]]; then
        echo "警告：无法在目标目录创建本地缓存事务目录（${base_dir}），放弃恢复 ${display_key}" >&2
        return 1
    fi

    active_tmp_dirs+=("$txn_dir")
    stage_dir="$txn_dir/stage"
    backup_dir="$txn_dir/backup"

    if ! mkdir -p "$stage_dir" "$backup_dir"; then
        safe_remove_dirs "$txn_dir" || true
        echo "警告：无法初始化本地缓存事务子目录（${txn_dir}），放弃恢复 ${display_key}" >&2
        return 1
    fi

    # 解压前刷新共享归档时间戳，避免并发淘汰任务在读取期间将其当作过期缓存删除。
    touch "$archive_path" 2>/dev/null || true

    if [[ "$use_zstd" == true ]]; then
        if run_interruptible zstd -dc -T0 "$archive_path" -- tar -C "$stage_dir" -xpf -; then
            extract_ok=true
        fi
    else
        if run_interruptible tar -C "$stage_dir" -xpf "$archive_path"; then
            extract_ok=true
        fi
    fi

    if [[ "$extract_ok" != true ]]; then
        if verify_archive_stream "$archive_path"; then
            safe_remove_dirs "$txn_dir" || true
            echo "警告：本地缓存归档完好但解压落盘失败，保留共享归档并放弃恢复 ${display_key}" >&2
            return 1
        fi

        safe_remove_dirs "$txn_dir" || true
        echo "警告：本地缓存归档损坏或解压失败，已自动移除 ${display_key}" >&2
        rm -f "$archive_path" "${archive_path%"$archive_ext"}.key"
        return 1
    fi

    if ! validate_staged_tree "$stage_dir"; then
        safe_remove_dirs "$txn_dir" || true
        echo "警告：本地缓存归档包含非法路径，已自动移除 ${display_key}" >&2
        rm -f "$archive_path" "${archive_path%"$archive_ext"}.key"
        return 1
    fi

    local install_rc=0
    install_extracted_tree "$txn_dir" "$base_dir" || install_rc=$?

    if [[ "$install_rc" -eq 0 ]]; then
        active_tmp_dirs=()
        return 0
    fi

    if [[ "$install_rc" -eq 1 ]]; then
        echo "警告：本地缓存安装到目标目录失败，已回滚并放弃恢复 ${display_key}" >&2
        return 1
    fi

    return "$install_rc"
}

# 淘汰桶内超出保留数量的最旧缓存（跳过近 60 秒内活跃文件），并清理孤立 `.key` 与超时残留临时文件。
prune_bucket() {
    local bucket_dir="$1"
    local keep_count="$2"

    "${python_cmd[@]}" - "$bucket_dir" "$keep_count" "$archive_ext" <<'PY'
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

# 恢复缓存：持锁后先自动恢复遗留事务，再按精确键命中或按 `.key` 前缀回退最新归档。
cmd_restore() {
    local locked=false

    if [[ "${1:-}" == "--locked" ]]; then
        locked=true
        shift
    fi

    local raw_args=("$@")
    local bucket=""
    local key=""
    local restore_prefix=""
    local base_dir=""
    local output_key="cache-hit"

    while [[ $# -gt 0 ]]; do
        case "$1" in
            --bucket)
                [[ $# -ge 2 ]] || fail "$1 缺少参数值"
                bucket="$2"
                shift 2
                ;;
            --key)
                [[ $# -ge 2 ]] || fail "$1 缺少参数值"
                key="$2"
                shift 2
                ;;
            --restore-prefix)
                [[ $# -ge 2 ]] || fail "$1 缺少参数值"
                restore_prefix="$2"
                shift 2
                ;;
            --base)
                [[ $# -ge 2 ]] || fail "$1 缺少参数值"
                base_dir="$2"
                shift 2
                ;;
            --output-key)
                [[ $# -ge 2 ]] || fail "$1 缺少参数值"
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

    if [[ "$locked" != true ]]; then
        acquire_base_lock_and_reexec "__locked_restore" "$base_dir" "${raw_args[@]}"
    fi

    local safe_bucket
    local key_hash
    safe_bucket="$(sanitize_bucket "$bucket")"
    key_hash="$(hash_key "$key")"

    # 先恢复上次因强杀或崩溃残留的未完成事务，若恢复失败必须以非零码终止。
    local recover_rc=0
    recover_pending_transactions "$base_dir" || recover_rc=$?

    if [[ "$recover_rc" -ne 0 ]]; then
        return "$recover_rc"
    fi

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
        local extract_rc=0
        extract_archive "$exact_file" "$base_dir" "$key" || extract_rc=$?

        if [[ "$extract_rc" -eq 0 ]]; then
            touch "$exact_file" 2>/dev/null || true
            local elapsed=$(( $(date +%s) - start_ts ))
            echo "本地缓存精确命中 [${safe_bucket}]：${key}（$(human_size "$exact_file")，耗时 ${elapsed}s）"
            emit_hit_output "$output_key" "true"
            return 0
        elif [[ "$extract_rc" -ne 1 ]]; then
            return "$extract_rc"
        fi
    fi

    # 2. 精确未命中时按原始键前缀回退最近使用的一份归档。
    if [[ -n "$restore_prefix" ]]; then
        local candidate
        local stored_key
        local candidates=()

        while IFS=$'\t' read -r candidate stored_key; do
            [[ -n "$candidate" ]] || continue
            candidates+=("${candidate}"$'\t'"${stored_key}")
        done < <(list_matching_archives "$bucket_dir" "$restore_prefix")

        local entry
        for entry in "${candidates[@]+"${candidates[@]}"}"; do
            candidate="${entry%%$'\t'*}"
            stored_key="${entry#*$'\t'}"

            local prefix_rc=0
            extract_archive "$candidate" "$base_dir" "$stored_key" || prefix_rc=$?

            if [[ "$prefix_rc" -eq 0 ]]; then
                touch "$candidate" 2>/dev/null || true
                local elapsed=$(( $(date +%s) - start_ts ))
                echo "本地缓存前缀命中 [${safe_bucket}]：${stored_key}（$(human_size "$candidate")，耗时 ${elapsed}s）"
                emit_hit_output "$output_key" "false"
                return 0
            elif [[ "$prefix_rc" -ne 1 ]]; then
                return "$prefix_rc"
            fi
        done
    fi

    echo "本地缓存未命中 [${safe_bucket}]：${key}"
    emit_hit_output "$output_key" "false"
}

# 若精确键归档已存在则刷新访问时间、按需补齐 `.key` 并执行桶内淘汰。
refresh_existing_cache_entry() {
    local bucket_dir="$1"
    local key_hash="$2"
    local key="$3"
    local target_file="$4"
    local key_file="$5"
    local safe_bucket="$6"
    local keep_count="$7"

    if [[ ! -f "$key_file" ]]; then
        local tmp_repair_key
        tmp_repair_key="$(mktemp "$bucket_dir/.tmp.${key_hash}.XXXXXX" 2>/dev/null)" || tmp_repair_key=""

        if [[ -n "$tmp_repair_key" ]]; then
            active_tmp_files+=("$tmp_repair_key")

            if printf '%s\n' "$key" > "$tmp_repair_key" 2>/dev/null; then
                mv -f "$tmp_repair_key" "$key_file" 2>/dev/null || rm -f "$tmp_repair_key" 2>/dev/null || true
            else
                rm -f "$tmp_repair_key" 2>/dev/null || true
            fi

            active_tmp_files=()
        fi
    fi

    touch "$target_file" 2>/dev/null || true
    echo "本地缓存已存在，跳过写入 [${safe_bucket}]：${key}（$(human_size "$target_file")）"
    prune_bucket "$bucket_dir" "$keep_count"
}

# 保存缓存：持锁后先自动恢复遗留事务，精确键已存在时仅刷新时间戳；否则先原子写入 `.key` 再原子落盘归档。
cmd_save() {
    local locked=false

    if [[ "${1:-}" == "--locked" ]]; then
        locked=true
        shift
    fi

    local raw_args=("$@")
    local bucket=""
    local key=""
    local base_dir=""
    local keep_count="3"
    local paths=()

    while [[ $# -gt 0 ]]; do
        case "$1" in
            --bucket)
                [[ $# -ge 2 ]] || fail "$1 缺少参数值"
                bucket="$2"
                shift 2
                ;;
            --key)
                [[ $# -ge 2 ]] || fail "$1 缺少参数值"
                key="$2"
                shift 2
                ;;
            --base)
                [[ $# -ge 2 ]] || fail "$1 缺少参数值"
                base_dir="$2"
                shift 2
                ;;
            --keep)
                [[ $# -ge 2 ]] || fail "$1 缺少参数值"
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

    if [[ "$locked" != true ]]; then
        acquire_base_lock_and_reexec "__locked_save" "$base_dir" "${raw_args[@]}"
    fi

    local safe_bucket
    local key_hash
    safe_bucket="$(sanitize_bucket "$bucket")"
    key_hash="$(hash_key "$key")"

    # 打包前先检查并恢复遗留事务，防止把回滚中断的半成品写入缓存。
    local recover_rc=0
    recover_pending_transactions "$base_dir" || recover_rc=$?

    if [[ "$recover_rc" -ne 0 ]]; then
        return "$recover_rc"
    fi

    if ! ensure_bucket_dir "$safe_bucket"; then
        return 0
    fi

    local bucket_dir="$cache_root/$safe_bucket"
    local target_file="$bucket_dir/${key_hash}${archive_ext}"
    local key_file="$bucket_dir/${key_hash}.key"

    if [[ -f "$target_file" ]]; then
        refresh_existing_cache_entry \
            "$bucket_dir" \
            "$key_hash" \
            "$key" \
            "$target_file" \
            "$key_file" \
            "$safe_bucket" \
            "$keep_count"
        return 0
    fi

    local existing_paths=()
    local rel_path

    for rel_path in "${paths[@]}"; do
        if [[ -L "$base_dir/$rel_path" || -e "$base_dir/$rel_path" ]]; then
            existing_paths+=("$rel_path")
        fi
    done

    if [[ ${#existing_paths[@]} -eq 0 ]]; then
        echo "本地缓存源路径均不存在，跳过写入 [${safe_bucket}]：${key}"
        return 0
    fi

    local tmp_key
    local tmp_archive
    tmp_key="$(mktemp "$bucket_dir/.tmp.${key_hash}.XXXXXX")"
    tmp_archive="$(mktemp "$bucket_dir/.tmp.${key_hash}.XXXXXX")"
    active_tmp_files=("$tmp_key" "$tmp_archive")

    local start_ts
    start_ts="$(date +%s)"

    printf '%s\n' "$key" > "$tmp_key"

    if [[ "$use_zstd" == true ]]; then
        run_interruptible tar -C "$base_dir" -cf - "${existing_paths[@]}" -- zstd -1 -T0 -f -q -o "$tmp_archive"
    else
        run_interruptible tar -C "$base_dir" -cf "$tmp_archive" "${existing_paths[@]}"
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
    __locked_restore)
        cmd_restore --locked "$@"
        ;;
    __locked_save)
        cmd_save --locked "$@"
        ;;
    *)
        fail "不支持的子命令 “${subcommand}”，请使用 restore 或 save"
        ;;
esac
