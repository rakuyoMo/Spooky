//! 全套 33 种语义样式映射、紧凑缓冲区无损往返与代表性语言作用域测试。

use crate::runtime::CancelToken;

use super::{SyntaxSpan, SyntaxStyle, decode_syntax_lines, encode_syntax_lines, highlight_lines};

fn collect_styles(text: &str, language: &str) -> Vec<(String, SyntaxStyle)> {
    let cancel = CancelToken::new();
    let lines = highlight_lines(text, language, &cancel).expect("should highlight");
    let mut collected = Vec::new();

    for (line, spans) in text.split('\n').zip(lines.iter()) {
        let units: Vec<u16> = line.encode_utf16().collect();
        let mut offset = 0usize;

        for span in spans {
            let end = (offset + span.length as usize).min(units.len());

            if let Some(style) = span.style {
                collected.push((String::from_utf16_lossy(&units[offset..end]), style));
            }

            offset = end;
        }
    }

    collected
}

#[test]
fn all_33_styles_and_planar_buffer_roundtrip_without_loss() {
    assert_eq!(SyntaxStyle::ALL.len(), 33);
    assert_eq!(SyntaxStyle::from_tag(0), None);
    assert_eq!(SyntaxStyle::from_tag(34), None);

    let mut sample_lines = vec![Vec::new()];

    for (idx, &style) in SyntaxStyle::ALL.iter().enumerate() {
        let tag = (idx + 1) as u8;
        assert_eq!(style.to_tag(), tag);
        assert_eq!(SyntaxStyle::from_tag(tag), Some(style));
        assert!(!style.as_key().is_empty());

        sample_lines.push(vec![
            SyntaxSpan {
                length: 3,
                style: Some(style),
            },
            SyntaxSpan {
                length: 2,
                style: None,
            },
        ]);
    }

    let encoded = encode_syntax_lines(&sample_lines);
    let decoded = decode_syntax_lines(&encoded).expect("valid encoded buffer");
    assert_eq!(decoded, sample_lines);

    assert!(encode_syntax_lines(&[]).is_empty());
    assert_eq!(decode_syntax_lines(&[]), Some(Vec::new()));
    assert_eq!(decode_syntax_lines(&[1, 2, 3]), None);
}

#[test]
fn representative_snippets_map_semantic_styles_accurately() {
    let swift_tokens = collect_styles(
        "@MainActor struct Preview {\n    func greet(name: String) -> Bool {\n        let msg = \"hi \\(name)\\n\"\n        return true\n    }\n}",
        "swift",
    );
    assert!(swift_tokens.contains(&("@MainActor".to_owned(), SyntaxStyle::Preprocessor)));
    assert!(swift_tokens.contains(&("struct".to_owned(), SyntaxStyle::Keyword)));
    assert!(swift_tokens.contains(&("func".to_owned(), SyntaxStyle::Keyword)));
    assert!(swift_tokens.contains(&("greet".to_owned(), SyntaxStyle::Function)));
    assert!(swift_tokens.contains(&("String".to_owned(), SyntaxStyle::Type)));
    assert!(swift_tokens.contains(&("let".to_owned(), SyntaxStyle::Keyword)));
    assert!(swift_tokens.contains(&("\\(name)".to_owned(), SyntaxStyle::Interpolation)));
    let js_literal = collect_styles("const ok = true;", "javascript");
    assert!(js_literal.contains(&("true".to_owned(), SyntaxStyle::Literal)));
    assert!(swift_tokens.contains(&("\\n\"".to_owned(), SyntaxStyle::String)));
    assert!(
        swift_tokens.iter().any(|(tok, _)| tok == "true"),
        "swift_tokens={swift_tokens:?}"
    );

    let html_tokens = collect_styles("<div class=\"btn\">ok</div>", "html");
    assert!(html_tokens.contains(&("div".to_owned(), SyntaxStyle::TagName)));
    assert!(html_tokens.contains(&("class".to_owned(), SyntaxStyle::AttributeName)));
    assert!(html_tokens.contains(&("\"btn\"".to_owned(), SyntaxStyle::AttributeValue)));

    let css_tokens = collect_styles("div.btn:hover { width: 10px; }", "css");
    assert!(css_tokens.contains(&("div".to_owned(), SyntaxStyle::CssTagSelector)));
    assert!(css_tokens.contains(&(".btn".to_owned(), SyntaxStyle::CssSelector)));
    assert!(css_tokens.contains(&(":hover".to_owned(), SyntaxStyle::CssTagSelector)));
    assert!(css_tokens.contains(&("width".to_owned(), SyntaxStyle::AttributeName)));
    assert!(css_tokens.contains(&("10px".to_owned(), SyntaxStyle::Number)));

    let md_tokens = collect_styles(
        "# Title\n\n- **b** *i* `c` [u](https://example.com)\n\n> q",
        "markdown",
    );
    assert!(md_tokens.contains(&("# Title".to_owned(), SyntaxStyle::Heading)));
    assert!(md_tokens.contains(&("-".to_owned(), SyntaxStyle::Delimiter)));
    assert!(md_tokens.contains(&("https://example.com".to_owned(), SyntaxStyle::Url)));
    assert!(
        md_tokens
            .iter()
            .any(|(_, s)| *s == SyntaxStyle::StronglyEmphasized)
    );
    assert!(md_tokens.iter().any(|(_, s)| *s == SyntaxStyle::Emphasized));
    assert!(md_tokens.iter().any(|(_, s)| *s == SyntaxStyle::CodeBlock));
    assert!(md_tokens.iter().any(|(_, s)| *s == SyntaxStyle::Quote));

    let diff_tokens = collect_styles("-old\n+new", "diff");
    assert!(
        diff_tokens
            .iter()
            .all(|(_, s)| *s == SyntaxStyle::Deletion || *s == SyntaxStyle::Addition)
    );

    let ruby_tokens = collect_styles("sym = :hello", "ruby");
    assert!(ruby_tokens.contains(&(":hello".to_owned(), SyntaxStyle::Symbol)));

    let javadoc_tokens = collect_styles("/**\n * @param name desc\n */", "java");
    assert!(
        javadoc_tokens
            .iter()
            .any(|(tok, s)| tok.contains("@param") && *s == SyntaxStyle::DocTag)
    );
}
