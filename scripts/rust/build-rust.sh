#!/bin/bash

set -euo pipefail

# 从脚本位置定位仓库根目录，Cargo 命令与相对路径都以它为基准。
project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$project_root"

profile="debug"
arch="native"

# 解析构建配置与目标架构参数。
while [[ $# -gt 0 ]]; do
    case "$1" in
        --profile)
            if [[ $# -lt 2 ]]; then
                echo "错误：--profile 需要指定 debug 或 release" >&2
                exit 1
            fi

            profile="$2"
            shift 2
            ;;
        --arch)
            if [[ $# -lt 2 ]]; then
                echo "错误：--arch 需要指定 arm64 或 native" >&2
                exit 1
            fi

            arch="$2"
            shift 2
            ;;
        *)
            echo "错误：未知参数 $1" >&2
            exit 1
            ;;
    esac
done

case "$profile" in
    debug | release)
        ;;
    *)
        echo "错误：不支持的 --profile 值 “$profile”，请使用 debug 或 release" >&2
        exit 1
        ;;
esac

case "$arch" in
    arm64)
        host_arch="arm64"
        ;;
    native)
        host_arch="$(uname -m)"
        ;;
    *)
        echo "错误：不支持的 --arch 值 “$arch”，请使用 arm64 或 native" >&2
        exit 1
        ;;
esac

native_arch="$(uname -m)"

case "$host_arch" in
    arm64)
        rust_target="aarch64-apple-darwin"
        slice="macos-arm64"
        plist_arch="arm64"
        ;;
    x86_64)
        rust_target="x86_64-apple-darwin"
        slice="macos-x86_64"
        plist_arch="x86_64"
        ;;
    *)
        echo "错误：不支持的架构 “$host_arch”" >&2
        exit 1
        ;;
esac

tmp_dir=""

# 退出时自动清理临时目录，避免残留中间生成文件。
cleanup() {
    if [[ -n "$tmp_dir" ]]; then
        rm -rf "$tmp_dir"
    fi
}
trap cleanup EXIT

# 仅在目标文件不存在或内容有变化时覆盖写入，避免无谓刷新 mtime 触发 SwiftPM 重编。
copy_if_changed() {
    local src="$1"
    local dst="$2"

    mkdir -p "$(dirname "$dst")"

    if [[ -f "$dst" ]] && cmp -s "$src" "$dst"; then
        return 0
    fi

    cp "$src" "$dst"
}

# 核对 16 个分片绑定文件是否齐全，且已清理旧版单文件绑定。
has_all_binding_shards() {
    if [[ -f "$bindings_dir/SpookyCoreFFI.swift" ]]; then
        return 1
    fi

    local shard_index
    local shard_name

    for ((shard_index = 0; shard_index < 16; shard_index++)); do
        printf -v shard_name 'SpookyCoreFFI_%02d.swift' "$shard_index"

        if [[ ! -f "$bindings_dir/$shard_name" ]]; then
            return 1
        fi
    done

    return 0
}

callback_dst="$project_root/Generated/SpookyCallback/spooky-callback"
bindings_dir="$project_root/Generated/SpookyCoreBindings"
xcframework_dir="$project_root/Generated/SpookyCoreFFI.xcframework"
slice_dir="$xcframework_dir/$slice"

# 检查是否已存在残留的旧架构 slice 目录。
has_stale_slice=false

