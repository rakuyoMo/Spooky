import AppKit
import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - StashSessionTests

/// 会话层的储藏行为：被本地改动挡住时转为询问储藏、拖入工作区文件的载荷、储藏失败的说明与原文，以及同哈希多条储藏的独立选择。
@MainActor
struct StashSessionTests { }

// MARK: - Duplicate Hash Selection

extension StashSessionTests {
    /// 序号 0、1、2 对应哈希 A、B、A 时，分别选中 0 与 2 的详情对象、应用可用性与拖放校验彼此独立。
    @Test("同哈希多条储藏可独立选择、应用校验与拖放匹配")
    func duplicateHashSelectionAndDrop() async throws {
        let context = try await openDuplicateStashSession()
        let session = context.session
        defer {
            session.close()
            try? FileManager.default.removeItem(at: context.directory)
        }

        let entries = session.stashes.entries
        #expect(entries.map(\.index) == [0, 1, 2])
        #expect(entries.map(\.id) == [context.hashA, context.hashB, context.hashA])

        // 选中序号 0：单选详情与批量集合只指向序号 0，错位序号的同哈希条目不可应用
        session.stashes.selectedIDs = [entries[0].selectionID]
        await untilFinished { session.stashes.activeTasks }

        #expect(session.stashes.selectedStash?.selectionID == entries[0].selectionID)
        #expect(session.stashes.selectedStashes.map(\.selectionID) == [entries[0].selectionID])
        #expect(session.canApply(entries[0]))
        #expect(session.canApply(entries[2]))
        #expect(!session.canApply(stashEntry(index: 1, id: context.hashA)))

        if case .apply(let dropped) = dropAction(kind: .stash, stash: entries[2], in: session) {
            #expect(dropped.selectionID == entries[2].selectionID)
        } else {
            Issue.record("预期解析为应用序号 2 的储藏")
        }

        if
            case .applyFile(_, let dropped) = dropAction(
                kind: .stashFile,
                stash: entries[0],
                path: "tracked.txt",
                in: session
            )
        {
            #expect(dropped.selectionID == entries[0].selectionID)
        } else {
            Issue.record("预期解析为应用序号 0 的文件")
        }

        #expect(dropAction(kind: .stashFile, stash: entries[2], path: "tracked.txt", in: session) == nil)

        // 切换到序号 2：单选与单文件拖放只认序号 2，拒绝序号 0 的文件载荷
        session.stashes.selectedIDs = [entries[2].selectionID]
        await untilFinished { session.stashes.activeTasks }

        #expect(session.stashes.selectedStash?.selectionID == entries[2].selectionID)
        #expect(session.stashes.selectedStashes.map(\.selectionID) == [entries[2].selectionID])

        if
            case .applyFile(_, let dropped) = dropAction(
                kind: .stashFile,
                stash: entries[2],
                path: "tracked.txt",
                in: session
            )
        {
            #expect(dropped.selectionID == entries[2].selectionID)
        } else {
            Issue.record("预期解析为应用序号 2 的文件")
        }

        #expect(dropAction(kind: .stashFile, stash: entries[0], path: "tracked.txt", in: session) == nil)
    }

    /// 分别删除序号 2、序号 0 以及同时删除序号 0 与 2 时，确认计数和实际留存条目严格对应所选序号。
    @Test("同哈希多条储藏按选中序号精确确认并删除")
    func duplicateHashDeletion() async throws {
        // 仅删除序号 2，保留序号 0（A）与 1（B）
        let dropTwo = try await openDuplicateStashSession()
        defer {
            dropTwo.session.close()
            try? FileManager.default.removeItem(at: dropTwo.directory)
        }

        dropTwo.session.stashes.selectedIDs = [dropTwo.session.stashes.entries[2].selectionID]
        #expect(try await deleteSelected(in: dropTwo.session) == 1)
        #expect(
            dropTwo.session.stashes.entries.map(\.selectionID) == [
                StashEntry.SelectionID(index: 0, id: dropTwo.hashA),
                StashEntry.SelectionID(index: 1, id: dropTwo.hashB),
            ]
        )

        // 仅删除序号 0，保留 B 与 A
        let dropZero = try await openDuplicateStashSession()
        defer {
            dropZero.session.close()
            try? FileManager.default.removeItem(at: dropZero.directory)
        }

