//! Host-name patterns: the rule a `hosts` grant and a model worker's
//! `egress` share.
//!
//! A `hosts` entry may also name one port.

use std::net::IpAddr;

/// Checks that `entry` is a host pattern: a whole host name, or `*.suffix`
/// for a domain and every host beneath it.
///
/// A pattern is labels of ASCII letters, digits, and `-`, joined by `.`. It
/// carries no scheme, path, or port, and is never an IP literal. Its last
/// label is not a number, decimal or `0x` hex, since a URL parser reads a
/// name that ends in one as an IP address.
///
/// # Errors
///
/// Returns why `entry` is not a host pattern, as a phrase that follows it,
/// such as `carries a port`.
pub fn host_pattern(entry: &str) -> Result<(), &'static str> {
    if entry.contains("://") {
        return Err("carries a scheme");
    }
    if entry.contains('/') {
        return Err("carries a path");
    }
    let name = entry.trim_prefix("*.");
    if name.starts_with('[') || name.parse::<IpAddr>().is_ok() {
        return Err("is an IP literal, not a host name");
    }
    if name.contains(':') {
        return Err("carries a port");
    }
    if !is_labelled(name) {
        return Err("is not a host name or `*.suffix`");
    }
    if ends_in_number(name) {
        return Err("ends in a numeric label, which reads as an IP address");
    }
    Ok(())
}

// A `hosts` entry: `*`, or a host pattern with an optional decimal port.
// The port is written as the number alone, so two spellings of one entry
// never differ.
pub fn host_grant(entry: &str) -> Result<(), &'static str> {
    // a scheme, a path, or an address reads as itself, not as a port
    if entry.contains("://")
        || entry.contains('/')
        || entry.trim_prefix("*.").starts_with('[')
        || entry.parse::<IpAddr>().is_ok()
    {
        return host_pattern(entry);
    }
    let (pattern, port) = split_port(entry);
    let Some(port) = port else {
        return host_pattern(pattern);
    };
    if pattern == "*" {
        return Err("names a port on `*`, which reaches every port already");
    }
    let number = port
        .parse::<u16>()
        .ok()
        .filter(|number| *number != 0 && port.bytes().all(|byte| byte.is_ascii_digit()));
    let Some(number) = number else {
        return Err("carries a port that is not a number from 1 to 65535");
    };
    if number.to_string() != port {
        return Err("writes its port with a leading zero");
    }
    host_pattern(pattern)
}

// whether the `hosts` entry reaches `host` on `port`; a check that knows no
// port is reached only by an entry that names none
pub fn grant_matches(entry: &str, host: &str, port: Option<u16>) -> bool {
    let (pattern, entry_port) = split_port(entry);
    entry_port.is_none_or(|entry_port| port.is_some() && entry_port.parse().ok() == port)
        && matches_host(pattern, host)
}

// whether every host and port `inner` reaches, `outer` reaches too
pub fn grant_covers(outer: &str, inner: &str) -> bool {
    let (outer, outer_port) = split_port(outer);
    let (inner, inner_port) = split_port(inner);
    (outer_port.is_none() || outer_port == inner_port) && covers_host(outer, inner)
}

// the entry reaching exactly what both reach, when anything is reached by both
pub fn grant_meet(a: &str, b: &str) -> Option<String> {
    let (a_pattern, a_port) = split_port(a);
    let (b_pattern, b_port) = split_port(b);
    if a_port.is_some() && b_port.is_some() && a_port != b_port {
        return None;
    }
    let port = a_port.or(b_port);
    let pattern = if covers_host(b_pattern, a_pattern) {
        a_pattern
    } else if covers_host(a_pattern, b_pattern) {
        b_pattern
    } else {
        return None;
    };
    Some(port.map_or_else(|| pattern.to_owned(), |port| format!("{pattern}:{port}")))
}

fn split_port(entry: &str) -> (&str, Option<&str>) {
    entry.rsplit_once(':').map_or((entry, None), |(pattern, port)| (pattern, Some(port)))
}

// A host matches as a plain name alone. A URL parser reads an IP literal or
// a numeric last label as an address, and drops a trailing dot before it
// looks, so none of those matches any pattern, `*` included.
pub fn matches_host(pattern: &str, host: &str) -> bool {
    if !is_labelled(host) || ends_in_number(host) {
        return false;
    }
    pattern == "*"
        || pattern.strip_prefix("*.").map_or_else(
            || host.eq_ignore_ascii_case(pattern),
            |domain| at_or_beneath(host, domain),
        )
}

// whether every host `inner` matches, `outer` matches too
pub fn covers_host(outer: &str, inner: &str) -> bool {
    outer == "*"
        || outer.strip_prefix("*.").map_or_else(
            || !inner.starts_with("*.") && outer.eq_ignore_ascii_case(inner),
            |domain| at_or_beneath(inner.trim_prefix("*."), domain),
        )
}

fn at_or_beneath(host: &str, domain: &str) -> bool {
    host.eq_ignore_ascii_case(domain)
        || host.len().checked_sub(domain.len() + 1).is_some_and(|dot| {
            host.as_bytes().get(dot) == Some(&b'.')
                && host.get(dot + 1..).is_some_and(|tail| tail.eq_ignore_ascii_case(domain))
        })
}

fn is_labelled(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

// the WHATWG URL parser's test, under which `0x` alone is the number zero
fn ends_in_number(name: &str) -> bool {
    let last = name.rsplit_once('.').map_or(name, |(_, last)| last);
    last.strip_prefix("0x").or_else(|| last.strip_prefix("0X")).map_or_else(
        || !last.is_empty() && last.bytes().all(|byte| byte.is_ascii_digit()),
        |hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit()),
    )
}
