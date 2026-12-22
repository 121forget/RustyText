// SPDX-License-Identifier: GPL-3.0-or-later

//! LaTeX math -> OMML (Office Math Markup Language) converter.
//!
//! Pure, dependency-free parser for the common LaTeX math subset. It produces
//! a self-contained `<m:oMath>` XML fragment that Word accepts as Office Math
//! markup. Unsupported commands degrade to upright text instead of failing,
//! so arbitrary selections still produce usable output.

use std::fmt::Write as _;

const OMML_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/math";

#[derive(Clone, Debug, PartialEq, Eq, Default)]
struct TextStyle {
    bold: bool,
    upright: bool,
    script: Option<&'static str>,
    normal: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Node {
    Text {
        text: String,
        style: TextStyle,
    },
    Seq(Vec<Node>),
    Frac {
        num: Vec<Node>,
        den: Vec<Node>,
        no_bar: bool,
    },
    Sqrt {
        deg: Option<Vec<Node>>,
        body: Vec<Node>,
    },
    Script {
        base: Vec<Node>,
        sub: Option<Vec<Node>>,
        sup: Option<Vec<Node>>,
    },
    Nary {
        chr: char,
        under_over: bool,
        sub: Option<Vec<Node>>,
        sup: Option<Vec<Node>>,
        body: Vec<Node>,
    },
    Delim {
        beg: String,
        end: String,
        body: Vec<Node>,
    },
    Matrix {
        rows: Vec<Vec<Vec<Node>>>,
        delimiters: Option<(String, String)>,
    },
    Accent {
        chr: char,
        body: Vec<Node>,
    },
    Bar {
        top: bool,
        body: Vec<Node>,
    },
    Func {
        name: Vec<Node>,
        arg: Vec<Node>,
    },
    LimLow {
        base: Vec<Node>,
        lim: Vec<Node>,
    },
    LimUpp {
        base: Vec<Node>,
        lim: Vec<Node>,
    },
}

fn math_text(text: impl Into<String>) -> Node {
    Node::Text {
        text: text.into(),
        style: TextStyle::default(),
    }
}

fn upright_text(text: impl Into<String>) -> Node {
    Node::Text {
        text: text.into(),
        style: TextStyle {
            upright: true,
            ..Default::default()
        },
    }
}

fn normal_text(text: impl Into<String>, bold: bool) -> Node {
    Node::Text {
        text: text.into(),
        style: TextStyle {
            bold,
            normal: true,
            ..Default::default()
        },
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Command(String),
    CommandChar(char),
    Char(char),
    Space,
}

fn tokenize(input: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek().copied() {
                Some(next) if next.is_whitespace() => {
                    chars.next();
                    out.push(Token::Space);
                }
                Some(next) if next.is_alphabetic() => {
                    let mut name = String::new();
                    while let Some(&ch) = chars.peek() {
                        if ch.is_alphabetic() {
                            name.push(ch);
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    out.push(Token::Command(name));
                }
                Some(next) => {
                    chars.next();
                    out.push(Token::CommandChar(next));
                }
                None => out.push(Token::CommandChar('\\')),
            }
        } else if c.is_whitespace() {
            out.push(Token::Space);
        } else {
            out.push(Token::Char(c));
        }
    }
    out
}

#[derive(Clone, Copy, Debug, Default)]
struct Stop {
    group: bool,
    right: bool,
    cell: bool,
    bracket: bool,
    nary: bool,
}

fn is_operand_boundary(tok: &Token) -> bool {
    match tok {
        Token::Char(c) => matches!(c, '+' | '-' | '=' | '<' | '>' | ',' | ';'),
        Token::Command(name) => matches!(
            name.as_str(),
            "pm" | "mp"
                | "times"
                | "div"
                | "cdot"
                | "ast"
                | "le"
                | "leq"
                | "ge"
                | "geq"
                | "ne"
                | "neq"
                | "approx"
                | "equiv"
                | "sim"
                | "simeq"
                | "cong"
                | "propto"
                | "to"
                | "rightarrow"
                | "leftarrow"
                | "Rightarrow"
                | "Leftarrow"
                | "leftrightarrow"
                | "Leftrightarrow"
                | "implies"
                | "iff"
                | "in"
                | "notin"
                | "subset"
                | "subseteq"
                | "supset"
                | "supseteq"
                | "cup"
                | "cap"
                | "ll"
                | "gg"
                | "prec"
                | "succ"
                | "mid"
                | "wedge"
                | "vee"
                | "oplus"
                | "otimes"
                | "parallel"
                | "perp"
        ),
        _ => false,
    }
}

fn symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        // Greek lower-case
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" => "ϵ",
        "varepsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" => "θ",
        "vartheta" => "ϑ",
        "iota" => "ι",
        "kappa" => "κ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "omicron" => "ο",
        "pi" => "π",
        "varpi" => "ϖ",
        "rho" => "ρ",
        "varrho" => "ϱ",
        "sigma" => "σ",
        "varsigma" => "ς",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" => "ϕ",
        "varphi" => "φ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        // Greek upper-case
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Upsilon" => "Υ",
        "Phi" => "Φ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        // Operators and relations
        "pm" => "±",
        "mp" => "∓",
        "times" => "×",
        "div" => "÷",
        "cdot" => "⋅",
        "ast" => "∗",
        "star" => "⋆",
        "circ" => "∘",
        "bullet" => "∙",
        "oplus" => "⊕",
        "ominus" => "⊖",
        "otimes" => "⊗",
        "oslash" => "⊘",
        "le" | "leq" | "leqslant" => "≤",
        "ge" | "geq" | "geqslant" => "≥",
        "ne" | "neq" => "≠",
        "approx" => "≈",
        "equiv" => "≡",
        "sim" => "∼",
        "simeq" => "≃",
        "cong" => "≅",
        "propto" => "∝",
        "ll" => "≪",
        "gg" => "≫",
        "prec" => "≺",
        "succ" => "≻",
        "preceq" => "⪯",
        "succeq" => "⪰",
        "mid" => "∣",
        "nmid" => "∤",
        "parallel" => "∥",
        "perp" => "⊥",
        // Arrows
        "to" | "rightarrow" => "→",
        "leftarrow" => "←",
        "leftrightarrow" => "↔",
        "Rightarrow" | "implies" => "⇒",
        "Leftarrow" => "⇐",
        "Leftrightarrow" | "iff" => "⇔",
        "uparrow" => "↑",
        "downarrow" => "↓",
        "mapsto" => "↦",
        "longleftarrow" => "⟵",
        "longrightarrow" => "⟶",
        "longleftrightarrow" => "⟷",
        "Longleftarrow" => "⟸",
        "Longrightarrow" => "⟹",
        "Longleftrightarrow" => "⟺",
        // Sets and logic
        "in" => "∈",
        "notin" => "∉",
        "ni" => "∋",
        "subset" => "⊂",
        "supset" => "⊃",
        "subseteq" => "⊆",
        "supseteq" => "⊇",
        "nsubseteq" => "⊈",
        "nsupseteq" => "⊉",
        "cup" => "∪",
        "cap" => "∩",
        "setminus" => "∖",
        "emptyset" | "varnothing" => "∅",
        "forall" => "∀",
        "exists" => "∃",
        "nexists" => "∄",
        "neg" | "lnot" => "¬",
        "land" => "∧",
        "lor" => "∨",
        "wedge" => "∧",
        "vee" => "∨",
        "therefore" => "∴",
        "because" => "∵",
        "vdash" => "⊢",
        "models" => "⊨",
        // Miscellaneous symbols
        "infty" => "∞",
        "partial" => "∂",
        "nabla" => "∇",
        "angle" => "∠",
        "prime" => "′",
        "hbar" => "ℏ",
        "ell" => "ℓ",
        "Re" => "ℜ",
        "Im" => "ℑ",
        "aleph" => "ℵ",
        "wp" => "℘",
        "dots" | "ldots" => "…",
        "cdots" => "⋯",
        "vdots" => "⋮",
        "ddots" => "⋱",
        "degree" => "°",
        "dag" => "†",
        "ddag" => "‡",
        "dagger" => "†",
        "ddagger" => "‡",
        "copyright" => "©",
        "pounds" => "£",
        "euro" => "€",
        "section" => "§",
        "clubsuit" => "♣",
        "diamondsuit" => "♢",
        "heartsuit" => "♡",
        "spadesuit" => "♠",
        "lt" => "<",
        "gt" => ">",
        _ => return None,
    })
}

