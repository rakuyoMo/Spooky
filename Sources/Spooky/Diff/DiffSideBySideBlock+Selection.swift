import AppKit
import SpookyDomain

// MARK: - DiffSideBySideBlock

extension DiffSideBySideBlock {
    /// 两栏的行号栏各自绑定所属块的行选择模型，各自只操作本侧的增删行。
    ///
    /// - Parameter selections: 补丁里各块的行选择模型；展开补出的块不参与按行选择。
    func configure(selections: [DiffLineSelection?], enabled: Bool, readOnly: Bool) {
        for (index, hunk) in hunks.enumerated() {
            // 补丁里的块按它在补丁里的位置取模型，补出的块用自己持有的模型
            let position = fileHunks.firstIndex { $0.id == hunk.id }
            let selection = position.flatMap { selections.indices.contains($0) ? selections[$0] : nil }

            configure(
                index,
                selection: selection,
                enabled: enabled && position != nil,
                readOnly: readOnly || position == nil
            )
        }
    }

    /// 两栏的行号栏绑定一块的行选择模型；没有外部模型时用块自己持有的模型。
    func configure(_ index: Int, selection: DiffLineSelection?, enabled: Bool, readOnly: Bool) {
        let hunk = hunks[index]
        let model = selection ?? ownSelection(for: hunk)

        for column in [old, new] {
            let pane = column.panes[index]

            pane.gutter.configure(
                hunk: hunk,
                side: column.side,
                enabled: enabled && model.isActive,
                readOnly: readOnly,
                selection: model
            )

            pane.updateLineSelection()
        }
    }

    /// 没有外部模型的块用自己持有的模型，按块序号复用；块原文变了由行号栏重新绑定。
    private func ownSelection(for hunk: DiffHunk) -> DiffLineSelection {
        if let existing = ownSelections[hunk.id] {
            return existing
        }

        let created = DiffLineSelection()
        ownSelections[hunk.id] = created

        return created
    }
}
