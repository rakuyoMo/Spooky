//! Markdown 解析器全量语法、边界情况、安全性与 JSON 契约单元测试。

use super::*;
use crate::markdown::emoji::lookup_emoji;
use crate::markdown::html::{decode_html_entities, sanitize_url};
use crate::markdown::math::render_latex_math;

fn github_ctx() -> MarkdownContext {
    MarkdownContext {
        service: Some("github".to_owned()),
        base_url: Some("https://github.com".to_owned()),
        project: Some("owner/repo".to_owned()),
    }
}

fn gitlab_ctx() -> MarkdownContext {
    MarkdownContext {
        service: Some("gitlab".to_owned()),
        base_url: Some("https://gitlab.example.com".to_owned()),
        project: Some("group/subgroup/project".to_owned()),
    }
}

#[test]
fn parses_headings_slugs_and_toc() {
    let md = "[[_TOC_]]\n\n# Hello World!\n\nSetext H1\n===\n\n## Hello World!\n\nSetext H2\n---\n\n<h3>HTML *Title*</h3>\n";
    let doc = parse_markdown(md, None);

    assert!(matches!(
        doc.blocks.first(),
        Some(MarkdownBlock::Toc { .. })
    ));

    let MarkdownBlock::Toc { entries } = &doc.blocks[0] else {
        panic!("首块应为 Toc");
    };

    assert_eq!(entries.len(), 5);
    assert_eq!(entries[0].level, 1);
    assert_eq!(entries[0].text, "Hello World!");
    assert_eq!(entries[0].id, "hello-world");

    assert_eq!(entries[1].level, 1);
    assert_eq!(entries[1].text, "Setext H1");
    assert_eq!(entries[1].id, "setext-h1");

    assert_eq!(entries[2].level, 2);
    assert_eq!(entries[2].id, "hello-world-1");

    assert_eq!(entries[3].level, 2);
    assert_eq!(entries[3].text, "Setext H2");

    assert_eq!(entries[4].level, 3);
    assert_eq!(entries[4].text, "HTML Title");
}

#[test]
fn parses_code_blocks_and_nested_fences() {
    let md = "````markdown\n```rust\nfn main() {}\n```\n````\n\n~~~\nplain\n~~~\n\n    indented_line()\n    second_line()\n\n<pre><code class=\"language-swift\">let x = 1 &lt; 2</code></pre>\n";
    let doc = parse_markdown(md, None);

    assert_eq!(doc.blocks.len(), 4);

    assert_eq!(
        doc.blocks[0],
        MarkdownBlock::CodeBlock {
            language: Some("markdown".to_owned()),
            code: "```rust\nfn main() {}\n```".to_owned(),
        }
    );

    assert_eq!(
        doc.blocks[1],
        MarkdownBlock::CodeBlock {
            language: None,
            code: "plain".to_owned(),
        }
    );

    assert_eq!(
        doc.blocks[2],
        MarkdownBlock::CodeBlock {
            language: None,
            code: "indented_line()\nsecond_line()".to_owned(),
        }
    );

    assert_eq!(
        doc.blocks[3],
        MarkdownBlock::CodeBlock {
            language: Some("swift".to_owned()),
            code: "let x = 1 < 2".to_owned(),
        }
    );
}

