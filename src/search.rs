//! What the user typed into the search box, parsed once into a small tree
//! that both back ends translate: IMAP into SEARCH keys, JMAP into a filter.
//!
//! Words are combined with AND, so `invoice march` finds messages that hold
//! both words anywhere, not only side by side. `"two words"` is a phrase,
//! `-word` excludes, and a handful of operators narrow the search:
//!
//! ```text
//! from:anna  to:bob  cc:carol  subject:offer  body:deadline
//! is:unread  is:read  is:starred  is:unstarred  is:answered
//! has:attachment
//! after:2026-01-31  before:2026-03-01  newer_than:7d  older_than:2m
//! larger:5M  smaller:200K
//! ```

use chrono::{Datelike, Days, NaiveDate, Utc};
use serde_json::{Value, json};

const MAX_TERMS: usize = 16;
const MAX_VALUE_CHARS: usize = 120;
const MAX_QUERY_CHARS: usize = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    /// Subject, sender, recipients or text.
    Any,
    From,
    To,
    Cc,
    Subject,
    Body,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Seen,
    Flagged,
    Answered,
    Draft,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cond {
    Text(Field, String),
    /// The message carries the mark (`true`) or lacks it (`false`).
    Marked(Mark, bool),
    Attachment,
    /// Received before the start of this day.
    Before(NaiveDate),
    /// Received on or after this day.
    Since(NaiveDate),
    /// Received on this day. Only made for "not on": the plain form is a
    /// `Since` and a `Before`.
    On(NaiveDate),
    /// Bigger than this many bytes.
    Larger(u64),
    /// Smaller than this many bytes.
    Smaller(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Term {
    pub negate: bool,
    pub cond: Cond,
}

/// All terms must match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub terms: Vec<Term>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortBy {
    #[default]
    Date,
    From,
    To,
    Subject,
    Size,
}

impl SortBy {
    pub fn parse(s: &str) -> Option<SortBy> {
        Some(match s {
            "date" => SortBy::Date,
            "from" => SortBy::From,
            "to" => SortBy::To,
            "subject" => SortBy::Subject,
            "size" => SortBy::Size,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SortBy::Date => "date",
            SortBy::From => "from",
            SortBy::To => "to",
            SortBy::Subject => "subject",
            SortBy::Size => "size",
        }
    }
}

/// How a list is ordered. Newest first unless the client asks otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort {
    pub by: SortBy,
    pub descending: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Sort {
            by: SortBy::Date,
            descending: true,
        }
    }
}

impl Sort {
    pub const NEWEST_FIRST: Sort = Sort {
        by: SortBy::Date,
        descending: true,
    };
}

// ---- parsing -----------------------------------------------------------------

/// One piece of the input: an optional `key:` and a value, which may have been quoted.
struct Token {
    negate: bool,
    key: Option<String>,
    value: String,
}

fn tokens(input: &str) -> Vec<Token> {
    let chars: Vec<char> = input
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_QUERY_CHARS)
        .collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let mut negate = false;
        if chars[i] == '-' && i + 1 < chars.len() && !chars[i + 1].is_whitespace() {
            negate = true;
            i += 1;
        }
        let mut key: Option<String> = None;
        let mut value = String::new();
        let mut quoted = false;
        while i < chars.len() {
            let c = chars[i];
            if c == '"' {
                // Up to the closing quote, or the end of the input.
                quoted = true;
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    value.push(chars[i]);
                    i += 1;
                }
                i += 1;
                continue;
            }
            if c.is_whitespace() {
                break;
            }
            if c == ':' && key.is_none() && !quoted && !value.is_empty() && is_key(&value) {
                key = Some(value.to_lowercase());
                value = String::new();
                i += 1;
                continue;
            }
            value.push(c);
            i += 1;
        }
        out.push(Token {
            negate,
            key,
            value,
        });
    }
    out
}

fn is_key(s: &str) -> bool {
    s.chars().all(|c| c.is_alphabetic() || c == '_')
}

