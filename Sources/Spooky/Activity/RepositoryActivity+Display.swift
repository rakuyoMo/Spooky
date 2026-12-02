import Foundation
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - ActivityIcon

/// Activity 窗口与侧边栏活动区里一行的图标：SF 符号，或传输方向的自绘图标。
enum ActivityIcon: Equatable {
    /// SF 符号。
    case symbol(String)

    /// 传输方向的自绘图标，与工具栏对应的段相同。
    case transfer(ActivityTransfer)

    /// 图标的图像；自绘的模板图随前景色着色。
    @MainActor
    var image: Image {
        switch self {
        case .symbol(let name):
            Image(systemName: name)

        case .transfer(let transfer):
            Image(nsImage: TransferIcon.image(for: transfer)).renderingMode(.template)
        }
    }
}

// MARK: - Display

extension RepositoryActivity {
    /// 操作名称的本地化标题：优先按结构化操作描述符渲染，旧版归档回退至 `legacyTitle`。
    var title: String {
        operation.map(OperationLocalizer.title(of:)) ?? legacyTitle ?? ""
    }

    /// 当前状态的本地化文本。
    var statusText: String {
        OperationLocalizer.status(status)
    }

    /// 两路输出与结构化日志条目整段拼成的本地化日志，进度里的 `\r` 已覆盖当前行。
    var log: String {
        let outText = combinedStream(raw: rawStandardOutput, notes: noteEntries.filter { !$0.isError })
        let errText = combinedStream(raw: rawStandardError, notes: noteEntries.filter(\.isError))

        return [outText, errText]
            .filter { !$0.isEmpty }
            .joined(separator: "\n")
    }

    /// 日志里最后一个给人读的非空行，原样保留行首的空白；stderr 有内容时取它的，否则取 stdout 的。
    var lastLine: String? {
        let errorText = combinedStream(raw: rawStandardError, notes: noteEntries.filter(\.isError))

        if let line = Self.lastReadableLine(in: errorText) {
            return line
        }

        let outputText = combinedStream(raw: rawStandardOutput, notes: noteEntries.filter { !$0.isError })

        return Self.lastReadableLine(in: outputText) { RemoteReferenceUpdate(fetchLine: $0) == nil }
    }

    /// 显示的标题，Activity 窗口与侧边栏底部的活动区共用。
    ///
    /// Remote 页按传输方向与状态写动词，后接远端名与 refspec，如 “Fetched origin” “Pulling origin refs/heads/main”；
    /// 失败、取消与排队后没有执行的在进行时的写法后面接 failed、cancelled、skipped。较早保存、没有方向的 Remote 记录与其余两页写操作名称。
    var displayTitle: String {
        guard kind == .remote, let target else {
            return title
        }

        // 完成的用过去时，其余用进行时，如 “activity.fetched” “activity.fetching”；有远端名时用带名字的 “…Named”
        let tense = status == .finished ? "ed" : "ing"
        let key = "activity." + target.transfer.rawValue + tense

        // 远端名后接 refspec，如 “origin refs/heads/main”
        let name = target.remote.map { remote in
            [remote, target.refspec].compactMap(\.self).joined(separator: " ")
        }
        let action: String =
            if case .svn = operation {
                [title, name].compactMap { $0 }.joined(separator: " · ")
            } else {
                name.map { AppLocalization.text(key + "Named", $0) } ?? AppLocalization.text(key)
            }

        switch status {
        case .failed: return AppLocalization.text("activity.titleFailed", action)
        case .cancelled: return AppLocalization.text("activity.titleCancelled", action)
        case .skipped: return AppLocalization.text("activity.titleSkipped", action)
        default: return action
        }
    }

    /// Remote 记录按传输方向取的图标，与工具栏对应的段相同，不随失败与取消变化；
    /// 较早保存、没有方向的记录与拉取同用一个图标。
    var transferIcon: ActivityIcon {
        .transfer(target?.transfer ?? .pull)
    }

    /// 取文本中最后一个非空且满足过滤条件的行，原样保留行首空白。
    private static func lastReadableLine(
        in text: String,
        where isIncluded: (String) -> Bool = { _ in true }
    ) -> String? {
        guard !text.isEmpty else {
            return nil
        }

        for line in text.split(separator: "\n", omittingEmptySubsequences: false).reversed() {
            let value = String(line)

            if !value.trimmingCharacters(in: .whitespaces).isEmpty, isIncluded(value) {
                return value
            }
        }

        return nil
    }

    /// 合并原始输出与该流上的结构化日志说明。
    private func combinedStream(raw: String, notes: [ActivityNoteEntry]) -> String {
        guard !notes.isEmpty else {
            return raw
        }

        var result = raw

        for entry in notes {
            let rendered = OperationLocalizer.logNote(entry.note)
            let chunk = (entry.leadingNewline ? "\n" : "") + rendered + (entry.trailingNewline ? "\n" : "")
            result += chunk
        }

        return result
    }
}