#[test]
fn parses_blockquotes_gitlab_multiline_and_five_alerts() {
    let md = "> > nested quote\n\n>>>\nGitLab **multiline**\n\n- item\n>>>\n\n> [!note]\n> Note body\n\n> [!TIP]\n> Tip body\n\n> [!Important]\n> Important body\n\n> [!WARNING]\n> Warning body\n\n> [!caution]\n> Caution body\n> - nested in caution\n";
    let doc = parse_markdown(md, None);

    assert_eq!(doc.blocks.len(), 7);
    assert!(
        matches!(&doc.blocks[0], MarkdownBlock::BlockQuote { blocks } if matches!(&blocks[0], MarkdownBlock::BlockQuote { .. }))
    );
    assert!(matches!(&doc.blocks[1], MarkdownBlock::BlockQuote { blocks } if blocks.len() == 2));

    let expected_kinds = [
        MarkdownAlertKind::Note,
        MarkdownAlertKind::Tip,
        MarkdownAlertKind::Important,
        MarkdownAlertKind::Warning,
        MarkdownAlertKind::Caution,
    ];

    for (idx, expected_kind) in expected_kinds.iter().enumerate() {
        let MarkdownBlock::Alert { kind, blocks } = &doc.blocks[2 + idx] else {
            panic!("第 {idx} 个 Alert 解析失败");
        };

        assert_eq!(kind, expected_kind);
        assert!(!blocks.is_empty());
    }
}

#[test]
fn parses_nested_lists_task_lists_and_html_lists() {
    let md = "- [ ] Unchecked\n- [x] Checked\n- [X] Also checked\n\n  Second paragraph in item\n\n  1. Nested ordered\n  2. Second nested\n\n5) Custom start\n6) Next\n\n<ol start=\"10\">\n<li><input type=\"checkbox\" checked> HTML task</li>\n</ol>\n";
    let doc = parse_markdown(md, None);

    assert_eq!(doc.blocks.len(), 3);

    let MarkdownBlock::List {
        ordered,
        start,
        items,
    } = &doc.blocks[0]
    else {
        panic!("首块应为列表");
    };

    assert!(!ordered);
    assert_eq!(*start, 1);
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].checked, Some(false));
    assert_eq!(items[1].checked, Some(true));
    assert_eq!(items[2].checked, Some(true));
    assert_eq!(items[2].blocks.len(), 3);

    let MarkdownBlock::List {
        ordered,
        start,
        items,
    } = &doc.blocks[1]
    else {
        panic!("第二块应为有序列表");
    };

    assert!(*ordered);
    assert_eq!(*start, 5);
    assert_eq!(items.len(), 2);

    let MarkdownBlock::List {
        ordered,
        start,
        items,
    } = &doc.blocks[2]
    else {
        panic!("第三块应为 HTML 有序列表");
    };

    assert!(*ordered);
    assert_eq!(*start, 10);
    assert_eq!(items[0].checked, Some(true));
}

#[test]
fn parses_gfm_and_html_tables() {
    let md = "| Left | Center | Right | Default |\n| :--- | :---: | ---: | --- |\n| `a | b` | a \\| b | 42 | ok |\n\n<table>\n<thead><tr><th align=\"left\">H1</th><th style=\"text-align: right\">H2</th></tr></thead>\n<tbody><tr><td>C1</td><td>C2</td></tr></tbody>\n</table>\n";
    let doc = parse_markdown(md, None);

    assert_eq!(doc.blocks.len(), 2);

    let MarkdownBlock::Table {
        alignments,
        headers,
        rows,
    } = &doc.blocks[0]
    else {
        panic!("首块应为 GFM 表格");
    };

    assert_eq!(
        alignments,
        &vec![
            MarkdownAlignment::Left,
            MarkdownAlignment::Center,
            MarkdownAlignment::Right,
            MarkdownAlignment::None,
        ]
    );
    assert_eq!(headers.len(), 4);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0][0],
        vec![MarkdownInline::Code {
            value: "a | b".to_owned(),
            color_hex: None,
        }]
    );
    assert_eq!(
        rows[0][1],
        vec![MarkdownInline::Text {
            value: "a | b".to_owned(),
        }]
    );

    let MarkdownBlock::Table {
        alignments,
        headers,
        rows,
    } = &doc.blocks[1]
    else {
        panic!("第二块应为 HTML 表格");
    };

    assert_eq!(
        alignments,
        &vec![MarkdownAlignment::Left, MarkdownAlignment::Right]
    );
    assert_eq!(headers.len(), 2);
    assert_eq!(rows.len(), 1);
}