fn clip(s: &str) -> String {
    s.trim().chars().take(MAX_VALUE_CHARS).collect()
}

/// `2026-03-01`, `2026/03/01`, `1.3.2026`, plus `today` and `yesterday`.
fn parse_date(s: &str, today: NaiveDate) -> Option<NaiveDate> {
    match s.to_lowercase().as_str() {
        "today" | "heute" => return Some(today),
        "yesterday" | "gestern" => return today.checked_sub_days(Days::new(1)),
        _ => {}
    }
    let parts: Vec<&str> = s.split(['-', '/', '.']).collect();
    if parts.len() != 3 {
        return None;
    }
    let n: Vec<u32> = parts.iter().filter_map(|p| p.parse().ok()).collect();
    if n.len() != 3 {
        return None;
    }
    let (y, m, d) = if parts[0].len() == 4 {
        (n[0], n[1], n[2])
    } else if parts[2].len() == 4 {
        (n[2], n[1], n[0])
    } else {
        return None;
    };
    if !(1970..=9999).contains(&y) {
        return None;
    }
    NaiveDate::from_ymd_opt(y as i32, m, d)
}

/// `7d`, `2w`, `3m`, `1y`: that long before today.
fn parse_age(s: &str, today: NaiveDate) -> Option<NaiveDate> {
    let s = s.to_lowercase();
    let unit = s.chars().last()?;
    let n: u32 = s[..s.len() - unit.len_utf8()].parse().ok()?;
    if n == 0 || n > 10_000 {
        return None;
    }
    let day = match unit {
        'd' => today.checked_sub_days(Days::new(n as u64)),
        'w' => today.checked_sub_days(Days::new(n as u64 * 7)),
        'm' => today.checked_sub_months(chrono::Months::new(n)),
        'y' => today.checked_sub_months(chrono::Months::new(n.checked_mul(12)?)),
        _ => None,
    }?;
    // IMAP writes years with four digits; before 1970 there is no mail anyway.
    Some(day.max(NaiveDate::from_ymd_opt(1970, 1, 1)?))
}