fn nary_command(name: &str) -> Option<(char, bool)> {
    Some(match name {
        "sum" => ('∑', true),
        "prod" => ('∏', true),
        "coprod" => ('∐', true),
        "bigcup" => ('⋃', true),
        "bigcap" => ('⋂', true),
        "bigvee" => ('⋁', true),
        "bigwedge" => ('⋀', true),
        "bigoplus" => ('⨁', true),
        "bigotimes" => ('⨂', true),
        "int" => ('∫', false),
        "iint" => ('∬', false),
        "iiint" => ('∭', false),
        "oint" => ('∮', false),
        _ => return None,
    })
}

fn function_command(name: &str) -> Option<(&'static str, bool)> {
    // (display name, limits are placed under/over by default)
    Some(match name {
        "sin" => ("sin", false),
        "cos" => ("cos", false),
        "tan" => ("tan", false),
        "cot" => ("cot", false),
        "sec" => ("sec", false),
        "csc" => ("csc", false),
        "arcsin" => ("arcsin", false),
        "arccos" => ("arccos", false),
        "arctan" => ("arctan", false),
        "sinh" => ("sinh", false),
        "cosh" => ("cosh", false),
        "tanh" => ("tanh", false),
        "coth" => ("coth", false),
        "log" => ("log", false),
        "ln" => ("ln", false),
        "lg" => ("lg", false),
        "exp" => ("exp", false),
        "lim" => ("lim", true),
        "limsup" => ("lim sup", true),
        "liminf" => ("lim inf", true),
        "max" => ("max", true),
        "min" => ("min", true),
        "sup" => ("sup", true),
        "inf" => ("inf", true),
        "det" => ("det", true),
        "dim" => ("dim", false),
        "gcd" => ("gcd", true),
        "hom" => ("hom", false),
        "ker" => ("ker", true),
        "arg" => ("arg", false),
        "deg" => ("deg", true),
        "Pr" => ("Pr", true),
        "mod" => ("mod", false),
        "bmod" => ("mod", false),
        "pmod" => ("mod", false),
        _ => return None,
    })
}

