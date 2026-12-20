//! Cleaning text that outside senders control before the model reads it.

/// Characters that break a line or reorder what is shown: control
/// characters, the Unicode line and paragraph separators, bidi controls,
/// and invisible marks. The zero-width joiner stays, since emoji use it.
pub fn is_line_breaking(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}'
                | '\u{2029}'
                | '\u{200b}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}'
                | '\u{feff}'
        )
}

/// Text on one line: line-breaking characters become spaces. Encoded
/// words can carry CR/LF, and a sender could use them to add fake lines
/// (another UID, a "tags:" line) to a tool result.
pub fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if is_line_breaking(c) { ' ' } else { c })
        .collect()
}

/// A field inside a `a | b | c` result line: one line, and `|` swapped for
/// a look-alike so a subject can't fake the fields after it.
pub fn field(s: &str) -> String {
    one_line(s).replace('|', "¦")
}