/// `500`, `200k`, `5m`, `1g`, with an optional trailing `b`.
fn parse_size(s: &str) -> Option<u64> {
    let s = s.to_lowercase();
    let s = s.strip_suffix('b').unwrap_or(&s);
    let (digits, factor) = match s.chars().last()? {
        'k' => (&s[..s.len() - 1], 1024u64),
        'm' => (&s[..s.len() - 1], 1024 * 1024),
        'g' => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    let n: f64 = digits.replace(',', ".").parse().ok()?;
    if !(0.0..=1e9).contains(&n) {
        return None;
    }
    // IMAP sizes are 32-bit numbers.
    Some(((n * factor as f64) as u64).min(u32::MAX as u64))
}

fn operator(key: &str, value: &str, today: NaiveDate) -> Option<Cond> {
    let v = value.to_lowercase();
    Some(match key {
        "from" | "von" => Cond::Text(Field::From, clip(value)),
        "to" | "an" => Cond::Text(Field::To, clip(value)),
        "cc" => Cond::Text(Field::Cc, clip(value)),
        "subject" | "betreff" => Cond::Text(Field::Subject, clip(value)),
        "body" | "text" => Cond::Text(Field::Body, clip(value)),
        "is" | "ist" => match v.as_str() {
            "unread" | "unseen" | "new" | "ungelesen" => Cond::Marked(Mark::Seen, false),
            "read" | "seen" | "gelesen" => Cond::Marked(Mark::Seen, true),
            "starred" | "flagged" | "markiert" => Cond::Marked(Mark::Flagged, true),
            "unstarred" | "unflagged" | "unmarkiert" => Cond::Marked(Mark::Flagged, false),
            "answered" | "replied" | "beantwortet" => Cond::Marked(Mark::Answered, true),
            "unanswered" | "unbeantwortet" => Cond::Marked(Mark::Answered, false),
            "draft" | "entwurf" => Cond::Marked(Mark::Draft, true),
            _ => return None,
        },
        "has" | "hat" => match v.as_str() {
            "attachment" | "attachments" | "file" | "files" | "anhang" | "anhänge" => {
                Cond::Attachment
            }
            "star" | "stern" => Cond::Marked(Mark::Flagged, true),
            _ => return None,
        },
        "before" | "vor" => Cond::Before(parse_date(value, today)?),
        "after" | "since" | "nach" | "seit" => Cond::Since(parse_date(value, today)?),
        "on" | "am" => {
            // Handled by the caller: it needs two conditions.
            return None;
        }
        "older_than" | "older" => Cond::Before(parse_age(value, today)?),
        "newer_than" | "newer" => Cond::Since(parse_age(value, today)?),
        "larger" | "bigger" | "size" => Cond::Larger(parse_size(value)?),
        "smaller" => Cond::Smaller(parse_size(value)?),
        _ => return None,
    })
}

impl Query {
    pub fn parse(input: &str) -> Query {
        Query::parse_at(input, Utc::now().date_naive())
    }

    /// `today` is a parameter so that tests do not depend on the clock.
    pub fn parse_at(input: &str, today: NaiveDate) -> Query {
        let mut terms = Vec::new();
        for tok in tokens(input) {
            if terms.len() >= MAX_TERMS {
                break;
            }
            let Token {
                negate,
                key,
                value,
            } = tok;
            let cond = match &key {
                Some(k) if !value.trim().is_empty() => {
                    if matches!(k.as_str(), "on" | "am") {
                        match parse_date(&value, today) {
                            // "Not on that day" is one condition, since both ends are negated together.
                            Some(day) if negate => Some(Cond::On(day)),
                            Some(day) => {
                                terms.push(Term {
                                    negate: false,
                                    cond: Cond::Since(day),
                                });
                                if let Some(next) = day.succ_opt().filter(|d| d.year() <= 9999) {
                                    terms.push(Term {
                                        negate: false,
                                        cond: Cond::Before(next),
                                    });
                                }
                                continue;
                            }
                            None => None,
                        }
                    } else {
                        operator(k, &value, today)
                    }
                }
                _ => None,
            };
            let cond = match cond {
                Some(c) => c,
                None => {
                    // Not an operator after all: search for what was typed.
                    let text = match &key {
                        Some(k) => format!("{k}:{value}"),
                        None => value,
                    };
                    let text = clip(&text);
                    if text.is_empty() {
                        continue;
                    }
                    Cond::Text(Field::Any, text)
                }
            };
            if matches!(&cond, Cond::Text(_, v) if v.is_empty()) {
                continue;
            }
            terms.push(Term { negate, cond });
        }
        Query { terms }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Whether the result can change without a message arriving or leaving:
    /// marks are set and cleared on messages that stay where they are.
    pub fn depends_on_marks(&self) -> bool {
        self.terms
            .iter()
            .any(|t| matches!(t.cond, Cond::Marked(..)))
    }
}

// ---- IMAP ----------------------------------------------------------------------

/// A SEARCH program in pieces. Text that is not plain ASCII has to travel as
/// a literal, which is sent differently from the rest of the command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    Raw(String),
    Literal(Vec<u8>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImapSearch {
    pub pieces: Vec<Piece>,
    /// Whether any text needs `CHARSET UTF-8`.
    pub utf8: bool,
}

impl ImapSearch {
    fn raw(&mut self, s: &str) {
        if let Some(Piece::Raw(last)) = self.pieces.last_mut() {
            last.push_str(s);
        } else {
            self.pieces.push(Piece::Raw(s.to_string()));
        }
    }

    /// An IMAP string: quoted when it is harmless ASCII, a literal otherwise.
    fn string(&mut self, s: &str) {
        let plain = s
            .chars()
            .all(|c| c.is_ascii() && !c.is_ascii_control() && c != '"' && c != '\\');
        if plain {
            self.raw(&format!("\"{s}\""));
        } else {
            if !s.is_ascii() {
                self.utf8 = true;
            }
            self.pieces.push(Piece::Literal(s.as_bytes().to_vec()));
        }
    }

    /// A stable text form, used as a cache key and in tests. Literals are
    /// shown the way a server that takes them in one go would see them.
    pub fn display(&self) -> String {
        let mut out = String::new();
        for p in &self.pieces {
            match p {
                Piece::Raw(s) => out.push_str(s),
                Piece::Literal(b) => {
                    out.push_str(&format!("{{{}+}}\r\n", b.len()));
                    out.push_str(&String::from_utf8_lossy(b));
                }
            }
        }
        out
    }
}

/// Text for a JMAP filter. Servers take bare words one by one, so a phrase
/// has to be quoted to stay one (RFC 8621, section 4.4.1).
fn jmap_text(v: &str) -> String {
    if !v.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\\')) {
        return v.to_string();
    }
    let mut out = String::from("\"");
    for c in v.chars() {
        if matches!(c, '"' | '\'' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn imap_date(d: NaiveDate) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!("{}-{}-{}", d.day(), MONTHS[d.month0() as usize], d.year())
}

fn imap_cond(out: &mut ImapSearch, c: &Cond) {
    match c {
        Cond::Text(field, v) => {
            let key = match field {
                Field::Any => {
                    // Five places to look, joined by four ORs.
                    out.raw("OR OR OR OR SUBJECT ");
                    out.string(v);
                    for k in ["FROM", "TO", "CC", "BODY"] {
                        out.raw(&format!(" {k} "));
                        out.string(v);
                    }
                    return;
                }
                Field::From => "FROM",
                Field::To => "TO",
                Field::Cc => "CC",
                Field::Subject => "SUBJECT",
                Field::Body => "BODY",
            };
            out.raw(&format!("{key} "));
            out.string(v);
        }
        Cond::Marked(mark, on) => out.raw(match (mark, on) {
            (Mark::Seen, true) => "SEEN",
            (Mark::Seen, false) => "UNSEEN",
            (Mark::Flagged, true) => "FLAGGED",
            (Mark::Flagged, false) => "UNFLAGGED",
            (Mark::Answered, true) => "ANSWERED",
            (Mark::Answered, false) => "UNANSWERED",
            (Mark::Draft, true) => "DRAFT",
            (Mark::Draft, false) => "UNDRAFT",
        }),
        // IMAP has no key for attachments; a mixed multipart is what the
        // list itself shows a paper clip for.
        Cond::Attachment => out.raw("HEADER Content-Type \"multipart/mixed\""),
        Cond::Before(d) => out.raw(&format!("BEFORE {}", imap_date(*d))),
        Cond::Since(d) => out.raw(&format!("SINCE {}", imap_date(*d))),
        Cond::On(d) => out.raw(&format!("ON {}", imap_date(*d))),
        Cond::Larger(n) => out.raw(&format!("LARGER {n}")),
        Cond::Smaller(n) => out.raw(&format!("SMALLER {n}")),
    }
}

impl Query {
    /// The search keys, without `CHARSET`: the caller puts that where its
    /// command wants it. An empty query is `ALL`.
    pub fn to_imap(&self) -> ImapSearch {
        let mut out = ImapSearch::default();
        if self.terms.is_empty() {
            out.raw("ALL");
            return out;
        }
        for (i, t) in self.terms.iter().enumerate() {
            if i > 0 {
                out.raw(" ");
            }
            if t.negate {
                out.raw("NOT (");
                imap_cond(&mut out, &t.cond);
                out.raw(")");
            } else {
                imap_cond(&mut out, &t.cond);
            }
        }
        out
    }

    // ---- JMAP ------------------------------------------------------------------

    /// An RFC 8621 filter. `mailbox` limits the search to one folder.
    pub fn to_jmap(&self, mailbox: Option<&str>) -> Value {
        let mut conds: Vec<Value> = Vec::new();
        if let Some(m) = mailbox {
            conds.push(json!({ "inMailbox": m }));
        }
        for t in &self.terms {
            let c = match &t.cond {
                Cond::Text(field, v) => {
                    let key = match field {
                        Field::Any => "text",
                        Field::From => "from",
                        Field::To => "to",
                        Field::Cc => "cc",
                        Field::Subject => "subject",
                        Field::Body => "body",
                    };
                    json!({ key: jmap_text(v) })
                }
                Cond::Marked(mark, on) => {
                    let kw = match mark {
                        Mark::Seen => "$seen",
                        Mark::Flagged => "$flagged",
                        Mark::Answered => "$answered",
                        Mark::Draft => "$draft",
                    };
                    if *on {
                        json!({ "hasKeyword": kw })
                    } else {
                        json!({ "notKeyword": kw })
                    }
                }
                Cond::Attachment => json!({ "hasAttachment": true }),
                Cond::Before(d) => json!({ "before": format!("{d}T00:00:00Z") }),
                Cond::Since(d) => json!({ "after": format!("{d}T00:00:00Z") }),
                Cond::On(d) => match d.succ_opt().filter(|n| n.year() <= 9999) {
                    Some(next) => json!({ "operator": "AND", "conditions": [
                        { "after": format!("{d}T00:00:00Z") },
                        { "before": format!("{next}T00:00:00Z") }
                    ] }),
                    None => json!({ "after": format!("{d}T00:00:00Z") }),
                },
                Cond::Larger(n) => json!({ "minSize": n.saturating_add(1) }),
                Cond::Smaller(n) => json!({ "maxSize": n }),
            };
            conds.push(if t.negate {
                json!({ "operator": "NOT", "conditions": [c] })
            } else {
                c
            });
        }
        match conds.len() {
            0 => Value::Null,
            1 => conds.remove(0),
            _ => json!({ "operator": "AND", "conditions": conds }),
        }
    }
}

/// The subject without `Re:`, `Fwd:` and their relatives, lower-cased: what
/// a list sorted by subject goes by, so that a thread stays together.
pub fn base_subject(s: &str) -> String {
    let mut rest = s.trim();
    loop {
        let lower = rest.to_lowercase();
        let cut = ["re:", "fwd:", "fw:", "aw:", "wg:", "antw:", "sv:", "tr:"]
            .iter()
            .find(|p| lower.starts_with(**p))
            .map(|p| p.len());
        let after_tag = if rest.starts_with('[') {
            // A list tag such as "[announce]" in front of the subject.
            rest.find(']').filter(|i| *i < 40).map(|i| i + 1)
        } else {
            None
        };
        match cut.or(after_tag) {
            Some(n) if n < rest.len() => rest = rest[n..].trim_start(),
            _ => break,
        }
    }
    rest.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn q(s: &str) -> Query {
        Query::parse_at(s, day(2026, 3, 15))
    }

    fn text(field: Field, v: &str) -> Term {
        Term {
            negate: false,
            cond: Cond::Text(field, v.into()),
        }
    }

    #[test]
    fn words_are_separate_terms() {
        assert_eq!(
            q("invoice  march").terms,
            vec![text(Field::Any, "invoice"), text(Field::Any, "march")]
        );
        assert!(q("   ").is_empty());
        assert!(q("").is_empty());
    }

    #[test]
    fn quotes_keep_words_together() {
        assert_eq!(
            q("\"annual report\" 2026").terms,
            vec![text(Field::Any, "annual report"), text(Field::Any, "2026")]
        );
        assert_eq!(
            q("from:\"Mara Lindqvist\"").terms,
            vec![text(Field::From, "Mara Lindqvist")]
        );
        // An open quote runs to the end.
        assert_eq!(q("\"open end").terms, vec![text(Field::Any, "open end")]);
    }

    #[test]
    fn operators() {
        assert_eq!(
            q("FROM:anna to:bob cc:c subject:offer body:deadline").terms,
            vec![
                text(Field::From, "anna"),
                text(Field::To, "bob"),
                text(Field::Cc, "c"),
                text(Field::Subject, "offer"),
                text(Field::Body, "deadline"),
            ]
        );
        assert_eq!(
            q("is:unread has:attachment is:starred").terms,
            vec![
                Term {
                    negate: false,
                    cond: Cond::Marked(Mark::Seen, false)
                },
                Term {
                    negate: false,
                    cond: Cond::Attachment
                },
                Term {
                    negate: false,
                    cond: Cond::Marked(Mark::Flagged, true)
                },
            ]
        );
        assert_eq!(q("von:anna betreff:x").terms, q("from:anna subject:x").terms);
    }

    #[test]
    fn negation() {
        assert_eq!(
            q("-spam -from:bot dash-ed").terms,
            vec![
                Term {
                    negate: true,
                    cond: Cond::Text(Field::Any, "spam".into())
                },
                Term {
                    negate: true,
                    cond: Cond::Text(Field::From, "bot".into())
                },
                text(Field::Any, "dash-ed"),
            ]
        );
        // A lone dash is just text.
        assert_eq!(q("- x").terms, vec![text(Field::Any, "-"), text(Field::Any, "x")]);
    }

    #[test]
    fn dates_and_sizes() {
        assert_eq!(
            q("after:2026-01-31 before:1.3.2026").terms,
            vec![
                Term {
                    negate: false,
                    cond: Cond::Since(day(2026, 1, 31))
                },
                Term {
                    negate: false,
                    cond: Cond::Before(day(2026, 3, 1))
                },
            ]
        );
        assert_eq!(
            q("newer_than:7d older_than:2m").terms,
            vec![
                Term {
                    negate: false,
                    cond: Cond::Since(day(2026, 3, 8))
                },
                Term {
                    negate: false,
                    cond: Cond::Before(day(2026, 1, 15))
                },
            ]
        );
        assert_eq!(
            q("on:2026/02/28").terms,
            vec![
                Term {
                    negate: false,
                    cond: Cond::Since(day(2026, 2, 28))
                },
                Term {
                    negate: false,
                    cond: Cond::Before(day(2026, 3, 1))
                },
            ]
        );
        assert_eq!(
            q("larger:5M smaller:200k").terms,
            vec![
                Term {
                    negate: false,
                    cond: Cond::Larger(5 * 1024 * 1024)
                },
                Term {
                    negate: false,
                    cond: Cond::Smaller(200 * 1024)
                },
            ]
        );
    }

    #[test]
    fn what_is_not_an_operator_is_text() {
        assert_eq!(q("re:hello").terms, vec![text(Field::Any, "re:hello")]);
        assert_eq!(q("is:purple").terms, vec![text(Field::Any, "is:purple")]);
        assert_eq!(
            q("before:someday").terms,
            vec![text(Field::Any, "before:someday")]
        );
        assert_eq!(
            q("https://example.com/a").terms,
            vec![text(Field::Any, "https://example.com/a")]
        );
        assert_eq!(q("12:30").terms, vec![text(Field::Any, "12:30")]);
        assert!(q("from:").terms.is_empty() || q("from:").terms == vec![text(Field::Any, "from:")]);
    }

    #[test]
    fn input_is_bounded() {
        let many = "w ".repeat(100);
        assert_eq!(q(&many).terms.len(), MAX_TERMS);
        let long = "x".repeat(1000);
        assert_eq!(
            q(&long).terms,
            vec![text(Field::Any, &"x".repeat(MAX_VALUE_CHARS))]
        );
        assert!(q("a\r\nb").terms == vec![text(Field::Any, "ab")]);
    }

    #[test]
    fn imap_keys() {
        assert_eq!(q("").to_imap().display(), "ALL");
        assert_eq!(
            q("plain").to_imap().display(),
            "OR OR OR OR SUBJECT \"plain\" FROM \"plain\" TO \"plain\" CC \"plain\" BODY \"plain\""
        );
        assert_eq!(
            q("from:anna is:unread -subject:sale after:2026-01-31 larger:1k has:attachment")
                .to_imap()
                .display(),
            "FROM \"anna\" UNSEEN NOT (SUBJECT \"sale\") SINCE 31-Jan-2026 LARGER 1024 \
             HEADER Content-Type \"multipart/mixed\""
        );
        assert!(!q("plain").to_imap().utf8);
    }

    #[test]
    fn imap_text_cannot_break_out_of_its_string() {
        // Quotes, backslashes and anything not ASCII travel as literals,
        // which the server reads by length, not by content.
        let s = q("subject:\"a\\b\" grün x\"y").to_imap();
        assert!(s.utf8);
        let literals: Vec<&[u8]> = s
            .pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Literal(b) => Some(b.as_slice()),
                _ => None,
            })
            .collect();
        assert!(literals.contains(&"a\\b".as_bytes()));
        assert!(literals.contains(&"grün".as_bytes()));
        for p in &s.pieces {
            if let Piece::Raw(r) = p {
                assert!(!r.contains('\r') && !r.contains('\n') && !r.contains('\\'), "{r}");
            }
        }
        // Control characters never get that far.
        let s = Query::parse("a\r\nA1 LOGOUT").to_imap().display();
        assert!(!s.contains('\r') && !s.contains('\n'));
    }

    #[test]
    fn jmap_filters() {
        assert_eq!(q("").to_jmap(Some("mb")), json!({ "inMailbox": "mb" }));
        assert_eq!(q("").to_jmap(None), Value::Null);
        assert_eq!(
            q("hello from:anna -is:read").to_jmap(Some("mb")),
            json!({ "operator": "AND", "conditions": [
                { "inMailbox": "mb" },
                { "text": "hello" },
                { "from": "anna" },
                { "operator": "NOT", "conditions": [{ "hasKeyword": "$seen" }] },
            ] })
        );
        assert_eq!(
            q("after:2026-01-31").to_jmap(None),
            json!({ "after": "2026-01-31T00:00:00Z" })
        );
        // Phrases are quoted, and quotes in the text are escaped.
        assert_eq!(
            q("subject:\"annual report\"").to_jmap(None),
            json!({ "subject": "\"annual report\"" })
        );
        assert_eq!(q("don't").to_jmap(None), json!({ "text": "\"don\\'t\"" }));
    }

    #[test]
    fn marks_matter_for_caching() {
        assert!(q("is:unread x").depends_on_marks());
        assert!(!q("from:x has:attachment").depends_on_marks());
    }

    #[test]
    fn subjects_sort_by_what_they_are_about() {
        assert_eq!(base_subject("Re: AW: Fwd:  Offer"), "offer");
        assert_eq!(base_subject("[list] Re: Hello"), "hello");
        assert_eq!(base_subject("Regarding X"), "regarding x");
        assert_eq!(base_subject("Re:"), "re:");
    }
    #[test]
    fn edges_stay_valid() {
        // Not on a day: one negated condition, in both protocols.
        let not_on = q("-on:2026-02-28");
        assert_eq!(
            not_on.terms,
            vec![Term {
                negate: true,
                cond: Cond::On(day(2026, 2, 28))
            }]
        );
        assert_eq!(not_on.to_imap().display(), "NOT (ON 28-Feb-2026)");
        assert_eq!(
            not_on.to_jmap(None)["conditions"][0]["conditions"][1]["before"],
            "2026-03-01T00:00:00Z"
        );
        // Years keep four digits and sizes fit 32 bits, whatever is typed.
        assert_eq!(q("older_than:3000y").to_imap().display(), "BEFORE 1-Jan-1970");
        assert_eq!(q("on:9999-12-31").to_imap().display(), "SINCE 31-Dec-9999");
        assert_eq!(q("larger:900g").to_imap().display(), "LARGER 4294967295");
    }

}
