#!/bin/bash

# 把打包好的 Spooky.app 压缩成对应架构的更新包，生成签名的更新清单，输出到目标目录
# 通道取自 App 的版本号；清单里嵌入这一版每种语言的更新说明，并从上一份清单带上比这一版更稳定的各通道里最新的条目
# 用法：scripts/release/appcast.sh [--arch <arm64|x86_64|native>] [--app <App 路径>] [--output-dir <输出目录>] [<上一份更新清单>]
#
# 私钥在 CI 里经环境变量 SPARKLE_PRIVATE_KEY 传入，再经标准输入交给 Sparkle 的工具，不写进参数或文件；
# 本机没有这个变量时，从钥匙串里 com.rakuyo.spooky 账户的项目读取

set -euo pipefail

# 从脚本位置定位仓库根目录，相对路径都以它为基准。
project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$project_root"

arch="native"
app_directory="build/Spooky.app"
updates_directory="build/updates"
previous_feed=""
readonly sparkle_tools="${SPOOKY_SPARKLE_TOOLS:-.build/artifacts/sparkle/Sparkle/bin}"
readonly releases_url="https://github.com/rakuyoMo/Spooky/releases"

usage_message="错误：用法：scripts/release/appcast.sh [--arch <arm64|x86_64|native>]"
usage_message+=" [--app <App 路径>] [--output-dir <输出目录>] [<上一份更新清单>]"
readonly usage_message

# 解析目标架构、App 路径、输出目录与可选的上一份更新清单。
while [[ $# -gt 0 ]]; do
    case "$1" in
        --arch)
            if [[ $# -lt 2 || -z "$2" ]]; then
                echo "错误：--arch 需要指定 arm64、x86_64 或 native" >&2
                exit 1
            fi

            arch="$2"
            shift 2
            ;;
        --app)
            if [[ $# -lt 2 || -z "$2" ]]; then
                echo "错误：--app 需要指定 App 路径" >&2
                exit 1
            fi

            app_directory="$2"
            shift 2
            ;;
        --output-dir)
            if [[ $# -lt 2 || -z "$2" ]]; then
                echo "错误：--output-dir 需要指定输出目录" >&2
                exit 1
            fi

            updates_directory="$2"
            shift 2
            ;;
        --)
            shift

            if [[ $# -gt 1 ]]; then
                echo "$usage_message" >&2
                exit 1
            fi

            if [[ $# -eq 1 ]]; then
                if [[ -n "$previous_feed" ]]; then
                    echo "$usage_message" >&2
                    exit 1
                fi

                previous_feed="$1"
            fi

            break
            ;;
        -*)
            echo "错误：未知参数 $1" >&2
            exit 1
            ;;
        *)
            if [[ -n "$previous_feed" ]]; then
                echo "$usage_message" >&2
                exit 1
            fi

            previous_feed="$1"
            shift
            ;;
    esac
done

case "$arch" in
    arm64 | x86_64)
        ;;
    native)
        arch="$(uname -m)"
        ;;
    *)
        echo "错误：不支持的 --arch 值 “${arch}”，请使用 arm64、x86_64 或 native" >&2
        exit 1
        ;;
esac

case "$arch" in
    arm64)
        feed_filename="appcast.xml"
        ;;
    x86_64)
        feed_filename="appcast-x86_64.xml"
        ;;
    *)
        echo "错误：不支持的架构 “${arch}”" >&2
        exit 1
        ;;
esac

readonly arch
readonly app_directory
readonly updates_directory
readonly previous_feed
readonly feed_filename

if command -v mise >/dev/null 2>&1; then
    python_cmd=(mise exec -- python3)
else
    python_cmd=(python3)
fi

# 入口硬门禁：开始归档前先校验待归档 App 的实际架构、SUFeedURL、版本号、
# 输出目录物理边界，以及可选历史清单的目标架构。
app_binary="$app_directory/Contents/MacOS/Spooky"

if [[ ! -f "$app_binary" ]]; then
    echo "错误：未找到 App 可执行文件 “${app_binary}”" >&2
    exit 1
