// MARK: - FileRemoval

/// 从工作区删除文件的方式。
public enum FileRemoval: String, Codable, Equatable, Hashable, Sendable {
    /// 移进工作区所在机器的废纸篓。
    case trash

    /// 永久删除；服务器没有可用的废纸篓、用户确认后才使用。
    case permanent
}
