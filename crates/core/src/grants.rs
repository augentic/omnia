//! Per-guest grants: what of the deployment one guest reaches.

use std::fmt;

use anyhow::{Result, anyhow, bail};
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::{egress, names};

/// What of the deployment one guest reaches: host variables, mounts, hosts,
/// other guests, and the packages it imports.
///
/// Each list either reaches everything of its kind or holds the entries it
/// reaches. A [`hosts`](Self::hosts) entry is a host pattern, optionally
/// limited to one port. Any other
/// entry is a whole name, or a prefix that ends in `*`, so `wasi:*` covers
/// every package of the `wasi` namespace.
///
/// - [`Grants::all`] reaches everything the deployment has.
/// - A declared table starts from [`Grants::none`], so a list it omits
///   reaches nothing.
///
/// A builder method adds its entries to a list, and starts a list that
/// reached everything with them.
///
/// Two grants are equal when each list reaches the same entries in both. The
/// order of the entries does not matter, nor does an entry that another
/// covers. A list that reaches everything equals no list of entries, not
/// even `*`.
///
/// A mount grant is read-only unless a matching entry asks for write
/// access through [`writable_mounts`](Self::writable_mounts). The first
/// call to either mount builder starts both lists, even on [`Grants::all`].
///
/// # Examples
///
/// ```
/// use omnia_core::Grants;
///
/// let grants = Grants::none().env(["ORDERS_*"]).mounts(["data"]);
/// assert!(grants.allows_env("ORDERS_URL"));
/// assert!(!grants.allows_env("HOME"));
/// assert!(!grants.allows_guest("pricing"));
/// assert!(!grants.allows_interface("wasi:http"));
///
/// let grants = grants.interfaces(["wasi:*"]);
/// assert!(grants.allows_interface("wasi:http"));
///
/// let reader = Grants::none().mounts(["data"]);
/// let writer = Grants::none().writable_mounts(["data"]);
/// assert_eq!(writer.within(&reader), reader);
/// ```
#[derive(Clone, Debug, Deserialize)]
#[serde(from = "Table")]
pub struct Grants {
    env: Option<Vec<String>>,
    mounts: Option<MountGrants>,
    hosts: Option<Vec<String>>,
    guests: Option<Vec<String>>,
    interfaces: Option<Vec<String>>,
}

// Destructured, so a list added to the type cannot be left out.
impl PartialEq for Grants {
    fn eq(&self, other: &Self) -> bool {
        let Self {
            env,
            mounts,
            hosts,
            guests,
            interfaces,
        } = self.canonical();
        let other = other.canonical();
        env == other.env
            && mounts == other.mounts
            && hosts == other.hosts
            && guests == other.guests
            && interfaces == other.interfaces
    }
}

impl Eq for Grants {}

// `reach` matches every mount `write` matches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct MountGrants {
    reach: Vec<String>,
    write: Vec<String>,
}

impl MountGrants {
    fn meet(inner: Option<&Self>, outer: Option<&Self>) -> Option<Self> {
        let meet_list = |list: fn(&Self) -> &[String]| NAMES.meet(inner.map(list), outer.map(list));
        Some(Self {
            reach: meet_list(|mounts| mounts.reach.as_slice())?,
            write: meet_list(|mounts| mounts.write.as_slice())?,
        })
    }
}

