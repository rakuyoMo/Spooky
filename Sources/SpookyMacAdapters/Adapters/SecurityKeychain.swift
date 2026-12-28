import Foundation
import Security
import SpookyDomain
import Synchronization

// MARK: - SecurityKeychain

/// 钥匙串里按服务名与账户名存取的密码条目，经系统的 `security` 命令读写。
///
/// 钥匙串只让创建条目的程序不经确认地读它，按代码签名辨认；Spooky 的签名每个版本都不同，
/// 条目由 `security` 创建与读取，换了版本也不用再输钥匙串密码。
///
/// - 内容存成 UTF-8 的 Base64：`security` 读出带非 ASCII 字符的内容时会改写成十六进制
/// - 存下的条目带创建者代码 ``creator``；没有它的是旧版本在本进程里存的条目，读到时重新存一遍
/// - 读过的条目留在内存里，之后的读取不再启动进程
public final class SecurityKeychain: SecretStorePort, Sendable {
    /// App 共用的钥匙串：条目在默认钥匙串里。
    public static let shared = SecurityKeychain()

    /// 进程级钥匙串操作互斥锁，串行化读、写、非覆盖写入与条件删除，消除同进程并发 TOCTOU。
    private static let operationLock = Mutex<Void>(())

    /// 条目所在钥匙串文件的路径；nil 表示默认钥匙串。
    private let keychain: String?

    /// 用于读写钥匙串的命令行程序路径，默认指向系统 `/usr/bin/security`。
    private let program: URL

    /// 读过与存过的条目，值为 nil 的是确认过不存在的条目。
    private let cache = Mutex<[Entry: String?]>([:])

    /// 创建钥匙串。
    ///
    /// - Parameter keychain: 条目所在钥匙串文件的路径，测试传入临时钥匙串；nil 表示默认钥匙串。
    public convenience init(keychain: String? = nil) {
        self.init(keychain: keychain, program: URL(filePath: "/usr/bin/security"))
    }

    /// 创建绑定指定 `security` 可执行文件的钥匙串实例，供包内测试注入确定性故障。
    ///
    /// - Parameters:
    ///   - keychain: 条目所在钥匙串文件的路径；nil 表示默认钥匙串。
    ///   - program: 替代 `/usr/bin/security` 的可执行文件路径。
    package init(keychain: String? = nil, program: URL) {
        self.keychain = keychain
        self.program = program
    }

    /// 读出条目的内容；没有这个条目或读不出时为 nil。
    public func password(service: String, account: String) -> String? {
        try? readPassword(service: service, account: account)
    }

    /// 读出条目的内容；仅当系统确认条目不存在时写入负缓存并返回 nil，其它退出码或解码失败抛出 ``KeychainError`` 且绝不写入负缓存。
    public func readPassword(service: String, account: String) throws -> String? {
        try Self.withOperationLock {
            try readPasswordLocked(service: service, account: account)
        }
    }

    /// 存下条目；同一服务名与账户名已有条目时换掉它。
    public func setPassword(_ password: String, service: String, account: String) throws {
        try Self.withOperationLock {
            try setPasswordLocked(password, service: service, account: account)
        }
    }

    /// 仅当目标服务名与账户名尚不存在条目时原位新增；已存在任意条目时绝不覆盖并返回 `false`。
    public func setPasswordIfAbsent(
        _ password: String,
        service: String,
        account: String
    ) throws -> Bool {
        try Self.withOperationLock {
            try setPasswordIfAbsentLocked(password, service: service, account: account)
        }
    }

    /// 删除条目；没有这个条目时什么都不做。
    public func removePassword(service: String, account: String) {
        try? tryRemovePassword(service: service, account: account)
    }

    /// 删除条目；删除成功或确认条目不存在时更新负缓存，其它非零退出码清除该键缓存并抛出 ``KeychainError``。
    public func tryRemovePassword(service: String, account: String) throws {
        try Self.withOperationLock {
            try tryRemovePasswordLocked(service: service, account: account)
        }
    }

    /// 仅当系统钥匙串中当前条目的明文值与 `expectedPassword` 完全一致时才删除并返回 `true`。
    public func removePasswordIfMatching(
        _ expectedPassword: String,
        service: String,
        account: String
    ) throws -> Bool {
        try Self.withOperationLock {
            try removePasswordIfMatchingLocked(
                expectedPassword,
                service: service,
                account: account
            )
        }
    }

    /// 列举指定服务名下的全部账户名（去重排序）；`dump-keychain` 非零退出时抛出 ``KeychainError/exit(_:)``。
    public func listAccounts(service: String) throws -> [String] {
        try Self.withOperationLock {
            try listAccountsLocked(service: service)
        }
    }