fi

actual_archs="$(lipo -archs "$app_binary" 2>/dev/null || true)"

if [[ "$actual_archs" != "$arch" ]]; then
    echo "错误：App 可执行文件架构为 “${actual_archs:-<未知>}”，与目标架构 “${arch}” 不一致" >&2
    exit 1
fi

app_info_plist="$app_directory/Contents/Info.plist"

if [[ ! -f "$app_info_plist" ]]; then
    echo "错误：未找到 App 清单 “${app_info_plist}”" >&2
    exit 1
fi

feed_url="$(/usr/libexec/PlistBuddy -c 'Print :SUFeedURL' "$app_info_plist" 2>/dev/null || true)"

if [[ "$feed_url" != *"/$feed_filename" ]]; then
    echo "错误：App 的 SUFeedURL 须以 /${feed_filename} 结尾，实际为 “${feed_url:-<空>}”" >&2
    exit 1
fi

if [[ -n "$previous_feed" && ! -f "$previous_feed" ]]; then
    echo "错误：未找到上一份更新清单 “${previous_feed}”" >&2
    exit 1
fi

version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app_info_plist")"
readonly version

# 稳定版的条目不带通道，所有用户都能收到；公测版（X.Y.Z-beta.N）与内测版（X.Y.Z-alpha.N）的条目标上各自的通道
case "$version" in
    *-beta.*) channel_option="--channel=beta" ;;
    *-alpha.*) channel_option="--channel=development" ;;

    *-*)
        echo "错误：版本号的标记须为 beta 或 alpha，实际为 “${version}”" >&2
        exit 1
        ;;

    *) channel_option="" ;;
esac

archive_name="Spooky-$version-$arch.zip"
readonly archive_name

# 逐段校验未折叠输出路径，核对与 App 目录及输出产物的物理边界，返回规范化物理输出目录。
resolved_updates_directory="$("${python_cmd[@]}" - \
    "$app_directory" \
    "$updates_directory" \
    "$archive_name" \
    "$feed_filename" \
    "$previous_feed" <<'PY'
import os
import sys

app_dir, out_dir, archive_name, feed_name, previous_feed = sys.argv[1:6]


def fail(message: str) -> None:
    print(f"错误：{message}", file=sys.stderr)
    sys.exit(1)


def resolve_output_dir(raw_path: str) -> str:
    if not raw_path:
        fail("输出目录不能为空")

    current = "/" if os.path.isabs(raw_path) else os.path.realpath(os.getcwd())
    missing_started = False

    for part in raw_path.split("/"):
        if not part or part == ".":
            continue

        if part == "..":
            if missing_started or not os.path.isdir(current):
                fail(
                    f"输出目录 “{raw_path}” 无效：不得跨越非目录或不存在的目录 “{current}” 使用 “..”"
                )

            current = os.path.dirname(os.path.realpath(current))
            continue

        if missing_started:
            current = os.path.join(current, part)
            continue

        candidate = os.path.join(current, part)

        if os.path.lexists(candidate):
            if not os.path.isdir(candidate):
                fail(f"输出目录 “{raw_path}” 无效：路径 “{candidate}” 已存在且不是目录")

            current = candidate
        else:
            current = os.path.join(os.path.realpath(current), part)
            missing_started = True

    return current if missing_started else os.path.realpath(current)


real_out = resolve_output_dir(out_dir)
real_app = os.path.realpath(app_dir)


def is_same_or_inside_app(resolved_out: str, resolved_app: str) -> bool:
    if os.path.commonpath([resolved_app, resolved_out]) == resolved_app:
        return True

    # 在大小写不敏感卷上 os.path.realpath 可能保留路径的大小写别名；
    # 从输出路径向上遍历全部已存在祖先，按底层 (st_dev, st_ino) 核对文件系统身份。
    probe = resolved_out

    while True:
        if os.path.exists(probe) and os.path.samefile(probe, resolved_app):
            return True

        parent = os.path.dirname(probe)

        if parent == probe:
            return False

        probe = parent


