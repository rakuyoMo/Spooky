import Foundation

// MARK: - CommitObjects

/// `cat-file --batch` 读出的提交对象。
package enum CommitObjects {
    /// 解析 `cat-file --batch` 的输出：每个对象一行 “哈希 类型 大小”，随后是内容与一个换行；不存在的对象只有 “哈希 missing”。
    package static func parse(_ data: Data) throws -> [(id: String, content: Data)] {
        var objects: [(id: String, content: Data)] = []
        var cursor = data.startIndex

        while cursor < data.endIndex {
            guard let newline = data[cursor...].firstIndex(of: 10) else {
                throw RepositoryReadError.malformedOutput("cat-file")
            }

            let header = String(decoding: data[cursor ..< newline], as: UTF8.self).split(separator: " ")
            cursor = data.index(after: newline)

            if header.count == 2, header[1] == "missing" {
                continue
            }

            guard
                header.count == 3,
                GitObjectID.isValid(String(header[0])),
                let size = Int(header[2]), size >= 0,
                data.distance(from: cursor, to: data.endIndex) > size
            else { throw RepositoryReadError.malformedOutput("cat-file") }

            let end = data.index(cursor, offsetBy: size)

            guard data[end] == 10 else {
                throw RepositoryReadError.malformedOutput("cat-file")
            }

            objects.append((String(header[0]), Data(data[cursor ..< end])))
            cursor = data.index(after: end)
        }

        return objects
    }

    /// 提交头部（第一个空行之前）带有签名头。
    package static func hasSignature(_ content: Data) -> Bool {
        let head = content.range(of: Data("\n\n".utf8)).map { content[..<$0.lowerBound] } ?? content[...]

        return head.split(separator: 10).contains {
            $0.starts(with: Data("gpgsig ".utf8)) || $0.starts(with: Data("gpgsig-sha256 ".utf8))
        }
    }
}

// MARK: - TagVerification

/// `verify-tag --raw` 的结果：OpenPGP 为 `[GNUPG:]` 状态行，SSH 为 ssh-keygen 的说明。
package enum TagVerification {
    /// OpenPGP 状态关键字对应的结果，与提交的 `%G?` 使用同一套字母。
    private static let statuses: [String: SignatureStatus] = [
        "GOODSIG": .good, "BADSIG": .bad, "EXPSIG": .expiredSignature,
        "EXPKEYSIG": .expiredKey, "REVKEYSIG": .revokedKey, "ERRSIG": .cannotCheck,
    ]

    /// 按标准错误的内容归类；没有可识别的签名输出时，退出码为 0 也不当作有效签名。
    package static func parse(_ result: GitCommandResult) -> CommitSignature {
        let text = String(decoding: result.standardError, as: UTF8.self)

        if text.contains("[GNUPG:] ") {
            return openPGP(text)
        }

        return ssh(text)
    }

    /// OpenPGP：好签名在信任级别未定义或为 never 时与 Git 一样记为可信度未知。
    private static func openPGP(_ text: String) -> CommitSignature {
        var status = SignatureStatus.cannotCheck
        var signer = ""
        var key = ""
        var fingerprint = ""
        var primaryFingerprint = ""
        var trusted = false

        for line in text.split(separator: "\n") where line.hasPrefix("[GNUPG:] ") {
            let parts = line.split(separator: " ", omittingEmptySubsequences: false).map(String.init)

            guard parts.count > 1 else {
                continue
            }

            if let value = statuses[parts[1]], parts.count > 2 {
                status = value
                key = parts[2]
                signer = parts[1] == "ERRSIG" ? "" : parts.dropFirst(3).joined(separator: " ")
            } else if parts[1] == "VALIDSIG", parts.count > 11 {
                fingerprint = parts[2]
                primaryFingerprint = parts[11]
            } else if ["TRUST_MARGINAL", "TRUST_FULLY", "TRUST_ULTIMATE"].contains(parts[1]) {
                trusted = true
            }
        }

        if status == .good, !trusted {
            status = .unknownValidity
        }

        return CommitSignature(
            status: status,
            signer: signer,
            key: key,
            primaryFingerprint: primaryFingerprint,
            fingerprint: fingerprint
        )
    }

    /// SSH：“Good "git" signature for <身份> with <类型> key <指纹>” 有效；没有 “for” 的是不在 allowed signers 里的密钥。
    private static func ssh(_ text: String) -> CommitSignature {
        let lines = text.split(separator: "\n").map(String.init)
        let good = "Good \"git\" signature "

        if let line = lines.first(where: { $0.hasPrefix(good) }) {
            let key = line.split(separator: " ").last.map(String.init) ?? ""
            let rest = line.dropFirst(good.count)

            guard
                rest.hasPrefix("for "),
                let with = rest.range(of: " with ", options: .backwards)
            else { return CommitSignature(status: .unknownValidity, key: key, fingerprint: key) }

            return CommitSignature(
                status: .good,
                signer: String(rest[rest.index(rest.startIndex, offsetBy: 4) ..< with.lowerBound]),
                key: key,
                fingerprint: key
            )
        }

        if text.contains("no signature found") || text.contains("cannot verify a non-tag object") {
            return CommitSignature(status: .unsigned)
        }

        if text.contains("incorrect signature") || text.contains("Signature verification failed") {
            return CommitSignature(status: .bad)
        }

        return CommitSignature(status: .cannotCheck)
    }
}
