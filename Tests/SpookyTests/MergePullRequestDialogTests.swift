import Testing

@testable import Spooky

// MARK: - MergePullRequestDialogTests

/// 合并后删除源分支的预选规则。
struct MergePullRequestDialogTests {
    /// 只有项目默认开启且分支确认可删除时预选；保护、默认分支、缺少权限或查询失败均关闭默认值。
    @Test("删除分支默认值同时遵循项目设置与分支可删除性")
    func deleteBranchDefault() {
        #expect(MergePullRequestDialog.deleteBranchDefault(projectDefault: true, canDeleteSourceBranch: true))
        #expect(!MergePullRequestDialog.deleteBranchDefault(projectDefault: false, canDeleteSourceBranch: true))
        #expect(!MergePullRequestDialog.deleteBranchDefault(projectDefault: true, canDeleteSourceBranch: false))
    }
}