impl Grants {
    /// Grants that reach everything the deployment has.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            env: None,
            mounts: None,
            hosts: None,
            guests: None,
            interfaces: None,
        }
    }

    /// Grants that reach no host variable, no mount, no host, no guest, and no package.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            env: Some(Vec::new()),
            mounts: Some(MountGrants {
                reach: Vec::new(),
                write: Vec::new(),
            }),
            hosts: Some(Vec::new()),
            guests: Some(Vec::new()),
            interfaces: Some(Vec::new()),
        }
    }

    /// Lists `names` among the host variables these grants reach.
    ///
    /// The guest sees a host variable only when the deployment inherits it
    /// and this list names it. The runtime's own `RUST_LOG` and `NO_COLOR`
    /// reach the guest whatever the list says. The list holds the guest's
    /// `wasi:cli` environment alone: its `omnia:config` reads are held by
    /// [`interfaces`](Self::interfaces), and served by the config backend.
    #[must_use]
    pub fn env<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        add(&mut self.env, names);
        self
    }

    /// Grants read access to the mounts matching `names`.
    ///
    /// A matching [`writable_mounts`](Self::writable_mounts) entry still
    /// requests write access, regardless of the order of the calls.
    #[must_use]
    pub fn mounts<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        insert(&mut self.mounts.get_or_insert_default().reach, names);
        self
    }

    /// Grants read access and requests write access to the mounts matching `names`.
    ///
    /// A mount the deployment makes read-only stays read-only. The same
    /// access applies to the guest's preopen, `omnia:vcs` locations and
    /// the `omnia:model` workspaces it lends. The guest loader never loads
    /// a component beneath a mount the deployment makes writable.
    #[must_use]
    pub fn writable_mounts<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        let names: Vec<String> = names.into_iter().map(Into::into).collect();
        let mounts = self.mounts.get_or_insert_default();
        insert(&mut mounts.reach, names.iter().cloned());
        insert(&mut mounts.write, names);
        self
    }

    /// Lists `patterns` among the hosts these grants reach.
    ///
    /// An entry is `*` for every host name, a host name such as
    /// `api.example.com`, or `*.example.com` for that domain and every host
    /// beneath it. A host name or `*.suffix` may end in `:` and a port with no
    /// leading zero, as `api.internal:8443` does, to reach that port alone. An
    /// entry without one reaches every port. The list holds the host named by:
    ///
    /// - an outbound `wasi:http` request, and each redirect the default
    ///   backend follows for it;
    /// - an `egress` entry of a model worker grant;
    /// - each request and redirect of a fetch from the registry a plugin load
    ///   names;
    /// - each address an `omnia:vcs` clone, fetch, or push dials, and each
    ///   redirect its backend follows.
    ///
    /// Under a list the guest reaches plain host names alone, so an IP
    /// address in any spelling, or a name that ends in `.`, matches no entry,
    /// `*` included. Names compare without regard to ASCII case.
    #[must_use]
    pub fn hosts<S: Into<String>>(mut self, patterns: impl IntoIterator<Item = S>) -> Self {
        let patterns = patterns.into_iter().map(|pattern| pattern.into().to_ascii_lowercase());
        add(&mut self.hosts, patterns);
        self
    }

    /// Lists `names` among the guests these grants reach.
    ///
    /// An entry is `*`, a guest name such as `pricing`, or a prefix of one
    /// that ends in `*`. The list holds the guest named by:
    ///
    /// - each link call the guest makes, before its target loads;
    /// - each guest loader load, by the name the loaded guest runs under.
    #[must_use]
    pub fn guests<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        add(&mut self.guests, names);
        self
    }

    /// Lists `packages` among the packages these grants reach.
    ///
    /// An entry is `*`, a package such as `wasi:http` or `acme:pricing`, or
    /// a prefix of one that ends in `*`. Admission refuses a component that
    /// imports a function or a resource from a package the list does not
    /// reach. An import of types alone needs no entry.
    #[must_use]
    pub fn interfaces<S: Into<String>>(mut self, packages: impl IntoIterator<Item = S>) -> Self {
        add(&mut self.interfaces, packages);
        self
    }

    /// Whether these grants reach the host variable `name`.
    #[must_use]
    pub fn allows_env(&self, name: &str) -> bool {
        allows(self.env.as_deref(), name)
    }

    /// Whether these grants reach the mount `name`.
    #[must_use]
    pub fn allows_mount(&self, name: &str) -> bool {
        allows(self.mounts.as_ref().map(|mounts| mounts.reach.as_slice()), name)
    }

    pub(crate) fn allows_mount_write(&self, name: &str) -> bool {
        allows(self.mounts.as_ref().map(|mounts| mounts.write.as_slice()), name)
    }

    /// Whether these grants reach every port of the host `host`.
    ///
    /// A list reaches it only through an entry that names no port. Ask
    /// [`allows_host_port`](Self::allows_host_port) when the port is known.
    #[must_use]
    pub fn allows_host(&self, host: &str) -> bool {
        self.reaches_host(host, None)
    }

    /// Whether these grants reach `port` on the host `host`, such as the host and port a request URL dials.
    #[must_use]
    pub fn allows_host_port(&self, host: &str, port: u16) -> bool {
        self.reaches_host(host, Some(port))
    }

    fn reaches_host(&self, host: &str, port: Option<u16>) -> bool {
        self.hosts
            .as_deref()
            .is_none_or(|hosts| hosts.iter().any(|entry| egress::grant_matches(entry, host, port)))
    }

    /// Whether these grants reach every port of every host the [host pattern](crate::host_pattern) `entry` matches.
    ///
    /// A model worker's `egress` entry is one such pattern. An entry of
    /// these grants that names a port covers none.
    #[must_use]
    pub fn covers_host(&self, entry: &str) -> bool {
        self.hosts
            .as_deref()
            .is_none_or(|hosts| hosts.iter().any(|pattern| egress::grant_covers(pattern, entry)))
    }

    /// Whether these grants reach the guest `name`, such as a link call's target.
    #[must_use]
    pub fn allows_guest(&self, name: &str) -> bool {
        allows(self.guests.as_deref(), name)
    }

    /// Whether these grants reach the package `package`, such as `wasi:http`.
    #[must_use]
    pub fn allows_interface(&self, package: &str) -> bool {
        allows(self.interfaces.as_deref(), package)
    }

    // each list without the entries another of its entries covers
    fn canonical(&self) -> Self {
        self.within(&Self::all())
    }

    /// Whether these grants reach everything, as [`Grants::all`] does.
    #[must_use]
    pub const fn is_all(&self) -> bool {
        self.env.is_none()
            && self.mounts.is_none()
            && self.hosts.is_none()
            && self.guests.is_none()
            && self.interfaces.is_none()
    }

    /// The grants that reach exactly what both these and `outer` reach.
    ///
    /// A list keeps no entry that another of its entries covers, so two
    /// narrowings that reach the same names are equal. Two lists with
    /// nothing in common narrow to an empty list, which reaches nothing. A
    /// mount grant permits writes only where both sides ask for them. Two
    /// host entries meet in the hosts and port both reach, so
    /// `*.example.com:443` within `api.example.com` is `api.example.com:443`.
    #[must_use]
    pub fn within(&self, outer: &Self) -> Self {
        let meet_names = |inner: &Option<Vec<String>>, outer: &Option<Vec<String>>| {
            NAMES.meet(inner.as_deref(), outer.as_deref())
        };
        Self {
            env: meet_names(&self.env, &outer.env),
            mounts: MountGrants::meet(self.mounts.as_ref(), outer.mounts.as_ref()),
            hosts: HOSTS.meet(self.hosts.as_deref(), outer.hosts.as_deref()),
            guests: meet_names(&self.guests, &outer.guests),
            interfaces: meet_names(&self.interfaces, &outer.interfaces),
        }
    }

    /// Checks every entry against the deployment the guest runs in.
    ///
    /// `mounts` are the names of the deployment's mounts, and `inherit` the
    /// host variables it inherits, each a whole name or a prefix that ends
    /// in `*`.
    ///
    /// # Errors
    ///
    /// Returns an error naming the first entry that:
    ///
    /// - in [`env`](Self::env), is not a variable [`pattern`](crate::env::pattern),
    ///   or reaches no variable `inherit` names;
    /// - in [`mounts`](Self::mounts), names none of `mounts`;
    /// - in [`hosts`](Self::hosts), is not `*`, or a [host pattern](crate::host_pattern)
    ///   with an optional port from 1 to 65535 written without leading zeros;
    /// - in [`guests`](Self::guests), is not `*`, a guest name, or a prefix of
    ///   one that ends in `*`;
    /// - in [`interfaces`](Self::interfaces), is not `*`, a package such as
    ///   `wasi:http`, or a prefix of one that ends in `*`.
    pub fn validate(&self, mounts: &[&str], inherit: &[String]) -> Result<()> {
        for entry in self.env.iter().flatten() {
            crate::env::pattern(entry).map_err(|error| anyhow!("`env` entry {error}"))?;
            if !inherit.iter().any(|inherited| narrower(names::covers, entry, inherited).is_some())
            {
                bail!("`env` entry `{entry}` reaches no variable the deployment inherits");
            }
        }
        for entry in self.mounts.iter().flat_map(|mounts| &mounts.reach) {
            if !mounts.iter().any(|mount| names::matches(entry, mount)) {
                bail!("`mounts` entry `{entry}` names no mount of the deployment");
            }
        }
        for entry in self.hosts.iter().flatten().filter(|entry| *entry != "*") {
            egress::host_grant(entry).map_err(|why| anyhow!("`hosts` entry `{entry}` {why}"))?;
        }
        for entry in self.guests.iter().flatten() {
            if !is_guest_pattern(entry) {
                bail!(
                    "`guests` entry `{entry}` is not a guest name, or a prefix of one that ends \
                     in `*`"
                );
            }
        }
        for entry in self.interfaces.iter().flatten() {
            if names::is_label(entry) {
                bail!(
                    "`interfaces` entry `{entry}` is a namespace, not a package: write `{entry}:*` \
                     for every package in it"
                );
            }
            if !is_package_pattern(entry) {
                bail!(
                    "`interfaces` entry `{entry}` is not a package name (`wasi:http`), or a \
                     prefix of one that ends in `*`"
                );
            }
        }
        Ok(())
    }
}

