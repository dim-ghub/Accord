//! Small, dependency-free helpers for formatted messages: a forgiving syntax highlighter for
//! code blocks (comments, strings, numbers, keywords and calls, for most C-like and scripting
//! languages) and a TeX-to-Unicode converter for `data-mx-maths`.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tok {
    Keyword,
    String,
    Comment,
    Number,
    Function,
}

const KEYWORDS: &[&str] = &[
    "abstract",
    "and",
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "def",
    "default",
    "defer",
    "del",
    "do",
    "elif",
    "else",
    "enum",
    "except",
    "export",
    "extends",
    "extern",
    "false",
    "final",
    "finally",
    "fn",
    "for",
    "from",
    "func",
    "function",
    "go",
    "if",
    "impl",
    "implements",
    "import",
    "in",
    "interface",
    "is",
    "lambda",
    "let",
    "local",
    "loop",
    "match",
    "mod",
    "mut",
    "namespace",
    "new",
    "nil",
    "None",
    "not",
    "null",
    "or",
    "package",
    "pass",
    "private",
    "protected",
    "pub",
    "public",
    "raise",
    "ref",
    "return",
    "self",
    "Self",
    "static",
    "struct",
    "super",
    "switch",
    "then",
    "this",
    "throw",
    "trait",
    "True",
    "False",
    "true",
    "try",
    "type",
    "typeof",
    "undefined",
    "unsafe",
    "use",
    "val",
    "var",
    "void",
    "where",
    "while",
    "with",
    "yield",
    "end",
    "fi",
    "done",
    "esac",
    "echo",
    "select",
    "insert",
    "update",
    "delete",
    "create",
    "table",
    "into",
    "values",
    "join",
    "on",
    "group",
    "order",
    "by",
    "having",
    "limit",
    "int",
    "bool",
    "char",
    "float",
    "double",
    "long",
    "short",
    "unsigned",
    "string",
    "u8",
    "u16",
    "u32",
    "u64",
    "i8",
    "i16",
    "i32",
    "i64",
    "f32",
    "f64",
    "usize",
    "isize",
    "str",
];

/// Languages whose line comments start with `#`.
fn hash_comments(lang: Option<&str>) -> bool {
    matches!(
        lang,
        Some(
            "python"
                | "py"
                | "sh"
                | "bash"
                | "shell"
                | "zsh"
                | "fish"
                | "ruby"
                | "rb"
                | "yaml"
                | "yml"
                | "toml"
                | "perl"
                | "r"
                | "nix"
                | "make"
                | "makefile"
                | "dockerfile"
                | "conf"
                | "ini"
                | "elixir"
                | "ex"
        )
    )
}

/// Languages whose line comments start with `--`.
fn dash_comments(lang: Option<&str>) -> bool {
    matches!(lang, Some("sql" | "lua" | "haskell" | "hs" | "elm" | "ada"))
}