if is_same_or_inside_app(real_out, real_app):
    fail(f"输出目录 “{out_dir}” 不得与 App 目录 “{app_dir}” 相同或位于其内部")

for target_name in (archive_name, feed_name):
    target_path = os.path.join(real_out, target_name)

    if os.path.isdir(target_path):
        fail(f"输出目标 “{target_path}” 已存在且为目录")

if previous_feed:
    real_previous = os.path.realpath(previous_feed)
    archive_target = os.path.join(real_out, archive_name)
    real_archive_target = os.path.realpath(archive_target)

    # 大小写不敏感卷上内核查找 archive_target 会直接命中大小写别名对应的同一 inode。
    same_archive_file = (
        os.path.lexists(archive_target)
        and os.path.exists(archive_target)
        and os.path.samefile(previous_feed, archive_target)
    )

    if real_previous == real_archive_target or same_archive_file:
        fail(f"上一份更新清单 “{previous_feed}” 与目标压缩包路径重叠")

print(real_out)
PY
)"
readonly resolved_updates_directory

# 在归档前复用单一权威校验器预检上一份更新清单的 XML 结构与目标架构。
if [[ -n "$previous_feed" ]]; then
    swift scripts/release/compose-appcast.swift \
        --validate-previous-feed \
        "$arch" \
        "$previous_feed"
fi

# 全程在独立暂存目录中执行归档、重压缩、生成清单、合成与签名，确保每次清单仅包含当前安装包，
# 且任一步失败或收到中断信号都不会改动目标输出目录中的已有文件或残留临时文件。
staging_dir="$(mktemp -d)"
tmp_archive_out=""
tmp_feed_out=""
final_archive_path=""
backup_archive_out=""
had_prior_archive=0
commit_started=0
commit_completed=0

cleanup() {
    # 依据同卷临时文件是否已被 rename(2) 移走，精确判定双文件事务在失败或信号中断时的真实落盘进度。
    if [[ "${commit_completed:-0}" -ne 1 && "${commit_started:-0}" -eq 1 ]]; then
        local feed_moved=0
        local archive_moved=0

        if [[ -n "${tmp_feed_out:-}" && ! -e "$tmp_feed_out" && ! -L "$tmp_feed_out" ]]; then
            feed_moved=1
        fi

        if [[ -n "${tmp_archive_out:-}" && ! -e "$tmp_archive_out" && ! -L "$tmp_archive_out" ]]; then
            archive_moved=1
        fi

        if [[ "$feed_moved" -eq 1 ]]; then
            commit_completed=1
        elif [[ "$archive_moved" -eq 1 && -n "${final_archive_path:-}" ]]; then
            if [[ "${had_prior_archive:-0}" -eq 1 \
                && -n "${backup_archive_out:-}" \
                && ( -e "$backup_archive_out" || -L "$backup_archive_out" ) ]]; then
                mv -f "$backup_archive_out" "$final_archive_path" || true
                backup_archive_out=""
            else
                rm -f "$final_archive_path" || true
            fi
        fi
    fi

    if [[ -n "${staging_dir:-}" ]]; then
        rm -rf "$staging_dir" || true
    fi

    if [[ -n "${tmp_archive_out:-}" ]]; then
        rm -f "$tmp_archive_out" || true
    fi

    if [[ -n "${tmp_feed_out:-}" ]]; then
        rm -f "$tmp_feed_out" || true
    fi

    if [[ -n "${backup_archive_out:-}" ]]; then
        rm -f "$backup_archive_out" || true
    fi
}

on_signal() {
    local signal_code="$1"
    trap - EXIT
    trap '' INT TERM
    cleanup
    exit "$((128 + signal_code))"
}

trap cleanup EXIT
trap 'on_signal 2' INT
trap 'on_signal 15' TERM

staging_updates_dir="$staging_dir/updates"
recompressed_dir="$staging_dir/recompressed"
mkdir -p "$staging_updates_dir" "$recompressed_dir"

# 不带扩展属性，避免解压后出现破坏 App 签名的 ._* 文件
archive_path="$staging_updates_dir/$archive_name"
ditto -c -k --norsrc --keepParent "$app_directory" "$archive_path"

