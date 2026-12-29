//! Regular expressions for `~`, `~*`, `!~` and `!~*`: the common part of
//! PostgreSQL's advanced regular expressions.
//!
//! A pattern becomes a program for a nondeterministic automaton that is run
//! over all its states at once, so matching takes time proportional to the
//! product of the two lengths whatever the pattern (PostgreSQL builds a DFA
//! as it goes; a backtracking matcher can take exponential time). There are
//! no captures: only whether the pattern is found. Back references and
//! lookaround, which such an automaton cannot do, are refused.

use super::error::{Result, SqlError, code};

/// Largest count in `{m,n}` (PostgreSQL's DUPMAX).
const MAX_REPEAT: u32 = 255;
/// Largest program: repetitions of repetitions multiply.
const MAX_PROGRAM: usize = 20_000;
/// Deepest nesting of parentheses.
const MAX_DEPTH: usize = 200;

fn invalid(what: &str) -> SqlError {
    SqlError::new(
        code::INVALID_REGULAR_EXPRESSION,
        format!("invalid regular expression: {what}"),
    )
}

/// A set of characters.
#[derive(Debug, Clone, PartialEq)]
struct Class {
    negated: bool,
    ranges: Vec<(char, char)>,
    /// Sets given by name inside the brackets.
    named: Vec<(Named, bool)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    Alnum,
    Alpha,
    Blank,
    Cntrl,
    Digit,
    Graph,
    Lower,
    Print,
    Punct,
    Space,
    Upper,
    Xdigit,
    /// `\w`
    Word,
}

impl Named {
    fn from_name(s: &str) -> Option<Self> {
        Some(match s {
            "alnum" => Named::Alnum,
            "alpha" => Named::Alpha,
            "blank" => Named::Blank,
            "cntrl" => Named::Cntrl,
            "digit" => Named::Digit,
            "graph" => Named::Graph,
            "lower" => Named::Lower,
            "print" => Named::Print,
            "punct" => Named::Punct,
            "space" => Named::Space,
            "upper" => Named::Upper,
            "xdigit" => Named::Xdigit,
            "word" => Named::Word,
            _ => return None,
        })
    }

    /// The set of a class escape: `\d`, `\s`, `\w` (capitals: the rest).
    fn from_escape(c: char) -> Option<(Self, bool)> {
        let named = match c.to_ascii_lowercase() {
            'd' => Named::Digit,
            's' => Named::Space,
            'w' => Named::Word,
            _ => return None,
        };
        Some((named, c.is_ascii_uppercase()))
    }

    /// ASCII only, as character classes are in the C locale.
    fn has(self, c: char) -> bool {
        match self {
            Named::Alnum => c.is_ascii_alphanumeric(),
            Named::Alpha => c.is_ascii_alphabetic(),
            Named::Blank => c == ' ' || c == '\t',
            Named::Cntrl => c.is_ascii_control(),
            Named::Digit => c.is_ascii_digit(),
            Named::Graph => c.is_ascii_graphic(),
            Named::Lower => c.is_ascii_lowercase(),
            Named::Print => c.is_ascii_graphic() || c == ' ',
            Named::Punct => c.is_ascii_punctuation(),
            Named::Space => c.is_ascii_whitespace() || c == '\x0b',
            Named::Upper => c.is_ascii_uppercase(),
            Named::Xdigit => c.is_ascii_hexdigit(),
            Named::Word => is_word(c),
        }
    }
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

impl Class {
    fn has(&self, c: char, ignore_case: bool) -> bool {
        let one = |c: char| {
            self.ranges.iter().any(|(a, b)| (*a..=*b).contains(&c))
                || self.named.iter().any(|(n, not)| n.has(c) != *not)
        };
        let found =
            one(c) || ignore_case && (one(c.to_ascii_lowercase()) || one(c.to_ascii_uppercase()));
        found != self.negated
    }
}

/// A condition on a place between two characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    Start,
    End,
    /// `\m`, `\M`, `\y`, `\Y`
    WordStart,
    WordEnd,
    WordEdge,
    NotWordEdge,
}