fn add<S: Into<String>>(list: &mut Option<Vec<String>>, names: impl IntoIterator<Item = S>) {
    insert(list.get_or_insert_default(), names);
}

fn insert<S: Into<String>>(list: &mut Vec<String>, names: impl IntoIterator<Item = S>) {
    list.extend(names.into_iter().map(Into::into));
    list.sort_unstable();
    list.dedup();
}

fn allows(list: Option<&[String]>, name: &str) -> bool {
    list.is_none_or(|list| list.iter().any(|pattern| names::matches(pattern, name)))
}

// How one kind of list compares its entries.
#[derive(Clone, Copy)]
struct Rule {
    covers: fn(&str, &str) -> bool,
    // the entry reaching exactly what both reach, when anything is reached by both
    common: fn(&str, &str) -> Option<String>,
}

const NAMES: Rule = Rule {
    covers: names::covers,
    common: common_name,
};

const HOSTS: Rule = Rule {
    covers: egress::grant_covers,
    common: egress::grant_meet,
};

impl Rule {
    // Entries meet in their common entry, or not at all, so the meeting of
    // two lists is exact.
    fn meet(self, inner: Option<&[String]>, outer: Option<&[String]>) -> Option<Vec<String>> {
        let met: Vec<String> = match (inner, outer) {
            (None, None) => return None,
            (Some(list), None) | (None, Some(list)) => list.to_vec(),
            (Some(inner), Some(outer)) => inner
                .iter()
                .flat_map(|a| outer.iter().filter_map(move |b| (self.common)(a, b)))
                .collect(),
        };
        let mut list = None;
        add(
            &mut list,
            met.iter()
                .filter(|entry| {
                    !met.iter().any(|other| other != *entry && (self.covers)(other, entry))
                })
                .cloned(),
        );
        list
    }
}

