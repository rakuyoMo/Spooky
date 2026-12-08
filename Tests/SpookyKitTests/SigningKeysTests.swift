import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - SigningKeysTests

/// 编辑身份档案时列出的签名密钥：只列能签名的密钥，写入的值要让 Git 选中同一把密钥。
struct SigningKeysTests {
    /// 两把私钥：第一把能签名，用户标识含转义的冒号与中文；第二把只能加密，不能用来签名。
    static let secretKeys = """
        sec:u:255:22:0123456789ABCDEF:1700000000:::u:::scESC:::+:::ed25519:::0:
        fpr:::::::::0A1B2C3D4E5F60718293A4B50123456789ABCDEF:
        grp:::::::::FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF:
        uid:r::::1690000000::AAAA::旧 名字 <old@example.invalid>::::::::::0:
        uid:u::::1700000000::BBBB::签名 人 (工作\\x3a 主力) <sign@example.invalid>::::::::::0:
        ssb:u:255:18:1111222233334444:1700000000::::::e:::+:::cv25519::
        fpr:::::::::9999999999999999999999991111222233334444:
        sec:e:255:22:FEDCBA9876543210:1500000000:1600000000::u:::sc:::+:::ed25519:::0:
        fpr:::::::::FEDCBA9876543210FEDCBA9876543210FEDCBA98:
        uid:e::::1500000000::CCCC::过期 <expired@example.invalid>::::::::::0:

        """

    /// 能签名的私钥按主密钥指纹写入，签名人取第一条未吊销的用户标识并还原转义，子密钥的指纹不会顶替主密钥；
    /// 截断的记录、出现在密钥之前的指纹与不是十六进制的指纹都不产生密钥，也不让解析中断。
    /// agent 的每行写成 `key::` 加这一行，注释里的空格与中文原样保留；没有密钥的提示与损坏的行跳过。
    @Test("解析 gpg 私钥与 ssh-add 公钥")
    func parsing() throws {
        let keys = SigningKeys.parseSecretKeys(Data(Self.secretKeys.utf8))

        #expect(keys.count == 1)
        #expect(keys.first?.format == .openpgp)
        #expect(keys.first?.value == "0A1B2C3D4E5F60718293A4B50123456789ABCDEF")
        #expect(keys.first?.fingerprint == keys.first?.value)
        #expect(keys.first?.signer == "签名 人 (工作: 主力) <sign@example.invalid>")

        // gpg 输出格式错误或为空时不列出密钥
        let malformed = """
            fpr:::::::::0A1B2C3D4E5F60718293A4B5C6D7E8F901234567:
            sec:u:255
            fpr:::::::::0A1B2C3D4E5F60718293A4B5C6D7E8F901234567:
            sec:u:255:22:0123456789ABCDEF:1700000000:::u:::scESC:::+:::ed25519:::0:
            fpr:::::::::不是指纹:
            """

        #expect(SigningKeys.parseSecretKeys(Data(malformed.utf8)).isEmpty)
        #expect(SigningKeys.parseSecretKeys(Data()).isEmpty)

        // ssh-add 列出的公钥：带注释与不带注释的各一行，其余行跳过
        let literal = Self.publicKey()
        let output = literal + " /Users/测试/.ssh/签名 key\n"
            + literal + "\n"
            + "The agent has no identities.\n"
            + "ssh-rsa " + literal.split(separator: " ")[1] + " 类型不符\n"
            + "ssh-ed25519 !!!不是Base64 坏行\n"

        let agent = SigningKeys.parseAgentKeys(Data(output.utf8))
        let first = try #require(agent.first)

        #expect(agent.count == 2)
        #expect(agent.allSatisfy { $0.format == .ssh })
        #expect(first.comment == "/Users/测试/.ssh/签名 key")
        #expect(agent.last?.comment == nil)

        // 写入的值是 key:: 加列出的那一行，有注释时带着注释；公钥行就是那一行，OpenPGP 密钥没有公钥行
        #expect(first.value == "key::" + literal + " /Users/测试/.ssh/签名 key")
        #expect(agent.last?.value == "key::" + literal)
        #expect(first.publicKeyLine == literal + " /Users/测试/.ssh/签名 key")
        #expect(keys.first?.publicKeyLine == nil)

        // 写入的值按 Git 的写法会被认成 SSH 格式
        #expect(SigningFormat(key: first.value) == .ssh)
    }

    /// 配置里写的指纹、长短 ID、`0x` 前缀与 `!` 后缀都指向同一把 OpenPGP 密钥；SSH 只认类型与公钥，注释不同或没有注释都是同一把。
    @Test("配置值与密钥的对应")
    func matchesConfiguredValues() throws {
        let openPGP = try #require(SigningKeys.parseSecretKeys(Data(Self.secretKeys.utf8)).first)

        for value in ["0a1b2c3d4e5f60718293a4b50123456789abcdef", "0x89ABCDEF", "0123456789ABCDEF!"] {
            #expect(openPGP.matches(value))
        }

        for value in ["ABCDEF", "sign@example.invalid", "11112222"] {
            #expect(!openPGP.matches(value))
        }

        // agent 里的密钥带注释，写入的值随之带着注释；配置里没有注释或注释不同仍是这一把
        let literal = Self.publicKey()
        let ssh = try #require(SigningKeys.parseAgentKeys(Data((literal + " me@laptop").utf8)).first)

        #expect(ssh.matches("key::" + literal + " 别的注释"))
        #expect(ssh.matches("key::" + literal))
        #expect(ssh.matches(literal))
        #expect(!ssh.matches("key::" + Self.publicKey(seed: 7)))
        #expect(!ssh.matches("~/.ssh/id_ed25519.pub"))
        #expect(!openPGP.matches("key::" + literal))
    }

}

// MARK: - Helpers

extension SigningKeysTests {
    /// 按 OpenSSH 的线格式拼出一把 ed25519 公钥：类型名与 32 字节公钥各带 4 字节长度。
    ///
    /// 只用于解析与指纹计算，不是任何人在用的密钥，也不对应私钥。
    static func publicKey(seed: UInt8 = 1) -> String {
        let type = Array("ssh-ed25519".utf8)
        let key = (0 ..< 32).map { UInt8($0) &+ seed }

        func field(_ bytes: [UInt8]) -> [UInt8] {
            withUnsafeBytes(of: UInt32(bytes.count).bigEndian, Array.init) + bytes
        }

        return "ssh-ed25519 " + Data(field(type) + field(key)).base64EncodedString()
    }
}
