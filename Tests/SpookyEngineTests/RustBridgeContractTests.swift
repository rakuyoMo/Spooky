import Foundation
import SpookyDomain
import SpookyServices
import Testing

// MARK: - RustBridgeContractTests

/// 验证各 Rust FFI 薄桥接引擎（活动引擎、无头撤销、写队列）的端到端契约。
@Suite("Rust 桥接引擎契约")
@MainActor
struct RustBridgeContractTests {
    /// 验证活动条目的等待结束、切换运行态、移除与侧边栏筛选经 Rust 往返保持一致。
    @Test("活动引擎等待、运行与侧边栏筛选")
    func activityLifecycleAndSidebarFilter() {
        let engine = CoreEngine()
        defer { engine.close() }

        let repo = RepositoryLocation.local(path: "/tmp/activity-sidebar")
        let t0 = Date(timeIntervalSince1970: 1_700_000_000)

        let waitingRemoved = HeadlessActivityEntry(
            kind: .repository,
            repository: repo,
            operation: .workingCopy(.stage),
            started: t0,
            status: .waiting
        )
        let waitingCancelled = HeadlessActivityEntry(
            kind: .repository,
            repository: repo,
            operation: .workingCopy(.commit),
            started: t0,
            status: .waiting
        )
        let remoteRunning = HeadlessActivityEntry(
            kind: .remote,
            target: .fetch("origin"),
            repository: repo,
            operation: .sync(.fetch),
            started: t0,
            status: .waiting
        )

        engine.activities.insert(waitingRemoved)
        engine.activities.insert(waitingCancelled)
        engine.activities.insert(remoteRunning)

        #expect(engine.activities.remove(waitingRemoved.id))
        engine.activities.finishWaiting(waitingCancelled.id, status: .cancelled, ended: t0.addingTimeInterval(1))
        engine.activities.markRunning(remoteRunning.id, started: t0.addingTimeInterval(2))

        let sidebar = engine.activities.sidebarItemIDs(in: repo, now: t0.addingTimeInterval(2.5))
        #expect(sidebar == [remoteRunning.id, waitingCancelled.id])

        // 超过 4 秒留存窗口后，等待阶段结束的条目不再出现在侧边栏，进行中的 Remote 条目仍保留
        let afterLinger = engine.activities.sidebarItemIDs(in: repo, now: t0.addingTimeInterval(6))
        #expect(afterLinger == [remoteRunning.id])
    }

