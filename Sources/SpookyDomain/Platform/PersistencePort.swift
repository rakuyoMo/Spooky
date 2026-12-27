import Foundation
import Synchronization

// MARK: - PersistencePort

/// 跨平台键值存储与数据目录端口：供无头引擎读写用户数据与核心运行配置，底层落盘格式由宿主平台适配器实现。
public protocol PersistencePort: Sendable {
    /// 应用数据根目录（如 macOS 上的 `Application Support/Spooky`）。
    var applicationSupportDirectory: URL { get }

    /// 缓存根目录。
    var cachesDirectory: URL { get }

    /// 读取布尔值；未设置或类型不符时返回 nil。
    func bool(forKey key: String) -> Bool?

    /// 读取整数值；未设置或类型不符时返回 nil。
    func integer(forKey key: String) -> Int?

    /// 读取浮点数值；未设置或类型不符时返回 nil。
    func double(forKey key: String) -> Double?

    /// 读取字符串值；未设置或类型不符时返回 nil。
    func string(forKey key: String) -> String?

    /// 读取字符串数组；未设置或类型不符时返回 nil。
    func stringArray(forKey key: String) -> [String]?

    /// 读取原始二进制数据；未设置或类型不符时返回 nil。
    func data(forKey key: String) -> Data?

    /// 读取日期值（如最近打开列表清空时刻）；未设置或类型不符时返回 nil。
    func date(forKey key: String) -> Date?

    /// 读取字符串对数组（如自定义环境变量列表）；未设置或类型不符时返回 nil。
    func stringPairs(forKey key: String) -> [[String]]?

    /// 读取字符串键字典；未设置或类型不符时返回 nil。
    func stringDictionary(forKey key: String) -> [String: String]?

    /// 读取字符串到整数的字典（如按仓库记住的工作区显示模式）；未设置或类型不符时返回 nil。
    func integerDictionary(forKey key: String) -> [String: Int]?

    /// 读取字符串到浮点数的字典（如各仓库上次自动归档检查时刻）；未设置或类型不符时返回 nil。
    func doubleDictionary(forKey key: String) -> [String: Double]?

    /// 读取按字符串分组的嵌套数值字典（如远端上次获取时刻）。
    func nestedDoubleDictionary(forKey key: String) -> [String: [String: Double]]?

    /// 读取按字符串分组的嵌套字符串字典（如服务器仓库本机位置记录）。
    func nestedStringDictionary(forKey key: String) -> [String: [String: String]]?

    /// 写入布尔值。
    func set(_ value: Bool, forKey key: String)

    /// 写入整数值。
    func set(_ value: Int, forKey key: String)

    /// 写入浮点数值。
    func set(_ value: Double, forKey key: String)

    /// 写入字符串值。
    func set(_ value: String, forKey key: String)

    /// 写入字符串数组。
    func set(_ value: [String], forKey key: String)

    /// 写入原始二进制数据。
    func set(_ value: Data, forKey key: String)

    /// 写入日期值。
    func set(_ value: Date, forKey key: String)

    /// 写入字符串对数组。
    func set(_ value: [[String]], forKey key: String)

    /// 写入字符串键字典。
    func set(_ value: [String: String], forKey key: String)

    /// 写入字符串到整数的字典。
    func set(_ value: [String: Int], forKey key: String)

    /// 写入字符串到浮点数的字典。
    func set(_ value: [String: Double], forKey key: String)

    /// 写入嵌套数值字典。
    func set(_ value: [String: [String: Double]], forKey key: String)

    /// 写入嵌套字符串字典。
    func set(_ value: [String: [String: String]], forKey key: String)

    /// 移除指定键。
    func removeObject(forKey key: String)

    /// 原子更新或移除字符串到整数字典中的单个条目（`value` 为 `nil` 时移除该条目）。
    func setIntegerDictionaryEntry(_ value: Int?, forEntry entryKey: String, inKey key: String)
}

// MARK: - PersistencePort Default Atomic Helpers