fn common_name(a: &str, b: &str) -> Option<String> {
    narrower(names::covers, a, b).map(str::to_owned)
}

// the pattern matching exactly what both match, when anything matches both
fn narrower<'a>(covers: fn(&str, &str) -> bool, a: &'a str, b: &'a str) -> Option<&'a str> {
    if covers(b, a) {
        Some(a)
    } else if covers(a, b) {
        Some(b)
    } else {
        None
    }
}

// `*`, a guest name, or a prefix of one that ends in `*`, with no other `*`
fn is_guest_pattern(entry: &str) -> bool {
    let name = entry.strip_suffix('*').unwrap_or(entry);
    entry == "*" || !(name.is_empty() || name.contains('*'))
}

// `*`, a package of two WIT labels (`wasi:http`), or a prefix of one that
// ends in `*`
fn is_package_pattern(entry: &str) -> bool {
    let Some(prefix) = entry.strip_suffix('*') else {
        return names::is_wit_package(entry);
    };
    match prefix.split_once(':') {
        Some((namespace, package)) => names::is_label(namespace) && names::is_label_prefix(package),
        None => names::is_label_prefix(prefix),
    }
}

// A declared table: a list it omits reaches nothing.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    mounts: Vec<MountEntry>,
    #[serde(default)]
    hosts: Vec<String>,
    #[serde(default)]
    guests: Vec<String>,
    #[serde(default)]
    interfaces: Vec<String>,
}

impl From<Table> for Grants {
    fn from(table: Table) -> Self {
        let (writable, mounts): (Vec<MountEntry>, Vec<MountEntry>) =
            table.mounts.into_iter().partition(|entry| entry.writable);
        Self::none()
            .env(table.env)
            .mounts(mounts.into_iter().map(|entry| entry.name))
            .writable_mounts(writable.into_iter().map(|entry| entry.name))
            .hosts(table.hosts)
            .guests(table.guests)
            .interfaces(table.interfaces)
    }
}

