import Foundation
import Testing

@testable import SpookyDomain

// MARK: - LFSPointerTests

/// Git LFS 指针文件解析与 Diff 文件段指针变更识别。
struct LFSPointerTests {
    /// 合法的标准指针、CRLF 行尾、扩展键与零字节对象都能解析，并给出正确的分桶相对路径；
    /// 格式错误、大小写不符、重复键、超长内容或含 NUL 的输入一律拒绝。
    @Test("LFSPointer 解析合法与非法输入")
    func parsePointer() throws {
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

        // 兼容 CRLF 行尾、扩展字段与 0 字节文件。
        let extended = "version https://git-lfs.github.com/spec/v1\r\next-0-foo bar\r\noid sha256:\(oid)\r\nsize 0\r\n"
        let extendedParsed = try #require(LFSPointer.parse(Data(extended.utf8)))
        #expect(extendedParsed.oid == oid)
        #expect(extendedParsed.size == 0)

        let invalidInputs = [
            "",
            "version https://git-lfs.github.com/spec/v2\noid sha256:\(oid)\nsize 10\n",
            "version https://git-lfs.github.com/spec/v1\noid sha256:\(oid.uppercased())\nsize 10\n",
            "version https://git-lfs.github.com/spec/v1\noid sha256:abcd\nsize 10\n",
            "version https://git-lfs.github.com/spec/v1\noid md5:\(oid)\nsize 10\n",
            "version https://git-lfs.github.com/spec/v1\noid sha256:\(oid)\nsize -1\n",
            "version https://git-lfs.github.com/spec/v1\noid sha256:\(oid)\nsize abc\n",
            "version https://git-lfs.github.com/spec/v1\noid sha256:\(oid)\noid sha256:\(oid)\nsize 10\n",
            "version https://git-lfs.github.com/spec/v1\noid sha256:\(oid)\n",
            "version https://git-lfs.github.com/spec/v1\noid sha256:\(oid)\nsize 10\nextra\n",
            "version https://git-lfs.github.com/spec/v1\noid sha256:\(oid)\nsize 10\n" + String(repeating: "a", count: 1024),
        ]

        for input in invalidInputs {
            #expect(LFSPointer.parse(Data(input.utf8)) == nil)
        }

        // 含 NUL 字节的二进制内容不能被解析为指针。
        #expect(LFSPointer.parse(Data(standard.utf8) + Data([0])) == nil)
    }

    /// 修改、新增与删除的 LFS 指针 Diff 均能识别出两侧指针。
    @Test("DiffFile 识别修改、新增与删除的 LFS 指针变更")
    func diffFileLFSPointers() throws {
        let oldOID = "8c81ac49183106eefadb2c639a1bed3b93c5b3795f74c35b1af821458e0c809e"
        let newOID = "77677e89205f2f55d9fc425a95aa6a1dd16321db05f63287f21a1c9840fd2950"

        // 修改两个指针。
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

        // 新增指针。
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
        let addedPointers = try #require(added.lfsPointers)
        #expect(addedPointers.old == nil)
        #expect(addedPointers.new == LFSPointer(oid: newOID, size: 95_770))

        // 删除指针。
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
        let deletedPointers = try #require(deleted.lfsPointers)
        #expect(deletedPointers.old == LFSPointer(oid: oldOID, size: 97_786))
        #expect(deletedPointers.new == nil)
    }

    /// 普通文本、二进制与组合补丁不误判为指针 Diff；`config --type=path` 识别为只读查询。
    @Test("排除非 LFS 指针补丁与 config --type=path 只读识别")
    func nonLFSPointerDiffs() throws {
        let oldOID = "8c81ac49183106eefadb2c639a1bed3b93c5b3795f74c35b1af821458e0c809e"
        let newOID = "77677e89205f2f55d9fc425a95aa6a1dd16321db05f63287f21a1c9840fd2950"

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
