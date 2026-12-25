import SpookyCoreBindings

// MARK: - FileContentMode

/// 文件原文与 Blame 共用一个整页视图，分段控件在两者之间切换。
public enum FileContentMode: Hashable, Sendable {
    /// 带行号的原文。
    case raw

    /// 逐行追溯到引入它的提交。
    case blame

    /// 转换为 Rust FFI 文件内容模式枚举。
    package var ffiContentMode: FfiFileContentMode {
        switch self {
        case .raw:
            .raw

        case .blame:
            .blame
        }
    }

    /// 从 Rust FFI 文件内容模式枚举构造。
    package init(ffi: FfiFileContentMode) {
        switch ffi {
        case .raw:
            self = .raw

        case .blame:
            self = .blame
        }
    }
}

// MARK: - FileHistoryDetailMode

/// 文件历史详情显示所选提交里这个文件的补丁，还是该版本的原文。
public enum FileHistoryDetailMode: Hashable, Sendable {
    /// 与第一父提交比较的只读补丁。
    case diff

    /// 该版本的文件原文。
    case raw

    /// 转换为 Rust FFI 文件历史详情模式枚举。
    package var ffiValue: FfiFileHistoryDetailMode {
        switch self {
        case .diff:
            .diff

        case .raw:
            .raw
        }
    }

    /// 从 Rust FFI 文件历史详情模式枚举构造。
    package init(ffi: FfiFileHistoryDetailMode) {
        switch ffi {
        case .diff:
            self = .diff

        case .raw:
            self = .raw
        }
    }
}

// MARK: - FileUnavailableReason

/// 文件不能以文本显示或追溯的原因，界面按视图给出对应的说明。
public enum FileUnavailableReason: Sendable, Equatable {
    /// 版本中没有这个文件：新增、未跟踪，或仓库还没有提交。
    case missing

    /// 内容含有 NUL 字节，按二进制文件处理。
    case binary

    /// 条目是子模块，没有文件内容。
    case submodule

    /// 转换为 Rust FFI 文件不可显示原因枚举。
    package var ffiValue: FfiFileUnavailableReason {
        switch self {
        case .missing:
            .missing

        case .binary:
            .binary

        case .submodule:
            .submodule
        }
    }

    /// 从 Rust FFI 文件不可显示原因枚举构造。
    package init(ffi: FfiFileUnavailableReason) {
        switch ffi {
        case .missing:
            self = .missing

        case .binary:
            self = .binary

        case .submodule:
            self = .submodule
        }
    }
}
