//! 将常见 LaTeX 数学公式美化渲染为可读 Unicode 文本。

/// 最大递归嵌套深度，防止极端畸形输入导致栈溢出。
const MAX_MATH_DEPTH: usize = 32;

/// 将 LaTeX 数学公式转为美观的 Unicode 文本展示。
pub fn render_latex_math(latex: &str) -> String {
    let trimmed = latex.trim();

    if trimmed.is_empty() {
        return String::new();
    }

    let rendered = render_slice(trimmed, 0);

    normalize_whitespace(&rendered)
}

/// 递归解析并渲染一段 LaTeX 源码切片。
fn render_slice(input: &str, depth: usize) -> String {
    if depth >= MAX_MATH_DEPTH {
        return input.to_owned();
    }

    let mut output = String::with_capacity(input.len());
    let mut index = 0;

    while index < input.len() {
        let rest = &input[index..];
        let Some(ch) = rest.chars().next() else {
            break;
        };

        match ch {
            '\\' => {
                let (token, consumed) = parse_backslash_command(rest, depth);

                output.push_str(&token);
                index += consumed;
            }

            '{' => {
                let (group, consumed) = extract_braced_group(rest);

                output.push_str(&render_slice(group, depth + 1));
                index += consumed;
            }

            '}' => {
                index += 1;
            }

            '^' => {
                let (arg, consumed) = parse_script_argument(&rest[1..], depth);

                output.push_str(&format_superscript(&arg));
                index += 1 + consumed;
            }

            '_' => {
                let (arg, consumed) = parse_script_argument(&rest[1..], depth);

                output.push_str(&format_subscript(&arg));
                index += 1 + consumed;
            }

            '&' => {
                output.push_str("  ");
                index += 1;
            }

            _ => {
                output.push(ch);
                index += ch.len_utf8();
            }
        }
    }

    output
}

