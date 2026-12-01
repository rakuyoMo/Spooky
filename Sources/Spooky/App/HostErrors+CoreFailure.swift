import Foundation
import SpookyKit

// MARK: - TerminalLaunchError + CoreFailureConvertible

extension TerminalLaunchError: CoreFailureConvertible {
    /// 归类启动终端失败。
    func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        CoreFailureClassification(kind: .environment, reason: .machine(.terminalLaunch), diagnostic: diagnostic)
    }
}

// MARK: - ExternalToolLaunchError + CoreFailureConvertible

extension ExternalToolLaunchError: CoreFailureConvertible {
    /// 归类启动外部对比或合并工具失败。
    func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        if let missingToolName {
            return CoreFailureClassification(
                kind: .environment,
                reason: .machine(.externalToolNotInstalled(missingToolName))
            )
        }

        return CoreFailureClassification(kind: .environment, reason: .machine(.externalToolLaunch), diagnostic: diagnostic)
    }
}

// MARK: - CustomToolbarScriptError + CoreFailureConvertible

extension CustomToolbarScriptError: CoreFailureConvertible {
    /// 归类自定义工具栏脚本执行失败。
    func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        CoreFailureClassification(kind: .environment, reason: .machine(.customToolbarScript), diagnostic: diagnostic)
    }
}

// MARK: - ForceDeletionOffer + CoreFailureConvertible

extension ForceDeletionOffer: CoreFailureConvertible {
    /// 沿用底层未合并分支删除失败的分类，解除错误本地化对会话类型的反向依赖。
    func coreFailureClassification(remote: Bool, writing: Bool) -> CoreFailureClassification {
        failure.coreFailureClassification(remote: remote, writing: writing)
    }
}

// MARK: - FileViewError + CoreFailureConvertible

extension FileViewError: CoreFailureConvertible {
    /// 归类指定版本中缺失文件的错误。
    func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        CoreFailureClassification(kind: .repository, reason: .workingCopy(.missingFileInRevision))
    }
}
