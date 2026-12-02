import Foundation
import SpookyDomain
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - ActivityRowTests

/// Activity 列表的行：标题、右上角的时间、最后一行的文字、行首图标，以及 Remote 页进行中的进度条。
@MainActor
struct ActivityRowTests {
    /// 测试记录所属的仓库。
    private let location = RepositoryLocation.local(path: "/tmp/Alpha")

    /// 测试记录的开始时间。
    private let started = Date(timeIntervalSince1970: 1_700_000_000)

    /// Remote 页的标题随状态变化：进行中写进行时加远端名，拉取与推送再接 refspec，完成换成过去时；
    /// 失败与取消在进行时的写法后面接 failed、cancelled，用户由此看出操作停在了哪个远端的哪个分支。
    /// 没有单一远端的只写动词；较早保存、没有方向的记录与其余两页写操作名称。
    /// 行首图标：Remote 页按传输方向显示，失败或取消的用警告图标；Repository 与 Service 页是文件夹与账号，只有失败的用警告图标。
    /// 侧边栏底部的活动区共用按方向取的图标，失败与取消不换，结束的行仍看得出是哪种传输。
    @Test("标题与行首图标")
    func titleAndIcons() {
        let fetch = RepositoryActivity(
            kind: .remote,
            repository: location,
            operation: .sync(.quickFetch),
            target: .fetch("origin")
        )
        let fetching = AppLocalization.text("activity.fetchingNamed", "origin")
        #expect(fetch.displayTitle == fetching)

        fetch.status = .finished
        #expect(fetch.displayTitle == AppLocalization.text("activity.fetchedNamed", "origin"))

        // 失败与取消接在进行时的写法后面
        fetch.status = .failed
        #expect(fetch.displayTitle == AppLocalization.text("activity.titleFailed", fetching))

        let push = RepositoryActivity(
            kind: .remote,
            repository: location,
            operation: .sync(.push),
            target: .push("fork", refspec: "refs/heads/main:refs/heads/main")
        )
        push.status = .cancelled

        let pushing = AppLocalization.text("activity.pushingNamed", "fork refs/heads/main:refs/heads/main")
        #expect(push.displayTitle == AppLocalization.text("activity.titleCancelled", pushing))

        // 同步里的拉取在获取与拉取两步都是进行时，远端名后接远端分支
        let sync = RepositoryActivity(
            kind: .remote,
            repository: location,
            operation: .sync(.sync),
            target: .pull("origin", refspec: "refs/heads/main")
        )
        sync.status = .syncStep(.fetch)
        #expect(sync.displayTitle == AppLocalization.text("activity.pullingNamed", "origin refs/heads/main"))

        // 获取全部远端时没有单一的远端名，只写动词
        let all = RepositoryActivity(
            kind: .remote,
            repository: location,
            operation: .sync(.autoFetch),
            target: .fetch(nil)
        )
        all.status = .finished
        #expect(all.displayTitle == AppLocalization.text("activity.fetched"))

        // 没有方向的旧 Remote 记录与 Repository 页写操作名称
        let old = RepositoryActivity(kind: .remote, repository: location, operation: .sync(.fetch))
        #expect(old.displayTitle == OperationLocalizer.title(of: .sync(.fetch)))

        let checkout = RepositoryActivity(
            kind: .repository,
            repository: location,
            operation: .branch(.checkoutNamed("main"))
        )
        #expect(checkout.displayTitle == OperationLocalizer.title(of: .branch(.checkoutNamed("main"))))

        // 各页的行首图标
        expectTransferIcons()
        expectFolderIcons()
    }

