import Foundation
import SpookyDomain

extension GitRunner {
    /// 执行输出完全由参数中对象哈希决定的只读查询；成功结果按仓库缓存，失败与取消不缓存。
    func immutableRun(_ arguments: [String], input: Data? = nil) async throws -> Data {
        let key = ImmutableReadCache.Key(location: location, arguments: arguments, input: input)

        if let cached = await transport.immutableReads.value(for: key) {
            return cached
        }

        let output = try await run(arguments, input: input)
        await transport.immutableReads.store(output, for: key)
        return output
    }
}