    /// 把一个服务名下的全部条目换到另一个服务名下，账户名不变；目标服务名下该账户已有条目时绝不覆盖且保留源条目。
    public func moveItems(fromService source: String, toService destination: String) {
        Self.withOperationLock {
            moveItemsLocked(fromService: source, toService: destination)
        }
    }

    /// 使指定条目的进程内读取缓存失效，下次读取重新穿透查询系统钥匙串。
    public func invalidateCachedPassword(service: String, account: String) {
        Self.withOperationLock {
            invalidateCachedPasswordLocked(service: service, account: account)
        }
    }
}

// MARK: - Locked Operations

extension SecurityKeychain {
    /// 在进程级操作互斥锁内执行钥匙串操作。
    private static func withOperationLock<T>(_ body: () throws -> T) rethrows -> T {
        try operationLock.withLock { _ in
            try body()
        }
    }

    /// 在持有操作锁的前提下读取条目内容，必要时迁移旧版条目。
    private func readPasswordLocked(service: String, account: String) throws -> String? {
        let entry = Entry(service: service, account: account)

        if let cached = cache.withLock({ $0[entry] }) {
            return cached
        }

        // 先只读属性：不碰内容，钥匙串对哪个程序都不询问
        let found = run(["find-generic-password", "-s", service, "-a", account] + location)

        guard found.status == 0 else {
            if found.status == Self.notFoundStatus {
                cache.withLock { $0[entry] = .some(nil) }
                return nil
            }

            throw KeychainError.exit(found.status)
        }

        guard Self.items(in: found.output).first?.isManaged ?? false else {
            return try migratedPasswordLocked(of: entry)
        }

        let read = run(["find-generic-password", "-s", service, "-a", account, "-w"] + location)

        guard read.status == 0 else {
            if read.status == Self.notFoundStatus {
                cache.withLock { $0[entry] = .some(nil) }
                return nil
            }

            throw KeychainError.exit(read.status)
        }

        let encoded = String(decoding: read.output, as: UTF8.self).trimmingCharacters(in: .newlines)

        guard
            let data = Data(base64Encoded: encoded),
            let password = String(data: data, encoding: .utf8)
        else {
            throw KeychainError.unsupportedItem
        }

        cache.withLock { $0[entry] = password }
        return password
    }

    /// 在持有操作锁的前提下写入或替换条目。
    private func setPasswordLocked(_ password: String, service: String, account: String) throws {
        // 命令逐行读取：名称里的换行会被当成下一条命令
        guard !(service + account).unicodeScalars.contains(where: { $0.properties.generalCategory == .control }) else {
            throw KeychainError.unsupportedItem
        }

        let target = "-s " + Self.quoted(service) + " -a " + Self.quoted(account)
        let destination = keychain.map { " " + Self.quoted($0) } ?? ""
        let encoded = Data(password.utf8).base64EncodedString()

        // 已有的条目先删掉再新建：旧版本存的条目不信任 `security`，原地修改会让系统询问钥匙串密码
        let delete = "delete-generic-password " + target + destination
        let add = "add-generic-password " + target + " -c " + Self.creator + " -w " + Self.quoted(encoded) + destination

        // 超出上限的一行会被截成两条命令
        guard add.utf8.count <= Self.maximumLineLength else {
            throw KeychainError.unsupportedItem
        }

        let entry = Entry(service: service, account: account)

        // 内容经标准输入送进去，不出现在进程参数里；退出码是最后一条命令的结果
        let written = run(["-i"], input: delete + "\n" + add + "\n")

        guard written.status == 0 else {
            cache.withLock { $0[entry] = nil }
            throw KeychainError.exit(written.status)
        }

        cache.withLock { $0[entry] = password }
    }

    /// 在持有操作锁的前提下非覆盖新增条目。
    private func setPasswordIfAbsentLocked(
        _ password: String,
        service: String,
        account: String
    ) throws -> Bool {
        guard !(service + account).unicodeScalars.contains(where: { $0.properties.generalCategory == .control }) else {
            throw KeychainError.unsupportedItem
        }

        let target = "-s " + Self.quoted(service) + " -a " + Self.quoted(account)
        let destination = keychain.map { " " + Self.quoted($0) } ?? ""
        let encoded = Data(password.utf8).base64EncodedString()

        // 不带 `-U` 且不预先删除：依赖钥匙串自身对重复条目的原子拒绝（`errSecDuplicateItem`）防止并发覆盖。
        let add = "add-generic-password " + target + " -c " + Self.creator + " -w " + Self.quoted(encoded) + destination

        guard add.utf8.count <= Self.maximumLineLength else {
            throw KeychainError.unsupportedItem
        }

        let entry = Entry(service: service, account: account)
        let written = run(["-i"], input: add + "\n")

        if written.status == 0 {
            cache.withLock { $0[entry] = password }
            return true
        }

        if written.status == Self.duplicateItemStatus {
            cache.withLock { $0[entry] = nil }
            return false
        }

        cache.withLock { $0[entry] = nil }
        throw KeychainError.exit(written.status)
    }