    /// Remote 页进行中的行写 In Progress…，结束后换成开始的日期，今天与昨天写作相对的说法、更早的写完整日期，都不写时间；
    /// 其余两页写两位小数的耗时，进行中的算到当前时间。
    /// 最后一行写日志的最后一个非空行，行首的空白原样保留：stderr 有内容时取它的，否则取 stdout 的；
    /// 获取的结果行是给程序读的，不取它；没有日志时写状态，同步进行中是步骤名。
    @Test("右上角的时间与最后一行的文字")
    func cornerAndStatus() {
        let now = Date()
        let fetch = RepositoryActivity(
            kind: .remote,
            repository: location,
            operation: .sync(.fetch),
            started: now,
            target: .fetch("origin")
        )
        #expect(ActivityRow(activity: fetch).corner(now: now) == AppLocalization.text("activity.inProgress"))

        // 结束后按开始的日期写，与系统的相对日期写法相同
        let relative = DateFormatter()
        relative.dateStyle = .long
        relative.timeStyle = .none
        relative.doesRelativeDateFormatting = true

        let absolute = DateFormatter()
        absolute.dateStyle = .long
        absolute.timeStyle = .none

        fetch.status = .finished
        #expect(ActivityRow(activity: fetch).corner(now: now) == relative.string(from: now))
        #expect(ActivityRow(activity: fetch).corner(now: now) != absolute.string(from: now))

        let old = RepositoryActivity(
            kind: .remote,
            repository: location,
            operation: .sync(.push),
            started: started,
            target: .push("origin")
        )
        old.status = .failed
        #expect(ActivityRow(activity: old).corner(now: now) == absolute.string(from: started))

        // Repository 与 Service 页：进行中的算到当前时间，结束的写开始到结束
        for kind in [ActivityKind.repository, .service] {
            let activity = RepositoryActivity(
                kind: kind,
                repository: location,
                operation: .settings(.write),
                started: started
            )
            #expect(ActivityRow(activity: activity).corner(now: started.addingTimeInterval(1.5)) == elapsed(1.5))

            activity.status = .finished
            activity.ended = started.addingTimeInterval(0.034)
            #expect(ActivityRow(activity: activity).corner(now: now) == elapsed(0.034))
        }

        // 最后一行取 stderr 的最后一个非空行
        let push = RepositoryActivity(
            kind: .remote,
            repository: location,
            operation: .sync(.push),
            target: .push("origin")
        )
        push.append(.standardOutput(Data("ignored\n".utf8)))
        push.append(.standardError(Data("To /tmp/remote.git\n   1a2b3c4..5d6e7f8  main -> main\n  \n".utf8)))
        push.status = .finished
        #expect(ActivityRow(activity: push).status == "   1a2b3c4..5d6e7f8  main -> main")

        // 读取记录的一行结果写在 stdout
        let read = RepositoryActivity(kind: .repository, repository: location, operation: .read(.branches))
        read.append(.standardOutput(Data("0 updated, 1 added, 0 deleted".utf8)))
        read.status = .finished
        #expect(ActivityRow(activity: read).status == "0 updated, 1 added, 0 deleted")

        // 拉取先获取：没有新对象时只有 stdout 里写入 FETCH_HEAD 的结果行，它不当作最后一行；合并的输出出来后取合并的
        let pull = RepositoryActivity(
            kind: .remote,
            repository: location,
            operation: .sync(.pull),
            target: .pull("origin")
        )
        let fetched = "* 0000000000000000000000000000000000000000 c8a777c131f337e27e21501bbb5d5946ae7133f3 FETCH_HEAD\n"
        pull.append(.standardOutput(Data(fetched.utf8)))
        #expect(ActivityRow(activity: pull).status == AppLocalization.text("activity.running"))

        pull.append(.standardOutput(Data("Already up to date.\n".utf8)))
        #expect(ActivityRow(activity: pull).status == "Already up to date.")
        #expect(pull.log == fetched + "Already up to date.\n")

        // 没有日志：进行中、同步的步骤、结束
        let sync = RepositoryActivity(repository: location, operation: .sync(.sync), target: .pull("origin"))
        #expect(ActivityRow(activity: sync).status == AppLocalization.text("activity.running"))

        sync.status = .syncStep(.push)
        #expect(ActivityRow(activity: sync).status == AppLocalization.text("sync.step.push"))

        let request = RepositoryActivity(kind: .service, repository: nil, operation: .hosting(.verifyAccount))
        request.status = .finished
        #expect(ActivityRow(activity: request).status == AppLocalization.text("activity.finished"))
    }

    /// 进度是几个阶段的平均：推送以外的操作算 Compressing、Receiving、Resolving、Unpacking 四个阶段，没出现过的算 0，
    /// 各阶段取回车刷新后最新的百分比；跨块的行拼成整行再认，不是这些阶段的输出与 stdout 不改动已有的值。
    @Test("进度条的进度")
    func progress() {
        let fetch = RepositoryActivity(
            kind: .remote,
            repository: location,
            operation: .sync(.fetch),
            target: .fetch("origin")
        )
        #expect(fetch.progress == nil)

        // 只有数量的阶段与 Counting 不算进度
        fetch.append(.standardError(Data("remote: Enumerating objects: 12, done.\n".utf8)))
        fetch.append(.standardError(Data("remote: Counting objects:  50% (6/12)\r".utf8)))
        #expect(fetch.progress == nil)

        // 一块里刷新几次，取最新的；四个阶段只出现了一个
        let compressed = "remote: Compressing objects:  50% (3/6)\rremote: Compressing objects: 100% (6/6), done.\n"
        fetch.append(.standardError(Data(compressed.utf8)))
        #expect(fetch.progress == 0.25)

        // 下一个阶段的一行拆在两块里
        fetch.append(.standardError(Data("Receiving objects:  5".utf8)))
        #expect(fetch.progress == 0.25)

        fetch.append(.standardError(Data("0% (6/12)".utf8)))
        #expect(fetch.progress == 0.375)

        let received = "\rReceiving objects: 100% (12/12), done.\nResolving deltas: 100% (2/2), done.\n"
        fetch.append(.standardError(Data(received.utf8)))
        #expect(fetch.progress == 0.75)

        fetch.append(.standardError(Data("From /tmp/origin\n * [new branch]      main       -> origin/main\n".utf8)))
        #expect(fetch.progress == 0.75)

        fetch.append(.standardOutput(Data("Unpacking objects: 100% (12/12)\n".utf8)))
        #expect(fetch.progress == 0.75)
        #expect(ActivityRow(activity: fetch).status == " * [new branch]      main       -> origin/main")

        // 推送算 Compressing、Writing、Unpacking 三个阶段
        let push = RepositoryActivity(
            kind: .remote,
            repository: location,
            operation: .sync(.push),
            target: .push("origin")
        )
        let writing = "Compressing objects: 100% (2/2), done.\nWriting objects:  50% (1/2)\r"
        push.append(.standardError(Data(writing.utf8)))
        #expect(push.progress == 0.5)
    }