struct MountEntry {
    name: String,
    writable: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MountTable {
    name: String,
    #[serde(default)]
    writable: bool,
}

// A visitor keeps the field errors an untagged enum would discard.
impl<'de> Deserialize<'de> for MountEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(MountEntryVisitor)
    }
}

struct MountEntryVisitor;

impl<'de> Visitor<'de> for MountEntryVisitor {
    type Value = MountEntry;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a mount name, or a table with `name` and optional `writable`")
    }

    fn visit_str<E: de::Error>(self, name: &str) -> Result<MountEntry, E> {
        Ok(MountEntry {
            name: name.to_owned(),
            writable: false,
        })
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<MountEntry, A::Error> {
        let MountTable { name, writable } =
            MountTable::deserialize(MapAccessDeserializer::new(map))?;
        Ok(MountEntry { name, writable })
    }
}

// Unit tests by design: validation and narrowing are pure functions of the
// grants and the deployment's names, and no one deployment reaches every
// shape they handle.
#[cfg(test)]
mod tests {
    use super::Grants;

    #[test]
    fn shapes() {
        let mounts = ["data", "logs"];
        let inherit = ["ORDERS_*".to_owned(), "HOME".to_owned()];
        Grants::none()
            .env(["ORDERS_URL", "ORD*", "HOME", "*"])
            .mounts(["data", "lo*"])
            .hosts([
                "*",
                "*.example.com",
                "api.example.net",
                "localhost",
                "api.example.net:1",
                "api.example.net:65535",
                "*.example.com:1",
                "*.example.com:65535",
            ])
            .guests(["*", "pricing", "acme:*", "acme:tool"])
            .interfaces(["*", "wasi:*", "wasi:http", "omnia-test:*", "acme:pri*", "wasi*"])
            .validate(&mounts, &inherit)
            .expect("every entry is valid");
        Grants::all().validate(&[], &[]).expect("no list holds an entry");

        let refused = [
            (Grants::none().mounts(["dta"]), "`mounts` entry `dta`"),
            (Grants::none().env(["ORDERS-URL"]), "`env` entry `ORDERS-URL`"),
            (Grants::none().env(["PATH"]), "`env` entry `PATH` reaches no variable"),
            (Grants::none().interfaces(["wasi"]), "write `wasi:*`"),
        ];
        for (grants, needle) in refused {
            let error = grants.validate(&mounts, &inherit).expect_err("an entry is refused");
            assert!(error.to_string().contains(needle), "{error}");
        }

        for entry in ["", "**", "a*b", "Wasi:Cli", "wasi:cli/environment", "wasi:cli@0.3.0"] {
            let error = Grants::none()
                .interfaces([entry])
                .validate(&mounts, &inherit)
                .expect_err("not a package pattern");
            assert!(
                error.to_string().starts_with(&format!("`interfaces` entry `{entry}` is not")),
                "{error}"
            );
        }

        for entry in ["", "**", "a*b", "*a"] {
            let error = Grants::none()
                .guests([entry])
                .validate(&mounts, &inherit)
                .expect_err("not a guest pattern");
            assert!(
                error.to_string().starts_with(&format!("`guests` entry `{entry}` is not")),
                "{error}"
            );
        }

        for (entry, why) in [
            ("127.0.0.1", "is an IP literal"),
            ("[::1]", "is an IP literal"),
            ("https://a.com", "carries a scheme"),
            ("https://a.com:443", "carries a scheme"),
            ("a.com:443/path", "carries a path"),
            ("127.0.0.1:443", "is an IP literal"),
            ("[::1]:443", "is an IP literal"),
            ("2130706433:80", "ends in a numeric label"),
            ("a.com:", "carries a port that is not a number from 1 to 65535"),
            ("a.com:0", "carries a port that is not a number from 1 to 65535"),
            ("a.com:65536", "carries a port that is not a number from 1 to 65535"),
            ("a.com:0443", "writes its port with a leading zero"),
            ("a.com:00", "carries a port that is not a number from 1 to 65535"),
            ("a.com:+443", "carries a port that is not a number from 1 to 65535"),
            ("a.com:https", "carries a port that is not a number from 1 to 65535"),
            ("a.b:c:443", "carries a port"),
            ("*:443", "names a port on `*`"),
            ("2130706433", "ends in a numeric label"),
            ("0x7f", "ends in a numeric label"),
            ("example.1", "ends in a numeric label"),
            ("example.0x", "ends in a numeric label"),
            ("example.com.", "is not a host name"),
        ] {
            let error = Grants::none()
                .hosts([entry])
                .validate(&mounts, &inherit)
                .expect_err("not a host pattern");
            assert!(
                error.to_string().starts_with(&format!("`hosts` entry `{entry}` {why}")),
                "{error}"
            );
        }
    }

