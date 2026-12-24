import Foundation
import SpookyCoreBindings

// MARK: - PersistencePortBridge

/// 将 ``PersistencePort`` 桥接为 Rust UniFFI 回调接口 ``FfiPersistencePort``。
package final class PersistencePortBridge: FfiPersistencePort, Sendable {
    /// 被包装的跨平台持久化端口。
    private let persistence: any PersistencePort

    /// 使用指定持久化端口构造 FFI 回调桥接。
    ///
    /// - Parameter persistence: 跨平台持久化端口实现。
    package init(persistence: any PersistencePort) {
        self.persistence = persistence
    }

    /// 返回应用数据根目录路径。
    package func applicationSupportDirectory() -> String {
        persistence.applicationSupportDirectory.path
    }

    /// 返回缓存根目录路径。
    package func cachesDirectory() -> String {
        persistence.cachesDirectory.path
    }

    /// 读取布尔值。
    package func getBool(key: String) -> Bool? {
        persistence.bool(forKey: key)
    }

    /// 读取整数值并转为 `Int64`。
    package func getInteger(key: String) -> Int64? {
        persistence.integer(forKey: key).map(Int64.init)
    }

    /// 读取浮点数值。
    package func getDouble(key: String) -> Double? {
        persistence.double(forKey: key)
    }

    /// 读取字符串值。
    package func getString(key: String) -> String? {
        persistence.string(forKey: key)
    }

    /// 读取字符串数组。
    package func getStringArray(key: String) -> [String]? {
        persistence.stringArray(forKey: key)
    }

    /// 读取原始二进制数据。
    package func getData(key: String) -> Data? {
        persistence.data(forKey: key)
    }

    /// 读取日期并换算为 Unix 秒时间戳。
    package func getDate(key: String) -> Double? {
        persistence.date(forKey: key)?.timeIntervalSince1970
    }

    /// 读取字符串对数组。
    package func getStringPairs(key: String) -> [[String]]? {
        persistence.stringPairs(forKey: key)
    }

    /// 读取字符串字典。
    package func getStringDictionary(key: String) -> [String: String]? {
        persistence.stringDictionary(forKey: key)
    }

    /// 读取字符串到整数的字典并转为 `Int64`。
    package func getIntegerDictionary(key: String) -> [String: Int64]? {
        persistence.integerDictionary(forKey: key)?.mapValues(Int64.init)
    }

    /// 读取字符串到浮点数的字典。
    package func getDoubleDictionary(key: String) -> [String: Double]? {
        persistence.doubleDictionary(forKey: key)
    }

    /// 读取嵌套数值字典。
    package func getNestedDoubleDictionary(key: String) -> [String: [String: Double]]? {
        persistence.nestedDoubleDictionary(forKey: key)
    }

    /// 读取嵌套字符串字典。
    package func getNestedStringDictionary(key: String) -> [String: [String: String]]? {
        persistence.nestedStringDictionary(forKey: key)
    }

    /// 写入布尔值。
    package func setBool(key: String, value: Bool) {
        persistence.set(value, forKey: key)
    }

    /// 写入整数值。
    package func setInteger(key: String, value: Int64) {
        persistence.set(Int(value), forKey: key)
    }

    /// 写入浮点数值。
    package func setDouble(key: String, value: Double) {
        persistence.set(value, forKey: key)
    }

    /// 写入字符串值。
    package func setString(key: String, value: String) {
        persistence.set(value, forKey: key)
    }

    /// 写入字符串数组。
    package func setStringArray(key: String, value: [String]) {
        persistence.set(value, forKey: key)
    }

    /// 写入原始二进制数据。
    package func setData(key: String, value: Data) {
        persistence.set(value, forKey: key)
    }

    /// 将 Unix 秒时间戳换算为 `Date` 后写入。
    package func setDate(key: String, value: Double) {
        persistence.set(Date(timeIntervalSince1970: value), forKey: key)
    }

    /// 写入字符串对数组。
    package func setStringPairs(key: String, value: [[String]]) {
        persistence.set(value, forKey: key)
    }

    /// 写入字符串字典。
    package func setStringDictionary(key: String, value: [String: String]) {
        persistence.set(value, forKey: key)
    }

    /// 写入字符串到整数的字典。
    package func setIntegerDictionary(key: String, value: [String: Int64]) {
        persistence.set(value.mapValues(Int.init), forKey: key)
    }

    /// 写入字符串到浮点数的字典。
    package func setDoubleDictionary(key: String, value: [String: Double]) {
        persistence.set(value, forKey: key)
    }

    /// 写入嵌套数值字典。
    package func setNestedDoubleDictionary(key: String, value: [String: [String: Double]]) {
        persistence.set(value, forKey: key)
    }

    /// 写入嵌套字符串字典。
    package func setNestedStringDictionary(key: String, value: [String: [String: String]]) {
        persistence.set(value, forKey: key)
    }

    /// 移除指定键。
    package func removeObject(key: String) {
        persistence.removeObject(forKey: key)
    }
}
