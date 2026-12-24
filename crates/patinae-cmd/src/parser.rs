//! Command parser using nom
//!
//! Parses command strings into structured `ParsedCommand` objects.
//!
//! # Supported Syntax
//!
//! - Simple commands: `load file.pdb`
//! - Named arguments: `load file.pdb, object=mol`
//! - Mixed: `color red, selection=all`
//! - Quoted strings: `load "path with spaces.pdb"`
//! - Selections with parens: `select (name CA and chain A)`
//! - Multiple commands: `load file.pdb; zoom; show cartoon`
//! - Legacy syntax: `select name=CA` -> `select name, CA`

use nom::{
    branch::alt,
    bytes::complete::{escaped, tag, take_till, take_while, take_while1},
    character::complete::{char, multispace0, none_of, one_of},
    combinator::{map, recognize},
    multi::{many0, separated_list0},
    number::complete::recognize_float,
    sequence::{delimited, pair, preceded},
    IResult, Parser,
};

use crate::args::{ArgValue, ParsedCommand};
use crate::error::ParseError;

/// Normalize line continuations in a script/command string.
///
/// Handles:
/// - `\` followed by newline (standard line continuation)
/// - `\` followed by whitespace (collapsed line continuation, e.g. when newlines are removed)
///
/// This allows multi-line commands like:
/// ```text
/// set_view (\
///   1.0, 0.0, 0.0,\
///   0.0, 1.0, 0.0)
/// ```
fn normalize_continuations(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '\\' {
            // Check what follows the backslash
            if let Some(&next) = chars.peek() {
                if next == '\n' || (next == '\r' && chars.clone().nth(1) == Some('\n')) {
                    if next == '\r' {
                        chars.next();
                    }
                    chars.next();
                    // Also skip any leading whitespace on next line
                    while chars.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
                        chars.next();
                    }
                    continue;
                } else if next == ' ' || next == '\t' {
                    // Skip \ followed by whitespace (collapsed continuation)
                    chars.next();
                    // Skip any additional whitespace
                    while chars.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
                        chars.next();
                    }
                    continue;
                }
            }
        }
        result.push(c);
    }
    result
}

/// Join lines that end with backslash (line continuation).
///
/// This handles standard line continuation syntax where a line ending with `\`
/// continues on the next line. This is useful for preprocessing script files
/// before line-by-line execution.
///
/// # Example
/// ```
/// use patinae_cmd::join_continued_lines;
///
/// let input = "set_view (\\\n  1.0, 2.0)";
/// let result = join_continued_lines(input);
/// assert!(result.contains("set_view"));
/// assert!(result.contains("1.0"));
/// ```
pub fn join_continued_lines(script: &str) -> String {
    let mut result = String::with_capacity(script.len());
    let mut continuation = false;

    for line in script.lines() {
        if continuation {
            // Continuing from previous line - add a space instead of newline
            result.push(' ');
        }

        if line.trim_end().ends_with('\\') {
            // Line continues - add without trailing backslash
            let trimmed = line.trim_end().trim_end_matches('\\');
            result.push_str(trimmed);
            continuation = true;
        } else {
            result.push_str(line);
            result.push('\n');
            continuation = false;
        }
    }
    result
}

/// Parse a single command from a string
///
/// # Example
/// ```
/// use patinae_cmd::parse_command;
///
/// let cmd = parse_command("load protein.pdb, object=mol").unwrap();
/// assert_eq!(cmd.name, "load");
/// assert_eq!(cmd.get_str(0), Some("protein.pdb"));
/// assert_eq!(cmd.get_named_str("object"), Some("mol"));
/// ```
pub fn parse_command(input: &str) -> Result<ParsedCommand, ParseError> {
    parse_with_syntax(input, |_| crate::ArgumentSyntax::Pml)
}

pub(crate) fn parse_with_syntax(
    input: &str,
    syntax: impl Fn(&str) -> crate::ArgumentSyntax,
) -> Result<ParsedCommand, ParseError> {
    let input = input.trim();
    if input.is_empty() {
        return Err(ParseError::empty_command());
    }
    let (tail, name) = parse_command_name(input).map_err(ParseError::from)?;
    if syntax(name) == crate::ArgumentSyntax::Verbatim {
        let tail = tail.trim_start();
        return Ok(ParsedCommand {
            name: name.into(),
            args: if tail.is_empty() {
                Vec::new()
            } else {
                vec![(None, ArgValue::String(tail.into()))]
            },
            raw_args: (!tail.is_empty()).then(|| tail.into()),
        });
    }
    let input = normalize_continuations(input);
    match parse_single_command(input.trim()) {
        Ok(("", cmd)) => Ok(cmd),
        Ok((remaining, _)) => Err(ParseError::generic(format!(
            "unexpected trailing input: '{remaining}'"
        ))),
        Err(e) => Err(e.into()),
    }
}