#[test]
fn parses_details_definition_list_and_thematic_break() {
    let md = "---\n\n<details open>\n<summary>Expand **Me**</summary>\n\nInner paragraph\n\n<details>\n<summary>Nested</summary>\nDeep text\n</details>\n\n</details>\n\n<dl>\n<dt>Rust</dt>\n<dd>Systems language</dd>\n<dd>Memory safe</dd>\n</dl>\n\n<hr>\n";
    let doc = parse_markdown(md, None);

    assert_eq!(doc.blocks[0], MarkdownBlock::ThematicBreak);

    let MarkdownBlock::Details {
        summary,
        blocks,
        is_open,
    } = &doc.blocks[1]
    else {
        panic!("第二块应为 Details");
    };

    assert!(*is_open);
    assert_eq!(summary.len(), 2);
    assert_eq!(blocks.len(), 2);
    assert!(matches!(
        &blocks[1],
        MarkdownBlock::Details { is_open: false, .. }
    ));

    let MarkdownBlock::DefinitionList { items } = &doc.blocks[2] else {
        panic!("第三块应为 DefinitionList");
    };

    assert_eq!(items.len(), 1);
    assert_eq!(items[0].definitions.len(), 2);
    assert_eq!(doc.blocks[3], MarkdownBlock::ThematicBreak);
}

#[test]
fn parses_standalone_images_aligned_images_and_picture() {
    let md = "![hero](hero.png \"Hero\")\n\n[![badge](https://img.shields.io/a.svg)](https://example.com)\n\n<p align=\"center\"><img src=\"/uploads/abc/demo.png\" alt=\"Demo\" width=\"320\" height=\"180\"></p>\n\n<picture>\n  <source srcset=\"wide.webp\">\n  <img src=\"fallback.jpg\" alt=\"Pic\">\n</picture>\n";
    let ctx = gitlab_ctx();
    let doc = parse_markdown(md, Some(&ctx));

    assert_eq!(doc.blocks.len(), 4);

    assert_eq!(
        doc.blocks[0],
        MarkdownBlock::Image {
            url: "https://gitlab.example.com/group/subgroup/project/-/raw/HEAD/hero.png".to_owned(),
            alt: "hero".to_owned(),
            title: Some("Hero".to_owned()),
            width: None,
            height: None,
            link_url: None,
            align: None,
        }
    );

    assert_eq!(
        doc.blocks[1],
        MarkdownBlock::Image {
            url: "https://img.shields.io/a.svg".to_owned(),
            alt: "badge".to_owned(),
            title: None,
            width: None,
            height: None,
            link_url: Some("https://example.com".to_owned()),
            align: None,
        }
    );

    assert_eq!(
        doc.blocks[2],
        MarkdownBlock::Image {
            url: "https://gitlab.example.com/group/subgroup/project/uploads/abc/demo.png"
                .to_owned(),
            alt: "Demo".to_owned(),
            title: None,
            width: Some(320),
            height: Some(180),
            link_url: None,
            align: Some(MarkdownAlignment::Center),
        }
    );

    assert_eq!(
        doc.blocks[3],
        MarkdownBlock::Image {
            url: "https://gitlab.example.com/group/subgroup/project/-/raw/HEAD/fallback.jpg"
                .to_owned(),
            alt: "Pic".to_owned(),
            title: None,
            width: None,
            height: None,
            link_url: None,
            align: None,
        }
    );
}

