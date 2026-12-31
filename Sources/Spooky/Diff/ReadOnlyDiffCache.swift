import Foundation
import SpookyDomain
import SwiftUI

// MARK: - ImageDiffPair

/// 仅含已解码图片的旧 / 新两侧缓存条目，不包含尚未下载的 Git LFS 占位态。
struct ImageDiffPair {
    /// 旧版已解码图片；新增图片时为空。
    let old: DecodedImage?

    /// 新版已解码图片；删除图片时为空。
    let new: DecodedImage?

    /// 至少一侧包含已解码图片。
    var hasDecodedImage: Bool {
        old != nil || new != nil
    }

    /// 估算两侧图片在内存中的总字节占用。
    var estimatedBytes: Int {
        let oldBytes = old?.estimatedBytes ?? 0
        let newBytes = new?.estimatedBytes ?? 0
        let (total, overflow) = oldBytes.addingReportingOverflow(newBytes)
        return overflow ? Int.max : total
    }
}

// MARK: - ReadOnlyDiffCache

/// 会话级只读 Diff 内存缓存：分别以有界 LRU 保存文本渲染结果与已解码图片，随仓库会话关闭统一清空。
@MainActor
final class ReadOnlyDiffCache {
    /// 只读文本 Diff 渲染缓存键，完整覆盖提交、路径、补丁摘要与生效的 Diff / 着色设置。
    struct RenderingKey: Hashable {
        /// 目标提交哈希。
        let commit: String

        /// 双版本比较时的基准提交哈希；与父提交比较时为空。
        let base: String?

        /// 当前文件路径。
        let path: String

        /// 重命名前的旧路径。
        let originalPath: String?

        /// 合并提交 Diff 模式。
        let mergeMode: MergeDiffMode

        /// 补丁内容的 O(1) SHA-256 摘要。
        let patchDigest: Data

        /// 有效 Diff 语法着色开关。
        let syntaxEnabled: Bool

        /// 大 Diff 警告阈值（KiB）。
        let warningKilobytes: Int

        /// 是否忽略空白变化。
        let ignoresWhitespace: Bool

        /// 是否显示整个文件。
        let showsEntireFile: Bool
    }

    /// 只读图片 Diff 缓存键，复用带提交与双侧对象哈希的稳定图片标识。
    struct ImageKey: Hashable {
        /// 唯一标识一次只读图片对照的字符串键。
        let id: String
    }

    /// 文本桶内封装渲染结果与对应 `DiffEntireFile` 的字节变化观察令牌，确保移除或淘汰时同步解绑。
    private struct RenderingEntry {
        /// 缓存的文本渲染结果。
        let rendering: DiffRendering

        /// 注册在 `rendering.entireFile` 上的字节变化观察令牌。
        let observerToken: UInt64
    }

    /// 文本渲染桶的默认最大条目数。
    static let defaultMaxRenderingEntries = 256

    /// 文本渲染桶的默认最大内存预算（32 MiB）。
    static let defaultMaxRenderingBytes = 32 * 1024 * 1024

    /// 单条文本渲染允许入缓存的最大估算字节数（8 MiB）。
    static let defaultMaxSingleRenderingBytes = 8 * 1024 * 1024

    /// 图片桶的默认最大条目数。
    static let defaultMaxImageEntries = 64

    /// 图片桶的默认最大内存预算（64 MiB）。
    static let defaultMaxImageBytes = 64 * 1024 * 1024

    /// 单条图片允许入缓存的最大估算字节数（16 MiB）。
    static let defaultMaxSingleImageBytes = 16 * 1024 * 1024

    /// 文本渲染结果的 LRU 桶。
    private let renderings: LRUBucket<RenderingKey, RenderingEntry>

    /// 已解码图片对的 LRU 桶。
    private let images: LRUBucket<ImageKey, ImageDiffPair>

    /// 当前已缓存的文本渲染条目数。
    var renderingCount: Int {
        renderings.count
    }

    /// 当前已缓存的文本渲染估算总字节数。
    var renderingBytes: Int {
        renderings.totalBytes
    }

    /// 当前已缓存的图片条目数。
    var imageCount: Int {
        images.count
    }

    /// 当前已缓存的图片估算总字节数。
    var imageBytes: Int {
        images.totalBytes
    }