        dropZero.session.stashes.selectedIDs = [dropZero.session.stashes.entries[0].selectionID]
        #expect(try await deleteSelected(in: dropZero.session) == 1)
        #expect(
            dropZero.session.stashes.entries.map(\.selectionID) == [
                StashEntry.SelectionID(index: 0, id: dropZero.hashB),
                StashEntry.SelectionID(index: 1, id: dropZero.hashA),
            ]
        )

        // 同时选中序号 0 与 2：确认数量为 2，删除后只剩 B
        let dropBoth = try await openDuplicateStashSession()
        defer {
            dropBoth.session.close()
            try? FileManager.default.removeItem(at: dropBoth.directory)
        }

        let selectedBoth = [
            dropBoth.session.stashes.entries[0].selectionID,
            dropBoth.session.stashes.entries[2].selectionID,
        ]
        dropBoth.session.stashes.selectedIDs = Set(selectedBoth)
        #expect(dropBoth.session.stashes.selectedStash == nil)
        #expect(dropBoth.session.stashes.selectedStashes.map(\.selectionID) == selectedBoth)
        #expect(try await deleteSelected(in: dropBoth.session) == 2)
        #expect(
            dropBoth.session.stashes.entries.map(\.selectionID) == [
                StashEntry.SelectionID(index: 0, id: dropBoth.hashB),
            ]
        )
    }

    /// 列表刷新引起序号整体平移或局部删除时，保留项迁移到新序号，已删除项按原位置回退。
    @Test("储藏列表刷新后按序号差分迁移选择")
    func selectionMigrationAfterRefresh() {
        let idZeroA = StashEntry.SelectionID(index: 0, id: "A")
        let idTwoA = StashEntry.SelectionID(index: 2, id: "A")
        let idOneB = StashEntry.SelectionID(index: 1, id: "B")
        let previous = [
            stashEntry(index: 0, id: "A"),
            stashEntry(index: 1, id: "B"),
            stashEntry(index: 2, id: "A"),
        ]

        // 顶部新增 C：2:A 迁移到 3:A，{0:A, 2:A} 迁移到 {1:A, 3:A}
        let addedTop = [
            stashEntry(index: 0, id: "C"),
            stashEntry(index: 1, id: "A"),
            stashEntry(index: 2, id: "B"),
            stashEntry(index: 3, id: "A"),
        ]
        #expect(
            RepositoryStashState.selection(after: [idTwoA], previous: previous, current: addedTop)
                == [StashEntry.SelectionID(index: 3, id: "A")]
        )
        #expect(
            RepositoryStashState.selection(after: [idZeroA, idTwoA], previous: previous, current: addedTop)
                == [StashEntry.SelectionID(index: 1, id: "A"), StashEntry.SelectionID(index: 3, id: "A")]
        )

        // 删除 0:A：原选中 0:A 回退到 0:B，原选中 2:A 保留为 1:A
        let droppedFirst = [
            stashEntry(index: 0, id: "B"),
            stashEntry(index: 1, id: "A"),
        ]
        #expect(
            RepositoryStashState.selection(after: [idZeroA], previous: previous, current: droppedFirst)
                == [StashEntry.SelectionID(index: 0, id: "B")]
        )
        #expect(
            RepositoryStashState.selection(after: [idTwoA], previous: previous, current: droppedFirst)
                == [StashEntry.SelectionID(index: 1, id: "A")]
        )

        // 删除 2:A：原选中 2:A 回退到 1:B，原选中 0:A 保留为 0:A
        let droppedLast = [
            stashEntry(index: 0, id: "A"),
            stashEntry(index: 1, id: "B"),
        ]
        #expect(
            RepositoryStashState.selection(after: [idTwoA], previous: previous, current: droppedLast)
                == [idOneB]
        )
        #expect(
            RepositoryStashState.selection(after: [idZeroA], previous: previous, current: droppedLast)
                == [idZeroA]
        )

        // 删除 1:B：原选中 2:A 保留为 1:A
        let droppedMiddle = [
            stashEntry(index: 0, id: "A"),
            stashEntry(index: 1, id: "A"),
        ]
        #expect(
            RepositoryStashState.selection(after: [idTwoA], previous: previous, current: droppedMiddle)
                == [StashEntry.SelectionID(index: 1, id: "A")]
        )

        // 空列表清空选择；首次加载前已有匹配选择时直接保留
        #expect(RepositoryStashState.selection(after: [idZeroA], previous: previous, current: []).isEmpty)
        #expect(RepositoryStashState.selection(after: [idTwoA], previous: [], current: previous) == [idTwoA])
    }
}

