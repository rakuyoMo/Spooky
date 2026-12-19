import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - ReferenceSnapshot

extension ReferenceSnapshot {
    /// 从一次跨 FFI 返回的连续记录构建快照，保持引用顺序。
    init(ffi: FfiReferenceSnapshot) throws {
        let values = try ffi.records.withUnsafeBytes { bytes in
            // 引用记录至少有时间、八个字段长度与一个标记字节，分支配置有两个字段长度与四个标记字节。
            let integerSize = MemoryLayout<UInt64>.size
            var reader = SnapshotRecordReader(bytes: bytes)

            guard
                ffi.referenceCount <= UInt64(bytes.count / (9 * integerSize + 1)),
                ffi.metadataCount <= UInt64(bytes.count / (2 * integerSize + 4))
            else {
                throw RepositoryReadError.malformedOutput("reference snapshot")
            }

            let (references, conditions) = try reader.readReferences(count: Int(ffi.referenceCount))
            let metadata = try reader.readMetadata(count: Int(ffi.metadataCount))

            guard reader.isAtEnd else {
                throw RepositoryReadError.malformedOutput("reference snapshot")
            }

            return (references: references, metadata: metadata, conditions: conditions)
        }

        self.init(
            references: values.references,
            remotes: ffi.remotes.map(RepositoryRemote.init(name:)),
            metadata: values.metadata,
            remoteSettingsDigests: ffi.remoteSettingsDigests,
            branchOrganization: (bases: ffi.bases, conditions: values.conditions)
        )
    }
}

// MARK: - SnapshotRecordReader

/// 在 Rust 产生的快照缓冲区内前进，读取小端长度与 UTF-8 字段。
private struct SnapshotRecordReader {
    /// 快照记录的借用字节。
    private let bytes: UnsafeRawBufferPointer

    /// 已读取的字节数。
    private var offset = 0

    /// Rust 发出的两组记录均已读完。
    var isAtEnd: Bool { offset == bytes.count }

    /// 借用 FFI 记录的缓冲区。
    init(bytes: UnsafeRawBufferPointer) {
        self.bytes = bytes
    }

    /// 同时解码引用与整理状态，两个模型共用名称、时间与上游字段。
    mutating func readReferences(
        count: Int
    ) throws -> ([RepositoryReference], [String: BranchCondition]) {
        var references: [RepositoryReference] = []
        var conditions: [String: BranchCondition] = [:]
        references.reserveCapacity(count)

        for _ in 0 ..< count {
            let flags = try read(UInt8.self)
            let timestamp = Double(bitPattern: try read(UInt64.self))
            let reference = try RepositoryReference(
                id: readString(),
                objectID: readString(),
                objectType: readString(),
                upstream: readOptionalString(),
                upstreamRemote: readOptionalString(),
                upstreamBranch: readOptionalString(),
                symbolicTarget: readOptionalString(),
                date: timestamp.isNaN ? nil : Date(timeIntervalSince1970: timestamp),
                message: readOptionalString()
            )
            references.append(reference)

            // Swift 字符串可能把 Git 的不同字节序列视为同一个键，按快照顺序保留最后一条。
            if flags & 1 != 0 {
                conditions[reference.id] = BranchCondition(
                    reference: reference.id,
                    lastUpdated: reference.date,
                    missingUpstream: flags & 2 != 0 ? reference.upstream : nil,
                    isBase: flags & 4 != 0
                )
            }
        }

        return (references, conditions)
    }

    /// 按完整分支名读取父分支与四个独立标记。
    mutating func readMetadata(count: Int) throws -> [String: BranchMetadata] {
        var metadata: [String: BranchMetadata] = [:]
        metadata.reserveCapacity(count)

        for _ in 0 ..< count {
            let name = try readString()
            let parent = try readOptionalString()
            var values = try BranchMetadata(
                isPinned: read(UInt8.self) != 0,
                isArchived: read(UInt8.self) != 0,
                parent: parent
            )
            values.skipsAutoArchive = try read(UInt8.self) != 0
            values.needsArchiveReview = try read(UInt8.self) != 0
            metadata[name] = values
        }

        return metadata
    }

    /// 空的可选字段表示快照中缺少该信息。
    private mutating func readOptionalString() throws -> String? {
        let value = try readString()
        return value.isEmpty ? nil : value
    }

    /// 在字段边界内直接解码字符串，保留原始 Unicode 文本。
    private mutating func readString() throws -> String {
        let length = try read(UInt64.self)

        guard length <= UInt64(bytes.count - offset) else {
            throw RepositoryReadError.malformedOutput("reference snapshot")
        }

        let end = offset + Int(length)
        defer { offset = end }
        return String(decoding: bytes[offset ..< end], as: UTF8.self)
    }

    /// 先检查剩余长度，再从可变长字段之后读取整数。
    private mutating func read<T: FixedWidthInteger>(_ type: T.Type) throws -> T {
        let count = MemoryLayout<T>.size

        guard count <= bytes.count - offset else {
            throw RepositoryReadError.malformedOutput("reference snapshot")
        }

        let value = bytes.loadUnaligned(fromByteOffset: offset, as: type)
        offset += count
        return T(littleEndian: value)
    }
}
