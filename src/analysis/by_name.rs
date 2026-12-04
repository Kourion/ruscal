//! Calls found by name in the source text.
//!
//! The semantic walks record a call only when libclang or rust-analyzer
//! resolves it. A translation unit that does not compile cleanly (a header
//! not found, flags the compilation database lacks), code in an inactive
//! `#if` block or a macro rust-analyzer cannot expand leaves calls that
//! nobody resolves. This pass reads each function body as text, finds every
//! `name(…)`, `a::b::name(…)` and `x.name(…)` in it, and matches the name
//! against the project's functions. The link step keeps a match only where
//! the semantic analysis has no call between the same two functions.
//!
//! Matching is deliberately cautious:
//! - a qualified path matches the functions whose qualified name ends with
//!   it, or that it ends with (`software::net::send` finds `net::send` in a
//!   crate called `software`);
//! - an unqualified name matches the functions of that name in the caller's
//!   own scope (its class or namespace and their parents), and otherwise a
//!   free function that is the only one of that name in the project;
//! - a member call matches a method of the caller's own class, and otherwise
//!   the only method of that name in the project.
//!
//! Unqualified and member names that the project also calls in a library
//! (`size`, `push_back`, `get`) are left alone.

use std::collections::{HashMap, HashSet};

/// One `callee(` written in a function body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// Path segments, without leading `crate`, `self`, `super` or `::`.
    pub path: Vec<String>,
    /// Written after `.` or `->`.
    pub member: bool,
    /// 1-based line and byte column of the last segment.
    pub line: u32,
    pub column: u32,
}

/// Copy of `text` with comments, string and character literals,
/// preprocessor directives and `#if 0` blocks replaced by spaces. Newlines stay, so offsets, lines and
/// columns are those of the original.
pub fn code_only(text: &str) -> Vec<u8> {
    let src = text.as_bytes();
    let mut out = src.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for b in &mut out[from..to.min(src.len())] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    };
    let mut i = 0;
    let mut line_start = true;
    while i < src.len() {
        let c = src[i];
        if c == b'\n' {
            line_start = true;
            i += 1;
            continue;
        }
        if line_start && (c == b' ' || c == b'\t') {
            i += 1;
            continue;
        }
        let at_line_start = std::mem::replace(&mut line_start, false);
        if at_line_start && c == b'#' && is_if_zero(&src[i..]) {
            let end = end_of_if_zero(src, i);
            blank(&mut out, i, end);
            i = end;
            continue;
        }
        if at_line_start
            && c == b'#'
            && !src[i..].starts_with(b"#[")
            && !src[i..].starts_with(b"#!")
        {
            // Any other directive: the code around it reads on as if the
            // line were not there.
            let mut end = memchr(src, i, b'\n');
            while end > i && end < src.len() && src[end - 1] == b'\\' {
                end = memchr(src, end + 1, b'\n');
            }
            blank(&mut out, i, end);
            i = end;
            continue;
        }
        let next = src.get(i + 1).copied().unwrap_or(0);
        if c == b'/' && next == b'/' {
            let end = memchr(src, i, b'\n');
            blank(&mut out, i, end);
            i = end;
        } else if c == b'/' && next == b'*' {
            let end = find(src, i + 2, b"*/").map_or(src.len(), |e| e + 2);
            blank(&mut out, i, end);
            i = end;
        } else if c == b'"' {
            let end = raw_string_end(src, i).unwrap_or_else(|| quoted_end(src, i, b'"'));
            blank(&mut out, i + 1, end.saturating_sub(1));
            i = end;
        } else if c == b'\'' {
            // A character literal, or a Rust lifetime / C++ digit separator.
            let end = if next == b'\\' {
                Some(quoted_end(src, i, b'\''))
            } else {
                char_literal_end(src, i)
            };
            match end {
                Some(end) => {
                    blank(&mut out, i + 1, end.saturating_sub(1));
                    i = end;
                }
                None => i += 1,
            }
        } else {
            i += 1;
        }
    }
    out
}

fn is_if_zero(line: &[u8]) -> bool {
    let rest = trim_start(&line[1..]);
    let Some(rest) = rest.strip_prefix(b"if") else {
        return false;
    };
    let rest = trim_start(rest);
    rest.first() == Some(&b'0') && !rest.get(1).is_some_and(|b| b.is_ascii_alphanumeric())
}

