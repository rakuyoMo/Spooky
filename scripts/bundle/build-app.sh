#!/bin/bash

set -euo pipefail

# 从脚本位置定位仓库根目录，Swift 命令与相对路径都以它为基准。
project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$project_root"

# 先生成 Rust 静态库与 UniFFI Swift 绑定，再构建 SwiftPM 目标。
# 未激活 Rust 工具链（包括仅存在未配置版本的 mise shim）时，改用 mise 的 rust:build 任务补齐环境。
if ! cargo --version >/dev/null 2>&1 && command -v mise >/dev/null 2>&1; then
    mise run rust:build
else
    ./scripts/rust/build-rust.sh --profile debug
fi

# 单次并行编译 Spooky 与 SpookyCLI 等全部目标。
swift build
binary_directory="$(swift build --show-bin-path)"
app_directory="$project_root/.build/Spooky.app"

# 开发 Bundle 使用与 swift run 相同的程序与资源，供 Finder 启动和单独语言设置使用。
mkdir -p "$app_directory/Contents/MacOS" "$app_directory/Contents/Resources"
cp Sources/Spooky/Info.plist "$app_directory/Contents/Info.plist"
cp "$binary_directory/Spooky" "$app_directory/Contents/MacOS/Spooky.new"
mv "$app_directory/Contents/MacOS/Spooky.new" "$app_directory/Contents/MacOS/Spooky"

mkdir -p "$app_directory/Contents/Helpers"
cp "$binary_directory/SpookyCLI" "$app_directory/Contents/Helpers/spooky"
cp "$project_root/Generated/SpookyCallback/spooky-callback" "$app_directory/Contents/Helpers/spooky-callback"
chmod 755 "$app_directory/Contents/Helpers/spooky-callback"

# 默认图标由 Info.plist 的 `CFBundleIconFile` 指定；其余几版由 App 在运行时按所选的组、“图标与小组件样式” 与连接状态换上。
# 开发 Bundle 不从空目录组装：先删掉上次拷进来的图标，改过名或删掉的图标不留在包里。
rm -f "$app_directory/Contents/Resources/"AppIcon*.icns
cp Sources/Spooky/AppIcon/Icons/*/*.icns "$app_directory/Contents/Resources/"

# 每个图标组各有一个只装图标的壳 App，App 取它的系统图标作为该组的底。
scripts/bundle/make-icon-shells.sh "$app_directory"

ditto "$binary_directory/Spooky_Spooky.bundle" "$app_directory/Contents/Resources/Spooky_Spooky.bundle"

rm -rf "$app_directory/Contents/Resources/Spooky_SpookyMacAdapters.bundle"
ditto "$binary_directory/Spooky_SpookyServices.bundle" "$app_directory/Contents/Resources/Spooky_SpookyServices.bundle"

# 可执行文件从 Contents/Frameworks 加载更新框架；先删掉旧的一份，框架内的符号链接与文件不残留上次的版本。
rm -rf "$app_directory/Contents/Frameworks/Sparkle.framework"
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

ditto "$sparkle_source" "$app_directory/Contents/Frameworks/Sparkle.framework"

# 关于窗口的 License 与 Acknowledgements 从 App 的资源目录读取 Spooky、Sparkle 及 Rust 依赖的许可证。
# `-f` 让重新生成时能覆盖上一次的一份。
cp -f LICENSE "$app_directory/Contents/Resources/LICENSE.txt"
cp -f .build/artifacts/sparkle/Sparkle/LICENSE "$app_directory/Contents/Resources/Sparkle-LICENSE.txt"
cp -f crates/licenses/*.txt "$app_directory/Contents/Resources/"

# 各版本的更新说明供 Help › What's New 按版本列出；先删掉旧的一份，不残留已经删掉的说明。
rm -rf "$app_directory/Contents/Resources/ReleaseNotes"

if [[ -d docs/release-notes ]]; then
    ditto docs/release-notes "$app_directory/Contents/Resources/ReleaseNotes"
fi

# 系统权限弹窗与 Finder 从 App 自身的资源目录读取用途说明与文稿类型的名称。
for locale in en zh-Hans zh-Hant ja ko de fr es; do
    mkdir -p "$app_directory/Contents/Resources/$locale.lproj"
    cp "Sources/Spooky/Resources/$locale.lproj/InfoPlist.strings" \
        "$app_directory/Contents/Resources/$locale.lproj/InfoPlist.strings"
done

# Dock 按包目录的修改时间缓存图标；只替换包里的文件不会改这个时间，换了图标后 Dock 仍显示旧的一版。
touch "$app_directory"

printf '%s\n' "$app_directory"
