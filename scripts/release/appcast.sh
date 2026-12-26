#!/bin/bash

# 把打包好的 build/Spooky.app 压缩成更新包，生成签名的更新清单，都输出到 build/updates/
# 通道取自 App 的版本号；清单里嵌入这一版每种语言的更新说明，并从上一份清单带上比这一版更稳定的各通道里最新的条目
# 用法：scripts/release/appcast.sh [<上一份更新清单>]
#
# 私钥在 CI 里经环境变量 SPARKLE_PRIVATE_KEY 传入，再经标准输入交给 Sparkle 的工具，不写进参数或文件；
# 本机没有这个变量时，从钥匙串里 com.rakuyo.spooky 账户的项目读取

set -euo pipefail

# 从脚本位置定位仓库根目录，相对路径都以它为基准。
project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$project_root"

readonly app_directory="build/Spooky.app"
readonly updates_directory="build/updates"
readonly sparkle_tools=".build/artifacts/sparkle/Sparkle/bin"
readonly releases_url="https://github.com/rakuyoMo/Spooky/releases"

if [[ $# -gt 1 ]]; then
    echo "错误：用法：scripts/release/appcast.sh [<上一份更新清单>]" >&2
    exit 1
fi

readonly previous_feed="${1:-}"

version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app_directory/Contents/Info.plist")"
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

# 每份清单只包含这一次的安装包，先移除上次生成的产物
rm -rf "$updates_directory"
mkdir -p "$updates_directory"

# 不带扩展属性，避免解压后出现破坏 App 签名的 ._* 文件
archive_path="$updates_directory/Spooky-$version.zip"
ditto -c -k --norsrc --keepParent "$app_directory" "$archive_path"

# 在保留符号链接、UNIX 权限与时间戳的前提下，使用多线程并行执行无损 Deflate 9 级重压缩。
recompressed_dir="$(mktemp -d)"
trap 'rm -rf "$recompressed_dir"' EXIT
recompressed_path="$recompressed_dir/Spooky-$version.zip"

if command -v mise >/dev/null 2>&1; then
    python_cmd=(mise exec -- python3)
else
    python_cmd=(python3)
fi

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
trap - EXIT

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
    "$updates_directory"

# 嵌入每种语言的更新说明，带上更稳定的通道里最新的条目
swift scripts/release/compose-appcast.swift \
    "$updates_directory/appcast.xml" \
    "docs/release-notes/$version" \
    ${previous_feed:+"$previous_feed"}

# 改写让 generate_appcast 签下的清单签名失效：sign_update 先去掉旧的签名块再重签，取私钥的方式与上面相同
printf '%s' "${SPARKLE_PRIVATE_KEY:-}" | "$sparkle_tools/sign_update" \
    "$signing_option" \
    "$updates_directory/appcast.xml"