#[test]
fn parses_inline_formatting_and_intraword_underscore_rules() {
    let md = "foo_bar_baz and foo__bar__baz vs *em* _em2_ **strong** __strong2__ ~~del~~ ~sub~ ^sup^ <u>u</u> <mark>hi</mark> <kbd>⌘K</kbd>\nline1  \nline2\\\nline3";
    let doc = parse_markdown(md, None);

    let MarkdownBlock::Paragraph { content, .. } = &doc.blocks[0] else {
        panic!("应为段落");
    };

    assert!(content.iter().any(|n| matches!(
        n,
        MarkdownInline::Text { value } if value.contains("foo_bar_baz and foo__bar__baz")
    )));
    assert!(
        content
            .iter()
            .any(|n| matches!(n, MarkdownInline::Emphasis { .. }))
    );
    assert!(
        content
            .iter()
            .any(|n| matches!(n, MarkdownInline::Strong { .. }))
    );
    assert!(
        content
            .iter()
            .any(|n| matches!(n, MarkdownInline::Strikethrough { .. }))
    );
    assert!(
        content
            .iter()
            .any(|n| matches!(n, MarkdownInline::Subscript { .. }))
    );
    assert!(
        content
            .iter()
            .any(|n| matches!(n, MarkdownInline::Superscript { .. }))
    );
    assert!(
        content
            .iter()
            .any(|n| matches!(n, MarkdownInline::Underline { .. }))
    );
    assert!(
        content
            .iter()
            .any(|n| matches!(n, MarkdownInline::Highlight { .. }))
    );
    assert!(
        content
            .iter()
            .any(|n| matches!(n, MarkdownInline::Keyboard { value } if value == "⌘K"))
    );

    let hard_breaks = content
        .iter()
        .filter(|n| matches!(n, MarkdownInline::HardBreak))
        .count();

    assert_eq!(hard_breaks, 2);
}

#[test]
fn parses_code_spans_color_chips_and_math_without_currency_false_positives() {
    let md = "``a ` b`` `#abc` `#FF00AA` `#11223380` `rgb(255, 0, 128)` `rgba(255, 0, 128, 0.5)` `hsl(120, 100%, 50%)`\n\nPrice is $5 and $10 or $5-$10 or $ 5 $, math is $x^2 + \\alpha$ and $`\\frac{1}{2}`$.\n\n$$\n\\sum_{i=1}^{n} x_i \\le \\infty\n$$\n\n```math\n\\sqrt{a^2 + b^2}\n```";
    let doc = parse_markdown(md, None);

    let MarkdownBlock::Paragraph { content, .. } = &doc.blocks[0] else {
        panic!("首段解析失败");
    };

    let codes: Vec<(&str, Option<&str>)> = content
        .iter()
        .filter_map(|n| match n {
            MarkdownInline::Code { value, color_hex } => {
                Some((value.as_str(), color_hex.as_deref()))
            }

            _ => None,
        })
        .collect();

    assert_eq!(codes[0], ("a ` b", None));
    assert_eq!(codes[1], ("#abc", Some("#aabbcc")));
    assert_eq!(codes[2], ("#FF00AA", Some("#ff00aa")));
    assert_eq!(codes[3], ("#11223380", Some("#11223380")));
    assert_eq!(codes[4], ("rgb(255, 0, 128)", Some("#ff0080")));
    assert_eq!(codes[5], ("rgba(255, 0, 128, 0.5)", Some("#ff008080")));
    assert_eq!(codes[6], ("hsl(120, 100%, 50%)", Some("#00ff00")));

    let MarkdownBlock::Paragraph {
        content: math_para, ..
    } = &doc.blocks[1]
    else {
        panic!("第二段解析失败");
    };

    let maths: Vec<(&str, &str)> = math_para
        .iter()
        .filter_map(|n| match n {
            MarkdownInline::Math { latex, rendered } => Some((latex.as_str(), rendered.as_str())),
            _ => None,
        })
        .collect();

    assert_eq!(maths.len(), 2);
    assert_eq!(maths[0].0, "x^2 + \\alpha");
    assert_eq!(maths[0].1, "x² + α");
    assert_eq!(maths[1].0, "\\frac{1}{2}");
    assert_eq!(maths[1].1, "½");

    assert!(math_para.iter().any(|n| matches!(
        n,
        MarkdownInline::Text { value } if value.contains("$5 and $10") && value.contains("$5-$10")
    )));

    assert!(matches!(
        &doc.blocks[2],
        MarkdownBlock::MathBlock { rendered, .. } if rendered.contains('∑') && rendered.contains('≤') && rendered.contains('∞')
    ));
    assert!(matches!(
        &doc.blocks[3],
        MarkdownBlock::MathBlock { rendered, .. } if rendered == "√(a² + b²)"
    ));

    // 验证额外 LaTeX 符号渲染
    assert_eq!(
        render_latex_math("\\forall x \\in \\mathbb{R}, \\nabla f \\neq \\emptyset"),
        "∀ x ∈ ℝ, ∇ f ≠ ∅"
    );
}

