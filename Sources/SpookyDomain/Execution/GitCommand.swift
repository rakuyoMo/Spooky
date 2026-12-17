import SpookyCoreBindings

/// 从 Git 参数中识别命令，并按实际子命令判断读写属性。
package enum GitCommand {
    /// 只读查询可越过写队列；merge-tree 会创建对象，仍按写操作调度。
    package static func isReadOnly(_ arguments: [String]) -> Bool {
        gitIsReadOnly(arguments: arguments)
    }

    /// 跳过受支持的全局参数，供调度和认证判断真正的子命令。
    package static func command(in arguments: [String]) -> String? {
        gitCommandName(arguments: arguments)
    }
}