/// Parse multiple commands separated by semicolons or newlines
///
/// # Example
/// ```
/// use patinae_cmd::parse_commands;
///
/// let cmds = parse_commands("load file.pdb; zoom; show cartoon").unwrap();
/// assert_eq!(cmds.len(), 3);
/// assert_eq!(cmds[0].name, "load");
/// assert_eq!(cmds[1].name, "zoom");
/// assert_eq!(cmds[2].name, "show");
/// ```
pub fn parse_commands(input: &str) -> Result<Vec<ParsedCommand>, ParseError> {
    parse_steps(input, |_| crate::ArgumentSyntax::Pml)
        .map(|steps| steps.into_iter().map(|(_, command)| command).collect())
        .map_err(|(_, error)| error)
}

// Command dispatch and PML share splitting, syntax selection, and source locations.
pub(crate) fn parse_steps(
    input: &str,
    syntax: impl Fn(&str) -> crate::ArgumentSyntax,
) -> Result<Vec<(usize, ParsedCommand)>, (usize, ParseError)> {
    let mut steps = Vec::new();
    let mut current = input;
    let mut line = 1;
    while let Some((command, rest)) = split_command(current, &syntax, true) {
        if !command.is_empty() {
            steps.push((
                line,
                parse_with_syntax(command, &syntax).map_err(|error| (line, error))?,
            ));
        }
        line += current[..current.len() - rest.len()].matches('\n').count();
        current = rest;
    }
    Ok(steps)
}

/// Split off one step, returning empty text for comments and empty commands.
pub(crate) fn split_command(
    input: &str,
    syntax: impl Fn(&str) -> crate::ArgumentSyntax,
    eof: bool,
) -> Option<(&str, &str)> {
    if input.is_empty() {
        return None;
    }
    let command = input.trim_start_matches(|c: char| c.is_whitespace() && c != '\n');
    let comment = command.starts_with('#');
    let separator = if comment {
        input.find('\n')
    } else if parse_command_name(command)
        .is_ok_and(|(_, name)| syntax(name) == crate::ArgumentSyntax::Verbatim)
    {
        // The language adapter owns semicolons and escaped newlines.
        input
            .match_indices('\n')
            .find_map(|(i, _)| (!input[..i].trim_end_matches('\r').ends_with('\\')).then_some(i))
    } else {
        pml_separator(input, &[';', '\n'])
    };
    let (step, rest) = match separator {
        Some(end) => (&input[..end], &input[end + 1..]),
        None if eof => (input, ""),
        None => return None,
    };
    Some((if comment { "" } else { step.trim() }, rest))
}

/// Find a delimiter outside quoted strings and nested groups.
fn pml_separator(input: &str, delimiters: &[char]) -> Option<usize> {
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut string_char = '"';
    let mut chars = input.char_indices().peekable();

    while let Some((i, c)) = chars.next() {
        if in_string {
            if c == '\\' {
                // Skip escaped character
                chars.next();
            } else if c == string_char {
                in_string = false;
            }
        } else {
            match c {
                '"' | '\'' => {
                    in_string = true;
                    string_char = c;
                }
                _ if depth == 0 && delimiters.contains(&c) => return Some(i),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth = depth.saturating_sub(1),
                '\\' if chars.peek().is_some_and(|(_, next)| *next == '\n') => {
                    chars.next();
                }
                '\\' if input[i + 1..].starts_with("\r\n") => {
                    chars.next();
                    chars.next();
                }
                _ => {}
            }
        }
    }

    None
}

#[test]
fn stream_separators_follow_pml_and_verbatim_syntax() {
    use crate::ArgumentSyntax::{Pml, Verbatim};

    let syntax = |name: &str| if name == "raw" { Verbatim } else { Pml };
    for (source, first) in [
        ("raw a;b\\\r\nc;d\r\nnext\n", "raw a;b\\\r\nc;d"),
        ("hello A\\\r\nB;next\n", "hello A\\\r\nB"),
        ("select (a\n or b);next", "select (a\n or b)"),
        ("hello \"a;b\nc\";next", "hello \"a;b\nc\""),
        ("  # 'ignore;this\nnext", ""),
        ("command )\nnext", "command )"),
    ] {
        assert_eq!(split_command(source, syntax, false).unwrap().0, first);
    }
    assert_eq!(split_command("raw a;b\\\n", syntax, false), None);
    assert_eq!(split_command("select (a\n", syntax, false), None);
    let parsed = parse_steps("hello A\\\r\nB\r\n", syntax).unwrap();
    assert_eq!(parsed[0].1.get_str(0), Some("AB"));
}