    /// 创建只读 Diff 会话缓存；默认采用产品预算，测试可注入更小上限以验证淘汰边界。
    ///
    /// - Parameters:
    ///   - maxRenderingEntries: 文本渲染最大条目数。
    ///   - maxRenderingBytes: 文本渲染最大总字节数。
    ///   - maxSingleRenderingBytes: 单条文本渲染允许入缓存的字节上限。
    ///   - maxImageEntries: 已解码图片最大条目数。
    ///   - maxImageBytes: 已解码图片最大总字节数。
    ///   - maxSingleImageBytes: 单条图片允许入缓存的字节上限。
    init(
        maxRenderingEntries: Int = defaultMaxRenderingEntries,
        maxRenderingBytes: Int = defaultMaxRenderingBytes,
        maxSingleRenderingBytes: Int = defaultMaxSingleRenderingBytes,
        maxImageEntries: Int = defaultMaxImageEntries,
        maxImageBytes: Int = defaultMaxImageBytes,
        maxSingleImageBytes: Int = defaultMaxSingleImageBytes
    ) {
        renderings = LRUBucket(
            maxEntries: maxRenderingEntries,
            maxBytes: maxRenderingBytes,
            maxSingleBytes: maxSingleRenderingBytes,
            onRemove: { entry in
                entry.rendering.entireFile.removeByteCountObserver(entry.observerToken)
            }
        )
        images = LRUBucket(
            maxEntries: maxImageEntries,
            maxBytes: maxImageBytes,
            maxSingleBytes: maxSingleImageBytes
        )
    }

    /// 同步读取已缓存的文本渲染结果并刷新最近使用顺序；未命中时返回 `nil`。
    func rendering(for key: RenderingKey) -> DiffRendering? {
        renderings.value(for: key)?.rendering
    }

    /// 写入或覆盖文本渲染结果；超过单条上限时跳过并清除该键可能残留的旧条目。
    func storeRendering(_ rendering: DiffRendering, for key: RenderingKey) {
        let bytes = rendering.estimatedBytes

        guard renderings.canAccept(bytes: bytes) else {
            renderings.removeValue(for: key)
            return
        }

        let entireFile = rendering.entireFile
        let token = entireFile.addByteCountObserver { [weak self, weak entireFile] in
            guard let self, let entireFile else {
                return
            }

            recalculateRenderingBytes(for: key, expectedEntireFile: entireFile)
        }

        renderings.store(
            RenderingEntry(rendering: rendering, observerToken: token),
            bytes: bytes,
            for: key
        )
    }

    /// 当关联 `DiffEntireFile` 完成延迟加载并变更字节数时，重算该键的预算并按单条与总预算执行淘汰。
    private func recalculateRenderingBytes(
        for key: RenderingKey,
        expectedEntireFile: DiffEntireFile
    ) {
        renderings.updateBytes(
            for: key,
            matching: { $0.rendering.entireFile === expectedEntireFile },
            bytes: { $0.rendering.estimatedBytes }
        )
    }

    /// 同步读取已缓存的已解码图片对并刷新最近使用顺序；未命中时返回 `nil`。
    func image(for key: ImageKey) -> ImageDiffPair? {
        images.value(for: key)
    }

    /// 写入或覆盖已解码图片对；不含已解码图片或超过单条上限时跳过。
    func storeImage(_ pair: ImageDiffPair, for key: ImageKey) {
        guard pair.hasDecodedImage else {
            return
        }

        images.store(pair, bytes: pair.estimatedBytes, for: key)
    }

    /// 清空全部文本渲染与图片缓存，随仓库关闭或切换释放内存。
    func clear() {
        renderings.removeAll()
        images.removeAll()
    }
}

// MARK: - LRUBucket

/// 仅在主线程使用的 O(1) 有界 LRU 缓存桶，按条目数与估算字节数双重约束淘汰最久未使用条目。
@MainActor
private final class LRUBucket<Key: Hashable, Value> {
    /// 双向链表节点，维护键、值与估算字节数。
    private final class Node {
        /// 缓存键。
        let key: Key

        /// 缓存值。
        var value: Value

        /// 该条目估算字节占用。
        var bytes: Int

        /// 指向更近使用一侧的前驱节点；弱引用避免双向链表形成引用环。
        weak var previous: Node? = nil

        /// 指向更久未使用一侧的后继节点。
        var next: Node? = nil

        /// 构造双向链表节点。
        init(key: Key, value: Value, bytes: Int) {
            self.key = key
            self.value = value
            self.bytes = bytes
        }
    }

    /// 允许保留的最大条目数。
    private let maxEntries: Int

    /// 允许保留的最大估算总字节数。
    private let maxBytes: Int

    /// 单条允许入缓存的最大估算字节数。
    private let maxSingleBytes: Int

    /// 按键索引的链表节点表。
    private var entries: [Key: Node] = [:]

    /// 最近使用端（MRU）。
    private var head: Node? = nil

    /// 最久未使用端（LRU）。
    private weak var tail: Node? = nil

    /// 条目被移除、覆盖、淘汰或清空时的收尾回调。
    private let onRemove: ((Value) -> Void)?

    /// 当前已缓存条目的估算字节总和。
    private(set) var totalBytes = 0

    /// 当前已缓存条目总数。
    var count: Int {
        entries.count
    }