fn accent_command(name: &str) -> Option<char> {
    Some(match name {
        "hat" | "widehat" => '\u{0302}',
        "tilde" | "widetilde" => '\u{0303}',
        "bar" => '\u{0304}',
        "vec" | "overrightarrow" => '\u{20D7}',
        "overleftarrow" => '\u{20D6}',
        "dot" => '\u{0307}',
        "ddot" => '\u{0308}',
        "dddot" => '\u{20DB}',
        "check" => '\u{030C}',
        "breve" => '\u{0306}',
        "acute" => '\u{0301}',
        "grave" => '\u{0300}',
        "mathring" | "ring" => '\u{030A}',
        _ => return None,
    })
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let tok = self.tokens.get(self.pos).cloned();
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn skip_spaces(&mut self) {
        while matches!(self.peek(), Some(Token::Space)) {
            self.pos += 1;
        }
    }

    fn is_command(&self, name: &str) -> bool {
        matches!(self.peek(), Some(Token::Command(cmd)) if cmd == name)
    }

    fn at_stop(&self, stop: Stop, has_content: bool) -> bool {
        let Some(tok) = self.peek() else {
            return true;
        };
        match tok {
            Token::Char('}') if stop.group => true,
            Token::Char(']') if stop.bracket => true,
            Token::Char('&') if stop.cell => true,
            Token::CommandChar('\\') if stop.cell => true,
            Token::Command(name)
                if stop.cell && (name == "end" || name == "cr") =>
            {
                true
            }
            Token::Command(name) if stop.right && name == "right" => true,
            _ if stop.nary && has_content && is_operand_boundary(tok) => true,
            _ => false,
        }
    }

    fn parse_sequence(&mut self, stop: Stop) -> Vec<Node> {
        let mut nodes = Vec::new();
        loop {
            self.skip_spaces();
            if self.at_stop(stop, !nodes.is_empty()) {
                break;
            }
            let Some(mut base) = self.parse_atom(stop) else {
                break;
            };
            loop {
                self.skip_spaces();
                match self.peek() {
                    Some(Token::Char('^')) => {
                        self.pos += 1;
                        let sup = self.parse_argument();
                        base = attach_script(base, None, Some(sup));
                    }
                    Some(Token::Char('_')) => {
                        self.pos += 1;
                        let sub = self.parse_argument();
                        base = attach_script(base, Some(sub), None);
                    }
                    Some(Token::Char('\'')) => {
                        let mut primes = String::new();
                        while matches!(self.peek(), Some(Token::Char('\''))) {
                            primes.push('′');
                            self.pos += 1;
                        }
                        let sup = vec![math_text(primes)];
                        base = attach_script(base, None, Some(sup));
                    }
                    _ => break,
                }
            }
            nodes.push(base);
        }
        nodes
    }

    fn parse_atom(&mut self, stop: Stop) -> Option<Node> {
        self.skip_spaces();
        let tok = self.peek()?.clone();
        match tok {
            Token::Space => None,
            Token::Char(c) => {
                match c {
                    '{' => {
                        self.pos += 1;
                        let inner = self.parse_sequence(Stop {
                            group: true,
                            ..Default::default()
                        });
                        self.skip_spaces();
                        if matches!(self.peek(), Some(Token::Char('}'))) {
                            self.pos += 1;
                        }
                        Some(Node::Seq(inner))
                    }
                    '}' | ']' | '&' if stop.group || stop.bracket || stop.cell => None,
                    '^' | '_' | '\'' => Some(Node::Seq(Vec::new())),
                    '$' => {
                        self.pos += 1;
                        Some(Node::Seq(Vec::new()))
                    }
                    '~' => {
                        self.pos += 1;
                        Some(math_text(" "))
                    }
                    '-' => {
                        self.pos += 1;
                        Some(math_text("−"))
                    }
                    '*' => {
                        self.pos += 1;
                        Some(math_text("∗"))
                    }
                    c if c.is_alphanumeric() => {
                        let mut text = String::new();
                        while let Some(Token::Char(ch)) = self.peek() {
                            if ch.is_alphanumeric() {
                                text.push(*ch);
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                        Some(math_text(text))
                    }
                    other => {
                        self.pos += 1;
                        Some(math_text(other.to_string()))
                    }
                }
            }
            Token::CommandChar(c) => {
                self.pos += 1;
                Some(self.command_char_node(c))
            }
            Token::Command(name) => {
                self.pos += 1;
                Some(self.parse_command(&name, stop))
            }
        }
    }

    fn parse_single_atom(&mut self) -> Option<Node> {
        self.skip_spaces();
        let tok = self.peek()?.clone();
        match tok {
            Token::Space => None,
            Token::Char(c) => {
                if c == '}' || c == '^' || c == '_' || c == '&' {
                    return None;
                }
                if c == '{' {
                    return Some(Node::Seq(self.parse_argument()));
                }
                self.pos += 1;
                Some(match c {
                    '-' => math_text("−"),
                    '~' => math_text(" "),
                    '$' => Node::Seq(Vec::new()),
                    _ => math_text(c.to_string()),
                })
            }
            Token::CommandChar(c) => {
                self.pos += 1;
                Some(self.command_char_node(c))
            }
            Token::Command(name) => {
                self.pos += 1;
                Some(self.parse_command(&name, Stop::default()))
            }
        }
    }

    fn parse_argument(&mut self) -> Vec<Node> {
        self.skip_spaces();
        if matches!(self.peek(), Some(Token::Char('{'))) {
            self.pos += 1;
            let nodes = self.parse_sequence(Stop {
                group: true,
                ..Default::default()
            });
            self.skip_spaces();
            if matches!(self.peek(), Some(Token::Char('}'))) {
                self.pos += 1;
            }
            nodes
        } else if let Some(node) = self.parse_single_atom() {
            vec![node]
        } else {
            Vec::new()
        }
    }

    fn command_char_node(&self, c: char) -> Node {
        match c {
            '{' | '}' | '%' | '$' | '&' | '#' | '_' => math_text(c.to_string()),
            '|' => math_text("‖"),
            '\\' => math_text(" "),
            ',' | ';' | ':' | ' ' => math_text(" "),
            '!' => Node::Seq(Vec::new()),
            other => math_text(other.to_string()),
        }
    }

    /// Reads a raw brace-delimited group (used for `\text{...}` and
    /// environment names) preserving spaces.
    fn parse_raw_group(&mut self) -> Option<String> {
        self.skip_spaces();
        if !matches!(self.peek(), Some(Token::Char('{'))) {
            return None;
        }
        self.pos += 1;
        let mut depth = 1usize;
        let mut out = String::new();
        while let Some(tok) = self.next() {
            match tok {
                Token::Char('{') => {
                    depth += 1;
                    out.push('{');
                }
                Token::Char('}') => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(out);
                    }
                    out.push('}');
                }
                Token::Space => out.push(' '),
                Token::Char(c) => out.push(c),
                Token::CommandChar(c) => match c {
                    '{' => out.push('{'),
                    '}' => out.push('}'),
                    '%' | '$' | '&' | '#' | '_' => out.push(c),
                    '\\' => out.push(' '),
                    ' ' | ',' | ';' | ':' => out.push(' '),
                    other => out.push(other),
                },
                Token::Command(name) => match name.as_str() {
                    "backslash" | "textbackslash" => out.push('\\'),
                    "quad" => out.push(' '),
                    "qquad" => out.push_str("  "),
                    "ldots" => out.push('…'),
                    other => out.push_str(other),
                },
            }
        }
        Some(out)
    }

    fn parse_delimiter(&mut self) -> String {
        self.skip_spaces();
        match self.next() {
            Some(Token::Char(c)) => {
                if c == '.' {
                    String::new()
                } else {
                    c.to_string()
                }
            }
            Some(Token::CommandChar(c)) => match c {
                '{' => "{".into(),
                '}' => "}".into(),
                '|' => "‖".into(),
                _ => String::new(),
            },
            Some(Token::Command(name)) => delimiter_command(&name),
            _ => String::new(),
        }
    }

    fn parse_command(&mut self, name: &str, stop: Stop) -> Node {
        if let Some((chr, under_over)) = nary_command(name) {
            return self.parse_nary(chr, under_over, stop);
        }
        if let Some((display, under_limits)) = function_command(name) {
            return self.parse_function(display, under_limits, stop);
        }
        if let Some(chr) = accent_command(name) {
            let body = self.parse_argument();
            return Node::Accent { chr, body };
        }
        if let Some(text) = symbol(name) {
            return math_text(text);
        }
        match name {
            "frac" | "dfrac" | "tfrac" | "cfrac" => {
                let num = self.parse_argument();
                let den = self.parse_argument();
                Node::Frac {
                    num,
                    den,
                    no_bar: false,
                }
            }
            "binom" | "dbinom" | "tbinom" => {
                let top = self.parse_argument();
                let bottom = self.parse_argument();
                Node::Delim {
                    beg: "(".into(),
                    end: ")".into(),
                    body: vec![Node::Frac {
                        num: top,
                        den: bottom,
                        no_bar: true,
                    }],
                }
            }
            "sqrt" => {
                self.skip_spaces();
                let deg = if matches!(self.peek(), Some(Token::Char('['))) {
                    self.pos += 1;
                    let deg_nodes = self.parse_sequence(Stop {
                        bracket: true,
                        ..Default::default()
                    });
                    self.skip_spaces();
                    if matches!(self.peek(), Some(Token::Char(']'))) {
                        self.pos += 1;
                    }
                    Some(deg_nodes)
                } else {
                    None
                };
                let body = self.parse_argument();
                Node::Sqrt { deg, body }
            }
            "left" => {
                let beg = self.parse_delimiter();
                let body = self.parse_sequence(Stop {
                    right: true,
                    group: stop.group,
                    cell: stop.cell,
                    bracket: stop.bracket,
                    nary: false,
                });
                self.skip_spaces();
                let end = if self.is_command("right") {
                    self.pos += 1;
                    self.parse_delimiter()
                } else {
                    String::new()
                };
                Node::Delim { beg, end, body }
            }
            "right" => {
                let _ = self.parse_delimiter();
                Node::Seq(Vec::new())
            }
            "overline" => {
                let body = self.parse_argument();
                Node::Bar { top: true, body }
            }
            "underline" => {
                let body = self.parse_argument();
                Node::Bar { top: false, body }
            }
            "overset" | "stackrel" => {
                let lim = self.parse_argument();
                let base = self.parse_argument();
                Node::LimUpp { base, lim }
            }
            "underset" => {
                let lim = self.parse_argument();
                let base = self.parse_argument();
                Node::LimLow { base, lim }
            }
            "mathbf" | "boldsymbol" | "bm" => {
                let mut nodes = self.parse_argument();
                apply_style(&mut nodes, &|s| s.bold = true);
                Node::Seq(nodes)
            }
            "mathit" => {
                let mut nodes = self.parse_argument();
                apply_style(&mut nodes, &|s| {
                    s.upright = false;
                    if s.script.is_some() {
                        s.script = None;
                    }
                });
                Node::Seq(nodes)
            }
            "mathrm" | "mathup" => {
                let mut nodes = self.parse_argument();
                apply_style(&mut nodes, &|s| s.upright = true);
                Node::Seq(nodes)
            }
            "mathsf" => {
                let mut nodes = self.parse_argument();
                apply_style(&mut nodes, &|s| {
                    s.script = Some("sans-serif");
                    s.upright = true;
                });
                Node::Seq(nodes)
            }
            "mathtt" => {
                let mut nodes = self.parse_argument();
                apply_style(&mut nodes, &|s| {
                    s.script = Some("monospace");
                    s.upright = true;
                });
                Node::Seq(nodes)
            }
            "mathbb" | "Bbb" => {
                let mut nodes = self.parse_argument();
                apply_style(&mut nodes, &|s| {
                    s.script = Some("double-struck");
                    s.upright = true;
                });
                Node::Seq(nodes)
            }
            "mathcal" | "mathscr" => {
                let mut nodes = self.parse_argument();
                apply_style(&mut nodes, &|s| {
                    s.script = Some("script");
                    s.upright = true;
                });
                Node::Seq(nodes)
            }
            "mathfrak" | "frak" => {
                let mut nodes = self.parse_argument();
                apply_style(&mut nodes, &|s| {
                    s.script = Some("fraktur");
                    s.upright = true;
                });
                Node::Seq(nodes)
            }
            "text" | "mbox" | "textnormal" | "textup" => match self.parse_raw_group() {
                Some(raw) => normal_text(raw, false),
                None => Node::Seq(Vec::new()),
            },
            "textbf" => match self.parse_raw_group() {
                Some(raw) => normal_text(raw, true),
                None => Node::Seq(Vec::new()),
            },
            "textit" | "emph" => match self.parse_raw_group() {
                Some(raw) => normal_text(raw, false),
                None => Node::Seq(Vec::new()),
            },
            "operatorname" => {
                self.skip_spaces();
                if matches!(self.peek(), Some(Token::Char('*'))) {
                    self.pos += 1;
                }
                let display = self.parse_raw_group().unwrap_or_default();
                if display.is_empty() {
                    Node::Seq(Vec::new())
                } else {
                    self.parse_function(&display, false, stop)
                }
            }
            "begin" => {
                let env = self.parse_raw_group().unwrap_or_default();
                self.parse_environment(&env)
            }
            "end" => {
                let _ = self.parse_raw_group();
                Node::Seq(Vec::new())
            }
            "quad" | "qquad" | "enspace" | "thinspace" => {
                Node::Text {
                    text: if name == "qquad" {
                        "  ".into()
                    } else {
                        " ".into()
                    },
                    style: TextStyle::default(),
                }
            }
            "label" | "tag" | "nonumber" | "notag" | "phantom" | "vphantom"
            | "hphantom" | "color" => {
                if matches!(name, "label" | "tag" | "phantom" | "vphantom" | "hphantom" | "color") {
                    let _ = self.parse_raw_group();
                }
                Node::Seq(Vec::new())
            }
            "displaystyle" | "textstyle" | "scriptstyle" | "scriptscriptstyle" | "limits"
            | "nolimits" | "left." => Node::Seq(Vec::new()),
            "not" => {
                // `\not=` / `\not\in`-style negations where the combined form
                // is not a named symbol: attach the combining slash.
                let next = self.parse_single_atom();
                match next {
                    Some(Node::Text { text, style }) if !text.is_empty() => Node::Text {
                        text: format!("\u{0338}{text}"),
                        style,
                    },
                    Some(other) => other,
                    None => math_text("\u{0338}"),
                }
            }
            "pmod" => {
                let arg = self.parse_argument();
                Node::Delim {
                    beg: "(".into(),
                    end: ")".into(),
                    body: {
                        let mut body = vec![upright_text("mod")];
                        body.push(math_text(" "));
                        body.extend(arg);
                        body
                    },
                }
            }
            other => upright_text(other.to_string()),
        }
    }

    fn parse_nary(&mut self, chr: char, default_under_over: bool, stop: Stop) -> Node {
        let mut under_over = default_under_over;
        let mut sub = None;
        let mut sup = None;
        loop {
            self.skip_spaces();
            match self.peek() {
                Some(Token::Command(cmd)) if cmd == "limits" => {
                    self.pos += 1;
                    under_over = true;
                }
                Some(Token::Command(cmd)) if cmd == "nolimits" => {
                    self.pos += 1;
                    under_over = false;
                }
                Some(Token::Char('_')) => {
                    self.pos += 1;
                    sub = Some(self.parse_argument());
                }
                Some(Token::Char('^')) => {
                    self.pos += 1;
                    sup = Some(self.parse_argument());
                }
                _ => break,
            }
        }
        let body = self.parse_sequence(Stop {
            nary: true,
            ..stop
        });
        Node::Nary {
            chr,
            under_over,
            sub,
            sup,
            body,
        }
    }

    fn parse_function(&mut self, display: &str, under_limits: bool, stop: Stop) -> Node {
        let mut name_nodes = vec![upright_text(display)];
        let mut had_script = false;
        loop {
            self.skip_spaces();
            match self.peek() {
                Some(Token::Char('_')) => {
                    self.pos += 1;
                    let sub = self.parse_argument();
                    had_script = true;
                    name_nodes = if under_limits {
                        vec![Node::LimLow {
                            base: name_nodes,
                            lim: sub,
                        }]
                    } else {
                        vec![attach_script(Node::Seq(name_nodes), Some(sub), None)]
                    };
                }
                Some(Token::Char('^')) => {
                    self.pos += 1;
                    let sup = self.parse_argument();
                    had_script = true;
                    name_nodes = if under_limits {
                        vec![Node::LimUpp {
                            base: name_nodes,
                            lim: sup,
                        }]
                    } else {
                        vec![attach_script(Node::Seq(name_nodes), None, Some(sup))]
                    };
                }
                Some(Token::Command(cmd)) if cmd == "limits" || cmd == "nolimits" => {
                    self.pos += 1;
                }
                _ => break,
            }
        }
        self.skip_spaces();
        let arg_stop = Stop {
            nary: true,
            ..stop
        };
        let empty_arg = match self.peek() {
            None => true,
            Some(tok) => is_operand_boundary(tok) || self.at_stop(arg_stop, false),
        };
        let arg = if empty_arg {
            Vec::new()
        } else {
            self.parse_sequence(arg_stop)
        };
        if arg.is_empty() {
            if had_script {
                Node::Seq(name_nodes)
            } else {
                name_nodes.pop().unwrap_or_else(|| Node::Seq(Vec::new()))
            }
        } else {
            Node::Func {
                name: name_nodes,
                arg,
            }
        }
    }

    fn parse_environment(&mut self, env: &str) -> Node {
        let delimiters = match env {
            "pmatrix" => Some(("(".to_string(), ")".to_string())),
            "bmatrix" => Some(("[".to_string(), "]".to_string())),
            "Bmatrix" => Some(("{".to_string(), "}".to_string())),
            "vmatrix" => Some(("|".to_string(), "|".to_string())),
            "Vmatrix" => Some(("‖".to_string(), "‖".to_string())),
            "cases" | "dcases" => Some(("{".to_string(), String::new())),
            "rcases" => Some((String::new(), "}".to_string())),
            _ => None,
        };
        if matches!(env, "array" | "alignat" | "alignedat") {
            let _ = self.parse_raw_group();
        }

        let mut rows: Vec<Vec<Vec<Node>>> = Vec::new();
        let mut row: Vec<Vec<Node>> = Vec::new();
        loop {
            let cell = self.parse_sequence(Stop {
                cell: true,
                ..Default::default()
            });
            row.push(cell);
            self.skip_spaces();
            match self.peek().cloned() {
                Some(Token::Char('&')) => {
                    self.pos += 1;
                }
                Some(Token::CommandChar('\\')) => {
                    self.pos += 1;
                    rows.push(std::mem::take(&mut row));
                    self.skip_spaces();
                    if matches!(self.peek(), Some(Token::Char('['))) {
                        // optional vertical space after `\\`, e.g. `\\[4pt]`
                        self.pos += 1;
                        while let Some(tok) = self.peek() {
                            if matches!(tok, Token::Char(']')) {
                                self.pos += 1;
                                break;
                            }
                            self.pos += 1;
                        }
                    }
                }
                Some(Token::Command(name)) if name == "cr" => {
                    self.pos += 1;
                    rows.push(std::mem::take(&mut row));
                }
                Some(Token::Command(name)) if name == "end" => {
                    self.pos += 1;
                    let _ = self.parse_raw_group();
                    rows.push(std::mem::take(&mut row));
                    break;
                }
                Some(_) => {
                    // Unexpected token: consume it to guarantee progress.
                    self.pos += 1;
                }
                None => {
                    rows.push(std::mem::take(&mut row));
                    break;
                }
            }
        }
        // Drop trailing empty rows/cells produced by `\\` before `\end`.
        while rows
            .last()
            .is_some_and(|row| row.iter().all(|cell| nodes_is_empty(cell)))
        {
            rows.pop();
        }
        for row in &mut rows {
            while row.last().is_some_and(|cell| nodes_is_empty(cell)) && row.len() > 1 {
                row.pop();
            }
        }
        if rows.is_empty() {
            rows.push(vec![Vec::new()]);
        }
        Node::Matrix { rows, delimiters }
    }
}