    /// 验证复杂操作描述符零 JSON 往返、分步撤销与仓库状态粗略核对经 Rust 引擎一致工作。
    @Test("无头撤销引擎、分步记录与状态粗略核对")
    func headlessUndoAndStateResembles() {
        let engine = CoreEngine()
        defer { engine.close() }

        let repo = RepositoryLocation.remote(host: "srv", path: "/srv/undo")
        let handle = engine.openRepositoryHandle()
        handle.open(repo)
        #expect(!handle.canWrite)

        handle.updateConnectionState(.connected)
        #expect(handle.canWrite)
        #expect(handle.canWriteFiles)
        #expect(handle.canToggleStaging)

        let head = String(repeating: "a", count: 40)
        let status = WorkingCopyStatus(
            branch: BranchStatus(head: "main", oid: head),
            entries: [
                StatusEntry(kind: .tracked, path: "Sources/App.swift", unstaged: .modified),
                StatusEntry(kind: .untracked, path: "Logs/"),
            ]
        )
        let expected = RepositoryState(
            headBranch: "refs/heads/main",
            head: head,
            references: ["refs/heads/main": head],
            peeledReferences: ["refs/heads/main": head],
            branchSettings: [],
            stashes: [],
            index: String(repeating: "b", count: 40),
            worktree: String(repeating: "c", count: 40),
            entries: [
                StatusEntry(kind: .tracked, path: "Sources/App.swift", unstaged: .modified),
                StatusEntry(kind: .untracked, path: "Logs/today.txt"),
            ]
        )

        #expect(expected.resembles(status: status, references: ["refs/heads/main": head], stashes: []))
        #expect(!expected.resembles(
            status: status,
            references: ["refs/heads/main": String(repeating: "d", count: 40)],
            stashes: nil
        ))

        let nestedOp = OperationDescriptor.undo(
            .redo(
                .hosting(
                    .pullRequest(
                        .edit(instance: .github, reference: "#42"),
                        service: .github
                    )
                )
            )
        )
        let steps = HeadlessUndoSteps()
        steps.recordMark(.workingCopy(.stage), state: expected, trashedCount: 1)
        steps.rename(nestedOp)
        #expect(steps.marks().count == 1)
        #expect(steps.resolvedOperation(default: .workingCopy(.commit)) == nestedOp)

        let undoEngine = engine.undoHistory(for: repo)
        let entry = HeadlessUndoEntry(
            operation: nestedOp,
            kind: .inverse(
                callbackID: 7,
                target: .push("origin"),
                abortedOperation: .merge,
                afterUndo: .selectRemote("upstream", whenSelected: "origin"),
                afterRedo: nil,
                trashed: [TrashedItem(path: "/srv/undo/tmp.txt", location: "/tmp/trash/tmp.txt")]
            )
        )
        undoEngine.record(entry)
        #expect(undoEngine.undoEntries == [entry])

        let context = HeadlessUndoAvailabilityContext(
            isRemote: true,
            isConnected: true,
            inProgressOperation: .merge
        )
        #expect(undoEngine.menuState(redo: false, context: context) == .available(nestedOp))

        // 新建不可撤销记录后回收回调标识 7
        var droppedIDs: [UInt64] = []
        undoEngine.onDroppedCallbackIDs = { droppedIDs.append(contentsOf: $0) }
        undoEngine.recordIrreversible(.branch(.deleteRemote))
        #expect(droppedIDs == [7])
    }

    /// 验证写队列异步推进：前一项刷新闸门、轮次启动、询问挂起与恢复执行完整串行衔接。
    @Test("写队列异步轮次推进与询问挂起恢复")
    func writeQueueAsyncAdvanceAndPromptHold() async {
        let engine = CoreEngine()
        defer { engine.close() }

        let repo = RepositoryLocation.local(path: "/tmp/wq-advance")
        let handle = engine.openRepositoryHandle()
        handle.open(repo)

        let (refreshSignalStream, refreshSignal) = AsyncStream<Void>.makeStream()
        let (startedStream, startedSignal) = AsyncStream<String>.makeStream()

        let first = WriteQueueItem(
            location: repo,
            ownerID: handle.id,
            operation: .workingCopy(.commit),
            touchesWorkingCopy: true,
            waitForRefresh: {
                refreshSignal.yield()
            }
        )
        #expect(engine.writeQueue.begin(first))
        #expect(handle.isWorkingCopyLocked)
        #expect(!handle.canWriteFiles)

        let second = WriteQueueItem(
            location: repo,
            ownerID: handle.id,
            operation: .rewrite(.reset),
            touchesWorkingCopy: true,
            start: { _ in
                startedSignal.yield("asked")
                return false
            }
        )
        engine.writeQueue.enqueue(second)
        engine.writeQueue.finish(first)

        for await _ in refreshSignalStream {
            break
        }

        for await marker in startedStream {
            #expect(marker == "asked")
            break
        }

        // 返回 false 挂起询问期间，队列不计为正在执行但仍非空闲
        #expect(engine.writeQueue.executing(in: repo) == nil)
        #expect(!engine.writeQueue.isIdle(repo))
        #expect(engine.writeQueue.resume(second))
        #expect(engine.writeQueue.executing(in: repo) === second)

        engine.writeQueue.finish(second)
        #expect(engine.writeQueue.isIdle(repo))
    }
}