#[test]
fn parses_links_refs_footnotes_and_platform_autolinks() {
    let md = "Wiki [Rust](https://en.wikipedia.org/wiki/Rust_(programming_language) \"Lang\") and [ref][r1] and [r2][] and [r3].\n\nSee #42, !99, @alice, a1b2c3d, www.example.com/path_(1), and dev@example.com.\n\nFootnotes[^first] and[^second] and [^missing].\n\n[r1]: https://one.example.com \"One\"\n[r2]: https://two.example.com\n[r3]: https://three.example.com\n[^second]: Second body.\n[^first]: First line\n\n    Second paragraph of footnote.\n";
    let gl = gitlab_ctx();
    let doc = parse_markdown(md, Some(&gl));

    let MarkdownBlock::Paragraph { content: p1, .. } = &doc.blocks[0] else {
        panic!("首段解析失败");
    };

    let links: Vec<(&str, Option<&str>)> = p1
        .iter()
        .filter_map(|n| match n {
            MarkdownInline::Link { url, title, .. } => Some((url.as_str(), title.as_deref())),
            _ => None,
        })
        .collect();

    assert_eq!(
        links,
        vec![
            (
                "https://en.wikipedia.org/wiki/Rust_(programming_language)",
                Some("Lang")
            ),
            ("https://one.example.com", Some("One")),
            ("https://two.example.com", None),
            ("https://three.example.com", None),
        ]
    );

    let MarkdownBlock::Paragraph { content: p2, .. } = &doc.blocks[1] else {
        panic!("第二段解析失败");
    };

    let p2_urls: Vec<&str> = p2
        .iter()
        .filter_map(|n| match n {
            MarkdownInline::Link { url, .. } => Some(url.as_str()),
            _ => None,
        })
        .collect();

    assert_eq!(
        p2_urls,
        vec![
            "https://gitlab.example.com/group/subgroup/project/-/issues/42",
            "https://gitlab.example.com/group/subgroup/project/-/merge_requests/99",
            "https://gitlab.example.com/alice",
            "https://gitlab.example.com/group/subgroup/project/-/commit/a1b2c3d",
            "https://www.example.com/path_(1)",
            "mailto:dev@example.com",
        ]
    );

    // 验证 GitHub 上下文下不链接 `!99` 且使用 GitHub 路径格式
    let gh = github_ctx();
    let gh_doc = parse_markdown("Fix #12 !34 @bob deadbeef", Some(&gh));
    let MarkdownBlock::Paragraph { content: gh_p, .. } = &gh_doc.blocks[0] else {
        panic!("GitHub 段落解析失败");
    };

    let gh_urls: Vec<&str> = gh_p
        .iter()
        .filter_map(|n| match n {
            MarkdownInline::Link { url, .. } => Some(url.as_str()),
            _ => None,
        })
        .collect();

    assert_eq!(
        gh_urls,
        vec![
            "https://github.com/owner/repo/issues/12",
            "https://github.com/bob",
            "https://github.com/owner/repo/commit/deadbeef",
        ]
    );

    // 脚注编号应按首次引用顺序分配（first=1, second=2）
    assert_eq!(doc.footnotes.len(), 2);
    assert_eq!(doc.footnotes[0].label, "first");
    assert_eq!(doc.footnotes[0].number, 1);
    assert_eq!(doc.footnotes[0].blocks.len(), 2);
    assert_eq!(doc.footnotes[1].label, "second");
    assert_eq!(doc.footnotes[1].number, 2);

    let MarkdownBlock::Paragraph { content: p3, .. } = &doc.blocks[2] else {
        panic!("脚注段落解析失败");
    };

    assert!(p3.iter().any(|n| matches!(
        n,
        MarkdownInline::FootnoteReference { label, number: 1 } if label == "first"
    )));
    assert!(p3.iter().any(|n| matches!(
        n,
        MarkdownInline::Text { value } if value.contains("[^missing]")
    )));
}

