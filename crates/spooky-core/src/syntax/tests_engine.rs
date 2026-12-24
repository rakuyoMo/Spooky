//! UTF-16 码元边界对齐、CRLF/超长行/JSON 非法回退与大文件并行状态收敛等价性测试。

use crate::runtime::CancelToken;

use super::engine::highlight_lines_sequential;
use super::{SyntaxSpan, SyntaxStyle, highlight_lines, language_for_path};

/// 按 UTF-16 码元还原单行中带样式的片段文字映射。
fn styled_slices(line: &str, spans: &[SyntaxSpan]) -> Vec<(String, SyntaxStyle)> {
    let units: Vec<u16> = line.encode_utf16().collect();
    let mut offset = 0usize;
    let mut result = Vec::new();

    for span in spans {
        let end = (offset + span.length as usize).min(units.len());

        if let Some(style) = span.style {
            let text = String::from_utf16_lossy(&units[offset..end]);
            result.push((text, style));
        }

        offset = end;
    }

    result
}

/// 断言逐行片段长度之和严格等于每一行的 UTF-16 码元数。
fn assert_utf16_coverage(text: &str, lines_out: &[Vec<SyntaxSpan>]) {
    let raw_lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines_out.len(), raw_lines.len());

    for (line, spans) in raw_lines.iter().zip(lines_out.iter()) {
        let total: u32 = spans.iter().map(|span| span.length).sum();
        let expected = u32::try_from(line.encode_utf16().count()).expect("fits u32");
        assert_eq!(total, expected, "UTF-16 length mismatch on line {line:?}");
    }
}

#[test]
fn utf16_alignment_crlf_long_lines_and_pbxproj_fallback() {
    let cancel = CancelToken::new();

    // 1. 多字节中文与代理对 Emoji 的精确 UTF-16 对齐
    let swift_line = "let 名 = \"中文😀\"; let x = 1 // 注释 😀";
    let swift = highlight_lines(swift_line, "swift", &cancel).expect("swift highlights");
    assert_utf16_coverage(swift_line, &swift);

    let swift_tokens = styled_slices(swift_line, &swift[0]);
    assert!(swift_tokens.contains(&("\"中文😀\"".to_owned(), SyntaxStyle::String)));
    assert!(swift_tokens.contains(&("1".to_owned(), SyntaxStyle::Number)));
    assert!(swift_tokens.contains(&("// 注释 😀".to_owned(), SyntaxStyle::Comment)));

    // 2. HTML 实体字符在源码中仍按原始单码元对齐
    let js_line = "if (a < b && c > \"d\") { e = 'f' }";
    let js = highlight_lines(js_line, "javascript", &cancel).expect("js highlights");
    assert_utf16_coverage(js_line, &js);
    let js_tokens = styled_slices(js_line, &js[0]);
    assert!(js_tokens.contains(&("'f'".to_owned(), SyntaxStyle::String)));

    // 3. 混合未闭合引号、CRLF、孤立 CR、Tab、空行、末尾换行与超长压缩单行
    let ultra_long = format!("let s = \"{}\"", "x".repeat(17_000));
    let mixed = format!(
        "a = \"未闭合 😀\r\n<b x='1'># ${{HOME}} `t` **s\r[x](y) /* 1.5e3 */ 0x1F @attr\n\n\t- key: [v] & &amp;\n{ultra_long}\n"
    );

    for ext in ["swift", "py", "html", "md", "sh", "yml", "rs", "ts", "cpp"] {
        let lang = language_for_path(&format!("file.{ext}"), None).expect("known extension");
        let result = highlight_lines(&mixed, &lang, &cancel).expect("highlights");
        assert_utf16_coverage(&mixed, &result);

        // 超长单行必须安全退回单个无样式纯文本片段
        let long_line_idx = mixed.split('\n').count() - 2;
        assert_eq!(
            result[long_line_idx],
            vec![SyntaxSpan {
                length: u32::try_from(ultra_long.encode_utf16().count()).unwrap(),
                style: None,
            }]
        );
    }

    // 4. OpenStep project.pbxproj 非法 JSON 记号触发整份文件纯文本回退
    let project = "// !$*UTF8*$!\n{\n  archiveVersion = 1;\n  value = \"中文😀\";\n}\n";
    let pbx_lang = language_for_path("project.pbxproj", Some(project)).expect("json");
    let pbx_spans = highlight_lines(project, &pbx_lang, &cancel).expect("pbxproj fallback");
    let pbx_lines: Vec<&str> = project.split('\n').collect();
    assert_eq!(pbx_spans.len(), pbx_lines.len());

    for (line, line_spans) in pbx_lines.iter().zip(pbx_spans.iter()) {
        if line.is_empty() {
            assert!(line_spans.is_empty());
        } else {
            assert_eq!(
                *line_spans,
                vec![SyntaxSpan {
                    length: u32::try_from(line.encode_utf16().count()).unwrap(),
                    style: None,
                }]
            );
        }
    }
}

#[test]
fn parallel_highlighting_matches_sequential_exactly_across_boundaries() {
    let cancel = CancelToken::new();

    // 1. 外层包裹整文件的 class，内部含跨 1,024 行边界的多行注释与多行字符串
    let mut swift_src = String::from("class Huge {\n");

    for idx in 0..3_200 {
        if idx == 1_018 {
            swift_src.push_str("    /* 跨分块边界多行注释开始\n");
        } else if idx == 1_032 {
            swift_src.push_str("       跨分块边界多行注释结束 */\n");
        } else if idx == 2_040 {
            swift_src.push_str("    let text = \"\"\"\n");
        } else if idx == 2_058 {
            swift_src.push_str("    \"\"\"\n");
        } else {
            swift_src.push_str(&format!("    let item{idx} = {idx} // 行 {idx}\n"));
        }
    }

    swift_src.push_str("}\n");

    let parallel_swift = highlight_lines(&swift_src, "swift", &cancel).expect("parallel swift");
    let sequential_swift =
        highlight_lines_sequential(&swift_src, "swift", &cancel).expect("seq swift");
    assert_eq!(parallel_swift, sequential_swift);

    // 2. 超过 3,000 行的 JSON 大对象
    let mut json_src = String::from("{\n");

    for idx in 0..3_100 {
        let comma = if idx + 1 == 3_100 { "" } else { "," };
        json_src.push_str(&format!("  \"key_{idx}\": {idx}{comma}\n"));
    }

    json_src.push_str("}\n");

    let parallel_json = highlight_lines(&json_src, "json", &cancel).expect("parallel json");
    let sequential_json = highlight_lines_sequential(&json_src, "json", &cancel).expect("seq json");
    assert_eq!(parallel_json, sequential_json);
}
