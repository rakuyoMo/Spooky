import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - WorkingCopyStatusTests

/// porcelain v2 输出的解析
struct WorkingCopyStatusTests {

    /// 格式不对的记录、空路径、截断记录与损坏的分支计数都必须让整份快照失败。
    @Test("格式不对的记录、分隔符、路径和分支头")
    func malformed() {
        #expect(throws: StatusParseError(record: "1 M.")) {
            try WorkingCopyStatus(porcelainV2: output("1 M."))
        }

        #expect(throws: StatusParseError(record: "1 X. N... 100644 100644 100644 aaaa bbbb a.txt")) {
            try WorkingCopyStatus(porcelainV2: output("1 X. N... 100644 100644 100644 aaaa bbbb a.txt"))
        }

        // 重命名记录后面缺了原路径
        #expect(throws: StatusParseError.self) {
            try WorkingCopyStatus(porcelainV2: output("2 R. N... 100644 100644 100644 aaaa aaaa R100 new.txt"))
        }

        // 原样的输出字节，包括缺少终止符与多余的 NUL
        let records = [
            "? missing terminator",
            "?\0",
            "? \0",
            "?file\0",
            "? file\0\0",
            "# branch.ab +x -1\0",
            "# branch.ab +1\0",
            "# branch.ab 1 -2\0",
            "# branch.head\0",
            "# branch.oid invalid\0",
            "2 R. N... 100644 100644 100644 aaaa aaaa R100 new.txt\0\0",
            "1 M. N... 100644 100644 100644 aaaa bbbb \0",
        ]

        for record in records {
            #expect(throws: StatusParseError.self) {
                try WorkingCopyStatus(porcelainV2: Data(record.utf8))
            }
        }
    }
}

// MARK: - Helpers

extension WorkingCopyStatusTests {
    /// 把若干条记录按 `-z` 的格式拼成 git 的输出：每条以 NUL 结尾
    private func output(_ records: String...) -> Data {
        Data(records.map { $0 + "\0" }.joined().utf8)
    }
}