extension PersistencePort {
    /// 默认通过读改写更新字符串到整数字典中的单个条目，兼容测试中的自定义模拟端口。
    public func setIntegerDictionaryEntry(_ value: Int?, forEntry entryKey: String, inKey key: String) {
        let existing = integerDictionary(forKey: key)

        if existing == nil, value == nil {
            return
        }

        var map = existing ?? [:]

        if let value {
            map[entryKey] = value
        } else if map.removeValue(forKey: entryKey) == nil {
            return
        }

        set(map, forKey: key)
    }
}

// MARK: - InMemoryPersistence

/// 内存态持久化端口实现，供无头单元测试隔离读写，不触碰宿主磁盘或全局偏好域。
public final class InMemoryPersistence: PersistencePort, Sendable {
    /// 内存键值表的底层存储。
    private enum StoredValue: Sendable {
        /// 布尔值。
        case bool(Bool)

        /// 整数值。
        case int(Int)

        /// 浮点数值。
        case double(Double)

        /// 字符串值。
        case string(String)

        /// 字符串数组。
        case stringArray([String])

        /// 二进制数据。
        case data(Data)

        /// 日期值。
        case date(Date)

        /// 字符串对数组。
        case stringPairs([[String]])

        /// 字符串字典。
        case stringDictionary([String: String])

        /// 字符串到整数的字典。
        case integerDictionary([String: Int])

        /// 字符串到浮点数的字典。
        case doubleDictionary([String: Double])

        /// 嵌套数值字典。
        case nestedDoubleDictionary([String: [String: Double]])

        /// 嵌套字符串字典。
        case nestedStringDictionary([String: [String: String]])
    }

    /// 应用数据根目录。
    public let applicationSupportDirectory: URL

    /// 缓存根目录。
    public let cachesDirectory: URL

    /// 线程安全的键值存储。
    private let storage = Mutex<[String: StoredValue]>([:])

    /// 创建内存态持久化端口。
    ///
    /// - Parameters:
    ///   - applicationSupportDirectory: 模拟应用数据目录。
    ///   - cachesDirectory: 模拟缓存目录。
    public init(
        applicationSupportDirectory: URL = URL(fileURLWithPath: "/tmp/spooky-memory/support"),
        cachesDirectory: URL = URL(fileURLWithPath: "/tmp/spooky-memory/caches")
    ) {
        self.applicationSupportDirectory = applicationSupportDirectory
        self.cachesDirectory = cachesDirectory
    }

    /// 读取布尔值。
    public func bool(forKey key: String) -> Bool? {
        storage.withLock {
            guard case .bool(let value) = $0[key] else { return nil }
            return value
        }
    }

    /// 读取整数值。
    public func integer(forKey key: String) -> Int? {
        storage.withLock {
            guard case .int(let value) = $0[key] else { return nil }
            return value
        }
    }

    /// 读取浮点数值。
    public func double(forKey key: String) -> Double? {
        storage.withLock {
            switch $0[key] {
            case .double(let value): value
            case .int(let value): Double(value)
            default: nil
            }
        }
    }

    /// 读取字符串值。
    public func string(forKey key: String) -> String? {
        storage.withLock {
            guard case .string(let value) = $0[key] else { return nil }
            return value
        }
    }

    /// 读取字符串数组。
    public func stringArray(forKey key: String) -> [String]? {
        storage.withLock {
            guard case .stringArray(let value) = $0[key] else { return nil }
            return value
        }
    }

    /// 读取原始二进制数据。
    public func data(forKey key: String) -> Data? {
        storage.withLock {
            guard case .data(let value) = $0[key] else { return nil }
            return value
        }
    }

    /// 读取日期值。
    public func date(forKey key: String) -> Date? {
        storage.withLock {
            guard case .date(let value) = $0[key] else { return nil }
            return value
        }
    }

    /// 读取字符串对数组。
    public func stringPairs(forKey key: String) -> [[String]]? {
        storage.withLock {
            guard case .stringPairs(let value) = $0[key] else { return nil }
            return value
        }
    }