impl At {
    fn holds(self, before: Option<char>, after: Option<char>) -> bool {
        let (b, a) = (before.is_some_and(is_word), after.is_some_and(is_word));
        match self {
            At::Start => before.is_none(),
            At::End => after.is_none(),
            At::WordStart => !b && a,
            At::WordEnd => b && !a,
            At::WordEdge => b != a,
            At::NotWordEdge => b == a,
        }
    }
}

#[derive(Debug, Clone)]
enum Node {
    Empty,
    Any,
    Char(char),
    Class(Class),
    At(At),
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Repeat(Box<Node>, u32, Option<u32>),
}

struct Parser<'a> {
    rest: std::iter::Peekable<std::str::Chars<'a>>,
    depth: usize,
}

impl Parser<'_> {
    fn eat(&mut self, c: char) -> bool {
        self.rest.next_if_eq(&c).is_some()
    }

    fn alternatives(&mut self) -> Result<Node> {
        let mut all = vec![self.sequence()?];
        while self.eat('|') {
            all.push(self.sequence()?);
        }
        Ok(match all.len() {
            1 => all.swap_remove(0),
            _ => Node::Alt(all),
        })
    }

    fn sequence(&mut self) -> Result<Node> {
        let mut seq = Vec::new();
        while let Some(&c) = self.rest.peek() {
            if c == '|' || c == ')' && self.depth > 0 {
                break;
            }
            self.rest.next();
            let atom = self.atom(c)?;
            seq.push(self.quantified(atom, c == '(')?);
        }
        Ok(match seq.len() {
            0 => Node::Empty,
            1 => seq.swap_remove(0),
            _ => Node::Seq(seq),
        })
    }

    fn atom(&mut self, c: char) -> Result<Node> {
        Ok(match c {
            '(' => {
                if self.eat('?') {
                    match self.rest.next() {
                        Some(':') => {}
                        Some('=' | '!' | '<') => {
                            return Err(SqlError::unsupported(
                                "lookaround in a regular expression",
                            ));
                        }
                        _ => return Err(invalid("quantifier operand invalid")),
                    }
                }
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return Err(invalid("regular expression is too complex"));
                }
                let inner = self.alternatives()?;
                self.depth -= 1;
                if !self.eat(')') {
                    return Err(invalid("parentheses () not balanced"));
                }
                inner
            }
            ')' => return Err(invalid("parentheses () not balanced")),
            '*' | '+' | '?' => return Err(invalid("quantifier operand invalid")),
            // A brace that starts no count is itself.
            '{' if self.rest.peek().is_some_and(char::is_ascii_digit) => {
                return Err(invalid("quantifier operand invalid"));
            }
            '.' => Node::Any,
            '^' => Node::At(At::Start),
            '$' => Node::At(At::End),
            '[' => Node::Class(self.class()?),
            '\\' => self.escape()?,
            c => Node::Char(c),
        })
    }

    /// The character an escape stands for, if it stands for one.
    fn escaped_char(&mut self, c: char) -> Result<Option<char>> {
        Ok(Some(match c {
            'a' => '\x07',
            'b' => '\x08',
            'e' => '\x1b',
            'f' => '\x0c',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'v' => '\x0b',
            'u' | 'x' => {
                let most = if c == 'u' { 4 } else { 8 };
                let mut code = 0;
                let mut digits = 0;
                while digits < most
                    && let Some(d) = self.rest.peek().and_then(|c| c.to_digit(16))
                {
                    self.rest.next();
                    code = code * 16 + d;
                    digits += 1;
                }
                (digits > 0)
                    .then(|| char::from_u32(code))
                    .flatten()
                    .ok_or_else(|| invalid("invalid escape \\ sequence"))?
            }
            c if c.is_ascii_alphanumeric() => return Ok(None),
            c => c,
        }))
    }

    fn escape(&mut self) -> Result<Node> {
        let Some(c) = self.rest.next() else {
            return Err(invalid("invalid escape \\ sequence"));
        };
        if let Some(named) = Named::from_escape(c) {
            return Ok(Node::Class(Class {
                negated: false,
                ranges: Vec::new(),
                named: vec![named],
            }));
        }
        if let Some(c) = self.escaped_char(c)? {
            return Ok(Node::Char(c));
        }
        Ok(Node::At(match c {
            'A' => At::Start,
            'Z' => At::End,
            'm' => At::WordStart,
            'M' => At::WordEnd,
            'y' => At::WordEdge,
            'Y' => At::NotWordEdge,
            '1'..='9' => {
                return Err(SqlError::unsupported(
                    "a back reference in a regular expression",
                ));
            }
            _ => return Err(invalid("invalid escape \\ sequence")),
        }))
    }

    /// The rest of a bracket expression.
    fn class(&mut self) -> Result<Class> {
        let unbalanced = || invalid("brackets [] not balanced");
        let mut class = Class {
            negated: self.eat('^'),
            ranges: Vec::new(),
            named: Vec::new(),
        };
        let mut first = true;
        loop {
            let c = self.rest.next().ok_or_else(unbalanced)?;
            if c == ']' && !first {
                return Ok(class);
            }
            first = false;
            let Some(from) = self.class_member(c, &mut class)? else {
                continue;
            };
            // A dash before the closing bracket is itself.
            let mut ahead = self.rest.clone();
            if ahead.next() != Some('-') || ahead.next().is_none_or(|c| c == ']') {
                class.ranges.push((from, from));
                continue;
            }
            self.rest.next();
            let c = self.rest.next().ok_or_else(unbalanced)?;
            let to = (self.class_member(c, &mut class)?)
                .filter(|to| from <= *to)
                .ok_or_else(|| invalid("invalid character range"))?;
            class.ranges.push((from, to));
        }
    }

    /// One member of a bracket expression: a character, or a set added to
    /// `class`.
    fn class_member(&mut self, c: char, class: &mut Class) -> Result<Option<char>> {
        match c {
            '[' if self.rest.peek() == Some(&':') => {
                self.rest.next();
                let mut name = String::new();
                loop {
                    match self.rest.next() {
                        Some(':') if self.eat(']') => break,
                        Some(c) if c.is_ascii_alphabetic() => name.push(c),
                        _ => return Err(invalid("invalid character class")),
                    }
                }
                let set =
                    Named::from_name(&name).ok_or_else(|| invalid("invalid character class"))?;
                class.named.push((set, false));
                Ok(None)
            }
            '[' if matches!(self.rest.peek(), Some('.' | '=')) => Err(SqlError::unsupported(
                "a collating element in a regular expression",
            )),
            '\\' => {
                let c = (self.rest.next()).ok_or_else(|| invalid("invalid escape \\ sequence"))?;
                if let Some(named) = Named::from_escape(c) {
                    class.named.push(named);
                    return Ok(None);
                }
                self.escaped_char(c)?
                    .map(Some)
                    .ok_or_else(|| invalid("invalid escape \\ sequence"))
            }
            c => Ok(Some(c)),
        }
    }

    /// `atom` (`group`: in parentheses) with the quantifier that follows it.
    fn quantified(&mut self, atom: Node, group: bool) -> Result<Node> {
        let (min, max) = match self.rest.peek() {
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('?') => (0, Some(1)),
            Some('{') => {
                let mut ahead = self.rest.clone();
                ahead.next();
                if !ahead.next().is_some_and(|c| c.is_ascii_digit()) {
                    return Ok(atom);
                }
                (0, Some(0)) // read below
            }
            _ => return Ok(atom),
        };
        let (min, max) = if self.rest.next() == Some('{') {
            self.counts()?
        } else {
            (min, max)
        };
        if matches!(atom, Node::At(_)) && !group {
            return Err(invalid("quantifier operand invalid"));
        }
        // A lazy quantifier finds a match where a greedy one does.
        self.eat('?');
        if matches!(self.rest.peek(), Some('*' | '+' | '?')) {
            return Err(invalid("quantifier operand invalid"));
        }
        Ok(Node::Repeat(Box::new(atom), min, max))
    }

    /// The rest of `{m}`, `{m,}` or `{m,n}`.
    fn counts(&mut self) -> Result<(u32, Option<u32>)> {
        let bad = || invalid("invalid repetition count(s)");
        let min = self.number()?.ok_or_else(bad)?;
        let max = if self.eat(',') {
            self.number()?
        } else {
            Some(min)
        };
        if !self.eat('}') || max.is_some_and(|m| m < min) {
            return Err(bad());
        }
        Ok((min, max))
    }

    fn number(&mut self) -> Result<Option<u32>> {
        let mut n = None;
        while let Some(d) = self.rest.peek().and_then(|c| c.to_digit(10)) {
            self.rest.next();
            let v = n.unwrap_or(0) * 10 + d;
            if v > MAX_REPEAT {
                return Err(invalid("invalid repetition count(s)"));
            }
            n = Some(v);
        }
        Ok(n)
    }
}

