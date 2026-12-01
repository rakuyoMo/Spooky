/// 由宿主解包 Git 生成的归档，保留目录结构与符号链接。
package protocol ArchiveExtractionPort: Sendable {
    /// 将 tar 解包到已创建的本机目录。
    static func extractTar(at source: String, into destination: String) async throws
}