    #[test]
    fn within_all() {
        let declared = Grants::none()
            .env(["ORDERS_*"])
            .hosts(["*.example.com"])
            .guests(["acme:*"])
            .interfaces(["wasi:*"]);
        assert_eq!(declared.within(&Grants::all()), declared);
        assert_eq!(Grants::all().within(&declared), declared);
        assert!(Grants::all().within(&Grants::all()).is_all());
    }

    #[test]
    fn within_lists() {
        let inner = Grants::none()
            .env(["ORDERS_*", "HOME", "PATH"])
            .mounts(["data"])
            .hosts(["*.example.com", "api.example.net"])
            .guests(["acme:*", "pricing"])
            .interfaces(["wasi:*"]);
        let outer = Grants::none()
            .env(["ORDERS_URL", "ORD*", "HOME*"])
            .mounts(["logs"])
            .hosts(["api.example.com", "*.cdn.example.com", "*.example.net", "example.org"])
            .guests(["acme:tool", "billing"])
            .interfaces(["wasi:http", "omnia:otel"]);
        let met = inner.within(&outer);

        // `ORDERS_URL` also meets `ORDERS_*`, which covers it, and the
        // disjoint `mounts` meet in the empty list `Grants::none()` holds
        assert_eq!(
            met,
            Grants::none()
                .env(["ORDERS_*", "HOME"])
                .hosts(["api.example.com", "*.cdn.example.com", "api.example.net"])
                .guests(["acme:tool"])
                .interfaces(["wasi:http"])
        );
        assert_eq!(outer.within(&inner), met);

        // two host entries meet in the hosts and the port both reach, even
        // when neither entry covers the other
        let ported = Grants::none().hosts(["*.example.com:443", "api.example.net:8443"]);
        let named = Grants::none().hosts(["api.example.com", "*.example.net", "example.org:80"]);
        let met = Grants::none().hosts(["api.example.com:443", "api.example.net:8443"]);
        assert_eq!(ported.within(&named), met);
        assert_eq!(named.within(&ported), met);
        let same = Grants::none().hosts(["api.example.com:443"]);
        assert_eq!(same.within(&Grants::none().hosts(["*.example.com:443"])), same);
        assert_eq!(same.within(&Grants::none().hosts(["*.example.com:80"])), Grants::none());

        let any = Grants::none().hosts(["*"]);
        assert_eq!(any.within(&any), any);
        assert_eq!(any.within(&ported), ported);
        assert_eq!(
            any.within(&outer),
            Grants::none().hosts([
                "api.example.com",
                "*.cdn.example.com",
                "*.example.net",
                "example.org"
            ])
        );
    }

    #[test]
    fn mount_builders() {
        let all = Grants::all();
        assert!(all.allows_mount_write("data"));
        let reader = all.mounts(["data"]);
        assert!(reader.allows_mount("data"));
        assert!(!reader.allows_mount_write("data"));
        assert!(!reader.allows_mount("logs"));

        let mixed = Grants::all().mounts(["*"]).writable_mounts(["out"]);
        assert_eq!(mixed, Grants::all().writable_mounts(["out"]).mounts(["*"]));
        assert!(mixed.allows_mount_write("out"));
        assert!(mixed.allows_mount("src"));
        assert!(!mixed.allows_mount_write("src"));
    }

    #[test]
    fn within_mounts() {
        let outer = Grants::none().writable_mounts(["data", "logs"]);
        let inner = Grants::none().mounts(["logs"]).writable_mounts(["data", "cache"]);
        let met = inner.within(&outer);
        assert_eq!(met, Grants::none().mounts(["logs"]).writable_mounts(["data"]));
        assert_eq!(outer.within(&inner), met);
        assert_eq!(met.within(&Grants::all()), met);
    }

