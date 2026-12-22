use crate::error::{RegistryError, invalid};

const HOST_FN: &[u8] = b"Host(";

/// Extracts the arguments of every positive `Host(...)` matcher in a Traefik rule.
/// `HostRegexp(...)` and `HostSNI(...)` never match because they lack the `Host(` token.
/// Matchers preceded by `!` are negations and are skipped. Quoted arguments are opaque: a
/// `Host(` inside a quoted value is not a matcher.
pub fn host_arguments(rule: &str) -> Result<Vec<String>, RegistryError> {
    let bytes = rule.as_bytes();
    let mut hosts = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            quote @ (b'`' | b'"') => {
                index = skip_quoted(bytes, index, quote)?;
            }
            _ if bytes[index..].starts_with(HOST_FN) && is_matcher_start(bytes, index) => {
                let (args, end) = parse_args(rule, index + HOST_FN.len())?;
                hosts.extend(args);
                index = end;
            }
            _ => index += 1,
        }
    }
    Ok(hosts)
}

fn is_matcher_start(bytes: &[u8], start: usize) -> bool {
    let before = &bytes[..start];
    let identifier_suffix = before
        .last()
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
    let negated = before
        .iter()
        .rev()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|b| *b == b'!');
    !identifier_suffix && !negated
}

fn skip_quoted(bytes: &[u8], open: usize, quote: u8) -> Result<usize, RegistryError> {
    let close = find_closing_quote(bytes, open + 1, quote)
        .ok_or_else(|| invalid("router rule", "unterminated quoted value"))?;
    Ok(close + 1)
}

/// Index of the closing quote for a value opened at `open - 1`. A backslash escapes the next
/// byte inside a double-quoted value (`"`); backtick values have no escapes.
fn find_closing_quote(bytes: &[u8], mut index: usize, quote: u8) -> Option<usize> {
    while let Some(&byte) = bytes.get(index) {
        if quote == b'"' && byte == b'\\' {
            index += 2;
            continue;
        }
        if byte == quote {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn parse_args(rule: &str, mut index: usize) -> Result<(Vec<String>, usize), RegistryError> {
    let bytes = rule.as_bytes();
    let malformed = || invalid("router rule", "malformed Host() matcher");
    let mut values = Vec::new();
    loop {
        index = skip_spaces(bytes, index);
        let quote = *bytes.get(index).ok_or_else(malformed)?;
        if quote != b'`' && quote != b'"' {
            return Err(malformed());
        }
        let body = index + 1;
        let close = find_closing_quote(bytes, body, quote).ok_or_else(malformed)?;
        values.push(rule[body..close].to_owned());
        index = skip_spaces(bytes, close + 1);
        match bytes.get(index) {
            Some(b',') => index += 1,
            Some(b')') => return Ok((values, index + 1)),
            _ => return Err(malformed()),
        }
    }
}

fn skip_spaces(bytes: &[u8], mut index: usize) -> usize {
    while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
        index += 1;
    }
    index
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::host_arguments;

    #[test]
    fn single_host() {
        let hosts = host_arguments("Host(`svc.a.com`)").expect("rule");
        assert_eq!(hosts, vec!["svc.a.com"]);
    }

    #[test]
    fn or_of_hosts() {
        let hosts = host_arguments("Host(`a.a.com`) || Host(`b.a.com`)").expect("rule");
        assert_eq!(hosts, vec!["a.a.com", "b.a.com"]);
    }

    #[test]
    fn multi_argument_host() {
        let hosts = host_arguments("Host(`a.a.com`, `b.a.com`)").expect("rule");
        assert_eq!(hosts, vec!["a.a.com", "b.a.com"]);
    }

    #[test]
    fn host_with_path_condition() {
        let hosts = host_arguments("PathPrefix(`/x`) && Host(`a.a.com`)").expect("rule");
        assert_eq!(hosts, vec!["a.a.com"]);
    }

    #[test]
    fn regexp_and_sni_are_ignored() {
        let hosts = host_arguments("HostRegexp(`{sub:.+}.a.com`) || HostSNI(`*`)").expect("rule");
        assert!(hosts.is_empty());
    }

    #[test]
    fn negated_host_is_ignored() {
        let hosts = host_arguments("!Host(`secret.a.com`)").expect("rule");
        assert!(hosts.is_empty());
    }

    #[test]
    fn malformed_matcher_is_refused() {
        assert!(host_arguments("Host(a.a.com)").is_err());
        assert!(host_arguments("Host(`a.a.com`").is_err());
    }

    #[test]
    fn host_inside_quoted_argument_is_not_a_matcher() {
        let hosts = host_arguments("PathPrefix(`/Host(x`) && Host(`a.a.com`)").expect("rule");
        assert_eq!(hosts, vec!["a.a.com"]);
    }

    #[test]
    fn tabs_and_newlines_are_grammar_whitespace() {
        let hosts = host_arguments("Host(\n\t`a.a.com`,\t`b.a.com`\n)").expect("rule");
        assert_eq!(hosts, vec!["a.a.com", "b.a.com"]);
    }

    #[test]
    fn unterminated_quote_is_refused() {
        assert!(host_arguments("PathPrefix(`/x) && Host(`a.a.com`)").is_err());
    }

    #[test]
    fn escaped_quote_in_double_quoted_value_is_not_a_closer() {
        let rule = r#"Header(`X-Note`, "say \"Host(x\"") && Host(`a.a.com`)"#;
        let hosts = host_arguments(rule).expect("rule");
        assert_eq!(hosts, vec!["a.a.com"]);
    }

    #[test]
    fn escaped_quote_inside_host_argument_ends_at_the_real_closer() {
        let rule = r#"Host("a\"b.a.com", "c.a.com")"#;
        let hosts = host_arguments(rule).expect("rule");
        assert_eq!(hosts, vec![r#"a\"b.a.com"#, "c.a.com"]);
    }
}
