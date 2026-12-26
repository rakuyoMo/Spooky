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
swift_binding="$bindings_dir/SpookyCoreFFI.swift"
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
    && [[ -f "$swift_binding" ]] \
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

# 判定 XCFramework 中的静态库是否已与当前构建输出同步，通过摘要标记跳过重复后处理与绑定生成。
is_lib_current=false
raw_lib_hash="$(shasum -a 256 "$lib_path" | awk '{print $1}')"

if [[ -f "$lib_stamp" && -f "$xcframework_lib" ]]; then
    read -r stamped_raw_hash stamped_slimmed_hash < "$lib_stamp" || true
    current_xc_hash="$(shasum -a 256 "$xcframework_lib" | awk '{print $1}')"

    if [[ "$stamped_raw_hash" == "$raw_lib_hash" && "$stamped_slimmed_hash" == "$current_xc_hash" ]]; then
        is_lib_current=true
    fi
fi

# 若全部 5 份产物齐全、无旧架构残留且静态库未变化，更新配置标记后直接跳过耗时的 uniffi-bindgen。
if [[ "$has_stale_slice" == false ]] \
    && [[ -f "$info_plist" ]] \
    && [[ -f "$xcframework_lib" ]] \
    && [[ -f "$header_file" ]] \
    && [[ -f "$modulemap_file" ]] \
    && [[ -f "$swift_binding" ]] \
    && [[ "$is_lib_current" == true ]]; then
    printf '%s' "$expected_profile" > "$profile_file"
    exit 0
fi

tmp_dir="$(mktemp -d)"

# 2. 基于静态库符号表生成 Swift 绑定、C 头文件与 modulemap。
cargo run --quiet -p uniffi-bindgen -- generate \
    --library "$lib_path" \
    --language swift \
    --out-dir "$tmp_dir"

# 将纯 Rust 对象包装类收敛为 final 并取消 open 动态派发，减少死代码剥离阻力。
swift "$project_root/scripts/bundle/slim-bundle.swift" finalize-bindings "$tmp_dir/spooky_ffi.swift"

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

staged_lib="$tmp_dir/libspooky_ffi.a"
cp "$lib_path" "$staged_lib"

# 先由 uniffi-bindgen 读取原始符号生成绑定，再按配置裁剪静态库：
# release 清除 FFI 符号的 N_NO_DEAD_STRIP 以配合链接器剔除未调用模块；
# debug 剥离调试节以减小静态库缓存体积并加速 Swift 链接，同时保留全部符号表。
if [[ "$profile" == "release" ]]; then
    swift "$project_root/scripts/bundle/slim-bundle.swift" allow-dead-strip "$staged_lib"
else
    xcrun strip -S "$staged_lib"
fi

copy_if_changed "$tmp_dir/spooky_ffi.swift" "$swift_binding"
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

# 5. 记录当前产物对应的摘要、构建配置与架构，供下一次跳过与预构建校验。
slimmed_lib_hash="$(shasum -a 256 "$staged_lib" | awk '{print $1}')"
printf '%s %s\n' "$raw_lib_hash" "$slimmed_lib_hash" > "$lib_stamp"

printf '%s' "$expected_profile" > "$profile_file"
