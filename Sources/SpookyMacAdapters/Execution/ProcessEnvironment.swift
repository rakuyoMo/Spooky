import Foundation
import SpookyCoreBindings
import Subprocess

// MARK: - ProcessEnvironment

/// 与底层进程库解耦的子进程环境变量配置，统一桥接 Rust 执行器与遗留 SSH 会话。
package struct ProcessEnvironment: Sendable, Equatable {
    /// 原样继承当前宿主进程环境变量的配置。
    package static let inherit = Self(inheritsCurrent: true, overrides: [:])

    /// 是否继承当前宿主进程的环境变量。
    package let inheritsCurrent: Bool

    /// 在基础环境之上按变量名叠加或清除的覆盖项；值为 `nil` 表示移除该变量。
    package let overrides: [String: String?]

    /// 创建子进程环境变量配置。
    ///
    /// - Parameters:
    ///   - inheritsCurrent: 是否继承当前宿主进程的环境变量。
    ///   - overrides: 需要叠加或移除的环境变量条目。
    package init(inheritsCurrent: Bool, overrides: [String: String?]) {
        self.inheritsCurrent = inheritsCurrent
        self.overrides = overrides
    }

    /// 创建仅包含显式环境变量、不继承当前进程环境的配置。
    ///
    /// - Parameter values: 显式传入的环境变量键值表。
    package static func custom(_ values: [String: String]) -> Self {
        Self(
            inheritsCurrent: false,
            overrides: values.mapValues { Optional($0) }
        )
    }

    /// 基于当前配置叠加一组覆盖项并返回新配置。
    ///
    /// - Parameter newOverrides: 需要新增、替换或清除的环境变量条目。
    package func updating(_ newOverrides: [String: String?]) -> Self {
        var merged = overrides

        for (key, value) in newOverrides {
            merged[key] = value
        }

        return Self(inheritsCurrent: inheritsCurrent, overrides: merged)
    }

    /// 转换为 Rust `executeLocalProcess` 使用的 FFI 环境变量结构。
    func toFfiEnvironment() -> FfiProcessEnvironment {
        let entries = overrides
            .sorted { $0.key < $1.key }
            .map { FfiEnvOverride(key: $0.key, value: $0.value) }

        return FfiProcessEnvironment(
            inheritCurrent: inheritsCurrent,
            overrides: entries
        )
    }

    /// 转换为 `swift-subprocess` 使用的环境配置，供尚未迁入 Rust 的 `ssh -f` 与常驻通道调用。
    func toSubprocessEnvironment() -> Subprocess.Environment {
        if inheritsCurrent {
            let keyed = Dictionary(
                uniqueKeysWithValues: overrides.compactMap { key, value in
                    Subprocess.Environment.Key(rawValue: key).map { ($0, value) }
                }
            )

            return .inherit.updating(keyed)
        }

        let customValues = Dictionary(
            uniqueKeysWithValues: overrides.compactMap { key, value -> (Subprocess.Environment.Key, String)? in
                guard
                    let value,
                    let envKey = Subprocess.Environment.Key(rawValue: key)
                else {
                    return nil
                }

                return (envKey, value)
            }
        )

        return .custom(customValues)
    }
}