#[test]
fn strips_dangerous_html_and_unsafe_urls_while_preserving_code_and_entities() {
    let md = "<!-- hidden comment -->\n<script>alert('xss')</script>\n<style>body { color: red; }</style>\n<iframe src=\"https://evil.example\"></iframe>\n<form><input></form>\n\n[click](javascript:alert(1)) and [ok](https://safe.example) and ![bad](data:text/html,<script>) and <a href=\"&#106;avascript:alert(1)\">safe text</a>\n\n```html\n<!-- kept in code -->\n<script>kept()</script>\n```\n\nEntities: &amp; &lt; &gt; &quot; &apos; &mdash; &ndash; &copy; &hellip; &#123; &#x1F600;\n";
    let doc = parse_markdown(md, None);

    let json = parse_markdown_json(md, None);

    assert!(!json.contains("alert('xss')"));
    assert!(!json.contains("javascript:"));
    assert!(!json.contains("data:text/html"));
    assert!(!json.contains("hidden comment"));

    assert_eq!(sanitize_url("java\nscript:alert(1)"), None);
    assert_eq!(sanitize_url("vbscript:msgbox(1)"), None);
    assert_eq!(sanitize_url("data:image/png;base64,AAA"), None);
    assert_eq!(
        sanitize_url("https://example.com/a"),
        Some("https://example.com/a".to_owned())
    );

    assert_eq!(decode_html_entities("&amp;&mdash;&#x1F600;"), "&—😀");

    assert!(doc.blocks.iter().any(|b| matches!(
        b,
        MarkdownBlock::CodeBlock { code, .. } if code.contains("<script>kept()</script>") && code.contains("<!-- kept in code -->")
    )));

    assert!(doc.blocks.iter().any(|b| matches!(
        b,
        MarkdownBlock::Paragraph { content, .. } if content.iter().any(|n| matches!(
            n,
            MarkdownInline::Text { value } if value.contains("& < > \" ' — – © … { 😀")
        ))
    )));
}

#[test]
fn replaces_emoji_shortcodes_only_outside_code_and_urls() {
    let md = "Ship it :rocket: :+1: :-1: :tada: :bug: :sparkles: :warning: :white_check_mark: :x: :fire: :memo: :wrench: :eyes: :heart: :100: :bulb: :lock: :zap:\n\nKeep `:rocket:` in code and [`:tada:`](https://example.com/:rocket:).";
    let doc = parse_markdown(md, None);

    let MarkdownBlock::Paragraph { content: p1, .. } = &doc.blocks[0] else {
        panic!("首段解析失败");
    };

    let MarkdownInline::Text { value } = &p1[0] else {
        panic!("首节点应为 Text");
    };

    for expected in [
        "🚀", "👍", "👎", "🎉", "🐛", "✨", "⚠️", "✅", "❌", "🔥", "📝", "🔧", "👀", "❤️", "💯",
        "💡", "🔒", "⚡",
    ] {
        assert!(value.contains(expected), "缺少 Emoji: {expected}");
    }

    let MarkdownBlock::Paragraph { content: p2, .. } = &doc.blocks[1] else {
        panic!("第二段解析失败");
    };

    assert!(p2.iter().any(|n| matches!(
        n,
        MarkdownInline::Code { value, .. } if value == ":rocket:"
    )));
    assert!(p2.iter().any(|n| matches!(
        n,
        MarkdownInline::Link { url, content, .. }
            if url == "https://example.com/:rocket:"
                && matches!(content.first(), Some(MarkdownInline::Code { value, .. }) if value == ":tada:")
    )));

    assert_eq!(lookup_emoji("rocket"), Some("🚀"));
    assert_eq!(lookup_emoji("ROCKET"), Some("🚀"));
    assert_eq!(lookup_emoji("not_an_emoji_xyz"), None);
}