/// 解析以 `\` 开头的 LaTeX 命令及其参数，返回渲染字符串与消耗字节数。
fn parse_backslash_command(input: &str, depth: usize) -> (String, usize) {
    let after_slash = &input[1..];
    let Some(first) = after_slash.chars().next() else {
        return (String::new(), 1);
    };

    // 非字母单字符命令（如 `\{`、`\\`、`\,`）
    if !first.is_ascii_alphabetic() {
        let consumed = 1 + first.len_utf8();
        let mapped = match first {
            '\\' => "\n",
            '{' => "{",
            '}' => "}",
            '%' => "%",
            '$' => "$",
            '&' => "&",
            '_' => "_",
            '#' => "#",
            '|' => "‖",
            ',' | ':' | ';' | '!' => " ",
            ' ' => " ",
            _ => {
                return (first.to_string(), consumed);
            }
        };

        return (mapped.to_owned(), consumed);
    }

    // 扫描完整命令名
    let name_len = after_slash
        .bytes()
        .take_while(|b| b.is_ascii_alphabetic())
        .count();
    let name = &after_slash[..name_len];
    let mut consumed = 1 + name_len;

    // 处理需要读取后续参数的特殊命令
    match name {
        "frac" | "dfrac" | "tfrac" => {
            let (num, c1) = parse_required_argument(&input[consumed..], depth);

            consumed += c1;

            let (den, c2) = parse_required_argument(&input[consumed..], depth);

            consumed += c2;

            return (format_fraction(&num, &den), consumed);
        }

        "sqrt" => {
            let after_cmd = skip_ascii_spaces(&input[consumed..]);
            let space_skipped = input[consumed..].len() - after_cmd.len();
            let mut root_degree: Option<String> = None;

            if after_cmd.starts_with('[')
                && let Some(end_bracket) = after_cmd.find(']')
            {
                let degree_raw = &after_cmd[1..end_bracket];

                root_degree = Some(render_slice(degree_raw, depth + 1));
                consumed += space_skipped + end_bracket + 1;
            }

            let (radicand, arg_consumed) = parse_required_argument(&input[consumed..], depth);

            consumed += arg_consumed;

            let rendered_root = match root_degree {
                Some(deg) if !deg.trim().is_empty() => {
                    format!("{}√({})", format_superscript(deg.trim()), radicand.trim())
                }

                _ => format!("√({})", radicand.trim()),
            };

            return (rendered_root, consumed);
        }

        "mathbb" => {
            let (arg, c1) = parse_required_argument(&input[consumed..], depth);

            consumed += c1;

            return (map_blackboard_bold(arg.trim()), consumed);
        }

        "text" | "textrm" | "textit" | "textbf" | "mathrm" | "mathbf" | "mathit" | "mathsf"
        | "mathtt" | "mathcal" | "operatorname" => {
            let (arg, c1) = parse_required_argument(&input[consumed..], depth);

            consumed += c1;

            return (arg, consumed);
        }

        "hat" => {
            let (arg, c1) = parse_required_argument(&input[consumed..], depth);

            consumed += c1;

            return (combine_accent(&arg, '\u{0302}'), consumed);
        }

        "bar" | "overline" => {
            let (arg, c1) = parse_required_argument(&input[consumed..], depth);

            consumed += c1;

            return (combine_accent(&arg, '\u{0304}'), consumed);
        }

        "vec" => {
            let (arg, c1) = parse_required_argument(&input[consumed..], depth);

            consumed += c1;

            return (combine_accent(&arg, '\u{20D7}'), consumed);
        }

        "tilde" | "widetilde" => {
            let (arg, c1) = parse_required_argument(&input[consumed..], depth);

            consumed += c1;

            return (combine_accent(&arg, '\u{0303}'), consumed);
        }

        "dot" => {
            let (arg, c1) = parse_required_argument(&input[consumed..], depth);

            consumed += c1;

            return (combine_accent(&arg, '\u{0307}'), consumed);
        }

        "begin" | "end" => {
            let (_, c1) = parse_required_argument(&input[consumed..], depth);

            consumed += c1;

            return (String::new(), consumed);
        }

        "left" | "right" => {
            let after_cmd = skip_ascii_spaces(&input[consumed..]);
            let space_skipped = input[consumed..].len() - after_cmd.len();

            if let Some(delim) = after_cmd.chars().next() {
                if delim == '.' {
                    consumed += space_skipped + 1;

                    return (String::new(), consumed);
                }

                if delim == '\\' {
                    let (token, c1) = parse_backslash_command(after_cmd, depth);

                    consumed += space_skipped + c1;

                    return (token, consumed);
                }

                consumed += space_skipped + delim.len_utf8();

                return (delim.to_string(), consumed);
            }

            return (String::new(), consumed);
        }

        _ => {}
    }

    if let Some(symbol) = lookup_math_symbol(name) {
        return (symbol.to_owned(), consumed);
    }

    if is_known_function_name(name) {
        return (name.to_owned(), consumed);
    }

    // 未知命令去掉前导反斜杠并保留可读名称
    (name.to_owned(), consumed)
}

/// 读取必需参数 `{...}` 或单个字符/命令，并递归渲染。
fn parse_required_argument(input: &str, depth: usize) -> (String, usize) {
    let trimmed = skip_ascii_spaces(input);
    let skipped = input.len() - trimmed.len();

    if trimmed.starts_with('{') {
        let (group, consumed) = extract_braced_group(trimmed);

        return (render_slice(group, depth + 1), skipped + consumed);
    }

    if trimmed.starts_with('\\') {
        let (token, consumed) = parse_backslash_command(trimmed, depth + 1);

        return (token, skipped + consumed);
    }

    if let Some(ch) = trimmed.chars().next() {
        return (ch.to_string(), skipped + ch.len_utf8());
    }

    (String::new(), skipped)
}

/// 读取上下标参数（`{...}` 或单个原子）。
fn parse_script_argument(input: &str, depth: usize) -> (String, usize) {
    parse_required_argument(input, depth)
}

/// 提取成对平衡花括号 `{...}` 的内部切片及总消耗字节数。
fn extract_braced_group(input: &str) -> (&str, usize) {
    if !input.starts_with('{') {
        return ("", 0);
    }

    let mut depth = 0usize;
    let mut index = 0;

    while index < input.len() {
        let ch = input[index..].chars().next().unwrap_or('\0');

        if ch == '\\' {
            index += 1;

            if let Some(escaped) = input[index..].chars().next() {
                index += escaped.len_utf8();
            }

            continue;
        }

        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth = depth.saturating_sub(1);

            if depth == 0 {
                return (&input[1..index], index + 1);
            }
        }

        index += ch.len_utf8();
    }

    (&input[1..], input.len())
}