    /// 按条目数、总字节与单条上限初始化 LRU 桶。
    init(
        maxEntries: Int,
        maxBytes: Int,
        maxSingleBytes: Int,
        onRemove: ((Value) -> Void)? = nil
    ) {
        self.maxEntries = max(0, maxEntries)
        self.maxBytes = max(0, maxBytes)
        self.maxSingleBytes = max(0, maxSingleBytes)
        self.onRemove = onRemove
    }

    /// 释放时断开双向链，避免深链递归析构。
    isolated deinit {
        removeAll()
    }

    /// 判断给定字节成本是否满足桶容量与单条上限要求。
    func canAccept(bytes: Int) -> Bool {
        let cost = max(0, bytes)
        return maxEntries > 0 && maxBytes > 0 && cost <= maxSingleBytes && cost <= maxBytes
    }

    /// 查找指定键并将命中节点移至最近使用端。
    func value(for key: Key) -> Value? {
        guard let node = entries[key] else {
            return nil
        }

        moveToFront(node)
        return node.value
    }

    /// 写入或更新条目并按上限淘汰最久未使用条目；超大单条跳过并移除同键旧值。
    func store(_ value: Value, bytes: Int, for key: Key) {
        let cost = max(0, bytes)

        guard canAccept(bytes: cost) else {
            removeValue(for: key)
            return
        }

        if let existing = entries[key] {
            let replaced = existing.value
            totalBytes -= existing.bytes
            existing.value = value
            existing.bytes = cost
            totalBytes += cost
            moveToFront(existing)
            onRemove?(replaced)
        } else {
            let node = Node(key: key, value: value, bytes: cost)
            entries[key] = node
            totalBytes += cost
            insertAtFront(node)
        }

        evictIfNeeded()
    }

    /// 在节点仍归属预期值时更新其估算字节并按单条与总预算执行淘汰。
    func updateBytes(
        for key: Key,
        matching: (Value) -> Bool,
        bytes: (Value) -> Int
    ) {
        guard let existing = entries[key], matching(existing.value) else {
            return
        }

        let cost = max(0, bytes(existing.value))

        guard canAccept(bytes: cost) else {
            removeValue(for: key)
            return
        }

        totalBytes = totalBytes - existing.bytes + cost
        existing.bytes = cost
        moveToFront(existing)
        evictIfNeeded()
    }

    /// 清空全部条目并逐节点断开链表引用。
    func removeAll() {
        var cursor = head
        var removed: [Value] = []

        if onRemove != nil {
            removed.reserveCapacity(entries.count)
        }

        while let current = cursor {
            let next = current.next

            if onRemove != nil {
                removed.append(current.value)
            }

            current.previous = nil
            current.next = nil
            cursor = next
        }

        head = nil
        tail = nil
        entries.removeAll()
        totalBytes = 0

        if let onRemove {
            for value in removed {
                onRemove(value)
            }
        }
    }

    /// 移除指定键对应的节点并扣减总字节数。
    func removeValue(for key: Key) {
        guard let node = entries.removeValue(forKey: key) else {
            return
        }

        totalBytes -= node.bytes
        unlink(node)
        onRemove?(node.value)
    }

    /// 超过条目数或总字节上限时，从最久未使用端循环淘汰。
    private func evictIfNeeded() {
        while entries.count > maxEntries || totalBytes > maxBytes {
            guard let oldest = tail else {
                break
            }

            unlink(oldest)
            entries.removeValue(forKey: oldest.key)
            totalBytes -= oldest.bytes
            onRemove?(oldest.value)
        }
    }

    /// 将已在链表中的节点移动到最近使用端。
    private func moveToFront(_ node: Node) {
        guard head !== node else {
            return
        }

        unlink(node)
        insertAtFront(node)
    }

    /// 将游离节点插入到最近使用端。
    private func insertAtFront(_ node: Node) {
        node.previous = nil
        node.next = head
        head?.previous = node
        head = node

        if tail == nil {
            tail = node
        }
    }

    /// 将节点从当前链表位置摘除。
    private func unlink(_ node: Node) {
        let previous = node.previous
        let next = node.next

        if let previous {
            previous.next = next
        } else {
            head = next
        }

        if let next {
            next.previous = previous
        } else {
            tail = previous
        }

        node.previous = nil
        node.next = nil
    }
}

// MARK: - ReadOnlyDiffCacheEnvironmentKey

/// 只读 Diff 渲染缓存的 SwiftUI 环境键。
private struct ReadOnlyDiffCacheEnvironmentKey: EnvironmentKey {
    /// 未显式注入时为 `nil`，供独立挂载单视图的测试隔离使用。
    static let defaultValue: ReadOnlyDiffCache? = nil
}

extension EnvironmentValues {
    /// 当前仓库会话共享的只读 Diff 渲染与图片缓存；未注入时为 `nil`。
    var readOnlyDiffCache: ReadOnlyDiffCache? {
        get { self[ReadOnlyDiffCacheEnvironmentKey.self] }
        set { self[ReadOnlyDiffCacheEnvironmentKey.self] = newValue }
    }
}
