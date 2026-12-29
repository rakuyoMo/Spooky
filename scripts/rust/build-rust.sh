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
            if [[ $# -lt 2 || -z "$2" ]]; then
                echo "错误：--arch 需要指定 arm64、x86_64 或 native" >&2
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
        echo "错误：不支持的 --profile 值 “${profile}”，请使用 debug 或 release" >&2
        exit 1
        ;;
esac

case "$arch" in
    arm64)
        host_arch="arm64"
        ;;
    x86_64)
        host_arch="x86_64"
        ;;
    native)
        host_arch="$(uname -m)"
        ;;
    *)
        echo "错误：不支持的 --arch 值 “${arch}”，请使用 arm64、x86_64 或 native" >&2
        exit 1
        ;;
esac

# 统一导出最低部署版本，确保双架构静态库与原生回调二进制均匹配 App 的 macOS 15.0 部署要求。
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-15.0}"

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
        echo "错误：不支持的架构 “${host_arch}”" >&2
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

# 仅在目标文件不存在、内容变化或权限不符时通过同目录临时文件原子替换，避免无谓刷新 mtime 触发 SwiftPM 重编。
copy_if_changed() {
    local src="$1"
    local dst="$2"
    local mode="${3:-}"
    local dst_dir
    local tmp_dst=""

    dst_dir="$(dirname "$dst")"
    mkdir -p "$dst_dir"

    if [[ -f "$dst" ]] && cmp -s "$src" "$dst"; then
        if [[ -z "$mode" ]]; then
            return 0
        fi

        local current_mode
        current_mode="$(stat -f '%Lp' "$dst" 2>/dev/null || stat -c '%a' "$dst" 2>/dev/null || true)"

        if [[ "$current_mode" == "$mode" ]]; then
            return 0
        fi
    fi

    tmp_dst="$(mktemp "$dst_dir/.tmp.$(basename "$dst").XXXXXX")" || return 1

    if ! cp "$src" "$tmp_dst" \
        || { [[ -n "$mode" ]] && ! chmod "$mode" "$tmp_dst"; } \
        || ! mv -f "$tmp_dst" "$dst"; then
        rm -f "$tmp_dst"
        return 1
    fi
}