    /// 等待中的记录还没开始，右上角不计时、空着，最后一行写 Waiting；开始执行后从开始执行的时刻计时，不算排队的时间。
    @Test("等待中的记录")
    func waiting() {
        let activities = RepositoryActivities()
        let push = RepositoryActivity(repository: location, operation: .sync(.push), target: .push("origin"))
        let checkout = RepositoryActivity(
            repository: location,
            operation: .branch(.checkoutNamed("main")),
            target: nil
        )

        for activity in [push, checkout] {
            activity.status = .waiting
            activities.insert(activity)

            #expect(ActivityRow(activity: activity).corner(now: activity.started.addingTimeInterval(5)).isEmpty)
            #expect(ActivityRow(activity: activity).status == AppLocalization.text("activity.waiting"))
        }

        // 早就排进队列，轮到时接着用这条记录，从轮到的时刻开始计时
        checkout.started = started

        _ = WriteActivity(
            activities: activities,
            repository: location,
            operation: .branch(.checkoutNamed("main")),
            target: nil,
            waiting: checkout
        )

        #expect(checkout.started > started)
        #expect(ActivityRow(activity: checkout).corner(now: checkout.started.addingTimeInterval(1.5)) == elapsed(1.5))
    }

    /// 两位小数、按系统地区数字格式的耗时。
    private func elapsed(_ seconds: TimeInterval) -> String {
        AppLocalization.text("activity.elapsed", seconds.formatted(.number.precision(.fractionLength(2))))
    }

    /// 核对 Remote 页各传输方向的行首图标与侧边栏底部的图标；较早保存、没有方向的记录与拉取同用一个图标。
    private func expectTransferIcons() {
        let warning = ActivityIcon.symbol("exclamationmark.triangle.fill")
        let transfers: [(ActivityTransfer?, ActivityIcon)] = [
            (.fetch, .transfer(.fetch)),
            (.pull, .transfer(.pull)),
            (.push, .transfer(.push)),
            (nil, .transfer(.pull)),
        ]

        for (transfer, icon) in transfers {
            let target = transfer.map { ActivityTarget(transfer: $0, remote: "origin", refspec: nil) }
            let activity = RepositoryActivity(
                kind: .remote,
                repository: location,
                operation: .sync(.fetch),
                target: target
            )
            #expect(ActivityRow(activity: activity).leadingIcon == icon)
            #expect(activity.transferIcon == icon)

            activity.status = .cancelled
            #expect(ActivityRow(activity: activity).leadingIcon == warning)

            activity.status = .failed
            #expect(ActivityRow(activity: activity).leadingIcon == warning)

            activity.status = .skipped
            #expect(ActivityRow(activity: activity).leadingIcon == warning)

            // 侧边栏底部的活动区按方向取图标，失败与取消不换
            #expect(activity.transferIcon == icon)
        }
    }

    /// 核对 Repository 与 Service 页的行首图标：取消时不换，失败时换成警告图标。
    private func expectFolderIcons() {
        let warning = ActivityIcon.symbol("exclamationmark.triangle.fill")
        let folders: [(ActivityKind, ActivityIcon)] = [
            (.repository, .symbol("folder")),
            (.service, .symbol("person.crop.circle")),
        ]

        for (kind, icon) in folders {
            let activity = RepositoryActivity(kind: kind, repository: location, operation: .settings(.write))

            activity.status = .cancelled
            #expect(ActivityRow(activity: activity).leadingIcon == icon)

            activity.status = .failed
            #expect(ActivityRow(activity: activity).leadingIcon == warning)
        }
    }
}
