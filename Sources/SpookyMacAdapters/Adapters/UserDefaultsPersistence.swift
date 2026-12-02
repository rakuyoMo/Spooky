import Foundation
import SpookyDomain

// MARK: - UserDefaultsPersistence

/// macOS 宿主持久化适配器：底层沿用现有 `UserDefaults` 键名与 `Application Support/Spooky` 目录，不做存量数据迁移。
public final class UserDefaultsPersistence: PersistencePort, Sendable {
    /// 底层 `UserDefaults` 实例（`UserDefaults` 本身线程安全）。
    public nonisolated(unsafe) let defaults: UserDefaults

    /// 应用数据根目录（`Application Support/Spooky`）。
    public let applicationSupportDirectory: URL

    /// 缓存根目录（`Caches/Spooky`）。
    public let cachesDirectory: URL

    /// 基于指定 `UserDefaults` 构造适配器。
    ///
    /// - Parameters:
    ///   - defaults: 读写键值的偏好域；默认使用应用标准偏好域。
    ///   - applicationSupportDirectory: 应用数据目录；默认使用 `Application Support/Spooky`。
    ///   - cachesDirectory: 缓存目录；默认使用 `Caches/Spooky`。
    public init(
        defaults: UserDefaults = .standard,
        applicationSupportDirectory: URL = URL.applicationSupportDirectory
            .appending(path: "Spooky", directoryHint: .isDirectory),
        cachesDirectory: URL = URL.cachesDirectory
            .appending(path: "Spooky", directoryHint: .isDirectory)
    ) {
        self.defaults = defaults
        self.applicationSupportDirectory = applicationSupportDirectory
        self.cachesDirectory = cachesDirectory
    }

    /// 读取布尔值；未写入时返回 nil，避免将缺失键误判为 false。
    public func bool(forKey key: String) -> Bool? {
        defaults.object(forKey: key) as? Bool
    }

    /// 读取整数值；未写入或非整数时返回 nil。
    public func integer(forKey key: String) -> Int? {
        defaults.object(forKey: key) as? Int
    }

    /// 读取浮点数值；兼容以整数或双精度形式写入的值。
    public func double(forKey key: String) -> Double? {
        if let value = defaults.object(forKey: key) as? Double {
            return value
        }

        if let value = defaults.object(forKey: key) as? Int {
            return Double(value)
        }

        return nil
    }

    /// 读取字符串值。
    public func string(forKey key: String) -> String? {
        defaults.string(forKey: key)
    }

    /// 读取字符串数组。
    public func stringArray(forKey key: String) -> [String]? {
        defaults.stringArray(forKey: key)
    }

    /// 读取二进制数据。
    public func data(forKey key: String) -> Data? {
        defaults.data(forKey: key)
    }

    /// 读取日期值。
    public func date(forKey key: String) -> Date? {
        defaults.object(forKey: key) as? Date
    }

    /// 读取字符串对数组。
    public func stringPairs(forKey key: String) -> [[String]]? {
        defaults.array(forKey: key) as? [[String]]
    }

    /// 读取字符串字典。
    public func stringDictionary(forKey key: String) -> [String: String]? {
        defaults.dictionary(forKey: key) as? [String: String]
    }

    /// 读取字符串到整数的字典。
    public func integerDictionary(forKey key: String) -> [String: Int]? {
        defaults.dictionary(forKey: key) as? [String: Int]
    }

    /// 读取字符串到浮点数的字典。
    public func doubleDictionary(forKey key: String) -> [String: Double]? {
        defaults.dictionary(forKey: key) as? [String: Double]
    }

    /// 读取按字符串分组的嵌套数值字典。
    public func nestedDoubleDictionary(forKey key: String) -> [String: [String: Double]]? {
        guard let raw = defaults.dictionary(forKey: key) else {
            return nil
        }

        var result: [String: [String: Double]] = [:]

        for (outerKey, outerValue) in raw {
            if let inner = outerValue as? [String: Double] {
                result[outerKey] = inner
            }
        }

        return result
    }

    /// 读取按字符串分组的嵌套字符串字典。
    public func nestedStringDictionary(forKey key: String) -> [String: [String: String]]? {
        guard let raw = defaults.dictionary(forKey: key) else {
            return nil
        }

        var result: [String: [String: String]] = [:]

        for (outerKey, outerValue) in raw {
            if let inner = outerValue as? [String: String] {
                result[outerKey] = inner
            }
        }

        return result
    }

    /// 写入布尔值。
    public func set(_ value: Bool, forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入整数值。
    public func set(_ value: Int, forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入浮点数值。
    public func set(_ value: Double, forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入字符串值。
    public func set(_ value: String, forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入字符串数组。
    public func set(_ value: [String], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入二进制数据。
    public func set(_ value: Data, forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入日期值。
    public func set(_ value: Date, forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入字符串对数组。
    public func set(_ value: [[String]], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入字符串字典。
    public func set(_ value: [String: String], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入字符串到整数的字典。
    public func set(_ value: [String: Int], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入字符串到浮点数的字典。
    public func set(_ value: [String: Double], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入嵌套数值字典。
    public func set(_ value: [String: [String: Double]], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 写入嵌套字符串字典。
    public func set(_ value: [String: [String: String]], forKey key: String) {
        defaults.set(value, forKey: key)
    }

    /// 移除指定键。
    public func removeObject(forKey key: String) {
        defaults.removeObject(forKey: key)
    }
}