// MARK: - Helpers

extension StashSessionTests {
    /// 带 main 与 feature 两个分支的隔离仓库：feature 多一个新文件，工作区干净。
    func makeRepository(at location: RepositoryLocation) async throws -> GitRunner {
        let runner = try await FileViewsTests.initializeRepository(at: location)
        let root = URL(fileURLWithPath: location.path)

        try Data("base\n".utf8).write(to: root.appending(path: "tracked.txt"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "root"])

        _ = try await runner.run(["switch", "-q", "-c", "feature"])
        try Data("feature\n".utf8).write(to: root.appending(path: "feature.txt"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "feature"])
        _ = try await runner.run(["switch", "-q", "main"])

        return runner
    }

    /// 打开一个已载入 `0:A`、`1:B`、`2:A` 储藏列表的独立临时会话。
    private func openDuplicateStashSession() async throws -> (
        directory: URL,
        session: RepositorySession,
        hashA: String,
        hashB: String
    ) {
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-stash-" + UUID().uuidString)

        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await makeRepository(at: location)
        let tracked = directory.appending(path: "tracked.txt")

        try Data("stash-a\n".utf8).write(to: tracked)
        _ = try await runner.run(["stash", "push", "-q", "-m", "Stash A"])
        let hashA = String(
            decoding: try await runner.run(["rev-parse", "stash@{0}"]),
            as: UTF8.self
        )
        .trimmingCharacters(in: .whitespacesAndNewlines)

        try Data("stash-b\n".utf8).write(to: tracked)
        _ = try await runner.run(["stash", "push", "-q", "-m", "Stash B"])
        let hashB = String(
            decoding: try await runner.run(["rev-parse", "stash@{0}"]),
            as: UTF8.self
        )
        .trimmingCharacters(in: .whitespacesAndNewlines)

        // 把较旧的储藏 A 再次登记到顶部，形成 0:A、1:B、2:A
        _ = try await runner.run(["stash", "store", "-q", "-m", "Stash A", hashA])

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        session.display(location)
        session.refresh()
        await session.waitForRefresh()
        await untilFinished { session.stashes.activeTasks }

        return (directory, session, hashA, hashB)
    }

    /// 触发删除当前选中储藏、核对并执行确认回调，等待删除与刷新完成后返回确认数量。
    private func deleteSelected(in session: RepositorySession) async throws -> Int {
        var confirmation: ConfirmationRequest? = nil
        session.onConfirm = { confirmation = $0 }

        session.deleteStashes(session.stashes.selectedStashes)

        let request = try #require(confirmation)

        guard case .deleteStashes(_, let count) = request.prompt else {
            Issue.record("预期发出删除储藏的确认请求")
            return 0
        }

        request.action()
        await session.writeTask?.value
        await session.waitForRefresh()
        await untilFinished { session.stashes.activeTasks }

        return count
    }

    /// 构造用于纯选择迁移测试的储藏条目。
    private func stashEntry(index: Int, id: String) -> StashEntry {
        StashEntry(
            index: index,
            id: id,
            parents: ["base"],
            date: Date(timeIntervalSince1970: 1_700_000_000),
            subject: "On main: \(id)"
        )
    }

    /// 构造储藏或储藏文件拖放到工作区的动作。
    private func dropAction(
        kind: RepositoryDragPayload.Kind,
        stash: StashEntry,
        path: String? = nil,
        in session: RepositorySession
    ) -> StashDropAction? {
        guard let repository = session.repository else {
            return nil
        }

        return StashDropAction(
            payload: RepositoryDragPayload(
                repository: repository,
                kind: kind,
                reference: stash.selectionID.dragReference,
                path: path
            ),
            destination: .workingCopy,
            alternate: false,
            session: session
        )
    }
}