    #[test]
    fn covered_entries() {
        let grants = Grants::none()
            .env(["ORDERS_*", "ORDERS_URL"])
            .mounts(["*"])
            .writable_mounts(["out"])
            .hosts(["*.example.com", "api.example.com", "*.example.com:443", "api.example.com:80"]);
        let plain = Grants::none()
            .env(["ORDERS_*"])
            .mounts(["*"])
            .writable_mounts(["out"])
            .hosts(["*.example.com"]);
        assert_eq!(grants, plain);
        assert_eq!(grants.within(&Grants::all()), grants);

        // a list of `*` is still a list, and a write request is part of the reach
        assert_ne!(Grants::all().env(["*"]), Grants::all());
        assert_ne!(plain, Grants::none().env(["ORDERS_*"]).mounts(["*"]).hosts(["*.example.com"]));

        // a port narrows an entry, and two ports are two entries
        let port = Grants::none().hosts(["api.example.com:443"]);
        assert_ne!(port, Grants::none().hosts(["api.example.com"]));
        assert_ne!(port, Grants::none().hosts(["api.example.com:80"]));
        assert_eq!(port, Grants::none().hosts(["api.example.com:443", "API.example.com:443"]));
    }

    #[test]
    fn within_mount_prefixes() {
        let caller = Grants::none().mounts(["*"]).writable_mounts(["out*", "out-bin*"]);
        let plugins = Grants::none().mounts(["out-old*"]).writable_mounts(["src-*", "out-bin*"]);
        let child = Grants::none().writable_mounts(["src-lib*", "out-bin", "out-old"]);

        let met = caller.within(&plugins);
        assert_eq!(met, Grants::none().mounts(["src-*", "out-old*"]).writable_mounts(["out-bin*"]));
        let nested = met.within(&child);
        assert_eq!(nested, caller.within(&plugins.within(&child)));
        assert_eq!(
            nested,
            Grants::none().mounts(["src-lib*", "out-old"]).writable_mounts(["out-bin"])
        );
    }

    #[test]
    fn host_patterns() {
        let named = Grants::none().hosts(["*.Example.com", "api.example.net", "localhost"]);
        for host in ["example.com", "a.example.com", "A.B.EXAMPLE.com", "api.example.net"] {
            assert!(named.allows_host(host), "`{host}` is reached");
        }
        for host in ["badexample.com", "example.net", "x.api.example.net"] {
            assert!(!named.allows_host(host), "`{host}` is not reached");
        }
        for entry in ["example.com", "*.a.example.com", "api.example.net"] {
            assert!(named.covers_host(entry), "`{entry}` is covered");
        }
        for entry in ["*.example.net", "*.api.example.net", "*.com"] {
            assert!(!named.covers_host(entry), "`{entry}` is not covered");
        }

        let any = Grants::none().hosts(["*"]);
        assert!(any.allows_host("localhost") && any.covers_host("*.example.com"));
        assert!(any.allows_host_port("localhost", 1));
        assert!(Grants::all().allows_host("127.0.0.1"));
        assert!(Grants::all().allows_host_port("127.0.0.1", 80));

        // an entry with a port reaches that port alone, and a check that names
        // no port only an entry that names none
        let ported =
            Grants::none().hosts(["api.example.net:8443", "*.cdn.example.com:443", "localhost"]);
        assert!(ported.allows_host_port("api.example.net", 8443));
        assert!(ported.allows_host_port("A.CDN.example.com", 443));
        for port in [65535, 8080, 1] {
            assert!(ported.allows_host_port("localhost", port), "`localhost:{port}` is reached");
        }
        assert!(ported.allows_host("localhost") && ported.covers_host("localhost"));
        for (host, port) in [("api.example.net", 443), ("a.cdn.example.com", 80), ("cdn.org", 443)]
        {
            assert!(!ported.allows_host_port(host, port), "`{host}:{port}` is not reached");
        }
        for host in ["api.example.net", "a.cdn.example.com"] {
            assert!(!ported.allows_host(host), "every port of `{host}` is not reached");
            assert!(!ported.covers_host(host), "`{host}` is not covered");
        }

        // a URL parser drops a trailing dot before it reads a numeric last
        // label as an address, so a list reaches plain host names alone
        for host in [
            "127.0.0.1",
            "[::1]",
            "2130706433",
            "0x7f.1",
            "127.0.0.1.",
            "2130706433.",
            "localhost.",
            "a_b.example.com",
        ] {
            assert!(!any.allows_host(host), "`{host}` is not reached under `*`");
            assert!(!any.allows_host_port(host, 80), "`{host}:80` is not reached under `*`");
            assert!(!named.allows_host(host), "`{host}` is not reached under a named list");
        }
    }
}