/// Parse a single command (name and arguments)
fn parse_single_command(input: &str) -> IResult<&str, ParsedCommand> {
    let (input, _) = multispace0(input)?;
    let (input, name) = parse_command_name(input)?;
    let (input, _) = multispace0(input)?;
    let raw_arg_text = input;

    // Parse arguments if present
    let (input, args) = if input.is_empty() || input.starts_with(';') || input.starts_with('\n') {
        (input, Vec::new())
    } else {
        parse_arguments(input)?
    };
    let raw_args = (!args.is_empty()).then(|| {
        raw_arg_text[..raw_arg_text.len() - input.len()]
            .trim_end()
            .to_string()
    });

    Ok((
        input,
        ParsedCommand {
            name: name.to_string(),
            args,
            raw_args,
        },
    ))
}

/// Parse an identifier or a single punctuation alias, independent of its owner.
fn parse_command_name(input: &str) -> IResult<&str, &str> {
    alt((
        recognize(pair(
            take_while1(|c: char| c.is_alphanumeric() || c == '_'),
            take_while(|c: char| c.is_alphanumeric() || c == '_' || c == '.'),
        )),
        recognize(none_of(
            "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_ \t\r\n;#\"'",
        )),
    ))
    .parse(input)
}

/// Parse command arguments (comma-separated or space-separated list)
///
/// Both comma and space are accepted as argument separators in many commands.
/// For example, `mset 1 x60` uses space separation while `color red, chain A`
/// uses comma separation. This parser handles both.
fn parse_arguments(input: &str) -> IResult<&str, Vec<(Option<String>, ArgValue)>> {
    let (input, first) = parse_argument(input)?;

    // Try comma-separated args first, then fall back to space-separated
    let (input, rest) = many0(preceded(
        alt((
            // Comma separator (with optional whitespace)
            map((multispace0, char(','), multispace0), |_| ()),
            // Space separator (only whitespace, no comma) — must have at least one space
            // Only match if the next char is not a comma or end-of-input
            map(take_while1(|c: char| c == ' ' || c == '\t'), |_| ()),
        )),
        parse_argument,
    ))
    .parse(input)?;

    let mut args = vec![first];
    args.extend(rest);
    Ok((input, args))
}

/// Parse a single argument (possibly named)
fn parse_argument(input: &str) -> IResult<&str, (Option<String>, ArgValue)> {
    let (input, _) = multispace0(input)?;

    // Try to parse as named argument (name=value)
    if let Ok((remaining, (name, value))) = (parse_named_prefix, parse_arg_value).parse(input) {
        return Ok((remaining, (Some(name.to_string()), value)));
    }

    // Parse as positional argument
    let (input, value) = parse_arg_value(input)?;
    Ok((input, (None, value)))
}

/// Parse the name and assignment sign of a named argument.
fn parse_named_prefix(input: &str) -> IResult<&str, &str> {
    let (input, name) = take_while1(|c: char| c.is_alphanumeric() || c == '_').parse(input)?;
    let (input, _) = (multispace0, char('='), multispace0).parse(input)?;
    Ok((input, name))
}

/// Parse an argument value
fn parse_arg_value(input: &str) -> IResult<&str, ArgValue> {
    alt((
        // Try parenthesized expression (selection or value list like set_view)
        map(parse_paren_expr, |s| ArgValue::String(s.to_string())),
        // Try bracketed list
        parse_list,
        // Try quoted string
        map(parse_quoted_string, ArgValue::String),
        // Try number
        parse_number,
        // Try boolean keywords
        parse_bool,
        // Try unquoted string/identifier
        map(parse_unquoted_value, |s| ArgValue::String(s.to_string())),
    ))
    .parse(input)
}

/// A group can stand alone (set_view, consecutive selections) or start a
/// larger selection. Once an operator follows, keep even an incomplete operand
/// for the selection parser to validate.
fn parse_paren_expr(input: &str) -> IResult<&str, &str> {
    let (inner, _) = char('(').parse(input)?;
    let close = pml_separator(inner, &[')']).unwrap_or(inner.len());
    let (rest, _) = char(')').parse(&inner[close..])?;
    let group = &input[..input.len() - rest.len()];

    if !patinae_select::starts_selection_continuation(rest) {
        return Ok((rest, group));
    }
    // Whitespace can introduce a signed number or a named argument whose
    // name is also an operator, e.g. "(all) -2" or "(all) in=2".
    let next = rest.trim_start_matches([' ', '\t']);
    if next.len() != rest.len() && (parse_number(next).is_ok() || parse_named_prefix(next).is_ok())
    {
        return Ok((rest, group));
    }

    let end = pml_separator(rest, &[',', ';', '\n', '\r', '[', ']']).unwrap_or(rest.len());
    let expr = input[..group.len() + end].trim_end();
    Ok((&input[expr.len()..], expr))
}