fn delimiter_command(name: &str) -> String {
    match name {
        "{" | "lbrace" => "{".into(),
        "}" | "rbrace" => "}".into(),
        "langle" => "⟨".into(),
        "rangle" => "⟩".into(),
        "lvert" | "rvert" | "vert" => "|".into(),
        "lVert" | "rVert" | "Vert" => "‖".into(),
        "lfloor" => "⌊".into(),
        "rfloor" => "⌋".into(),
        "lceil" => "⌈".into(),
        "rceil" => "⌉".into(),
        "backslash" => "\\".into(),
        other => other.to_string(),
    }
}

fn nodes_is_empty(nodes: &[Node]) -> bool {
    nodes.iter().all(|node| match node {
        Node::Text { text, .. } => text.trim().is_empty(),
        Node::Seq(children) => nodes_is_empty(children),
        _ => false,
    })
}

fn attach_script(
    base: Node,
    sub: Option<Vec<Node>>,
    sup: Option<Vec<Node>>,
) -> Node {
    match base {
        Node::Script {
            base,
            sub: old_sub,
            sup: old_sup,
        } => Node::Script {
            base,
            sub: sub.or(old_sub),
            sup: sup.or(old_sup),
        },
        other => Node::Script {
            base: vec![other],
            sub,
            sup,
        },
    }
}

