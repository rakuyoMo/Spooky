//! 语言别名、路径识别、`.h` 头文件标记、`#!` 解释器与无扩展名自动探测测试。

use crate::runtime::CancelToken;

use super::{
    PathLanguage, SyntaxStyle, UNKNOWN_FILE_LIMIT, detect_language, highlight_lines,
    interpreter_language, language_for_path, language_named, may_color_diff, path_language,
};

#[test]
fn language_named_resolves_case_insensitive_aliases_and_rejects_unknown() {
    let cases = [
        ("Swift", Some("Swift")),
        ("SWIFT", Some("Swift")),
        ("C++", Some("C++")),
        ("cpp", Some("C++")),
        ("hpp", Some("C++")),
        ("cxx", Some("C++")),
        ("Objective-C", Some("Objective-C")),
        ("objectivec", Some("Objective-C")),
        ("objc", Some("Objective-C")),
        ("obj-c++", Some("Objective-C")),
        ("mm", Some("Objective-C")),
        ("C#", Some("C#")),
        ("csharp", Some("C#")),
        ("cs", Some("C#")),
        ("F#", Some("F#")),
        ("fsharp", Some("F#")),
        ("JavaScript", Some("JavaScript")),
        ("js", Some("JavaScript")),
        ("mjs", Some("JavaScript")),
        ("TypeScript", Some("TypeScript")),
        ("ts", Some("TypeScript")),
        ("tsx", Some("TypeScriptReact")),
        ("Python", Some("Python")),
        ("py", Some("Python")),
        ("Rust", Some("Rust")),
        ("rs", Some("Rust")),
        ("Bash", Some("Bourne Again Shell (bash)")),
        ("sh", Some("Bourne Again Shell (bash)")),
        ("zsh", Some("Bourne Again Shell (bash)")),
        ("shell", Some("Bourne Again Shell (bash)")),
        ("Dockerfile", Some("Dockerfile")),
        ("docker", Some("Dockerfile")),
        ("Makefile", Some("Makefile")),
        ("mk", Some("Makefile")),
        ("PHP", Some("PHP")),
        ("php-template", Some("PHP")),
        ("SQL", Some("SQL")),
        ("pgsql", Some("SQL")),
        ("x86asm", Some("x86_64 Assembly")),
        ("TOML", Some("TOML")),
        ("YAML", Some("YAML")),
        ("yml", Some("YAML")),
        ("JSON", Some("JSON")),
        ("HTML", Some("HTML")),
        ("XML", Some("XML")),
        ("SVG", Some("XML")),
        ("plist", Some("XML")),
        ("Diff", Some("Diff")),
        ("patch", Some("Diff")),
        ("plaintext", Some("plaintext")),
        ("txt", Some("plaintext")),
        ("plain text", Some("plaintext")),
        ("nonexistent-syntax-xyz", None),
        ("", None),
    ];

    for (input, expected) in cases {
        assert_eq!(
            language_named(input).as_deref(),
            expected,
            "alias lookup failed for {input:?}"
        );
    }
}

#[test]
fn path_language_handles_filenames_headers_windows_paths_and_plaintext() {
    assert_eq!(
        path_language("src/Makefile", None),
        PathLanguage::Language("Makefile".to_owned())
    );
    assert_eq!(
        path_language("deploy/Containerfile", None),
        PathLanguage::Language("Dockerfile".to_owned())
    );
    assert_eq!(
        path_language(r"C:\repo\ios\Podfile", None),
        PathLanguage::Language("Ruby".to_owned())
    );
    assert_eq!(
        path_language(".gitconfig", None),
        PathLanguage::Language("INI".to_owned())
    );
    assert_eq!(
        path_language("CMakeLists.txt", None),
        PathLanguage::Language("CMake".to_owned())
    );
    assert_eq!(
        path_language("Cargo.lock", None),
        PathLanguage::Language("TOML".to_owned())
    );

    assert_eq!(path_language("notes.txt", None), PathLanguage::Plaintext);
    assert_eq!(language_for_path("notes.txt", Some("fn main() {}")), None);
    assert_eq!(path_language("README", None), PathLanguage::Unknown);
    assert_eq!(path_language("legacy.vbe", None), PathLanguage::Unknown);

    // `.h` 文件中的 Objective-C 标记不受 20,000 字符上限限制
    let long_objc_header = format!(
        "// {}\n@class MyView;\n",
        "a".repeat(UNKNOWN_FILE_LIMIT + 500)
    );
    assert_eq!(
        path_language(r"include\MyView.h", Some(&long_objc_header)),
        PathLanguage::Language("Objective-C".to_owned())
    );
    assert_eq!(
        path_language("include/MyView.h", Some("namespace a {}\n")),
        PathLanguage::Language("C++".to_owned())
    );

    assert!(!may_color_diff(true, "a.swift", "a.swift"));
    assert!(!may_color_diff(false, "a.txt", "b.txt"));
    assert!(may_color_diff(false, "a.txt", "b.h"));
}

#[test]
fn interpreter_and_content_detection_cover_shebang_formats_and_prose() {
    assert_eq!(
        interpreter_language("#!/usr/bin/env -S python3.12\nprint(1)").as_deref(),
        Some("Python")
    );
    assert_eq!(
        interpreter_language("#!/bin/bash\necho hi").as_deref(),
        Some("Bourne Again Shell (bash)")
    );
    assert_eq!(
        interpreter_language("#!/usr/bin/node\nconsole.log(1)").as_deref(),
        Some("JavaScript")
    );

    let dockerfile =
        "FROM node:22\nWORKDIR /app\nCOPY . .\nRUN npm install\nCMD [\"node\", \"index.js\"]";
    let detected_docker = language_for_path("build", Some(dockerfile));
    assert_eq!(detected_docker.as_deref(), Some("Dockerfile"));

    let docker_lines = highlight_lines(dockerfile, "Dockerfile", &CancelToken::new())
        .expect("dockerfile highlights");
    assert_eq!(
        docker_lines[0].first().and_then(|s| s.style),
        Some(SyntaxStyle::Keyword)
    );

    assert_eq!(
        detect_language("{\"name\": \"spooky\", \"count\": 1}").as_deref(),
        Some("JSON")
    );
    assert_eq!(
        detect_language("<!DOCTYPE html><html><body>hi</body></html>").as_deref(),
        Some("HTML")
    );
    assert_eq!(
        detect_language("<?xml version=\"1.0\"?><plist version=\"1.0\"></plist>").as_deref(),
        Some("XML")
    );
    assert_eq!(
        detect_language("--- a/foo\n+++ b/foo\n@@ -1 +1 @@\n-old\n+new").as_deref(),
        Some("Diff")
    );
    assert_eq!(
        detect_language(".PHONY: build\nbuild:\n\tcargo build").as_deref(),
        Some("Makefile")
    );

    // 超过未知文件上限的内容不执行自动识别
    let oversized_json = format!("{{\"k\":\"{}\"}}", "x".repeat(UNKNOWN_FILE_LIMIT));
    assert_eq!(language_for_path("unknown", Some(&oversized_json)), None);

    // 普通英文与中文散文不应误识别为编程语言
    assert_eq!(
        detect_language("This is an ordinary prose paragraph with a note: hello world."),
        None
    );
    assert_eq!(
        detect_language("这是一段普通的中文散文说明文字，没有任何代码或配置格式。"),
        None
    );
}
