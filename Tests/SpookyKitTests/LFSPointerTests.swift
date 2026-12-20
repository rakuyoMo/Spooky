import Foundation
import Testing

@testable import SpookyDomain

// MARK: - LFSPointerTests

/// 验证 `LFSPointer`、`DiffFile.lfsPointers` 与 `GitCommand.isReadOnly` 经 `SpookyServices` 的 FFI 薄桥接往返。
struct LFSPointerTests {
    /// 核对 `LFSPointer` 构造、`parse`、`parse(lines:)` 与非法输入拒收的 FFI 往返。
    @Test("LFSPointer FFI 往返")
    func parsePointerBridge() throws {
        let oid = "12c41c47b51f8ce16f93c1320343d1bcc18c346be1c2dc0b6da924da2b313906"
        let standard = """
            version https://git-lfs.github.com/spec/v1
            oid sha256:\(oid)
            size 180794

            """

        let parsed = try #require(LFSPointer.parse(Data(standard.utf8)))
        #expect(parsed.oid == oid)
        #expect(parsed.size == 180_794)
        #expect(parsed.objectRelativePath == "12/c4/\(oid)")

        let fromLines = try #require(
            LFSPointer.parse(lines: [
                Data("version https://git-lfs.github.com/spec/v1".utf8),
                Data("oid sha256:\(oid)".utf8),
                Data("size 0".utf8),
            ])
        )
        #expect(fromLines == LFSPointer(oid: oid, size: 0))

        #expect(LFSPointer.parse(Data("not a pointer\n".utf8)) == nil)
        #expect(LFSPointer(oid: "invalid", size: 1) == nil)
    }

    /// 核对 `DiffFile.lfsPointers` / `isLFSPointerDiff` 与 `GitCommand.isReadOnly` 的 FFI 往返。
    @Test("DiffFile 指针 Diff 识别与 config --type=path 只读判定")
    func diffFileLFSPointersBridge() throws {
        let oldOID = "8c81ac49183106eefadb2c639a1bed3b93c5b3795f74c35b1af821458e0c809e"
        let newOID = "77677e89205f2f55d9fc425a95aa6a1dd16321db05f63287f21a1c9840fd2950"

        // 修改指针。
        let modified = try firstDiffFile(
            """
            diff --git a/shot.webp b/shot.webp
            index a5c5298e254f4f27115e0867d43c361d50d45ee9..f19ca90e52943075a1b6a7be5971a605e7d602ad 100644
            --- a/shot.webp
            +++ b/shot.webp
            @@ -1,3 +1,3 @@
             version https://git-lfs.github.com/spec/v1
            -oid sha256:\(oldOID)
            -size 97786
            +oid sha256:\(newOID)
            +size 95770

            """
        )

        let modifiedPointers = try #require(modified.lfsPointers)
        #expect(modifiedPointers.old == LFSPointer(oid: oldOID, size: 97_786))
        #expect(modifiedPointers.new == LFSPointer(oid: newOID, size: 95_770))

        // 新增与删除指针。
        let added = try firstDiffFile(
            """
            diff --git a/shot.webp b/shot.webp
            new file mode 100644
            index 0000000000000000000000000000000000000000..f19ca90e52943075a1b6a7be5971a605e7d602ad
            --- /dev/null
            +++ b/shot.webp
            @@ -0,0 +1,3 @@
            +version https://git-lfs.github.com/spec/v1
            +oid sha256:\(newOID)
            +size 95770

            """
        )
        #expect(added.lfsPointers?.old == nil)
        #expect(added.lfsPointers?.new == LFSPointer(oid: newOID, size: 95_770))

        let deleted = try firstDiffFile(
            """
            diff --git a/shot.webp b/shot.webp
            deleted file mode 100644
            index a5c5298e254f4f27115e0867d43c361d50d45ee9..0000000000000000000000000000000000000000
            --- a/shot.webp
            +++ /dev/null
            @@ -1,3 +0,0 @@
            -version https://git-lfs.github.com/spec/v1
            -oid sha256:\(oldOID)
            -size 97786

            """
        )
        #expect(deleted.lfsPointers?.old == LFSPointer(oid: oldOID, size: 97_786))
        #expect(deleted.lfsPointers?.new == nil)
    }

    /// 核对非 LFS 指针 Diff 排斥与 `config --type=path` 只读判定的 FFI 往返。
    @Test("排除非 LFS 指针 Diff 与 config --type=path 只读判定")
    func nonLFSPointerDiffsBridge() throws {
        let oldOID = "8c81ac49183106eefadb2c639a1bed3b93c5b3795f74c35b1af821458e0c809e"
        let newOID = "77677e89205f2f55d9fc425a95aa6a1dd16321db05f63287f21a1c9840fd2950"

        // 普通文本、二进制与组合补丁均不应误判为指针 Diff。
        let textFile = try firstDiffFile(
            """
            diff --git a/icon.svg b/icon.svg
            index 1111111111111111111111111111111111111111..2222222222222222222222222222222222222222 100644
            --- a/icon.svg
            +++ b/icon.svg
            @@ -1,1 +1,1 @@
            -<svg/>
            +<svg width="10"/>

            """
        )
        #expect(!textFile.isLFSPointerDiff)

        let binaryFile = try firstDiffFile(
            """
            diff --git a/shot.webp b/shot.webp
            index 1111111111111111111111111111111111111111..2222222222222222222222222222222222222222 100644
            Binary files a/shot.webp and b/shot.webp differ

            """
        )
        #expect(!binaryFile.isLFSPointerDiff)

        let combinedFile = try firstDiffFile(
            """
            diff --cc shot.webp
            index 1111111111111111111111111111111111111111,2222222222222222222222222222222222222222..3333333333333333333333333333333333333333
            --- a/shot.webp
            +++ b/shot.webp
            @@@ -1,3 -1,3 +1,3 @@@
              version https://git-lfs.github.com/spec/v1
            --oid sha256:\(oldOID)
            --size 97786
            ++oid sha256:\(newOID)
            ++size 95770

            """
        )
        #expect(!combinedFile.isLFSPointerDiff)

        // `config --type=path` 只读查询允许绕过写队列。
        #expect(GitCommand.isReadOnly(["config", "-z", "--type=path", "--get-regexp", #"^lfs\.storage$"#]))
    }

    /// 解析单个文件段的统一 Diff。
    private func firstDiffFile(_ patch: String) throws -> DiffFile {
        try #require(RepositoryDiff(patch: Data(patch.utf8)).files.first)
    }
}