fn apply_style(nodes: &mut [Node], f: &impl Fn(&mut TextStyle)) {
    for node in nodes {
        match node {
            Node::Text { style, .. } => f(style),
            Node::Seq(children) => apply_style(children, f),
            Node::Frac { num, den, .. } => {
                apply_style(num, f);
                apply_style(den, f);
            }
            Node::Sqrt { deg, body } => {
                if let Some(deg) = deg {
                    apply_style(deg, f);
                }
                apply_style(body, f);
            }
            Node::Script { base, sub, sup } => {
                apply_style(base, f);
                if let Some(sub) = sub {
                    apply_style(sub, f);
                }
                if let Some(sup) = sup {
                    apply_style(sup, f);
                }
            }
            Node::Nary {
                sub, sup, body, ..
            } => {
                if let Some(sub) = sub {
                    apply_style(sub, f);
                }
                if let Some(sup) = sup {
                    apply_style(sup, f);
                }
                apply_style(body, f);
            }
            Node::Delim { body, .. } | Node::Accent { body, .. } | Node::Bar { body, .. } => {
                apply_style(body, f);
            }
            Node::Matrix { rows, .. } => {
                for row in rows {
                    for cell in row {
                        apply_style(cell, f);
                    }
                }
            }
            Node::Func { name, arg } => {
                apply_style(name, f);
                apply_style(arg, f);
            }
            Node::LimLow { base, lim } | Node::LimUpp { base, lim } => {
                apply_style(base, f);
                apply_style(lim, f);
            }
        }
    }
}