/// The highlighted ranges of `code` (everything else is plain). `lang` is the
/// `language-…` class, lower-cased, when the sender gave one.
pub fn highlight(code: &str, lang: Option<&str>) -> Vec<(Range<usize>, Tok)> {
    let (hash, dash) = (hash_comments(lang), dash_comments(lang));
    // Unlabelled code: `#` comments only at the start of a line, followed by a space
    // (so C's `#include` and Rust's `#[derive]` stay code).
    let guess_hash = lang.is_none();
    let b = code.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let at_line_start = |i: usize| code[..i].rsplit('\n').next().is_none_or(|l| l.trim().is_empty());
    while i < b.len() {
        let c = b[i];
        let rest = &code[i..];
        let line_end = |from: usize| code[from..].find('\n').map_or(code.len(), |n| from + n);
        if rest.starts_with("//") && !hash && !dash
            || hash && c == b'#'
            || guess_hash && c == b'#' && at_line_start(i) && rest[1..].starts_with([' ', '!'])
            || dash && rest.starts_with("--")
        {
            let end = line_end(i);
            out.push((i..end, Tok::Comment));
            i = end;
        } else if rest.starts_with("/*") && !hash {
            let end = rest[2..].find("*/").map_or(code.len(), |n| i + 2 + n + 2);
            out.push((i..end, Tok::Comment));
            i = end;
        } else if c == b'"' || c == b'\'' || c == b'`' {
            // A lone apostrophe in prose or a Rust lifetime ('a) isn't a string.
            if c == b'\''
                && !matches!(
                    lang,
                    Some("python" | "py" | "js" | "javascript" | "ts" | "typescript" | "sh" | "bash" | "sql" | "lua")
                )
            {
                let close = rest[1..].char_indices().take(3).find(|(_, ch)| *ch == '\'');
                if close.is_none() {
                    i += 1;
                    continue;
                }
            }
            let mut j = i + 1;
            while j < b.len() && b[j] != c && !(b[j] == b'\n' && c != b'`') {
                if b[j] == b'\\' {
                    j += 1;
                }
                j += 1;
            }
            let end = (j + 1).min(b.len());
            out.push((i..end, Tok::String));
            i = end;
        } else if c.is_ascii_digit() && (i == 0 || !is_word(b[i - 1])) {
            let mut j = i;
            while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'.' || b[j] == b'_') {
                j += 1;
            }
            out.push((i..j, Tok::Number));
            i = j;
        } else if is_word(c) && !c.is_ascii_digit() {
            let mut j = i;
            while j < b.len() && is_word(b[j]) {
                j += 1;
            }
            let word = &code[i..j];
            if KEYWORDS.contains(&word) {
                out.push((i..j, Tok::Keyword));
            } else if code[j..].starts_with('(') || code[j..].starts_with("!(") {
                out.push((i..j, Tok::Function));
            }
            i = j;
        } else {
            // Step over one whole character (multi-byte safe).
            i += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    out
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

// ---- TeX ------------------------------------------------------------------------------------

const SYMBOLS: &[(&str, &str)] = &[
    ("alpha", "α"),
    ("beta", "β"),
    ("gamma", "γ"),
    ("delta", "δ"),
    ("epsilon", "ε"),
    ("varepsilon", "ε"),
    ("zeta", "ζ"),
    ("eta", "η"),
    ("theta", "θ"),
    ("vartheta", "ϑ"),
    ("iota", "ι"),
    ("kappa", "κ"),
    ("lambda", "λ"),
    ("mu", "μ"),
    ("nu", "ν"),
    ("xi", "ξ"),
    ("pi", "π"),
    ("rho", "ρ"),
    ("sigma", "σ"),
    ("tau", "τ"),
    ("upsilon", "υ"),
    ("phi", "φ"),
    ("varphi", "φ"),
    ("chi", "χ"),
    ("psi", "ψ"),
    ("omega", "ω"),
    ("Gamma", "Γ"),
    ("Delta", "Δ"),
    ("Theta", "Θ"),
    ("Lambda", "Λ"),
    ("Xi", "Ξ"),
    ("Pi", "Π"),
    ("Sigma", "Σ"),
    ("Phi", "Φ"),
    ("Psi", "Ψ"),
    ("Omega", "Ω"),
    ("sum", "∑"),
    ("prod", "∏"),
    ("int", "∫"),
    ("iint", "∬"),
    ("oint", "∮"),
    ("infty", "∞"),
    ("partial", "∂"),
    ("nabla", "∇"),
    ("pm", "±"),
    ("mp", "∓"),
    ("times", "×"),
    ("div", "÷"),
    ("cdot", "·"),
    ("cdots", "⋯"),
    ("ldots", "…"),
    ("dots", "…"),
    ("leq", "≤"),
    ("le", "≤"),
    ("geq", "≥"),
    ("ge", "≥"),
    ("neq", "≠"),
    ("ne", "≠"),
    ("approx", "≈"),
    ("equiv", "≡"),
    ("sim", "∼"),
    ("propto", "∝"),
    ("in", "∈"),
    ("notin", "∉"),
    ("subset", "⊂"),
    ("subseteq", "⊆"),
    ("supset", "⊃"),
    ("cup", "∪"),
    ("cap", "∩"),
    ("emptyset", "∅"),
    ("forall", "∀"),
    ("exists", "∃"),
    ("neg", "¬"),
    ("land", "∧"),
    ("lor", "∨"),
    ("to", "→"),
    ("rightarrow", "→"),
    ("leftarrow", "←"),
    ("Rightarrow", "⇒"),
    ("Leftarrow", "⇐"),
    ("leftrightarrow", "↔"),
    ("Leftrightarrow", "⇔"),
    ("mapsto", "↦"),
    ("implies", "⟹"),
    ("iff", "⟺"),
    ("degree", "°"),
    ("circ", "∘"),
    ("ast", "∗"),
    ("star", "⋆"),
    ("hbar", "ℏ"),
    ("ell", "ℓ"),
    ("Re", "ℜ"),
    ("Im", "ℑ"),
    ("aleph", "ℵ"),
    ("angle", "∠"),
    ("perp", "⊥"),
    ("parallel", "∥"),
    ("langle", "⟨"),
    ("rangle", "⟩"),
    ("lfloor", "⌊"),
    ("rfloor", "⌋"),
    ("lceil", "⌈"),
    ("rceil", "⌉"),
    ("quad", "  "),
    ("qquad", "    "),
    ("sin", "sin"),
    ("cos", "cos"),
    ("tan", "tan"),
    ("log", "log"),
    ("ln", "ln"),
    ("exp", "exp"),
    ("lim", "lim"),
    ("max", "max"),
    ("min", "min"),
    ("det", "det"),
    ("mod", "mod"),
    ("N", "ℕ"),
    ("Z", "ℤ"),
    ("Q", "ℚ"),
    ("R", "ℝ"),
    ("C", "ℂ"),
];

fn sup(c: char) -> Option<char> {
    Some(match c {
        '0' => '⁰',
        '1' => '¹',
        '2' => '²',
        '3' => '³',
        '4' => '⁴',
        '5' => '⁵',
        '6' => '⁶',
        '7' => '⁷',
        '8' => '⁸',
        '9' => '⁹',
        '+' => '⁺',
        '-' => '⁻',
        '=' => '⁼',
        '(' => '⁽',
        ')' => '⁾',
        'n' => 'ⁿ',
        'i' => 'ⁱ',
        'x' => 'ˣ',
        'y' => 'ʸ',
        'a' => 'ᵃ',
        'b' => 'ᵇ',
        'c' => 'ᶜ',
        'd' => 'ᵈ',
        'e' => 'ᵉ',
        'k' => 'ᵏ',
        'm' => 'ᵐ',
        'T' => 'ᵀ',
        ' ' => ' ',
        _ => return None,
    })
}

fn sub(c: char) -> Option<char> {
    Some(match c {
        '0' => '₀',
        '1' => '₁',
        '2' => '₂',
        '3' => '₃',
        '4' => '₄',
        '5' => '₅',
        '6' => '₆',
        '7' => '₇',
        '8' => '₈',
        '9' => '₉',
        '+' => '₊',
        '-' => '₋',
        '=' => '₌',
        '(' => '₍',
        ')' => '₎',
        'a' => 'ₐ',
        'e' => 'ₑ',
        'i' => 'ᵢ',
        'j' => 'ⱼ',
        'k' => 'ₖ',
        'n' => 'ₙ',
        'm' => 'ₘ',
        'x' => 'ₓ',
        'o' => 'ₒ',
        'r' => 'ᵣ',
        't' => 'ₜ',
        ' ' => ' ',
        _ => return None,
    })
}

/// TeX maths as readable Unicode: Greek letters and symbols, simple super- and subscripts,
/// `\frac{a}{b}` as `a⁄b` (or `(a)/(b)`), `\sqrt{x}` as `√x`. Anything it doesn't know stays as
/// written, so nothing is lost.
pub fn tex_to_unicode(tex: &str) -> String {
    let mut p = TexParser { s: tex.trim().chars().collect(), i: 0 };
    p.until(None)
}

struct TexParser {
    s: Vec<char>,
    i: usize,
}

impl TexParser {
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }

    /// One argument: `{…}` or a single character / command.
    fn arg(&mut self) -> String {
        while self.peek() == Some(' ') {
            self.i += 1;
        }
        match self.peek() {
            Some('{') => {
                self.i += 1;
                self.until(Some('}'))
            }
            Some('\\') => self.command(),
            Some(c) => {
                self.i += 1;
                c.to_string()
            }
            None => String::new(),
        }
    }

    fn command(&mut self) -> String {
        self.i += 1; // backslash
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        if self.i == start {
            // \{ \} \, \; \! \\ and friends.
            let c = self.peek().unwrap_or(' ');
            self.i += 1;
            return match c {
                ',' | ';' | ':' | ' ' => " ".into(),
                '!' => String::new(),
                '\\' => "\n".into(),
                c => c.to_string(),
            };
        }
        let name: String = self.s[start..self.i].iter().collect();
        match name.as_str() {
            "frac" | "dfrac" | "tfrac" => {
                let (a, b) = (self.arg(), self.arg());
                let wrap = |x: String| if x.chars().count() > 1 { format!("({x})") } else { x };
                format!("{}/{}", wrap(a), wrap(b))
            }
            "sqrt" => {
                let x = self.arg();
                if x.chars().count() > 1 {
                    format!("√({x})")
                } else {
                    format!("√{x}")
                }
            }
            "text" | "mathrm" | "mathbf" | "mathit" | "operatorname" | "textbf" | "mathsf" | "mathtt" => self.arg(),
            "mathbb" => {
                let x = self.arg();
                SYMBOLS.iter().find(|(n, _)| *n == x).map_or(x, |(_, s)| (*s).to_owned())
            }
            "left" | "right" | "big" | "Big" | "bigg" | "Bigg" | "displaystyle" | "limits" => String::new(),
            "begin" | "end" => {
                self.arg();
                String::new()
            }
            _ => SYMBOLS.iter().find(|(n, _)| *n == name).map_or_else(|| format!("\\{name}"), |(_, s)| (*s).to_owned()),
        }
    }

    fn until(&mut self, close: Option<char>) -> String {
        let mut out = String::new();
        while let Some(c) = self.peek() {
            if Some(c) == close {
                self.i += 1;
                break;
            }
            match c {
                '\\' => out.push_str(&self.command()),
                '{' => {
                    self.i += 1;
                    out.push_str(&self.until(Some('}')));
                }
                '^' | '_' => {
                    self.i += 1;
                    let x = self.arg();
                    let map = if c == '^' { sup } else { sub };
                    match x.chars().map(map).collect::<Option<String>>() {
                        Some(s) => out.push_str(&s),
                        None if x.chars().count() == 1 => {
                            out.push(c);
                            out.push_str(&x);
                        }
                        None => {
                            out.push(c);
                            out.push('(');
                            out.push_str(&x);
                            out.push(')');
                        }
                    }
                }
                '&' => {
                    self.i += 1;
                    out.push(' ');
                }
                _ => {
                    self.i += 1;
                    out.push(c);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds<'a>(code: &'a str, lang: Option<&str>) -> Vec<(&'a str, Tok)> {
        highlight(code, lang).into_iter().map(|(r, t)| (&code[r], t)).collect()
    }

    #[test]
    fn rust_like() {
        let k = kinds("let x = foo(\"hi\", 42); // done", Some("rust"));
        assert_eq!(
            k,
            vec![
                ("let", Tok::Keyword),
                ("foo", Tok::Function),
                ("\"hi\"", Tok::String),
                ("42", Tok::Number),
                ("// done", Tok::Comment)
            ]
        );
    }

    #[test]
    fn python_hash_comment() {
        let k = kinds("def f():  # note\n    return 'x'", Some("python"));
        assert!(k.contains(&("def", Tok::Keyword)));
        assert!(k.contains(&("# note", Tok::Comment)));
        assert!(k.contains(&("'x'", Tok::String)));
    }

    #[test]
    fn unlabelled_keeps_attributes() {
        let k = kinds("#[derive(Debug)]\nstruct A;", None);
        assert!(!k.iter().any(|(_, t)| *t == Tok::Comment));
        assert!(k.contains(&("struct", Tok::Keyword)));
    }

    #[test]
    fn lifetimes_are_not_strings() {
        let k = kinds("fn f<'a>(x: &'a str) {}", Some("rust"));
        assert!(!k.iter().any(|(_, t)| *t == Tok::String));
    }

    #[test]
    fn tex() {
        assert_eq!(tex_to_unicode(r"e^{i\pi} + 1 = 0"), "e^(iπ) + 1 = 0");
        assert_eq!(tex_to_unicode(r"x_1^2"), "x₁²");
        assert_eq!(tex_to_unicode(r"\frac{a+b}{2}"), "(a+b)/2");
        assert_eq!(tex_to_unicode(r"\sum_{i=1}^{n} i"), "∑ᵢ₌₁ⁿ i");
        assert_eq!(tex_to_unicode(r"\sqrt{2} \leq \alpha"), "√2 ≤ α");
        assert_eq!(tex_to_unicode(r"\mathbb{R}"), "ℝ");
        assert_eq!(tex_to_unicode(r"\unknown{x}"), r"\unknownx");
    }
}

/// Message bodies come from anyone: the parsers must never panic on odd text, and highlight
/// ranges must fall on character boundaries (they are used to slice the code).
#[cfg(test)]
mod robustness {
    const NASTY: &[&str] = &[
        "\"\\€\" '€' `\\é` /* é */ // ü\n# ñ\n-- ß",
        "&#x110000; &#xD800; &#99999999999; &; &amp &#; &#x; <> </> <<a>> <b <i>x</b></i>",
        "<a href=\"https://é.example/ü?q=€\">l</a> https://exa\u{a0}mple.org/€ www.ü.de",
        "\\frac{\\alpha}{\\beta} \\sqrt{€} ^ _ \\ \\\\ {",
        "'a 'é' '€€€' \"unterminated é",
        "<pre><code class=\"language-rust\">fn é() { let s = \"€\\\"\"; }</code></pre>",
        "<ol start=\"-5\"><li>x</li></ol><ol start=\"99999999999999\"><li>y</li></ol>",
        "<h0>a</h0><h9>b</h9><hx>c</hx><mx-reply>quoted</mx-reply>",
    ];

    #[test]
    fn parsers_survive_odd_input() {
        for s in NASTY {
            // Every prefix that ends on a character boundary, so truncated input is covered.
            for (end, _) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
                let t = &s[..end];
                let _ = crate::richtext::parse_html(t);
                let _ = crate::richtext::parse_plain(t);
                let _ = crate::richtext::linkify(t);
                let _ = super::tex_to_unicode(t);
                for lang in [None, Some("rust"), Some("python"), Some("sql"), Some("sh")] {
                    for (r, _) in super::highlight(t, lang) {
                        assert!(t.is_char_boundary(r.start) && t.is_char_boundary(r.end), "{t:?} {r:?}");
                        assert!(r.start <= r.end && r.end <= t.len());
                    }
                }
            }
        }
    }
}