#[test]
fn parenthesized_selection_stays_one_argument() {
    for expr in [
        "(resi 1) within 3 of (resi 2)",
        "(all) BE. 5 of (chain A)",
        "(all) near_to 2 of (name CA)",
        "(a) AND\t(b) or (c)",
        "(a)&(b)",
        "(a) within 3 of",
        r#"(a) and (name "C,A" or (chain "x\"),y"))"#,
    ] {
        let args = format!("hit, {expr}, quiet=1");
        let cmd = parse_command(&format!("select {args}")).unwrap();
        assert_eq!(cmd.arg_count(), 3, "{expr}");
        assert_eq!(cmd.get_str(1), Some(expr));
        assert_eq!(cmd.get_named_int("quiet"), Some(1));
        assert_eq!(cmd.raw_args(), Some(args.as_str()));
    }
}

#[test]
fn parenthesized_selection_respects_pml_boundaries() {
    let expr = "(all) w. 5 of (chain 'A,B;C'\n or (resi 2))";
    let input = format!("select hit, selection={expr}; zoom (hit) -2\nraw (a) within 3 of (b); c");
    let steps = parse_steps(&input, |name| match name {
        "raw" => crate::ArgumentSyntax::Verbatim,
        _ => crate::ArgumentSyntax::Pml,
    })
    .unwrap();
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[0].1.arg_count(), 2);
    assert_eq!(steps[0].1.get_named_str("selection"), Some(expr));
    assert_eq!(steps[1].1.get_int(1), Some(-2));
    assert_eq!(steps[2].1.get_str(0), Some("(a) within 3 of (b); c"));

    for second in ["(resi 2)", "within_group", "resi 2"] {
        let cmd = parse_command(&format!("rmsd (resi 1) {second}")).unwrap();
        assert_eq!(cmd.get_str(1), Some(second));
    }
    let cmd = parse_command("rmsd (resi 1), within 3 of (resi 2)").unwrap();
    assert_eq!(cmd.get_str(1), Some("within 3 of (resi 2)"));
    let cmd = parse_command("command (a) in=2").unwrap();
    assert_eq!(cmd.get_named_int("in"), Some(2));
    let cmd = parse_command("set_view (1, 2, 3), [1, 2]").unwrap();
    assert_eq!(cmd.get_str(0), Some("(1, 2, 3)"));
    assert!(matches!(cmd.get_arg(1), Some(ArgValue::List(items)) if items.len() == 2));
}

/// Parse a bracketed list
fn parse_list(input: &str) -> IResult<&str, ArgValue> {
    let (input, _) = char('[').parse(input)?;
    let (input, _) = multispace0(input)?;
    let (input, items) =
        separated_list0((multispace0, char(','), multispace0), parse_arg_value).parse(input)?;
    let (input, _) = multispace0(input)?;
    let (input, _) = char(']').parse(input)?;

    Ok((input, ArgValue::List(items)))
}

/// Parse a quoted string (single or double quotes)
fn parse_quoted_string(input: &str) -> IResult<&str, String> {
    alt((
        // Double-quoted string
        map(
            delimited(
                char('"'),
                escaped(none_of("\"\\"), '\\', one_of("\"\\nrt")),
                char('"'),
            ),
            |s: &str| unescape_string(s),
        ),
        // Single-quoted string
        map(
            delimited(
                char('\''),
                escaped(none_of("'\\"), '\\', one_of("'\\nrt")),
                char('\''),
            ),
            |s: &str| unescape_string(s),
        ),
        // Triple-quoted strings (for multi-line)
        map(
            delimited(tag("'''"), take_till(|c| c == '\''), tag("'''")),
            |s: &str| s.to_string(),
        ),
        map(
            delimited(tag("\"\"\""), take_till(|c| c == '"'), tag("\"\"\"")),
            |s: &str| s.to_string(),
        ),
        // escaped() requires content. Match empty strings after the longer delimiters.
        map(alt((tag("\"\""), tag("''"))), |_| String::new()),
    ))
    .parse(input)
}