/// The offset after the `#else`, `#elif` or `#endif` that ends the `#if 0`
/// at `start`.
fn end_of_if_zero(src: &[u8], start: usize) -> usize {
    let mut depth = 0usize;
    let mut i = start;
    while i < src.len() {
        let line_end = memchr(src, i, b'\n');
        let line = trim_start(&src[i..line_end]);
        if let Some(directive) = line.strip_prefix(b"#") {
            let directive = trim_start(directive);
            if directive.starts_with(b"if") {
                depth += 1;
            } else if directive.starts_with(b"endif") {
                depth -= 1;
                if depth == 0 {
                    return line_end;
                }
            } else if depth == 1 && (directive.starts_with(b"el")) {
                // `#else` / `#elif`: what follows is live; keep the directive
                // line itself blank.
                return line_end;
            }
        }
        i = line_end + 1;
    }
    src.len()
}

fn trim_start(s: &[u8]) -> &[u8] {
    let n = s.iter().take_while(|b| **b == b' ' || **b == b'\t').count();
    &s[n..]
}

fn memchr(src: &[u8], from: usize, byte: u8) -> usize {
    src[from..]
        .iter()
        .position(|b| *b == byte)
        .map_or(src.len(), |p| from + p)
}

fn find(src: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    src.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

/// The offset after a quoted literal that opens at `start`.
fn quoted_end(src: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < src.len() {
        match src[i] {
            b'\\' => i += 2,
            b if b == quote => return i + 1,
            _ => i += 1,
        }
    }
    src.len()
}

/// `'x'` or a multi-byte character such as `'λ'`; `None` for a lifetime.
fn char_literal_end(src: &[u8], start: usize) -> Option<usize> {
    let first = *src.get(start + 1)?;
    let width = match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    };
    (src.get(start + 1 + width) == Some(&b'\'') && first != b'\n').then_some(start + 2 + width)
}