/// 跳过切片开头的 ASCII 空白字符。
fn skip_ascii_spaces(input: &str) -> &str {
    let offset = input
        .bytes()
        .take_while(|b| b.is_ascii_whitespace())
        .count();

    &input[offset..]
}

/// 格式化分数，优先识别常见简单分数的 Unicode 字符，复杂表达式使用 `(a)/(b)`。
fn format_fraction(num: &str, den: &str) -> String {
    let n = num.trim();
    let d = den.trim();

    let vulgar = match (n, d) {
        ("1", "2") => Some("½"),
        ("1", "3") => Some("⅓"),
        ("2", "3") => Some("⅔"),
        ("1", "4") => Some("¼"),
        ("3", "4") => Some("¾"),
        ("1", "5") => Some("⅕"),
        ("2", "5") => Some("⅖"),
        ("3", "5") => Some("⅗"),
        ("4", "5") => Some("⅘"),
        ("1", "6") => Some("⅙"),
        ("5", "6") => Some("⅚"),
        ("1", "8") => Some("⅛"),
        ("3", "8") => Some("⅜"),
        ("5", "8") => Some("⅝"),
        ("7", "8") => Some("⅞"),
        _ => None,
    };

    if let Some(symbol) = vulgar {
        return symbol.to_owned();
    }

    format!("({n})/({d})")
}

/// 将字符串转为 Unicode 上标；若包含不支持上标的字符则回退为 `^(...)` 或 `^x`。
fn format_superscript(text: &str) -> String {
    let trimmed = text.trim();

    if trimmed.is_empty() {
        return String::new();
    }

    let mapped: Option<String> = trimmed.chars().map(to_superscript_char).collect();

    if let Some(sup) = mapped {
        return sup;
    }

    if trimmed.chars().count() == 1 {
        format!("^{trimmed}")
    } else {
        format!("^({trimmed})")
    }
}

/// 将字符串转为 Unicode 下标；若包含不支持下标的字符则回退为 `_(...)` 或 `_x`。
fn format_subscript(text: &str) -> String {
    let trimmed = text.trim();

    if trimmed.is_empty() {
        return String::new();
    }

    let mapped: Option<String> = trimmed.chars().map(to_subscript_char).collect();

    if let Some(sub) = mapped {
        return sub;
    }

    if trimmed.chars().count() == 1 {
        format!("_{trimmed}")
    } else {
        format!("_({trimmed})")
    }
}

/// 将单个字符映射为 Unicode 上标字符。
fn to_superscript_char(ch: char) -> Option<char> {
    match ch {
        '0' => Some('⁰'),
        '1' => Some('¹'),
        '2' => Some('²'),
        '3' => Some('³'),
        '4' => Some('⁴'),
        '5' => Some('⁵'),
        '6' => Some('⁶'),
        '7' => Some('⁷'),
        '8' => Some('⁸'),
        '9' => Some('⁹'),
        '+' => Some('⁺'),
        '-' | '−' => Some('⁻'),
        '=' => Some('⁼'),
        '(' => Some('⁽'),
        ')' => Some('⁾'),
        'a' => Some('ᵃ'),
        'b' => Some('ᵇ'),
        'c' => Some('ᶜ'),
        'd' => Some('ᵈ'),
        'e' => Some('ᵉ'),
        'f' => Some('ᶠ'),
        'g' => Some('ᵍ'),
        'h' => Some('ʰ'),
        'i' => Some('ⁱ'),
        'j' => Some('ʲ'),
        'k' => Some('ᵏ'),
        'l' => Some('ˡ'),
        'm' => Some('ᵐ'),
        'n' => Some('ⁿ'),
        'o' => Some('ᵒ'),
        'p' => Some('ᵖ'),
        'r' => Some('ʳ'),
        's' => Some('ˢ'),
        't' => Some('ᵗ'),
        'u' => Some('ᵘ'),
        'v' => Some('ᵛ'),
        'w' => Some('ʷ'),
        'x' => Some('ˣ'),
        'y' => Some('ʸ'),
        'z' => Some('ᶻ'),
        _ => None,
    }
}

