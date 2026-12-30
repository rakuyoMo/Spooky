import Darwin
import Foundation
import Synchronization
import Testing
import TestSupport

// MARK: - AppcastScriptTests + Gated Cancellation

extension AppcastScriptTests {
    /// 核对带闸门运行 `appcast.sh` 时，无论外层任务在回调阶段还是在竞速阶段被取消，
    /// 收尾阶段都会确定性等待子进程彻底退出并完成清理后再返回或抛出错误。
    func verifyGatedCancellationWaitsForProcessExit(in env: AppcastStubEnv) async throws {
        let stableApp = try env.makeApp(
            name: "gated-cancel-stable",
            arch: "arm64",
            version: "1.8.0",
            build: "24",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        )

        try await verifyGatedCancellationAfterArrival(in: env, stableApp: stableApp)
        try await verifyGatedCancellationDuringRace(in: env, stableApp: stableApp)
    }

    /// 核对到达 `sign_update` 闸门后在回调内取消外层任务（含正常返回与抛错两条路径）时，
    /// 均会等待子进程彻底退出后再返回真实结果或抛出原错误。
    private func verifyGatedCancellationAfterArrival(
        in env: AppcastStubEnv,
        stableApp: URL
    ) async throws {
        // 场景 1：回调内取消当前任务且不抛错，仍须等待脚本真实完成并返回退出码 0。
        let arrivedCancelOut = env.workRoot.appending(
            path: "out/gated-arrived-cancelled",
            directoryHint: .isDirectory
        )
        let observedArrivedPID = Mutex<Int32?>(nil)

        let arrivedOutcome = try await Task {
            try await env.runAppcastPausingAtSignUpdate([
                "--arch", "arm64",
                "--app", stableApp.path,
                "--output-dir", arrivedCancelOut.path,
            ]) { processID in
                observedArrivedPID.withLock { $0 = processID }
                withUnsafeCurrentTask { $0?.cancel() }
            }
        }.value

        let arrivedPID = try #require(observedArrivedPID.withLock { $0 })
        #expect(arrivedOutcome.arrivedAtSignUpdate)
        #expect(
            arrivedOutcome.status == 0,
            "回调内取消外层任务后仍应等待脚本真实完成并返回 0，实际为 \(arrivedOutcome.status)"
        )
        #expect(arrivedOutcome.stagingDirectoryPath != nil)
        #expect(!arrivedOutcome.stagingStillExists)
        #expect(
            isProcessExited(arrivedPID),
            "返回结果时 appcast.sh 子进程应已彻底退出"
        )
        #expect(
            FileManager.default.fileExists(
                atPath: arrivedCancelOut.appending(path: "Spooky-1.8.0-arm64.zip").path
            )
        )
        #expect(
            FileManager.default.fileExists(
                atPath: arrivedCancelOut.appending(path: "appcast.xml").path
            )
        )
        #expect(try hasNoTempArtifacts(in: arrivedCancelOut))

        // 场景 2：回调内同时取消当前任务并抛出错误，抛出原错误时子进程须已终止且未落盘。
        struct InjectedCallbackError: Error { }

        let arrivedThrowOut = env.workRoot.appending(
            path: "out/gated-arrived-cancelled-throw",
            directoryHint: .isDirectory
        )
        let observedThrowPID = Mutex<Int32?>(nil)

        let throwTaskResult = await Task {
            try await env.runAppcastPausingAtSignUpdate([
                "--arch", "arm64",
                "--app", stableApp.path,
                "--output-dir", arrivedThrowOut.path,
            ]) { processID in
                observedThrowPID.withLock { $0 = processID }
                withUnsafeCurrentTask { $0?.cancel() }
                throw InjectedCallbackError()
            }
        }.result

        switch throwTaskResult {
        case .success:
            Issue.record("回调抛出错误时不应返回成功结果")
        case .failure(let error):
            #expect(error is InjectedCallbackError)
        }

        let throwPID = try #require(observedThrowPID.withLock { $0 })
        #expect(
            isProcessExited(throwPID),
            "回调既取消又抛错返回时 appcast.sh 子进程应已彻底退出"
        )
        #expect(
            !FileManager.default.fileExists(
                atPath: arrivedThrowOut.appending(path: "appcast.xml").path
            )
        )
    }

    /// 核对在 `generate_appcast` 阶段（尚未到达 `sign_update`）取消外层任务时，
    /// 抛出 `CancellationError` 前须已发送 `SIGTERM` 并等待子进程彻底退出、完成暂存目录清理。
    private func verifyGatedCancellationDuringRace(
        in env: AppcastStubEnv,
        stableApp: URL
    ) async throws {
        let raceCancelOut = env.workRoot.appending(
            path: "out/gated-race-cancelled",
            directoryHint: .isDirectory
        )
        let generateGateDir = env.root.appending(
            path: "generate-cancel-gate-\(UUID().uuidString)",
            directoryHint: .isDirectory
        )
        try FileManager.default.createDirectory(at: generateGateDir, withIntermediateDirectories: true)

        let generateGate = try ProcessGate(in: generateGateDir, name: "generate-appcast")
        let stagingRecord = generateGateDir.appending(path: "staging-dir.txt")
        let pidRecord = generateGateDir.appending(path: "appcast-pid.txt")

        let cancelledTask = Task {
            try await env.runAppcastPausingAtSignUpdate(
                [
                    "--arch", "arm64",
                    "--app", stableApp.path,
                    "--output-dir", raceCancelOut.path,
                ],
                extraEnvironment: [
                    "STUB_GENERATE_APPCAST_GATE": generateGate.command,
                    "STUB_GENERATE_APPCAST_STAGING_RECORD": stagingRecord.path,
                    "STUB_GENERATE_APPCAST_PID_RECORD": pidRecord.path,
                ]
            )
        }

        var gateReleased = false

        defer {
            cancelledTask.cancel()

            if !gateReleased {
                generateGate.release()
            }
        }

        // 等到 generate_appcast 报到，确保暂存目录已创建且进程正处于竞速阶段。
        await generateGate.arrival()

        let stagingPath = try String(contentsOf: stagingRecord, encoding: .utf8)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let pidText = try String(contentsOf: pidRecord, encoding: .utf8)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let racePID = try #require(Int32(pidText))

        #expect(FileManager.default.fileExists(atPath: stagingPath))
        #expect(kill(racePID, 0) == 0)

        // 先同步取消外层任务使竞速分支进入取消路径，再放行 generate_appcast 以便 SIGTERM 触发清理退出。
        cancelledTask.cancel()
        generateGate.release()
        gateReleased = true

        let cancelResult = await cancelledTask.result

        switch cancelResult {
        case .success:
            Issue.record("外层任务在竞速期取消时应抛出 CancellationError")
        case .failure(let error):
            #expect(error is CancellationError)
        }

        #expect(
            isProcessExited(racePID),
            "竞速期取消抛出 CancellationError 时 appcast.sh 子进程应已彻底退出"
        )
        #expect(
            !FileManager.default.fileExists(atPath: stagingPath),
            "竞速期取消抛出 CancellationError 时暂存目录应已被 TERM trap 清理"
        )
        #expect(
            !FileManager.default.fileExists(
                atPath: raceCancelOut.appending(path: "Spooky-1.8.0-arm64.zip").path
            )
        )
        #expect(
            !FileManager.default.fileExists(
                atPath: raceCancelOut.appending(path: "appcast.xml").path
            )
        )
    }

    /// 紧邻 `kill(pid, 0)` 立即捕获 `errno`，避免宏展开跨越运行时调用污染线程局部错误码。
    private func isProcessExited(_ pid: Int32) -> Bool {
        let status = kill(pid, 0)
        let capturedErrno = errno
        return status != 0 && capturedErrno == ESRCH
    }
}
