/**
 * 示例仓库里几种文件的语法着色：TypeScript、CSS、JSON 与 Markdown。
 *
 * 记号分类与 App 的主题一一对应，样式类名见 `demo.css` 里的 `.sd-code` 一节；
 * 逐行处理，跨行的块注释、模板字符串与 Markdown 的代码块由传入的状态接着上一行。
 * 每行切成带类别的片段，渲染时还要在片段上叠加行内改动的高亮。
 */

/** 记号类别对应的样式类名。 */
type Token =
    | 'k' | 'b' | 'l' | 'i' | 'cl' | 'f' | 'n' | 's' | 'sub' | 'r' | 'c' | 'a' | 'p'
    | 'sel' | 'tsel'
    | 'h' | 'em' | 'st' | 'cb' | 'u' | 'd';

/** 跨行的状态。 */
interface LineState {
    comment: boolean;
    template: boolean;
    braces: number;
    fence: boolean;
}

/** 一行里的一段文字与它的类别；`null` 是不着色的文字。 */
export type Piece = [token: Token | null, text: string];

/** 支持的语言。 */
type Language = 'ts' | 'css' | 'json' | 'md' | 'plain';

/** 着成关键字颜色的词：TypeScript 的关键字，以及 `this`、`document` 这类语言与运行环境自带的变量。 */
const keywords = new Set(
    (
        'as in of if for while finally var new function do return else break catch instanceof with throw case ' +
        'default try switch continue typeof delete let yield const class debugger async await static import from ' +
        'export extends using type interface public private protected implements declare abstract readonly enum ' +
        'override satisfies namespace arguments this super console window document localStorage sessionStorage ' +
        'module global'
    ).split(' '),
);

/** 着成内置名颜色的词：基本类型与全局函数。 */
const builtIns = new Set(
    (
        'any void number boolean string object never symbol bigint unknown setInterval setTimeout clearInterval ' +
        'clearTimeout require exports eval isFinite isNaN parseFloat parseInt decodeURI decodeURIComponent ' +
        'encodeURI encodeURIComponent escape unescape'
    ).split(' '),
);

/** 内置的对象与错误类型：插值外按类名着色，插值里按内置名着色。 */
const builtInObjects = new Set(
    (
        'Object Function Boolean Symbol Math Date Number BigInt String RegExp Array Set Map WeakSet WeakMap ' +
        'ArrayBuffer DataView JSON Promise Reflect Proxy Intl Error RangeError ReferenceError SyntaxError TypeError'
    ).split(' '),
);

/** 着成字面量颜色的词。 */
const literals = new Set(['true', 'false', 'null', 'undefined', 'NaN', 'Infinity']);