# 核对 16 个分片绑定文件是否齐全，且目录内 `.swift` 文件总数严格为 16（无旧版或多余 `.swift` 文件）。
has_all_binding_shards() {
    if [[ ! -d "$bindings_dir" || -f "$bindings_dir/SpookyCoreFFI.swift" ]]; then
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

    local swift_count=0
    local swift_file

    for swift_file in "$bindings_dir"/*.swift; do
        [[ -e "$swift_file" || -L "$swift_file" ]] || continue
        swift_count=$((swift_count + 1))
    done

    if [[ "$swift_count" -ne 16 ]]; then
        return 1
    fi

    return 0
}

# 按固定顺序计算全部生成产物的联合 SHA-256，任一产物缺失或被篡改均可检出。
compute_generated_outputs_hash() {
    local output_files=(
        "Generated/SpookyCallback/spooky-callback"
        "Generated/SpookyCoreFFI.xcframework/Info.plist"
        "Generated/SpookyCoreFFI.xcframework/$slice/Headers/spooky_ffiFFI.h"
        "Generated/SpookyCoreFFI.xcframework/$slice/Headers/module.modulemap"
    )
    local shard_index
    local shard_name

    for ((shard_index = 0; shard_index < 16; shard_index++)); do
        printf -v shard_name 'Generated/SpookyCoreBindings/SpookyCoreFFI_%02d.swift' "$shard_index"
        output_files+=("$shard_name")
    done

    local file

    for file in "${output_files[@]}"; do
        if [[ ! -f "$file" ]]; then
            return 1
        fi
    done

    shasum -a 256 "${output_files[@]}" | shasum -a 256 | awk '{print $1}'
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

# 汇总影响 uniffi-bindgen 工具与生成链路、分片及静态库后处理的全部输入摘要。
rustc_version_info="$(rustc -vV)"
swiftc_version_info="$(xcrun swiftc --version)"
bindgen_files=(Cargo.toml Cargo.lock)

while IFS= read -r file_path; do
    [[ -n "$file_path" ]] && bindgen_files+=("$file_path")
done < <(
    find crates/uniffi-bindgen -type f \
        \( -name 'Cargo.toml' -o -name 'build.rs' -o -path 'crates/uniffi-bindgen/src/*.rs' \) \
        | LC_ALL=C sort
)

expected_bindgen_hash="$(
    {
        printf '%s\n' "$rustc_version_info"
        shasum -a 256 "${bindgen_files[@]}"
    } | shasum -a 256 | awk '{print $1}'
)"

pipeline_hash="$(
    {
        printf 'profile=%s\nslice=%s\ndeployment_target=%s\n' \
            "$profile" \
            "$slice" \
            "$MACOSX_DEPLOYMENT_TARGET"
        printf 'dev_debug=%s\nrelease_lto=%s\nrustflags=%s\n' \
            "${CARGO_PROFILE_DEV_DEBUG:-}" \
            "${CARGO_PROFILE_RELEASE_LTO:-}" \
            "${RUSTFLAGS:-}"
        printf 'bindgen=%s\nrustc=%s\nswiftc=%s\n' \
            "$expected_bindgen_hash" \
            "$rustc_version_info" \
            "$swiftc_version_info"
        shasum -a 256 \
            scripts/rust/build-rust.sh \
            scripts/bundle/run-slim-bundle.sh \
            scripts/bundle/slim-bundle.swift
    } | shasum -a 256 | awk '{print $1}'
)"

# CI 精确命中缓存时核对配置、生成链路、静态库与全部生成产物的完整摘要，一致才跳过重建。
if [[ "${SPOOKY_RUST_PREBUILT:-0}" == "1" ]] \
    && [[ "$has_stale_slice" == false ]] \
    && [[ -x "$callback_dst" ]] \
    && [[ -f "$info_plist" ]] \
    && [[ -f "$xcframework_lib" ]] \
    && [[ -f "$header_file" ]] \
    && [[ -f "$modulemap_file" ]] \
    && has_all_binding_shards \
    && [[ -f "$profile_file" ]]; then
    profile_stamp_line=""
    IFS= read -r profile_stamp_line < "$profile_file" || true

    stamped_profile=""
    stamped_profile_pipeline=""
    stamped_profile_lib=""
    stamped_profile_outputs=""
    extra_profile_field=""
    read -r \
        stamped_profile \
        stamped_profile_pipeline \
        stamped_profile_lib \
        stamped_profile_outputs \
        extra_profile_field \
        <<< "$profile_stamp_line" || true

    if [[ "$stamped_profile" == "$expected_profile" \
        && "$stamped_profile_pipeline" == "$pipeline_hash" \
        && -z "$extra_profile_field" ]]; then
        current_xc_hash="$(shasum -a 256 "$xcframework_lib" | awk '{print $1}')"
        current_outputs_hash="$(compute_generated_outputs_hash || true)"

        if [[ -n "$current_outputs_hash" \
            && "$stamped_profile_lib" == "$current_xc_hash" \
            && "$stamped_profile_outputs" == "$current_outputs_hash" ]]; then
            exit 0
        fi
    fi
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

# 判定回调二进制、XCFramework 静态库与全部生成产物是否已与当前构建输出同步，全部一致时跳过重复后处理与绑定生成。
is_lib_current=false
raw_lib_hash="$(shasum -a 256 "$lib_path" | awk '{print $1}')"
current_xc_hash=""
current_outputs_hash=""

if [[ -f "$lib_stamp" && -f "$xcframework_lib" ]]; then
    lib_stamp_line=""
    IFS= read -r lib_stamp_line < "$lib_stamp" || true

    stamped_raw_hash=""
    stamped_slimmed_hash=""
    stamped_pipeline_hash=""
    stamped_outputs_hash=""
    extra_stamp_field=""
    read -r \
        stamped_raw_hash \
        stamped_slimmed_hash \
        stamped_pipeline_hash \
        stamped_outputs_hash \
        extra_stamp_field \
        <<< "$lib_stamp_line" || true

    current_xc_hash="$(shasum -a 256 "$xcframework_lib" | awk '{print $1}')"
    current_outputs_hash="$(compute_generated_outputs_hash || true)"

    if [[ -z "$extra_stamp_field" ]] \
        && [[ -x "$callback_dst" ]] \
        && cmp -s "$callback_src" "$callback_dst" \
        && [[ "$stamped_raw_hash" == "$raw_lib_hash" \
        && "$stamped_slimmed_hash" == "$current_xc_hash" \
        && "$stamped_pipeline_hash" == "$pipeline_hash" \
        && -n "$current_outputs_hash" \
        && "$stamped_outputs_hash" == "$current_outputs_hash" ]]; then
        is_lib_current=true
    fi
fi

# 若全部产物齐全、无旧架构残留、静态库与全部输出摘要均未变化，同步刷新配置标记后跳过 uniffi-bindgen。
if [[ "$has_stale_slice" == false ]] \
    && [[ -x "$callback_dst" ]] \
    && [[ -f "$info_plist" ]] \
    && [[ -f "$xcframework_lib" ]] \
    && [[ -f "$header_file" ]] \
    && [[ -f "$modulemap_file" ]] \
    && has_all_binding_shards \
    && [[ "$is_lib_current" == true ]]; then
    printf '%s %s %s %s\n' \
        "$expected_profile" \
        "$pipeline_hash" \
        "$current_xc_hash" \
        "$current_outputs_hash" \
        > "$profile_file"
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

copy_if_changed "$callback_src" "$callback_dst" "755"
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

# 5. 记录当前产物对应的全部输入与输出摘要、构建配置与架构，供下一次跳过与预构建校验。
outputs_hash="$(compute_generated_outputs_hash)"
slimmed_lib_hash="$(shasum -a 256 "$staged_lib" | awk '{print $1}')"
printf '%s %s %s %s\n' \
    "$raw_lib_hash" \
    "$slimmed_lib_hash" \
    "$pipeline_hash" \
    "$outputs_hash" \
    > "$lib_stamp"

printf '%s %s %s %s\n' \
    "$expected_profile" \
    "$pipeline_hash" \
    "$slimmed_lib_hash" \
    "$outputs_hash" \
    > "$profile_file"
