use std::collections::BTreeMap;

use vulkan_registry::DocAttribute;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Link {
    Type,
    EnumValue,
    Command,
    Define,
    Extension,
    ReferencePage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unsupported {
    Attribute(String),
    Macro(String),
    UnknownMacro(String),
    MacroUse(String),
    EscapedSpan,
    Passthrough,
    Unterminated(&'static str),
    Block(String),
    Include,
    AnchorWithoutPage(String),
    Markup(&'static str),
}

pub(crate) type Converted = Result<String, Unsupported>;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Argument {
    Nothing,
    OptionalWord,
    Word,
    WordWithStars,
    WordWithHyphens,
    MemberPath,
    MemberPathWithStars,
    Code,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Rendering {
    Name,
    Code,
    Link(Link),
}

const SPEC_MACROS: &[(&str, Argument, Rendering)] = &[
    ("can", Argument::OptionalWord, Rendering::Name),
    ("cannot", Argument::OptionalWord, Rendering::Name),
    ("may", Argument::OptionalWord, Rendering::Name),
    ("must", Argument::OptionalWord, Rendering::Name),
    ("optional", Argument::OptionalWord, Rendering::Name),
    ("optionally", Argument::OptionalWord, Rendering::Name),
    ("required", Argument::OptionalWord, Rendering::Name),
    ("should", Argument::OptionalWord, Rendering::Name),
    (
        "reflink",
        Argument::WordWithHyphens,
        Rendering::Link(Link::ReferencePage),
    ),
    ("apiext", Argument::Word, Rendering::Link(Link::Extension)),
    ("flink", Argument::Word, Rendering::Link(Link::Command)),
    ("fname", Argument::Word, Rendering::Code),
    ("ftext", Argument::WordWithStars, Rendering::Code),
    ("sname", Argument::Word, Rendering::Code),
    ("slink", Argument::Word, Rendering::Link(Link::Type)),
    ("stext", Argument::WordWithStars, Rendering::Code),
    ("ename", Argument::Word, Rendering::Link(Link::EnumValue)),
    ("elink", Argument::Word, Rendering::Link(Link::Type)),
    ("etext", Argument::WordWithStars, Rendering::Code),
    ("pname", Argument::MemberPath, Rendering::Code),
    ("ptext", Argument::MemberPathWithStars, Rendering::Code),
    ("dname", Argument::Word, Rendering::Code),
    ("dlink", Argument::Word, Rendering::Link(Link::Define)),
    ("tname", Argument::Word, Rendering::Code),
    ("tlink", Argument::Word, Rendering::Link(Link::Type)),
    ("basetype", Argument::Word, Rendering::Link(Link::Type)),
    ("code", Argument::Code, Rendering::Code),
    ("attr", Argument::Word, Rendering::Code),
    ("tag", Argument::Word, Rendering::Code),
    ("undefined", Argument::Nothing, Rendering::Name),
];

const UNSUPPORTED_MACROS: &[&str] = &["footnote", "image", "xref", "stem", "anchor", "pass"];

pub(crate) struct Converter<'a> {
    pub(crate) attributes: &'a BTreeMap<String, DocAttribute>,
    pub(crate) titles: &'a BTreeMap<String, String>,
    pub(crate) section: &'a dyn Fn(&str) -> Option<String>,
    pub(crate) resolve: &'a dyn Fn(Link, &str) -> Option<String>,
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_any_word(c: char) -> bool {
    regex_syntax::is_word_character(c)
}

fn word_len(text: &str, extra: &[char]) -> usize {
    text.find(|c: char| !(is_word(c) || extra.contains(&c)))
        .unwrap_or(text.len())
}

fn member_path_len(text: &str, extra: &[char]) -> usize {
    let mut len = word_len(text, extra);
    if len == 0 {
        return 0;
    }
    loop {
        let rest = &text[len..];
        let separator = if rest.starts_with("->") {
            2
        } else if rest.starts_with('.') {
            1
        } else {
            return len;
        };
        let next = word_len(&rest[separator..], extra);
        if next == 0 {
            return len;
        }
        len += separator + next;
    }
}

fn hyphenated_word_len(text: &str) -> usize {
    let mut len = 0;
    while let Some(c) = text[len..].chars().next() {
        let rest = &text[len..];
        let arrow = rest.starts_with("->");
        let dash = rest.starts_with("--")
            && text[..len].ends_with(is_any_word)
            && rest[2..].starts_with(is_any_word);
        if !(is_word(c) || c == '-') || arrow || dash {
            break;
        }
        len += 1;
    }
    len
}

impl Argument {
    fn len(self, text: &str) -> Option<usize> {
        let len = match self {
            Argument::Nothing => return Some(0),
            Argument::OptionalWord => return Some(word_len(text, &[])),
            Argument::Word => word_len(text, &[]),
            Argument::WordWithStars => word_len(text, &['*']),
            Argument::WordWithHyphens => hyphenated_word_len(text),
            Argument::MemberPath => member_path_len(text, &[]),
            Argument::MemberPathWithStars => member_path_len(text, &['*']),
            Argument::Code => code_len(text),
        };
        (len > 0).then_some(len)
    }
}

fn spec_macro_argument_len(
    order: usize,
    argument: &str,
    in_a_word: bool,
) -> Result<Option<usize>, Unsupported> {
    let (name, taken, _) = SPEC_MACROS[order];
    let Some(mut len) = taken.len(argument) else {
        return Ok(None);
    };
    if let Some(after) = argument[len..].strip_prefix(':') {
        for (earlier, (earlier_name, _, _)) in SPEC_MACROS[..order].iter().enumerate() {
            let Some(before) = argument[..len].strip_suffix(earlier_name) else {
                continue;
            };
            if spec_macro_argument_len(earlier, after, before.ends_with(is_word))?.is_some() {
                let Some(cut_short) = taken.len(before) else {
                    return Ok(None);
                };
                len = cut_short;
                break;
            }
        }
    }
    let leaves_a_word_out = taken == Argument::OptionalWord && len > 0;
    match (in_a_word, len) {
        (true, 0) => Ok(None),
        (false, _) if !leaves_a_word_out => Ok(Some(len)),
        _ => Err(Unsupported::MacroUse(format!(
            "{name}:{}",
            &argument[..len]
        ))),
    }
}

fn code_len(text: &str) -> usize {
    let mut len = word_len(text, &[]);
    if len == 0 {
        return 0;
    }
    loop {
        let rest = &text[len..];
        let joined = rest.starts_with('.') || rest.starts_with('*');
        let next = if joined { word_len(&rest[1..], &[]) } else { 0 };
        if next == 0 {
            break;
        }
        len += 1 + next;
    }
    len + text[len..].chars().take_while(|c| *c == '*').count()
}

pub(super) fn code_span(code: &str) -> String {
    if code.contains('`') {
        format!("`` {code} ``")
    } else {
        format!("`{code}`")
    }
}

fn closing_bracket(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (index, c) in text.char_indices() {
        match c {
            '[' => depth += 1,
            ']' if depth == 0 => return Some(index),
            ']' => depth -= 1,
            _ => {}
        }
    }
    None
}

const MATH: &str = "latexmath:[";
const PASSTHROUGH: (char, char) = ('\u{E010}', '\u{E011}');
const EMPHASIS_MARKS: (char, char) = ('\u{E012}', '\u{E013}');
const STRONG_MARKS: (char, char) = ('\u{E014}', '\u{E015}');

const BACKSLASH: &str = "a backslash outside a formula";
const HIGHLIGHT: &str = "highlighted text, `#...#` without a role";
const DOUBLE_BACKTICKS: &str = "double backticks";
const ROLE: &str = "a role on a passthrough or on a quote other than `#...#`";
const OVERLAP: &str = "quotes that overlap, or a quote that ends in another construct";
const SPACE_IN_QUOTE: &str = "`**...**` or `__...__` that starts or ends with a space";
const RESERVED: &str = "a character that the converter keeps for itself";
const REPLACED_IN_CODE: &str = "text that Asciidoctor replaces, in a code span";
const REPLACED_IN_A_URL: &str = "text that Asciidoctor replaces, in a URL";
const FORMULA_END: &str = "a formula that Asciidoctor ends at another `]`";
const PASSTHROUGH_IN_A_VALUE: &str =
    "a formula, or a passthrough in a value with quotes, in an attribute value";
const QUOTE_IN_CODE: &str = "a quote other than a subscript or a superscript in a code span";
const ARROW_IN_REFERENCE: &str =
    "a cross-reference whose first `>` an arrow takes, before a later `>>`";
const QUOTE_IN_TARGET: &str =
    "a quote or a passthrough in a URL, a cross-reference target or an anchor";

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Quote {
    Strong,
    Double,
    Single,
    Monospace,
    Emphasis,
    Mark,
    Superscript,
    Subscript,
}

const QUOTES: [Quote; 8] = [
    Quote::Strong,
    Quote::Double,
    Quote::Single,
    Quote::Monospace,
    Quote::Emphasis,
    Quote::Mark,
    Quote::Superscript,
    Quote::Subscript,
];

impl Quote {
    fn open(self) -> char {
        char::from_u32(0xE000 + 2 * self as u32).expect("a private-use character")
    }

    fn close(self) -> char {
        char::from_u32(0xE001 + 2 * self as u32).expect("a private-use character")
    }

    fn opened_by(c: char) -> Option<Self> {
        QUOTES.into_iter().find(|quote| quote.open() == c)
    }
}

fn is_reserved(c: char) -> bool {
    ('\u{E000}'..='\u{E015}').contains(&c)
}

fn without_reserved(text: &str) -> Result<&str, Unsupported> {
    match text.chars().any(is_reserved) {
        true => Err(Unsupported::Markup(QUOTE_IN_TARGET)),
        false => Ok(text),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Unit {
    Char(char),
    Open(Quote),
    Close(Quote),
    Hidden(String),
}

impl Unit {
    fn is_space(&self) -> bool {
        matches!(self, Unit::Char(c) if is_space(*c))
    }

    fn is_word(&self) -> bool {
        matches!(self, Unit::Char(c) if is_any_word(*c))
    }

    fn ends_an_entity(&self) -> bool {
        matches!(
            self,
            Unit::Char('<' | '>' | '&')
                | Unit::Open(Quote::Double | Quote::Single)
                | Unit::Close(Quote::Double | Quote::Single)
        )
    }

    fn is_one_of(&self, characters: &str) -> bool {
        matches!(self, Unit::Char(c) if characters.contains(*c))
    }
}

struct QuotePattern {
    quote: Quote,
    open: &'static str,
    close: &'static str,
    constrained: bool,
    not_before: &'static str,
    not_after: &'static str,
    spaces: bool,
}

const fn unconstrained(quote: Quote, mark: &'static str, spaces: bool) -> QuotePattern {
    QuotePattern {
        quote,
        open: mark,
        close: mark,
        constrained: false,
        not_before: "",
        not_after: "",
        spaces,
    }
}

const fn constrained(
    quote: Quote,
    open: &'static str,
    close: &'static str,
    not_before: &'static str,
    not_after: &'static str,
) -> QuotePattern {
    QuotePattern {
        quote,
        open,
        close,
        constrained: true,
        not_before,
        not_after,
        spaces: true,
    }
}

const QUOTE_SUBS: [QuotePattern; 12] = [
    unconstrained(Quote::Strong, "**", true),
    constrained(Quote::Strong, "*", "*", ";:}", ""),
    constrained(Quote::Double, "\"`", "`\"", ";:}", ""),
    constrained(Quote::Single, "'`", "`'", ";:`}", ""),
    unconstrained(Quote::Monospace, "``", true),
    constrained(Quote::Monospace, "`", "`", ";:\"'`}", "\"'`"),
    unconstrained(Quote::Emphasis, "__", true),
    constrained(Quote::Emphasis, "_", "_", ";:}", ""),
    unconstrained(Quote::Mark, "##", true),
    constrained(Quote::Mark, "#", "#", "&;:}", ""),
    unconstrained(Quote::Superscript, "^", false),
    unconstrained(Quote::Subscript, "~", false),
];

struct Quoted {
    from: usize,
    content: (usize, usize),
    end: usize,
    escaped: bool,
    role: bool,
}

fn has_at(units: &[Unit], at: usize, mark: &str) -> bool {
    mark.chars()
        .enumerate()
        .all(|(offset, c)| units.get(at + offset) == Some(&Unit::Char(c)))
}

impl QuotePattern {
    fn content_end(&self, units: &[Unit], from: usize) -> Option<usize> {
        if self.constrained && units.get(from)?.is_space() {
            return None;
        }
        for end in from + 1..=units.len() {
            let last = &units[end - 1];
            if last.is_space() {
                if !self.spaces {
                    return None;
                }
                if self.constrained {
                    continue;
                }
            }
            let after = units.get(end + self.close.chars().count());
            let closes = has_at(units, end, self.close)
                && !(self.constrained
                    && after
                        .is_some_and(|after| after.is_word() || after.is_one_of(self.not_after)));
            if closes {
                return Some(end);
            }
        }
        None
    }

    fn after_the_prefix(&self, units: &[Unit], from: usize, escaped: bool) -> Option<Quoted> {
        let role_end = (units.get(from) == Some(&Unit::Char('[')))
            .then(|| {
                let name = units[from + 1..]
                    .iter()
                    .position(|unit| *unit == Unit::Char(']'))?;
                (name > 0).then_some(from + 1 + name + 1)
            })
            .flatten();
        let openings = role_end
            .map(|open| (open, true))
            .into_iter()
            .chain([(from, false)]);
        for (open, role) in openings {
            let content = open + self.open.chars().count();
            if !has_at(units, open, self.open) {
                continue;
            }
            if let Some(end) = self.content_end(units, content) {
                return Some(Quoted {
                    from,
                    content: (content, end),
                    end: end + self.close.chars().count(),
                    escaped,
                    role,
                });
            }
        }
        None
    }

    fn at(&self, units: &[Unit], start: usize) -> Option<Quoted> {
        if !self.constrained {
            let escaped = units.get(start) == Some(&Unit::Char('\\'));
            return self.after_the_prefix(units, start + usize::from(escaped), escaped);
        }
        if start == 0
            && let Some(quoted) = self.after_the_prefix(units, start, false)
        {
            return Some(quoted);
        }
        let prefix = units.get(start)?;
        let may_come_before =
            !(prefix.is_word() || prefix.ends_an_entity() || prefix.is_one_of(self.not_before));
        let escaped = *prefix == Unit::Char('\\');
        may_come_before
            .then(|| self.after_the_prefix(units, start + 1, escaped))
            .flatten()
    }

    fn apply(&self, units: &mut Vec<Unit>) -> Result<(), Unsupported> {
        let mut start = 0;
        while let Some(quoted) = (start..units.len()).find_map(|at| self.at(units, at)) {
            let (content, content_end) = quoted.content;
            let edges = [&units[content], &units[content_end - 1]];
            let unreadable = match (self.quote, self.constrained, quoted.role) {
                _ if quoted.escaped => Some(Unsupported::EscapedSpan),
                (Quote::Mark, _, false) => Some(Unsupported::Markup(HIGHLIGHT)),
                (Quote::Mark, _, true) => None,
                (_, _, true) => Some(Unsupported::Markup(ROLE)),
                (Quote::Monospace, false, _) => Some(Unsupported::Markup(DOUBLE_BACKTICKS)),
                (Quote::Strong | Quote::Emphasis, false, _)
                    if edges.iter().any(|edge| edge.is_space()) =>
                {
                    Some(Unsupported::Markup(SPACE_IN_QUOTE))
                }
                _ => None,
            };
            if let Some(unreadable) = unreadable {
                return Err(unreadable);
            }
            let mut replaced = vec![Unit::Open(self.quote)];
            replaced.extend_from_slice(&units[content..content_end]);
            replaced.push(Unit::Close(self.quote));
            start = quoted.from + replaced.len();
            units.splice(quoted.from..quoted.end, replaced);
        }
        Ok(())
    }
}

fn units(text: &str) -> Result<Vec<Unit>, Unsupported> {
    if text.chars().any(is_reserved) {
        return Err(Unsupported::Markup(RESERVED));
    }
    let unconstrained_passthrough = |mark: &str| {
        text.find(mark)
            .is_some_and(|at| text[at + mark.len()..].contains(mark))
    };
    if unconstrained_passthrough("++") || unconstrained_passthrough("$$") {
        return Err(Unsupported::Passthrough);
    }
    let mut units = Vec::with_capacity(text.len());
    let mut index = 0;
    let mut passed_until = None;
    while index < text.len() {
        let rest = &text[index..];
        if let Some(body) = rest.strip_prefix(MATH) {
            let close = closing_bracket(body).ok_or(Unsupported::Unterminated("latexmath"))?;
            let first_close = body
                .match_indices(']')
                .find(|(at, _)| *at > 0 && !body[..*at].ends_with('\\'))
                .map(|(at, _)| at);
            if first_close != Some(close) {
                return Err(Unsupported::Markup(FORMULA_END));
            }
            let len = MATH.len() + close + 1;
            units.push(Unit::Hidden(rest[..len].to_string()));
            index += len;
            continue;
        }
        let c = rest.chars().next().expect("a character before the end");
        let before = text[..index].chars().next_back();
        let may_open = passed_until != Some(index) && opens_after(before);
        if may_open
            && c == '['
            && let Some(close) = rest[1..].find(']')
            && close > 0
            && passthrough(&rest[close + 2..]).is_some()
        {
            return Err(Unsupported::Markup(ROLE));
        } else if may_open
            && c == '+'
            && let Some(len) = passthrough(rest)
        {
            let content = &rest[1..len - 1];
            units.push(Unit::Hidden(format!(
                "{}{content}{}",
                PASSTHROUGH.0, PASSTHROUGH.1
            )));
            index += len;
            passed_until = Some(index);
            continue;
        }
        units.push(Unit::Char(c));
        index += c.len_utf8();
    }
    Ok(units)
}

fn quoted(text: &str) -> Converted {
    let mut units = units(text)?;
    for pattern in &QUOTE_SUBS {
        pattern.apply(&mut units)?;
    }
    let mut open = Vec::new();
    let mut out = String::with_capacity(text.len());
    for unit in &units {
        match unit {
            Unit::Char(c) => out.push(*c),
            Unit::Hidden(text) => out.push_str(text),
            Unit::Open(quote) => {
                open.push(*quote);
                out.push(quote.open());
            }
            Unit::Close(quote) => {
                if open.pop() != Some(*quote) {
                    return Err(Unsupported::Markup(OVERLAP));
                }
                out.push(quote.close());
            }
        }
    }
    Ok(out)
}

fn closing(rest: &str) -> Result<usize, Unsupported> {
    let mut depth = 0usize;
    for (index, c) in rest.char_indices() {
        if QUOTES.iter().any(|quote| quote.open() == c) {
            depth += 1;
        } else if QUOTES.iter().any(|quote| quote.close() == c) {
            depth -= 1;
            if depth == 0 {
                return Ok(index);
            }
        }
    }
    Err(Unsupported::Markup(OVERLAP))
}

const SYMBOLS: [(&str, &str); 9] = [
    ("(C)", "©"),
    ("(R)", "®"),
    ("(TM)", "™"),
    ("...", "…"),
    ("`'", "’"),
    ("->", "→"),
    ("=>", "⇒"),
    ("<-", "←"),
    ("<=", "⇐"),
];

fn symbol(rest: &str) -> Option<(usize, &'static str)> {
    let (source, symbol) = SYMBOLS
        .iter()
        .find(|(source, _)| rest.starts_with(source))?;
    let taken_by_a_right_arrow = source.starts_with('<') && rest[source.len()..].starts_with('>');
    (!taken_by_a_right_arrow).then_some((source.len(), *symbol))
}

fn replaced(text: &str) -> bool {
    text.char_indices().any(|(at, _)| {
        let rest = &text[at..];
        let before = text[..at].chars().next_back();
        let after = rest.get(2..).and_then(|after| after.chars().next());
        let dash = rest.starts_with("--")
            && (before.is_some_and(is_any_word) && after.is_some_and(is_any_word)
                || matches!(before, Some(' ' | '\n')) && matches!(after, Some(' ' | '\n')));
        dash || symbol(rest).is_some()
    })
}

fn has_a_formula(text: &str) -> bool {
    ["stem:", "latexmath:", "asciimath:"].iter().any(|name| {
        text.match_indices(name).any(|(at, _)| {
            let after = &text[at + name.len()..];
            let substitutions = after
                .find(|c: char| !(c.is_ascii_lowercase() || c == ',' || c == '-'))
                .unwrap_or(after.len());
            after[substitutions..].starts_with('[')
        })
    })
}

fn passes(text: &str) -> bool {
    match units(text) {
        Ok(units) => units.iter().any(|unit| matches!(unit, Unit::Hidden(_))),
        Err(_) => true,
    }
}

fn delimited(markdown: &str) -> String {
    let chars = markdown.chars().collect::<Vec<_>>();
    let mut pairs = Vec::new();
    let mut open = Vec::new();
    for (at, c) in chars.iter().copied().enumerate() {
        if c == EMPHASIS_MARKS.0 || c == STRONG_MARKS.0 {
            open.push(at);
        } else if c == EMPHASIS_MARKS.1 || c == STRONG_MARKS.1 {
            let start = open.pop().expect("the opening mark of a closing mark");
            pairs.push((start, at));
        }
    }
    pairs.sort_unstable();
    let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
    let punctuation =
        |c: Option<char>| c.is_some_and(|c| !c.is_alphanumeric() && !c.is_whitespace());
    let alphanumeric = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let mut written = BTreeMap::<usize, &str>::new();
    for (start, end) in pairs {
        let strong = chars[start] == STRONG_MARKS.0;
        let next_to = |at: Option<usize>| {
            let c = at.and_then(|at| chars.get(at).copied())?;
            let is_mark = [EMPHASIS_MARKS, STRONG_MARKS]
                .iter()
                .any(|marks| c == marks.0 || c == marks.1);
            match (is_mark, at.and_then(|at| written.get(&at))) {
                (false, _) => Some(c),
                (true, Some(text)) => text.chars().next(),
                (true, None) => Some(PASSTHROUGH.0),
            }
        };
        let (before, first) = (next_to(start.checked_sub(1)), next_to(Some(start + 1)));
        let (last, after) = (next_to(Some(end - 1)), next_to(Some(end + 1)));
        let opens = !punctuation(first) || space(before) || punctuation(before);
        let ends = !punctuation(last) || space(after) || punctuation(after);
        let mark = match strong || alphanumeric(before) || alphanumeric(after) {
            true => '*',
            false => '_',
        };
        let delimits = opens && ends && ![before, first, last, after].contains(&Some(mark));
        let text = match (delimits, strong, mark == '*') {
            (true, true, _) => ("**", "**"),
            (true, false, true) => ("*", "*"),
            (true, false, false) => ("_", "_"),
            (false, true, _) => ("<strong>", "</strong>"),
            (false, false, _) => ("<em>", "</em>"),
        };
        written.insert(start, text.0);
        written.insert(end, text.1);
    }
    let mut out = String::with_capacity(markdown.len());
    for (at, c) in chars.into_iter().enumerate() {
        match written.get(&at) {
            Some(text) => out.push_str(text),
            None => out.push(c),
        }
    }
    out
}

fn next_unit(text: &str) -> Option<char> {
    match text.starts_with(MATH) {
        true => Some(PASSTHROUGH.0),
        false => text.chars().next(),
    }
}

fn spaced_dash(before: &str, after: Option<char>) -> bool {
    let taken_by_an_earlier_dash = |before: &str| {
        before
            .strip_suffix("--")
            .is_some_and(|earlier| earlier.ends_with('\\') || spaced_dash(earlier, Some(' ')))
    };
    after.is_none_or(|c| c == ' ' || c == '\n')
        && match before.chars().next_back() {
            None | Some('\n') => true,
            Some(' ') => !taken_by_an_earlier_dash(&before[..before.len() - 1]),
            _ => false,
        }
}

impl Converter<'_> {
    pub(crate) fn inline(&self, text: &str) -> Converted {
        #[cfg(test)]
        tests::record(text);
        let text = self.quoted_with_attributes(text)?;
        Ok(delimited(&self.formatted(&text)?))
    }

    fn quoted_with_attributes(&self, text: &str) -> Converted {
        self.substitute_attributes(&quoted(text)?)
    }

    fn substitute_attributes(&self, text: &str) -> Converted {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(open) = rest.find(['{', PASSTHROUGH.0]) {
            if let Some(math) = rest[..open].find(MATH) {
                let body = math + MATH.len();
                let close =
                    closing_bracket(&rest[body..]).ok_or(Unsupported::Unterminated("latexmath"))?;
                out.push_str(&rest[..body + close + 1]);
                rest = &rest[body + close + 1..];
                continue;
            }
            if rest[open..].starts_with(PASSTHROUGH.0) {
                let close = open
                    + rest[open..]
                        .find(PASSTHROUGH.1)
                        .expect("the end of a passthrough");
                out.push_str(&rest[..close]);
                rest = &rest[close..];
                continue;
            }
            out.push_str(&rest[..open]);
            let after = &rest[open + 1..];
            let name_len = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                .unwrap_or(after.len());
            if name_len > 0 && after[name_len..].starts_with('}') {
                let name = &after[..name_len];
                let attribute = self
                    .attributes
                    .get(name)
                    .ok_or_else(|| Unsupported::Attribute(name.to_string()))?;
                if attribute.value.chars().any(is_reserved) {
                    return Err(Unsupported::Markup(RESERVED));
                }
                if has_a_formula(&attribute.value) || attribute.quotes && passes(&attribute.value) {
                    return Err(Unsupported::Markup(PASSTHROUGH_IN_A_VALUE));
                }
                match attribute.quotes {
                    true => out.push_str(&quoted(&attribute.value)?),
                    false => out.push_str(&attribute.value),
                }
                rest = &after[name_len + 1..];
            } else {
                out.push('{');
                rest = after;
            }
        }
        out.push_str(rest);
        Ok(out)
    }

    fn formatted(&self, text: &str) -> Converted {
        self.formatted_with(text, true)
    }

    fn formatted_with(&self, text: &str, replacements: bool) -> Converted {
        let mut out = String::with_capacity(text.len() + text.len() / 4);
        let mut index = 0;
        let mut previous = None::<char>;
        while index < text.len() {
            let rest = &text[index..];
            let at_word_start = previous.is_none_or(|c| !is_word(c));
            if let Some((consumed, markdown)) = self.named_macro(rest, at_word_start)? {
                out.push_str(&markdown);
                previous = rest[..consumed].chars().next_back();
                index += consumed;
                continue;
            }
            let (consumed, markdown) = self.markup(&text[..index], rest, replacements)?;
            out.push_str(&markdown);
            previous = rest[..consumed].chars().next_back();
            index += consumed;
        }
        Ok(out)
    }

    fn named_macro(
        &self,
        rest: &str,
        at_word_start: bool,
    ) -> Result<Option<(usize, String)>, Unsupported> {
        let name_len = rest
            .find(|c: char| !c.is_ascii_lowercase())
            .unwrap_or(rest.len());
        if name_len == 0 || !rest[name_len..].starts_with(':') {
            return Ok(None);
        }
        let name = &rest[..name_len];
        let argument = &rest[name_len + 1..];
        let consumed = |argument_len: usize| name_len + 1 + argument_len;

        if let Some(order) = SPEC_MACROS.iter().position(|(spec, _, _)| *spec == name) {
            let Some(len) = spec_macro_argument_len(order, argument, !at_word_start)? else {
                return Ok(None);
            };
            let target = &argument[..len];
            let markdown = match SPEC_MACROS[order].2 {
                Rendering::Name => name.to_string(),
                Rendering::Code => code_span(target),
                Rendering::Link(link) => match (self.resolve)(link, target) {
                    Some(destination) => format!("[`{target}`]({destination})"),
                    None => code_span(target),
                },
            };
            return Ok(Some((consumed(len), markdown)));
        }
        if name.ends_with("latexmath") && name != "latexmath" && argument.starts_with('[') {
            return Ok(None);
        }
        if name == "latexmath" && argument.starts_with('[') {
            let close =
                closing_bracket(&argument[1..]).ok_or(Unsupported::Unterminated("latexmath"))?;
            let formula = argument[1..1 + close].replace("\\]", "]");
            let formula = formula
                .strip_prefix('$')
                .and_then(|formula| formula.strip_suffix('$'))
                .unwrap_or(&formula);
            return Ok(Some((consumed(close + 2), code_span(formula.trim()))));
        }
        if !at_word_start {
            return Ok(None);
        }
        if matches!(name, "http" | "https" | "link") && !argument.is_empty() {
            return self.url(name, argument, name_len).map(Some);
        }
        if UNSUPPORTED_MACROS.contains(&name) && argument.starts_with(|c: char| !c.is_whitespace())
        {
            return Err(Unsupported::Macro(name.to_string()));
        }
        let target_len = argument
            .find(|c: char| c.is_whitespace() || c == '[' || c == ']')
            .unwrap_or(argument.len());
        if argument[target_len..].starts_with('[') {
            return Err(Unsupported::UnknownMacro(name.to_string()));
        }
        Ok(None)
    }

    fn url(
        &self,
        scheme: &str,
        argument: &str,
        name_len: usize,
    ) -> Result<(usize, String), Unsupported> {
        let url_len = argument
            .find(|c: char| c.is_whitespace() || c == '[')
            .unwrap_or(argument.len());
        let address = match scheme {
            "link" => argument[..url_len].to_string(),
            _ => format!("{scheme}:{}", &argument[..url_len]),
        };
        let after = &argument[url_len..];
        without_reserved(&address)?;
        if replaced(&address) {
            return Err(Unsupported::Markup(REPLACED_IN_A_URL));
        }
        let Some(label) = after.strip_prefix('[') else {
            let trimmed = address.trim_end_matches(['.', ',', ')', ';']);
            let consumed = name_len + 1 + url_len - (address.len() - trimmed.len());
            return Ok((consumed, format!("<{trimmed}>")));
        };
        let close = closing_bracket(label).ok_or(Unsupported::Unterminated("link"))?;
        let consumed = name_len + 1 + url_len + close + 2;
        let label = label[..close].trim_end_matches("^").trim();
        if label.is_empty() {
            return Ok((consumed, format!("<{address}>")));
        }
        Ok((consumed, format!("[{}]({address})", self.formatted(label)?)))
    }

    fn quote(&self, quote: Quote, inner: &str) -> Converted {
        Ok(match quote {
            Quote::Strong => {
                let (open, close) = STRONG_MARKS;
                format!("{open}{}{close}", self.formatted(inner)?)
            }
            Quote::Emphasis => {
                let (open, close) = EMPHASIS_MARKS;
                format!("{open}{}{close}", self.formatted(inner)?)
            }
            Quote::Mark => self.formatted(inner)?,
            Quote::Double => format!("“{}”", self.formatted(inner)?),
            Quote::Single => format!("‘{}’", self.formatted(inner)?),
            Quote::Superscript => format!("<sup>{}</sup>", self.formatted(inner)?),
            Quote::Subscript => format!("<sub>{}</sub>", self.formatted(inner)?),
            Quote::Monospace => {
                let literal = inner
                    .strip_prefix(PASSTHROUGH.0)
                    .and_then(|inner| inner.strip_suffix(PASSTHROUGH.1))
                    .filter(|literal| !literal.contains(PASSTHROUGH.0));
                if let Some(literal) = literal {
                    return Ok(code_span(literal));
                }
                let formatted =
                    |quote: Quote| !matches!(quote, Quote::Subscript | Quote::Superscript);
                if inner
                    .chars()
                    .any(|c| Quote::opened_by(c).is_some_and(formatted))
                {
                    return Err(Unsupported::Markup(QUOTE_IN_CODE));
                }
                if inner.contains(PASSTHROUGH.0) || contains_passthrough(inner) {
                    return Err(Unsupported::Passthrough);
                }
                if self.formatted_with(inner, false)? != escape(inner) {
                    return self.formatted(inner);
                }
                if replaced(inner) {
                    return Err(Unsupported::Markup(REPLACED_IN_CODE));
                }
                code_span(inner)
            }
        })
    }

    fn markup(
        &self,
        before: &str,
        rest: &str,
        replacements: bool,
    ) -> Result<(usize, String), Unsupported> {
        let previous = before.chars().next_back();
        let c = rest
            .chars()
            .next()
            .expect("markup is called before the end");
        let after = &rest[c.len_utf8()..];
        if let Some(quote) = Quote::opened_by(c) {
            let close = closing(rest)?;
            let inner = &rest[c.len_utf8()..close];
            let end = close + quote.close().len_utf8();
            return Ok((end, self.quote(quote, inner)?));
        }
        if c == PASSTHROUGH.0 {
            let close = after.find(PASSTHROUGH.1).expect("the end of a passthrough");
            let consumed = c.len_utf8() + close + PASSTHROUGH.1.len_utf8();
            return Ok((consumed, escape(&after[..close])));
        }
        if is_reserved(c) {
            return Err(Unsupported::Markup(OVERLAP));
        }
        let names_an_anchor = |c: char| is_any_word(c) || matches!(c, '#' | '/' | '.' | ':' | '{');
        let reference = rest.starts_with("<<") && rest[2..].starts_with(names_an_anchor);
        let close = rest.find(">>").filter(|_| reference);
        let taken_by_an_arrow = close.is_some_and(|close| rest[..close].ends_with(['-', '=']));
        if taken_by_an_arrow && close.is_some_and(|close| rest[close + 1..].contains(">>")) {
            return Err(Unsupported::Markup(ARROW_IN_REFERENCE));
        }
        if reference && !taken_by_an_arrow {
            let close = close.ok_or(Unsupported::Unterminated("cross reference"))?;
            let (anchor, label) = match rest[2..close].split_once(',') {
                Some((anchor, label)) => (anchor, label.trim()),
                None => (&rest[2..close], ""),
            };
            let title = match (label, self.titles.get(anchor)) {
                ("", Some(title)) => Some(self.quoted_with_attributes(title)?),
                ("", None) => {
                    let anchor = without_reserved(anchor)?;
                    let section = (self.section)(anchor)
                        .ok_or_else(|| Unsupported::AnchorWithoutPage(anchor.to_string()))?;
                    return Ok((close + 2, format!("[\\[{anchor}\\]]({section})")));
                }
                _ => None,
            };
            let label = title.as_deref().unwrap_or(label);
            let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
            return Ok((close + 2, self.formatted(&label)?));
        }
        if rest.starts_with("[[")
            && let Some(close) = rest.find("]]")
        {
            without_reserved(&rest[..close])?;
            return Ok((close + 2, String::new()));
        }
        if c == '\\' {
            let dash = previous != Some('<')
                && after.strip_prefix("--").is_some_and(|after| {
                    let after = next_unit(after);
                    after.is_none_or(|c| c == ' ' || c == '\n')
                        || previous.is_some_and(is_any_word) && after.is_some_and(is_any_word)
                });
            return match dash {
                true => Ok((3, "--".to_string())),
                false => Err(Unsupported::Markup(BACKSLASH)),
            };
        }
        if replacements && rest.starts_with("--") {
            let next = next_unit(&rest[2..]);
            let between_words = previous.is_some_and(is_any_word) && next.is_some_and(is_any_word);
            if between_words || spaced_dash(before, next) {
                return Ok((2, "—".to_string()));
            }
        }
        if replacements && let Some((consumed, symbol)) = symbol(rest) {
            return Ok((consumed, symbol.to_string()));
        }
        if c == '+' && previous == Some(' ') && after.starts_with('\n') {
            return Ok((1, String::new()));
        }
        if c == '_' {
            let next = next_unit(after);
            return Ok((1, underscore(previous, next).to_string()));
        }
        Ok((c.len_utf8(), escape(&rest[..c.len_utf8()])))
    }
}

fn underscore(before: Option<char>, after: Option<char>) -> &'static str {
    match before.is_some_and(char::is_alphanumeric) && after.is_some_and(char::is_alphanumeric) {
        true => "_",
        false => "\\_",
    }
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

fn passthrough(text: &str) -> Option<usize> {
    let body = text.strip_prefix('+')?;
    if body.is_empty() || body.starts_with(is_space) {
        return None;
    }
    body.match_indices('+')
        .find(|(at, _)| {
            *at > 0 && !body[..*at].ends_with(is_space) && !body[at + 1..].starts_with(is_any_word)
        })
        .map(|(at, _)| at + 2)
}

fn opens_after(before: Option<char>) -> bool {
    before.is_none_or(|before| !(is_any_word(before) || matches!(before, ';' | ':' | '\\')))
}

fn contains_passthrough(text: &str) -> bool {
    text.match_indices('+').any(|(at, _)| {
        opens_after(text[..at].chars().next_back()) && passthrough(&text[at..]).is_some()
    })
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            out.push_str(underscore(previous, chars.peek().copied()));
        } else {
            if matches!(c, '\\' | '[' | ']' | '<' | '>' | '`' | '*' | '~' | '|') {
                out.push('\\');
            }
            out.push(c);
        }
        previous = Some(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::cell::RefCell;

    thread_local! {
        static RECORDED: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    }

    pub(super) fn record(text: &str) {
        RECORDED.with_borrow_mut(|recorded| {
            if let Some(recorded) = recorded {
                recorded.push(text.to_string());
            }
        });
    }

    fn convert(text: &str) -> Converted {
        let attribute = |name: &str, value: &str, quotes: bool| {
            let value = value.to_string();
            (name.to_string(), DocAttribute { value, quotes })
        };
        let attributes = BTreeMap::from([
            attribute("times", "×", false),
            attribute("YCbCr", "Y′C~B~C~R~", true),
            attribute("plus", "+ ", false),
            attribute("ibit", "_i_", false),
            attribute("texture-bold-tex", "\"`**tex**ture`\"", false),
            attribute("ExecutionMode", "code:Execution code:Mode", false),
            attribute("reserved", "a \u{E000} b", false),
            attribute("formula", "latexmath:[y]", false),
            attribute("formula-with-substitutions", "stem:a,b-c[y]", false),
            attribute("no-formula", "stem: and latexmath:x y[z]", false),
            attribute("quoted-passthrough", "+a+ _b_", true),
            attribute("quoted-twice", "a ++b++ c", true),
            attribute("plain-passthrough", "+x+", false),
        ]);
        let titles = BTreeMap::from([
            ("clears-values".to_string(), "Clear Values".to_string()),
            (
                "sizing-ycbcr".to_string(),
                "Sizing of _Images_ With {YCbCr} Conversion".to_string(),
            ),
            (
                "sizing-bit".to_string(),
                "Sizing by the {ibit} Bit".to_string(),
            ),
            (
                "sizing-unknown".to_string(),
                "Sizing of {unknownAttribute}".to_string(),
            ),
        ]);
        let resolve = |link: Link, name: &str| match (link, name) {
            (Link::Type, "VkExtent2D") => Some("Extent2D".to_string()),
            (Link::EnumValue, "VK_TRUE") => Some("TRUE".to_string()),
            (Link::Command, "vkCreateDevice") => Some("crate::Device::create_device".to_string()),
            (Link::Extension, "VK_KHR_surface") => Some("KHR_SURFACE_NAME".to_string()),
            (Link::ReferencePage, name) => Some(format!("https://example.org/{name}.html")),
            _ => None,
        };
        let section = |anchor: &str| {
            (anchor != "nowhere").then(|| format!("https://example.org/spec.html#{anchor}"))
        };
        Converter {
            attributes: &attributes,
            titles: &titles,
            section: &section,
            resolve: &resolve,
        }
        .inline(text)
    }

    fn markdown(text: &str) -> String {
        convert(text).unwrap_or_else(|error| panic!("{text}: {error:?}"))
    }

    #[test]
    fn names_of_parameters_and_members_become_code() {
        assert_eq!(
            markdown("pname:width is the width, see pname:pCreateInfo->flags and pname:a.b."),
            "`width` is the width, see `pCreateInfo->flags` and `a.b`."
        );
        assert_eq!(
            markdown("code:uint32_t* and code:float"),
            "`uint32_t*` and `float`"
        );
        assert_eq!(
            markdown("etext:VK_*_BIT, sname:VkFoo, fname:vkBar, dname:VK_X, tname:VkT"),
            "`VK_*_BIT`, `VkFoo`, `vkBar`, `VK_X`, `VkT`"
        );
    }

    #[test]
    fn link_macros_link_what_resolves_and_keep_the_c_name_as_text() {
        assert_eq!(
            markdown("a slink:VkExtent2D structure or slink:VkUnknown"),
            "a [`VkExtent2D`](Extent2D) structure or `VkUnknown`"
        );
        assert_eq!(
            markdown("ename:VK_TRUE, flink:vkCreateDevice, apiext:VK_KHR_surface"),
            "[`VK_TRUE`](TRUE), [`vkCreateDevice`](crate::Device::create_device), [`VK_KHR_surface`](KHR_SURFACE_NAME)"
        );
        assert_eq!(
            markdown("slink:VkExtent2D::pname:width"),
            "[`VkExtent2D`](Extent2D)::`width`"
        );
        assert_eq!(
            markdown("reflink:provisional-headers"),
            "[`provisional-headers`](https://example.org/provisional-headers.html)"
        );
    }

    #[test]
    fn normative_words_lose_their_colon() {
        assert_eq!(
            markdown("must: be valid, can: be NULL, should: not, may: be, cannot: be"),
            "must be valid, can be NULL, should not, may be, cannot be"
        );
        assert_eq!(markdown("this is undefined:."), "this is undefined.");
    }

    fn refused(text: &str, macro_use: &str) {
        assert_eq!(
            convert(text),
            Err(Unsupported::MacroUse(macro_use.to_string())),
            "{text:?}"
        );
    }

    #[test]
    fn a_word_after_the_colon_of_a_normative_macro_is_refused() {
        for (text, macro_use) in [
            ("must:be x", "must:be"),
            ("it can:not y", "can:not"),
            ("may:_", "may:_"),
            ("optional:1x.", "optional:1x"),
            ("a must:should: z", "must:should"),
            ("pname:a.must:be", "must:be"),
        ] {
            refused(text, macro_use);
        }
        assert_eq!(
            markdown("required:. undefined:x and must:: and should:can: y"),
            "required. undefinedx and must: and shouldcan y"
        );
    }

    #[test]
    fn a_macro_of_the_specification_in_a_word_is_refused_and_one_that_takes_nothing_is_text() {
        for (text, macro_use) in [
            ("the barcode:x", "code:x"),
            ("xpname:foo.bar", "pname:foo.bar"),
            ("a_pname:y", "pname:y"),
            ("scan:x", "can:x"),
            ("1must:be", "must:be"),
            ("pname:xename:VK_TRUE", "ename:VK_TRUE"),
            ("pname:xmust:be", "must:be"),
        ] {
            refused(text, macro_use);
        }
        let text =
            "scan: x, a rescan:, xundefined:y, encode: this, pseudocode: and note: pname: alone";
        assert_eq!(markdown(text), text);
        assert_eq!(
            markdown("pname:xmust: y and VkFoo::pname:x"),
            "`xmust`: y and VkFoo::`x`"
        );
        assert_eq!(
            markdown("_pname:pNext chain_ and *must:* and (pname:x)"),
            "_`pNext` chain_ and **must** and (`x`)"
        );
    }

    #[test]
    fn member_paths_of_ptext_and_the_names_of_tags_and_attributes_become_code() {
        assert_eq!(
            markdown("ptext:pCreateInfo->p* and ptext:a.b"),
            "`pCreateInfo->p*` and `a.b`"
        );
        assert_eq!(markdown("tag:enums and attr:len"), "`enums` and `len`");
    }

    #[test]
    fn a_macro_that_the_specification_registers_earlier_is_read_first() {
        assert_eq!(
            markdown("pname:ename:VK_TRUE and ename:pname:x"),
            "pname:[`VK_TRUE`](TRUE) and `pname`:x"
        );
        assert_eq!(
            markdown("pname:a.must: and should:can:"),
            "`a`.must and shouldcan"
        );
        assert_eq!(markdown("pname:pname:x"), "`pname`:x");
    }

    #[test]
    fn a_reference_page_name_ends_before_an_arrow_and_before_a_dash_between_words() {
        assert_eq!(
            markdown("reflink:provisional-headers- and reflink:-x"),
            "[`provisional-headers-`](https://example.org/provisional-headers-.html) and [`-x`](https://example.org/-x.html)"
        );
        assert_eq!(
            markdown("reflink:a->b and reflink:a--b and reflink:a-- b"),
            "[`a`](https://example.org/a.html)→b and [`a`](https://example.org/a.html)—b and [`a--`](https://example.org/a--.html) b"
        );
        assert_eq!(
            markdown("reflink:a--é and é--a and é-- a"),
            "[`a`](https://example.org/a.html)—é and é—a and é-- a",
            "a word character on either side of a dash is any letter or digit"
        );
    }

    #[test]
    fn cross_references_keep_their_text() {
        assert_eq!(
            markdown(
                "See <<devsandqueues-priority,Queue Priority>> and <<a, pname:x of\nthe page>>."
            ),
            "See Queue Priority and `x` of the page."
        );
        assert_eq!(markdown("as in <<clears-values>>."), "as in Clear Values.");
        assert_eq!(
            markdown("as in <<sizing-ycbcr>>."),
            "as in Sizing of _Images_ With Y′C<sub>B</sub>C<sub>R</sub> Conversion.",
            "a title shows its quotes and attributes as Asciidoctor substitutes them"
        );
        assert_eq!(
            markdown("as in <<sizing-bit>>."),
            "as in Sizing by the \\_i\\_ Bit.",
            "the quotes of a title are read before its attributes are substituted"
        );
        assert_eq!(
            convert("as in <<sizing-unknown>>."),
            Err(Unsupported::Attribute("unknownAttribute".to_string()))
        );
        assert_eq!(
            markdown("See <<fundamentals>> and <<samplers-mipLodBias>>."),
            "See [\\[fundamentals\\]](https://example.org/spec.html#fundamentals) and [\\[samplers-mipLodBias\\]](https://example.org/spec.html#samplers-mipLodBias)."
        );
        assert_eq!(
            convert("See <<nowhere>>."),
            Err(Unsupported::AnchorWithoutPage("nowhere".to_string()))
        );
        assert_eq!(markdown("See <<nowhere, somewhere>>."), "See somewhere.");
    }

    #[test]
    fn attributes_are_replaced_and_unknown_ones_are_refused() {
        assert_eq!(markdown("width {times} height"), "width × height");
        assert_eq!(
            markdown("{YCbCr} data"),
            "Y′C<sub>B</sub>C<sub>R</sub> data"
        );
        assert_eq!(markdown("a {0, 1} set"), "a {0, 1} set");
        assert_eq!(
            convert("{maxBlockSize} bytes"),
            Err(Unsupported::Attribute("maxBlockSize".to_string()))
        );
    }

    #[test]
    fn quotes_are_read_only_in_an_attribute_value_whose_quotes_asciidoctor_substitutes() {
        assert_eq!(
            markdown("{YCbCr} and the {ibit} bit"),
            "Y′C<sub>B</sub>C<sub>R</sub> and the \\_i\\_ bit"
        );
        assert_eq!(
            markdown("a {texture-bold-tex} b"),
            "a \"\\`\\*\\*tex\\*\\*ture\\`\" b"
        );
        assert_eq!(
            markdown("*{ibit}* and {ExecutionMode}"),
            "**\\_i\\_** and `Execution` `Mode`",
            "the quotes around a reference are read, and the macros in a value"
        );
        assert_eq!(
            convert("a {reserved} b"),
            Err(Unsupported::Markup(RESERVED))
        );
    }

    #[test]
    fn formatting_becomes_markdown() {
        assert_eq!(
            markdown("is *not* a _real_ value"),
            "is **not** a _real_ value"
        );
        assert_eq!(markdown("2 * x and a_b_c"), "2 \\* x and a_b_c");
        assert_eq!(markdown("is `NULL` or `0`"), "is `NULL` or `0`");
        assert_eq!(
            markdown("the `apiext:VK_KHR_surface` extension"),
            "the [`VK_KHR_surface`](KHR_SURFACE_NAME) extension"
        );
        assert_eq!(markdown("a \"`quoted`\" word"), "a “quoted” word");
        assert_eq!(
            markdown("[eq]#(pname:offset {plus} pname:size)#"),
            "(`offset` +  `size`)"
        );
        assert_eq!(
            markdown("x^2^ and H~2~O"),
            "x<sup>2</sup> and H<sub>2</sub>O"
        );
    }

    #[test]
    fn characters_that_markdown_would_interpret_are_escaped() {
        assert_eq!(
            markdown("pname:pProperties[i] where 0 < i and i > 1 in <stddef.h>"),
            "`pProperties`\\[i\\] where 0 \\< i and i \\> 1 in \\<stddef.h\\>"
        );
        assert_eq!(markdown("a | b ~ c"), "a \\| b \\~ c");
    }

    #[test]
    fn anchors_are_dropped_and_math_becomes_code() {
        assert_eq!(markdown("[[limits-x]]pname:x is"), "`x` is");
        assert_eq!(
            markdown("of latexmath:[\\lceil{\\mathit{n} \\over 32}\\rceil] words"),
            "of `\\lceil{\\mathit{n} \\over 32}\\rceil` words"
        );
        assert_eq!(
            markdown("latexmath:[a[i\\]] ok and latexmath:[$x$]"),
            "`a[i]` ok and `x`"
        );
        for text in [
            "latexmath:[a[i]] ok",
            "latexmath:[a[i] + {b}] y",
            "latexmath:[]x]",
        ] {
            assert_eq!(
                convert(text),
                Err(Unsupported::Markup(FORMULA_END)),
                "{text}"
            );
        }
    }

    #[test]
    fn urls_become_links() {
        assert_eq!(
            markdown(
                "see https://www.khronos.org/registry[the registry] or link:https://a.b/c[this^]."
            ),
            "see [the registry](https://www.khronos.org/registry) or [this](https://a.b/c)."
        );
        assert_eq!(markdown("at https://a.b/c."), "at <https://a.b/c>.");
    }

    #[test]
    fn unconstrained_role_spans_keep_only_their_text_anywhere_in_a_word() {
        assert_eq!(markdown("a zero, [eq]##Nan##s and"), "a zero, Nans and");
        assert_eq!(markdown("[eq]##x##y at the start"), "xy at the start");
        assert_eq!(markdown("at the end [eq]##x##"), "at the end x");
        assert_eq!(markdown("in[eq]##side##words"), "insidewords");
        assert_eq!(markdown("[eq]##pname:a {times} *b*##s"), "`a` × **b**s");
        assert_eq!(markdown("[eq]##a [eq]#b# c##"), "a b c");
        assert_eq!(markdown("[eq]#x# and [eq]##y##"), "x and y");
        assert_eq!(markdown("[eq]####x## y"), "##x y");
        assert_eq!(markdown("[eq]##a##b##"), "ab##");
    }

    #[test]
    fn unclosed_role_spans_stay_text() {
        assert_eq!(markdown("[eq]##x"), "\\[eq\\]##x");
        assert_eq!(markdown("[eq]## x"), "\\[eq\\]## x");
        assert_eq!(
            markdown("[eq]####"),
            "##",
            "a span of one mark, between single marks, and a mark after it"
        );
    }

    #[test]
    fn escaped_marks_and_role_spans_are_refused() {
        for text in ["a \\#b# c", "a \\##b## c", "\\[eq]#x#", "\\[eq]##x##s"] {
            assert_eq!(convert(text), Err(Unsupported::EscapedSpan), "{text}");
        }
        for text in [
            "\\*a*",
            "\\**a**",
            "\\`a`",
            "\\_a_",
            "\\^a^",
            "\\~a~",
            "\\[eq]*a*",
        ] {
            assert_eq!(convert(text), Err(Unsupported::EscapedSpan), "{text}");
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Emission {
        Strong(String),
        Text(String),
        Code,
        Link(Vec<String>),
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Specified {
        name: String,
        pattern: String,
        emission: Emission,
    }

    fn specified_macros() -> Vec<Specified> {
        let specified = |name: &str, pattern: String, emission: Emission| Specified {
            name: name.to_string(),
            pattern,
            emission,
        };
        let strong = |name: &str| {
            specified(
                name,
                format!("{name}:(\\w*)"),
                Emission::Strong(name.to_string()),
            )
        };
        let code = |name: &str, argument: &str| {
            specified(name, format!("{name}:({argument})"), Emission::Code)
        };
        let link = |name: &str, argument: &str, dictionaries: &[&str]| {
            let dictionaries = dictionaries.iter().map(|name| name.to_string()).collect();
            specified(
                name,
                format!("{name}:({argument})"),
                Emission::Link(dictionaries),
            )
        };
        vec![
            strong("can"),
            strong("cannot"),
            strong("may"),
            strong("must"),
            strong("optional"),
            strong("optionally"),
            strong("required"),
            strong("should"),
            link("reflink", r"[-\w]+", &[]),
            link("apiext", r"\w+", &["features"]),
            link("flink", r"\w+", &["protos"]),
            code("fname", r"\w+"),
            code("ftext", r"[\w\*]+"),
            code("sname", r"\w+"),
            link("slink", r"\w+", &["structs", "handles"]),
            code("stext", r"[\w\*]+"),
            link("ename", r"\w+", &["consts", "enums"]),
            link("elink", r"\w+", &["enums"]),
            code("etext", r"[\w\*]+"),
            code("pname", r"\w+((\.|&#8594;)\w+)*"),
            code("ptext", r"[\w\*]+((\.|&#8594;)[\w\*]+)*"),
            code("dname", r"\w+"),
            link("dlink", r"\w+", &["defines"]),
            code("tname", r"\w+"),
            link("tlink", r"\w+", &["flags", "funcpointers", "defines"]),
            link("basetype", r"\w+", &["basetypes"]),
            code("code", r"\w+([.*]\w+)*\**"),
            code("attr", r"\w+"),
            code("tag", r"\w+"),
            specified(
                "undefined",
                "undefined:".to_string(),
                Emission::Text("undefined".to_string()),
            ),
        ]
    }

    #[derive(Default)]
    struct RubyClass {
        name: String,
        base: String,
        macro_name: Option<String>,
        pattern: Option<String>,
        text: Option<String>,
        quoted: Vec<String>,
        links: bool,
        dictionaries: Vec<String>,
    }

    fn ruby_classes(source: &str) -> Vec<RubyClass> {
        const DICTIONARY: &str = "$apiNames.";
        let mut classes = Vec::<RubyClass>::new();
        let mut lines = source.lines().map(str::trim);
        while let Some(line) = lines.next() {
            let header = line
                .strip_prefix("class ")
                .and_then(|header| header.split_once(" < "));
            if let Some((name, base)) = header {
                classes.push(RubyClass {
                    name: name.to_string(),
                    base: base.to_string(),
                    ..Default::default()
                });
                continue;
            }
            let Some(class) = classes.last_mut() else {
                continue;
            };
            if line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix("named :") {
                class.macro_name = Some(name.to_string());
            } else if let Some(pattern) = line
                .strip_prefix("match /")
                .and_then(|pattern| pattern.strip_suffix('/'))
            {
                class.pattern = Some(pattern.to_string());
            } else if line == "def text" {
                class.text = lines.next().map(|text| text.trim_matches('\'').to_string());
            } else if let Some((_, expression)) = line.split_once("create_inline parent, :quoted, ")
            {
                class.quoted.push(expression.to_string());
            } else if line.contains("Inline.new(parent, :anchor, linkname,") {
                class.links = true;
            }
            for (at, _) in line.match_indices(DICTIONARY) {
                let name = &line[at + DICTIONARY.len()..];
                let name = &name[..word_len(name, &[])];
                if !class.dictionaries.iter().any(|known| known == name) {
                    class.dictionaries.push(name.to_string());
                }
            }
        }
        classes
    }

    fn emission(classes: &[RubyClass], class: &RubyClass) -> Emission {
        let mut emitter = class;
        while emitter.quoted.is_empty() && !emitter.links {
            emitter = classes
                .iter()
                .find(|base| base.name == emitter.base)
                .unwrap_or_else(|| panic!("{} and its base classes emit nothing", class.name));
        }
        let quoted = emitter
            .quoted
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let literal = |expression: &str| {
            expression
                .strip_prefix('\'')
                .and_then(|text| text.strip_suffix('\''))
                .filter(|text| word_len(text, &[]) == text.len())
                .map(str::to_string)
        };
        match (quoted.as_slice(), emitter.links) {
            (["'<strong class=\"purple\">' + text + '</strong>'"], false) => Emission::Strong(
                class
                    .text
                    .clone()
                    .unwrap_or_else(|| panic!("{} has no text", class.name)),
            ),
            (["'<code>' + target.gsub('&#8594;', '-&gt;') + '</code>'"], false) => Emission::Code,
            (["(mark ? '?? ' : '') + '<code>' + linkxref + '</code>'"], true) => {
                Emission::Link(class.dictionaries.clone())
            }
            ([expression], false) if literal(expression).is_some() => {
                Emission::Text(literal(expression).expect("a literal"))
            }
            _ => panic!(
                "the test does not know what {} emits: {quoted:?}",
                class.name
            ),
        }
    }

    fn registered_macros() -> Option<Vec<Specified>> {
        let config = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../third_party/vulkan-docs/config");
        let read = |file: &str| std::fs::read_to_string(config.join(file)).ok();
        let (Some(registration), Some(definitions)) =
            (read("spec-macros.rb"), read("spec-macros/extension.rb"))
        else {
            assert!(
                std::env::var_os("VULKAN_RS_REQUIRE_DOCS_TEST").is_none(),
                "the macro test is required but third_party/vulkan-docs is not checked out"
            );
            eprintln!("skipping the macro test: third_party/vulkan-docs is not checked out");
            return None;
        };
        let classes = ruby_classes(&definitions);
        let registered = registration
            .lines()
            .filter_map(|line| line.trim().strip_prefix("inline_macro "))
            .collect::<Vec<_>>();
        let defined = classes
            .iter()
            .filter(|class| class.macro_name.is_some())
            .map(|class| class.name.as_str())
            .collect::<Vec<_>>();
        for name in &defined {
            assert!(
                registered.contains(name),
                "the specification defines the macro class {name} and does not register it"
            );
        }
        let specified = registered.iter().map(|name| {
            let class = classes
                .iter()
                .find(|class| class.name == *name)
                .unwrap_or_else(|| panic!("the registered macro class {name} is not defined"));
            let part = |part: &Option<String>, what: &str| {
                part.clone()
                    .unwrap_or_else(|| panic!("the macro class {name} has no {what}"))
            };
            Specified {
                name: part(&class.macro_name, "name"),
                pattern: part(&class.pattern, "pattern"),
                emission: emission(&classes, class),
            }
        });
        Some(specified.collect())
    }

    #[test]
    fn the_macros_under_test_are_the_inline_macros_that_the_specification_registers() {
        let Some(registered) = registered_macros() else {
            return;
        };
        assert!(
            registered.len() >= 30,
            "only {} inline macros were found",
            registered.len()
        );
        let specified = specified_macros();
        for (index, registered) in registered.iter().enumerate() {
            assert_eq!(
                specified.get(index),
                Some(registered),
                "the macro that the specification registers at position {index}"
            );
        }
        assert_eq!(specified.len(), registered.len());
    }

    #[test]
    fn the_converter_knows_the_macros_under_test_in_the_order_of_the_specification() {
        let specified = specified_macros();
        assert_eq!(
            SPEC_MACROS
                .iter()
                .map(|(name, _, _)| *name)
                .collect::<Vec<_>>(),
            specified
                .iter()
                .map(|specified| specified.name.as_str())
                .collect::<Vec<_>>()
        );
        for (index, earlier) in specified.iter().enumerate() {
            for later in &specified[index + 1..] {
                assert!(
                    !later.name.ends_with(&earlier.name),
                    "`{}:` is read before `{}:`, which ends with its name: reading from left to \
                     right does not give what the specification gives",
                    earlier.name,
                    later.name
                );
            }
        }
    }

    const ARROW: char = '\u{1}';
    const DASH: char = '\u{2}';
    const ELLIPSIS: char = '\u{3}';

    fn after_the_replacements(text: &str) -> String {
        let spaced = regex::Regex::new(r"(?m)( |\n|^)--( |\n|$)").expect("a pattern");
        let between_words = regex::Regex::new(r"(\w)--(\w)").expect("a pattern");
        let text = spaced.replace_all(text, format!("${{1}}{DASH}${{2}}"));
        let mut out = String::with_capacity(text.len());
        let mut end = 0;
        while let Some(found) = between_words.captures_at(&text, end) {
            let word = found.get(2).expect("the word after the hyphens");
            out.push_str(&text[end..word.start() - 2]);
            out.push(DASH);
            end = word.start();
        }
        out.push_str(&text[end..]);
        out.replace("...", &ELLIPSIS.to_string())
            .replace("->", &ARROW.to_string())
    }

    fn link_kind(dictionaries: &[String]) -> Link {
        match dictionaries.first().map(String::as_str) {
            None => Link::ReferencePage,
            Some("structs" | "enums" | "flags" | "basetypes") => Link::Type,
            Some("consts") => Link::EnumValue,
            Some("protos") => Link::Command,
            Some("defines") => Link::Define,
            Some("features") => Link::Extension,
            Some(other) => panic!("the test does not know the dictionary `{other}`"),
        }
    }

    fn rendered(specified: &Specified, target: &str) -> String {
        let target = target.replace(ARROW, "->");
        match &specified.emission {
            Emission::Strong(text) | Emission::Text(text) => text.clone(),
            Emission::Code => format!("`{target}`"),
            Emission::Link(dictionaries) => {
                format!("[`{target}`]({:?}/{target})", link_kind(dictionaries))
            }
        }
    }

    fn patterns() -> &'static [(Specified, regex::Regex)] {
        static PATTERNS: std::sync::OnceLock<Vec<(Specified, regex::Regex)>> =
            std::sync::OnceLock::new();
        PATTERNS.get_or_init(|| {
            let compiled = |specified: Specified| {
                let pattern = specified.pattern.replace("&#8594;", "\\x01");
                let pattern = regex::Regex::new(&format!("(?-u:{pattern})"))
                    .unwrap_or_else(|error| panic!("{}: {error}", specified.pattern));
                (specified, pattern)
            };
            specified_macros().into_iter().map(compiled).collect()
        })
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Piece {
        Text(String),
        Rendered { markdown: String, source: String },
        Refused(String),
    }

    fn last_character(pieces: &[Piece]) -> Option<char> {
        pieces.iter().rev().find_map(|piece| match piece {
            Piece::Text(source) | Piece::Refused(source) | Piece::Rendered { source, .. } => {
                source.chars().next_back()
            }
        })
    }

    fn leaves_a_word_out(specified: &Specified, target: &str) -> bool {
        matches!(specified.emission, Emission::Strong(_)) && !target.is_empty()
    }

    fn pieces_in_the_order(text: &str, order: &mut dyn Iterator<Item = usize>) -> Vec<Piece> {
        let mut pieces = vec![Piece::Text(after_the_replacements(text))];
        for index in order {
            let (specified, pattern) = &patterns()[index];
            let mut split = Vec::new();
            for piece in pieces {
                let Piece::Text(text) = piece else {
                    split.push(piece);
                    continue;
                };
                let mut end = 0;
                for found in pattern.captures_iter(&text) {
                    let whole = found.get(0).expect("the whole match");
                    let target = found.get(1).map_or("", |target| target.as_str());
                    let before = text[..whole.start()]
                        .chars()
                        .next_back()
                        .or_else(|| last_character(&split));
                    let in_a_word = before.is_some_and(is_word);
                    if in_a_word && target.is_empty() {
                        continue;
                    }
                    let source = whole.as_str().to_string();
                    split.push(Piece::Text(text[end..whole.start()].to_string()));
                    split.push(if in_a_word || leaves_a_word_out(specified, target) {
                        Piece::Refused(source)
                    } else {
                        Piece::Rendered {
                            markdown: rendered(specified, target),
                            source,
                        }
                    });
                    end = whole.end();
                }
                split.push(Piece::Text(text[end..].to_string()));
            }
            pieces = split;
        }
        pieces
    }

    fn with_underscores_escaped(text: &str, before: Option<char>, after: Option<char>) -> String {
        let chars = text.chars().collect::<Vec<_>>();
        let alphanumeric = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        let mut out = String::with_capacity(text.len());
        for (index, c) in chars.iter().enumerate() {
            let before = index
                .checked_sub(1)
                .map_or(before, |before| Some(chars[before]));
            let after = chars.get(index + 1).copied().or(after);
            match *c == '_' && !(alphanumeric(before) && alphanumeric(after)) {
                true => out.push_str("\\_"),
                false => out.push(*c),
            }
        }
        out
    }

    fn as_the_converter_renders(text: &str) -> Option<String> {
        let pieces = pieces_in_the_order(text, &mut (0..patterns().len()));
        let source = |piece: &Piece| match piece {
            Piece::Text(source) | Piece::Refused(source) | Piece::Rendered { source, .. } => {
                source.clone()
            }
        };
        pieces
            .iter()
            .enumerate()
            .map(|(index, piece)| match piece {
                Piece::Text(text) => Some(
                    with_underscores_escaped(
                        text,
                        pieces[..index]
                            .iter()
                            .rev()
                            .find_map(|piece| source(piece).chars().next_back()),
                        pieces[index + 1..]
                            .iter()
                            .find_map(|piece| source(piece).chars().next()),
                    )
                    .replace(ARROW, "→")
                    .replace(DASH, "—")
                    .replace(ELLIPSIS, "…")
                    .replace('*', "\\*"),
                ),
                Piece::Rendered { markdown, .. } => Some(markdown.clone()),
                Piece::Refused(_) => None,
            })
            .collect()
    }

    fn with_every_link_resolved<T>(read: impl FnOnce(&Converter) -> T) -> T {
        let (attributes, titles) = (BTreeMap::new(), BTreeMap::new());
        let resolve = |link: Link, name: &str| Some(format!("{link:?}/{name}"));
        let section = |anchor: &str| Some(format!("Section/{anchor}"));
        read(&Converter {
            attributes: &attributes,
            titles: &titles,
            section: &section,
            resolve: &resolve,
        })
    }

    fn taken_by_the_pattern(
        specified: &Specified,
        pattern: &regex::Regex,
        source: &str,
        in_a_word: bool,
    ) -> Result<Option<(usize, String)>, Unsupported> {
        let replaced = after_the_replacements(source);
        let Some(found) = pattern.captures(&replaced) else {
            return Ok(None);
        };
        let whole = found.get(0).expect("the whole match");
        assert_eq!(whole.start(), 0, "{source:?}");
        let target = found.get(1).map_or("", |target| target.as_str());
        let len = whole.as_str().replace(ARROW, "->").len();
        match (in_a_word, target.is_empty()) {
            (true, true) => Ok(None),
            (false, _) if !leaves_a_word_out(specified, target) => {
                Ok(Some((len, rendered(specified, target))))
            }
            _ => Err(Unsupported::MacroUse(source[..len].to_string())),
        }
    }

    fn assert_read_as_the_pattern_matches(converter: &Converter, index: usize, tail: &str) {
        let (specified, pattern) = &patterns()[index];
        let source = format!("{}:{tail}", specified.name);
        for in_a_word in [false, true] {
            assert_eq!(
                converter.named_macro(&source, !in_a_word),
                taken_by_the_pattern(specified, pattern, &source, in_a_word),
                "{source:?} is read as its pattern matches, except that a word after a \
                 normative macro and an argument of a macro in a word are refused and a macro \
                 that takes nothing in a word is text (in a word: {in_a_word})"
            );
        }
    }

    #[test]
    fn every_macro_takes_what_its_pattern_in_the_specification_matches() {
        let alphabet = ['a', 'Z', '0', '_', '.', '*', '-', '>', ':', ' ', 'é'];
        let mut tails = vec![String::new()];
        let mut longest = tails.clone();
        for _ in 0..3 {
            longest = longest
                .iter()
                .flat_map(|tail| alphabet.iter().map(move |c| format!("{tail}{c}")))
                .collect();
            tails.extend(longest.iter().cloned());
        }
        with_every_link_resolved(|converter| {
            for index in 0..patterns().len() {
                for tail in &tails {
                    assert_read_as_the_pattern_matches(converter, index, tail);
                }
            }
        });
    }

    #[test]
    fn passthroughs_keep_their_text_as_it_is() {
        assert_eq!(markdown("a +x -- y+ b"), "a x -- y b");
        assert_eq!(markdown("a +x ## y+ b"), "a x ## y b");
        assert_eq!(markdown("a +*not bold*+ b"), "a \\*not bold\\* b");
        assert_eq!(
            markdown("code `+a -- b+` and `+x##y+`"),
            "code `a -- b` and `x##y`"
        );
        assert_eq!(markdown("1+2+3 and a + b + c"), "1+2+3 and a + b + c");
        assert_eq!(markdown("C++ and a + b"), "C++ and a + b");
    }

    #[test]
    fn passthroughs_that_the_converter_does_not_read_are_refused() {
        for text in [
            "a ++x++ b",
            "a +++x+++ b",
            "code `+a+ and b`",
            "code `a +b+`",
        ] {
            assert_eq!(convert(text), Err(Unsupported::Passthrough), "{text:?}");
        }
        assert_eq!(
            markdown("a +x\ny+ b, a +x+y+ b and a +x +y+ b"),
            "a x\ny b, a x+y b and a x +y b",
            "a passthrough ends at the first `+` after a non-space that no word character follows"
        );
    }

    #[test]
    fn unconstrained_role_spans_may_start_and_continue_with_any_character() {
        assert_eq!(markdown("[eq]##¬##s"), "¬s");
        assert_eq!(markdown("[eq]##{times}##s"), "×s");
        assert_eq!(markdown("[eq]##a¬b##c"), "a¬bc");
        assert_eq!(markdown("[eq]##Δ##t and [eq]##全角##"), "Δt and 全角");
        assert_eq!(markdown("[eq]##¬x## and [eq]#¬y#"), "¬x and ¬y");
    }

    fn non_ascii_markup() -> impl Strategy<Value = (String, Vec<String>)> {
        let text = proptest::sample::select(vec!["¬", "×", "Δ", "—", "全角", "¬x", "x¬", "aΔb"]);
        let markup = proptest::sample::select(vec![
            "{}",
            "*{}*",
            "**{}**",
            "_{}_",
            "`{}`",
            "[eq]#{}#",
            "[eq]##{}##",
            "[eq]##{}##s",
            "+{}+",
            "`+{}+`",
            "x^{}^",
            "H~{}~",
            "https://a.b/c[{}]",
            "<<a,{}>>",
            "pname:a{}",
            "\"`{}`\"",
        ]);
        proptest::collection::vec((markup, text), 1..6).prop_map(|pieces| {
            let words = pieces
                .iter()
                .map(|(markup, text)| markup.replace("{}", text))
                .collect::<Vec<_>>();
            let texts = pieces.iter().map(|(_, text)| text.to_string()).collect();
            (words.join(" "), texts)
        })
    }

    fn macro_tail() -> impl Strategy<Value = String> {
        let piece = prop_oneof![
            6 => "[abXYZ0-9_]{1,3}",
            2 => Just(".".to_string()),
            2 => Just("->".to_string()),
            2 => Just("*".to_string()),
            2 => Just("-".to_string()),
            1 => Just("--".to_string()),
            1 => proptest::sample::select(vec![":", " ", ">", "é", "..", ","])
                .prop_map(str::to_string),
        ];
        proptest::collection::vec(piece, 0..8).prop_map(|pieces| pieces.concat())
    }

    fn text_with_macros() -> impl Strategy<Value = String> {
        let names = SPEC_MACROS
            .iter()
            .map(|(name, _, _)| *name)
            .collect::<Vec<_>>();
        let words = vec!["a", "Bc", "x1", "A_", "a_b", "re", "VK_X"];
        let arguments = vec!["a.b", "p->q.r", "V*x", "a-b", "x_1", "a--b", "a->"];
        let marks = vec![".", "->", "-", "--", "*", ":", " ", ", ", "(", ")", "..."];
        let piece = prop_oneof![
            4 => proptest::sample::select(names.clone()).prop_map(|name| format!("{name}:")),
            2 => (
                proptest::sample::select(names.clone()),
                proptest::sample::select(arguments),
            )
                .prop_map(|(name, argument)| format!("{name}:{argument}")),
            1 => proptest::sample::select(names).prop_map(str::to_string),
            3 => proptest::sample::select(words).prop_map(str::to_string),
            3 => proptest::sample::select(marks).prop_map(str::to_string),
        ];
        proptest::collection::vec(piece, 1..10)
            .prop_map(|pieces| pieces.concat())
            .prop_filter("stars that could mark bold text", |text| {
                text.split('*').count() <= 2 || text.contains("**") && text.split('*').count() == 3
            })
    }

    #[test]
    fn the_generated_texts_have_macros_in_every_position() {
        let texts = crate::test_support::deterministic_values(text_with_macros(), 1024);
        let mut reached = BTreeMap::<&str, usize>::new();
        for text in &texts {
            let in_order = pieces_in_the_order(text, &mut (0..patterns().len()));
            let reversed = pieces_in_the_order(text, &mut (0..patterns().len()).rev());
            let is_rendered = |piece: &Piece| matches!(piece, Piece::Rendered { .. });
            let is_refused = |piece: &Piece| matches!(piece, Piece::Refused(_));
            let source = after_the_replacements(text);
            let any_text = |holds: &dyn Fn(&str) -> bool| {
                in_order
                    .iter()
                    .any(|piece| matches!(piece, Piece::Text(text) if holds(text)))
            };
            let any_rendered = |holds: &dyn Fn(&str) -> bool| {
                in_order.iter().any(
                    |piece| matches!(piece, Piece::Rendered { markdown, .. } if holds(markdown)),
                )
            };
            let any_refused = |holds: &dyn Fn(&str) -> bool| {
                in_order
                    .iter()
                    .any(|piece| matches!(piece, Piece::Refused(source) if holds(source)))
            };
            let is_normative = |source: &str| {
                SPEC_MACROS.iter().any(|(name, argument, _)| {
                    *argument == Argument::OptionalWord
                        && source
                            .strip_prefix(name)
                            .is_some_and(|rest| rest.starts_with(':'))
                })
            };
            for (case, holds) in [
                ("a macro", any_rendered(&|_| true)),
                (
                    "two macros",
                    in_order.iter().filter(|piece| is_rendered(piece)).count() >= 2,
                ),
                ("no refused use", !in_order.iter().any(is_refused)),
                (
                    "a refused word after a normative macro",
                    any_refused(&is_normative),
                ),
                (
                    "a refused macro in a word",
                    any_refused(&|source| !is_normative(source)),
                ),
                ("macros whose order matters", in_order != reversed),
                (
                    "a member path",
                    any_rendered(&|code| code.contains("->") || code.contains('.')),
                ),
                (
                    "a star in an argument",
                    any_rendered(&|code| code.contains('*')),
                ),
                (
                    "a star outside a macro",
                    any_text(&|text| text.contains('*')),
                ),
                ("a dash", source.contains(DASH)),
                (
                    "an arrow outside a macro",
                    any_text(&|text| text.contains(ARROW)),
                ),
            ] {
                *reached.entry(case).or_default() += usize::from(holds);
            }
        }
        for (case, at_least) in [
            ("a macro", 400),
            ("two macros", 100),
            ("no refused use", 400),
            ("a refused word after a normative macro", 200),
            ("a refused macro in a word", 150),
            ("macros whose order matters", 250),
            ("a member path", 5),
            ("a star in an argument", 5),
            ("a star outside a macro", 100),
            ("a dash", 80),
            ("an arrow outside a macro", 150),
        ] {
            let texts = reached.get(case).copied().unwrap_or(0);
            assert!(
                texts >= at_least,
                "only {texts} of 1024 generated texts have {case}: {reached:?}"
            );
        }
    }

    #[test]
    fn a_macro_without_an_argument_stays_text() {
        let macros = SPEC_MACROS.iter().filter(|(_, argument, _)| {
            !matches!(argument, Argument::Nothing | Argument::OptionalWord)
        });
        for (name, _, _) in macros {
            for text in [
                format!("{name}: x"),
                format!("a {name}:"),
                format!("({name}:)"),
            ] {
                assert_eq!(markdown(&text), text);
            }
        }
    }

    #[test]
    fn attribute_names_have_letters_digits_underscores_and_hyphens() {
        for name in ["max-size", "max_size", "a1", "-", "_", "0"] {
            assert_eq!(
                convert(&format!("a {{{name}}} b")),
                Err(Unsupported::Attribute(name.to_string()))
            );
        }
        for text in [
            "a {} b",
            "a {x y} b",
            "a {x.y} b",
            "a {x b",
            "a {x",
            "a {",
            "{}",
            "}{",
        ] {
            assert_eq!(markdown(text), text);
        }
        assert_eq!(markdown("{times}{times} {{times}}"), "×× {×}");
    }

    #[test]
    fn only_a_plus_between_a_space_and_the_end_of_a_line_is_a_line_break() {
        assert_eq!(markdown("first +\nsecond"), "first \nsecond");
        assert_eq!(markdown("a b\nc x\nd"), "a b\nc x\nd");
        assert_eq!(markdown("a+\nb and a +b\nc"), "a+\nb and a +b\nc");
    }

    #[test]
    fn subscripts_and_superscripts_have_text_without_spaces() {
        assert_eq!(markdown("a~i~ and b^2^"), "a<sub>i</sub> and b<sup>2</sup>");
        assert_eq!(markdown("a ~~ b ^^ c"), "a \\~\\~ b ^^ c");
        assert_eq!(markdown("x~ y~ and x^ y^"), "x\\~ y\\~ and x^ y^");
    }

    #[test]
    fn a_mark_closes_after_text_and_a_single_mark_only_before_the_end_of_a_word() {
        assert_eq!(markdown("*a *b* c"), "**a \\*b** c");
        assert_eq!(markdown("*a * b* c"), "**a \\* b** c");
        assert_eq!(markdown("*a*b c* d"), "**a\\*b c** d");
        assert_eq!(markdown("**a**b and a**b**"), "**a**b and a**b**");
        assert_eq!(markdown("* a* and a ** b"), "\\* a\\* and a \\*\\* b");
        for text in ["**a **b** c", "** a**", "__a __", "__ a__"] {
            assert_eq!(
                convert(text),
                Err(Unsupported::Markup(SPACE_IN_QUOTE)),
                "{text}: Markdown has no bold or italic text that starts or ends with a space"
            );
        }
    }

    #[test]
    fn a_plus_in_code_is_refused_only_where_it_opens_a_passthrough() {
        assert_eq!(
            markdown("`a+b` and `i++` and `a + b`"),
            "`a+b` and `i++` and `a + b`"
        );
        assert_eq!(markdown("`+ a`"), "`+ a`");
        assert_eq!(markdown("`+x\ny+`"), "`x\ny`");
        for text in ["`a +x\ny+`", "`++x++`", "`a +x+ b`", "`i++` and `+ a`"] {
            assert_eq!(convert(text), Err(Unsupported::Passthrough), "{text:?}");
        }
    }

    #[test]
    fn a_passthrough_in_code_is_refused_also_where_a_macro_would_take_its_text() {
        for text in [
            "`https://a.b/+x\ny+`",
            "`latexmath:[+x\ny+]`",
            "`latexmath:[a +x+ b]`",
        ] {
            assert_eq!(convert(text), Err(Unsupported::Passthrough), "{text:?}");
        }
    }

    #[test]
    fn a_plus_that_no_later_plus_can_close_stays_text() {
        assert_eq!(markdown("a +x + y"), "a +x + y");
        assert_eq!(markdown("a +x+y z"), "a +x+y z");
        assert_eq!(markdown("a +x y"), "a +x y");
        assert_eq!(markdown("a + x+ y"), "a + x+ y");
    }

    #[test]
    fn math_is_not_searched_for_attributes() {
        assert_eq!(markdown("x latexmath:[a{b}] y"), "x `a{b}` y");
        assert_eq!(
            markdown("{times} latexmath:[{times}] {times} latexmath:[a_{i}] {times}"),
            "× `{times}` × `a_{i}` ×"
        );
        assert_eq!(
            convert("latexmath:[{a} b"),
            Err(Unsupported::Unterminated("latexmath"))
        );
        assert_eq!(
            convert("a latexmath:[b"),
            Err(Unsupported::Unterminated("latexmath"))
        );
    }

    proptest! {
        #![proptest_config(crate::test_support::proptest_config(1024))]

        #[test]
        fn a_macro_takes_what_its_pattern_in_the_specification_matches_in_a_longer_text(
            index in 0..SPEC_MACROS.len(),
            tail in macro_tail(),
        ) {
            with_every_link_resolved(|converter| {
                assert_read_as_the_pattern_matches(converter, index, &tail);
            });
        }

        #[test]
        fn macros_are_rendered_as_the_passes_of_the_specification_render_them_or_refused(
            text in text_with_macros(),
        ) {
            let converted = with_every_link_resolved(|converter| converter.inline(&text));
            match as_the_converter_renders(&text) {
                Some(rendered) => prop_assert_eq!(converted, Ok(rendered), "{:?}", text),
                None => prop_assert!(
                    matches!(converted, Err(Unsupported::MacroUse(_))),
                    "{:?} has a word after a normative macro or a macro in a word, and is {:?}",
                    text, converted
                ),
            }
        }

        #[test]
        fn a_url_without_a_label_is_linked_without_the_punctuation_after_it(
            (scheme, address) in proptest::sample::select(
                &[("https:", "https:"), ("http:", "http:"), ("link:https:", "https:")][..]
            ),
            path in "[a-z0-9/-]{1,6}",
            punctuation in "[.,;)]{0,3}",
            rest in proptest::sample::select(&["", " d", "\nd"][..]),
        ) {
            let source = format!("at {scheme}//a.b/{path}{punctuation}{rest}");
            let replaced = regex::Regex::new(r"\w--\w|\.\.\.").expect("a pattern");
            let expected = match replaced.is_match(&format!("{path}{punctuation}")) {
                true => Err(Unsupported::Markup(REPLACED_IN_A_URL)),
                false => Ok(format!("at <{address}//a.b/{path}>{punctuation}{rest}")),
            };
            prop_assert_eq!(convert(&source), expected, "{:?}", source);
        }

        #[test]
        fn a_role_span_keeps_only_its_text_whatever_the_role_is(
            role in proptest::sample::select(&["eq", "a", "small", ".big", "x-y_z"][..]),
            marks in proptest::sample::select(&["#", "##"][..]),
            text in "[a-z]{1,3}( [a-z]{1,3}){0,1}",
            after in proptest::sample::select(&["", " b", ". b"][..]),
        ) {
            let source = format!("a [{role}]{marks}{text}{marks}{after}");
            prop_assert_eq!(convert(&source), Ok(format!("a {text}{after}")), "{:?}", source);
        }

        #[test]
        fn markup_around_non_ascii_text_keeps_the_text(
            (source, texts) in non_ascii_markup()
        ) {
            let converted = crate::test_support::catch_quietly(|| convert(&source));
            let converted = converted.unwrap_or_else(|panic| panic!("`{source}` panics: {panic}"));
            let markdown = converted
                .unwrap_or_else(|unsupported| panic!("`{source}` is refused: {unsupported:?}"));
            let alphabet = |text: &str| {
                text.chars().filter(|c| "¬×Δ—全角".contains(*c)).collect::<String>()
            };
            prop_assert_eq!(
                alphabet(&markdown),
                texts.iter().map(|text| alphabet(text)).collect::<String>(),
                "`{}` became `{}`", source, markdown
            );
            prop_assert!(
                !markdown.contains("eq") && !markdown.contains("##"),
                "`{}` keeps a role span: `{}`", source, markdown
            );
        }
    }

    #[test]
    fn hashes_in_urls_stay_as_they_are_and_replaced_text_is_refused() {
        assert_eq!(
            markdown("see https://a.b/c#e[the -- page] or https://a.b/x-y##z."),
            "see [the — page](https://a.b/c#e) or <https://a.b/x-y##z>."
        );
        for text in [
            "https://a.b/c--d",
            "https://a.b/c--d#e[the page]",
            "at https://a.b/-...",
            "https://a.b/(C)",
            "https://a.b/a->b",
        ] {
            assert_eq!(
                convert(text),
                Err(Unsupported::Markup(REPLACED_IN_A_URL)),
                "{text}: Asciidoctor replaces the text before it reads the URL"
            );
        }
    }

    #[test]
    fn double_hyphens_become_em_dashes_between_words_and_spaces() {
        assert_eq!(markdown("a -- b"), "a — b");
        assert_eq!(
            markdown("the parameters --\nno substitution"),
            "the parameters —\nno substitution"
        );
        assert_eq!(markdown("-- at the start"), "— at the start");
        assert_eq!(markdown("at the end --"), "at the end —");
        assert_eq!(markdown("word--word"), "word—word");
        assert_eq!(markdown("a --b, a-- b and ---"), "a --b, a-- b and ---");
        assert_eq!(markdown("an escaped \\-- dash"), "an escaped -- dash");
    }

    #[test]
    fn double_hyphens_in_code_are_refused_and_stay_as_they_are_in_formulas() {
        for text in ["run `a -- b`", "run `x--y`", "`a --\nb`"] {
            assert_eq!(
                convert(text),
                Err(Unsupported::Markup(REPLACED_IN_CODE)),
                "{text}"
            );
        }
        assert_eq!(
            markdown("`--x` and `a--` and `a --` and `-- a`"),
            "`--x` and `a--` and `a --` and `-- a`",
            "the hyphens are between the marks of the code span"
        );
        assert_eq!(markdown("pname:x -- y"), "`x` — y");
        assert_eq!(
            markdown("latexmath:[a -- b] and `pname:x -- y`"),
            "`a -- b` and `x` — y"
        );
    }

    #[test]
    fn unknown_macros_with_brackets_are_refused() {
        for (text, name) in [
            ("press kbd:[Ctrl]", "kbd"),
            ("menu:File[Save] now", "menu"),
            ("btn:[OK]", "btn"),
            ("mailto:a@b.c[mail]", "mailto"),
            ("indexterm:[x]", "indexterm"),
        ] {
            assert_eq!(
                convert(text),
                Err(Unsupported::UnknownMacro(name.to_string())),
                "{text}"
            );
        }
        assert_eq!(
            markdown("pname:pData[i] and note: [x]"),
            "`pData`\\[i\\] and note: \\[x\\]"
        );
        assert_eq!(markdown("a:b [c]"), "a:b \\[c\\]");
    }

    #[test]
    fn constructs_without_a_markdown_form_are_refused() {
        assert_eq!(
            convert("text footnote:[more]"),
            Err(Unsupported::Macro("footnote".to_string()))
        );
        assert_eq!(
            convert("see <<a,b"),
            Err(Unsupported::Unterminated("cross reference"))
        );
    }

    const QUOTE_SUBS_OF_ASCIIDOCTOR: [(Quote, &str); 12] = [
        (Quote::Strong, r"\\?(?:\[([^\]]+)\])?\*\*(#{CC_ALL}+?)\*\*"),
        (
            Quote::Strong,
            r"(^|[^#{CC_WORD};:}])(?:\[([^\]]+)\])?\*(\S|\S#{CC_ALL}*?\S)\*(?!#{CG_WORD})",
        ),
        (
            Quote::Double,
            r##"(^|[^#{CC_WORD};:}])(?:\[([^\]]+)\])?"`(\S|\S#{CC_ALL}*?\S)`"(?!#{CG_WORD})"##,
        ),
        (
            Quote::Single,
            r"(^|[^#{CC_WORD};:`}])(?:\[([^\]]+)\])?'`(\S|\S#{CC_ALL}*?\S)`'(?!#{CG_WORD})",
        ),
        (Quote::Monospace, r"\\?(?:\[([^\]]+)\])?``(#{CC_ALL}+?)``"),
        (
            Quote::Monospace,
            r##"(^|[^#{CC_WORD};:"'`}])(?:\[([^\]]+)\])?`(\S|\S#{CC_ALL}*?\S)`(?![#{CC_WORD}"'`])"##,
        ),
        (Quote::Emphasis, r"\\?(?:\[([^\]]+)\])?__(#{CC_ALL}+?)__"),
        (
            Quote::Emphasis,
            r"(^|[^#{CC_WORD};:}])(?:\[([^\]]+)\])?_(\S|\S#{CC_ALL}*?\S)_(?!#{CG_WORD})",
        ),
        (Quote::Mark, r"\\?(?:\[([^\]]+)\])?##(#{CC_ALL}+?)##"),
        (
            Quote::Mark,
            r"(^|[^#{CC_WORD}&;:}])(?:\[([^\]]+)\])?#(\S|\S#{CC_ALL}*?\S)#(?!#{CG_WORD})",
        ),
        (Quote::Superscript, r"\\?(?:\[([^\]]+)\])?\^(\S+?)\^"),
        (Quote::Subscript, r"\\?(?:\[([^\]]+)\])?~(\S+?)~"),
    ];

    fn pattern_of_ruby(source: &str) -> regex::Regex {
        let (body, after) = match source.rsplit_once("(?") {
            Some((body, ahead)) if ahead.starts_with(['!', '=']) => {
                let class = ahead[1..]
                    .strip_suffix(')')
                    .expect("the end of a lookahead");
                let negated = ahead.starts_with('!');
                let after = match (negated, class.strip_prefix('[')) {
                    (true, Some(set)) => format!(r"(?P<after>\z|[^{set})"),
                    (true, None) => format!(r"(?P<after>\z|[^{class}])"),
                    (false, _) => format!("(?P<after>{class})"),
                };
                (body, after)
            }
            _ => (source, String::new()),
        };
        let pattern = format!("(?ms){body}{after}")
            .replace("#{CC_ALL}", ".")
            .replace("#{CC_WORD}", r"\w")
            .replace("#{CG_WORD}", r"\w")
            .replace("#{CG_ALNUM}", r"[\p{Alphabetic}\p{Nd}]")
            .replace("#{CG_ALPHA}", r"\p{Alphabetic}")
            .replace(r"\S", r"[^ \t\n\r\x0b\x0c]");
        regex::Regex::new(&pattern).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn substituted(
        text: &str,
        pattern: &regex::Regex,
        mut replacement: impl FnMut(&regex::Captures<'_>, &str) -> Converted,
    ) -> Converted {
        let mut out = String::with_capacity(text.len());
        let (mut copied, mut from) = (0, 0);
        while let Some(found) = pattern.captures_at(text, from) {
            let whole = found.get(0).expect("the whole match");
            let end = found
                .name("after")
                .map_or(whole.end(), |after| after.start());
            assert!(end > whole.start(), "{pattern} matches nothing in {text:?}");
            out.push_str(&text[copied..whole.start()]);
            out.push_str(&replacement(&found, &text[whole.start()..end])?);
            (copied, from) = (end, end);
        }
        out.push_str(&text[copied..]);
        Ok(out)
    }

    fn with_special_characters(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    fn without_special_characters(text: &str) -> String {
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&")
    }

    fn quoted_by_the_patterns(text: &str) -> Converted {
        static PATTERNS: std::sync::OnceLock<Vec<regex::Regex>> = std::sync::OnceLock::new();
        let patterns = PATTERNS.get_or_init(|| {
            let sources = QUOTE_SUBS_OF_ASCIIDOCTOR.iter();
            sources.map(|(_, source)| pattern_of_ruby(source)).collect()
        });
        let is_space = |c: char| " \t\n\r\x0b\x0c".contains(c);
        let mut text = with_special_characters(text);
        for ((quote, source), pattern) in QUOTE_SUBS_OF_ASCIIDOCTOR.iter().zip(patterns) {
            let constrained = source.starts_with("(^|");
            text = substituted(&text, pattern, |found, matched| {
                let group = |index: usize| found.get(index).map(|group| group.as_str());
                let (prefix, role, content) = match constrained {
                    true => (group(1).unwrap_or_default(), group(2), group(3)),
                    false => ("", group(1), group(2)),
                };
                let content = content.expect("the quoted text");
                let unreadable = match (quote, constrained, role.is_some()) {
                    _ if matched.starts_with('\\') => Some(Unsupported::EscapedSpan),
                    (Quote::Mark, _, false) => Some(Unsupported::Markup(HIGHLIGHT)),
                    (Quote::Mark, _, true) => None,
                    (_, _, true) => Some(Unsupported::Markup(ROLE)),
                    (Quote::Monospace, false, _) => Some(Unsupported::Markup(DOUBLE_BACKTICKS)),
                    (Quote::Strong | Quote::Emphasis, false, _)
                        if content.starts_with(is_space) || content.ends_with(is_space) =>
                    {
                        Some(Unsupported::Markup(SPACE_IN_QUOTE))
                    }
                    _ => None,
                };
                if let Some(unreadable) = unreadable {
                    return Err(unreadable);
                }
                Ok(match quote {
                    Quote::Double | Quote::Single => {
                        format!("{prefix}&{};{content}&{};", quote.open(), quote.close())
                    }
                    _ => format!("{prefix}{}{content}{}", quote.open(), quote.close()),
                })
            })?;
        }
        for quote in [Quote::Double, Quote::Single] {
            for mark in [quote.open(), quote.close()] {
                text = text.replace(&format!("&{mark};"), &mark.to_string());
            }
        }
        let mut open = Vec::new();
        for c in text.chars() {
            if let Some(quote) = Quote::opened_by(c) {
                open.push(quote);
            } else if let Some(quote) = QUOTES.into_iter().find(|quote| quote.close() == c)
                && open.pop() != Some(quote)
            {
                return Err(Unsupported::Markup(OVERLAP));
            }
        }
        Ok(without_special_characters(&text))
    }

    fn every_text_of(alphabet: &[char], longest: usize) -> Vec<String> {
        let mut texts = vec![String::new()];
        let mut last = texts.clone();
        for _ in 0..longest {
            last = last
                .iter()
                .flat_map(|text| alphabet.iter().map(move |c| format!("{text}{c}")))
                .collect();
            texts.extend(last.iter().cloned());
        }
        texts
    }

    #[test]
    fn quotes_are_what_the_patterns_of_asciidoctor_match() {
        for alphabet in [
            ['a', ' ', '*', '_', ';', '[', ']', '\\'],
            ['a', ' ', '`', '"', '\'', ':', '<', '}'],
            ['a', ' ', '#', '^', '~', '[', ']', '&'],
            ['a', '\n', '*', '`', '_', '#', '>', '\\'],
            ['a', ' ', '*', '_', '²', 'Ⓐ', '\u{301}', '‿'],
            ['a', ' ', '`', '#', '^', '\u{200D}', '٣', '½'],
        ] {
            for text in every_text_of(&alphabet, 5) {
                assert_eq!(quoted(&text), quoted_by_the_patterns(&text), "{text:?}");
            }
        }
    }

    const REPLACEMENTS_OF_ASCIIDOCTOR: [&str; 13] = [
        r"\\?\(C\)",
        r"\\?\(R\)",
        r"\\?\(TM\)",
        r"(?: |\n|^|\\)--(?: |\n|$)",
        r"(#{CG_WORD})\\?--(?=#{CG_WORD})",
        r"\\?\.\.\.",
        r"\\?`'",
        r"(#{CG_ALNUM})\\?'(?=#{CG_ALPHA})",
        r"\\?-&gt;",
        r"\\?=&gt;",
        r"\\?&lt;-",
        r"\\?&lt;=",
        r"\\?(&)amp;((?:[a-zA-Z][a-zA-Z]+\d{0,2}|#\d\d\d{0,4}|#x[\da-fA-F][\da-fA-F][\da-fA-F]{0,3});)",
    ];

    fn replaced_by_the_patterns(text: &str) -> Converted {
        static PATTERNS: std::sync::OnceLock<Vec<regex::Regex>> = std::sync::OnceLock::new();
        let patterns = PATTERNS.get_or_init(|| {
            let sources = REPLACEMENTS_OF_ASCIIDOCTOR.iter();
            sources
                .map(|source| pattern_of_ruby(&source.replace("[#{", "[").replace("}]", "]")))
                .collect()
        });
        let symbols = [
            "©", "®", "™", "—", "—", "…", "’", "'", "→", "⇒", "←", "⇐", "&",
        ];
        let mut text = with_special_characters(text);
        for (index, (pattern, symbol)) in patterns.iter().zip(symbols).enumerate() {
            text = substituted(&text, pattern, |found, matched| {
                let dash = index == 3 || index == 4;
                let after_a_less_than =
                    text[..found.get(0).expect("the match").start()].ends_with("&lt;");
                Ok(match (matched.contains('\\'), index) {
                    (true, _) if !dash || index == 3 && after_a_less_than => {
                        return Err(Unsupported::Markup(BACKSLASH));
                    }
                    (true, _) => matched.replace('\\', ""),
                    (false, 3) => matched.replace("--", symbol),
                    (false, 4 | 7) => format!("{}{symbol}", &found[1]),
                    (false, 12) => format!("&{}", &found[2]),
                    (false, _) => symbol.to_string(),
                })
            })?;
        }
        if text.contains('\\') {
            return Err(Unsupported::Markup(BACKSLASH));
        }
        Ok(escape(&without_special_characters(&text)))
    }

    #[test]
    fn the_patterns_of_asciidoctor_under_test_compile_with_their_classes() {
        let dash = pattern_of_ruby(REPLACEMENTS_OF_ASCIIDOCTOR[4]);
        assert_eq!(dash.as_str(), r"(?ms)(\w)\\?--(?P<after>\w)");
        let strong = pattern_of_ruby(QUOTE_SUBS_OF_ASCIIDOCTOR[1].1);
        assert_eq!(
            strong.as_str(),
            r"(?ms)(^|[^\w;:}])(?:\[([^\]]+)\])?\*([^ \t\n\r\x0b\x0c]|[^ \t\n\r\x0b\x0c].*?[^ \t\n\r\x0b\x0c])\*(?P<after>\z|[^\w])"
        );
        let monospace = pattern_of_ruby(QUOTE_SUBS_OF_ASCIIDOCTOR[5].1);
        assert!(monospace.as_str().ends_with(r#"`(?P<after>\z|[^\w"'`])"#));
    }

    #[test]
    fn replacements_are_what_the_patterns_of_asciidoctor_replace() {
        let cross_reference = regex::Regex::new(r"<<[\w#/.:{]").expect("a pattern");
        let mut compared = 0;
        for (alphabet, longest) in [
            (&['a', ' ', '-', '\n', '\\', '<', '>'][..], 6),
            (&['a', ' ', '.', '=', '<', '>', '-'][..], 6),
            (&['(', 'C', 'R', 'T', 'M', ')', 'a', '\\'][..], 5),
            (&['a', '1', '\'', '`', ' ', '\\', '-'][..], 6),
            (&['a', ' ', '-', '²', '\u{301}', '‿', '٣'][..], 6),
            (&['a', '\'', 'é', '²', '٣', '\u{301}', ' '][..], 5),
        ] {
            for text in every_text_of(alphabet, longest) {
                let read_otherwise = quoted(&text).as_deref() != Ok(text.as_str())
                    || cross_reference.is_match(&text)
                    || text.contains(" +\n");
                if read_otherwise {
                    continue;
                }
                compared += 1;
                assert_eq!(convert(&text), replaced_by_the_patterns(&text), "{text:?}");
            }
        }
        assert!(compared > 400_000, "{compared}");
    }

    #[test]
    fn replacements_become_the_characters_that_asciidoctor_prints() {
        assert_eq!(
            markdown("(C) (R) (TM) and wait... and a....b"),
            "© ® ™ and wait… and a….b"
        );
        assert_eq!(
            markdown("x a->b and a => b and a <- b and a <= b"),
            "x a→b and a ⇒ b and a ← b and a ⇐ b"
        );
        assert_eq!(
            markdown("a <-> b and a <=> b and a --> b"),
            "a \\<→ b and a \\<⇒ b and a -→ b",
            "the arrows to the right are replaced before the ones to the left"
        );
        assert_eq!(markdown("the `'x and x`'s"), "the ’x and x’s");
        assert_eq!(
            markdown("Olaf's and the device's"),
            "Olaf's and the device's",
            "an apostrophe in a word stays the character that the source has"
        );
        assert_eq!(
            markdown("a -- b -- c and a -- -- b"),
            "a — b — c and a — -- b",
            "the space after a dash is not the space before another one"
        );
        assert_eq!(
            markdown("a --\n-- b and \\-- -- c"),
            "a —\n— b and -- -- c",
            "Asciidoctor drops the line break next to a dash and writes thin spaces around it; \
             the bindings keep the spaces and line breaks of the source"
        );
        assert_eq!(markdown("word--word--word"), "word—word—word");
        assert_eq!(markdown("*a->b* and [eq]#a...b#"), "**a→b** and a…b");
        assert_eq!(markdown("pname:a->b and pname:a...b"), "`a->b` and `a`…b");
    }

    #[test]
    fn text_that_asciidoctor_replaces_is_refused_in_a_code_span() {
        for text in ["`a->b`", "`...`", "`(C)`", "`a<=b`", "`a => b`", "`a <- b`"] {
            assert_eq!(
                convert(text),
                Err(Unsupported::Markup(REPLACED_IN_CODE)),
                "{text}"
            );
        }
        assert_eq!(
            markdown("`a-b` and `a.b` and `a<b`"),
            "`a-b` and `a.b` and `a<b`"
        );
    }

    #[test]
    fn a_backslash_outside_a_formula_is_refused() {
        for text in [
            "a \\b",
            "\\[x\\]",
            "x \\--y",
            "\\(C)",
            "\\...",
            "\\->",
            "it\\'s",
            "\\{times}",
            "\\<<a,b>>",
            "`a\\b`",
            "*a\\b*",
            "\\https://a.b/c",
            "a <\\-- x",
        ] {
            assert_eq!(convert(text), Err(Unsupported::Markup(BACKSLASH)), "{text}");
        }
        assert_eq!(
            markdown("an escaped \\-- dash, a\\--b and the end \\--"),
            "an escaped -- dash, a--b and the end --"
        );
        assert_eq!(
            markdown("latexmath:[\\alpha] and +a\\b+"),
            "`\\alpha` and a\\\\b"
        );
    }

    #[test]
    fn a_constrained_quote_does_not_open_where_asciidoctor_does_not_open_it() {
        assert_eq!(
            markdown("x:*a* y;*a* z}*a* w*a* <*a* (*a*)"),
            "x:\\*a\\* y;\\*a\\* z}\\*a\\* w\\*a\\* \\<\\*a\\* (**a**)"
        );
        assert_eq!(
            markdown("x:_a_ y;_a_ z}_a_ w_a_ <_a_ (_a_)"),
            "x:\\_a\\_ y;\\_a\\_ z}\\_a\\_ w_a\\_ \\<\\_a\\_ (_a_)"
        );
        assert_eq!(
            markdown("x:`a` y;`a` z}`a` w`a` <`a` (`a`)"),
            "x:\\`a\\` y;\\`a\\` z}\\`a\\` w\\`a\\` \\<\\`a\\` (`a`)"
        );
        assert_eq!(
            markdown("<*a*> and >*a* and &*a*"),
            "\\<\\*a\\*\\> and \\>\\*a\\* and &\\*a\\*"
        );
        assert_eq!(
            markdown("{times}*a* and {times} *a*"),
            "×\\*a\\* and × **a**",
            "a quote is read before an attribute reference is replaced"
        );
        assert_eq!(
            markdown("*a {times}* and [eq]#a {times}#"),
            "**a ×** and a ×"
        );
        assert_eq!(
            markdown("ptext:*Src* and code:_x and etext:*_BIT"),
            "`*Src*` and `_x` and `*_BIT`"
        );
    }

    #[test]
    fn quotes_are_read_in_the_order_of_asciidoctor() {
        assert_eq!(markdown("_*b*_ and *_b_*"), "_\\*b\\*_ and **_b_**");
        assert_eq!(markdown("*a*`b` and `a`*b*"), "**a**`b` and `a`**b**");
        assert_eq!(markdown("_a_`b`"), "_a_\\`b\\`");
        assert_eq!(markdown("*`a`*"), "**`a`**");
        for text in ["`*a*`", "`a *b* c`", "`a _b_ c`", "`VK_X__{ibit}__BIT`"] {
            assert_eq!(
                convert(text),
                Err(Unsupported::Markup(QUOTE_IN_CODE)),
                "{text}: Markdown has no code span with markup in it"
            );
        }
        assert_eq!(
            markdown("`f~min~` and `a^2^`"),
            "f<sub>min</sub> and a<sup>2</sup>",
            "a subscript or superscript in a code span keeps its tags and loses the code font"
        );
        assert_eq!(
            markdown("__a__ and a__b__c and a**b**c"),
            "_a_ and a*b*c and a**b**c",
            "emphasis in a word is written with stars, which Markdown reads in a word"
        );
        assert_eq!(
            markdown("a^2^ and a~2~ and a^^b^"),
            "a<sup>2</sup> and a<sub>2</sub> and a<sup>^b</sup>"
        );
        assert_eq!(
            markdown("\"`a`\" and '`a`' and x\"`a`\""),
            "“a” and ‘a’ and x\"\\`a\\`\""
        );
        assert_eq!(markdown("[[x]]*b* and a[i]*b*"), "**b** and a\\[i\\]**b**");
        assert_eq!(markdown("[big red]#x# and [.big]##a##b"), "x and ab");
        for text in [
            "*a _b* c_",
            "_a *b_ c*",
            "<<a,*b>> c*",
            "https://a.b/c[*d] e*",
        ] {
            assert_eq!(convert(text), Err(Unsupported::Markup(OVERLAP)), "{text}");
        }
    }

    #[test]
    fn quotes_without_a_markdown_form_are_refused() {
        for (text, markup) in [
            ("a #b# c", HIGHLIGHT),
            ("a ##b## c", HIGHLIGHT),
            ("x[eq]#a#", HIGHLIGHT),
            ("[]#x#", HIGHLIGHT),
            ("``a``", DOUBLE_BACKTICKS),
            ("a``b``c", DOUBLE_BACKTICKS),
            ("[x]`a`", ROLE),
            ("[x]*a*", ROLE),
            ("[x]**a**", ROLE),
            ("[x]_a_", ROLE),
            ("[x]^a^", ROLE),
            ("[x]~a~", ROLE),
            ("[x]\"`a`\"", ROLE),
            ("[a[b]**x**", ROLE),
            ("a \u{E000} b", RESERVED),
            ("https://a.b/_x_/", QUOTE_IN_TARGET),
            ("https://a.b/+x+", QUOTE_IN_TARGET),
            ("<<a *b*>>", QUOTE_IN_TARGET),
        ] {
            assert_eq!(convert(text), Err(Unsupported::Markup(markup)), "{text}");
        }
        assert_eq!(
            convert("https://a.b/###"),
            Err(Unsupported::Markup(HIGHLIGHT))
        );
    }

    #[test]
    fn a_formula_is_no_word_character_for_the_replacements() {
        assert_eq!(
            markdown("a--latexmath:[x] and latexmath:[x]--a and a -- latexmath:[x]"),
            "a--`x` and `x`--a and a — `x`"
        );
        assert_eq!(
            markdown("a_latexmath:[x] and xlatexmath:[y]"),
            "a\\_`x` and x`y`",
            "a formula needs no word boundary"
        );
        assert_eq!(
            convert("a\\--latexmath:[x]"),
            Err(Unsupported::Markup(BACKSLASH)),
            "Asciidoctor keeps the backslash"
        );
    }

    #[test]
    fn emphasis_that_markdown_does_not_read_with_its_marks_is_written_with_html_tags() {
        assert_eq!(
            markdown("a__(b)__c and a**(b)**c and a__b__c and (_(b)_) and *a* and a**b**c"),
            "a<em>(b)</em>c and a<strong>(b)</strong>c and a*b*c and (_(b)_) and **a** and a**b**c"
        );
        assert_eq!(
            markdown("a__(b__c and a__b)__c"),
            "a<em>(b</em>c and a<em>b)</em>c",
            "one edge that Markdown does not read is enough"
        );
    }

    #[test]
    fn emphasis_is_delimited_by_what_is_written_next_to_it() {
        assert_eq!(
            markdown("[eq]##x##_a_ and **(b)**+x+ and *(c)*[eq]##x##"),
            "x*a* and <strong>(b)</strong>x and <strong>(c)</strong>x",
            "the text of a role span or a passthrough is written next to the marks"
        );
        assert_eq!(
            markdown("[eq]##x__(a)__## and [eq]##__(a)__x##"),
            "x<em>(a)</em> and <em>(a)</em>x",
            "the edges of a role span are text"
        );
        assert_eq!(
            markdown("*a*`c` and `c`*(a)*"),
            "**a**`c` and `c`**(a)**",
            "a code span next to the marks is written with its backticks"
        );
    }

    #[test]
    fn a_formula_or_a_passthrough_in_an_attribute_value_is_refused_or_text() {
        for text in [
            "a {formula} b",
            "a {formula-with-substitutions} b",
            "a {quoted-passthrough} b",
            "a {quoted-twice} b",
        ] {
            assert_eq!(
                convert(text),
                Err(Unsupported::Markup(PASSTHROUGH_IN_A_VALUE)),
                "{text}: Asciidoctor takes formulas and passthroughs out before it replaces the references"
            );
        }
        assert_eq!(
            markdown("a {plain-passthrough} b and {no-formula}"),
            "a +x+ b and stem: and latexmath:x y\\[z\\]",
            "a plain value is text, and its plus signs stay"
        );
    }

    #[test]
    fn a_word_character_is_one_of_the_class_that_asciidoctor_reads() {
        assert_eq!(markdown("x²*a* and x½_a_"), "x²**a** and x½*a*");
        for text in ["a\u{301}*b*", "a‿*b*", "a\u{200D}*b*", "٣*b*", "Ⓐ*b*"] {
            assert_eq!(markdown(text), text.replace('*', "\\*"), "{text}");
        }
        assert_eq!(markdown("x²--y and a‿--b"), "x²--y and a‿—b");
    }

    #[test]
    fn an_arrow_takes_the_first_mark_of_the_end_of_a_cross_reference() {
        assert_eq!(markdown("<<a,b->> c"), "\\<\\<a,b→\\> c");
        assert_eq!(markdown("<<a-->>"), "\\<\\<a-→\\>");
        assert_eq!(markdown("<<a=>>"), "\\<\\<a⇒\\>");
        assert_eq!(
            convert("<<a,b->> c>>"),
            Err(Unsupported::Markup(ARROW_IN_REFERENCE)),
            "Asciidoctor reads `<<a,b→> c>>` as a cross-reference"
        );
    }

    #[test]
    fn a_double_quote_ends_in_an_entity_for_the_quotes_after_it() {
        assert_eq!(
            markdown("x \"`a`\"`c` and \"`a`\"*b*"),
            "x “a”\\`c\\` and “a”**b**",
            "the code is not opened after the entity that ends “a”, and `*` is read before `\"`"
        );
        assert_eq!(markdown("\"`a`\"#b# c"), "“a”#b# c");
    }

    #[test]
    fn a_cross_reference_starts_with_a_character_of_a_name() {
        assert_eq!(
            markdown("<< clears-values >> and <<-x>> and << a, b >>"),
            "\\<\\< clears-values \\>\\> and \\<←x\\>\\> and \\<\\< a, b \\>\\>"
        );
        assert_eq!(markdown("<<clears-values,  the values >>"), "the values");
        assert_eq!(
            markdown("<<clears-values >>"),
            "[\\[clears-values \\]](https://example.org/spec.html#clears-values )",
            "the name of the anchor is not trimmed"
        );
        assert_eq!(markdown("<<nowhere , b>>"), "b");
    }

    #[test]
    fn a_passthrough_opens_where_asciidoctor_opens_one() {
        assert_eq!(markdown(";+x+ and :+x+ and (+x+)"), ";+x+ and :+x+ and (x)");
        assert_eq!(markdown("é+x+ and _+x+_"), "é+x+ and _+x+_");
        assert_eq!(
            markdown("+{times}+ and +*a*+ and `+*a*+`"),
            "{times} and \\*a\\* and `*a*`"
        );
        assert_eq!(markdown("+x+é and +x+_"), "+x+é and +x+\\_");
        for text in ["a ++b", "a $$b", "i++ and j+", "a + +b"] {
            assert_eq!(markdown(text), text, "{text}");
        }
        for text in [
            "`i++` and `j++`",
            "C++ and i++",
            "a ++b++ c",
            "a ++++ c",
            "a +++b+++ c",
            "a $$b$$ c",
            "latexmath:[a++b++c]",
        ] {
            assert_eq!(convert(text), Err(Unsupported::Passthrough), "{text}");
        }
        for text in ["a [x]+b+ c", "([x]+b+)", "[x]+b+", "[[x]+b+", "([a[b]+x+"] {
            assert_eq!(convert(text), Err(Unsupported::Markup(ROLE)), "{text}");
        }
        assert_eq!(
            markdown("a[x]+b+ c and :[x]+b+"),
            "a\\[x\\]b c and :\\[x\\]b"
        );
    }

    fn passed_through_by_the_pattern(text: &str) -> Converted {
        static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let pattern = PATTERN.get_or_init(|| {
            pattern_of_ruby(
                r"(^|[^#{CC_WORD};:\\])(?:\[([^\]]+)\])?\+(\S|\S#{CC_ALL}*?\S)\+(?!#{CG_WORD})",
            )
        });
        let twice = |mark: &str| text.match_indices(mark).nth(1).is_some();
        if twice("++") || twice("$$") {
            return Err(Unsupported::Passthrough);
        }
        substituted(text, pattern, |found, _| match found.get(2) {
            Some(_) => Err(Unsupported::Markup(ROLE)),
            None => Ok(format!(
                "{}{}{}{}",
                &found[1], PASSTHROUGH.0, &found[3], PASSTHROUGH.1
            )),
        })
    }

    #[test]
    fn passthroughs_are_what_the_pattern_of_asciidoctor_matches() {
        let texts = every_text_of(&['a', ' ', '+', ';', '[', ']', '\n', '\\'], 6)
            .into_iter()
            .chain(every_text_of(&['a', ' ', '+', '²', 'Ⓐ', '‿', 'é'], 6));
        for text in texts {
            let read = units(&text).map(|units| {
                units
                    .iter()
                    .map(|unit| match unit {
                        Unit::Char(c) => c.to_string(),
                        Unit::Hidden(hidden) => hidden.clone(),
                        _ => unreachable!("no quotes before the quotes are read"),
                    })
                    .collect::<String>()
            });
            assert_eq!(read, passed_through_by_the_pattern(&text), "{text:?}");
        }
        for text in ["\\+a+", "a \\[x]+a+", "[x-]+a+", "[b x-]+a+", "[x-]`a`"] {
            assert!(
                matches!(convert(text), Err(Unsupported::Markup(BACKSLASH | ROLE))),
                "{text}: the pattern under test leaves out the branches of `InlinePassRx` for an \
                 escaped attribute list or plus and for the `x-` attribute lists, which the \
                 regex crate cannot express; the converter refuses every backslash outside a \
                 formula and every attribute list before a passthrough or a quote"
            );
        }
    }

    #[test]
    fn the_marks_of_the_quotes_and_the_passthroughs_are_the_reserved_characters() {
        let mut marks = QUOTES
            .iter()
            .flat_map(|quote| [quote.open(), quote.close()])
            .chain([PASSTHROUGH.0, PASSTHROUGH.1])
            .collect::<Vec<_>>();
        marks.sort_unstable();
        let marks_of_the_output = [EMPHASIS_MARKS, STRONG_MARKS];
        marks.extend(
            marks_of_the_output
                .iter()
                .flat_map(|marks| [marks.0, marks.1]),
        );
        marks.sort_unstable();
        assert_eq!(marks, ('\u{E000}'..='\u{E015}').collect::<Vec<_>>());
        assert!(marks.into_iter().all(is_reserved));
        assert!(!is_reserved('\u{D7FF}') && !is_reserved('\u{E016}'));
    }

    #[test]
    fn a_formula_is_one_piece_for_the_quotes_around_it() {
        assert_eq!(
            markdown("_a_latexmath:[x] and *latexmath:[x]* and latexmath:[a_b_c]"),
            "_a_`x` and **`x`** and `a_b_c`"
        );
        assert_eq!(
            convert("[latexmath:[x]#a#"),
            Err(Unsupported::Markup(HIGHLIGHT)),
            "the `]` of the formula ends no role"
        );
    }

    #[test]
    fn an_underscore_that_markdown_could_read_as_emphasis_is_escaped() {
        for (text, expected) in [
            ("a_b and VK_X", "a_b and VK_X"),
            ("_a", "\\_a"),
            ("a_", "a\\_"),
            ("a _ b", "a \\_ b"),
            ("+_a_+", "\\_a\\_"),
            ("x:_a_", "x:\\_a\\_"),
            ("`a_` and `+_a_+`", "`a_` and `_a_`"),
        ] {
            assert_eq!(markdown(text), expected, "{text}");
        }
    }

    #[test]
    fn the_dumped_texts_have_none_of_the_forms_that_the_converter_replaces_or_refuses() {
        RECORDED.set(Some(Vec::new()));
        crate::generate(
            vulkan_registry::Registry::get(),
            vulkan_registry::Docs::get(),
        );
        let texts = RECORDED.take().expect("the recorded texts");
        assert!(texts.len() > 15_000, "{}", texts.len());
        let stem = regex::Regex::new(
            r"(?s)\\?(stem|(?:latex|ascii)math):([a-z]+(?:,[a-z-]+)*)?\[(.*?[^\\])\]",
        )
        .expect("InlineStemMacroRx");
        let passthrough = pattern_of_ruby(
            r"(^|[^#{CC_WORD};:\\])(?:\[([^\]]+)\])?\+(\S|\S#{CC_ALL}*?\S)\+(?!#{CG_WORD})",
        );
        let cross_reference = regex::Regex::new(r"(?s)<<([\w#/.:{].*?)>>").expect("a pattern");
        let member_path =
            regex::Regex::new(r"\b(?:pname|ptext):[\w*]+(?:(?:\.|->)[\w*]+)*").expect("a pattern");
        let opened_after = QUOTE_SUBS_OF_ASCIIDOCTOR
            .iter()
            .filter(|(_, source)| source.starts_with("(^|"))
            .map(|(_, source)| {
                pattern_of_ruby(&source.replacen(";:", "", 1).replacen("}]", "]", 1))
            })
            .collect::<Vec<_>>();
        let replacements = REPLACEMENTS_OF_ASCIIDOCTOR
            .iter()
            .map(|source| pattern_of_ruby(&source.replace("[#{", "[").replace("}]", "]")))
            .collect::<Vec<_>>();
        let mut counts = BTreeMap::<&str, usize>::new();
        let mut replaced = vec![0; replacements.len()];
        let mut unreadable = Vec::new();
        let mut passed_through_in_a_formula = Vec::new();
        for text in &texts {
            let spans = stem
                .find_iter(text)
                .map(|formula| formula.range())
                .collect::<Vec<_>>();
            let in_a_formula = passthrough
                .captures_iter(text)
                .filter(|found| {
                    let plus = found.get(3).expect("the content").start() - 1;
                    spans.iter().any(|span| span.contains(&plus))
                })
                .count();
            if in_a_formula > 0 {
                passed_through_in_a_formula.push(text.as_str());
            }
            let mut formulas = 0;
            let masked = stem.replace_all(text, |found: &regex::Captures<'_>| {
                let formula = found[3].replace("\\]", "");
                if formula.matches('[').count() != formula.matches(']').count() {
                    formulas += 1;
                }
                "\u{96}0\u{97}"
            });
            *counts
                .entry("a formula with a bracket that Asciidoctor reads as its end")
                .or_default() += formulas;
            let mut roles = 0;
            let masked = substituted(&masked, &passthrough, |found, _| {
                roles += usize::from(found.get(2).is_some());
                Ok(format!("{}\u{96}0\u{97}", &found[1]))
            })
            .expect("a passthrough is replaced");
            *counts.entry("a passthrough with a role").or_default() += roles;
            if let Err(error) = quoted_by_the_patterns(&masked) {
                unreadable.push(format!("{error:?}: {text}"));
            }
            for (form, found) in [
                (
                    "a backslash outside a formula",
                    masked.matches('\\').count(),
                ),
                (
                    "`++` or `$$`",
                    masked.matches("++").count() + masked.matches("$$").count(),
                ),
                (
                    "a reserved character",
                    masked.chars().filter(|c| is_reserved(*c)).count(),
                ),
                (
                    "`<<` that starts no cross-reference",
                    masked.matches("<<").count() - cross_reference.find_iter(&masked).count(),
                ),
                (
                    "an arrow outside the member path of `pname:` or `ptext:`",
                    masked.matches("->").count()
                        - member_path
                            .find_iter(&masked)
                            .map(|path| path.as_str().matches("->").count())
                            .sum::<usize>(),
                ),
            ] {
                *counts.entry(form).or_default() += found;
            }
            for pattern in &opened_after {
                let found = pattern
                    .captures_iter(&masked)
                    .filter(|found| {
                        let before = &masked[..found.get(1).expect("the prefix").start()];
                        let after_a_macro = SPEC_MACROS.iter().any(|(name, _, _)| {
                            before
                                .strip_suffix(name)
                                .is_some_and(|before| !before.ends_with(is_any_word))
                        });
                        matches!(&found[1], ";" | "}") || &found[1] == ":" && !after_a_macro
                    })
                    .count();
                *counts
                    .entry(
                        "a constrained quote right after `;`, `}` or a `:` that ends no macro name",
                    )
                    .or_default() += found;
            }
            let special = with_special_characters(&masked);
            for (count, pattern) in replaced.iter_mut().zip(&replacements) {
                *count += pattern.find_iter(&special).count();
            }
        }
        assert_eq!(
            unreadable,
            Vec::<String>::new(),
            "quotes that the patterns of Asciidoctor read otherwise or that the converter refuses"
        );
        assert_eq!(
            passed_through_in_a_formula.len(),
            1,
            "a `+...+` in a formula is a passthrough for Asciidoctor, which takes the passthroughs \
             out first; the one formula with one is a math block of a table, which the table reader \
             passes on as a formula and which Asciidoctor does not read as inline text"
        );
        assert!(
            passed_through_in_a_formula[0].starts_with("latexmath:[\\begin{aligned} (R,G,B,A) = ("),
            "{passed_through_in_a_formula:?}"
        );
        assert_eq!(
            counts,
            BTreeMap::from([
                (
                    "a formula with a bracket that Asciidoctor reads as its end",
                    0
                ),
                ("a passthrough with a role", 0),
                ("a backslash outside a formula", 0),
                ("`++` or `$$`", 0),
                ("a reserved character", 0),
                ("`<<` that starts no cross-reference", 0),
                (
                    "an arrow outside the member path of `pname:` or `ptext:`",
                    0
                ),
                (
                    "a constrained quote right after `;`, `}` or a `:` that ends no macro name",
                    0
                ),
            ])
        );
        assert_eq!(
            REPLACEMENTS_OF_ASCIIDOCTOR
                .iter()
                .copied()
                .zip(replaced)
                .collect::<Vec<_>>(),
            REPLACEMENTS_OF_ASCIIDOCTOR
                .iter()
                .copied()
                .zip(crate::test_support::as_of_the_registry(&[
                    (363, [0, 0, 0, 1, 0, 0, 0, 252, 9, 0, 0, 0, 0]),
                    (369, [0, 0, 0, 1, 0, 0, 0, 252, 10, 0, 0, 0, 0]),
                ]))
                .collect::<Vec<_>>(),
            "the replacements that Asciidoctor makes in the dumped texts: one dash between spaces, \
             which the bindings print as an em dash, the apostrophes in a word, which the bindings \
             keep, and the arrows in member paths, which `pname:` and `ptext:` keep"
        );
    }

    const ASCIIDOCTOR_EMPHASIS: [(&str, &str); 17] = [
        (
            "<<x,see>>",
            "-+++---+++--++++++++++++-+++---+++--++++++++++++",
        ),
        ("[[x]]z", "-+++---+++--++++++++++++-+++---+++--++++++++++++"),
        (
            "pname:a",
            "--++----++--++++++++++++--++----++--++++++++++++",
        ),
        (
            "ename:VK_TRUE",
            "--++----++--++++++++++++--++----++--++++++++++++",
        ),
        (
            "flink:vkCreateDevice",
            "--++----++--++++++++++++--++----++--++++++++++++",
        ),
        (
            "sname:VkThing",
            "--++----++--++++++++++++--++----++--++++++++++++",
        ),
        ("code:a", "--++----++--++++++++++++--++----++--++++++++++++"),
        ("must:", "--++----++--++++++++++++--++----++--++++++++++++"),
        (
            "https://a.b[l]",
            "+-++--+-++---+++++-++++++-++--+-++---+++++-+++++",
        ),
        (
            "latexmath:[x]",
            "++++--++++--++++++++++++++++--++++--++++++++++++",
        ),
        (
            "{times}",
            "-+++---+++--++++++++++++-+++---+++--++++++++++++",
        ),
        ("{ibit}", "-+++---+++--++++++++++++-+++---+++--++++++++++++"),
        ("+p+", "++++--++++--++++++++++++++++--++++--++++++++++++"),
        (
            "[eq]##r##",
            "++++--++++--++++++++++++++++--++++--++++++++++++",
        ),
        ("`c`", "++++--++++--++++++++++++++++--++++--++++++++++++"),
        (
            "\"`q`\"",
            "++++--++++--++++++++++++++++--++++--++++++++++++",
        ),
        ("^s^", "++++--++++--++++++++++++++++--++++--++++++++++++"),
    ];

    fn markdown_reads_the_marks(markdown: &str, strong: bool, content: &str) -> bool {
        let tag = if strong { "strong" } else { "em" };
        if markdown.contains(&format!("<{tag}>{content}</{tag}>")) {
            return true;
        }
        let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
        let punctuation = |c: Option<char>| {
            c.is_some_and(|c| {
                c.is_ascii_punctuation() || !(c.is_alphanumeric() || c.is_whitespace())
            })
        };
        let left = |before: Option<char>, after: Option<char>| {
            !space(after) && (!punctuation(after) || space(before) || punctuation(before))
        };
        let right = |before: Option<char>, after: Option<char>| {
            !space(before) && (!punctuation(before) || space(after) || punctuation(after))
        };
        let marks: &[&str] = if strong { &["**"] } else { &["*", "_"] };
        marks.iter().any(|mark| {
            let delimited = format!("{mark}{content}{mark}");
            let c = mark.chars().next().expect("a mark");
            markdown.match_indices(&delimited).any(|(at, _)| {
                let before = markdown[..at].chars().next_back();
                let after = markdown[at + delimited.len()..].chars().next();
                if before == Some(c) || before == Some('\\') || after == Some(c) {
                    return false;
                }
                let (first, last) = (content.chars().next(), content.chars().next_back());
                let opens = left(before, first)
                    && (c == '*' || !right(before, first) || punctuation(before));
                let closes =
                    right(last, after) && (c == '*' || !left(last, after) || punctuation(after));
                opens && closes
            })
        })
    }

    #[test]
    fn marks_are_not_written_next_to_the_same_mark() {
        assert_eq!(markdown("**a****b**"), "**a**<strong>b</strong>");
        assert_eq!(
            markdown("a__**b**__c and __**b**__ and **__b__**"),
            "a<em>**b**</em>c and _**b**_ and **_b_**",
            "Markdown would read  as one run"
        );
    }

    #[test]
    fn markdown_reads_strong_text_and_emphasis_where_asciidoctor_writes_them() {
        let (mut compared, mut refused) = (0, BTreeMap::<&str, usize>::new());
        let mut differ = Vec::new();
        for (construct, flags) in ASCIIDOCTOR_EMPHASIS {
            let mut flags = flags.chars();
            for quote in ["*", "**", "_", "__"] {
                for content in ["(a)", "a"] {
                    for separator in ["", " ", "z"] {
                        let quoted = format!("{quote}{content}{quote}");
                        for text in [
                            format!("{construct}{separator}{quoted}"),
                            format!("{quoted}{separator}{construct}"),
                        ] {
                            let asciidoctor = flags.next().expect("a flag") == '+';
                            let markdown = match convert(&text) {
                                Ok(markdown) => markdown,
                                Err(error) => {
                                    let kind = match error {
                                        Unsupported::MacroUse(_) => {
                                            "a macro of the specification in a word"
                                        }
                                        Unsupported::UnknownMacro(_) => "a URL in a word",
                                        Unsupported::Markup(form) => form,
                                        other => panic!("{text:?}: {other:?}"),
                                    };
                                    *refused.entry(kind).or_default() += 1;
                                    continue;
                                }
                            };
                            let read = markdown_reads_the_marks(
                                &markdown,
                                quote.starts_with('*'),
                                content,
                            );
                            compared += 1;
                            if read != asciidoctor {
                                differ.push(format!(
                                    "{text:?} gives {markdown:?}, Asciidoctor {asciidoctor}"
                                ));
                            }
                        }
                    }
                }
            }
        }
        assert!(
            differ.is_empty(),
            "the strong text and emphasis that Asciidoctor 2.0.26 writes next to each construct are what Markdown reads:\n{}",
            differ.join("\n")
        );
        assert_eq!(
            (compared, refused),
            (
                746,
                BTreeMap::from([
                    ("a URL in a word", 6),
                    ("a macro of the specification in a word", 60),
                    (ROLE, 4),
                ])
            ),
            "the texts compared, and those that the converter refuses"
        );
    }
}