if [[ -d "$xcframework_dir" ]]; then
    for entry in "$xcframework_dir"/*; do
        [[ -d "$entry" ]] || continue

        if [[ "$(basename "$entry")" != "$slice" ]]; then
            has_stale_slice=true
            break
        fi
    done
fi

xcframework_lib="$slice_dir/libspooky_ffi.a"
header_file="$slice_dir/Headers/spooky_ffiFFI.h"
modulemap_file="$slice_dir/Headers/module.modulemap"
info_plist="$xcframework_dir/Info.plist"
profile_file="$project_root/Generated/.profile"
expected_profile="$profile-$slice"

# CI 精确命中缓存时核对构建配置标记后直接复用预编译产物，跳过 Cargo 构建与 uniffi-bindgen。
if [[ "${SPOOKY_RUST_PREBUILT:-0}" == "1" ]] \
    && [[ "$has_stale_slice" == false ]] \
    && [[ -x "$callback_dst" ]] \
    && [[ -f "$info_plist" ]] \
    && [[ -f "$xcframework_lib" ]] \
    && [[ -f "$header_file" ]] \
    && [[ -f "$modulemap_file" ]] \
    && has_all_binding_shards \
    && [[ -f "$profile_file" ]] \
    && [[ "$(cat "$profile_file")" == "$expected_profile" ]]; then
    exit 0
fi

# 本机默认架构不传 --target，与 cargo test / clippy / uniffi-bindgen 共用 target/<profile> 目录。
if [[ "$host_arch" == "$native_arch" ]]; then
    cargo_args=(build -p spooky-ffi -p spooky-callback)
    target_profile_dir="${CARGO_TARGET_DIR:-$project_root/target}/$profile"
else
    cargo_args=(build -p spooky-ffi -p spooky-callback --target "$rust_target")
    target_profile_dir="${CARGO_TARGET_DIR:-$project_root/target}/$rust_target/$profile"
fi

if [[ "$profile" == "release" ]]; then
    cargo_args+=(--release)
fi

# 1. 编译静态库与原生回调二进制。
cargo "${cargo_args[@]}"

lib_path="$target_profile_dir/libspooky_ffi.a"
lib_stamp="$target_profile_dir/libspooky_ffi.a.stamp"
callback_src="$target_profile_dir/spooky-callback"

copy_if_changed "$callback_src" "$callback_dst"
chmod 755 "$callback_dst"

# 汇总影响绑定生成、分片与静态库后处理的全部输入摘要，避免本地修改脚本或工具后误跳过重建。
expected_bindgen_hash="$(shasum -a 256 Cargo.lock crates/uniffi-bindgen/Cargo.toml crates/uniffi-bindgen/src/main.rs | shasum -a 256 | awk '{print $1}')"
pipeline_hash="$(
    {
        printf 'profile=%s\nslice=%s\ndev_debug=%s\nbindgen=%s\n' \
            "$profile" \
            "$slice" \
            "${CARGO_PROFILE_DEV_DEBUG:-}" \
            "$expected_bindgen_hash"
        shasum -a 256 \
            scripts/rust/build-rust.sh \
            scripts/bundle/run-slim-bundle.sh \
            scripts/bundle/slim-bundle.swift
    } | shasum -a 256 | awk '{print $1}'
)"

# 判定 XCFramework 中的静态库与绑定生成链路是否已与当前构建输出同步，通过摘要标记跳过重复后处理与绑定生成。
is_lib_current=false
raw_lib_hash="$(shasum -a 256 "$lib_path" | awk '{print $1}')"

if [[ -f "$lib_stamp" && -f "$xcframework_lib" ]]; then
    read -r stamped_raw_hash stamped_slimmed_hash stamped_pipeline_hash < "$lib_stamp" || true
    current_xc_hash="$(shasum -a 256 "$xcframework_lib" | awk '{print $1}')"

    if [[ "$stamped_raw_hash" == "$raw_lib_hash" \
        && "$stamped_slimmed_hash" == "$current_xc_hash" \
        && "$stamped_pipeline_hash" == "$pipeline_hash" ]]; then
        is_lib_current=true
    fi
fi

# 若全部产物齐全、无旧架构残留、静态库与绑定生成链路输入均未变化，更新配置标记后直接跳过耗时的 uniffi-bindgen。
if [[ "$has_stale_slice" == false ]] \
    && [[ -f "$info_plist" ]] \
    && [[ -f "$xcframework_lib" ]] \
    && [[ -f "$header_file" ]] \
    && [[ -f "$modulemap_file" ]] \
    && has_all_binding_shards \
    && [[ "$is_lib_current" == true ]]; then
    printf '%s' "$expected_profile" > "$profile_file"
    exit 0
fi

tmp_dir="$(mktemp -d)"

# 2. 基于锁文件与工具源码摘要缓存 uniffi-bindgen，命中时直接读取静态库符号表生成 Swift 绑定、C 头文件与 modulemap。
tools_dir="${CARGO_TARGET_DIR:-$project_root/target}/tools"
bindgen_bin="$tools_dir/uniffi-bindgen"
bindgen_stamp="$tools_dir/uniffi-bindgen.stamp"

if [[ ! -x "$bindgen_bin" || ! -f "$bindgen_stamp" || "$(cat "$bindgen_stamp")" != "$expected_bindgen_hash" ]]; then
    cargo build --quiet -p uniffi-bindgen
    mkdir -p "$tools_dir"
    cp "${CARGO_TARGET_DIR:-$project_root/target}/debug/uniffi-bindgen" "$bindgen_bin.tmp.$$"
    chmod 755 "$bindgen_bin.tmp.$$"
    mv -f "$bindgen_bin.tmp.$$" "$bindgen_bin"
    printf '%s' "$expected_bindgen_hash" > "$bindgen_stamp"
fi

"$bindgen_bin" generate \
    --library "$lib_path" \
    --language swift \
    --out-dir "$tmp_dir"

# 将绑定收敛为模块内共享可见性并切分为 16 个分片，支撑 SwiftPM 多核并行编译。
"$project_root/scripts/bundle/run-slim-bundle.sh" finalize-bindings "$tmp_dir/spooky_ffi.swift" "$tmp_dir/shards"

# 3. 构造标准 XCFramework 清单文件并按内容变更条件落盘。
cat > "$tmp_dir/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>AvailableLibraries</key>
	<array>
		<dict>
			<key>HeadersPath</key>
			<string>Headers</string>
			<key>LibraryIdentifier</key>
			<string>$slice</string>
			<key>LibraryPath</key>
			<string>libspooky_ffi.a</string>
			<key>SupportedArchitectures</key>
			<array>
				<string>$plist_arch</string>
			</array>
			<key>SupportedPlatform</key>
			<string>macos</string>
		</dict>
	</array>
	<key>CFBundlePackageType</key>
	<string>XFWK</string>
	<key>XCFrameworkFormatVersion</key>
	<string>1.0</string>
</dict>
</plist>
EOF

# 先由 uniffi-bindgen 读取原始符号生成绑定，再按配置裁剪静态库：
# release 清除 FFI 符号的 N_NO_DEAD_STRIP 以配合链接器剔除未调用模块；
# debug 在禁用 Rust 调试信息（CI）时直接复用原始归档，本机默认剥离调试节以减小静态库缓存体积。
if [[ "$profile" == "release" ]]; then
    staged_lib="$tmp_dir/libspooky_ffi.a"
    cp "$lib_path" "$staged_lib"
    "$project_root/scripts/bundle/run-slim-bundle.sh" allow-dead-strip "$staged_lib"
elif [[ "${CARGO_PROFILE_DEV_DEBUG:-}" == "false" || "${CARGO_PROFILE_DEV_DEBUG:-}" == "0" ]]; then
    staged_lib="$lib_path"
else
    staged_lib="$tmp_dir/libspooky_ffi.a"
    cp "$lib_path" "$staged_lib"
    xcrun strip -S "$staged_lib"
fi

# 同步 16 个分片绑定文件，并清理未出现在本次分片列表中的残留 .swift 文件。
mkdir -p "$bindings_dir"

for shard_file in "$tmp_dir/shards"/SpookyCoreFFI_*.swift; do
    copy_if_changed "$shard_file" "$bindings_dir/$(basename "$shard_file")"
done

for existing_file in "$bindings_dir"/*.swift; do
    [[ -f "$existing_file" ]] || continue

    if [[ ! -f "$tmp_dir/shards/$(basename "$existing_file")" ]]; then
        rm -f "$existing_file"
    fi
done

copy_if_changed "$staged_lib" "$xcframework_lib"
copy_if_changed "$tmp_dir/spooky_ffiFFI.h" "$header_file"
copy_if_changed "$tmp_dir/spooky_ffiFFI.modulemap" "$modulemap_file"
copy_if_changed "$tmp_dir/Info.plist" "$info_plist"

# 4. 切换架构后清理旧的无关 slice 目录。
for entry in "$xcframework_dir"/*; do
    [[ -d "$entry" ]] || continue

    if [[ "$(basename "$entry")" != "$slice" ]]; then
        rm -rf "$entry"
    fi
done

# 5. 记录当前产物对应的摘要、生成链路摘要、构建配置与架构，供下一次跳过与预构建校验。
slimmed_lib_hash="$(shasum -a 256 "$staged_lib" | awk '{print $1}')"
printf '%s %s %s\n' "$raw_lib_hash" "$slimmed_lib_hash" "$pipeline_hash" > "$lib_stamp"

printf '%s' "$expected_profile" > "$profile_file"