/// Strip one pair of outer math delimiters (`$...$`, `$$...$$`, `\(...\)`,
/// `\[...\]`) when the whole input is wrapped in them.
fn strip_math_delimiters(input: &str) -> &str {
    let trimmed = input.trim();
    for (open, close) in [
        ("$$", "$$"),
        (r"\[", r"\]"),
        (r"\(", r"\)"),
        ("$", "$"),
    ] {
        if trimmed.len() >= open.len() + close.len()
            && trimmed.starts_with(open)
            && trimmed.ends_with(close)
        {
            let inner = &trimmed[open.len()..trimmed.len() - close.len()];
            if open == "$" && inner.contains('$') {
                continue;
            }
            return inner;
        }
    }
    trimmed
}

/// Convert a LaTeX math expression into an OMML `<m:oMath>` XML fragment.
///
/// The conversion never fails; unsupported constructs fall back to literal
/// upright text so that a selection still yields valid markup.
pub fn latex_to_omml(input: &str) -> String {
    let source = strip_math_delimiters(input);
    let tokens = tokenize(source);
    let mut parser = Parser { tokens, pos: 0 };
    let nodes = parser.parse_sequence(Stop::default());
    let mut body = String::new();
    write_nodes(&nodes, &mut body);
    format!("<m:oMath xmlns:m=\"{OMML_NS}\">{body}</m:oMath>")
}

fn write_nodes(nodes: &[Node], out: &mut String) {
    let mut index = 0;
    while index < nodes.len() {
        if let Node::Text { text, style } = &nodes[index] {
            let mut merged = text.clone();
            let mut next = index + 1;
            while let Some(Node::Text { text: extra, style: other }) = nodes.get(next) {
                if other != style {
                    break;
                }
                merged.push_str(extra);
                next += 1;
            }
            write_run(&merged, style, out);
            index = next;
            continue;
        }
        write_node(&nodes[index], out);
        index += 1;
    }
}

fn write_run(text: &str, style: &TextStyle, out: &mut String) {
    if text.is_empty() {
        return;
    }
    out.push_str("<m:r>");
    let needs_props = style.normal
        || style.bold
        || style.upright
        || style.script.is_some();
    if needs_props {
        out.push_str("<m:rPr>");
        if style.normal {
            out.push_str("<m:nor/>");
        }
        if let Some(script) = style.script {
            let _ = write!(out, "<m:scr m:val=\"{script}\"/>");
        }
        let sty = if style.bold {
            Some("b")
        } else if style.upright || style.script.is_some() {
            Some("p")
        } else {
            None
        };
        if let Some(sty) = sty {
            let _ = write!(out, "<m:sty m:val=\"{sty}\"/>");
        }
        out.push_str("</m:rPr>");
    }
    let escaped = escape_text(text);
    let needs_preserve = text.contains(' ')
        || text.contains('\n')
        || text.contains('\t');
    if needs_preserve {
        let _ = write!(out, "<m:t xml:space=\"preserve\">{escaped}</m:t>");
    } else {
        let _ = write!(out, "<m:t>{escaped}</m:t>");
    }
    out.push_str("</m:r>");
}

fn write_node(node: &Node, out: &mut String) {
    match node {
        Node::Text { text, style } => write_run(text, style, out),
        Node::Seq(children) => write_nodes(children, out),
        Node::Frac { num, den, no_bar } => {
            out.push_str("<m:f>");
            if *no_bar {
                out.push_str("<m:fPr><m:type m:val=\"noBar\"/></m:fPr>");
            }
            out.push_str("<m:num>");
            write_nodes(num, out);
            out.push_str("</m:num><m:den>");
            write_nodes(den, out);
            out.push_str("</m:den></m:f>");
        }
        Node::Sqrt { deg, body } => {
            out.push_str("<m:rad>");
            match deg {
                Some(deg) => {
                    out.push_str("<m:radPr/>");
                    out.push_str("<m:deg>");
                    write_nodes(deg, out);
                    out.push_str("</m:deg>");
                }
                None => out.push_str("<m:radPr><m:degHide m:val=\"1\"/></m:radPr><m:deg/>"),
            }
            out.push_str("<m:e>");
            write_nodes(body, out);
            out.push_str("</m:e></m:rad>");
        }
        Node::Script { base, sub, sup } => match (sub, sup) {
            (Some(sub), Some(sup)) => {
                out.push_str("<m:sSubSup><m:e>");
                write_nodes(base, out);
                out.push_str("</m:e><m:sub>");
                write_nodes(sub, out);
                out.push_str("</m:sub><m:sup>");
                write_nodes(sup, out);
                out.push_str("</m:sup></m:sSubSup>");
            }
            (Some(sub), None) => {
                out.push_str("<m:sSub><m:e>");
                write_nodes(base, out);
                out.push_str("</m:e><m:sub>");
                write_nodes(sub, out);
                out.push_str("</m:sub></m:sSub>");
            }
            (None, Some(sup)) => {
                out.push_str("<m:sSup><m:e>");
                write_nodes(base, out);
                out.push_str("</m:e><m:sup>");
                write_nodes(sup, out);
                out.push_str("</m:sup></m:sSup>");
            }
            (None, None) => write_nodes(base, out),
        },
        Node::Nary {
            chr,
            under_over,
            sub,
            sup,
            body,
        } => {
            out.push_str("<m:nary><m:naryPr>");
            let _ = write!(out, "<m:chr m:val=\"{}\"/>", escape_attr(&chr.to_string()));
            let lim_loc = if *under_over { "undOvr" } else { "subSup" };
            let _ = write!(out, "<m:limLoc m:val=\"{lim_loc}\"/>");
            if sub.is_none() {
                out.push_str("<m:subHide m:val=\"1\"/>");
            }
            if sup.is_none() {
                out.push_str("<m:supHide m:val=\"1\"/>");
            }
            out.push_str("</m:naryPr><m:sub>");
            if let Some(sub) = sub {
                write_nodes(sub, out);
            }
            out.push_str("</m:sub><m:sup>");
            if let Some(sup) = sup {
                write_nodes(sup, out);
            }
            out.push_str("</m:sup><m:e>");
            write_nodes(body, out);
            out.push_str("</m:e></m:nary>");
        }
        Node::Delim { beg, end, body } => {
            write_delimited(beg, end, body, out);
        }
        Node::Matrix { rows, delimiters } => {
            let mut matrix = String::new();
            write_matrix(rows, &mut matrix);
            match delimiters {
                Some((beg, end)) => {
                    out.push_str("<m:d><m:dPr>");
                    let _ = write!(out, "<m:begChr m:val=\"{}\"/>", escape_attr(beg));
                    let _ = write!(out, "<m:endChr m:val=\"{}\"/>", escape_attr(end));
                    out.push_str("</m:dPr><m:e>");
                    out.push_str(&matrix);
                    out.push_str("</m:e></m:d>");
                }
                None => out.push_str(&matrix),
            }
        }
        Node::Accent { chr, body } => {
            out.push_str("<m:acc><m:accPr>");
            let _ = write!(out, "<m:chr m:val=\"{}\"/>", escape_attr(&chr.to_string()));
            out.push_str("</m:accPr><m:e>");
            write_nodes(body, out);
            out.push_str("</m:e></m:acc>");
        }
        Node::Bar { top, body } => {
            out.push_str("<m:bar><m:barPr><m:pos m:val=\"");
            out.push_str(if *top { "top" } else { "bot" });
            out.push_str("\"/></m:barPr><m:e>");
            write_nodes(body, out);
            out.push_str("</m:e></m:bar>");
        }
        Node::Func { name, arg } => {
            out.push_str("<m:func><m:fName>");
            write_nodes(name, out);
            out.push_str("</m:fName><m:e>");
            write_nodes(arg, out);
            out.push_str("</m:e></m:func>");
        }
        Node::LimLow { base, lim } => {
            out.push_str("<m:limLow><m:e>");
            write_nodes(base, out);
            out.push_str("</m:e><m:lim>");
            write_nodes(lim, out);
            out.push_str("</m:lim></m:limLow>");
        }
        Node::LimUpp { base, lim } => {
            out.push_str("<m:limUpp><m:e>");
            write_nodes(base, out);
            out.push_str("</m:e><m:lim>");
            write_nodes(lim, out);
            out.push_str("</m:lim></m:limUpp>");
        }
    }
}

