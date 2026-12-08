import AppKit
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

/// 自动展开只在新对象清单读完后应用，改全局阈值不重排当前详情。
@MainActor
struct ChangesetAutoExpandTests { }
