import AppKit
import SpookyDomain

extension DiffSideBySideBlock {
    /// 指针进出一栏的折叠行：同一段在两栏的折叠行与中缝里的连线一起加粗或复原。
    func highlightFold(_ fold: DiffFoldRowView, _ highlighted: Bool) {
        guard let index = old.folds.firstIndex(of: fold) ?? new.folds.firstIndex(of: fold) else { return }

        for column in [old, new] {
            column.folds[index].isHighlighted = highlighted
        }

        setNeedsDisplay(seamRect)
    }

    /// 展开一栏的折叠行所在的一段：取到这一段未改动的行之后，两栏在这里换成这些行，点击处在屏幕上的位置不变。
    ///
    /// 取不到这些行时折叠行保持原样。
    func expand(_ fold: DiffFoldRowView) {
        guard
            !fold.isHidden,
            let entireFile,
            let column = fold.superview as? DiffSideBySideColumn,
            let index = column.folds.firstIndex(of: fold)
        else { return }

        let upper = hunks[index]
        let lower = hunks[index + 1]
        let gap = DiffFoldRowView.gap(between: upper, and: lower)

        Task { [weak self] in
            // 补出的块序号取负数，与补丁里的块不重叠
            let unchanged = await entireFile.unchangedHunk(
                id: -1 - upper.id,
                old: gap.old,
                new: gap.new,
                count: gap.count
            )

            // 读取期间块的内容可能换过：这一段还在、还没有展开时才插入
            guard
                let self,
                let unchanged,
                let current = hunks.indices.dropLast().first(where: { hunks[$0] == upper && hunks[$0 + 1] == lower })
            else { return }

            // 记下点击处离视口顶的距离：展开之后上方的内容不变，补出的首行在栏里的位置就是折叠行原来的位置
            if let viewport {
                let position = column.folds[current].frame.minY

                pendingPlacement = (
                    side: column.side,
                    position: position,
                    distance: position - column.bounds.minY - viewport.scrolled
                )
            }

            insert(unchanged, after: current)
        }
    }

    /// 在第 `index` 块之后插入展开补出的未改动块，两栏的其余部分原样保留；插入的块先估高，由排版排好。
    func insert(_ unchanged: DiffHunk, after index: Int) {
        expanded[hunks[index].id] = unchanged
        hunks.insert(unchanged, at: index + 1)

        old.insert(at: index + 1)
        new.insert(at: index + 1)
        pending.shift(startingAt: index + 1, by: 1)

        old.panes[index + 1].peer = new.panes[index + 1]
        new.panes[index + 1].peer = old.panes[index + 1]

        configure(index + 1, selection: nil, enabled: false, readOnly: true)
        updateFolds()
        estimate([index + 1])

        needsLayout = true
        invalidateIntrinsicContentSize()
    }

    /// 相邻两块之间两栏各一行折叠行，行数相同，与所在一栏的正文共用行号列宽；两块之间没有省略的行时折叠行隐藏。
    func updateFolds() {
        guard let style else { return }

        for index in hunks.indices.dropLast() {
            let count = DiffFoldRowView.gap(between: hunks[index], and: hunks[index + 1]).count

            for column in [old, new] {
                column.folds[index].show(
                    count: count,
                    style: style,
                    gutterWidth: (lineNumberWidths[column.side] ?? 0) + actionWidth
                )
            }
        }
    }
}