fn write_delimited(beg: &str, end: &str, body: &[Node], out: &mut String) {
    out.push_str("<m:d><m:dPr>");
    let _ = write!(out, "<m:begChr m:val=\"{}\"/>", escape_attr(beg));
    let _ = write!(out, "<m:endChr m:val=\"{}\"/>", escape_attr(end));
    out.push_str("</m:dPr><m:e>");
    write_nodes(body, out);
    out.push_str("</m:e></m:d>");
}

fn write_matrix(rows: &[Vec<Vec<Node>>], out: &mut String) {
    let columns = rows
        .iter()
        .map(|row| row.len())
        .max()
        .unwrap_or(1)
        .max(1);
    out.push_str("<m:m><m:mPr><m:mcs><m:mc><m:mcPr>");
    let _ = write!(
        out,
        "<m:count m:val=\"{columns}\"/><m:mcJc m:val=\"center\"/>"
    );
    out.push_str("</m:mcPr></m:mc></m:mcs></m:mPr>");
    for row in rows {
        out.push_str("<m:mr>");
        for column in 0..columns {
            out.push_str("<m:e>");
            if let Some(cell) = row.get(column) {
                write_nodes(cell, out);
            }
            out.push_str("</m:e>");
        }
        out.push_str("</m:mr>");
    }
    out.push_str("</m:m>");
}

fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn escape_attr(text: &str) -> String {
    escape_text(text).replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn omml(input: &str) -> String {
        latex_to_omml(input)
    }

    fn assert_xml_tags_balanced(xml: &str) {
        let mut stack: Vec<String> = Vec::new();
        let mut rest = xml;
        while let Some(start) = rest.find('<') {
            let after = &rest[start + 1..];
            let Some(end) = after.find('>') else {
                panic!("unterminated tag in {xml}");
            };
            let tag = &after[..end];
            rest = &after[end + 1..];
            if tag.starts_with('?') || tag.starts_with('!') {
                continue;
            }
            if let Some(name) = tag.strip_prefix('/') {
                let expected = stack.pop().expect("unexpected closing tag");
                assert_eq!(expected, name.trim(), "mismatched tag in {xml}");
            } else if !tag.ends_with('/') {
                let name = tag
                    .split_whitespace()
                    .next()
                    .expect("tag has a name")
                    .to_string();
                stack.push(name);
            }
        }
        assert!(stack.is_empty(), "unclosed tags {stack:?} in {xml}");
    }

    #[test]
    fn simple_variables_and_operators_emit_runs() {
        let xml = omml("x + 1 = 2");
        assert!(xml.starts_with("<m:oMath xmlns:m=\"http://schemas.openxmlformats.org/officeDocument/2006/math\">"));
        assert!(xml.ends_with("</m:oMath>"));
        assert!(xml.contains("<m:r><m:t>x+1=2</m:t></m:r>"), "{xml}");
        assert_xml_tags_balanced(&xml);
    }

    #[test]
    fn strips_math_delimiters() {
        for input in [
            "$x$",
            "$$x$$",
            r"\(x\)",
            r"\[x\]",
            "  $x$  ",
        ] {
            assert_eq!(omml(input), omml("x"), "input={input}");
        }
        // A dollar inside an outer single-dollar pair is not stripped.
        assert!(omml("$a$ and $b$").contains("a"));
    }

    #[test]
    fn fraction_sqrt_and_binomial() {
        let frac = omml(r"\frac{a}{b}");
        assert!(frac.contains("<m:f><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f>"), "{frac}");
        assert_xml_tags_balanced(&frac);

        let sqrt = omml(r"\sqrt{x+1}");
        assert!(sqrt.contains("<m:rad><m:radPr><m:degHide m:val=\"1\"/></m:radPr><m:deg/><m:e>"), "{sqrt}");
        assert_xml_tags_balanced(&sqrt);

        let nth = omml(r"\sqrt[3]{x}");
        assert!(nth.contains("<m:rad><m:radPr/><m:deg><m:r><m:t>3</m:t></m:r></m:deg>"), "{nth}");

        let binom = omml(r"\binom{n}{k}");
        assert!(binom.contains("<m:d><m:dPr><m:begChr m:val=\"(\"/><m:endChr m:val=\")\"/></m:dPr><m:e><m:f><m:fPr><m:type m:val=\"noBar\"/></m:fPr><m:num>"), "{binom}");
        assert_xml_tags_balanced(&binom);
    }

    #[test]
    fn scripts_build_sub_sup_and_subs_sup() {
        let sup = omml("x^2");
        assert!(sup.contains("<m:sSup><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup>"), "{sup}");
        let sub = omml("x_{i}");
        assert!(sub.contains("<m:sSub><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sub><m:r><m:t>i</m:t></m:r></m:sub></m:sSub>"), "{sub}");
        let both = omml("x_i^2");
        assert!(both.contains("<m:sSubSup><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sub><m:r><m:t>i</m:t></m:r></m:sub><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSubSup>"), "{both}");
        let prime = omml("f'(x)");
        assert!(prime.contains("<m:sup><m:r><m:t>′</m:t></m:r></m:sup>"), "{prime}");
        assert_xml_tags_balanced(&both);
    }

    #[test]
    fn nary_operator_takes_following_term_as_operand() {
        let sum = omml(r"\sum_{i=1}^{n} a_i + b");
        assert!(sum.contains("<m:chr m:val=\"∑\"/>"), "{sum}");
        assert!(sum.contains("<m:limLoc m:val=\"undOvr\"/>"), "{sum}");
        // body contains a_i but stops before `+ b`
        let marker = "</m:sup><m:e>";
        let body_start = sum.find(marker).expect("nary body start") + marker.len();
        let body_end = sum[body_start..].find("</m:e>").expect("nary body end") + body_start;
        let body = &sum[body_start..body_end];
        assert!(body.contains("<m:t>a</m:t>"), "{body}");
        assert!(!body.contains("<m:t>b</m:t>"), "{body}");
        assert!(sum.contains("<m:r><m:t>+b</m:t></m:r>"), "{sum}");

        let integral = omml(r"\int_0^1 x^2 dx");
        assert!(integral.contains("<m:chr m:val=\"∫\"/>"), "{integral}");
        assert!(integral.contains("<m:limLoc m:val=\"subSup\"/>"), "{integral}");
        assert_xml_tags_balanced(&integral);

        let bare = omml(r"\sum x");
        assert!(bare.contains("<m:subHide m:val=\"1\"/>"), "{bare}");
        assert!(bare.contains("<m:supHide m:val=\"1\"/>"), "{bare}");
    }

    #[test]
    fn delimiters_accents_bars_and_functions() {
        let delimited = omml(r"\left( \frac{a}{b} \right)");
        assert!(delimited.contains("<m:d><m:dPr><m:begChr m:val=\"(\"/><m:endChr m:val=\")\"/></m:dPr><m:e><m:f>"), "{delimited}");
        let brace = omml(r"\left\{ x \right.");
        assert!(brace.contains("<m:begChr m:val=\"{\"/>"), "{brace}");
        assert!(brace.contains("<m:endChr m:val=\"\"/>"), "{brace}");

        let accent = omml(r"\hat{x}");
        assert!(accent.contains("<m:acc><m:accPr><m:chr m:val=\"\u{0302}\"/></m:accPr><m:e>"), "{accent}");
        let bar = omml(r"\overline{AB}");
        assert!(bar.contains("<m:bar><m:barPr><m:pos m:val=\"top\"/></m:barPr>"), "{bar}");
        let underline = omml(r"\underline{AB}");
        assert!(underline.contains("<m:pos m:val=\"bot\"/>"), "{underline}");

        let sin = omml(r"\sin x + 1");
        assert!(sin.contains("<m:func><m:fName><m:r><m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t>sin</m:t></m:r></m:fName><m:e><m:r><m:t>x</m:t></m:r></m:e></m:func>"), "{sin}");
        assert!(sin.contains("<m:t>+1</m:t>"), "{sin}");

        let lim = omml(r"\lim_{x \to 0} f(x)");
        assert!(lim.contains("<m:func><m:fName><m:limLow><m:e><m:r><m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t>lim</m:t></m:r></m:e><m:lim>"), "{lim}");
        assert!(lim.contains("→"), "{lim}");
        assert_xml_tags_balanced(&lim);
    }

    #[test]
    fn matrices_and_cases_build_omml_tables() {
        let matrix = omml(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}");
        assert!(matrix.contains("<m:begChr m:val=\"(\"/>"), "{matrix}");
        assert!(matrix.contains("<m:count m:val=\"2\"/>"), "{matrix}");
        assert_eq!(matrix.matches("<m:mr>").count(), 2, "{matrix}");
        assert_eq!(matrix.matches("<m:e>").count(), 5, "{matrix}"); // 4 cells + wrapper m:d

        let cases = omml(r"\begin{cases} x & x>0 \\ -x & x\le 0 \end{cases}");
        assert!(cases.contains("<m:begChr m:val=\"{\"/>"), "{cases}");
        assert!(cases.contains("<m:endChr m:val=\"\"/>"), "{cases}");
        assert_eq!(cases.matches("<m:mr>").count(), 2, "{cases}");

        let bmatrix = omml(r"\begin{bmatrix} 1 & 0 \\ 0 & 1 \end{bmatrix}");
        assert!(bmatrix.contains("<m:begChr m:val=\"[\"/>"), "{bmatrix}");
        assert_xml_tags_balanced(&bmatrix);
    }

    #[test]
    fn fonts_text_and_symbols() {
        let bb = omml(r"\mathbb{R}");
        assert!(bb.contains("<m:rPr><m:scr m:val=\"double-struck\"/><m:sty m:val=\"p\"/></m:rPr>"), "{bb}");
        let cal = omml(r"\mathcal{F}");
        assert!(cal.contains("<m:scr m:val=\"script\"/>"), "{cal}");
        let bold = omml(r"\mathbf{v}");
        assert!(bold.contains("<m:rPr><m:sty m:val=\"b\"/></m:rPr>"), "{bold}");
        let upright = omml(r"\mathrm{d}x");
        assert!(upright.contains("<m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t>d</m:t>"), "{upright}");

        let text = omml(r"\text{hello world}");
        assert!(text.contains("<m:r><m:rPr><m:nor/></m:rPr><m:t xml:space=\"preserve\">hello world</m:t></m:r>"), "{text}");

        let symbols = omml(r"\alpha \times \beta \leq \infty \rightarrow");
        for needle in ["α", "×", "β", "≤", "∞", "→"] {
            assert!(symbols.contains(needle), "missing {needle}: {symbols}");
        }
        assert_xml_tags_balanced(&symbols);
    }

    #[test]
    fn xml_special_characters_are_escaped() {
        let xml = omml(r"a < b \text{ x & y > z }");
        assert!(xml.contains("&lt;"), "{xml}");
        assert!(xml.contains("&amp;"), "{xml}");
        assert!(xml.contains("&gt;"), "{xml}");
        assert!(!xml.contains("<m:t>a <"), "{xml}");
        assert_xml_tags_balanced(&xml);
    }

    #[test]
    fn malformed_input_still_produces_balanced_markup() {
        for input in [
            r"\frac{a}{",
            r"x^",
            r"\left( x",
            r"\begin{matrix} a & b \\",
            r"\unknowncommand{x}",
            "",
        ] {
            let xml = omml(input);
            assert!(xml.starts_with("<m:oMath"), "input={input}");
            assert_xml_tags_balanced(&xml);
        }
    }
}