# 在保留符号链接、UNIX 权限与时间戳的前提下，使用多线程并行执行无损 Deflate 9 级重压缩。
recompressed_path="$recompressed_dir/$archive_name"

"${python_cmd[@]}" - "$archive_path" "$recompressed_path" <<'PY'
from concurrent.futures import ThreadPoolExecutor
import copy
import os
import stat
import struct
import sys
import zipfile
import zlib

src_path, dst_path = sys.argv[1], sys.argv[2]

LOCAL_HEADER_STRUCT = struct.Struct("<4sHHHHHIIIHH")
CENTRAL_DIR_STRUCT = struct.Struct("<4sBBHHHHHIIIHHHHHII")
EOCD_STRUCT = struct.Struct("<4sHHHHIIH")
ZIP32_LIMIT = 0x7FFFFFFF


def strip_zip64_extra(extra: bytes) -> bytes:
    """移除 Zip64 扩展块，避免写入重压缩条目时携带旧尺寸。"""
    out = bytearray()
    pos = 0

    while pos + 4 <= len(extra):
        header_id = int.from_bytes(extra[pos : pos + 2], "little")
        header_size = int.from_bytes(extra[pos + 2 : pos + 4], "little")

        if pos + 4 + header_size > len(extra):
            break

        if header_id != 0x0001:
            out.extend(extra[pos : pos + 4 + header_size])

        pos += 4 + header_size

    return bytes(out)


def encode_filename(info: zipfile.ZipInfo) -> tuple[bytes, int]:
    """按原标志保留 UTF-8（bit 11）或 CP437 文件名编码。"""
    flag_bits = info.flag_bits & ~0x08

    if flag_bits & 0x0800:
        return info.filename.encode("utf-8"), flag_bits

    try:
        return info.filename.encode("cp437"), flag_bits
    except UnicodeEncodeError:
        return info.filename.encode("utf-8"), flag_bits | 0x0800