/** CSS 花括号外的一个记号：at 规则、类与 ID 选择器、伪类与标签名。 */
const cssSelectorToken = /^(?:@[\w-]+|[.#][\w-]+|::?[\w-]+|[a-z][\w-]*)/;

/** CSS 花括号里的一个记号：自定义属性、属性名、颜色、数值、函数名与字符串。 */
const cssValueToken =
    /^(?:--[\w-]+(?=\s*:)|[a-z-]+(?=\s*:)|#[\da-fA-F]{3,8}\b|-?\d*\.?\d+(?:%|[a-z]+)?|[\w-]+(?=\()|"[^"]*"|'[^']*')/;

/** JSON 的记号：字符串（后面跟冒号的是键）、数字与字面量。 */
const jsonToken = /("(?:\\.|[^"\\])*")(?=(\s*:)?)|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)|\b(true|false|null)\b/g;

/** 按文件名取语言。 */
export function languageOf(path: string): Language {
    const extension = /\.([a-z]+)$/.exec(path)?.[1] ?? '';

    if (['ts', 'tsx', 'js', 'jsx', 'mjs'].includes(extension)) {
        return 'ts';
    }

    if (extension === 'css' || extension === 'json' || extension === 'md') {
        return extension;
    }

    return 'plain';
}

/** 把一组连续的行着色，返回每行的片段。 */
export function highlightLines(lines: readonly string[], path: string): Piece[][] {
    const language = languageOf(path);
    const state: LineState = { comment: false, template: false, braces: 0, fence: false };

    return lines.map((text) => {
        switch (language) {
            case 'ts':
                return script(text, state);
            case 'css':
                return css(text, state);
            case 'json':
                return json(text);
            case 'md':
                return markdown(text, state);
            default:
                return [[null, text]];
        }
    });
}

/** 转义 HTML 的特殊字符。 */
export function escapeHtml(text: string): string {
    const entities: Record<string, string> = { '&': 'amp', '<': 'lt', '>': 'gt', '"': 'quot' };

    return text.replace(/[&<>"]/g, (character) => `&${entities[character]};`);
}

// MARK: - Rendering

/**
 * 把一行的片段写成 HTML；`marks` 是这一行改动部分的范围（按 UTF-16 偏移），落在其中的文字套上 `<mark>`。
 */
export function piecesHtml(pieces: readonly Piece[], marks: readonly [number, number][] = []): string {
    let html = '';
    let offset = 0;

    for (const [token, text] of pieces) {
        let start = 0;

        // 按改动范围的边界把一段切开
        while (start < text.length) {
            const position = offset + start;
            const inside = marks.find(([from, to]) => position >= from && position < to);
            const next = marks.flatMap(([from, to]) => [from, to]).filter((edge) => edge > position);
            const end = Math.min(text.length, (next.length > 0 ? Math.min(...next) : Infinity) - offset);
            const part = escapeHtml(text.slice(start, end));
            const colored = token === null ? part : `<span class="${token}">${part}</span>`;

            html += inside ? `<mark>${colored}</mark>` : colored;
            start = end;
        }

        offset += text.length;
    }

    return html;
}

// MARK: - Languages

/**
 * TypeScript 与 JavaScript。
 *
 * `inSubstitution` 为真时是模板字符串插值里的代码：只有词表里的词、字符串、数字与正则着色，
 * 函数、属性名与类名都不另外着色。
 */
function script(text: string, state: LineState, inSubstitution = false): Piece[] {
    const pieces: Piece[] = [];
    let index = 0;

    // 接着上一行没有结束的块注释或模板字符串
    if (state.comment) {
        const close = text.indexOf('*/');
        const end = close < 0 ? text.length : close + 2;

        pieces.push(span('c', text.slice(0, end)));
        state.comment = close < 0;
        index = end;
    } else if (state.template) {
        index = template(text, 0, true, pieces, state);
    }

    while (index < text.length) {
        const rest = text.slice(index);
        const character = text[index] ?? '';

        if (rest.startsWith('//')) {
            pieces.push(span('c', rest));
            break;
        }

        if (rest.startsWith('/*')) {
            const close = text.indexOf('*/', index + 2);
            const end = close < 0 ? text.length : close + 2;

            pieces.push(span('c', text.slice(index, end)));
            state.comment = close < 0;
            index = end;
            continue;
        }

        if (character === '`') {
            index = template(text, index, false, pieces, state);
            continue;
        }

        if (character === '"' || character === "'") {
            const end = quotedEnd(text, index);

            pieces.push(span('s', text.slice(index, end)));
            index = end;
            continue;
        }

        // 值的位置上的 `/` 开始一个正则字面量，其余的 `/` 是除号
        const regexp = character === '/' ? regexpEnd(text, index) : -1;

        if (regexp > 0) {
            pieces.push(span('r', text.slice(index, regexp)));
            index = regexp;
            continue;
        }

        const number = /^(?:0x[\da-fA-F]+|\d[\d_]*(?:\.\d+)?(?:[eE][+-]?\d+)?n?)/.exec(rest);

        if (number && !/[\w$]/.test(text[index - 1] ?? '')) {
            pieces.push(span('n', number[0]));
            index += number[0].length;
            continue;
        }

        const word = /^[A-Za-z_$][\w$]*/.exec(rest);

        if (word) {
            const before = text.slice(0, index);
            const after = text.slice(index + word[0].length);

            pieces.push(wordToken(word[0], before, after, inSubstitution));
            index += word[0].length;
            continue;
        }

        pieces.push([null, character]);
        index += 1;
    }

    return pieces;
}

/** CSS：大括号外是选择器，里面是属性与值。 */
function css(text: string, state: LineState): Piece[] {
    const pieces: Piece[] = [];
    let index = 0;

    if (state.comment) {
        const close = text.indexOf('*/');
        const end = close < 0 ? text.length : close + 2;

        pieces.push(span('c', text.slice(0, end)));
        index = end;
        state.comment = close < 0;
    }

    // 补丁块可能从规则的中间开始：花括号外以分号结尾、没有花括号的一行仍按声明着色
    const declaration = /^\s*-{0,2}[a-z][\w-]*\s*:[^{}]*;\s*$/.test(text);

    while (index < text.length) {
        const rest = text.slice(index);
        const character = text[index] ?? '';
        const inBlock = state.braces > 0 || declaration;

        if (rest.startsWith('/*')) {
            const close = text.indexOf('*/', index + 2);
            const end = close < 0 ? text.length : close + 2;

            pieces.push(span('c', text.slice(index, end)));
            state.comment = close < 0;
            index = end;
            continue;
        }

        if (character === '{' || character === '}') {
            state.braces = Math.max(0, state.braces + (character === '{' ? 1 : -1));
            pieces.push([null, character]);
            index += 1;
            continue;
        }

        const match = (inBlock ? cssValueToken : cssSelectorToken).exec(rest);

        if (!match) {
            pieces.push([null, character]);
            index += 1;
            continue;
        }

        const value = match[0];

        // at 规则的条件到 `{` 或 `;` 为止：媒体特性按属性名着色，数值按数字着色
        if (!inBlock && value.startsWith('@')) {
            const end = text.slice(index).search(/[{;]/);
            const condition = text.slice(index + value.length, end < 0 ? text.length : index + end);
            const features = tokenize(condition, /[a-z-]+(?=\s*:)|-?\d*\.?\d+(?:%|[a-z]+)?/g, (feature) => [
                span(/^[a-z]/.test(feature[0]) ? 'a' : 'n', feature[0]),
            ]);

            pieces.push(span('k', value), ...features);
            index += value.length + condition.length;

            // `@media` 这类条件规则的花括号里仍是规则，不算进声明块
            if (/^@(?:media|supports|container|layer)$/.test(value) && text[index] === '{') {
                pieces.push([null, '{']);
                index += 1;
            }

            continue;
        }

        const token: Token = !inBlock
            ? /^[.#]/.test(value) ? 'sel' : 'tsel'
            : /^(?:--|[a-z-]+$)/.test(value) && /^\s*:/.test(text.slice(index + value.length))
                ? 'a'
                : /^["']/.test(value)
                    ? 's'
                    : /^[\w-]+$/.test(value) && text[index + value.length] === '('
                        ? 'b'
                        : 'n';

        pieces.push(span(token, value));
        index += value.length;
    }

    return pieces;
}

/** JSON：键、字符串、数字与字面量。 */
function json(text: string): Piece[] {
    return tokenize(text, jsonToken, (match) => {
        if (match[1] !== undefined) {
            return [span(match[2] === undefined ? 's' : 'a', match[1])];
        }

        return [span(match[3] === undefined ? 'l' : 'n', match[0])];
    });
}

/** Markdown：标题、列表记号、强调、行内代码、代码块与链接。 */
function markdown(text: string, state: LineState): Piece[] {
    if (/^\s*```/.test(text)) {
        state.fence = !state.fence;

        return [span('cb', text)];
    }

    if (state.fence) {
        return [span('cb', text)];
    }

    if (/^#{1,6}\s/.test(text)) {
        return [span('h', text)];
    }

    const bullet = /^(\s*)([-*+]|\d+\.)(\s+)/.exec(text);
    const head: Piece[] = bullet
        ? [[null, bullet[1] ?? ''], span('d', bullet[2] ?? ''), [null, bullet[3] ?? '']]
        : [];
    const body = bullet ? text.slice(bullet[0].length) : text;

    const inline = tokenize(
        body,
        /(`[^`]+`)|(\*\*[^*]+\*\*)|(\*[^*\s][^*]*\*|_[^_\s][^_]*_)|\[([^\]]+)\]\(([^)]+)\)/g,
        (match): Piece[] => {
            if (match[1] !== undefined) {
                return [span('cb', match[1])];
            }

            if (match[2] !== undefined) {
                return [span('st', match[2])];
            }

            if (match[3] !== undefined) {
                return [span('em', match[3])];
            }

            return [
                [null, '['],
                span('s', match[4] ?? ''),
                [null, ']('],
                span('u', match[5] ?? ''),
                [null, ')'],
            ];
        },
    );

    return [...head, ...inline];
}

// MARK: - Private

/**
 * 一个单词的记号：`before`、`after` 是这一行里它前后的文字。
 *
 * 插值外 `.` 之后的属性名不着色，调用的方法按函数着色；其余先按词表取关键字、字面量与内置名，
 * 再按位置与写法取函数、属性名、类名与全大写的常量。插值里只按词表着色。
 */
function wordToken(word: string, before: string, after: string, inSubstitution: boolean): Piece {
    const called = /^\s*\(/.test(after);

    // 属性访问：`.` 之后的名字，展开运算符 `...` 之后的不算
    if (!inSubstitution && /(?:^|[^.])\.$/.test(before)) {
        return called ? span(builtIns.has(word) ? 'b' : 'f', word) : [null, word];
    }

    if (keywords.has(word)) {
        return span('k', word);
    }

    if (literals.has(word)) {
        return span('l', word);
    }

    // 内置的对象在插值外是类名，在插值里是内置名
    if (builtIns.has(word) || (inSubstitution && builtInObjects.has(word))) {
        return span('b', word);
    }

    if (inSubstitution) {
        return [null, word];
    }

    if (called) {
        return span('f', word);
    }

    if (/^\??:(?!:)/.test(after)) {
        return span('a', word);
    }

    // 首字母大写、含小写字母的是类名，全大写的是常量
    if (word === 'JSON' || (/^[A-Z]/.test(word) && /[a-z]/.test(word))) {
        return span('cl', word);
    }

    if (/^[A-Z][A-Z\d_]+$/.test(word)) {
        return span('i', word);
    }

    return [null, word];
}

/**
 * 模板字符串从 `start` 起的一段，返回它在这一行结束后的位置。
 *
 * `start` 是开头的反引号，`continued` 为真时是接着上一行的行首。字面文字是字符串，`${…}` 是插值：
 * 两端的记号与里面不着色的文字用插值色，里面的代码按插值的规则着色。到行尾还没遇到结束的反引号时记进状态。
 */
function template(text: string, start: number, continued: boolean, pieces: Piece[], state: LineState): number {
    let literal = start;
    let index = continued ? start : start + 1;

    while (index < text.length) {
        // 转义的字符属于字面文字
        if (text[index] === '\\') {
            index += 2;
            continue;
        }

        // 结束的反引号
        if (text[index] === '`') {
            pieces.push(span('s', text.slice(literal, index + 1)));
            state.template = false;

            return index + 1;
        }

        if (!text.startsWith('${', index)) {
            index += 1;
            continue;
        }

        // 插值之前的字面文字，再是插值本身
        const close = substitutionEnd(text, index + 2);
        const code = script(
            text.slice(index + 2, close),
            { comment: false, template: false, braces: 0, fence: false },
            true,
        );

        if (index > literal) {
            pieces.push(span('s', text.slice(literal, index)));
        }

        pieces.push(span('sub', '${'), ...code.map(([token, part]): Piece => [token ?? 'sub', part]));

        if (close < text.length) {
            pieces.push(span('sub', '}'));
        }

        index = close + 1;
        literal = index;
    }

    // 到行尾还没结束，下一行接着按模板字符串处理
    if (literal < text.length) {
        pieces.push(span('s', text.slice(literal)));
    }

    state.template = true;

    return text.length;
}

/** 用一个全局正则切一行：匹配到的部分交给 `pick` 着色，其余是不着色的文字。 */
function tokenize(text: string, pattern: RegExp, pick: (match: RegExpExecArray) => Piece[]): Piece[] {
    const pieces: Piece[] = [];
    let last = 0;

    for (const match of text.matchAll(pattern)) {
        pieces.push([null, text.slice(last, match.index)], ...pick(match));
        last = match.index + match[0].length;
    }

    pieces.push([null, text.slice(last)]);

    return pieces.filter(([, part]) => part !== '');
}

/** 引号字符串的结束位置（不含）；没有结束时到行尾。 */
function quotedEnd(text: string, start: number): number {
    const quote = text[start];

    for (let index = start + 1; index < text.length; index += 1) {
        if (text[index] === '\\') {
            index += 1;
        } else if (text[index] === quote) {
            return index + 1;
        }
    }

    return text.length;
}

/** 插值结尾的 `}` 的位置，里面成对的花括号与字符串跳过；这一行里没有时是行尾。 */
function substitutionEnd(text: string, start: number): number {
    let depth = 0;

    for (let index = start; index < text.length; index += 1) {
        const character = text[index];

        // 字符串里的花括号不算
        if (character === '"' || character === "'") {
            index = quotedEnd(text, index) - 1;
        } else if (character === '{') {
            depth += 1;
        } else if (character === '}') {
            if (depth === 0) {
                return index;
            }

            depth -= 1;
        }
    }

    return text.length;
}

/**
 * 从 `start` 的 `/` 开始的正则字面量结束后的位置；不是正则时返回 −1，这个 `/` 是除号。
 *
 * 正则只出现在值的位置：行首、左括号、逗号与运算符之后，或 `return` 这类关键字之后，并且这一行里有结束的 `/`。
 */
function regexpEnd(text: string, start: number): number {
    const before = text.slice(0, start).trimEnd();

    // 跟在名字、数字或右括号后面的 `/` 是除号
    if (before !== '' && !/[(,=:[!&|?{};]$/.test(before) && !/\b(?:return|typeof|case|throw)$/.test(before)) {
        return -1;
    }

    let inClass = false;

    // 找结束的 `/`：转义的字符与字符类 `[…]` 里的 `/` 不算，结束后跟着标志
    for (let index = start + 1; index < text.length; index += 1) {
        const character = text[index];

        if (character === '\\') {
            index += 1;
        } else if (character === '[' || character === ']') {
            inClass = character === '[';
        } else if (character === '/' && !inClass) {
            const flags = /^[a-z]*/.exec(text.slice(index + 1))?.[0] ?? '';

            return index + 1 + flags.length;
        }
    }

    return -1;
}

/** 一段带类别的文字。 */
function span(token: Token, text: string): Piece {
    return [token, text];
}