#[test]
fn empty_quoted_arguments_keep_their_positions() {
    let args = parse_command(r#"scene s, store, "", 1, 0"#).unwrap();
    assert_eq!(args.get_str(2), Some(""));
    assert_eq!(args.get_int(4), Some(0));
    let named = parse_command("scene s, store, message=''").unwrap();
    assert_eq!(named.get_named_str("message"), Some(""));
    let triple = parse_command(r#"scene s, store, """step, one""""#).unwrap();
    assert_eq!(triple.get_str(2), Some("step, one"));
}

/// Characters that, when following a number, indicate the number is part of a
/// larger token (identifier or selection macro notation) rather than a standalone
/// numeric argument.
///
/// This list is coupled to `patinae-select`'s macro parser: any character that can
/// appear inside a slash-macro field must be listed here so the command parser
/// keeps the whole expression (e.g. `1/CA`, `1+5/CA`, `1:5/CA`) as a single
/// string argument.
const SELECTION_CONTINUATION_CHARS: &[char] = &['/', '+', '-', ':'];

/// Parse a number (int or float)
fn parse_number(input: &str) -> IResult<&str, ArgValue> {
    let (remaining, num_str) = recognize_float(input)?;

    // Check if it's followed by a valid separator or end
    if !remaining.is_empty() {
        let next_char = remaining.chars().next().unwrap();
        if next_char.is_alphanumeric()
            || next_char == '_'
            || next_char == '.'
            || SELECTION_CONTINUATION_CHARS.contains(&next_char)
        {
            // Not a standalone number — it's part of an identifier ("chain1"),
            // selection macro notation ("1/CA", "100-200/CA"), or
            // a selection list/range ("1+5/CA", "1-28/CA", "1:5/CA")
            return Err(nom::Err::Error(nom::error::Error::new(
                input,
                nom::error::ErrorKind::Float,
            )));
        }
    }

    // Try to parse as integer first
    if let Ok(i) = num_str.parse::<i64>() {
        return Ok((remaining, ArgValue::Int(i)));
    }

    // Parse as float
    if let Ok(f) = num_str.parse::<f64>() {
        return Ok((remaining, ArgValue::Float(f)));
    }

    Err(nom::Err::Error(nom::error::Error::new(
        input,
        nom::error::ErrorKind::Float,
    )))
}

/// Parse boolean keywords
fn parse_bool(input: &str) -> IResult<&str, ArgValue> {
    let (remaining, keyword) = alt((
        tag("true"),
        tag("false"),
        tag("yes"),
        tag("no"),
        tag("on"),
        tag("off"),
    ))
    .parse(input)?;

    // Ensure word boundary - next char must not be alphanumeric or underscore
    if !remaining.is_empty() {
        let next_char = remaining.chars().next().unwrap();
        if next_char.is_alphanumeric() || next_char == '_' {
            return Err(nom::Err::Error(nom::error::Error::new(
                input,
                nom::error::ErrorKind::Tag,
            )));
        }
    }

    let value = match keyword {
        "true" | "yes" | "on" => ArgValue::Bool(true),
        "false" | "no" | "off" => ArgValue::Bool(false),
        _ => unreachable!(),
    };

    Ok((remaining, value))
}

/// Parse an unquoted value (stops at comma, semicolon, or whitespace before named arg)
fn parse_unquoted_value(input: &str) -> IResult<&str, &str> {
    // Take characters until we hit a delimiter
    take_while1(|c: char| !matches!(c, ',' | ';' | '\n' | '\r'))
        .parse(input)
        .map(|(remaining, value)| (remaining, value.trim_end()))
}

/// Unescape a string (handle \n, \t, etc.)
fn unescape_string(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars();

    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => result.push('\n'),
                Some('r') => result.push('\r'),
                Some('t') => result.push('\t'),
                Some('\\') => result.push('\\'),
                Some('"') => result.push('"'),
                Some('\'') => result.push('\''),
                Some(c) => {
                    result.push('\\');
                    result.push(c);
                }
                None => result.push('\\'),
            }
        } else {
            result.push(c);
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_simple_command() {
        let cmd = parse_command("zoom").unwrap();
        assert_eq!(cmd.name, "zoom");
        assert_eq!(cmd.args.len(), 0);
    }

    #[test]
    fn test_command_with_arg() {
        let cmd = parse_command("load protein.pdb").unwrap();
        assert_eq!(cmd.name, "load");
        assert_eq!(cmd.get_str(0), Some("protein.pdb"));
    }

    #[test]
    fn test_command_with_named_arg() {
        let cmd = parse_command("load protein.pdb, object=mol").unwrap();
        assert_eq!(cmd.name, "load");
        assert_eq!(cmd.get_str(0), Some("protein.pdb"));
        assert_eq!(cmd.get_named_str("object"), Some("mol"));
    }

    #[test]
    fn test_raw_args_preserve_expressions() {
        let cmd = parse_command("alter name CA, b=random.random()").unwrap();
        assert_eq!(cmd.name, "alter");
        assert_eq!(cmd.raw_args(), Some("name CA, b=random.random()"));

        let cmd = parse_command("alter chain A, chain='B'").unwrap();
        assert_eq!(cmd.name, "alter");
        assert_eq!(cmd.raw_args(), Some("chain A, chain='B'"));
    }

    #[test]
    fn test_quoted_string() {
        let cmd = parse_command(r#"load "path with spaces.pdb""#).unwrap();
        assert_eq!(cmd.get_str(0), Some("path with spaces.pdb"));
    }

    #[test]
    fn test_selection_in_parens() {
        let cmd = parse_command("color red, (name CA and chain A)").unwrap();
        assert_eq!(cmd.name, "color");
        assert_eq!(cmd.get_str(0), Some("red"));
        assert_eq!(cmd.get_str(1), Some("(name CA and chain A)"));
    }

    #[test]
    fn test_numbers() {
        let cmd = parse_command("set sphere_scale, 0.5").unwrap();
        assert_eq!(cmd.get_float(1), Some(0.5));

        let cmd = parse_command("frame 10").unwrap();
        assert_eq!(cmd.get_int(0), Some(10));
    }

    #[test]
    fn test_multiple_commands() {
        let cmds = parse_commands("load file.pdb; zoom; show cartoon").unwrap();
        assert_eq!(cmds.len(), 3);
        assert_eq!(cmds[0].name, "load");
        assert_eq!(cmds[1].name, "zoom");
        assert_eq!(cmds[2].name, "show");
    }

    #[test]
    fn test_command_with_comment() {
        let cmds = parse_commands("# This is a comment\nload file.pdb").unwrap();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].name, "load");
    }

    #[test]
    fn test_util_command() {
        let cmd = parse_command("util.cbag all").unwrap();
        assert_eq!(cmd.name, "util.cbag");
        assert_eq!(cmd.get_str(0), Some("all"));
    }

    #[test]
    fn test_list_argument() {
        let cmd = parse_command("set_view [1.0, 0.0, 0.0]").unwrap();
        if let Some(ArgValue::List(items)) = cmd.get_arg(0) {
            assert_eq!(items.len(), 3);
        } else {
            panic!("Expected list argument");
        }
    }

    #[test]
    fn test_float3_bracketed() {
        // set stick_color, [1.0, 1.0, 1.0] — brackets should keep the list as one argument
        let cmd = parse_command("set stick_color, [1.0, 1.0, 1.0]").unwrap();
        assert_eq!(cmd.name, "set");
        assert_eq!(cmd.get_str(0), Some("stick_color"));
        if let Some(ArgValue::List(items)) = cmd.get_arg(1) {
            assert_eq!(items.len(), 3);
        } else {
            panic!("Expected list argument for bracketed Float3");
        }
    }

    #[test]
    fn test_float3_comma_separated() {
        // set stick_color, 1.0, 1.0, 1.0 — three separate float args (assembled by set command)
        let cmd = parse_command("set stick_color, 1.0, 1.0, 1.0").unwrap();
        assert_eq!(cmd.name, "set");
        assert_eq!(cmd.get_str(0), Some("stick_color"));
        assert_eq!(cmd.get_float(1), Some(1.0));
        assert_eq!(cmd.get_float(2), Some(1.0));
        assert_eq!(cmd.get_float(3), Some(1.0));
    }

    #[test]
    fn test_selection_with_not_operator() {
        // "not" should not be partially matched as "no" (boolean)
        let cmd = parse_command("select nca, not (chain A)").unwrap();
        assert_eq!(cmd.name, "select");
        assert_eq!(cmd.get_str(0), Some("nca"));
        assert_eq!(cmd.get_str(1), Some("not (chain A)"));
    }

    #[test]
    fn test_selection_with_parens_and_or() {
        let cmd =
            parse_command("select sele, (chain A and resi 29) or (chain A and resi 31)").unwrap();
        assert_eq!(cmd.name, "select");
        assert_eq!(cmd.get_str(0), Some("sele"));
        assert_eq!(
            cmd.get_str(1),
            Some("(chain A and resi 29) or (chain A and resi 31)")
        );
    }

    #[test]
    fn test_bool_word_boundary() {
        // "no" as standalone boolean should still work
        let cmd = parse_command("set valence, no").unwrap();
        assert_eq!(cmd.name, "set");
        assert_eq!(cmd.get_bool(1), Some(false));

        // "on" as standalone boolean should still work
        let cmd = parse_command("set valence, on").unwrap();
        assert_eq!(cmd.get_bool(1), Some(true));

        // "notable" should not match "no" - it's an identifier
        let cmd = parse_command("select notable").unwrap();
        assert_eq!(cmd.get_str(0), Some("notable"));
    }

    #[test]
    fn test_line_continuation_with_newline() {
        // Backslash followed by newline should join lines
        let cmd = parse_command("set_view (\\\n  1.0, 2.0, 3.0)").unwrap();
        assert_eq!(cmd.name, "set_view");
        // The argument should be the parenthesized expression
        assert!(cmd.get_str(0).is_some());
    }

    #[test]
    fn test_line_continuation_collapsed() {
        // Backslash followed by space (collapsed continuation from copy-paste)
        let cmd = parse_command("set_view (\\ 1.0, 2.0,\\ 3.0)").unwrap();
        assert_eq!(cmd.name, "set_view");
        let arg = cmd.get_str(0).unwrap();
        // The backslashes should be stripped, leaving just the values
        assert!(arg.contains("1.0"));
        assert!(arg.contains("2.0"));
        assert!(arg.contains("3.0"));
        // Backslashes should not be present
        assert!(!arg.contains('\\'));
    }

    #[test]
    fn test_set_view_with_18_values() {
        // Full set_view command with collapsed line continuations (like from test.pml)
        let cmd = parse_command(
            "set_view (\\ 0.381124, -0.381788, -0.842011,\\ -0.911104, -0.309719, -0.271964,\\ -0.156954, 0.870811, -0.465889,\\ 0.0, 0.0, 639.042053,\\ -1.574999, -16.596998, 9.544001,\\ 561.162231, 794.801453, 14.0 )"
        ).unwrap();
        assert_eq!(cmd.name, "set_view");
        let arg = cmd.get_str(0).unwrap();
        // Should have all 18 values parseable (no backslashes blocking them)
        let s = arg.trim_matches(|c| c == '(' || c == ')');
        let values: Vec<f32> = s
            .split(',')
            .filter_map(|v| v.trim().parse::<f32>().ok())
            .collect();
        assert_eq!(
            values.len(),
            18,
            "Expected 18 values, got {}: {:?}",
            values.len(),
            values
        );
    }

    #[test]
    fn test_multiline_commands() {
        // Multiple commands with line continuation
        let cmds = parse_commands("set_view (\\\n  1.0, 2.0, 3.0)\nzoom").unwrap();
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].name, "set_view");
        assert_eq!(cmds[1].name, "zoom");
    }

    #[test]
    fn test_normalize_continuations() {
        // Test the normalization function directly
        assert_eq!(normalize_continuations("a\\\nb"), "ab");
        assert_eq!(normalize_continuations("a\\ b"), "ab");
        assert_eq!(normalize_continuations("a\\  b"), "ab");
        assert_eq!(normalize_continuations("a\\\n  b"), "ab");
        // Regular backslash (not followed by newline or space) should be preserved
        assert_eq!(normalize_continuations("a\\xb"), "a\\xb");
    }

    #[test]
    fn test_set_view_multiline_exact_format() {
        // Exact format from test.pml with actual newlines
        let input = r#"set_view (\ 0.381124,    -0.381788,    -0.842011,\
           -0.911104,    -0.309719,    -0.271964,\
           -0.156954,     0.870811,    -0.465889,\
            0.000000,     0.000000,   639.042053,\
           -1.574999,   -16.596998,     9.544001,\
            561.162231,   794.801453,   14.000000 )"#;

        let cmd = parse_command(input).unwrap();
        assert_eq!(cmd.name, "set_view");
        let arg = cmd.get_str(0).unwrap();

        // Should have all 18 values parseable
        let s = arg.trim_matches(|c| c == '(' || c == ')');
        let values: Vec<f32> = s
            .split(',')
            .filter_map(|v| v.trim().parse::<f32>().ok())
            .collect();
        assert_eq!(
            values.len(),
            18,
            "Expected 18 values, got {}: {:?}",
            values.len(),
            values
        );
    }

    #[test]
    fn test_parse_commands_full_test_pml() {
        // Full test.pml content
        let input = r#"load ~/Downloads/1IGT.cif
as sticks
set_view (\ 0.381124,    -0.381788,    -0.842011,\
           -0.911104,    -0.309719,    -0.271964,\
           -0.156954,     0.870811,    -0.465889,\
            0.000000,     0.000000,   639.042053,\
           -1.574999,   -16.596998,     9.544001,\
            561.162231,   794.801453,   14.000000 )
fixture 1920, 1080, filename=test.png"#;

        let cmds = parse_commands(input).unwrap();
        assert_eq!(cmds.len(), 4, "Expected 4 commands");
        assert_eq!(cmds[0].name, "load");
        assert_eq!(cmds[1].name, "as");
        assert_eq!(cmds[2].name, "set_view");
        assert_eq!(cmds[3].name, "fixture");
    }

    // ========================================================================
    // join_continued_lines tests
    // ========================================================================

    #[test]
    fn test_join_continued_lines_simple() {
        let input = "line1\\\nline2";
        let result = join_continued_lines(input);
        assert_eq!(result.trim(), "line1 line2");
    }

    #[test]
    fn test_join_continued_lines_multiple() {
        let input = "set_view (\\\n  1.0, 2.0,\\\n  3.0)";
        let result = join_continued_lines(input);
        // Should join all three lines
        assert!(result.contains("set_view"));
        assert!(result.contains("1.0"));
        assert!(result.contains("3.0"));
        // Should only have one line (newlines removed)
        assert_eq!(result.lines().count(), 1);
    }

    #[test]
    fn test_join_continued_lines_no_continuation() {
        let input = "line1\nline2\nline3";
        let result = join_continued_lines(input);
        assert_eq!(result.lines().count(), 3);
    }

    #[test]
    fn test_join_continued_lines_preserves_content() {
        let input = "load file.pdb\nzoom\nshow cartoon";
        let result = join_continued_lines(input);
        let lines: Vec<&str> = result.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "load file.pdb");
        assert_eq!(lines[1], "zoom");
        assert_eq!(lines[2], "show cartoon");
    }

    #[test]
    fn test_join_continued_lines_test_pml_format() {
        // Exact format from test.pml
        let input = r#"load ~/Downloads/1IGT.cif
as sticks
set_view (\ 0.381124,    -0.381788,    -0.842011,\
           -0.911104,    -0.309719,    -0.271964,\
           -0.156954,     0.870811,    -0.465889,\
            0.000000,     0.000000,   639.042053,\
           -1.574999,   -16.596998,     9.544001,\
            561.162231,   794.801453,   14.000000 )
fixture 1920, 1080, filename=test.png"#;

        let result = join_continued_lines(input);
        let lines: Vec<&str> = result.lines().collect();

        // Should have 4 lines: load, as, set_view (joined), fixture
        assert_eq!(lines.len(), 4, "Expected 4 lines, got {}", lines.len());
        assert!(lines[0].starts_with("load"));
        assert!(lines[1].starts_with("as"));
        assert!(lines[2].starts_with("set_view"));
        assert!(lines[3].starts_with("fixture"));

        // The set_view line should contain all values
        assert!(lines[2].contains("0.381124"));
        assert!(lines[2].contains("14.000000"));
    }

    #[test]
    fn test_slash_macro_as_argument() {
        // Selection macro notation should be kept as a single string argument
        let cmd = parse_command("indicate 1/CA").unwrap();
        assert_eq!(cmd.name, "indicate");
        assert_eq!(cmd.get_str(0), Some("1/CA"));

        let cmd = parse_command("indicate 1+5/CA").unwrap();
        assert_eq!(cmd.name, "indicate");
        assert_eq!(cmd.get_str(0), Some("1+5/CA"));

        let cmd = parse_command("indicate 1-28/CA").unwrap();
        assert_eq!(cmd.name, "indicate");
        assert_eq!(cmd.get_str(0), Some("1-28/CA"));

        let cmd = parse_command("indicate ////3-5/CA").unwrap();
        assert_eq!(cmd.name, "indicate");
        assert_eq!(cmd.get_str(0), Some("////3-5/CA"));

        // Colon-range macro notation
        let cmd = parse_command("indicate ////1:5/CA").unwrap();
        assert_eq!(cmd.name, "indicate");
        assert_eq!(cmd.get_str(0), Some("////1:5/CA"));
    }

    #[test]
    fn test_slash_as_command_name() {
        // A punctuation command name is preserved without resolving its registration.
        let cmd = parse_command("/print('hello')").unwrap();
        assert_eq!(cmd.name, "/");
        assert_eq!(cmd.get_str(0), Some("print('hello')"));

        let cmd = parse_command("/x = 42").unwrap();
        assert_eq!(cmd.name, "/");
    }
}