def prepare_entry(item: tuple[zipfile.ZipInfo, bytes]) -> dict:
    """在工作线程中计算单个条目的 CRC32 与无损 Deflate-9 压缩负载。"""
    info, data = item
    crc = zlib.crc32(data) & 0xFFFFFFFF
    mode = (info.external_attr >> 16) & 0o170000
    is_special = info.is_dir() or mode == stat.S_IFLNK

    if is_special:
        compress_type = zipfile.ZIP_STORED
        payload = data
    else:
        compressor = zlib.compressobj(9, zlib.DEFLATED, -15)
        compressed = compressor.compress(data) + compressor.flush()

        if len(compressed) < len(data):
            compress_type = zipfile.ZIP_DEFLATED
            payload = compressed
        else:
            compress_type = zipfile.ZIP_STORED
            payload = data

    filename_bytes, flag_bits = encode_filename(info)
    year, month, day, hour, minute, second = info.date_time
    dos_time = (hour << 11) | (minute << 5) | (second // 2)
    dos_date = ((max(year, 1980) - 1980) << 9) | (month << 5) | day

    return {
        "info": info,
        "data": data,
        "payload": payload,
        "crc": crc,
        "compress_type": compress_type,
        "flag_bits": flag_bits,
        "dos_time": dos_time,
        "dos_date": dos_date,
        "filename_bytes": filename_bytes,
        "extra": strip_zip64_extra(info.extra),
        "comment": info.comment,
    }


def write_standard_zip(path: str, entries: list[dict]) -> None:
    """按标准 32 位 ZIP 格式顺序写出 Local File Header、Central Directory 与 EOCD。"""
    cd_records: list[bytes] = []
    offset = 0

    with open(path, "wb") as fout:
        for entry in entries:
            info = entry["info"]
            filename_bytes = entry["filename_bytes"]
            extra = entry["extra"]
            comment = entry["comment"]
            payload = entry["payload"]
            uncompressed_size = len(entry["data"])

            local_header = LOCAL_HEADER_STRUCT.pack(
                b"PK\x03\x04",
                info.extract_version,
                entry["flag_bits"],
                entry["compress_type"],
                entry["dos_time"],
                entry["dos_date"],
                entry["crc"],
                len(payload),
                uncompressed_size,
                len(filename_bytes),
                len(extra),
            )

            fout.write(local_header)
            fout.write(filename_bytes)
            fout.write(extra)
            fout.write(payload)

            cd_record = CENTRAL_DIR_STRUCT.pack(
                b"PK\x01\x02",
                info.create_version,
                info.create_system,
                info.extract_version,
                entry["flag_bits"],
                entry["compress_type"],
                entry["dos_time"],
                entry["dos_date"],
                entry["crc"],
                len(payload),
                uncompressed_size,
                len(filename_bytes),
                len(extra),
                len(comment),
                0,
                info.internal_attr,
                info.external_attr,
                offset,
            )
            cd_records.append(cd_record + filename_bytes + extra + comment)

            offset += len(local_header) + len(filename_bytes) + len(extra) + len(payload)

        cd_offset = offset
        cd_bytes = b"".join(cd_records)
        fout.write(cd_bytes)

        eocd = EOCD_STRUCT.pack(
            b"PK\x05\x06",
            0,
            0,
            len(entries),
            len(entries),
            len(cd_bytes),
            cd_offset,
            0,
        )
        fout.write(eocd)


with zipfile.ZipFile(src_path, "r") as zin:
    infolist = zin.infolist()
    raw_items = [(info, zin.read(info.filename)) for info in infolist]

original_names = [info.filename for info in infolist]
max_workers = max(1, os.cpu_count() or 1)

with ThreadPoolExecutor(max_workers=max_workers) as pool:
    prepared = list(pool.map(prepare_entry, raw_items))

estimated_total = sum(
    LOCAL_HEADER_STRUCT.size
    + CENTRAL_DIR_STRUCT.size
    + 2 * len(entry["filename_bytes"])
    + 2 * len(entry["extra"])
    + len(entry["comment"])
    + len(entry["payload"])
    for entry in prepared
) + EOCD_STRUCT.size

can_write_zip32 = (
    len(prepared) < 0xFFFF
    and estimated_total < ZIP32_LIMIT
    and all(
        len(entry["data"]) < ZIP32_LIMIT and len(entry["payload"]) < ZIP32_LIMIT
        for entry in prepared
    )
)

if can_write_zip32:
    write_standard_zip(dst_path, prepared)
else:
    with zipfile.ZipFile(
        dst_path,
        "w",
        compression=zipfile.ZIP_DEFLATED,
        compresslevel=9,
    ) as zout:
        for entry in prepared:
            new_info = copy.copy(entry["info"])
            new_info.flag_bits = entry["flag_bits"]
            new_info.extra = entry["extra"]
            new_info.compress_type = entry["compress_type"]
            zout.writestr(
                new_info,
                entry["data"],
                compress_type=entry["compress_type"],
                compresslevel=9 if entry["compress_type"] == zipfile.ZIP_DEFLATED else None,
            )

with zipfile.ZipFile(dst_path, "r") as zcheck:
    if zcheck.namelist() != original_names:
        raise RuntimeError("重压缩 ZIP 条目列表与原包不一致")

    bad_entry = zcheck.testzip()

    if bad_entry is not None:
        raise RuntimeError(f"重压缩 ZIP CRC 校验失败：{bad_entry}")

if os.path.getsize(dst_path) < os.path.getsize(src_path):
    os.replace(dst_path, src_path)
PY

rm -rf "$recompressed_dir"

# CI 经标准输入传入私钥，本机读钥匙串
signing_option="--account=com.rakuyo.spooky"

if [[ -n "${SPARKLE_PRIVATE_KEY:-}" ]]; then
    signing_option="--ed-key-file=-"
fi

# 下载地址与 “版本历史记录” 都指向 GitHub Release；不生成增量更新
printf '%s' "${SPARKLE_PRIVATE_KEY:-}" | "$sparkle_tools/generate_appcast" \
    "$signing_option" \
    ${channel_option:+"$channel_option"} \
    --download-url-prefix "$releases_url/download/v$version/" \
    --full-release-notes-url "$releases_url" \
    --link "$releases_url" \
    --maximum-deltas 0 \
    "$staging_updates_dir"

# generate_appcast 按归档内 Info.plist 的 SUFeedURL 末尾文件名直接写出对应轨道清单。
staging_feed_path="$staging_updates_dir/$feed_filename"

if [[ ! -s "$staging_feed_path" ]]; then
    echo "错误：generate_appcast 未生成预期的更新清单 “${feed_filename}”" >&2
    exit 1
fi

# 嵌入每种语言的更新说明，带上更稳定的通道里最新的条目
swift scripts/release/compose-appcast.swift \
    "$staging_feed_path" \
    "docs/release-notes/$version" \
    ${previous_feed:+"$previous_feed"}

# 改写让 generate_appcast 签下的清单签名失效：sign_update 先去掉旧的签名块再重签，取私钥的方式与上面相同
printf '%s' "${SPARKLE_PRIVATE_KEY:-}" | "$sparkle_tools/sign_update" \
    "$signing_option" \
    "$staging_feed_path"

# 全部步骤成功后在目标目录同卷创建临时文件并原子替换，避免跨卷非原子拷贝或中途失败污染原有文件。
mkdir -p "$resolved_updates_directory"
target_dir_prefix="${resolved_updates_directory%/}"
final_archive_path="${target_dir_prefix}/${archive_name}"
final_feed_path="${target_dir_prefix}/${feed_filename}"

tmp_archive_out="$(mktemp "${target_dir_prefix}/.${archive_name}.tmp.XXXXXX")"
tmp_feed_out="$(mktemp "${target_dir_prefix}/.${feed_filename}.tmp.XXXXXX")"

cp "$archive_path" "$tmp_archive_out"
chmod 0644 "$tmp_archive_out"

cp "$staging_feed_path" "$tmp_feed_out"
chmod 0644 "$tmp_feed_out"

# 若目标压缩包已存在，先在同目录建立零拷贝备份（符号链接按原样拷贝），用于第 2 次替换失败或中断时回滚。
if [[ -e "$final_archive_path" || -L "$final_archive_path" ]]; then
    if [[ -d "$final_archive_path" && ! -L "$final_archive_path" ]]; then
        echo "错误：输出目标 “${final_archive_path}” 已存在且为目录" >&2
        exit 1
    fi

    had_prior_archive=1
    backup_archive_out="$(mktemp "${target_dir_prefix}/.${archive_name}.bak.XXXXXX")"
    rm -f "$backup_archive_out"

    if [[ -L "$final_archive_path" ]]; then
        cp -pP "$final_archive_path" "$backup_archive_out"
    elif ! ln "$final_archive_path" "$backup_archive_out" 2>/dev/null; then
        cp -pP "$final_archive_path" "$backup_archive_out"
    fi
fi

# 通过底层 rename(2) 顺序替换压缩包与清单：目标在运行中途变为目录时严格报 EISDIR，不将临时文件移入目录内部。
commit_started=1

"${python_cmd[@]}" - \
    "$tmp_archive_out" \
    "$final_archive_path" \
    "$tmp_feed_out" \
    "$final_feed_path" <<'PY'
import os
import sys

tmp_archive, final_archive, tmp_feed, final_feed = sys.argv[1:5]

try:
    os.replace(tmp_archive, final_archive)
except OSError as exc:
    print(
        f"错误：无法替换目标压缩包 “{final_archive}”：{exc.strerror or exc}",
        file=sys.stderr,
    )
    sys.exit(1)

try:
    os.replace(tmp_feed, final_feed)
except OSError as exc:
    print(
        f"错误：无法替换目标更新清单 “{final_feed}”：{exc.strerror or exc}",
        file=sys.stderr,
    )
    sys.exit(1)
PY

commit_completed=1
tmp_archive_out=""
tmp_feed_out=""

if [[ -n "$backup_archive_out" ]]; then
    rm -f "$backup_archive_out"
    backup_archive_out=""
fi