    /// 在持有操作锁的前提下删除条目。
    private func tryRemovePasswordLocked(service: String, account: String) throws {
        let entry = Entry(service: service, account: account)
        let deleted = run(["delete-generic-password", "-s", service, "-a", account] + location)

        if deleted.status == 0 || deleted.status == Self.notFoundStatus {
            cache.withLock { $0[entry] = .some(nil) }
            return
        }

        cache.withLock { $0[entry] = nil }
        throw KeychainError.exit(deleted.status)
    }

    /// 在持有操作锁的前提下穿透缓存核对明文并条件删除，杜绝同进程并发 TOCTOU。
    private func removePasswordIfMatchingLocked(
        _ expectedPassword: String,
        service: String,
        account: String
    ) throws -> Bool {
        // 每次条件删除前强制穿透本地缓存，防止旧缓存掩盖并发轮换的新凭据。
        invalidateCachedPasswordLocked(service: service, account: account)

        guard try readPasswordLocked(service: service, account: account) == expectedPassword else {
            return false
        }

        let entry = Entry(service: service, account: account)
        let deleted = run(["delete-generic-password", "-s", service, "-a", account] + location)

        if deleted.status == 0 {
            cache.withLock { $0[entry] = .some(nil) }
            return true
        }

        if deleted.status == Self.notFoundStatus {
            cache.withLock { $0[entry] = .some(nil) }
            return false
        }

        cache.withLock { $0[entry] = nil }
        throw KeychainError.exit(deleted.status)
    }

    /// 在持有操作锁的前提下枚举指定服务名下的全部账户。
    private func listAccountsLocked(service: String) throws -> [String] {
        let listed = run(["dump-keychain"] + location)

        guard listed.status == 0 else {
            throw KeychainError.exit(listed.status)
        }

        let accounts = Self.items(in: listed.output)
            .filter { $0.service == service }
            .compactMap(\.account)

        return Array(Set(accounts)).sorted()
    }

    /// 在持有操作锁的前提下按服务名防覆盖迁移条目。
    private func moveItemsLocked(fromService source: String, toService destination: String) {
        guard source != destination else {
            return
        }

        let listed = run(["dump-keychain"] + location)

        guard listed.status == 0 else {
            return
        }

        for item in Self.items(in: listed.output) where item.service == source {
            guard let account = item.account else {
                continue
            }

            // 目标服务名下已存在该账户凭据（或无法确认目标状态）时跳过，绝不覆盖目标已有数据。
            invalidateCachedPasswordLocked(service: destination, account: account)

            do {
                if try readPasswordLocked(service: destination, account: account) != nil {
                    continue
                }
            } catch {
                continue
            }

            // 迁移前使源服务条目的进程内缓存失效，避免先前负缓存掩盖其他实例后续写入的新条目。
            invalidateCachedPasswordLocked(service: source, account: account)

            guard let password = try? readPasswordLocked(service: source, account: account) else {
                continue
            }

            // 新服务名下存好了才删原来的条目
            guard (try? setPasswordLocked(password, service: destination, account: account)) != nil else {
                continue
            }

            try? tryRemovePasswordLocked(service: source, account: account)
        }
    }

    /// 在持有操作锁的前提下使指定条目的缓存失效。
    private func invalidateCachedPasswordLocked(service: String, account: String) {
        let entry = Entry(service: service, account: account)
        cache.withLock { _ = $0.removeValue(forKey: entry) }
    }
}

// MARK: - Private

extension SecurityKeychain {
    /// 一个条目的服务名与账户名。
    private struct Entry: Hashable {
        /// 服务名。
        let service: String

        /// 账户名。
        let account: String
    }

    /// `security` 列出的一个条目的属性。
    private struct Item {
        /// 服务名。
        var service: String? = nil

        /// 账户名。
        var account: String? = nil

        /// 是否带创建者代码 ``creator``。
        var isManaged = false
    }

    /// `security` 存下的条目带的创建者代码，四个字符。
    private static let creator = "spky"

    /// `security` 找不到条目时的退出码：`errSecItemNotFound` 的低 8 位。
    private static let notFoundStatus: Int32 = 44

