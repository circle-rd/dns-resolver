use crate::error::{RegistryError, invalid};

const HOST_FN: &str = "Host(";

/// Extracts the arguments of every positive `Host(...)` matcher in a Traefik rule.
/// `HostRegexp(...)` and `HostSNI(...)` never match because they lack the `Host(` token.
/// Matchers preceded by `!` are negations and are skipped.
pub fn host_arguments(rule: &str) -> Result<Vec<String>, RegistryError> {
    let mut hosts = Vec::new();
    let mut cursor = 0;
    while let Some(offset) = rule[cursor..].find(HOST_FN) {
        let start = cursor + offset;
        let args_start = start + HOST_FN.len();
        cursor = args_start;
        if is_identifier_suffix(&rule[..start]) || rule[..start].trim_end().ends_with('!') {
            continue;
        }
        let (args, end) = parse_args(rule, args_start)?;
        hosts.extend(args);
        cursor = end;
    }
    Ok(hosts)
}

fn is_identifier_suffix(before: &str) -> bool {
    before
        .chars()
        .next_back()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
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
        let close = rule
            .get(body..)
            .and_then(|tail| tail.find(quote as char))
            .ok_or_else(malformed)?;
        values.push(rule[body..body + close].to_owned());
        index = skip_spaces(bytes, body + close + 1);
        match bytes.get(index) {
            Some(b',') => index += 1,
            Some(b')') => return Ok((values, index + 1)),
            _ => return Err(malformed()),
        }
    }
}

fn skip_spaces(bytes: &[u8], mut index: usize) -> usize {
    while bytes.get(index).is_some_and(|b| *b == b' ') {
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
}
