//! Name patterns and WIT package names.

/// Whether `name` matches `pattern`, a whole name or a prefix that ends in `*`.
///
/// `*` alone matches every name, and matching is case-sensitive.
#[must_use]
pub fn matches(pattern: &str, name: &str) -> bool {
    pattern.strip_suffix('*').map_or(pattern == name, |prefix| name.starts_with(prefix))
}

/// The WIT package (`wasi:http`) of `specifier` (`wasi:http/types@0.3.0`).
#[doc(hidden)]
#[must_use]
pub fn wit_package(specifier: &str) -> &str {
    let package = specifier.split_once('/').map_or(specifier, |(package, _)| package);
    package.split_once('@').map_or(package, |(package, _)| package)
}

/// Whether `name` is a WIT package name (`namespace:name`).
#[doc(hidden)]
#[must_use]
pub fn is_wit_package(name: &str) -> bool {
    name.split_once(':')
        .is_some_and(|(namespace, package)| is_label(namespace) && is_label(package))
}

// WIT's `word ('-' word)*`, each word lowercase or uppercase throughout
pub fn is_label(text: &str) -> bool {
    text.split('-').all(|word| {
        let mut chars = word.chars();
        match chars.next() {
            Some(first) if first.is_ascii_lowercase() => {
                chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            }
            Some(first) if first.is_ascii_uppercase() => {
                chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            }
            _ => false,
        }
    })
}

// every prefix of a label is empty, a label, or a label and the `-` before
// its next word
pub fn is_label_prefix(text: &str) -> bool {
    text.is_empty() || is_label(text) || text.strip_suffix('-').is_some_and(is_label)
}

// the pattern matching exactly the names both match, when any name does
pub fn narrower<'a>(a: &'a str, b: &'a str) -> Option<&'a str> {
    if covers(b, a) {
        Some(a)
    } else if covers(a, b) {
        Some(b)
    } else {
        None
    }
}

pub fn covers(outer: &str, inner: &str) -> bool {
    outer.strip_suffix('*').map_or(outer == inner, |prefix| {
        inner.strip_suffix('*').unwrap_or(inner).starts_with(prefix)
    })
}

// Unit tests by design: the matcher and package grammar are pure functions
// shared across grants, admission, and host linking.
#[cfg(test)]
mod tests {
    use super::{is_wit_package, matches, wit_package};

    #[test]
    fn whole_name() {
        assert!(matches("HOME", "HOME"));
        assert!(!matches("HOME", "HOMEPATH"));
        assert!(!matches("HOME", "home"));
    }

    #[test]
    fn prefix() {
        assert!(matches("ORDERS_*", "ORDERS_URL"));
        assert!(matches("ORDERS_*", "ORDERS_"));
        assert!(!matches("ORDERS_*", "ORDERS"));
        assert!(matches("*", "PATH"));
        assert!(matches("*", ""));
    }

    #[test]
    fn wit_packages() {
        for valid in ["wasi:http", "omnia-test:native", "acme:HTTP2-api"] {
            assert!(is_wit_package(valid), "`{valid}` is a WIT package");
        }
        for invalid in [
            "",
            "omnia-test",
            "omnia-test:*",
            "omnia-test:native/stamp",
            "omnia-test:native@0.1.0",
            ":native",
            "omnia-test:",
            "omnia-test:a:b",
            "Wasi:Cli",
        ] {
            assert!(!is_wit_package(invalid), "`{invalid}` is not a WIT package");
        }
        assert_eq!(wit_package("wasi:http/types@0.3.0"), "wasi:http");
        assert_eq!(wit_package("wasi:http@0.3.0/types"), "wasi:http");
        assert_eq!(wit_package("omnia-test:native/stamp"), "omnia-test:native");
        assert_eq!(wit_package("omnia-test:native@0.1.0"), "omnia-test:native");
        assert_eq!(wit_package("poke"), "poke");
    }
}
