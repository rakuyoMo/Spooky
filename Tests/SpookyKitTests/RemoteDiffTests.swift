import Foundation
import Testing

@testable import SpookyMacAdapters

/// 服务器上的 Diff 选项与图片两侧都在 B 上生成；只在显式启用时访问测试专用仓库。
@Suite(.serialized, .enabled(if: ProcessInfo.processInfo.environment["SPOOKY_REMOTE_TESTS"] == "1"))
struct RemoteDiffTests { }