/// For the `"` at `quote`: the end of a C++ `R"d(…)d"` or Rust `r#"…"#` raw
/// string, if it is one.
fn raw_string_end(src: &[u8], quote: usize) -> Option<usize> {
    // Rust: r"…", r#"…"#, br#"…"#
    let mut hashes = 0;
    let mut p = quote;
    while p > 0 && src[p - 1] == b'#' {
        hashes += 1;
        p -= 1;
    }
    if p > 0 && src[p - 1] == b'r' && !(p > 1 && is_ident(src[p - 2]) && src[p - 2] != b'b') {
        let mut close = vec![b'"'];
        close.extend(std::iter::repeat_n(b'#', hashes));
        return Some(find(src, quote + 1, &close).map_or(src.len(), |e| e + close.len()));
    }
    // C++: R"delim(…)delim", also u8R, LR, uR, UR
    if quote > 0 && src[quote - 1] == b'R' {
        let open = memchr(src, quote, b'(');
        let delimiter = &src[quote + 1..open.min(src.len())];
        if delimiter.len() <= 16 && !delimiter.contains(&b'\n') {
            let mut close = vec![b')'];
            close.extend_from_slice(delimiter);
            close.push(b'"');
            return Some(find(src, open, &close).map_or(src.len(), |e| e + close.len()));
        }
    }
    None
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Words after which `name(` is a call, not a declaration such as
/// `Widget w(3)` or a nested `fn name(`.
const EXPRESSION_KEYWORDS: &[&str] = &[
    "return",
    "else",
    "co_return",
    "co_await",
    "co_yield",
    "throw",
    "case",
    "do",
    "new",
    "in",
    "and",
    "or",
    "not",
    "yield",
    "await",
    "move",
    "break",
    "if",
    "while",
    "match",
];

/// Words that look like a call but are not one.
const NOT_CALLS: &[&str] = &[
    "if",
    "while",
    "for",
    "switch",
    "return",
    "sizeof",
    "alignof",
    "decltype",
    "catch",
    "static_assert",
    "noexcept",
    "typeid",
    "alignas",
    "requires",
    "match",
    "loop",
    "fn",
    "operator",
    "defined",
    "__attribute__",
    "__declspec",
    "static_cast",
    "dynamic_cast",
    "const_cast",
    "reinterpret_cast",
    "assert",
    "co_await",
    "co_yield",
    "co_return",
];

/// Every `callee(` in `code[from..to]`, where `code` comes from
/// [`code_only`] and `holes` are byte ranges to leave out (nested
/// functions, which are scanned on their own).
pub fn calls_in(code: &[u8], from: usize, to: usize, holes: &[(usize, usize)]) -> Vec<Written> {
    let to = to.min(code.len());
    let mut body = code[..to].to_vec();
    for &(a, b) in holes {
        for byte in &mut body[a.min(to)..b.min(to)] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    }
    let code = &body[..];
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(
            code.iter()
                .enumerate()
                .filter(|(_, b)| **b == b'\n')
                .map(|(i, _)| i + 1),
        )
        .collect();
    let position = |offset: usize| {
        let line = line_starts.partition_point(|&s| s <= offset);
        (line as u32, (offset - line_starts[line - 1] + 1) as u32)
    };

    let mut found = Vec::new();
    let mut i = from;
    while i < to {
        let c = code[i];
        if !(c.is_ascii_alphabetic() || c == b'_' || c >= 0x80) || (i > 0 && is_ident(code[i - 1]))
        {
            i += 1;
            continue;
        }
        let start = i;
        let (before, before_word) = previous_token(code, start);
        let mut path = Vec::new();
        let mut last_at;
        let mut j = start;
        loop {
            let word_start = j;
            while j < to && is_ident(code[j]) {
                j += 1;
            }
            path.push(String::from_utf8_lossy(&code[word_start..j]).into_owned());
            last_at = word_start;
            let mut k = skip_ws(code, j, to);
            if code.get(k) == Some(&b'<')
                && let Some(after) = skip_angles(code, k, to)
            {
                let next = skip_ws(code, after, to);
                if code.get(next) == Some(&b'(') || code[next..].starts_with(b"::") {
                    k = next;
                }
            }
            if code[k..to].starts_with(b"::") {
                k = skip_ws(code, k + 2, to);
                if code.get(k) == Some(&b'<')
                    && let Some(after) = skip_angles(code, k, to)
                {
                    // Rust turbofish: `name::<T>(…)`
                    k = skip_ws(code, after, to);
                    if code[k..to].starts_with(b"::") {
                        k = skip_ws(code, k + 2, to);
                    } else {
                        j = k;
                        break;
                    }
                }
                if k < to && (code[k].is_ascii_alphabetic() || code[k] == b'_' || code[k] >= 0x80) {
                    j = k;
                    continue;
                }
                j = k;
                break;
            }
            j = k;
            break;
        }
        i = j.max(start + 1);
        if code.get(j) != Some(&b'(') {
            continue;
        }
        // `x.name(` or `x->name(`, but not the range `0..name(`.
        let member = (before == Some(b'.')
            && !(start >= 2 && code[..start].trim_ascii_end().ends_with(b"..")))
            || before_is_arrow(code, start);
        if before_word.is_some_and(|w| !EXPRESSION_KEYWORDS.contains(&w.as_str())) {
            continue; // a declaration: `Widget w(3)`, `fn helper(`
        }
        while path
            .first()
            .is_some_and(|s| matches!(s.as_str(), "crate" | "self" | "super"))
            && path.len() > 1
        {
            path.remove(0);
        }
        let name = path.last().map(String::as_str).unwrap_or_default();
        if NOT_CALLS.contains(&name) || name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        let (line, column) = position(last_at);
        found.push(Written {
            path,
            member,
            line,
            column,
        });
    }
    found
}

/// The token before `at`: its last byte, and the word if it is one.
fn previous_token(code: &[u8], at: usize) -> (Option<u8>, Option<String>) {
    let mut p = at;
    while p > 0 && code[p - 1].is_ascii_whitespace() {
        p -= 1;
    }
    if p == 0 {
        return (None, None);
    }
    let last = code[p - 1];
    if is_ident(last) {
        let end = p;
        while p > 0 && is_ident(code[p - 1]) {
            p -= 1;
        }
        return (
            Some(last),
            Some(String::from_utf8_lossy(&code[p..end]).into_owned()),
        );
    }
    (Some(last), None)
}

fn before_is_arrow(code: &[u8], at: usize) -> bool {
    let mut p = at;
    while p > 0 && code[p - 1].is_ascii_whitespace() {
        p -= 1;
    }
    p >= 2 && &code[p - 2..p] == b"->"
}

fn skip_ws(code: &[u8], mut i: usize, to: usize) -> usize {
    while i < to && code[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// After balanced `<…>` at `open`, if it looks like template arguments.
fn skip_angles(code: &[u8], open: usize, to: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = open;
    while i < to && i < open + 200 {
        match code[i] {
            b'<' => depth += 1,
            b'>' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            b';' | b'{' | b'}' | b'|' => return None,
            b'&' if code.get(i + 1) == Some(&b'&') => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

/// A project function as the matcher sees it.
pub struct Candidate {
    /// Qualified name split at `::`; `<T as Trait>` becomes `T`.
    pub segments: Vec<String>,
    pub method: bool,
}

pub fn segments(qualified: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut current = String::new();
    let bytes: Vec<char> = qualified.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            '<' | '(' => depth += 1,
            '>' | ')' => depth -= 1,
            ':' if depth == 0 && bytes.get(i + 1) == Some(&':') => {
                out.push(std::mem::take(&mut current));
                i += 2;
                continue;
            }
            _ => {}
        }
        current.push(c);
        i += 1;
    }
    out.push(current);
    out.into_iter()
        .map(|s| {
            let s = s.trim();
            match s.strip_prefix('<').and_then(|s| s.split(" as ").next()) {
                Some(ty) => ty.trim().to_string(),
                None => s.to_string(),
            }
        })
        .collect()
}

/// Project functions by their last name segment.
pub struct Index {
    candidates: Vec<Candidate>,
    by_name: HashMap<String, Vec<usize>>,
    /// Names the project also calls in libraries.
    library_names: HashSet<String>,
}

impl Index {
    pub fn new(candidates: Vec<Candidate>, library_names: HashSet<String>) -> Self {
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, c) in candidates.iter().enumerate() {
            if let Some(name) = c.segments.last() {
                by_name.entry(name.clone()).or_default().push(i);
            }
        }
        Index {
            candidates,
            by_name,
            library_names,
        }
    }

    /// Indices of the candidates `written` can mean, from inside the function
    /// with qualified name `caller`.
    pub fn resolve(&self, written: &Written, caller: &[String]) -> Vec<usize> {
        let mut path = written.path.clone();
        // `Self::helper` in Rust: the caller's own type.
        if path.len() > 1 && path[0] == "Self" && caller.len() >= 2 {
            path[0] = caller[caller.len() - 2].clone();
        }
        let Some(name) = path.last() else {
            return Vec::new();
        };
        let Some(all) = self.by_name.get(name) else {
            return Vec::new();
        };
        let caller_scope = &caller[..caller.len().saturating_sub(1)];
        if path.len() >= 2 {
            let found: Vec<usize> = all
                .iter()
                .copied()
                .filter(|&i| suffix_match(&path, &self.candidates[i].segments))
                .collect();
            return if found.len() <= 8 { found } else { Vec::new() };
        }
        if written.member {
            let methods: Vec<usize> = all
                .iter()
                .copied()
                .filter(|&i| self.candidates[i].method)
                .collect();
            let own: Vec<usize> = methods
                .iter()
                .copied()
                .filter(|&i| scope_of(&self.candidates[i]) == caller_scope)
                .collect();
            if !own.is_empty() {
                return own;
            }
            if self.library_names.contains(name) {
                return Vec::new();
            }
            return if methods.len() == 1 {
                methods
            } else {
                Vec::new()
            };
        }
        // Unqualified: the innermost enclosing scope that has the name.
        let mut best: Vec<usize> = Vec::new();
        let mut best_depth = 0;
        for &i in all {
            let scope = scope_of(&self.candidates[i]);
            if !scope.is_empty() && caller_scope.starts_with(scope) {
                match scope.len().cmp(&best_depth) {
                    std::cmp::Ordering::Greater => {
                        best = vec![i];
                        best_depth = scope.len();
                    }
                    std::cmp::Ordering::Equal => best.push(i),
                    std::cmp::Ordering::Less => {}
                }
            }
        }
        if !best.is_empty() {
            return best;
        }
        if self.library_names.contains(name) {
            return Vec::new();
        }
        let free: Vec<usize> = all
            .iter()
            .copied()
            .filter(|&i| !self.candidates[i].method)
            .collect();
        if free.len() == 1 { free } else { Vec::new() }
    }
}

fn scope_of(c: &Candidate) -> &[String] {
    &c.segments[..c.segments.len().saturating_sub(1)]
}

/// The written path and the qualified name agree on their common tail, and
/// one of them is that tail entirely.
fn suffix_match(written: &[String], qualified: &[String]) -> bool {
    let common = written
        .iter()
        .rev()
        .zip(qualified.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let start = written.first().is_some_and(|s| s.is_empty()); // `::name`
    common == qualified.len() || common == written.len() || (start && common + 1 == written.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(src: &str) -> Vec<String> {
        let code = code_only(src);
        calls_in(&code, 0, code.len(), &[])
            .into_iter()
            .map(|w| {
                let path = w.path.join("::");
                if w.member { format!(".{path}") } else { path }
            })
            .collect()
    }

    #[test]
    fn finds_calls_in_branches_and_inactive_code() {
        let src = r#"{
    if (argc > 1) {
        return software::othermodule::somefunc();
    } else if (x) {
        othermodule::in_branch(argc); // not_this()
    }
#ifdef FEATURE_X
    software::othermodule::guarded();
#endif
#if 0
    dead();
#else
    alive();
#endif
    const char* s = "quoted(1)";
    Widget w(3);
    obj.method(1);
    ptr->other<int>(2);
    std::vector<int>::size_type n = make<int>(1);
    let v = crate::util::parse::<u8>(x);
    fn nested(a: u8) {}
    'outer: loop { helper('x', '\''); }
}"#;
        assert_eq!(
            written(src),
            vec![
                "software::othermodule::somefunc",
                "othermodule::in_branch",
                "software::othermodule::guarded",
                "alive",
                ".method",
                ".other",
                "make",
                "util::parse",
                "helper",
            ]
        );
    }

    #[test]
    fn raw_strings_and_comments_hide_their_contents() {
        let src = "{ a(R\"x(b() )\" c())x\"); /* d() */ e(r#\"f()\"#); g('(') }";
        assert_eq!(written(src), vec!["a", "e", "g"]);
    }

    #[test]
    fn matching_prefers_the_callers_scope() {
        let candidates = [
            ("software::othermodule::somefunc", false),
            ("software::app::run", false),
            ("software::app::helper", false),
            ("software::other::helper", false),
            ("software::app::Lamp::turn_on", true),
            ("software::app::Fan::turn_on", true),
            ("software::app::Lamp::brightness", true),
            ("othermodule::Thing::new", false),
            ("<Compile as Job>::run", true),
        ]
        .iter()
        .map(|(q, m)| Candidate {
            segments: segments(q),
            method: *m,
        })
        .collect();
        let index = Index::new(candidates, ["size".to_string()].into_iter().collect());
        let w = |path: &str, member: bool| Written {
            path: path.split("::").map(String::from).collect(),
            member,
            line: 1,
            column: 1,
        };
        let caller = segments("software::app::Lamp::update");
        assert_eq!(
            index.resolve(&w("software::othermodule::somefunc", false), &caller),
            vec![0]
        );
        assert_eq!(
            index.resolve(&w("othermodule::somefunc", false), &caller),
            vec![0]
        );
        assert_eq!(index.resolve(&w("somefunc", false), &caller), vec![0]);
        assert_eq!(index.resolve(&w("helper", false), &caller), vec![2]);
        assert_eq!(index.resolve(&w("turn_on", true), &caller), vec![4]);
        assert_eq!(
            index.resolve(&w("brightness", true), &segments("x::y")),
            vec![6]
        );
        assert!(
            index
                .resolve(&w("turn_on", true), &segments("x::y"))
                .is_empty()
        );
        assert!(index.resolve(&w("size", true), &caller).is_empty());
        // A Rust crate name in front of the module path.
        assert_eq!(
            index.resolve(&w("kiln::othermodule::Thing::new", false), &caller),
            vec![7]
        );
        assert_eq!(index.resolve(&w("Compile::run", false), &caller), vec![8]);
        assert_eq!(
            index.resolve(
                &w("Self::run", false),
                &segments("<Compile as Job>::describe")
            ),
            vec![8]
        );
    }
}
