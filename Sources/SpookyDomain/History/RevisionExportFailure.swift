// MARK: - RevisionExportFailure

/// 导出条目时有的条目没能写进目标目录；其余条目已经写好。
public struct RevisionExportFailure: Error, Sendable, Equatable {
    /// 没写进目标的一个条目。
    public struct Item: Sendable, Equatable {
        /// 条目在仓库里的相对路径。
        public let path: String

        /// 文件系统给出的原因。
        public let reason: String

        /// 创建失败条目记录。
        package init(path: String, reason: String) {
            self.path = path
            self.reason = reason
        }
    }

    /// 没写进目标的条目，按传入的顺序。
    public let items: [Item]

    /// 创建导出部分失败错误。
    package init(items: [Item]) {
        self.items = items
    }
}