    /// 读取字符串字典。
    public func stringDictionary(forKey key: String) -> [String: String]? {
        storage.withLock {
            guard case .stringDictionary(let value) = $0[key] else { return nil }
            return value
        }
    }

    /// 读取字符串到整数的字典。
    public func integerDictionary(forKey key: String) -> [String: Int]? {
        storage.withLock {
            guard case .integerDictionary(let value) = $0[key] else { return nil }
            return value
        }
    }

    /// 读取字符串到浮点数的字典。
    public func doubleDictionary(forKey key: String) -> [String: Double]? {
        storage.withLock {
            guard case .doubleDictionary(let value) = $0[key] else { return nil }
            return value
        }
    }

    /// 读取嵌套数值字典。
    public func nestedDoubleDictionary(forKey key: String) -> [String: [String: Double]]? {
        storage.withLock {
            guard case .nestedDoubleDictionary(let value) = $0[key] else { return nil }
            return value
        }
    }

    /// 读取嵌套字符串字典。
    public func nestedStringDictionary(forKey key: String) -> [String: [String: String]]? {
        storage.withLock {
            guard case .nestedStringDictionary(let value) = $0[key] else { return nil }
            return value
        }
    }

    /// 写入布尔值。
    public func set(_ value: Bool, forKey key: String) {
        storage.withLock { $0[key] = .bool(value) }
    }

    /// 写入整数值。
    public func set(_ value: Int, forKey key: String) {
        storage.withLock { $0[key] = .int(value) }
    }

    /// 写入浮点数值。
    public func set(_ value: Double, forKey key: String) {
        storage.withLock { $0[key] = .double(value) }
    }

    /// 写入字符串值。
    public func set(_ value: String, forKey key: String) {
        storage.withLock { $0[key] = .string(value) }
    }

    /// 写入字符串数组。
    public func set(_ value: [String], forKey key: String) {
        storage.withLock { $0[key] = .stringArray(value) }
    }

    /// 写入原始二进制数据。
    public func set(_ value: Data, forKey key: String) {
        storage.withLock { $0[key] = .data(value) }
    }

    /// 写入日期值。
    public func set(_ value: Date, forKey key: String) {
        storage.withLock { $0[key] = .date(value) }
    }

    /// 写入字符串对数组。
    public func set(_ value: [[String]], forKey key: String) {
        storage.withLock { $0[key] = .stringPairs(value) }
    }

    /// 写入字符串字典。
    public func set(_ value: [String: String], forKey key: String) {
        storage.withLock { $0[key] = .stringDictionary(value) }
    }

    /// 写入字符串到整数的字典。
    public func set(_ value: [String: Int], forKey key: String) {
        storage.withLock { $0[key] = .integerDictionary(value) }
    }

    /// 写入字符串到浮点数的字典。
    public func set(_ value: [String: Double], forKey key: String) {
        storage.withLock { $0[key] = .doubleDictionary(value) }
    }

    /// 写入嵌套数值字典。
    public func set(_ value: [String: [String: Double]], forKey key: String) {
        storage.withLock { $0[key] = .nestedDoubleDictionary(value) }
    }

    /// 写入嵌套字符串字典。
    public func set(_ value: [String: [String: String]], forKey key: String) {
        storage.withLock { $0[key] = .nestedStringDictionary(value) }
    }

    /// 移除指定键。
    public func removeObject(forKey key: String) {
        storage.withLock { _ = $0.removeValue(forKey: key) }
    }

    /// 原子更新或移除字符串到整数字典中的单个条目（若该键已存在但非整数字典，则保护原值不覆盖）。
    public func setIntegerDictionaryEntry(_ value: Int?, forEntry entryKey: String, inKey key: String) {
        storage.withLock { store in
            switch store[key] {
            case .integerDictionary(var map):
                if let value {
                    map[entryKey] = value
                } else {
                    map.removeValue(forKey: entryKey)
                }

                store[key] = .integerDictionary(map)

            case .some:
                break

            case nil:
                if let value {
                    store[key] = .integerDictionary([entryKey: value])
                }
            }
        }
    }
}