/// 将单个字符映射为 Unicode 下标字符。
fn to_subscript_char(ch: char) -> Option<char> {
    match ch {
        '0' => Some('₀'),
        '1' => Some('₁'),
        '2' => Some('₂'),
        '3' => Some('₃'),
        '4' => Some('₄'),
        '5' => Some('₅'),
        '6' => Some('₆'),
        '7' => Some('₇'),
        '8' => Some('₈'),
        '9' => Some('₉'),
        '+' => Some('₊'),
        '-' | '−' => Some('₋'),
        '=' => Some('₌'),
        '(' => Some('₍'),
        ')' => Some('₎'),
        'a' => Some('ₐ'),
        'e' => Some('ₑ'),
        'h' => Some('ₕ'),
        'i' => Some('ᵢ'),
        'j' => Some('ⱼ'),
        'k' => Some('ₖ'),
        'l' => Some('ₗ'),
        'm' => Some('ₘ'),
        'n' => Some('ₙ'),
        'o' => Some('ₒ'),
        'p' => Some('ₚ'),
        'r' => Some('ᵣ'),
        's' => Some('ₛ'),
        't' => Some('ₜ'),
        'u' => Some('ᵤ'),
        'v' => Some('ᵥ'),
        'x' => Some('ₓ'),
        _ => None,
    }
}

/// 映射 `\mathbb{...}` 黑板粗体常用数集字符。
fn map_blackboard_bold(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            'C' => 'ℂ',
            'H' => 'ℍ',
            'N' => 'ℕ',
            'P' => 'ℙ',
            'Q' => 'ℚ',
            'R' => 'ℝ',
            'Z' => 'ℤ',
            other => other,
        })
        .collect()
}

/// 为单字符添加 Unicode 组合变音符号（如帽子、横线、向量箭头）。
fn combine_accent(arg: &str, combining: char) -> String {
    let trimmed = arg.trim();

    if trimmed.is_empty() {
        return String::new();
    }

    let mut out = String::from(trimmed);

    out.push(combining);
    out
}

