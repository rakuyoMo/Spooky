import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI
import UniformTypeIdentifiers

// MARK: - ImageDiffView

/// 图片 Diff：Two-Up 并排显示新旧两张，One-Up 一次显示一张并在 Old / New 间切换；只有一侧时不出现切换。
struct ImageDiffView: View {
    /// 动作条的位置：工作区在图片下方，提交变更集在图片上方。
    enum Placement {
        /// 工作区：图片在上，底部动作条高 40 pt。
        case bottom

        /// 变更集：顶部动作条高 30 pt，图片在下。
        case top
    }

    /// 两种比较方式。
    enum Mode: String, CaseIterable {
        /// 新旧并排。
        case twoUp

        /// 一次一张。
        case oneUp
    }

    /// 系统 UTI 数据库不可用或未关联到图片类型时的常见图片扩展名回退表。
    private nonisolated static let fallbackImageExtensions: Set<String> = [
        "png", "jpg", "jpeg", "gif", "webp", "heic", "heif", "avif",
        "bmp", "tif", "tiff", "ico", "icns", "psd",
    ]

    /// 动作条位置。
    let placement: Placement

    /// 同一文件同一版本的标识，变化时重新读取。
    let id: String

    /// 读取两侧的图片字节或缺失的 LFS 对象信息。
    let load: () async throws -> DiffImageContents

    /// 当前仓库会话共享的只读 Diff 缓存；仅用于变更集图片对照（`.top`），独立测试未注入时为空。
    @Environment(\.readOnlyDiffCache)
    private var readOnlyDiffCache

    /// 已解码的两侧图片（按当前 `id` 绑定）；用于未命中缓存、独立视图或未下载 LFS 占位态的局部展示。
    @State
    private var loaded: (id: String, images: ImagePair)? = nil

    /// 读取或解码失败的标识；切换 `id` 时自动失效。
    @State
    private var failedID: String? = nil

    /// 当前比较方式。
    @State
    private var mode = Mode.twoUp

    /// One-Up 显示新的一侧；切到 One-Up 时先显示旧的一侧。
    @State
    private var showsNew = false

    /// 图片区的大小，用来算放不下时的缩小比例。
    @State
    private var areaSize = CGSize.zero

    /// 动作条、图片区与读取状态。
    var body: some View {
        let cachedPair = activeCache?.image(for: ReadOnlyDiffCache.ImageKey(id: id))
        let resolvedImages: ImagePair? = cachedPair.map(ImagePair.init)
            ?? (loaded?.id == id ? loaded?.images : nil)
        let isFailed = resolvedImages == nil && failedID == id
        let centersContent = !isFailed && (resolvedImages?.hasDecodedImage ?? false)

        VStack(spacing: 0) {
            if placement == .top {
                actionBar(images: resolvedImages).frame(height: 30)
                Divider()
            }

            // 工作区里图片区占满动作条以上的空间，变更集里按图片高度排列；图片连同标签与说明在区内竖直居中。
            content(images: resolvedImages, failed: isFailed)
                .frame(
                    maxWidth: .infinity,
                    maxHeight: placement == .bottom ? .infinity : nil,
                    alignment: centersContent ? .center : .top
                )
                .background(Color(nsColor: .controlBackgroundColor))
                .onGeometryChange(for: CGSize.self) {
                    $0.size
                } action: {
                    areaSize = $0
                }

            if placement == .bottom {
                Divider()
                actionBar(images: resolvedImages).frame(height: 40)
            }
        }
        .task(id: id) { await reload() }
    }

    /// 仅变更集只读图片（`.top`）使用会话级缓存，工作区可变图片（`.bottom`）始终直读最新快照。
    private var activeCache: ReadOnlyDiffCache? {
        placement == .top ? readOnlyDiffCache : nil
    }

    /// 仓库里的图片文件：Git 判定为二进制或属于 Git LFS 指针变更，且扩展名属于图片类型。
    nonisolated static func isImage(_ file: DiffFile, path: String) -> Bool {
        (file.isBinary || file.isLFSPointerDiff) && isImageExtension(path)
    }