    /// `security` 新增重复条目时的退出码：`errSecDuplicateItem` 的低 8 位。
    private static let duplicateItemStatus: Int32 = 45

    /// `security` 从标准输入读命令时，一行最多的字节数。
    private static let maximumLineLength = 4096

    /// 命令末尾指明钥匙串的参数；默认钥匙串不用写。
    private var location: [String] {
        keychain.map { [$0] } ?? []
    }

    /// 旧版本在本进程里存的条目：读出内容，再由 `security` 重新存一遍；严格区分条目缺失与其它 `OSStatus` 错误。
    private func migratedPasswordLocked(of entry: Entry) throws -> String? {
        guard keychain == nil else {
            return nil
        }

        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: entry.service,
            kSecAttrAccount as String: entry.account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]

        var value: CFTypeRef? = nil
        let status = SecItemCopyMatching(query as CFDictionary, &value)

        if status == errSecItemNotFound {
            cache.withLock { $0[entry] = .some(nil) }
            return nil
        }

        guard status == errSecSuccess else {
            throw KeychainError.exit(status)
        }

        guard
            let data = value as? Data,
            let password = String(data: data, encoding: .utf8)
        else {
            throw KeychainError.unsupportedItem
        }

        // 重新存不成时条目保持原样，下次读取再试；这一次照常交回内容
        try? setPasswordLocked(password, service: entry.service, account: entry.account)

        cache.withLock { $0[entry] = password }
        return password
    }

    /// 执行一次 `security`，等它退出。
    private func run(_ arguments: [String], input: String? = nil) -> (status: Int32, output: Data) {
        let process = Process()
        process.executableURL = program
        process.arguments = arguments
        process.standardError = FileHandle.nullDevice

        let output = Pipe()
        process.standardOutput = output

        if let input {
            // 启动前把命令写进管道并关掉写入端：命令远小于管道的缓冲区，进程提前退出时也没有写到一半的管道
            let pipe = Pipe()
            try? pipe.fileHandleForWriting.write(contentsOf: Data(input.utf8))
            try? pipe.fileHandleForWriting.close()
            process.standardInput = pipe
        } else {
            process.standardInput = FileHandle.nullDevice
        }

        // 不用 `waitUntilExit()` 等退出：它在主线程上会转动 run loop，别的主线程任务会插进这次读写中间
        let exited = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in exited.signal() }

        do {
            try process.run()
        } catch {
            return (-1, Data())
        }

        let data = output.fileHandleForReading.readDataToEndOfFile()
        exited.wait()

        return (process.terminationStatus, data)
    }
}

// MARK: - Helpers

extension SecurityKeychain {
    /// 读出 `find-generic-password` 与 `dump-keychain` 列出的条目：每个条目以 `keychain:` 一行开头，属性各占一行。
    private static func items(in output: Data) -> [Item] {
        var items: [Item] = []

        for line in String(decoding: output, as: UTF8.self).split(separator: "\n") {
            if line.hasPrefix("keychain: ") {
                items.append(Item())
                continue
            }

            guard !items.isEmpty, let separator = line.firstIndex(of: "=") else {
                continue
            }

            let value = line[line.index(after: separator)...]

            switch line[..<separator].trimmingCharacters(in: .whitespaces) {
            case "\"svce\"<blob>":
                items[items.count - 1].service = text(of: value)

            case "\"acct\"<blob>":
                items[items.count - 1].account = text(of: value)

            case "\"crtr\"<uint32>":
                items[items.count - 1].isManaged = value == "\"" + creator + "\""

            default:
                continue
            }
        }

        return items
    }

    /// 属性一行里的值：全是可打印字符的写成带引号的原文，其余写成 `0x` 开头的十六进制、后面跟转义过的写法；没有值时为 nil。
    private static func text(of value: Substring) -> String? {
        if value.hasPrefix("0x") {
            let digits = Array(value.dropFirst(2).prefix { $0.isHexDigit })

            let bytes = stride(from: 0, to: digits.count - 1, by: 2).compactMap {
                UInt8(String(digits[$0 ... $0 + 1]), radix: 16)
            }

            return String(bytes: bytes, encoding: .utf8)
        }

        guard value.count >= 2, value.hasPrefix("\""), value.hasSuffix("\"") else {
            return nil
        }

        return String(value.dropFirst().dropLast())
    }

    /// 从标准输入读的命令里的一个参数：包进双引号，里面的反斜杠与双引号转义。
    private static func quoted(_ argument: String) -> String {
        "\"" + argument.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\"") + "\""
    }
}