/// 查找标准希腊字母与 LaTeX 数学运算符符号。
fn lookup_math_symbol(name: &str) -> Option<&'static str> {
    match name {
        // 小写希腊字母
        "alpha" => Some("α"),
        "beta" => Some("β"),
        "gamma" => Some("γ"),
        "delta" => Some("δ"),
        "epsilon" | "varepsilon" => Some("ε"),
        "zeta" => Some("ζ"),
        "eta" => Some("η"),
        "theta" => Some("θ"),
        "vartheta" => Some("ϑ"),
        "iota" => Some("ι"),
        "kappa" => Some("κ"),
        "lambda" => Some("λ"),
        "mu" => Some("μ"),
        "nu" => Some("ν"),
        "xi" => Some("ξ"),
        "pi" => Some("π"),
        "varpi" => Some("ϖ"),
        "rho" => Some("ρ"),
        "varrho" => Some("ϱ"),
        "sigma" => Some("σ"),
        "varsigma" => Some("ς"),
        "tau" => Some("τ"),
        "upsilon" => Some("υ"),
        "phi" => Some("φ"),
        "varphi" => Some("ϕ"),
        "chi" => Some("χ"),
        "psi" => Some("ψ"),
        "omega" => Some("ω"),

        // 大写希腊字母
        "Gamma" => Some("Γ"),
        "Delta" => Some("Δ"),
        "Theta" => Some("Θ"),
        "Lambda" => Some("Λ"),
        "Xi" => Some("Ξ"),
        "Pi" => Some("Π"),
        "Sigma" => Some("Σ"),
        "Upsilon" => Some("Υ"),
        "Phi" => Some("Φ"),
        "Psi" => Some("Ψ"),
        "Omega" => Some("Ω"),

        // 大型算子与常见符号
        "sum" => Some("∑"),
        "prod" => Some("∏"),
        "coprod" => Some("∐"),
        "int" => Some("∫"),
        "iint" => Some("∬"),
        "iiint" => Some("∭"),
        "oint" => Some("∮"),
        "infty" => Some("∞"),
        "pm" => Some("±"),
        "mp" => Some("∓"),
        "times" => Some("×"),
        "cdot" => Some("·"),
        "div" => Some("÷"),
        "ast" => Some("∗"),
        "star" => Some("★"),
        "circ" => Some("∘"),
        "bullet" => Some("•"),

        // 关系与比较符号
        "le" | "leq" => Some("≤"),
        "ge" | "geq" => Some("≥"),
        "neq" | "ne" => Some("≠"),
        "approx" => Some("≈"),
        "equiv" => Some("≡"),
        "cong" => Some("≅"),
        "sim" => Some("∼"),
        "simeq" => Some("≃"),
        "propto" => Some("∝"),
        "ll" => Some("≪"),
        "gg" => Some("≫"),

        // 箭头符号
        "to" | "rightarrow" => Some("→"),
        "leftarrow" => Some("←"),
        "leftrightarrow" => Some("↔"),
        "Rightarrow" | "implies" => Some("⇒"),
        "Leftarrow" => Some("⇐"),
        "Leftrightarrow" | "iff" => Some("⇔"),
        "mapsto" => Some("↦"),
        "uparrow" => Some("↑"),
        "downarrow" => Some("↓"),

        // 集合与逻辑符号
        "in" => Some("∈"),
        "notin" => Some("∉"),
        "ni" => Some("∋"),
        "subset" => Some("⊂"),
        "subseteq" => Some("⊆"),
        "supset" => Some("⊃"),
        "supseteq" => Some("⊇"),
        "cup" => Some("∪"),
        "cap" => Some("∩"),
        "setminus" => Some("∖"),
        "emptyset" | "varnothing" => Some("∅"),
        "forall" => Some("∀"),
        "exists" => Some("∃"),
        "nexists" => Some("∄"),
        "neg" | "lnot" => Some("¬"),
        "land" | "wedge" => Some("∧"),
        "lor" | "vee" => Some("∨"),
        "oplus" => Some("⊕"),
        "otimes" => Some("⊗"),
        "perp" => Some("⊥"),
        "parallel" => Some("∥"),
        "angle" => Some("∠"),

        // 微积分、省略号与定界符
        "nabla" => Some("∇"),
        "partial" => Some("∂"),
        "degree" => Some("°"),
        "prime" => Some("′"),
        "dots" | "ldots" => Some("…"),
        "cdots" => Some("⋯"),
        "vdots" => Some("⋮"),
        "ddots" => Some("⋱"),
        "therefore" => Some("∴"),
        "because" => Some("∵"),
        "checkmark" => Some("✓"),
        "langle" => Some("⟨"),
        "rangle" => Some("⟩"),
        "lceil" => Some("⌈"),
        "rceil" => Some("⌉"),
        "lfloor" => Some("⌊"),
        "rfloor" => Some("⌋"),
        "quad" => Some("  "),
        "qquad" => Some("    "),

        _ => None,
    }
}

/// 判断命令是否为保留名称的标准数学函数。
fn is_known_function_name(name: &str) -> bool {
    matches!(
        name,
        "sin"
            | "cos"
            | "tan"
            | "cot"
            | "sec"
            | "csc"
            | "arcsin"
            | "arccos"
            | "arctan"
            | "sinh"
            | "cosh"
            | "tanh"
            | "log"
            | "ln"
            | "lg"
            | "exp"
            | "lim"
            | "max"
            | "min"
            | "sup"
            | "inf"
            | "det"
            | "dim"
            | "ker"
            | "gcd"
            | "mod"
            | "bmod"
            | "pmod"
    )
}

/// 折叠多余连续空格并保留显式换行。
fn normalize_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());

    for (line_idx, line) in input.lines().enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }

        let mut prev_space = false;

        for ch in line.trim().chars() {
            if ch == ' ' || ch == '\t' {
                if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
            } else {
                out.push(ch);
                prev_space = false;
            }
        }
    }

    out
}
