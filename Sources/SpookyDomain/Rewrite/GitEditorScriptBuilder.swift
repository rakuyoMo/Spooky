// MARK: - GitEditorScriptBuilder

/// 为交互式变基构造 `sequence.editor` 与 `core.editor` 平台脚本的端口。
///
/// 领域层只产出结构化 `RewritePlan` 与指令列表，POSIX 或 Windows shell 的转义与写入脚本由宿主实现。
package protocol GitEditorScriptBuilder: Sendable {
    /// 构造核对提交序列并覆写 todo 文件的 `sequence.editor` 命令。
    ///
    /// - Parameters:
    ///   - expected: 计划时读到的提交完整哈希顺序。
    ///   - instructions: 要写回 todo 的指令列表；为空时保留 Git 生成的 todo。
    ///   - ordered: 为真时要求提交顺序完全一致；为假时只核对集合一致（用于 Autosquash）。
    ///   - marker: 序列不一致时输出到标准错误的诊断标记。
    func sequenceEditor(
        expected: [String],
        instructions: [RebaseInstruction],
        ordered: Bool,
        marker: String
    ) -> String

    /// 构造 `core.editor` 命令：传入新提交信息时整份覆写目标文件，为 nil 时不做修改直接成功返回。
    func messageEditor(for message: String?) -> String
}
