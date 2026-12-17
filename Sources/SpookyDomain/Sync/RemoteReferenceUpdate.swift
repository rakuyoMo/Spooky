// MARK: - RemoteReferenceUpdate

/// Fetch / Push porcelain 的引用更新结果，原始输出仍留在命令结果中。
public struct RemoteReferenceUpdate: Sendable, Equatable {
    /// Git 协议中的状态标志。
    public let flag: Character

    /// 更新的完整目标引用。
    public let reference: String

    /// Fetch 前的对象标识。
    public let oldObject: String?

    /// Fetch 后的对象标识。
    public let newObject: String?

    /// Push 的源引用。
    public let source: String?

    /// Push 的结果说明原文。
    public let summary: String?

    /// 创建引用更新记录。
    package init(
        flag: Character,
        reference: String,
        oldObject: String?,
        newObject: String?,
        source: String?,
        summary: String?
    ) {
        self.flag = flag
        self.reference = reference
        self.oldObject = oldObject
        self.newObject = newObject
        self.source = source
        self.summary = summary
    }
}

// MARK: - Fetch Line

extension RemoteReferenceUpdate {
    /// 解析 `fetch --porcelain` 的一行结果：标志与一个空格，后面是空格分隔的旧对象、新对象与本地引用，标志本身可能是空格；
    /// 不合这个格式时为 nil。
    ///
    /// 写入 `FETCH_HEAD` 的那一行没有旧对象，Git 把它写成全 0。
    public init?(fetchLine line: some StringProtocol) {
        guard
            line.count > 2,
            let flag = line.first,
            " *+-=!t".contains(flag),
            line.dropFirst().first == " "
        else {
            return nil
        }

        let fields = line.dropFirst(2).split(separator: " ", omittingEmptySubsequences: false)

        guard
            fields.count == 3,
            GitObjectID.isValid(String(fields[0])),
            GitObjectID.isValid(String(fields[1])),
            !fields[2].isEmpty
        else {
            return nil
        }

        self.init(
            flag: flag,
            reference: String(fields[2]),
            oldObject: String(fields[0]),
            newObject: String(fields[1]),
            source: nil,
            summary: nil
        )
    }
}
