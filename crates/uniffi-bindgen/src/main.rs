//! 构建期 UniFFI Swift 绑定生成工具入口。

/// 启动 UniFFI 官方 CLI 完成语言绑定与头文件生成。
fn main() {
    uniffi::uniffi_bindgen_main();
}
