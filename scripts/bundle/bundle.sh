#!/bin/bash

set -euo pipefail

# 从脚本位置定位仓库根目录，Swift 命令与相对路径都以它为基准。
project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$project_root"

# 先生成 arm64 release 版 Rust 静态库与 Swift 绑定，再进行 Swift release 构建。
# 未激活 Rust 工具链（包括仅存在未配置版本的 mise shim）时，改用 mise 的 rust:build-release 任务补齐环境。
if ! cargo --version >/dev/null 2>&1 && command -v mise >/dev/null 2>&1; then
    mise run rust:build-release
else
    ./scripts/rust/build-rust.sh --profile release --arch arm64
fi

# 发布构建与开发构建使用各自的产物目录，互不覆盖；App 只支持 Apple 芯片，单次并行编译全部 arm64 产物。
swift build --configuration release --arch arm64 -Xswiftc -Osize -Xlinker -dead_strip
binary_directory="$(swift build --configuration release --arch arm64 --show-bin-path)"
app_directory="$project_root/build/Spooky.app"

# 每次从空目录组装，上一次打包残留的文件不会进入新的 Bundle。
rm -rf "$app_directory"
mkdir -p "$app_directory/Contents/MacOS" "$app_directory/Contents/Resources"
cp Sources/Spooky/Info.plist "$app_directory/Contents/Info.plist"
cp "$binary_directory/Spooky" "$app_directory/Contents/MacOS/Spooky"

mkdir -p "$app_directory/Contents/Helpers"
cp "$binary_directory/SpookyCLI" "$app_directory/Contents/Helpers/spooky"
cp "$project_root/Generated/SpookyCallback/spooky-callback" "$app_directory/Contents/Helpers/spooky-callback"
chmod 755 "$app_directory/Contents/Helpers/spooky-callback"

# 去掉三个可执行文件的局部与调试符号表；崩溃报告里 Spooky 的栈帧由旁边保留的 dSYM 还原。
strip -u -r "$app_directory/Contents/MacOS/Spooky"
strip -u -r "$app_directory/Contents/Helpers/spooky"
strip -u -r "$app_directory/Contents/Helpers/spooky-callback"

# 同一次编译产出的调试符号放在 App 旁边，发布时随 Release 上传，崩溃报告里 Spooky 栈帧的地址靠它还原成函数名；
# 先删掉上一次的，旧文件不会混进来。
dsym_directory="$project_root/build/Spooky.dSYM"
rm -rf "$dsym_directory"
ditto "$binary_directory/Spooky.dSYM" "$dsym_directory"

# 核对 App 主二进制与旁路 Spooky.dSYM 的 Mach-O UUID 完全一致，防止符号表错配导致崩溃堆栈无法还原。
app_uuids="$(dwarfdump --uuid "$app_directory/Contents/MacOS/Spooky" | awk '{print $2}' | LC_ALL=C sort)"
dsym_uuids="$(dwarfdump --uuid "$dsym_directory" | awk '{print $2}' | LC_ALL=C sort)"

if [[ -z "$app_uuids" || "$app_uuids" != "$dsym_uuids" ]]; then
    echo "错误：Spooky 可执行文件与 Spooky.dSYM 的 UUID 不一致（app=${app_uuids:-<空>}，dsym=${dsym_uuids:-<空>}）" >&2
    exit 1
fi

