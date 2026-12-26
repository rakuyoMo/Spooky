#!/bin/bash

# 在 App 包里写出每个图标组的壳 App：只装该组的默认图标，App 取它的系统图标作为该组运行时图标与自定义图标的底
# `scripts/bundle/build-app.sh` 与 `scripts/bundle/bundle.sh` 拷完 icns 之后调用
#
# 壳 App 放在 Contents/Resources/ 下：聚焦不收录这个位置的 App，壳 App 也作为资源封进外层签名，不必单独签名；
# 它不声明文稿类型，不出现在 “打开方式” 里
#
# 用法：
#   scripts/bundle/make-icon-shells.sh <App 包>

set -euo pipefail

# 从脚本位置定位仓库根目录，相对路径都以它为基准。
project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$project_root"

app_directory="$1"

# 各组的默认图标名，与 `AppIconGroup` 的资源名一致；壳 App 与它同名
icon_names=(AppIconRise AppIconFront AppIconHide AppIconReveal AppIconMidnight AppIconPerch AppIconCherryPick AppIconArmful)

# 先删掉包里已有的壳 App：开发 Bundle 不从空目录组装，删了一组之后，不留下多余的壳 App
rm -rf "$app_directory/Contents/Resources/"AppIcon*.app

for icon_name in "${icon_names[@]}"; do
    shell="$app_directory/Contents/Resources/$icon_name.app"

    # 先删掉旧的一份，壳 App 里不残留上次的文件
    rm -rf "$shell"
    mkdir -p "$shell/Contents/MacOS" "$shell/Contents/Resources"

    # 若外层 Resources 已放好对应图标，使用相对软链接共享同一份文件；否则回退为直接拷贝。
    if [[ -f "$app_directory/Contents/Resources/$icon_name.icns" ]]; then
        ln -s "../../../$icon_name.icns" "$shell/Contents/Resources/$icon_name.icns"
    else
        cp "Sources/Spooky/AppIcon/Icons/${icon_name#AppIcon}/$icon_name.icns" "$shell/Contents/Resources/$icon_name.icns"
    fi

    cat > "$shell/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>$icon_name</string>
    <key>CFBundleIconFile</key>
    <string>$icon_name</string>
    <key>CFBundleIdentifier</key>
    <string>com.rakuyo.spooky.$icon_name</string>
    <key>CFBundleName</key>
    <string>$icon_name</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
</dict>
</plist>
PLIST

    # 没有可执行文件时系统在图标上盖一个禁止符号；这个脚本什么都不做，系统给出的图标与放编译出的程序时相同
    printf '#!/bin/sh\nexit 0\n' > "$shell/Contents/MacOS/$icon_name"
    chmod 755 "$shell/Contents/MacOS/$icon_name"
done