/// One state of the automaton. Those that take a character go on to the
/// next state.
#[derive(Debug, Clone, PartialEq)]
enum Step {
    Any,
    Char(char),
    Class(Class),
    At(At),
    /// Goes on at both.
    Fork(usize, usize),
    Jump(usize),
    Found,
}

/// A compiled regular expression.
#[derive(Debug, Clone, PartialEq)]
pub struct Regex {
    steps: Vec<Step>,
    ignore_case: bool,
}

/// The states the automaton is in.
struct States {
    list: Vec<usize>,
    /// The character position at which each state was last added.
    seen: Vec<usize>,
}

impl Regex {
    pub fn new(pattern: &str, ignore_case: bool) -> Result<Self> {
        let mut p = Parser {
            rest: pattern.chars().peekable(),
            depth: 0,
        };
        let node = p.alternatives()?;
        let mut r = Self {
            steps: Vec::new(),
            ignore_case,
        };
        r.emit(&node)?;
        r.push(Step::Found)?;
        Ok(r)
    }

    fn push(&mut self, s: Step) -> Result<usize> {
        if self.steps.len() >= MAX_PROGRAM {
            return Err(invalid("regular expression is too complex"));
        }
        self.steps.push(s);
        Ok(self.steps.len() - 1)
    }

    fn emit(&mut self, n: &Node) -> Result<()> {
        match n {
            Node::Empty => {}
            Node::Any => {
                self.push(Step::Any)?;
            }
            Node::Char(c) => {
                let c = if self.ignore_case {
                    c.to_ascii_lowercase()
                } else {
                    *c
                };
                self.push(Step::Char(c))?;
            }
            Node::Class(c) => {
                self.push(Step::Class(c.clone()))?;
            }
            Node::At(a) => {
                self.push(Step::At(*a))?;
            }
            Node::Seq(all) => all.iter().try_for_each(|n| self.emit(n))?,
            Node::Alt(all) => {
                let mut ends = Vec::new();
                for (i, n) in all.iter().enumerate() {
                    if i + 1 == all.len() {
                        self.emit(n)?;
                        break;
                    }
                    let fork = self.push(Step::Jump(0))?;
                    self.emit(n)?;
                    ends.push(self.push(Step::Jump(0))?);
                    self.steps[fork] = Step::Fork(fork + 1, self.steps.len());
                }
                let end = self.steps.len();
                for e in ends {
                    self.steps[e] = Step::Jump(end);
                }
            }
            Node::Repeat(n, min, max) => {
                for _ in 0..*min {
                    self.emit(n)?;
                }
                match max {
                    None => {
                        let fork = self.push(Step::Jump(0))?;
                        self.emit(n)?;
                        self.push(Step::Jump(fork))?;
                        self.steps[fork] = Step::Fork(fork + 1, self.steps.len());
                    }
                    Some(max) => {
                        let mut forks = Vec::new();
                        for _ in *min..*max {
                            forks.push(self.push(Step::Jump(0))?);
                            self.emit(n)?;
                        }
                        let end = self.steps.len();
                        for f in forks {
                            self.steps[f] = Step::Fork(f + 1, end);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether the pattern is found anywhere in `s`.
    pub fn is_match(&self, s: &str) -> bool {
        let states = || States {
            list: Vec::new(),
            seen: vec![usize::MAX; self.steps.len()],
        };
        let (mut now, mut next) = (states(), states());
        let mut stack = Vec::new();
        let mut before = None;
        let mut rest = s.chars();
        for at in 0.. {
            let after = rest.clone().next();
            // A match may start here.
            if self.enter(0, at, before, after, &mut now, &mut stack) {
                return true;
            }
            let Some(c) = rest.next() else {
                return false;
            };
            let follows = rest.clone().next();
            for &i in &now.list {
                let takes = match &self.steps[i] {
                    Step::Any => true,
                    Step::Char(x) if self.ignore_case => *x == c.to_ascii_lowercase(),
                    Step::Char(x) => *x == c,
                    Step::Class(set) => set.has(c, self.ignore_case),
                    _ => false,
                };
                if takes && self.enter(i + 1, at + 1, Some(c), follows, &mut next, &mut stack) {
                    return true;
                }
            }
            std::mem::swap(&mut now, &mut next);
            next.list.clear();
            before = Some(c);
        }
        false
    }

    /// Adds state `i` and those reached from it without taking a character,
    /// at position `at` between `before` and `after`. Whether the end is
    /// one of them.
    fn enter(
        &self,
        i: usize,
        at: usize,
        before: Option<char>,
        after: Option<char>,
        states: &mut States,
        stack: &mut Vec<usize>,
    ) -> bool {
        stack.clear();
        stack.push(i);
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut states.seen[i], at) == at {
                continue;
            }
            match &self.steps[i] {
                Step::Found => return true,
                Step::Jump(to) => stack.push(*to),
                Step::Fork(a, b) => stack.extend([*b, *a]),
                Step::At(a) => {
                    if a.holds(before, after) {
                        stack.push(i + 1);
                    }
                }
                _ => states.list.push(i),
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn found(pattern: &str, s: &str) -> bool {
        Regex::new(pattern, false).unwrap().is_match(s)
    }

    #[test]
    fn matches() {
        for (pattern, yes, no) in [
            ("", vec!["", "a"], vec![]),
            ("abc", vec!["abc", "xabcx"], vec!["", "ab", "acb"]),
            ("^(p|q_1)$", vec!["p", "q_1"], vec!["pq", "xp", "p\n"]),
            ("^pg_", vec!["pg_class"], vec!["my_pg_x"]),
            ("^a.c$", vec!["abc", "a\nc", "a한c"], vec!["ac", "abbc"]),
            ("^ab*c$", vec!["ac", "abbbc"], vec!["abb"]),
            ("^(ab)+$", vec!["ab", "abab"], vec!["", "aba"]),
            ("^(a|b)*?c?$", vec!["", "abba", "abc"], vec!["cc"]),
            ("^a{2}$", vec!["aa"], vec!["a", "aaa"]),
            ("^a{2,}$", vec!["aa", "aaaa"], vec!["a"]),
            ("^(ab|c){1,2}$", vec!["ab", "cab"], vec!["", "ababc"]),
            ("^a{x$", vec!["a{x"], vec!["a"]),
            ("^[a-c_]+$", vec!["abc_"], vec!["abd", ""]),
            ("^[^a-c]$", vec!["d", "한"], vec!["a", "dd"]),
            ("^[]x-]$", vec!["]", "x", "-"], vec!["a"]),
            ("^[[:digit:][:upper:]]$", vec!["7", "Q"], vec!["q"]),
            (r"^\d+\.\w\s$", vec!["12.x "], vec!["12xx "]),
            (r"^[\d\-]\D$", vec!["1a", "-b"], vec!["11"]),
            (r"\mcat\M", vec!["a cat.", "cat"], vec!["concat", "cats"]),
            (r"^\x41\t$", vec!["A\t"], vec!["At"]),
            ("^()$", vec![""], vec!["a"]),
            ("a||b", vec!["", "c"], vec![]),
            ("^(a*)*$", vec!["", "aaa"], vec!["ab"]),
            ("(?:x)$", vec!["yx"], vec!["xy"]),
            ("^(^)*a", vec!["a"], vec!["b"]),
        ] {
            for s in yes {
                assert!(found(pattern, s), "{pattern} in {s:?}");
            }
            for s in no {
                assert!(!found(pattern, s), "{pattern} in {s:?}");
            }
        }
        assert!(Regex::new("^ab[C-D]$", true).unwrap().is_match("AbC"));
        assert!(Regex::new("^ab[C-D]$", true).unwrap().is_match("aBd"));
    }

    #[test]
    fn refused() {
        for p in [
            "(", ")", "a)", "[a", "*a", "a**", "a{2", "a{3,2}", "a{256}", "[b-a]", "[[:x:]]", r"\",
            r"\q", "^*", "+",
        ] {
            let e = Regex::new(p, false).unwrap_err();
            assert_eq!(e.code, code::INVALID_REGULAR_EXPRESSION, "{p}");
        }
        for p in [r"(a)\1", "a(?=b)", "[[.a.]]"] {
            let e = Regex::new(p, false).unwrap_err();
            assert_eq!(e.code, code::FEATURE_NOT_SUPPORTED, "{p}");
        }
        // Sizes that multiply, and nesting.
        assert!(Regex::new("((a{255}){255}){255}", false).is_err());
        assert!(Regex::new(&"(".repeat(100_000), false).is_err());
    }

    #[test]
    fn time_does_not_explode() {
        let start = std::time::Instant::now();
        assert!(!found("^(a*)*(a*)*(a|aa)+$", &("a".repeat(5000) + "b")));
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
    }

    /// By the definition: the ends of the matches of `n` in `s` from `i`.
    fn ends(n: &Node, s: &[char], i: usize) -> std::collections::BTreeSet<usize> {
        match n {
            Node::Empty => [i].into(),
            Node::Any => (i < s.len()).then_some(i + 1).into_iter().collect(),
            Node::Char(c) => (s.get(i) == Some(c)).then_some(i + 1).into_iter().collect(),
            Node::At(a) => {
                let before = i.checked_sub(1).map(|k| s[k]);
                (a.holds(before, s.get(i).copied()))
                    .then_some(i)
                    .into_iter()
                    .collect()
            }
            Node::Class(_) => unreachable!(),
            Node::Seq(all) => all.iter().fold([i].into(), |from, n| {
                from.into_iter().flat_map(|k| ends(n, s, k)).collect()
            }),
            Node::Alt(all) => all.iter().flat_map(|n| ends(n, s, i)).collect(),
            Node::Repeat(n, min, max) => {
                let mut out = std::collections::BTreeSet::new();
                let mut from: std::collections::BTreeSet<usize> = [i].into();
                // More rounds than characters add nothing new.
                for k in 0..=max.unwrap_or(min + s.len() as u32 + 1) {
                    if k >= *min {
                        out.extend(&from);
                    }
                    from = from.into_iter().flat_map(|k| ends(n, s, k)).collect();
                }
                out
            }
        }
    }

    proptest! {
        #[test]
        fn agrees_with_the_definition(
            pattern in proptest::collection::vec(
                proptest::sample::select(vec![
                    "a", "b", ".", "(", ")", "|", "*", "+", "?", "{2}", "{1,2}", "^", "$", r"\y",
                ]),
                0..10,
            ),
            s in "[ab ]{0,6}",
        ) {
            let pattern = pattern.concat();
            let mut p = Parser { rest: pattern.chars().peekable(), depth: 0 };
            if let Ok(node) = p.alternatives() {
                let chars: Vec<char> = s.chars().collect();
                let expect = (0..=chars.len()).any(|i| !ends(&node, &chars, i).is_empty());
                prop_assert_eq!(found(&pattern, &s), expect, "{} in {:?}", pattern, s);
            }
        }
    }
}