#[test]
fn serializes_camel_case_json_and_survives_malformed_or_deep_inputs() {
    let md = "<details open>\n<summary>Info</summary>\n\n`#112233`\n\n[![img](a.png)](https://example.com)\n</details>";
    let json = parse_markdown_json(md, Some(&github_ctx()));
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("JSON 应合法");

    assert_eq!(parsed["blocks"][0]["type"], "details");
    assert_eq!(parsed["blocks"][0]["isOpen"], true);
    assert_eq!(parsed["blocks"][0]["blocks"][0]["type"], "paragraph");
    assert_eq!(
        parsed["blocks"][0]["blocks"][0]["content"][0]["type"],
        "code"
    );
    assert_eq!(
        parsed["blocks"][0]["blocks"][0]["content"][0]["colorHex"],
        "#112233"
    );
    assert_eq!(parsed["blocks"][0]["blocks"][1]["type"], "image");
    assert_eq!(
        parsed["blocks"][0]["blocks"][1]["linkUrl"],
        "https://example.com"
    );

    // 畸形与深层嵌套输入绝不 panic
    let deep_quotes = "> ".repeat(100) + "deep";
    let deep_brackets = "[".repeat(100) + "x" + &"]".repeat(100);
    let deep_math = "${\\frac{1}{".repeat(60) + "x" + &"}".repeat(60) + "$";
    let huge = "word *em* _a_b_ $5 and $10 :rocket: ".repeat(500);

    for adversarial in [
        "",
        "<<<>>>\n<!-- unclosed\n<script>unclosed\n<details><summary>",
        &deep_quotes,
        &deep_brackets,
        &deep_math,
        &huge,
    ] {
        let _ = parse_markdown_json(adversarial, Some(&gitlab_ctx()));
    }
}

#[test]
fn handles_aligned_paragraphs_nested_footnotes_and_edge_cases() {
    let md = "[TOC]\n\n<p align=\"right\">Right aligned</p>\n\n<div align=\"center\">\n\nCentered text\n\n</div>\n\nBody with [^a].\n\n[^a]: First footnote citing [^b].\n[^b]: Second footnote.\n[^unused]: Never referenced.\n\n<object data=\"bad\"></object><embed src=\"bad\"><form><input></form>\n\n*italic _and_ `code`* and <https://safe.example/a(b)> and <javascript:alert(1)>\n";
    let doc = parse_markdown(md, None);

    assert!(matches!(&doc.blocks[0], MarkdownBlock::Toc { .. }));
    assert!(matches!(
        &doc.blocks[1],
        MarkdownBlock::Paragraph {
            align: Some(MarkdownAlignment::Right),
            ..
        }
    ));
    assert!(matches!(
        &doc.blocks[2],
        MarkdownBlock::Paragraph {
            align: Some(MarkdownAlignment::Center),
            ..
        }
    ));

    // 仅输出被实际引用的脚注（含嵌套脚注引用）
    assert_eq!(doc.footnotes.len(), 2);
    assert_eq!(doc.footnotes[0].label, "a");
    assert_eq!(doc.footnotes[0].number, 1);
    assert_eq!(doc.footnotes[1].label, "b");
    assert_eq!(doc.footnotes[1].number, 2);

    // 验证最后一段无危险标签与危险链接
    let json = parse_markdown_json(md, None);

    assert!(!json.contains("<object"));
    assert!(!json.contains("<embed"));
    assert!(!json.contains("<form"));
    assert!(!json.contains("\"url\":\"javascript:"));
}
