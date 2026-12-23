// swift-tools-version: 6.2

import Foundation
import PackageDescription

/// 将 App 标识嵌入可执行文件，使 `swift run` 也能使用固定的应用身份。
let appInfoPlist = URL(fileURLWithPath: #filePath)
    .deletingLastPathComponent()
    .appending(path: "Sources/Spooky/Info.plist")
    .path

/// 将当前 macOS SDK 交给 Clang 的链接驱动，系统据此选择 AppKit 的原生外观。
let appSDKLinkerFlags: [String] = {
    #if os(macOS)
    let sdk = Process()
    let output = Pipe()
    sdk.executableURL = URL(fileURLWithPath: "/usr/bin/xcrun")
    sdk.arguments = ["--sdk", "macosx", "--show-sdk-path"]
    sdk.standardOutput = output

    do {
        try sdk.run()
    } catch {
        fatalError("无法查询 macOS SDK：\(error)")
    }

    let data = output.fileHandleForReading.readDataToEndOfFile()
    sdk.waitUntilExit()
    let path = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
    precondition(sdk.terminationStatus == 0 && !path.isEmpty, "找不到 macOS SDK")

    // SwiftBuild 经 Swift 驱动传递的 --sysroot 不会让 Clang 读取 SDK 版本，链接时版本会落到最低部署版本。
    return ["-Xclang-linker", "-isysroot", "-Xclang-linker", path]
    #else
    return []
    #endif
}()

/// 核心库、桌面应用及各自的验证目标。
let package = Package(
    name: "Spooky",
    defaultLocalization: "en",
    platforms: [
        .macOS(.v15),
    ],
    products: [
        .library(
            name: "SpookyDomain",
            targets: ["SpookyDomain"]
        ),
        .library(
            name: "SpookyEngine",
            targets: ["SpookyEngine"]
        ),
        .library(
            name: "SpookyServices",
            targets: ["SpookyServices"]
        ),
        .library(
            name: "SpookyMacAdapters",
            targets: ["SpookyMacAdapters"]
        ),
        .executable(
            name: "Spooky",
            targets: ["Spooky"]
        ),
        .executable(
            name: "SpookyCLI",
            targets: ["SpookyCLI"]
        ),
    ],
    dependencies: [
        // 代码规范：提供 `swift package format` 命令插件
        .package(
            url: "https://github.com/RakuyoKit/swift.git",
            exact: "1.4.0"
        ),

        // 更新的检查、签名校验与安装
        .package(
            url: "https://github.com/sparkle-project/Sparkle.git",
            exact: "2.10.0"
        ),
    ],
    targets: [
        // Rust 核心静态库 XCFramework 与 UniFFI 生成的 Swift 绑定层
        .binaryTarget(
            name: "SpookyCoreFFI",
            path: "Generated/SpookyCoreFFI.xcframework"
        ),
        .target(
            name: "SpookyCoreBindings",
            dependencies: ["SpookyCoreFFI"],
            path: "Generated/SpookyCoreBindings",
            linkerSettings: [
                .linkedFramework("CoreServices"),
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration"),
            ]
        ),
        .target(
            name: "SpookyDomain",
            dependencies: ["SpookyCoreBindings"]
        ),
        .target(
            name: "SpookyEngine",
            dependencies: ["SpookyDomain"]
        ),
        .target(
            name: "SpookyServices",
            dependencies: [
                "SpookyCoreBindings",
                "SpookyDomain",
            ],
            resources: [
                .copy("Resources/spooky-remote.pl"),
            ]
        ),
        .target(
            name: "SpookyMacAdapters",
            dependencies: [
                "SpookyCoreBindings",
                "SpookyDomain",
                "SpookyEngine",
                "SpookyServices",
            ],
            resources: [
                // highlight.js 的脚本与许可证保持原有目录结构，`.process` 会把子目录摊平到资源包根目录
                .copy("HighlightJS"),
            ]
        ),
        .executableTarget(
            name: "Spooky",
            dependencies: [
                "SpookyDomain",
                "SpookyEngine",
                "SpookyMacAdapters",
                .product(name: "Sparkle", package: "Sparkle"),
            ],
            exclude: [
                "Info.plist",
                "AppIcon/Icons",
            ],
            resources: [
                .process("Resources"),

                // Octicons 的图标与许可证放在一起
                .copy("Octicons"),
            ],
            linkerSettings: [
                .unsafeFlags([
                    "-Xlinker", "-sectcreate",
                    "-Xlinker", "__TEXT",
                    "-Xlinker", "__info_plist",
                    "-Xlinker", appInfoPlist,

                    // App Bundle 从自身的 Frameworks 目录加载更新框架
                    "-Xlinker", "-rpath",
                    "-Xlinker", "@executable_path/../Frameworks",
                ] + appSDKLinkerFlags),
            ]
        ),
        .executableTarget(
            name: "SpookyCLI",
            dependencies: ["SpookyDomain", "SpookyMacAdapters"]
        ),
        .testTarget(
            name: "SpookyCLITests",
            dependencies: ["SpookyCLI", "SpookyDomain", "SpookyMacAdapters", "TestSupport"]
        ),
        .testTarget(
            name: "SpookyEngineTests",
            dependencies: ["SpookyDomain", "SpookyEngine", "TestSupport"]
        ),
        .testTarget(
            name: "SpookyKitTests",
            dependencies: ["SpookyDomain", "SpookyEngine", "SpookyMacAdapters", "TestSupport"],
            resources: [.copy("Fixtures")]
        ),
        .testTarget(
            name: "SpookyTests",
            dependencies: ["Spooky", "SpookyDomain", "SpookyEngine", "SpookyMacAdapters", "TestSupport", "InvisibleWindows"]
        ),

        // 核心库与 App 测试共用：等待主线程状态、让脚本停在闸门上、写出空的测试仓库
        .target(
            name: "TestSupport",
            path: "Tests/TestSupport"
        ),

        // 链进 App 测试：测试进程里的窗口透明、sheet 不播动画，测试运行期间屏幕上看不到窗口
        .target(
            name: "InvisibleWindows",
            path: "Tests/InvisibleWindows"
        ),

        // 发布脚本的检查与更新清单的合成，在临时仓库与临时目录里运行 scripts/ 下的脚本
        .testTarget(
            name: "ReleaseTests",
            exclude: ["Fixtures"]
        ),
    ]
)