# 默认图标由 Info.plist 的 `CFBundleIconFile` 指定；其余几版由 App 在运行时按所选的组、“图标与小组件样式” 与连接状态换上。
cp Sources/Spooky/AppIcon/Icons/*/*.icns "$app_directory/Contents/Resources/"

# 裁去冗余分辨率块并无损重压缩内嵌 PNG，随后由壳 App 通过相对软链接复用。
./scripts/bundle/run-slim-bundle.sh slim-icons "$app_directory/Contents/Resources"

# 每个图标组各有一个只装图标的壳 App，App 取它的系统图标作为该组的底。
scripts/bundle/make-icon-shells.sh "$app_directory"

# 界面文案、命名色、主题与远端包装器都在 SwiftPM 资源包内，运行时从 Contents/Resources 读取。
ditto "$binary_directory/Spooky_Spooky.bundle" "$app_directory/Contents/Resources/Spooky_Spooky.bundle"
ditto "$binary_directory/Spooky_SpookyServices.bundle" "$app_directory/Contents/Resources/Spooky_SpookyServices.bundle"

# 系统权限弹窗与 Finder 从 App 自身的资源目录读取用途说明与文稿类型的名称。
for locale in en zh-Hans zh-Hant ja ko de fr es; do
    mkdir -p "$app_directory/Contents/Resources/$locale.lproj"
    cp "Sources/Spooky/Resources/$locale.lproj/InfoPlist.strings" \
        "$app_directory/Contents/Resources/$locale.lproj/InfoPlist.strings"
done

# 各版本的更新说明供 Help › What's New 按版本列出；一份说明都没有时不放，菜单项随之不可用。
if [[ -d docs/release-notes ]]; then
    ditto docs/release-notes "$app_directory/Contents/Resources/ReleaseNotes"
fi

# 更新框架连同符号链接、辅助程序与 XPC 服务原样放进 Contents/Frameworks，下载与安装更新时都要用到。
sparkle_framework="$app_directory/Contents/Frameworks/Sparkle.framework"
mkdir -p "$app_directory/Contents/Frameworks"

if [[ -d "$binary_directory/Sparkle.framework" ]]; then
    sparkle_source="$binary_directory/Sparkle.framework"
elif [[ -d "$binary_directory/ExecutableModules/Sparkle.framework" ]]; then
    sparkle_source="$binary_directory/ExecutableModules/Sparkle.framework"
elif [[ -d ".build/artifacts/sparkle/Sparkle/Sparkle.xcframework/macos-arm64_x86_64/Sparkle.framework" ]]; then
    sparkle_source=".build/artifacts/sparkle/Sparkle/Sparkle.xcframework/macos-arm64_x86_64/Sparkle.framework"
else
    echo "错误：在 “${binary_directory}” 下未找到 Sparkle.framework" >&2
    exit 1
fi

ditto "$sparkle_source" "$sparkle_framework"

# 移除运行时不需要的编译期头文件与模块目录及其顶层符号链接。
rm -rf \
    "$sparkle_framework/Headers" \
    "$sparkle_framework/Versions/B/Headers" \
    "$sparkle_framework/PrivateHeaders" \
    "$sparkle_framework/Versions/B/PrivateHeaders" \
    "$sparkle_framework/Modules" \
    "$sparkle_framework/Versions/B/Modules"

# Sparkle 的框架同时含 x86_64 与 arm64，其中的程序都只留与 App 相同的 arm64，并剥离局部符号（保留导出符号与 XPC entitlements）。
find "$sparkle_framework" -type f -print0 | while IFS= read -r -d '' file; do
    if lipo "$file" -verify_arch x86_64 2>/dev/null; then
        lipo "$file" -thin arm64 -output "$file"
    fi

    if [[ "$(lipo -archs "$file" 2>/dev/null || true)" == "arm64" ]]; then
        strip -x "$file"
    fi
done

# 关于窗口的 License 显示 Spooky 的许可证，Acknowledgements 列出 Sparkle（MIT）与 Rust 依赖的许可证；
# 这些依赖库的版权与许可声明也随 App 一同分发。
cp LICENSE "$app_directory/Contents/Resources/LICENSE.txt"
cp .build/artifacts/sparkle/Sparkle/LICENSE "$app_directory/Contents/Resources/Sparkle-LICENSE.txt"
cp -f crates/licenses/*.txt "$app_directory/Contents/Resources/"

# 嵌套代码由内向外签名：先是 XPC 服务与辅助程序，再是框架；XPC 服务保留各自的 entitlements。
for service in Downloader Installer; do
    codesign --force --sign - --timestamp=none --preserve-metadata=entitlements \
        "$sparkle_framework/Versions/B/XPCServices/$service.xpc"
done

codesign --force --sign - --timestamp=none "$sparkle_framework/Versions/B/Autoupdate"
codesign --force --sign - --timestamp=none "$sparkle_framework/Versions/B/Updater.app"
codesign --force --sign - --timestamp=none "$sparkle_framework"
codesign --force --sign - --timestamp=none "$app_directory/Contents/Helpers/spooky"
codesign --force --sign - --timestamp=none "$app_directory/Contents/Helpers/spooky-callback"

# ad-hoc 签名只保证 Bundle 内容完整、不代表开发者身份；最后签整个 App，签名后立即校验。
codesign --force --sign - --timestamp=none "$app_directory"
codesign --verify --strict --deep "$app_directory"

# 发布包只支持 Apple 芯片：包里任何一个程序含有 arm64 以外的架构，打包就失败。
find "$app_directory" -type f -print0 | while IFS= read -r -d '' file; do
    architectures="$(lipo -archs "$file" 2>/dev/null)" || continue

    if [[ "$architectures" != "arm64" ]]; then
        echo "错误：${file#"$app_directory/"} 含有 ${architectures}，发布包只能含 arm64" >&2
        exit 1
    fi
done

# 记下可执行文件与整个 App 的体积，CI 与发布的日志里可以核对。
du -sh "$app_directory/Contents/MacOS/Spooky" "$app_directory"

printf '%s\n' "$app_directory"