    /// 路径的文件名扩展名是否属于图片类型；目录名里的点号与无基名隐藏文件不视为扩展名。
    nonisolated static func isImageExtension(_ path: String) -> Bool {
        let fileName = path.split(separator: "/").last ?? ""

        guard let dot = fileName.lastIndex(of: "."), dot > fileName.startIndex else {
            return false
        }

        let pathExtension = String(fileName[fileName.index(after: dot)...]).lowercased()

        guard !pathExtension.isEmpty else {
            return false
        }

        if UTType(filenameExtension: pathExtension)?.conforms(to: .image) ?? false {
            return true
        }

        return fallbackImageExtensions.contains(pathExtension)
    }

    /// 读取中、失败、LFS 对象未下载与两种比较方式。
    @ViewBuilder
    private func content(images: ImagePair?, failed: Bool) -> some View {
        if failed {
            Text(AppLocalization.text("diff.imageFailed"))
                .foregroundStyle(.secondary)
                .padding(20)
        } else if let images {
            if images.hasDecodedImage {
                let sides = visibleSides(images)
                let scale = scale(of: sides)

                HStack(alignment: .top, spacing: 8) {
                    ForEach(sides, id: \.label) {
                        ImageDiffPane(side: $0, scale: scale)
                    }
                }
            } else {
                Text(AppLocalization.text("diff.imageLFSUnavailable"))
                    .foregroundStyle(.secondary)
                    .padding(20)
            }
        } else {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text(AppLocalization.text("diff.loadingImage"))
                    .font(.system(size: 13))
                    .foregroundStyle(.secondary)
            }
            .padding(20)
        }
    }

    /// 两侧都在且至少一侧有可显示图片时才出现比较方式与 One-Up 的版本切换；两组分段控件用常规尺寸，相隔 7 pt。
    @ViewBuilder
    private func actionBar(images: ImagePair?) -> some View {
        HStack(spacing: 7) {
            if let images, images.old != nil, images.new != nil, images.hasDecodedImage {
                Picker(AppLocalization.text("diff.imageMode"), selection: $mode) {
                    Text(AppLocalization.text("diff.twoUp")).tag(Mode.twoUp)
                    Text(AppLocalization.text("diff.oneUp")).tag(Mode.oneUp)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()

                if mode == .oneUp {
                    Picker(AppLocalization.text("diff.imageSide"), selection: $showsNew) {
                        Text(AppLocalization.text("diff.old")).tag(false)
                        Text(AppLocalization.text("diff.new")).tag(true)
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .fixedSize()
                }
            }

            Spacer(minLength: 0)
        }
        .padding(.horizontal, 20)
    }

    /// 当前要显示的版本：Two-Up 两侧都显示，One-Up 只显示选中的一侧，单侧图片只有那一侧。
    private func visibleSides(_ images: ImagePair) -> [ImageSide] {
        let old = images.old.map { ImageSide(label: "diff.oldLabel", content: $0) }
        let new = images.new.map { ImageSide(label: "diff.newLabel", content: $0) }

        guard let old, let new else {
            return [old, new].compactMap(\.self)
        }

        return mode == .twoUp ? [old, new] : [showsNew ? new : old]
    }

    /// 像素数当点数显示，放不下时各图按同一比例缩小。
    ///
    /// 横向两边各留 40 pt、图间隔 8 pt，并扣除未下载 LFS 占位框的固定宽度；竖向扣除标签与说明占的高度，变更集里图片最高 480 pt。
    private func scale(of sides: [ImageSide]) -> CGFloat {
        let decodedImages = sides.compactMap(\.decodedImage)
        let width = decodedImages.reduce(0) { $0 + $1.pixels.width }
        let height = decodedImages.map(\.pixels.height).max() ?? 0
        let placeholders = sides.count - decodedImages.count
        let reservedWidth = CGFloat(placeholders) * ImageDiffPane.placeholderSize.width

        guard width > 0, height > 0, areaSize.width > 0 else {
            return 1
        }

        let availableWidth = areaSize.width - 80 - 8 * CGFloat(sides.count - 1) - reservedWidth
        let availableHeight = placement == .bottom ? areaSize.height - ImageDiffPane.chromeHeight : 480

        return max(0, min(1, availableWidth / width, availableHeight / height))
    }

    /// 读取字节并解码；命中缓存时直接短路，任何已读到字节的一侧解码失败都按读取失败处理，缺失 LFS 对象不写回缓存。
    private func reload() async {
        let cacheKey = ReadOnlyDiffCache.ImageKey(id: id)

        if let activeCache, let cached = activeCache.image(for: cacheKey) {
            // 将命中缓存的解码结果同步保留至局部状态，避免在屏期间被图片桶淘汰后重绘回退为加载占位。
            if loaded?.id != id {
                loaded = (id, ImagePair(cached))
            }

            if failedID == id {
                failedID = nil
            }

            return
        }

        if loaded?.id != id {
            loaded = nil
        }

        if failedID == id {
            failedID = nil
        }

        do {
            let contents = try await load()
            let old = try contents.old.map(DecodedSide.init)
            let new = try contents.new.map(DecodedSide.init)

            guard !Task.isCancelled else {
                return
            }

            let pair = ImagePair(old: old, new: new)

            if old == nil, new == nil {
                loaded = nil
                failedID = id
                return
            }

            loaded = (id, pair)
            failedID = nil

            // 仅当两侧均不含未下载的 Git LFS 占位且至少一侧解码成功时写回会话缓存。
            if let cacheable = pair.cacheablePair {
                activeCache?.storeImage(cacheable, for: cacheKey)
            }
        } catch {
            guard !Task.isCancelled else {
                return
            }

            loaded = nil
            failedID = id
        }
    }
}

// MARK: - ImageDiffPane

/// 一侧内容：顶部标签、衬棋盘格并描边的图片（或未下载 LFS 对象的占位框）与底部的尺寸说明。
private struct ImageDiffPane: View {
    /// 标签与说明连同上下边距占的高度：标签 20 + 16 + 20，说明 30 + 18 + 16。
    static let chromeHeight: CGFloat = 56 + 64

    /// 单侧 LFS 对象未下载时的占位框尺寸。
    static let placeholderSize = CGSize(width: 240, height: 160)

    /// 要显示的版本。
    let side: ImageSide

    /// 像素数换成点数后的缩小比例。
    let scale: CGFloat

    /// 竖向依次是上边距、标签、间隔、图片或占位框、说明与下边距。
    var body: some View {
        VStack(spacing: 0) {
            Text(AppLocalization.text(side.label))
                .font(.system(size: 14))
                .foregroundStyle(.secondary)
                .frame(height: 16)
                .padding(.top, 20)
                .padding(.bottom, 20)

            preview

            // 说明在图片下方 30 pt，按自然宽度排，不随图片宽度截断
            Text(description)
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .fixedSize()
                .frame(height: 18)
                .padding(.top, 30)
                .padding(.bottom, 16)
        }
        .accessibilityElement(children: .combine)
    }

    /// 已解码图片或未下载 LFS 对象的占位框。
    @ViewBuilder
    private var preview: some View {
        switch side.content {
        case .image(let decoded):
            Image(nsImage: decoded.image)
                .resizable()
                .interpolation(.high)
                .frame(
                    width: decoded.pixels.width * scale,
                    height: decoded.pixels.height * scale
                )
                .background(CheckerboardView())
                .border(AppPalette.color("general_border_color"), width: 1)

        case .missingLFSObject:
            Text(AppLocalization.text("diff.imageLFSUnavailable"))
                .font(.system(size: 13))
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .padding(16)
                .frame(width: Self.placeholderSize.width, height: Self.placeholderSize.height)
                .background(Color(nsColor: .windowBackgroundColor))
                .border(AppPalette.color("general_border_color"), width: 1)
        }
    }

    /// 像素尺寸与文件大小；未下载的 LFS 对象只显示指针声明的文件大小。
    private var description: String {
        switch side.content {
        case .image(let decoded):
            AppLocalization.text(
                "diff.imageSize",
                Int(decoded.pixels.width),
                Int(decoded.pixels.height),
                ByteCountFormatter.string(fromByteCount: Int64(decoded.data.count), countStyle: .file)
            )

        case .missingLFSObject(let pointer):
            ByteCountFormatter.string(fromByteCount: pointer.size, countStyle: .file)
        }
    }
}

// MARK: - CheckerboardView

/// 透明图片下方的棋盘格，每格 8 pt。
private struct CheckerboardView: View {
    /// 白底上交错绘制灰格。
    var body: some View {
        Canvas { context, size in
            let square = 8.0
            let background = AppPalette.color("repository_diff_image_checkerboard_background_color")
            let tile = AppPalette.color("repository_diff_image_checkerboard_square_color")

            context.fill(Path(CGRect(origin: .zero, size: size)), with: .color(background))

            let rows = Int((size.height / square).rounded(.up))
            let columns = Int((size.width / square).rounded(.up))

            for row in 0 ..< rows {
                for column in 0 ..< columns where (row + column).isMultiple(of: 2) {
                    let rect = CGRect(
                        x: Double(column) * square,
                        y: Double(row) * square,
                        width: square,
                        height: square
                    )

                    context.fill(Path(rect), with: .color(tile))
                }
            }
        }
    }
}

// MARK: - DecodedImage

/// 解码后的一侧图片、它的像素尺寸与原始字节。
struct DecodedImage {
    /// 图片。
    let image: NSImage

    /// 像素尺寸；矢量图等没有像素数的取点数。
    let pixels: CGSize

    /// 原始字节，用于显示文件大小。
    let data: Data

    /// 估算图片在内存中的字节占用：解码位图像素（宽 × 高 × 4）加原始字节数。
    var estimatedBytes: Int {
        let width = max(0, Int(pixels.width.rounded(.up)))
        let height = max(0, Int(pixels.height.rounded(.up)))
        let (pixelCount, pixelOverflow) = width.multipliedReportingOverflow(by: height)
        let (bitmapBytes, bitmapOverflow) = pixelCount.multipliedReportingOverflow(by: 4)

        if pixelOverflow || bitmapOverflow {
            return Int.max
        }

        let (total, totalOverflow) = bitmapBytes.addingReportingOverflow(data.count)
        return totalOverflow ? Int.max : total
    }

    /// 不能解码的数据视为读取失败。
    init(_ data: Data) throws {
        guard let image = NSImage(data: data) else {
            throw CocoaError(.fileReadCorruptFile)
        }

        self.image = image
        self.data = data

        // 位图取第一份表示的像素数
        if
            let representation = image.representations.first,
            representation.pixelsWide > 0,
            representation.pixelsHigh > 0
        {
            pixels = CGSize(width: representation.pixelsWide, height: representation.pixelsHigh)
        } else {
            pixels = image.size
        }
    }
}

// MARK: - DecodedSide

/// 单侧的解码结果：图片或尚未下载的 LFS 对象。
private enum DecodedSide {
    /// 已解码图片。
    case image(DecodedImage)

    /// 指向未下载的 LFS 对象。
    case missingLFSObject(LFSPointer)

    /// 这一侧是否包含已解码图片。
    var decodedImage: DecodedImage? {
        if case .image(let image) = self {
            return image
        }

        return nil
    }

    /// 由读取结果构造单侧解码状态；原始字节无法解码为图片时抛错。
    init(_ content: DiffImageSideContent) throws {
        switch content {
        case .data(let data):
            self = .image(try DecodedImage(data))

        case .missingLFSObject(let pointer):
            self = .missingLFSObject(pointer)
        }
    }
}

// MARK: - ImagePair

/// 旧、新两侧，新增或删除的图片只有一侧。
private struct ImagePair {
    /// 旧版。
    let old: DecodedSide?

    /// 新版。
    let new: DecodedSide?

    /// 至少一侧已解码出图片。
    var hasDecodedImage: Bool {
        old?.decodedImage != nil || new?.decodedImage != nil
    }

    /// 两侧均不含未下载的 Git LFS 占位且至少一侧解码成功时，转换为可缓存的图片对。
    var cacheablePair: ImageDiffPair? {
        if case .missingLFSObject = old {
            return nil
        }

        if case .missingLFSObject = new {
            return nil
        }

        let pair = ImageDiffPair(old: old?.decodedImage, new: new?.decodedImage)
        return pair.hasDecodedImage ? pair : nil
    }

    /// 直接装配两侧解码状态。
    init(old: DecodedSide?, new: DecodedSide?) {
        self.old = old
        self.new = new
    }

    /// 从已缓存的已解码图片对构造视图展示状态。
    init(_ cached: ImageDiffPair) {
        old = cached.old.map(DecodedSide.image)
        new = cached.new.map(DecodedSide.image)
    }
}

// MARK: - ImageSide

/// 一个待显示的版本。
private struct ImageSide {
    /// 顶部标签的资源键，同时作为标识。
    let label: String

    /// 单侧解码状态。
    let content: DecodedSide

    /// 已解码图片；未下载的 LFS 对象返回 nil。
    var decodedImage: DecodedImage? {
        content.decodedImage
    }
}
