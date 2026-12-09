import Foundation
import SpookyDomain
import Testing

@testable import Spooky

// MARK: - ImageDiffViewTests

/// 图片 Diff 识别规则、文件头摘要与只读段过滤：覆盖 WebP 与 Git LFS 指针图片。
struct ImageDiffViewTests {
    /// 二进制与 Git LFS 指针图片（含 WebP 与大写扩展名）都识别为图片 Diff；
    /// 非图片 LFS 文件、普通文本图片源码与目录名带点的无扩展名文件不误判。
    @Test("WebP 与 Git LFS 指针的图片 Diff 识别")
    func imageDiffRecognition() throws {
        let oidOld = "8c81ac49183106eefadb2c639a1bed3b93c5b3795f74c35b1af821458e0c809e"
        let oidNew = "77677e89205f2f55d9fc425a95aa6a1dd16321db05f63287f21a1c9840fd2950"

        let lfsPatch = """
            diff --git a/shot.webp b/shot.webp
            index a5c5298e254f4f27115e0867d43c361d50d45ee9..f19ca90e52943075a1b6a7be5971a605e7d602ad 100644
            --- a/shot.webp
            +++ b/shot.webp
            @@ -1,3 +1,3 @@
             version https://git-lfs.github.com/spec/v1
            -oid sha256:\(oidOld)
            -size 97786
            +oid sha256:\(oidNew)
            +size 95770

            """
        let lfsDiff = try RepositoryDiff(patch: Data(lfsPatch.utf8))
        let lfsFile = try #require(lfsDiff.files.first)

        #expect(ImageDiffView.isImage(lfsFile, path: "website/assets/shot.webp"))
        #expect(ImageDiffView.isImage(lfsFile, path: "SCREENSHOT.WEBP"))
        #expect(ImageDiffView.isImage(lfsFile, path: "promo/frame.png"))
        #expect(!ImageDiffView.isImage(lfsFile, path: "video.mp4"))
        #expect(!ImageDiffView.isImage(lfsFile, path: "v1.webp/README"))
        #expect(!ImageDiffView.isImage(lfsFile, path: ".webp"))

        let binaryPatch = """
            diff --git a/shot.webp b/shot.webp
            index 1111111111111111111111111111111111111111..2222222222222222222222222222222222222222 100644
            Binary files a/shot.webp and b/shot.webp differ

            """
        let binaryFile = try #require(RepositoryDiff(patch: Data(binaryPatch.utf8)).files.first)
        #expect(ImageDiffView.isImage(binaryFile, path: "shot.webp"))
        #expect(!ImageDiffView.isImage(binaryFile, path: "archive.bin"))

        let textPatch = """
            diff --git a/icon.svg b/icon.svg
            index 1111111111111111111111111111111111111111..2222222222222222222222222222222222222222 100644
            --- a/icon.svg
            +++ b/icon.svg
            @@ -1,1 +1,1 @@
            -<svg/>
            +<svg width="16"/>

            """
        let textFile = try #require(RepositoryDiff(patch: Data(textPatch.utf8)).files.first)
        #expect(!ImageDiffView.isImage(textFile, path: "icon.svg"))

        // 只读视图跳过 LFS 图片的指针文本块，无论单栏还是两栏都只保留文件段头。
        for mode in DiffViewMode.allCases {
            let segments = DiffSegment.all(
                in: lfsDiff,
                viewMode: mode,
                omitsHunks: { ImageDiffView.isImage($0, path: "shot.webp") }
            )
            #expect(segments.count == 1)
        }

        // 文件头按二进制摘要展示，不再把指针文本的 2 行增删显示为代码统计。
        let summary = DiffSummary.text(for: lfsFile, treatsAsBinary: true)
        #expect(summary == AppLocalization.text("diff.summary.binary"))
    }
}
