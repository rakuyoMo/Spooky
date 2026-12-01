import SpookyDomain
extension RemoteCommandChannel {
    /// 发送到包装器的帧由领域模块按协议编码。
    typealias Frame = RemoteCommandFrames.Frame

    /// 来自包装器的帧可由操作系统无关的解析器分块读取。
    typealias FrameReader = RemoteCommandFrames.FrameReader
}
